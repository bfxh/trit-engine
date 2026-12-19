//! `material-manifest` v1: material manifest schema validation.
//!
//! # Schema
//!
//! The document must be a JSON object. Unknown fields are rejected at every
//! level (top level, texture/model entries and material entries).
//!
//! - `textures` (optional array, default empty): objects with exactly
//!   - `id`: positive integer (unsigned decimal token without sign, fraction or
//!     exponent), unique among textures;
//!   - `path`: non-empty string accepted by `trit_cook::validate_asset_path`
//!     (relative forward-slash path; rejects absolute paths, drive letters,
//!     backslashes, `.` / `..` components, empty components and control
//!     characters including NUL).
//! - `models` (optional array, default empty): same shape as `textures`, with
//!   model ids unique among models.
//! - `materials` (optional array, default empty): objects with exactly these
//!   allowed fields:
//!   - `asset` (required): positive integer, unique among materials (this is
//!     the numeric asset id referenced by scenes, for example `render.asset`);
//!   - `base_color` (required): array of 4 numbers in `0..=1`;
//!   - `metallic` (required): number in `0..=1`;
//!   - `roughness` (required): number in `0..=1`;
//!   - `emissive` (required): array of 3 numbers in `0..=1`;
//!   - `emissive_strength` (required): number in `0..=MAX_EMISSIVE_STRENGTH`;
//!   - `texture` (required): `null` or a positive integer present in
//!     `textures[].id`;
//!   - `model` (required): `null` or a positive integer present in
//!     `models[].id`;
//!   - `uv_scale` (required): finite number in `(0, MAX_UV_SCALE]`;
//!   - `alpha` (optional, default `1.0`): number in `0..=1`;
//!   - `normal_strength` (optional, default `1.0`): number in
//!     `0..=MAX_NORMAL_STRENGTH`;
//!   - `ibl_scale` (optional, default `1.0`): number in `0..=MAX_IBL_SCALE`.
//!
//! The artifact is labelled `manifest` and contains the canonical JSON of the
//! validated document (compact, sorted keys, original number tokens), without
//! injecting defaults for omitted optional fields.

use std::collections::BTreeSet;

use trit_cook::{validate_asset_path, CookError, ImportInput, ImportOutput, Importer, ImporterId};

use super::{import_text, importer_error, single_artifact, MATERIAL_MANIFEST_IMPORTER};
use crate::json::{parse_json, to_canonical_text, JsonValue};

/// Upper bound for a material's `emissive_strength`.
pub const MAX_EMISSIVE_STRENGTH: f64 = 100.0;
/// Upper bound for a material's `normal_strength`.
pub const MAX_NORMAL_STRENGTH: f64 = 100.0;
/// Upper bound for a material's `ibl_scale`.
pub const MAX_IBL_SCALE: f64 = 100.0;
/// Upper bound (exclusive lower bound zero) for a material's `uv_scale`.
pub const MAX_UV_SCALE: f64 = 1000.0;

const TOP_LEVEL_FIELDS: [&str; 3] = ["materials", "models", "textures"];
const TEXTURE_FIELDS: [&str; 2] = ["id", "path"];
const MATERIAL_FIELDS: [&str; 12] = [
    "alpha",
    "asset",
    "base_color",
    "emissive",
    "emissive_strength",
    "ibl_scale",
    "metallic",
    "model",
    "normal_strength",
    "roughness",
    "texture",
    "uv_scale",
];

/// Validates material manifest JSON and emits canonical JSON.
///
/// Settings are ignored.
pub(crate) struct MaterialManifestImporter {
    id: ImporterId,
}

impl MaterialManifestImporter {
    pub(crate) fn new() -> Result<Self, CookError> {
        Ok(Self {
            id: ImporterId::new(MATERIAL_MANIFEST_IMPORTER)?,
        })
    }
}

impl Importer for MaterialManifestImporter {
    fn name(&self) -> &str {
        self.id.as_str()
    }

