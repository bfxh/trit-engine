//! Asset tooling crate: built-in importers, project configuration, cook CLI,
//! GUID runtime asset library with hot reload, bundle signing and external
//! importer processes, scene asset validation and bundle helpers.
//!
//! The crate is `std`-based, forbids unsafe code and depends only on the four
//! internal asset crates `trit-anim`, `trit-cook`, `trit-scene` and
//! `trit-world`, plus `hmac`/`sha2` for bundle signing. Everything is
//! deterministic: containers are ordered by GUID, key, label or hash, all text
//! formats are canonical, and no API depends on wall-clock time, randomness or
//! directory iteration order.
//!
//! # Built-in importers
//!
//! [`builtin_registry`] returns a fresh `trit_cook::ImporterRegistry` with
//! five importers, all at version `1`. Every importer emits exactly one
//! artifact and reports failures as `CookError::Importer { asset, importer,
//! message }`.
//!
//! | Name | Settings | Artifact | Behaviour |
//! | --- | --- | --- | --- |
//! | `text` | none | `text` | Validates UTF-8; normalizes CRLF and lone CR to LF; empty text allowed. |
//! | `json` | none | `json` | Strict JSON parse (surrogate pairs, duplicate keys rejected, depth/string/number/node/input limits) and canonical compact re-encoding with sorted keys and preserved number tokens (`-0` stays `-0`). |
//! | `level` | optional `format` = `auto` (default) / `scene` / `world` | `level` | `auto` detects `trit-scene 1` or `trit-world <n>` (current `trit-world 11`) on the first line; normalizes via the scene or world text codec. |
//! | `anim-clip` | none | `clip` | Parses `trit-anim-clip 1` via `trit_anim::AnimationClip::from_text` and writes canonical clip text. |
//! | `material-manifest` | none | `manifest` | Parses JSON, validates the material manifest schema (textures/models/materials, ranges, references, safe relative paths) and writes canonical JSON. |
//!
//! Unknown setting keys are ignored; `level` rejects any other `format` value.
//! See [`json`] and [`importers`] for the exact limits and schema.
//!
//! # External importers
//!
//! [`external`] implements the `TRITIMP1` process protocol: an
//! [`ExternalImporter`] runs `<program> <importer-name>`, writes a binary
//! request to the helper's stdin, reads a bounded binary response from stdout
//! and converts it into `trit_cook::Importer` results, version `1`.
//! [`register_external_importers`] registers a batch of `(name, program)`
//! pairs atomically (duplicates and invalid names/programs are rejected before
//! anything is registered). The wire format and the public
//! `encode_import_request` / `decode_import_request` /
//! `encode_import_response` / `decode_import_response` codecs are documented
//! in [`external`] and shared with external helper crates such as the LSSMJ
//! asset adapters.
//!
//! # Project configuration
//!
//! [`ProjectConfig`] (`src/project.rs`, text format
//! [`project::PROJECT_HEADER`] = `trit-cook-project 1`) describes `root`,
//! `manifest`, `cache` and the source assets (GUID, importer, relative path,
//! settings, dependencies, labels).
//! Relative configuration paths resolve against the directory containing the
//! project file via [`ProjectConfig::resolve_paths`] /
//! [`ProjectConfig::resolve_paths_for_file`]; the CLI uses this rule.
//! [`ProjectConfig::try_to_text`] / [`ProjectConfig::from_text`] /
//! [`ProjectConfig::save`] / [`ProjectConfig::load`] use strict canonical
//! LF-only text with atomic temp+sync+rename writes and bounded reads, and
//! [`ProjectConfig::to_database`] builds a `trit_cook::AssetDatabase`.
//!
//! # Runtime asset library and hot reload
//!
//! [`RuntimeAssetLibrary`] verifies every manifest artifact against the cache
//! at construction, exposes read-only accessors and `reload` with atomic
//! all-or-nothing replacement. Artifacts labelled `asset_id` containing a
//! canonical decimal `u64` build a numeric-id index
//! ([`RuntimeAssetLibrary::resolve_numeric_asset`]); the read-only mapping
//! helpers [`RuntimeAssetLibrary::numeric_asset_ids`],
//! [`RuntimeAssetLibrary::guid_for_numeric`],
//! [`RuntimeAssetLibrary::numeric_id_for_guid`],
//! [`RuntimeAssetLibrary::numeric_ids_for_guid`] and the standalone
//! [`AssetIdIndex`] snapshot bridge numeric ids (for example scene
//! `render.asset` components) to asset GUIDs. [`RuntimeHotReload`] polls a
//! manifest file with bounded reads and a content fingerprint; failed reloads
//! keep the old library and record [`RuntimeHotReload::last_error`]. See
//! [`runtime_library`] for the exact fingerprint and retry rules.
//!
//! [`LiveProjectRuntime`] (`live.rs`) is the source-level hot reload loop: it
//! polls a project file, detects changes with
//! `trit_cook::detect_changes_with_registry`, incrementally re-cooks only
//! changed assets and their dependents (reusing the rest), verifies and
//! atomically saves the manifest and swaps the [`RuntimeAssetLibrary`],
//! keeping the previous library and manifest file intact on any failure. It
//! also notices project-file edits (added or removed assets) and exposes
//! [`LiveProjectRuntime::reload_project`].
//!
//! # Bundle signing
//!
//! [`signing`] provides HMAC-SHA256 signed bundle containers
//! (`TRITCB-SIGNED 1`): [`sign_bundle_bytes`], [`verify_signed_bundle`] and
//! [`SignedBundle`] for arbitrary payload bytes, plus [`sign_bundle`] /
//! [`verify_signed_cook_bundle`] conveniences that sign and parse the
//! deterministic compressed bundle from `trit_cook::CookBundle`. Keys must be
//! 16..=4096 bytes; tags are verified in constant time and cover every header
//! field and the payload.
//!
//! # Scene asset validation
//!
//! [`validate_scene_assets`] checks the components listed by
//! [`SceneAssetRules`] (default `["render.asset", "asset"]`) on every entity
//! in ascending entity order. Integer values must be positive and mapped by
//! the library's numeric index; text values must be a GUID present in the
//! library or a canonical decimal numeric id that is mapped. Issues are
//! returned in deterministic order; `Err(SceneError)` is reserved for
//! malformed built-in scene components. See [`validate`].
//!
//! # Bundles
//!
//! [`write_bundle_file`] builds the transitive bundle of some root GUIDs and
//! writes it atomically; [`verify_bundle`] verifies bundle blobs against a
//! cache; [`verify_manifest_cache`] verifies all manifest artifacts. See
//! [`bundle`].
//!
//! # CLI
//!
//! [`cli::run`] implements the `trit-cook` binary: `cook`, `check`
//! (`--fail-on-change`), `bundle`, `verify`, `validate-scene`, `watch`
//! (`--once` / `--polls` / `--sleep-ms`) and `help`/`--help`. Flags accept
//! `--flag value` and `--flag=value`. `cook`, `check` and `watch` accept a
//! repeatable global `--external-importer <name>=<program>` option that
//! registers external `TRITIMP1` importers into the importer registry. Usage
//! errors return [`cli::CliError::Usage`] (exit code 2); operation failures
//! return [`cli::CliError::Operation`] (exit code 1); pending changes and
//! scene asset issues are reported through [`cli::CliOutcome::exit_code`] = 1
//! with the report on stdout.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod bundle;
pub mod cli;
pub mod external;
mod fsutil;
pub mod importers;
pub mod json;
pub mod live;
pub mod mapping;
pub mod project;
pub mod runtime_library;
pub mod signing;
pub mod validate;

