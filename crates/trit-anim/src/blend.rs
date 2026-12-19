//! Blend trees: clip leaves, weighted blends and 1D parameter blends.
//!
//! # Tree model
//!
//! A [`BlendTree`] is a recursive, owned value:
//!
//! - [`BlendTree::Clip`] samples a registered clip at the layer time mapped
//!   through its own [`LoopMode`].
//! - [`BlendTree::Blend`] samples every contributing child at the same layer
//!   time and mixes the poses by normalized `weight_q16` (see below).
//! - [`BlendTree::Blend1D`] reads a `Float` parameter and mixes the two
//!   neighbouring [`BlendPoint`] subtrees linearly; values at or below the
//!   first point (or at or above the last) select the first (or last) subtree
//!   directly. Points must have finite, strictly ascending `at` values; a
//!   single point is allowed and always selects its subtree.
//! - [`BlendTree::Blend2D`] reads two `Float` parameters `(x, y)` and mixes
//!   every [`BlendPoint2D`] subtree by inverse-distance-squared (Shepard /
//!   IDW) weights. Points need not lie on a grid and parameters are not
//!   clamped.
//!
//! # 2D blend weights
//!
//! For a `Blend2D` node with points `P_i = (x_i, y_i)` and query parameters
//! `(x, y)` let `d_i² = (x_i - x)² + (y_i - y)²` in `f64`:
//!
//! - If `x_i == x` and `y_i == y` for some point (coordinates are unique, so
//!   at most one point matches), that point's subtree is sampled directly and
//!   no other subtree is evaluated.
//! - Otherwise every point with a finite `d_i²` gets the raw weight
//!   `w_i = 1 / (d_i² + 1e-6)` ([`BLEND2D_DISTANCE_EPSILON`] is added to the
//!   squared distance; the coordinates and parameters share the same units).
//!   Points whose squared distance overflows to infinity get raw weight `0`
//!   and are skipped. Raw weights are normalized to `W_i = w_i / sum(w)` and
//!   the poses are folded with [`blend_weighted_poses`] in point order.
//! - If every raw weight is `0` (every squared distance overflowed), all
//!   points share the blend equally with weight `1 / n`.
//!
//! A single point is allowed: it is the exact hit for any query only when the
//! query equals its coordinates; otherwise it is the only contributing point,
//! so its subtree is still the result. Duplicate coordinate pairs are rejected
//! by validation.
//!
//! # Validation and limits
//!
//! [`BlendTree::validate`] checks the tree shape without touching any clip
//! registry or parameter map:
//!
//! - clip names follow the shared name rule (1 to 64 bytes, no control
//!   characters);
//! - a `Blend` node has between 2 and [`MAX_BLEND_CHILDREN`] children, each
//!   with a non-negative `weight_q16`;
//! - a `Blend1D` node has between 1 and [`MAX_BLEND_POINTS`] points with a
//!   valid parameter name and finite, strictly ascending `at` values;
//! - a `Blend2D` node has between 1 and [`MAX_BLEND_2D_POINTS`] points with
//!   valid, finite `(x, y)` coordinates and no duplicate coordinate pairs, and
//!   two valid parameter names;
//! - the tree depth (root at depth 1) is at most [`MAX_BLEND_DEPTH`] and the
//!   total node count is at most [`MAX_BLEND_NODES`].
//!
//! [`BlendTree::sample`] validates the tree first and then evaluates it. The
//! registry-dependent checks happen at sample time: a missing clip returns
//! [`AnimError::UnknownClip`], an unset `Blend1D`/`Blend2D` parameter returns
//! [`AnimError::UnknownParameter`], and a non-`Float` parameter returns
//! [`AnimError::InvalidParameter`]. Only branches that contribute to the
//! sample are evaluated: a zero-weight `Blend` child (when another child has
//! positive weight), an unselected `Blend1D` branch, an exact-hit `Blend2D`
//! sibling or a zero-raw-weight `Blend2D` point is not sampled, so errors
//! inside it are not reported.
//!
//! # Weight normalization
//!
//! In a `Blend` node, children with `weight_q16 > 0` contribute with weights
//! proportional to `weight_q16 / sum(positive weights)`. Children with
//! `weight_q16 == 0` are skipped. When every child has weight `0`, the
//! children share the blend equally (`1 / n` each) instead of failing.
//!
//! # Blending rules
//!
//! Multi-input blends are defined as a deterministic left-associative fold of
//! the pairwise crossfade blend ([`crate::AnimationPlayer::current_pose`] /
//! [`crate::eval`]) in child (or layer) order: with two contributing inputs
//! the result is exactly the crossfade blend of the two poses with incoming
//! weight `w2 / (w1 + w2)`. The pairwise rules are:
//!
//! - `Vec3i`, `ScaleQ16`, `Float` and `Int`: linear blend rounded to nearest
//!   with ties away from zero; scale is clamped to at least `1`; floats stay
//!   finite.
//! - `QuatQ30`: shortest-arc slerp rounded to a unit Q30 quaternion.
//! - `Bool` and `Text`: the incoming value once the incoming weight is
//!   `>= 0.5`, otherwise the outgoing value.
//! - Component tracks whose value types differ switch to the incoming value
//!   at incoming weight `>= 0.5`.
//! - Tracks present on only one side keep that side's value at full strength.

