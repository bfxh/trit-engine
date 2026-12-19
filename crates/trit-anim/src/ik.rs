//! IK metadata and solver: validated inverse-kinematics chain descriptions
//! stored alongside animations, checked against a scene and round-tripped as
//! deterministic text, plus a pure FABRIK solver ([`solve_ik_chain`],
//! [`solve_ik_chain_scene`]).
//!
//! # Model
//!
//! An [`IkChain`] names a chain (`1..=64` bytes, no control characters, unique
//! within one [`IkMetadata`]), a non-zero `root` entity, an ordered list of
//! `joints` (`2..=[`MAX_IK_JOINTS_PER_CHAIN`]` distinct non-zero entities), the
//! `effector` entity, an optional `pole` target, a blend `weight` in
//! `0.0..=1.0` (finite `f32`), an `iterations` count in
//! `1..=[`MAX_IK_ITERATIONS`]` and a non-negative `tolerance_mm`.
//!
//! Validation rules for one chain ([`IkChain::validate`]):
//!
//! - the name follows the shared name rule;
//! - `root`, every joint, `effector` and `pole` (when present) are non-zero;
//! - `joints` has between 2 and [`MAX_IK_JOINTS_PER_CHAIN`] entries with no
//!   duplicates;
//! - `effector` must be the **last** element of `joints`;
//! - `pole`, when present, must differ from `root` and must not be one of the
//!   `joints`;
//! - `weight` is finite and lies in `0.0..=1.0`;
//! - `iterations` lies in `1..=[`MAX_IK_ITERATIONS`]`.
//!
//! [`IkMetadata`] holds between 0 and [`MAX_IK_CHAINS`] chains with unique
//! names and at most [`MAX_IK_JOINTS`] joints in total across all chains.
//! [`IkMetadata::add_chain`] validates the chain, uniqueness and all limits
//! before inserting, so a failed call leaves the metadata unchanged.
//! `chains` is public so callers can edit the list directly; call
//! [`IkMetadata::validate`] afterwards to re-check every rule (including
//! totals and duplicate names).
//!
//! # Scene checks
//!
//! - [`IkMetadata::validate_scene`] validates the metadata and then checks
//!   that `root`, every joint, `effector` and `pole` exist in the scene. It
//!   does **not** require any hierarchy shape.
//! - [`IkMetadata::validate_scene_hierarchy`] additionally checks, for each
//!   chain, that `root` is an ancestor of the first joint (or the first joint
//!   itself) and that every joint is an ancestor of the next joint along
//!   `Scene::parent` links. Intermediate entities between two listed joints
//!   are allowed; `effector` is the last joint by definition.
//!
//! # Text format (`trit-anim-ik 1`)
//!
//! ```text
//! trit-anim-ik 1
//! chain "<escaped name>"
//! root <entity>
//! effector <entity>
//! pole none | pole <entity>
//! weight <canonical f32>
//! iterations <u16>
//! tolerance_mm <u32>
//! joints <j0> <j1> ...
//! end
//! ```
//!
//! Chains appear in stored order and the seven fields of every block appear
//! exactly once in the order shown. Names use the shared string escaping,
//! entity identifiers and numbers are canonical decimal (`u64`, `u16`, `u32`,
//! canonical `f32` where the parsed value must render back to the same
//! token), and one optional trailing newline is accepted; output always ends
//! with one newline. Parsing is strict: unknown fields, missing or reordered
//! fields, trailing data, limit violations and semantic rule violations are
//! rejected with a 1-based line number (or 0 for document-wide failures), and
//! a failed parse never returns partial metadata. Documents larger than
//! [`MAX_IK_TEXT_BYTES`] are rejected.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use trit_scene::{EntityId, Scene};

use crate::clip::validate_name;
use crate::codec::{
    canonical_f32, document_lines_with_limit, parse_canonical_bounded_u64, parse_canonical_f32,
    parse_canonical_u64, parse_entity_token, parse_error, parse_name_token, push_escaped_string,
    split_tokens,
}; // canonical u64 is used for `iterations`
use crate::error::AnimError;

