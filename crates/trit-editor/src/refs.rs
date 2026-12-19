//! Asset reference scanning for scenes and workspaces.
//!
//! A component is treated as an asset reference when its name is listed in
//! [`AssetRefRules`] and its value is either a positive integer (`Int` > 0,
//! reported as [`AssetRefValue::Int`]) or a non-empty text
//! ([`AssetRefValue::Text`], for example a GUID, asset name or path). Every
//! other value (zero or negative integers, empty text, floats, booleans,
//! vectors, lists, maps) is ignored, so a malformed reference never fails a
//! scan.
//!
//! The default rules cover the components `render.asset`, `asset`, `texture`
//! and `model`. Scans are deterministic: results are ordered by entity id and
//! then by component name; workspace scans are ordered by scene name, entity id
//! and component name.
//!
//! # Cooked asset resolution
//!
//! [`CookedAssetLookup`] wraps a verified [`RuntimeAssetLibrary`] (manifest plus
//! artifact cache) and resolves [`AssetRefTarget`]s to cooked assets:
//!
//! - [`AssetRefTarget::Number`] resolves through the library's numeric asset
//!   id index (built from `asset_id` artifacts).
//! - [`AssetRefTarget::Text`] first parses as a GUID (32 hex digits or the
//!   hyphenated 8-4-4-4-12 form, either case). A GUID-shaped text resolves only
//!   when that GUID is in the library. Otherwise a canonical unsigned decimal
//!   `u64` (ASCII digits, no leading zeros except `0`) is resolved like a
//!   number; any other text resolves to nothing.
//!
//! A [`CookedAssetResolution`] carries the canonical hyphenated GUID string, the
//! numeric id when one is known and every manifest artifact as
//! label/hash/bytes. [`resolve_asset_ref`] is the free-function form;
//! [`locate_asset_refs_cooked`] attaches resolutions to workspace references,
//! and [`locate_asset_refs_for_guid`] finds every reference that resolves to a
//! given GUID (numeric ids mapped to that GUID plus matching GUID text).

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use trit_assets::{AssetLibraryError, RuntimeAssetLibrary};
use trit_scene::{validate_component_name, ComponentValue, EntityId, Scene, SceneError};

use crate::workspace::SceneWorkspace;

/// Component names treated as asset references by [`AssetRefRules::default`].
pub const DEFAULT_ASSET_COMPONENTS: [&str; 4] = ["render.asset", "asset", "texture", "model"];

/// Which components hold asset references.
///
/// Build validated rules with [`AssetRefRules::new`] (validates every name and
/// removes duplicates while keeping first-occurrence order) or use
/// [`AssetRefRules::default`]. Because `components` is public, every scan
/// validates the names again and ignores repeated names, so a manually built
/// rule set is still checked before use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRefRules {
    /// Component names to scan, in rule order.
    pub components: Vec<String>,
}

impl AssetRefRules {
    /// Build rules from component names: each must satisfy the component-name
    /// rule (`[a-z0-9_.-]`, 1..=64 bytes); duplicates are dropped keeping the
    /// first occurrence.
    pub fn new<I, S>(components: I) -> Result<Self, SceneError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut out: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for component in components {
            let component = component.into();
            validate_component_name(&component)?;
            if seen.insert(component.clone()) {
                out.push(component);
            }
        }
        Ok(Self { components: out })
    }

    /// The configured component names.
    #[must_use]
    pub fn components(&self) -> &[String] {
        &self.components
    }

    /// Validate every configured component name.
    pub fn validate(&self) -> Result<(), SceneError> {
        for component in &self.components {
            validate_component_name(component)?;
        }
        Ok(())
    }
}

impl Default for AssetRefRules {
    fn default() -> Self {
        Self {
            components: DEFAULT_ASSET_COMPONENTS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }
}

/// The value stored in a reference component.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetRefValue {
    /// A positive integer asset id (`Int` > 0).
    Int(i64),
    /// A non-empty text reference (GUID, asset name or path).
    Text(String),
}