pub use bundle::{verify_bundle, verify_manifest_cache, write_bundle, write_bundle_file};
pub use external::{
    register_external_importers, ExternalImportRequest, ExternalImportResponse, ExternalImporter,
    ExternalImporterError, EXTERNAL_IMPORTER_MAGIC, EXTERNAL_IMPORTER_VERSION,
    MAX_EXTERNAL_ERROR_MESSAGE_BYTES, MAX_EXTERNAL_REQUEST_BYTES, MAX_EXTERNAL_RESPONSE_BYTES,
};
pub use importers::builtin_registry;
pub use live::{LiveError, LiveProjectRuntime, LiveReport};
pub use mapping::AssetIdIndex;
pub use project::{ProjectAsset, ProjectConfig, ProjectError, ResolvedPaths};
pub use runtime_library::{
    AssetLibraryError, ReloadReport, RuntimeAssetLibrary, RuntimeHotReload, ASSET_ID_LABEL,
};
pub use signing::{
    sign_bundle, sign_bundle_bytes, sign_bundle_bytes_with_key_id, validate_signing_key,
    verify_signed_bundle, verify_signed_cook_bundle, SignedBundle, SigningError,
    BUNDLE_SIGNATURE_ALGORITHM, MAX_KEY_ID_BYTES, MAX_SIGNED_BUNDLE_BYTES,
    MAX_SIGNED_PAYLOAD_BYTES, MAX_SIGNING_KEY_BYTES, MIN_SIGNING_KEY_BYTES, SIGNED_BUNDLE_MAGIC,
};
pub use validate::{
    validate_scene_assets, SceneAssetIssue, SceneAssetProblem, SceneAssetRules,
    DEFAULT_ASSET_COMPONENT_NAMES,
};