/// Version number in the IK text header.
pub const IK_FORMAT_VERSION: u32 = 1;
/// Exact IK text header line.
pub const IK_HEADER: &str = "trit-anim-ik 1";
/// Maximum number of chains in one [`IkMetadata`].
pub const MAX_IK_CHAINS: usize = 64;
/// Maximum number of joints in one [`IkChain`].
pub const MAX_IK_JOINTS_PER_CHAIN: usize = 64;
/// Maximum total number of joints across all chains of one [`IkMetadata`].
pub const MAX_IK_JOINTS: usize = 256;
/// Minimum IK solver iterations per chain.
pub const MIN_IK_ITERATIONS: u16 = 1;
/// Maximum IK solver iterations per chain.
pub const MAX_IK_ITERATIONS: u16 = 64;
/// Default IK solver iterations used by [`IkChain::new`].
pub const DEFAULT_IK_ITERATIONS: u16 = 16;
/// Maximum accepted size of one IK metadata text document (256 KiB).
pub const MAX_IK_TEXT_BYTES: usize = 256 * 1024;
/// Default IK tolerance in millimetres used by [`IkChain::new`].
pub const DEFAULT_IK_TOLERANCE_MM: u32 = 1;

/// Description of one IK chain (metadata only, no solver).
#[derive(Clone, Debug, PartialEq)]
pub struct IkChain {
    /// Chain name (1 to 64 bytes, no control characters, unique in metadata).
    pub name: String,
    /// Non-zero root entity anchoring the chain.
    pub root: EntityId,
    /// Joint entities from root-most to effector-most; 2 to
    /// [`MAX_IK_JOINTS_PER_CHAIN`] distinct non-zero entities, with `effector`
    /// as the last entry.
    pub joints: Vec<EntityId>,
    /// Effector entity; must equal the last element of `joints`.
    pub effector: EntityId,
    /// Optional pole target; must be non-zero, differ from `root` and not be
    /// one of the `joints`.
    pub pole: Option<EntityId>,
    /// Blend weight in `0.0..=1.0`; must be finite.
    pub weight: f32,
    /// Solver iteration count in `1..=[`MAX_IK_ITERATIONS`]`.
    pub iterations: u16,
    /// Solver tolerance in millimetres (non-negative).
    pub tolerance_mm: u32,
}