    fn version(&self) -> u32 {
        1
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        let text = import_text(input, &self.id)?;
        let value = parse_json(text)
            .map_err(|error| importer_error(input, &self.id, format!("invalid JSON: {error}")))?;
        validate_manifest(&value).map_err(|message| {
            importer_error(
                input,
                &self.id,
                format!("invalid material manifest: {message}"),
            )
        })?;
        let canonical = to_canonical_text(&value).map_err(|error| {
            importer_error(
                input,
                &self.id,
                format!("invalid material manifest: {error}"),
            )
        })?;
        Ok(single_artifact("manifest", canonical.into_bytes()))
    }
}

fn validate_manifest(value: &JsonValue) -> Result<(), String> {
    let Some(root) = value.as_object() else {
        return Err(format!(
            "top-level value must be an object, found {}",
            value.kind()
        ));
    };
    check_allowed_keys(root, &TOP_LEVEL_FIELDS, "manifest")?;
    let textures = optional_array(root, "textures")?;
    let models = optional_array(root, "models")?;
    let materials = optional_array(root, "materials")?;

    let texture_ids = validate_texture_or_model_list(textures, "textures", "texture")?;
    let model_ids = validate_texture_or_model_list(models, "models", "model")?;

    let mut asset_ids: BTreeSet<u64> = BTreeSet::new();
    for (index, item) in materials.iter().enumerate() {
        let what = format!("materials[{index}]");
        let entries = object_entries(item, &what)?;
        check_allowed_keys(entries, &MATERIAL_FIELDS, &what)?;

        let asset = positive_integer(required(entries, "asset", &what)?)
            .map_err(|reason| format!("{what}.asset: {reason}"))?;
        if !asset_ids.insert(asset) {
            return Err(format!("{what}: duplicate material asset id {asset}"));
        }

        check_unit_vector(
            required(entries, "base_color", &what)?,
            &format!("{what}.base_color"),
            4,
        )?;
        unit_number(
            required(entries, "metallic", &what)?,
            &format!("{what}.metallic"),
        )?;
        unit_number(
            required(entries, "roughness", &what)?,
            &format!("{what}.roughness"),
        )?;
        check_unit_vector(
            required(entries, "emissive", &what)?,
            &format!("{what}.emissive"),
            3,
        )?;
        bounded_non_negative(
            required(entries, "emissive_strength", &what)?,
            &format!("{what}.emissive_strength"),
            MAX_EMISSIVE_STRENGTH,
        )?;
        positive_bounded_number(
            required(entries, "uv_scale", &what)?,
            &format!("{what}.uv_scale"),
            MAX_UV_SCALE,
        )?;
        if let Some(value) = entries.get("alpha") {
            unit_number(value, &format!("{what}.alpha"))?;
        }
        if let Some(value) = entries.get("normal_strength") {
            bounded_non_negative(
                value,
                &format!("{what}.normal_strength"),
                MAX_NORMAL_STRENGTH,
            )?;
        }
        if let Some(value) = entries.get("ibl_scale") {
            bounded_non_negative(value, &format!("{what}.ibl_scale"), MAX_IBL_SCALE)?;
        }
        check_reference(
            required(entries, "texture", &what)?,
            &texture_ids,
            "texture",
            &format!("{what}.texture"),
        )?;
        check_reference(
            required(entries, "model", &what)?,
            &model_ids,
            "model",
            &format!("{what}.model"),
        )?;
    }
    Ok(())
}

fn validate_texture_or_model_list(
    items: &[JsonValue],
    list_name: &str,
    kind: &str,
) -> Result<BTreeSet<u64>, String> {
    let mut ids: BTreeSet<u64> = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let what = format!("{list_name}[{index}]");
        let entries = object_entries(item, &what)?;
        check_allowed_keys(entries, &TEXTURE_FIELDS, &what)?;
        let id = positive_integer(required(entries, "id", &what)?)
            .map_err(|reason| format!("{what}.id: {reason}"))?;
        if !ids.insert(id) {
            return Err(format!("{what}: duplicate {kind} id {id}"));
        }
        let path_value = required(entries, "path", &what)?;
        let Some(path) = path_value.as_str() else {
            return Err(format!(
                "{what}.path must be a string, found {}",
                path_value.kind()
            ));
        };
        validate_asset_path(path).map_err(|error| format!("{what}.path: {error}"))?;
    }
    Ok(ids)
}