use std::collections::BTreeMap;

use crate::clip::{validate_name, AnimationClip};
use crate::error::AnimError;
use crate::eval::{blend_poses, ClipPose, LoopMode};
use crate::state::ParameterValue;

/// Maximum depth of a blend tree (the root leaf or node is at depth 1).
pub const MAX_BLEND_DEPTH: usize = 16;
/// Maximum number of nodes (clip leaves, blend nodes and 1D nodes) in one
/// blend tree.
pub const MAX_BLEND_NODES: usize = 256;
/// Maximum number of children of one `Blend` node.
pub const MAX_BLEND_CHILDREN: usize = 16;
/// Maximum number of points of one `Blend1D` node.
pub const MAX_BLEND_POINTS: usize = 64;
/// Maximum number of points of one `Blend2D` node.
pub const MAX_BLEND_2D_POINTS: usize = 64;
/// Epsilon (`1e-6`) added to the squared distance of every `Blend2D` point
/// before taking the inverse: `w_i = 1 / (d_i² + BLEND2D_DISTANCE_EPSILON)`.
pub const BLEND2D_DISTANCE_EPSILON: f64 = 1e-6;

/// A recursive animation blend tree.
#[derive(Clone, Debug, PartialEq)]
pub enum BlendTree {
    /// A single clip sampled at the layer time mapped through `loop_mode`.
    Clip {
        /// Registered clip name.
        clip: String,
        /// How the layer time maps onto the clip duration.
        loop_mode: LoopMode,
    },
    /// A weighted blend of two or more child trees.
    Blend {
        /// Children in deterministic blend order (2 to [`MAX_BLEND_CHILDREN`]).
        children: Vec<BlendChild>,
    },
    /// A 1D linear blend driven by a `Float` parameter.
    Blend1D {
        /// Parameter name (a `Float` parameter must be set when sampled).
        parameter: String,
        /// Points sorted by strictly ascending finite `at` (1 to
        /// [`MAX_BLEND_POINTS`]).
        points: Vec<BlendPoint>,
    },
    /// A 2D inverse-distance-squared (IDW) blend driven by two `Float`
    /// parameters.
    ///
    /// See the module documentation for the exact weight formula, the
    /// exact-hit rule and the zero-total-weight fallback.
    Blend2D {
        /// X parameter name (a `Float` parameter must be set when sampled).
        x_parameter: String,
        /// Y parameter name (a `Float` parameter must be set when sampled).
        y_parameter: String,
        /// Points in deterministic fold order (1 to [`MAX_BLEND_2D_POINTS`],
        /// finite coordinates, no duplicate coordinate pairs).
        points: Vec<BlendPoint2D>,
    },
}

/// One weighted child of a [`BlendTree::Blend`] node.
#[derive(Clone, Debug, PartialEq)]
pub struct BlendChild {
    /// Non-negative relative weight in Q16 (`1.0 == 65536`).
    pub weight_q16: i32,
    /// The child tree.
    pub tree: BlendTree,
}

impl BlendChild {
    /// Builds a blend child.
    #[must_use]
    pub fn new(weight_q16: i32, tree: BlendTree) -> Self {
        Self { weight_q16, tree }
    }
}

/// One point of a [`BlendTree::Blend1D`] node.
#[derive(Clone, Debug, PartialEq)]
pub struct BlendPoint {
    /// Parameter value at which this point is selected; must be finite and
    /// strictly greater than the previous point's `at`.
    pub at: f64,
    /// The subtree sampled at this point.
    pub tree: BlendTree,
}

impl BlendPoint {
    /// Builds a blend point.
    #[must_use]
    pub fn new(at: f64, tree: BlendTree) -> Self {
        Self { at, tree }
    }
}