impl IkChain {
    /// Builds a chain with default `pole = None`, `weight = 1.0`,
    /// `iterations = DEFAULT_IK_ITERATIONS` (16) and `tolerance_mm = 1`.
    /// The chain is not validated until [`IkChain::validate`] or
    /// [`IkMetadata::add_chain`] is called.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        root: EntityId,
        joints: Vec<EntityId>,
        effector: EntityId,
    ) -> Self {
        Self {
            name: name.into(),
            root,
            joints,
            effector,
            pole: None,
            weight: 1.0,
            iterations: DEFAULT_IK_ITERATIONS,
            tolerance_mm: DEFAULT_IK_TOLERANCE_MM,
        }
    }

    /// Returns this chain with `pole` set.
    #[must_use]
    pub fn with_pole(mut self, pole: EntityId) -> Self {
        self.pole = Some(pole);
        self
    }

    /// Returns this chain with `weight` set.
    #[must_use]
    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = weight;
        self
    }

    /// Returns this chain with `iterations` set.
    #[must_use]
    pub fn with_iterations(mut self, iterations: u16) -> Self {
        self.iterations = iterations;
        self
    }

    /// Returns this chain with `tolerance_mm` set.
    #[must_use]
    pub fn with_tolerance_mm(mut self, tolerance_mm: u32) -> Self {
        self.tolerance_mm = tolerance_mm;
        self
    }

    /// Validates every rule of the chain (see the module documentation).
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`]: the chain name violates the shared name
    ///   rule.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_IK_JOINTS_PER_CHAIN`]
    ///   joints.
    /// - [`AnimError::InvalidIk`]: zero entities, too few joints, duplicate
    ///   joints, a mismatched `effector`, an invalid `pole`, a non-finite or
    ///   out-of-range `weight` or an out-of-range `iterations`.
    pub fn validate(&self) -> Result<(), AnimError> {
        validate_name("IK chain name", &self.name)?;
        if !self.root.is_valid() {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: root entity must be non-zero",
                self.name
            )));
        }
        if self.joints.len() < 2 {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: at least 2 joints are required, found {}",
                self.name,
                self.joints.len()
            )));
        }
        if self.joints.len() > MAX_IK_JOINTS_PER_CHAIN {
            return Err(AnimError::LimitExceeded {
                what: "IK chain joints",
                limit: MAX_IK_JOINTS_PER_CHAIN,
                actual: self.joints.len(),
            });
        }
        let mut seen: BTreeSet<EntityId> = BTreeSet::new();
        for &joint in &self.joints {
            if !joint.is_valid() {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: joint entities must be non-zero",
                    self.name
                )));
            }
            if !seen.insert(joint) {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: duplicate joint entity {joint}",
                    self.name
                )));
            }
        }
        if !self.effector.is_valid() {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: effector entity must be non-zero",
                self.name
            )));
        }
        if self.joints.last() != Some(&self.effector) {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: effector {} must be the last joint (last joint is {})",
                self.name,
                self.effector,
                self.joints
                    .last()
                    .map_or_else(|| "none".to_owned(), |id| id.to_string())
            )));
        }
        if let Some(pole) = self.pole {
            if !pole.is_valid() {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: pole entity must be non-zero",
                    self.name
                )));
            }
            if pole == self.root {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: pole {pole} must differ from the root entity",
                    self.name
                )));
            }
            if seen.contains(&pole) {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: pole {pole} must not be one of the joints",
                    self.name
                )));
            }
        }
        if !self.weight.is_finite() || !(0.0..=1.0).contains(&self.weight) {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: weight {} must be finite and within 0..=1",
                self.name, self.weight
            )));
        }
        if self.iterations < MIN_IK_ITERATIONS || self.iterations > MAX_IK_ITERATIONS {
            return Err(AnimError::InvalidIk(format!(
                "chain {:?}: iterations {} must be in {MIN_IK_ITERATIONS}..={MAX_IK_ITERATIONS}",
                self.name, self.iterations
            )));
        }
        Ok(())
    }
}

/// A list of IK chain descriptions with validation and deterministic text
/// serialization.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IkMetadata {
    /// Chains in stored (registration) order.
    pub chains: Vec<IkChain>,
}

impl IkMetadata {
    /// Creates empty metadata with no chains.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// All chains in stored order.
    #[must_use]
    pub fn chains(&self) -> &[IkChain] {
        &self.chains
    }

    /// Validates and appends a chain at the end of the list.
    ///
    /// # Errors
    ///
    /// - Chain validation errors from [`IkChain::validate`].
    /// - [`AnimError::InvalidIk`]: another chain already uses the same name.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_IK_CHAINS`] chains or
    ///   more than [`MAX_IK_JOINTS`] joints in total.
    ///
    /// All checks happen before insertion, so a failed call leaves the
    /// metadata unchanged.
    pub fn add_chain(&mut self, chain: IkChain) -> Result<(), AnimError> {
        chain.validate()?;
        if self
            .chains
            .iter()
            .any(|existing| existing.name == chain.name)
        {
            return Err(AnimError::InvalidIk(format!(
                "duplicate IK chain name {:?}",
                chain.name
            )));
        }
        if self.chains.len() >= MAX_IK_CHAINS {
            return Err(AnimError::LimitExceeded {
                what: "IK chains",
                limit: MAX_IK_CHAINS,
                actual: self.chains.len() + 1,
            });
        }
        let total = self.total_joints().saturating_add(chain.joints.len());
        if total > MAX_IK_JOINTS {
            return Err(AnimError::LimitExceeded {
                what: "IK joints",
                limit: MAX_IK_JOINTS,
                actual: total,
            });
        }
        self.chains.push(chain);
        Ok(())
    }

    /// Removes and returns the chain named `name`, if any. Remaining chains
    /// keep their order.
    pub fn remove_chain(&mut self, name: &str) -> Option<IkChain> {
        let index = self.chains.iter().position(|chain| chain.name == name)?;
        Some(self.chains.remove(index))
    }