impl AssetRefValue {
    /// The integer value, if this is [`AssetRefValue::Int`].
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            Self::Text(_) => None,
        }
    }

    /// The text value, if this is [`AssetRefValue::Text`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            Self::Int(_) => None,
        }
    }

    /// Whether this value matches `target`: a positive integer matches the same
    /// number, text matches the exact same string; numbers never match text.
    #[must_use]
    pub fn matches(&self, target: &AssetRefTarget) -> bool {
        match (self, target) {
            (Self::Int(value), AssetRefTarget::Number(number)) => {
                *value > 0 && u64::try_from(*value).ok() == Some(*number)
            }
            (Self::Text(value), AssetRefTarget::Text(text)) => value == text,
            _ => false,
        }
    }
}

impl fmt::Display for AssetRefValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(value) => write!(f, "{value}"),
            Self::Text(value) => f.write_str(value),
        }
    }
}

/// What to look for: one numeric asset id or one exact text reference.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetRefTarget {
    /// Numeric target; matches positive `Int` reference values only.
    Number(u64),
    /// Text target; matches text reference values by exact string equality.
    Text(String),
}

impl fmt::Display for AssetRefTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(f, "{number}"),
            Self::Text(text) => f.write_str(text),
        }
    }
}

/// One asset reference found in a scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneAssetRef {
    /// Entity carrying the reference component.
    pub entity: EntityId,
    /// Component name (one of the configured reference components).
    pub component: String,
    /// Reference value.
    pub value: AssetRefValue,
}

impl SceneAssetRef {
    /// Whether this reference matches `target`.
    #[must_use]
    pub fn matches(&self, target: &AssetRefTarget) -> bool {
        self.value.matches(target)
    }
}

/// One asset reference found in a workspace scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAssetRef {
    /// Name of the scene holding the reference.
    pub scene: String,
    /// Entity carrying the reference component.
    pub entity: EntityId,
    /// Component name (one of the configured reference components).
    pub component: String,
    /// Reference value.
    pub value: AssetRefValue,
}

impl WorkspaceAssetRef {
    /// Whether this reference matches `target`.
    #[must_use]
    pub fn matches(&self, target: &AssetRefTarget) -> bool {
        self.value.matches(target)
    }
}

/// Scan one scene for asset references.
///
/// Every configured component name must be valid
/// ([`SceneError::InvalidComponentName`]); repeated names in `rules` are
/// ignored after their first occurrence. For each live entity in ascending id
/// order and each component in ascending name order, a configured component
/// yields one reference when its value is `Int` > 0 or non-empty `Text`;
/// every other value is ignored. The result is ordered by entity id and then
/// component name.
pub fn scan_scene_asset_refs(
    scene: &Scene,
    rules: &AssetRefRules,
) -> Result<Vec<SceneAssetRef>, SceneError> {
    let mut wanted: BTreeSet<&str> = BTreeSet::new();
    for component in &rules.components {
        validate_component_name(component)?;
        wanted.insert(component.as_str());
    }
    let mut refs: Vec<SceneAssetRef> = Vec::new();
    for entity in scene.iter_entities() {
        for (component, value) in entity.components() {
            if !wanted.contains(component.as_str()) {
                continue;
            }
            let reference = match value {
                ComponentValue::Int(number) if *number > 0 => Some(AssetRefValue::Int(*number)),
                ComponentValue::Text(text) if !text.is_empty() => {
                    Some(AssetRefValue::Text(text.clone()))
                }
                _ => None,
            };
            if let Some(value) = reference {
                refs.push(SceneAssetRef {
                    entity: entity.id(),
                    component: component.clone(),
                    value,
                });
            }
        }
    }
    Ok(refs)
}