fn optional_array<'a>(
    root: &'a std::collections::BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a [JsonValue], String> {
    match root.get(key) {
        None => Ok(&[]),
        Some(value) => value.as_array().ok_or_else(|| {
            format!(
                "top-level field {key:?} must be an array, found {}",
                value.kind()
            )
        }),
    }
}

fn object_entries<'a>(
    value: &'a JsonValue,
    what: &str,
) -> Result<&'a std::collections::BTreeMap<String, JsonValue>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{what} must be an object, found {}", value.kind()))
}

fn check_allowed_keys(
    entries: &std::collections::BTreeMap<String, JsonValue>,
    allowed: &[&str],
    what: &str,
) -> Result<(), String> {
    for key in entries.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{what}: unknown field {key:?}"));
        }
    }
    Ok(())
}

fn required<'a>(
    entries: &'a std::collections::BTreeMap<String, JsonValue>,
    key: &str,
    what: &str,
) -> Result<&'a JsonValue, String> {
    entries
        .get(key)
        .ok_or_else(|| format!("{what}: missing required field {key:?}"))
}

fn positive_integer(value: &JsonValue) -> Result<u64, String> {
    let Some(token) = value.as_number() else {
        return Err(format!(
            "expected a positive integer, found {}",
            value.kind()
        ));
    };
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("expected a positive integer, found {token}"));
    }
    let number: u64 = token
        .parse()
        .map_err(|_| format!("integer {token} is out of range"))?;
    if number == 0 {
        return Err("integer must be positive".to_string());
    }
    Ok(number)
}

fn finite_number(token: &str) -> Result<f64, String> {
    let value: f64 = token
        .parse()
        .map_err(|_| format!("invalid number {token}"))?;
    if !value.is_finite() {
        return Err(format!("number {token} is out of range"));
    }
    Ok(value)
}

fn unit_number(value: &JsonValue, what: &str) -> Result<f64, String> {
    let Some(token) = value.as_number() else {
        return Err(format!("{what} must be a number, found {}", value.kind()));
    };
    let number = finite_number(token).map_err(|reason| format!("{what}: {reason}"))?;
    if !(0.0..=1.0).contains(&number) {
        return Err(format!("{what} must be in 0..=1, got {token}"));
    }
    Ok(number)
}

fn bounded_non_negative(value: &JsonValue, what: &str, max: f64) -> Result<f64, String> {
    let Some(token) = value.as_number() else {
        return Err(format!("{what} must be a number, found {}", value.kind()));
    };
    let number = finite_number(token).map_err(|reason| format!("{what}: {reason}"))?;
    if !(0.0..=max).contains(&number) {
        return Err(format!("{what} must be in 0..={max}, got {token}"));
    }
    Ok(number)
}

fn positive_bounded_number(value: &JsonValue, what: &str, max: f64) -> Result<f64, String> {
    let Some(token) = value.as_number() else {
        return Err(format!("{what} must be a number, found {}", value.kind()));
    };
    let number = finite_number(token).map_err(|reason| format!("{what}: {reason}"))?;
    if !(number > 0.0 && number <= max) {
        return Err(format!("{what} must be in (0, {max}], got {token}"));
    }
    Ok(number)
}

fn check_unit_vector(value: &JsonValue, what: &str, len: usize) -> Result<(), String> {
    let Some(items) = value.as_array() else {
        return Err(format!(
            "{what} must be an array of {len} numbers, found {}",
            value.kind()
        ));
    };
    if items.len() != len {
        return Err(format!(
            "{what} must contain exactly {len} numbers, found {}",
            items.len()
        ));
    }
    for item in items {
        unit_number(item, what)?;
    }
    Ok(())
}

fn check_reference(
    value: &JsonValue,
    existing: &BTreeSet<u64>,
    kind: &str,
    what: &str,
) -> Result<(), String> {
    if matches!(value, JsonValue::Null) {
        return Ok(());
    }
    let id = positive_integer(value).map_err(|reason| format!("{what}: {reason}"))?;
    if !existing.contains(&id) {
        return Err(format!("{what}: references unknown {kind} id {id}"));
    }
    Ok(())
}