    /// Looks up a chain by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&IkChain> {
        self.chains.iter().find(|chain| chain.name == name)
    }

    /// Number of chains.
    #[must_use]
    pub fn len(&self) -> usize {
        self.chains.len()
    }

    /// Whether there are no chains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chains.is_empty()
    }

    /// Total number of joints across all chains (saturating).
    #[must_use]
    pub fn total_joints(&self) -> usize {
        self.chains
            .iter()
            .fold(0usize, |sum, chain| sum.saturating_add(chain.joints.len()))
    }

    /// Re-checks every rule of the metadata: chain count, total joints,
    /// duplicate names and every chain's own rules.
    pub fn validate(&self) -> Result<(), AnimError> {
        if self.chains.len() > MAX_IK_CHAINS {
            return Err(AnimError::LimitExceeded {
                what: "IK chains",
                limit: MAX_IK_CHAINS,
                actual: self.chains.len(),
            });
        }
        let total = self.total_joints();
        if total > MAX_IK_JOINTS {
            return Err(AnimError::LimitExceeded {
                what: "IK joints",
                limit: MAX_IK_JOINTS,
                actual: total,
            });
        }
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for chain in &self.chains {
            chain.validate()?;
            if !names.insert(chain.name.as_str()) {
                return Err(AnimError::InvalidIk(format!(
                    "duplicate IK chain name {:?}",
                    chain.name
                )));
            }
        }
        Ok(())
    }

    /// Validates the metadata and checks that every referenced entity exists
    /// in `scene`.
    ///
    /// The hierarchy is not inspected; use
    /// [`IkMetadata::validate_scene_hierarchy`] for the optional ancestor
    /// checks.
    ///
    /// # Errors
    ///
    /// - Metadata validation errors from [`IkMetadata::validate`].
    /// - [`AnimError::InvalidIk`]: a chain references an entity that is not
    ///   present in `scene`.
    pub fn validate_scene(&self, scene: &Scene) -> Result<(), AnimError> {
        self.validate()?;
        for chain in &self.chains {
            ensure_entity(scene, chain, chain.root, "root")?;
            for &joint in &chain.joints {
                ensure_entity(scene, chain, joint, "joint")?;
            }
            ensure_entity(scene, chain, chain.effector, "effector")?;
            if let Some(pole) = chain.pole {
                ensure_entity(scene, chain, pole, "pole")?;
            }
        }
        Ok(())
    }

    /// Validates the metadata, checks that every referenced entity exists in
    /// `scene` (like [`IkMetadata::validate_scene`]) and additionally checks
    /// the joint hierarchy:
    ///
    /// - `root` must be the first joint itself or an ancestor of it along
    ///   `Scene::parent` links;
    /// - every joint `joints[i]` must be an ancestor of `joints[i + 1]` along
    ///   `Scene::parent` links (intermediate entities are allowed).
    ///
    /// # Errors
    ///
    /// - Scene/metadata errors from [`IkMetadata::validate_scene`].
    /// - [`AnimError::InvalidIk`]: a hierarchy rule is violated (the message
    ///   names the chain and the two entities).
    pub fn validate_scene_hierarchy(&self, scene: &Scene) -> Result<(), AnimError> {
        self.validate_scene(scene)?;
        for chain in &self.chains {
            let Some(first) = chain.joints.first() else {
                continue;
            };
            if !is_ancestor_or_self(scene, chain.root, *first) {
                return Err(AnimError::InvalidIk(format!(
                    "chain {:?}: root {} is not an ancestor of first joint {first}",
                    chain.name, chain.root
                )));
            }
            for pair in chain.joints.windows(2) {
                let (Some(ancestor), Some(descendant)) = (pair.first(), pair.get(1)) else {
                    continue;
                };
                if !is_ancestor_or_self(scene, *ancestor, *descendant) {
                    return Err(AnimError::InvalidIk(format!(
                        "chain {:?}: joint {ancestor} is not an ancestor of joint {descendant}",
                        chain.name
                    )));
                }
            }
        }
        Ok(())
    }

    /// Serializes the metadata deterministically as `trit-anim-ik 1` text.
    ///
    /// Chains are written in stored order and the output always ends with a
    /// newline. This method cannot fail; use [`IkMetadata::try_to_text`] to
    /// enforce [`MAX_IK_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(IK_HEADER);
        out.push('\n');
        for chain in &self.chains {
            out.push_str("chain ");
            push_escaped_string(&chain.name, &mut out);
            out.push('\n');
            let _ = writeln!(out, "root {}", chain.root);
            let _ = writeln!(out, "effector {}", chain.effector);
            match chain.pole {
                Some(pole) => {
                    let _ = writeln!(out, "pole {pole}");
                }
                None => out.push_str("pole none\n"),
            }
            let _ = writeln!(out, "weight {}", canonical_f32(chain.weight));
            let _ = writeln!(out, "iterations {}", chain.iterations);
            let _ = writeln!(out, "tolerance_mm {}", chain.tolerance_mm);
            out.push_str("joints");
            for joint in &chain.joints {
                let _ = write!(out, " {joint}");
            }
            out.push_str("\nend\n");
        }
        out
    }

    /// Like [`IkMetadata::to_text`], but rejects output larger than
    /// [`MAX_IK_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_IK_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_IK_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses `trit-anim-ik 1` text strictly.
    ///
    /// Every metadata and chain rule plus the canonical grammar is enforced;
    /// failures report a 1-based line number (or 0 for document-wide
    /// failures) and never return partial metadata.
    pub fn from_text(text: &str) -> Result<IkMetadata, AnimError> {
        let lines = document_lines_with_limit(text, MAX_IK_TEXT_BYTES)?;
        if lines.first().copied() != Some(IK_HEADER) {
            return Err(parse_error(1, format!("expected header {IK_HEADER:?}")));
        }
        let mut metadata = IkMetadata::new();
        let mut index = 1usize;
        while index < lines.len() {
            let chain_line = index + 1;
            let tokens = split_tokens(lines[index], chain_line)?;
            if tokens.len() != 2 || tokens.first().copied() != Some("chain") {
                return Err(parse_error(
                    chain_line,
                    format!("expected `chain \"<name>\"`, found {:?}", lines[index]),
                ));
            }
            let name = parse_name_token(tokens[1], chain_line, "IK chain name")?;
            index += 1;

            let root = parse_entity_field(&lines, &mut index, "root", chain_line)?;
            let effector = parse_entity_field(&lines, &mut index, "effector", chain_line)?;
            let pole = parse_pole_field(&lines, &mut index, chain_line)?;
            let weight = parse_f32_field(&lines, &mut index, "weight", chain_line)?;
            let iterations = parse_iterations_field(&lines, &mut index, chain_line)?;
            let tolerance_mm = parse_tolerance_field(&lines, &mut index, chain_line)?;
            let joints = parse_joints_field(&lines, &mut index, chain_line)?;

            let (end_line, end_text) = take_line(&lines, &mut index, chain_line)?;
            if end_text != "end" {
                return Err(parse_error(
                    end_line,
                    format!("expected `end`, found {end_text:?}"),
                ));
            }

            let chain = IkChain {
                name,
                root,
                joints,
                effector,
                pole,
                weight,
                iterations,
                tolerance_mm,
            };
            metadata
                .add_chain(chain)
                .map_err(|error| parse_error(chain_line, error.to_string()))?;
        }
        Ok(metadata)
    }
}