/// References in `refs` that match `target`, keeping the input order.
///
/// Numeric targets match only positive integer references with the same value;
/// text targets match only text references with the exact same string.
#[must_use]
pub fn references_to(refs: &[SceneAssetRef], target: &AssetRefTarget) -> Vec<SceneAssetRef> {
    refs.iter()
        .filter(|reference| reference.matches(target))
        .cloned()
        .collect()
}

impl SceneWorkspace {
    /// Scan every scene in the workspace for asset references.
    ///
    /// Rules are validated first (even for an empty workspace). Results are
    /// ordered by scene name, then entity id, then component name.
    pub fn asset_references(
        &self,
        rules: &AssetRefRules,
    ) -> Result<Vec<WorkspaceAssetRef>, SceneError> {
        rules.validate()?;
        let mut out: Vec<WorkspaceAssetRef> = Vec::new();
        for scene_name in self.scene_names() {
            let Some(document) = self.scene(scene_name) else {
                continue;
            };
            for reference in scan_scene_asset_refs(document.scene(), rules)? {
                out.push(WorkspaceAssetRef {
                    scene: scene_name.to_owned(),
                    entity: reference.entity,
                    component: reference.component,
                    value: reference.value,
                });
            }
        }
        Ok(out)
    }
}

/// Workspace references that match `target`, ordered by scene name, entity id
/// and component name.
pub fn locate_asset_refs(
    workspace: &SceneWorkspace,
    rules: &AssetRefRules,
    target: &AssetRefTarget,
) -> Result<Vec<WorkspaceAssetRef>, SceneError> {
    Ok(workspace
        .asset_references(rules)?
        .into_iter()
        .filter(|reference| reference.matches(target))
        .collect())
}

/// One manifest artifact of a resolved cooked asset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookedArtifactInfo {
    /// Artifact label (for example `asset_id` or `level`).
    pub label: String,
    /// Content hash in canonical 32-character lowercase hex.
    pub hash: String,
    /// Artifact byte length declared by the manifest.
    pub bytes: u64,
}

/// A scene asset reference resolved to a cooked manifest entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookedAssetResolution {
    /// Asset GUID in canonical lowercase hyphenated form (`8-4-4-4-12`).
    pub guid: String,
    /// Numeric asset id linked to this asset, when known: the requested id for
    /// numeric references, or the `asset_id` mapping of the GUID when one is
    /// registered.
    pub numeric_id: Option<u64>,
    /// Every artifact declared for the entry in ascending label order.
    pub artifacts: Vec<CookedArtifactInfo>,
}

/// Builds a resolution from an inferred GUID value and checks membership.
macro_rules! build_resolution {
    ($library:expr, $guid:expr, $numeric_id:expr) => {{
        let guid = $guid;
        if !$library.contains(guid) {
            return None;
        }
        let entry = $library.entry(guid)?;
        let numeric_id = match $numeric_id {
            Some(id) => Some(id),
            None => $library
                .numeric_ids()
                .iter()
                .find(|(_, mapped)| **mapped == guid)
                .map(|(id, _)| *id),
        };
        Some(CookedAssetResolution {
            guid: guid.to_string(),
            numeric_id,
            artifacts: entry
                .artifacts
                .iter()
                .map(|artifact| CookedArtifactInfo {
                    label: artifact.label.clone(),
                    hash: artifact.hash.to_string(),
                    bytes: artifact.bytes,
                })
                .collect(),
        })
    }};
}

