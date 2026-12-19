//! Scene component asset-reference validation.
//!
//! Generic scenes store asset references in ordinary components such as
//! `render.asset` or `asset`. [`validate_scene_assets`] checks the components
//! listed by [`SceneAssetRules`] against a [`RuntimeAssetLibrary`]:
//!
//! - `ComponentValue::Int(value)`:
//!   - `value <= 0` is [`SceneAssetProblem::NonPositive`];
//!   - `value > 0` is looked up in the library's numeric asset id index
//!     (built from `asset_id` artifacts, see [`RuntimeAssetLibrary`]). A
//!     missing mapping is [`SceneAssetProblem::UnknownAsset`].
//! - `ComponentValue::Text(text)`:
//!   - if `text` parses as an `AssetGuid` (32 hex digits or the hyphenated
//!     8-4-4-4-12 form, upper or lower case), the GUID must exist in the
//!     library; otherwise [`SceneAssetProblem::UnknownGuid`];
//!   - else if `text` is a canonical unsigned decimal `u64` (ASCII digits, no
//!     leading zeros except `0` itself), `0` is
//!     [`SceneAssetProblem::NonPositive`] and a positive id is looked up like
//!     an integer;
//!   - anything else (including negative numbers and non-canonical decimals
//!     such as `"007"`) is [`SceneAssetProblem::InvalidText`].
//! - Every other value type (`Bool`, `Float`, `Null`, `Vec3i`, `List`, `Map`)
//!   is [`SceneAssetProblem::InvalidType`] carrying the value's
//!   [`ComponentValue::kind`].
//!
//! Issues are returned in deterministic order: entities ascending by
//! `EntityId`, and within one entity in the order the component names appear
//! in the rules. Components absent from an entity are skipped. The function
//! returns `Err(SceneError)` only when an underlying scene accessor fails
//! (specifically when an entity's built-in `visible` or `transform` component
//! is malformed); asset reference problems are reported as issues, never as
//! `SceneError`.

use std::fmt;

use trit_cook::AssetGuid;
use trit_scene::{validate_component_name, ComponentValue, EntityId, Scene, SceneError};

use crate::runtime_library::RuntimeAssetLibrary;

/// Default component names checked by [`SceneAssetRules::default`]:
/// `["render.asset", "asset"]`.
pub const DEFAULT_ASSET_COMPONENT_NAMES: [&str; 2] = ["render.asset", "asset"];

/// Component names whose values are validated as asset references.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneAssetRules {
    components: Vec<String>,
}

impl Default for SceneAssetRules {
    fn default() -> Self {
        Self {
            components: DEFAULT_ASSET_COMPONENT_NAMES
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
        }
    }
}

impl SceneAssetRules {
    /// Builds rules from component names.
    ///
    /// Every name must satisfy `trit_scene::validate_component_name`
    /// (1..=64 bytes of `[a-z0-9_.-]`), otherwise
    /// [`SceneError::InvalidComponentName`] is returned. Duplicate names are
    /// removed while keeping the first occurrence, so rule order stays
    /// deterministic. An empty list is allowed and validates nothing.
    pub fn new<I, S>(components: I) -> Result<Self, SceneError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut out: Vec<String> = Vec::new();
        for component in components {
            let name = component.into();
            validate_component_name(&name)?;
            if !out.contains(&name) {
                out.push(name);
            }
        }
        Ok(Self { components: out })
    }

    /// The component names in rule order.
    pub fn components(&self) -> &[String] {
        &self.components
    }

    /// Number of distinct component names in the rules.
    pub fn len(&self) -> usize {
        self.components.len()
    }

    /// Whether the rules list no component names.
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }
}

/// What is wrong with one asset reference component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneAssetProblem {
    /// The component value is not an integer asset id or GUID/decimal text.
    InvalidType {
        /// [`ComponentValue::kind`] of the offending value.
        kind: &'static str,
    },
    /// The numeric asset id is zero or negative.
    NonPositive {
        /// The offending value.
        value: i64,
    },
    /// A positive numeric asset id has no mapping in the asset library.
    UnknownAsset {
        /// The unmapped numeric id.
        id: u64,
    },
    /// A GUID reference does not exist in the asset library.
    UnknownGuid {
        /// The unknown GUID.
        guid: AssetGuid,
    },
    /// Text is neither a GUID nor a canonical unsigned decimal asset id.
    InvalidText {
        /// The rejected text.
        text: String,
    },
}