fn ensure_entity(
    scene: &Scene,
    chain: &IkChain,
    entity: EntityId,
    role: &str,
) -> Result<(), AnimError> {
    if scene.contains(entity) {
        Ok(())
    } else {
        Err(AnimError::InvalidIk(format!(
            "chain {:?}: {role} entity {entity} does not exist in the scene",
            chain.name
        )))
    }
}

fn is_ancestor_or_self(scene: &Scene, ancestor: EntityId, node: EntityId) -> bool {
    let mut current = Some(node);
    for _ in 0..=scene.len() {
        match current {
            Some(id) if id == ancestor => return true,
            Some(id) => current = scene.parent(id),
            None => return false,
        }
    }
    false
}

fn take_line<'a>(
    lines: &[&'a str],
    index: &mut usize,
    chain_line: usize,
) -> Result<(usize, &'a str), AnimError> {
    if *index >= lines.len() {
        return Err(parse_error(
            chain_line,
            "unterminated chain block (missing end)",
        ));
    }
    let line_no = *index + 1;
    let line = lines[*index];
    *index += 1;
    Ok((line_no, line))
}

fn starts_with_keyword(line: &str, keyword: &str) -> bool {
    line.strip_prefix(keyword)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

fn take_tokens<'a>(
    lines: &[&'a str],
    index: &mut usize,
    chain_line: usize,
    keyword: &str,
) -> Result<(usize, Vec<&'a str>), AnimError> {
    let (line_no, line) = take_line(lines, index, chain_line)?;
    if !starts_with_keyword(line, keyword) {
        return Err(parse_error(
            line_no,
            format!("expected `{keyword}`, found {line:?}"),
        ));
    }
    let tokens = split_tokens(line, line_no)?;
    Ok((line_no, tokens))
}

fn parse_entity_field(
    lines: &[&str],
    index: &mut usize,
    keyword: &str,
    chain_line: usize,
) -> Result<EntityId, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, keyword)?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            format!("{keyword} line needs exactly `<entity>`"),
        ));
    }
    parse_entity_token(tokens[1], line_no, keyword)
}