/// Resolves `target` against a verified [`RuntimeAssetLibrary`].
///
/// - [`AssetRefTarget::Number`] looks up the numeric asset id in the library's
///   `asset_id` index.
/// - [`AssetRefTarget::Text`] parses as a GUID first (`32` hex digits or the
///   hyphenated `8-4-4-4-12` layout, any case); a GUID-shaped text resolves only
///   when the GUID exists in the library. If it is not GUID-shaped, a canonical
///   unsigned decimal `u64` resolves like [`AssetRefTarget::Number`]; anything
///   else (including non-canonical decimals such as `"007"`) resolves to
///   `None`.
///
/// Returns `None` when the target is unmapped, malformed or absent from the
/// manifest.
#[must_use]
pub fn resolve_asset_ref(
    library: &RuntimeAssetLibrary,
    target: &AssetRefTarget,
) -> Option<CookedAssetResolution> {
    match target {
        AssetRefTarget::Number(id) => {
            let guid = library.resolve_numeric_asset(*id)?;
            build_resolution!(library, guid, Some(*id))
        }
        AssetRefTarget::Text(text) => {
            let parsed = text.parse();
            let guid = match parsed {
                Ok(guid) => guid,
                Err(_) => {
                    let id = parse_canonical_decimal(text)?;
                    let guid = library.resolve_numeric_asset(id)?;
                    return build_resolution!(library, guid, Some(id));
                }
            };
            build_resolution!(library, guid, None)
        }
    }
}

/// Parses canonical unsigned decimal `u64` text: ASCII digits, no sign, no
/// leading zeros except `0` itself.
fn parse_canonical_decimal(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u64 = text.parse().ok()?;
    if value.to_string() != text {
        return None;
    }
    Some(value)
}

/// Parses `guid_text` as a GUID (32 hex digits or the hyphenated `8-4-4-4-12`
/// layout, upper or lower case) and returns its canonical lowercase hyphenated
/// form, or `None` when the text is not a valid GUID.
///
/// This is a pure syntax check with the same accepted spellings as
/// [`trit_assets`]' GUID parser; membership in any manifest is not required.
#[must_use]
pub fn canonical_guid_text(guid_text: &str) -> Option<String> {
    let bytes = guid_text.as_bytes();
    let digits: Vec<u8> = match bytes.len() {
        32 => bytes.to_vec(),
        36 => {
            const HYPHENS: [usize; 4] = [8, 13, 18, 23];
            if HYPHENS.iter().any(|&pos| bytes[pos] != b'-') {
                return None;
            }
            bytes
                .iter()
                .enumerate()
                .filter(|(index, _)| !HYPHENS.contains(index))
                .map(|(_, &byte)| byte)
                .collect()
        }
        _ => return None,
    };
    if digits.len() != 32 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let lower: String = digits
        .iter()
        .map(|&byte| byte.to_ascii_lowercase() as char)
        .collect();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &lower[0..8],
        &lower[8..12],
        &lower[12..16],
        &lower[16..20],
        &lower[20..32]
    ))
}

/// A verified cooked-asset lookup over a [`RuntimeAssetLibrary`].
#[derive(Clone, Debug)]
pub struct CookedAssetLookup {
    library: RuntimeAssetLibrary,
}

impl CookedAssetLookup {
    /// Wraps an already verified runtime asset library.
    #[must_use]
    pub fn new(library: RuntimeAssetLibrary) -> Self {
        Self { library }
    }

    /// Loads `manifest_path` and verifies it against the artifact cache at
    /// `cache_root` (see [`RuntimeAssetLibrary::load`]).
    ///
    /// Fails with [`AssetLibraryError`] when the manifest is missing,
    /// oversized, malformed or any referenced artifact is absent, corrupt or
    /// has the wrong length, or an `asset_id` artifact is invalid or maps a
    /// numeric id twice.
    pub fn load(
        cache_root: impl Into<PathBuf>,
        manifest_path: &Path,
    ) -> Result<Self, AssetLibraryError> {
        Ok(Self::new(RuntimeAssetLibrary::load(
            cache_root,
            manifest_path,
        )?))
    }

    /// The wrapped runtime asset library.
    #[must_use]
    pub fn library(&self) -> &RuntimeAssetLibrary {
        &self.library
    }

    /// Resolves `target`; equivalent to
    /// [`resolve_asset_ref`]`(self.library(), target)`.
    #[must_use]
    pub fn resolve(&self, target: &AssetRefTarget) -> Option<CookedAssetResolution> {
        resolve_asset_ref(&self.library, target)
    }