impl fmt::Display for SceneAssetProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidType { kind } => write!(
                f,
                "invalid component value type {kind} (expected an integer asset id or GUID text)"
            ),
            Self::NonPositive { value } => {
                write!(f, "asset id {value} must be positive")
            }
            Self::UnknownAsset { id } => {
                write!(f, "unknown numeric asset id {id}")
            }
            Self::UnknownGuid { guid } => write!(f, "unknown asset GUID {guid}"),
            Self::InvalidText { text } => write!(
                f,
                "invalid asset reference {text:?} (expected a GUID or canonical decimal asset id)"
            ),
        }
    }
}

/// One asset reference problem found in a scene component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneAssetIssue {
    /// Entity that owns the offending component.
    pub entity: EntityId,
    /// Component name.
    pub component: String,
    /// Numeric asset id derived from the value, when one could be derived
    /// (`Int` values in the `i64` range, decimal text, including `0`; `None`
    /// for negative integers, GUID text, invalid text and wrong types).
    pub asset: Option<u64>,
    /// What was wrong.
    pub problem: SceneAssetProblem,
}

impl fmt::Display for SceneAssetIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "entity={} component={} problem={}",
            self.entity, self.component, self.problem
        )
    }
}

/// Validates the asset reference components of every entity in `scene`.
///
/// Entities are visited in ascending [`EntityId`] order and, for each entity,
/// the rule component names are checked in their configured order. Returns an
/// empty vector when every reference is valid.
///
/// # Errors
///
/// Returns [`SceneError`] only when the underlying scene accessors fail, i.e.
/// when an entity's built-in `visible` or `transform` component is malformed.
pub fn validate_scene_assets(
    scene: &Scene,
    library: &RuntimeAssetLibrary,
    rules: &SceneAssetRules,
) -> Result<Vec<SceneAssetIssue>, SceneError> {
    let mut issues: Vec<SceneAssetIssue> = Vec::new();
    for entity in scene.iter_entities() {
        // Surface malformed built-in components as `SceneError`.
        let _ = entity.visible()?;
        let _ = entity.transform()?;
        for component in &rules.components {
            let Some(value) = entity.component(component) else {
                continue;
            };
            if let Some((asset, problem)) = classify_value(value, library) {
                issues.push(SceneAssetIssue {
                    entity: entity.id(),
                    component: component.clone(),
                    asset,
                    problem,
                });
            }
        }
    }
    Ok(issues)
}

fn classify_value(
    value: &ComponentValue,
    library: &RuntimeAssetLibrary,
) -> Option<(Option<u64>, SceneAssetProblem)> {
    match value {
        ComponentValue::Int(raw) => {
            let asset = u64::try_from(*raw).ok();
            if *raw <= 0 {
                Some((asset, SceneAssetProblem::NonPositive { value: *raw }))
            } else {
                let id = *raw as u64;
                if library.resolve_numeric_asset(id).is_some() {
                    None
                } else {
                    Some((Some(id), SceneAssetProblem::UnknownAsset { id }))
                }
            }
        }
        ComponentValue::Text(text) => {
            if let Ok(guid) = text.parse::<AssetGuid>() {
                if library.contains(guid) {
                    None
                } else {
                    Some((None, SceneAssetProblem::UnknownGuid { guid }))
                }
            } else if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
                match text.parse::<u64>() {
                    Ok(0) => Some((Some(0), SceneAssetProblem::NonPositive { value: 0 })),
                    Ok(id) => {
                        if id.to_string() != *text {
                            Some((None, SceneAssetProblem::InvalidText { text: text.clone() }))
                        } else if library.resolve_numeric_asset(id).is_some() {
                            None
                        } else {
                            Some((Some(id), SceneAssetProblem::UnknownAsset { id }))
                        }
                    }
                    Err(_) => Some((None, SceneAssetProblem::InvalidText { text: text.clone() })),
                }
            } else {
                Some((None, SceneAssetProblem::InvalidText { text: text.clone() }))
            }
        }
        other => Some((None, SceneAssetProblem::InvalidType { kind: other.kind() })),
    }
}