fn parse_pole_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<Option<EntityId>, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "pole")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            "pole line needs exactly `none` or `<entity>`",
        ));
    }
    if tokens[1] == "none" {
        Ok(None)
    } else {
        parse_entity_token(tokens[1], line_no, "pole").map(Some)
    }
}

fn parse_f32_field(
    lines: &[&str],
    index: &mut usize,
    keyword: &str,
    chain_line: usize,
) -> Result<f32, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, keyword)?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            format!("{keyword} line needs exactly one value"),
        ));
    }
    parse_canonical_f32(tokens[1], line_no, keyword)
}

fn parse_iterations_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<u16, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "iterations")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            "iterations line needs exactly one value",
        ));
    }
    let value = parse_canonical_u64(tokens[1], line_no, "iterations")?;
    if !(u64::from(MIN_IK_ITERATIONS)..=u64::from(MAX_IK_ITERATIONS)).contains(&value) {
        return Err(parse_error(
            line_no,
            format!("iterations {value} must be in {MIN_IK_ITERATIONS}..={MAX_IK_ITERATIONS}"),
        ));
    }
    u16::try_from(value).map_err(|_| parse_error(line_no, "iterations is out of range"))
}

fn parse_tolerance_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<u32, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "tolerance_mm")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            "tolerance_mm line needs exactly one value",
        ));
    }
    let value =
        parse_canonical_bounded_u64(tokens[1], line_no, "tolerance_mm", u64::from(u32::MAX))?;
    u32::try_from(value).map_err(|_| parse_error(line_no, "tolerance_mm is out of range"))
}

fn parse_joints_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<Vec<EntityId>, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "joints")?;
    let count = tokens.len() - 1;
    if count > MAX_IK_JOINTS_PER_CHAIN {
        return Err(parse_error(
            line_no,
            format!("joints count {count} exceeds the limit of {MAX_IK_JOINTS_PER_CHAIN}"),
        ));
    }
    let mut joints = Vec::with_capacity(count);
    for token in &tokens[1..] {
        joints.push(parse_entity_token(token, line_no, "joint")?);
    }
    Ok(joints)
}

// ---------------------------------------------------------------------------
// FABRIK inverse-kinematics solver
// ---------------------------------------------------------------------------

/// Result of solving one [`IkChain`] in world millimetres.
#[derive(Clone, Debug, PartialEq)]
pub struct IkSolution {
    /// Solved joint positions in world millimetres, in chain order
    /// (`joints[0]` is the root-most joint, the last entry is the effector).
    pub joint_positions_mm: Vec<[f64; 3]>,
    /// FABRIK iterations performed (`0` when the chain is unreachable and
    /// stretched straight, or when `weight == 0`).
    pub iterations: u16,
    /// Remaining distance between the final effector position and the target.
    pub error_mm: f64,
    /// Whether `error_mm <= tolerance_mm` on the returned (weighted) pose.
    pub reached: bool,
}