    /// Resolves a numeric asset id through the `asset_id` index.
    #[must_use]
    pub fn resolve_numeric(&self, id: u64) -> Option<CookedAssetResolution> {
        resolve_asset_ref(&self.library, &AssetRefTarget::Number(id))
    }

    /// Resolves a scanned reference value: positive integers resolve like
    /// [`AssetRefTarget::Number`], text resolves like [`AssetRefTarget::Text`].
    /// Non-positive integers and empty text resolve to `None`.
    #[must_use]
    pub fn resolve_value(&self, value: &AssetRefValue) -> Option<CookedAssetResolution> {
        match value {
            AssetRefValue::Int(number) => {
                let id = u64::try_from(*number).ok().filter(|_| *number > 0)?;
                self.resolve_numeric(id)
            }
            AssetRefValue::Text(text) if !text.is_empty() => {
                self.resolve(&AssetRefTarget::Text(text.clone()))
            }
            AssetRefValue::Text(_) => None,
        }
    }

    /// Parses `guid_text` as a GUID (32 hex digits or hyphenated
    /// `8-4-4-4-12`, any case) and returns its canonical lowercase hyphenated
    /// form, or `None` when the text is not a valid GUID. Membership in the
    /// library is not required. Equivalent to [`canonical_guid_text`].
    #[must_use]
    pub fn canonical_guid(&self, guid_text: &str) -> Option<String> {
        canonical_guid_text(guid_text)
    }
}

/// A workspace asset reference together with its cooked resolution, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWorkspaceAssetRef {
    /// The located reference (scene, entity, component and value).
    pub reference: WorkspaceAssetRef,
    /// Cooked asset the value resolves to, or `None` when unresolved.
    pub cooked: Option<CookedAssetResolution>,
}

/// Locates workspace references matching `target` and attaches cooked
/// resolutions.
///
/// Filtering uses the same exact rules as [`locate_asset_refs`]; each returned
/// reference is resolved with [`CookedAssetLookup::resolve_value`], so
/// `cooked` is `None` when the value has no cooked resolution. Invalid rules
/// are rejected with [`SceneError::InvalidComponentName`].
pub fn locate_asset_refs_cooked(
    workspace: &SceneWorkspace,
    rules: &AssetRefRules,
    target: &AssetRefTarget,
    lookup: &CookedAssetLookup,
) -> Result<Vec<ResolvedWorkspaceAssetRef>, SceneError> {
    Ok(workspace
        .asset_references(rules)?
        .into_iter()
        .filter(|reference| reference.matches(target))
        .map(|reference| ResolvedWorkspaceAssetRef {
            cooked: lookup.resolve_value(&reference.value),
            reference,
        })
        .collect())
}

/// Locates workspace references that resolve to `guid_text` in `lookup`.
///
/// A reference matches when its cooked resolution's GUID equals the canonical
/// form of `guid_text`: numeric references whose numeric asset id maps to that
/// GUID, canonical decimal text matching such a numeric id, and GUID text
/// equal to the GUID (ignoring hex case and hyphen layout). References that do
/// not resolve are never returned, and every returned entry has `cooked` set.
/// An invalid GUID string yields an empty vector; invalid rules are rejected
/// with [`SceneError::InvalidComponentName`].
pub fn locate_asset_refs_for_guid(
    workspace: &SceneWorkspace,
    rules: &AssetRefRules,
    guid_text: &str,
    lookup: &CookedAssetLookup,
) -> Result<Vec<ResolvedWorkspaceAssetRef>, SceneError> {
    let Some(target_guid) = canonical_guid_text(guid_text) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for reference in workspace.asset_references(rules)? {
        let cooked = lookup.resolve_value(&reference.value);
        if cooked
            .as_ref()
            .is_some_and(|resolution| resolution.guid == target_guid)
        {
            out.push(ResolvedWorkspaceAssetRef { reference, cooked });
        }
    }
    Ok(out)
}