/// One point of a [`BlendTree::Blend2D`] node.
#[derive(Clone, Debug, PartialEq)]
pub struct BlendPoint2D {
    /// X coordinate of this point; must be finite.
    pub x: f64,
    /// Y coordinate of this point; must be finite.
    pub y: f64,
    /// The subtree sampled at this point.
    pub tree: BlendTree,
}

impl BlendPoint2D {
    /// Builds a 2D blend point.
    #[must_use]
    pub fn new(x: f64, y: f64, tree: BlendTree) -> Self {
        Self { x, y, tree }
    }
}

/// Read-only inputs for [`BlendTree::sample`].
#[derive(Clone, Copy, Debug)]
pub struct BlendContext<'a> {
    /// Clip registry (clip name to clip).
    pub clips: &'a BTreeMap<String, AnimationClip>,
    /// Parameter map used by `Blend1D` nodes.
    pub parameters: &'a BTreeMap<String, ParameterValue>,
    /// Layer time in nanoseconds applied to every clip leaf (each leaf maps it
    /// through its own [`LoopMode`]).
    pub time_ns: u64,
}

impl BlendTree {
    /// Builds a [`BlendTree::Clip`] leaf.
    #[must_use]
    pub fn clip(clip: impl Into<String>, loop_mode: LoopMode) -> Self {
        Self::Clip {
            clip: clip.into(),
            loop_mode,
        }
    }

    /// Builds a [`BlendTree::Blend`] node.
    #[must_use]
    pub fn blend(children: Vec<BlendChild>) -> Self {
        Self::Blend { children }
    }

    /// Builds a [`BlendTree::Blend1D`] node.
    #[must_use]
    pub fn blend_1d(parameter: impl Into<String>, points: Vec<BlendPoint>) -> Self {
        Self::Blend1D {
            parameter: parameter.into(),
            points,
        }
    }

    /// Builds a [`BlendTree::Blend2D`] node.
    #[must_use]
    pub fn blend_2d(
        x_parameter: impl Into<String>,
        y_parameter: impl Into<String>,
        points: Vec<BlendPoint2D>,
    ) -> Self {
        Self::Blend2D {
            x_parameter: x_parameter.into(),
            y_parameter: y_parameter.into(),
            points,
        }
    }

    /// Validates the tree shape, names, point ordering, weights and limits.
    ///
    /// Does not check whether clips are registered or whether `Blend1D`
    /// parameters are set — those are sample-time errors. See the module
    /// documentation for the full rule list.
    pub fn validate(&self) -> Result<(), AnimError> {
        let mut nodes = 0usize;
        validate_node(self, 1, &mut nodes)
    }