type V3 = [f64; 3];

fn sub3(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add3(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot3(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3(a: V3) -> f64 {
    dot3(a, a).sqrt()
}

fn normalize3(a: V3, fallback: V3) -> V3 {
    let length = len3(a);
    if length > 1.0e-9 && length.is_finite() {
        scale3(a, 1.0 / length)
    } else {
        fallback
    }
}

fn finite3(a: V3) -> bool {
    a[0].is_finite() && a[1].is_finite() && a[2].is_finite()
}

/// Solves `chain` for `target_mm` using FABRIK over `joint_positions_mm`.
///
/// `joint_positions_mm` must contain one world-space position per
/// `chain.joints` entry (root-most first, effector last). Bone lengths are
/// taken from those initial positions and preserved exactly by the solver.
/// `pole_mm` (optional) rotates the intermediate joints around the
/// root→effector axis so the chain bends toward the pole without changing any
/// segment length or endpoint. `chain.weight` blends the solved pose back
/// toward the input positions (`0` returns the input unchanged, `1` uses the
/// solved pose), and `reached` is evaluated on the blended result against
/// `chain.tolerance_mm`.
///
/// Unreachable targets stretch the chain straight toward the target from the
/// fixed first joint. Non-finite inputs are rejected with
/// [`AnimError::InvalidIk`].
pub fn solve_ik_chain(
    chain: &IkChain,
    joint_positions_mm: &[[f64; 3]],
    target_mm: [f64; 3],
    pole_mm: Option<[f64; 3]>,
) -> Result<IkSolution, AnimError> {
    chain.validate()?;
    if joint_positions_mm.len() != chain.joints.len() {
        return Err(AnimError::InvalidIk(format!(
            "chain {:?}: expected {} joint positions, got {}",
            chain.name,
            chain.joints.len(),
            joint_positions_mm.len()
        )));
    }
    if !finite3(target_mm) || joint_positions_mm.iter().any(|point| !finite3(*point)) {
        return Err(AnimError::InvalidIk(format!(
            "chain {:?}: joint positions and target must be finite",
            chain.name
        )));
    }
    if pole_mm.is_some_and(|pole| !finite3(pole)) {
        return Err(AnimError::InvalidIk(format!(
            "chain {:?}: pole target must be finite",
            chain.name
        )));
    }
    let original = joint_positions_mm.to_vec();
    let count = original.len();
    let tolerance = f64::from(chain.tolerance_mm);
    if chain.weight <= 0.0 {
        let error = len3(sub3(original[count - 1], target_mm));
        return Ok(IkSolution {
            joint_positions_mm: original,
            iterations: 0,
            error_mm: error,
            reached: error <= tolerance,
        });
    }

    let mut lengths = Vec::with_capacity(count - 1);
    for pair in original.windows(2) {
        lengths.push(len3(sub3(pair[1], pair[0])));
    }
    let total_length: f64 = lengths.iter().sum();
    let root = original[0];
    let mut points = original.clone();
    let mut iterations = 0u16;

    let root_to_target = sub3(target_mm, root);
    if total_length <= len3(root_to_target) || count == 1 {
        let direction = normalize3(root_to_target, [0.0, 1.0, 0.0]);
        for index in 1..count {
            points[index] = add3(points[index - 1], scale3(direction, lengths[index - 1]));
        }
        iterations = 0;
    } else {
        for _ in 0..chain.iterations {
            // Backward pass: pin the effector to the target.
            points[count - 1] = target_mm;
            for index in (0..count - 1).rev() {
                let direction = normalize3(sub3(points[index], points[index + 1]), [0.0, 1.0, 0.0]);
                points[index] = add3(points[index + 1], scale3(direction, lengths[index]));
            }
            // Forward pass: pin the root-most joint back to its origin.
            points[0] = root;
            for index in 1..count {
                let direction = normalize3(sub3(points[index], points[index - 1]), [0.0, 1.0, 0.0]);
                points[index] = add3(points[index - 1], scale3(direction, lengths[index - 1]));
            }
            iterations = iterations.saturating_add(1);
            let error = len3(sub3(points[count - 1], target_mm));
            if error <= tolerance {
                break;
            }
        }
    }

    // Pole adjustment: rotate interior joints around the root→effector axis.
    if count >= 3 {
        if let Some(pole) = pole_mm {
            let root_point = points[0];
            let axis = sub3(points[count - 1], root_point);
            let axis_len = len3(axis);
            if axis_len > 1.0e-6 {
                let axis_n = scale3(axis, 1.0 / axis_len);
                let pole_vec = sub3(pole, root_point);
                let pole_perp = sub3(pole_vec, scale3(axis_n, dot3(pole_vec, axis_n)));
                let pole_len = len3(pole_perp);
                if pole_len > 1.0e-6 {
                    let pole_dir = scale3(pole_perp, 1.0 / pole_len);
                    let mut bend = [0.0; 3];
                    for point in &points[1..count - 1] {
                        let rel = sub3(*point, root_point);
                        bend = add3(bend, sub3(rel, scale3(axis_n, dot3(rel, axis_n))));
                    }
                    let bend_len = len3(bend);
                    if bend_len > 1.0e-6 {
                        let bend_dir = scale3(bend, 1.0 / bend_len);
                        let cos_angle = dot3(bend_dir, pole_dir).clamp(-1.0, 1.0);
                        let sin_angle = dot3(cross3(bend_dir, pole_dir), axis_n);
                        let angle = sin_angle.atan2(cos_angle);
                        if angle.abs() > 1.0e-9 {
                            let (sin_a, cos_a) = angle.sin_cos();
                            for point in &mut points[1..count - 1] {
                                let v = sub3(*point, root_point);
                                let rotated = add3(
                                    add3(scale3(v, cos_a), scale3(cross3(axis_n, v), sin_a)),
                                    scale3(axis_n, dot3(axis_n, v) * (1.0 - cos_a)),
                                );
                                *point = add3(root_point, rotated);
                            }
                        }
                    }
                }
            }
        }
    }

    let weight = f64::from(chain.weight).clamp(0.0, 1.0);
    if weight < 1.0 {
        for (point, start) in points.iter_mut().zip(original.iter()) {
            *point = add3(*start, scale3(sub3(*point, *start), weight));
        }
    }
    let error = len3(sub3(points[count - 1], target_mm));
    Ok(IkSolution {
        joint_positions_mm: points,
        iterations,
        error_mm: error,
        reached: error <= tolerance,
    })
}

/// Convenience wrapper that reads the chain joints' world positions from
/// `scene` and solves `chain` toward `target_mm` (world millimetres).
///
/// The chain's pole entity, when present, supplies the pole target from its
/// world position.
pub fn solve_ik_chain_scene(
    scene: &Scene,
    chain: &IkChain,
    target_mm: [i64; 3],
) -> Result<IkSolution, AnimError> {
    chain.validate()?;
    let mut positions = Vec::with_capacity(chain.joints.len());
    for &joint in &chain.joints {
        let transform = scene.world_transform(joint).map_err(|error| {
            AnimError::InvalidIk(format!(
                "chain {:?}: joint {joint} has no world transform: {error}",
                chain.name
            ))
        })?;
        positions.push([
            transform.translation[0] as f64,
            transform.translation[1] as f64,
            transform.translation[2] as f64,
        ]);
    }
    let pole_mm = match chain.pole {
        Some(pole) => {
            let transform = scene.world_transform(pole).map_err(|error| {
                AnimError::InvalidIk(format!(
                    "chain {:?}: pole {pole} has no world transform: {error}",
                    chain.name
                ))
            })?;
            Some([
                transform.translation[0] as f64,
                transform.translation[1] as f64,
                transform.translation[2] as f64,
            ])
        }
        None => None,
    };
    solve_ik_chain(
        chain,
        &positions,
        [
            target_mm[0] as f64,
            target_mm[1] as f64,
            target_mm[2] as f64,
        ],
        pole_mm,
    )
}