    /// Validates and samples the tree with `context`.
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`], [`AnimError::InvalidBlendTree`],
    ///   [`AnimError::LimitExceeded`]: the tree fails [`Self::validate`].
    /// - [`AnimError::UnknownClip`]: a contributing leaf names an unregistered
    ///   clip.
    /// - [`AnimError::UnknownParameter`]: a contributing `Blend1D` node names
    ///   an unset parameter.
    /// - [`AnimError::InvalidParameter`]: a contributing `Blend1D` parameter
    ///   is not a finite `Float`.
    pub fn sample(&self, context: &BlendContext<'_>) -> Result<ClipPose, AnimError> {
        self.validate()?;
        sample_node(self, context)
    }
}

fn validate_node(tree: &BlendTree, depth: usize, nodes: &mut usize) -> Result<(), AnimError> {
    if depth > MAX_BLEND_DEPTH {
        return Err(AnimError::LimitExceeded {
            what: "blend tree depth",
            limit: MAX_BLEND_DEPTH,
            actual: depth,
        });
    }
    *nodes += 1;
    if *nodes > MAX_BLEND_NODES {
        return Err(AnimError::LimitExceeded {
            what: "blend tree nodes",
            limit: MAX_BLEND_NODES,
            actual: *nodes,
        });
    }
    match tree {
        BlendTree::Clip { clip, .. } => validate_name("clip name", clip),
        BlendTree::Blend { children } => {
            if children.len() < 2 {
                return Err(AnimError::InvalidBlendTree(format!(
                    "a Blend node requires at least 2 children, found {}",
                    children.len()
                )));
            }
            if children.len() > MAX_BLEND_CHILDREN {
                return Err(AnimError::LimitExceeded {
                    what: "blend children",
                    limit: MAX_BLEND_CHILDREN,
                    actual: children.len(),
                });
            }
            for child in children {
                if child.weight_q16 < 0 {
                    return Err(AnimError::InvalidBlendTree(format!(
                        "blend child weight_q16 must be non-negative, got {}",
                        child.weight_q16
                    )));
                }
                validate_node(&child.tree, depth + 1, nodes)?;
            }
            Ok(())
        }
        BlendTree::Blend1D { parameter, points } => {
            validate_name("parameter name", parameter)?;
            if points.is_empty() {
                return Err(AnimError::InvalidBlendTree(
                    "a Blend1D node requires at least one point".to_owned(),
                ));
            }
            if points.len() > MAX_BLEND_POINTS {
                return Err(AnimError::LimitExceeded {
                    what: "blend points",
                    limit: MAX_BLEND_POINTS,
                    actual: points.len(),
                });
            }
            let mut previous: Option<f64> = None;
            for point in points {
                if !point.at.is_finite() {
                    return Err(AnimError::InvalidBlendTree(format!(
                        "blend point value {} must be finite",
                        point.at
                    )));
                }
                if let Some(previous_at) = previous {
                    if point.at <= previous_at {
                        return Err(AnimError::InvalidBlendTree(format!(
                            "blend points must be strictly ascending, found {previous_at} followed by {}",
                            point.at
                        )));
                    }
                }
                previous = Some(point.at);
                validate_node(&point.tree, depth + 1, nodes)?;
            }
            Ok(())
        }
        BlendTree::Blend2D {
            x_parameter,
            y_parameter,
            points,
        } => {
            validate_name("parameter name", x_parameter)?;
            validate_name("parameter name", y_parameter)?;
            if points.is_empty() {
                return Err(AnimError::InvalidBlendTree(
                    "a Blend2D node requires at least one point".to_owned(),
                ));
            }
            if points.len() > MAX_BLEND_2D_POINTS {
                return Err(AnimError::LimitExceeded {
                    what: "blend 2D points",
                    limit: MAX_BLEND_2D_POINTS,
                    actual: points.len(),
                });
            }
            for (index, point) in points.iter().enumerate() {
                if !point.x.is_finite() || !point.y.is_finite() {
                    return Err(AnimError::InvalidBlendTree(format!(
                        "blend 2D point ({}, {}) must have finite coordinates",
                        point.x, point.y
                    )));
                }
                for earlier in &points[..index] {
                    if earlier.x == point.x && earlier.y == point.y {
                        return Err(AnimError::InvalidBlendTree(format!(
                            "duplicate blend 2D point at ({}, {})",
                            point.x, point.y
                        )));
                    }
                }
                validate_node(&point.tree, depth + 1, nodes)?;
            }
            Ok(())
        }
    }
}

fn sample_node(tree: &BlendTree, context: &BlendContext<'_>) -> Result<ClipPose, AnimError> {
    match tree {
        BlendTree::Clip { clip, loop_mode } => {
            let Some(animation_clip) = context.clips.get(clip) else {
                return Err(AnimError::UnknownClip(clip.clone()));
            };
            animation_clip.sample(context.time_ns, *loop_mode)
        }
        BlendTree::Blend { children } => {
            let weight_sum: i64 = children
                .iter()
                .map(|child| i64::from(child.weight_q16))
                .sum();
            let mut weighted: Vec<(f64, ClipPose)> = Vec::new();
            if weight_sum == 0 {
                let share = 1.0 / children.len() as f64;
                for child in children {
                    weighted.push((share, sample_node(&child.tree, context)?));
                }
            } else {
                for child in children {
                    if child.weight_q16 <= 0 {
                        continue;
                    }
                    let pose = sample_node(&child.tree, context)?;
                    weighted.push((f64::from(child.weight_q16), pose));
                }
            }
            blend_weighted_poses(&weighted)
        }
        BlendTree::Blend1D { parameter, points } => {
            let Some(value) = context.parameters.get(parameter) else {
                return Err(AnimError::UnknownParameter(parameter.clone()));
            };
            let ParameterValue::Float(value) = value else {
                return Err(AnimError::InvalidParameter {
                    name: parameter.clone(),
                    reason: format!(
                        "a Blend1D node requires a Float parameter, found {}",
                        value.kind()
                    ),
                });
            };
            let value = *value;
            if !value.is_finite() {
                return Err(AnimError::InvalidParameter {
                    name: parameter.clone(),
                    reason: format!("Blend1D parameter float {value} must be finite"),
                });
            }
            let Some(first) = points.first() else {
                return Err(AnimError::InvalidBlendTree(
                    "a Blend1D node requires at least one point".to_owned(),
                ));
            };
            if value <= first.at {
                return sample_node(&first.tree, context);
            }
            let Some(last) = points.last() else {
                return Err(AnimError::InvalidBlendTree(
                    "a Blend1D node requires at least one point".to_owned(),
                ));
            };
            if value >= last.at {
                return sample_node(&last.tree, context);
            }
            for pair in points.windows(2) {
                let (Some(left), Some(right)) = (pair.first(), pair.get(1)) else {
                    continue;
                };
                if value < right.at {
                    if value == left.at {
                        return sample_node(&left.tree, context);
                    }
                    let progress = (value - left.at) / (right.at - left.at);
                    let left_pose = sample_node(&left.tree, context)?;
                    let right_pose = sample_node(&right.tree, context)?;
                    return blend_poses(&left_pose, &right_pose, progress);
                }
            }
            sample_node(&last.tree, context)
        }
        BlendTree::Blend2D {
            x_parameter,
            y_parameter,
            points,
        } => {
            let x = sample_float_parameter(context, x_parameter, "Blend2D")?;
            let y = sample_float_parameter(context, y_parameter, "Blend2D")?;
            for point in points {
                if point.x == x && point.y == y {
                    return sample_node(&point.tree, context);
                }
            }
            let mut raw_weights: Vec<f64> = Vec::with_capacity(points.len());
            let mut total = 0.0f64;
            for point in points {
                let dx = point.x - x;
                let dy = point.y - y;
                let dist_sq = dx * dx + dy * dy;
                let weight = if dist_sq.is_finite() {
                    1.0 / (dist_sq + BLEND2D_DISTANCE_EPSILON)
                } else {
                    0.0
                };
                raw_weights.push(weight);
                total += weight;
            }
            let mut weighted: Vec<(f64, ClipPose)> = Vec::new();
            if total > 0.0 && total.is_finite() {
                for (point, weight) in points.iter().zip(raw_weights) {
                    if weight <= 0.0 {
                        continue;
                    }
                    let pose = sample_node(&point.tree, context)?;
                    weighted.push((weight / total, pose));
                }
            } else {
                // Every squared distance overflowed: share equally.
                let share = 1.0 / points.len() as f64;
                for point in points {
                    let pose = sample_node(&point.tree, context)?;
                    weighted.push((share, pose));
                }
            }
            blend_weighted_poses(&weighted)
        }
    }
}

/// Reads a finite `Float` parameter for a `Blend1D`/`Blend2D` node.
fn sample_float_parameter(
    context: &BlendContext<'_>,
    parameter: &str,
    node: &'static str,
) -> Result<f64, AnimError> {
    let Some(value) = context.parameters.get(parameter) else {
        return Err(AnimError::UnknownParameter(parameter.to_owned()));
    };
    let ParameterValue::Float(value) = value else {
        return Err(AnimError::InvalidParameter {
            name: parameter.to_owned(),
            reason: format!(
                "a {node} node requires a Float parameter, found {}",
                value.kind()
            ),
        });
    };
    let value = *value;
    if !value.is_finite() {
        return Err(AnimError::InvalidParameter {
            name: parameter.to_owned(),
            reason: format!("{node} parameter float {value} must be finite"),
        });
    }
    Ok(value)
}

/// Left-folds pairwise crossfade blends over `(weight, pose)` entries.
///
/// Entries must have strictly positive weights. An empty slice yields an
/// empty pose.
pub(crate) fn blend_weighted_poses(weighted: &[(f64, ClipPose)]) -> Result<ClipPose, AnimError> {
    let mut iter = weighted.iter();
    let Some((first_weight, first_pose)) = iter.next() else {
        return Ok(ClipPose::new());
    };
    let mut accumulated = first_pose.clone();
    let mut accumulated_weight = *first_weight;
    for (weight, pose) in iter {
        let total = accumulated_weight + *weight;
        if total <= 0.0 || !total.is_finite() {
            return Err(AnimError::Invariant(
                "blend weights must sum to a positive finite value".to_owned(),
            ));
        }
        accumulated = blend_poses(&accumulated, pose, *weight / total)?;
        accumulated_weight = total;
    }
    Ok(accumulated)
}

/// Pure helper that samples `tree` against `clips` at `time_ns` with
/// `params`.
///
/// Equivalent to building a [`BlendContext`] and calling
/// [`BlendTree::sample`]; exposed for tests and tools that keep their own clip
/// and parameter maps.
pub fn sample_blend_tree(
    tree: &BlendTree,
    clips: &BTreeMap<String, AnimationClip>,
    time_ns: u64,
    params: &BTreeMap<String, ParameterValue>,
) -> Result<ClipPose, AnimError> {
    let context = BlendContext {
        clips,
        parameters: params,
        time_ns,
    };
    tree.sample(&context)
}
