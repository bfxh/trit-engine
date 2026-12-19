//! Format family detection and version migration for the engine's public data
//! formats.
//!
//! # Frozen baseline and current versions
//!
//! Version `1` of every public format is the first frozen baseline and there is
//! no historical `v0` format: migration never invents an older format. Most
//! families are still at version `1`, where the migration is the **identity
//! upgrade**: the document is parsed with the owning crate's public strict
//! parser, re-emitted in canonical form with the matching `try_to_text`
//! serializer, parsed a second time and compared byte for byte before it is
//! returned. Inputs that the strict parser rejects are rejected here too;
//! migration never accepts "almost valid" text.
//!
//! Two families have a real **version 2**:
//!
//! - [`FormatFamily::RuntimeCheckpoint`] (`trit-scene-runtime-checkpoint`):
//!   version 2 adds the `system_states` section carrying private system state.
//!   A v1 document is parsed with [`SceneRuntimeCheckpoint::from_text`] and
//!   upgraded with [`SceneRuntimeCheckpoint::try_to_text_v2`], which always
//!   emits canonical version 2 text (even with zero states, as
//!   `system_states 0`). A v2 document is validated and re-emitted as
//!   canonical version 2 text (`to_text` keeps version 2 for checkpoints
//!   parsed from v2 text). v1 checkpoints without system states still emit
//!   byte-identical v1 text from `to_text`/`try_to_text` outside migration.
//! - [`FormatFamily::SceneRuntimeSave`] (`TRITRUNTIMESAVE` container):
//!   version 2 containers add a `checkpoint_version <1|2>` field and may carry
//!   version 2 checkpoint payloads with system states. A v1 container is
//!   upgraded by
//!   [`trit_save::migrate_runtime_save_container`]: the payload checkpoint is
//!   upgraded to canonical version 2 text, the container is re-encoded as a
//!   canonical `TRITRUNTIMESAVE 2` container (magic, payload digest and body
//!   digest recomputed, metadata and slot/generation preserved), and the result
//!   reports `from_version = 1`, `to_version = 2`, `migrated = true`. A v2
//!   container is validated and returned canonically (`migrated = false` for
//!   canonical input). The v1 golden fixture and v1 files on disk remain
//!   loadable by `trit_save::SceneRuntimeSaveLibrary`.
//!
//! # Detection
//!
//! [`detect`] recognizes a format only from its exact header or magic; garbage,
//! truncated headers and unknown names return `None`. A recognized family with
//! a version other than the current one is still returned so that migration can
//! report the precise error: a version above the current one is
//! [`MigrationError::FutureVersion`], any other unknown version is
//! [`MigrationError::UnsupportedVersion`]. For the two version 2 families both
//! version `1` (upgrade) and version `2` (current) are accepted; version `0`
//! and versions above `2` are refused.
//!
//! | Family | Header / magic | Encoding | Current version |
//! | --- | --- | --- | --- |
//! | [`FormatFamily::Scene`] | `trit-scene` | text | 1 |
//! | [`FormatFamily::Prefab`] | `trit-prefab` | text | 1 |
//! | [`FormatFamily::PrefabLibrary`] | `trit-prefab-lib` | text | 1 |
//! | [`FormatFamily::ComponentSchema`] | `trit-component-schema` | text | 1 |
//! | [`FormatFamily::SceneDiff`] | `trit-scene-diff` | text | 1 |
//! | [`FormatFamily::AnimClip`] | `trit-anim-clip` | text | 1 |
//! | [`FormatFamily::CookProject`] | `trit-cook-project` | text | 1 |
//! | [`FormatFamily::CookManifest`] | `trit-cook-manifest` | text | 1 |
//! | [`FormatFamily::CookBundle`] | `trit-cook-bundle` | text | 1 |
//! | [`FormatFamily::RuntimeCheckpoint`] | `trit-scene-runtime-checkpoint` | text | 2 (v1 readable) |
//! | [`FormatFamily::SceneRuntimeSave`] | `TRITRUNTIMESAVE` | text container | 2 (v1 readable) |
//! | [`FormatFamily::SceneReplayRuntime`] | `TRITSCENERTREPLAY` + `u32` LE | binary | 1 |
//!
//! # Entry points
//!
//! - [`migrate_text`] handles every text family (including the
//!   `TRITRUNTIMESAVE` container, which is UTF-8 text) and returns
//!   [`MigratedText`].
//! - [`migrate_binary`] handles the two container/binary families
//!   ([`FormatFamily::SceneRuntimeSave`] and
//!   [`FormatFamily::SceneReplayRuntime`]) and returns [`MigratedBinary`].
//! - [`current_version`], [`max_bytes`] and [`supported_families`] describe the
//!   baseline.
//!
//! `migrated` in both results is `true` only when something changed: the
//! version was upgraded (`from_version != to_version`) or the canonical output
//! differs from the input (for example a missing final newline was restored, a
//! v1 checkpoint/container was upgraded to v2, or a binary replay was
//! re-encoded). A canonical document at the current version migrates to
//! identical bytes with `migrated == false`.
//!
//! # Runtime save containers
//!
//! `TRITRUNTIMESAVE 1` and `TRITRUNTIMESAVE 2` files are text containers whose
//! payload is only meaningful together with the slot layout: `slot` and
//! `generation` must be valid, the FNV-1a 64 body digest and FNV-1a 128
//! payload digest must match, and the payload must parse as a
//! `SceneRuntimeCheckpoint` whose metadata (and, for v2 containers,
//! `checkpoint_version`) matches the header. All of that is validated by
//! [`trit_save::migrate_runtime_save_container`], which performs the complete
//! validation and canonical re-encoding in memory without touching the
//! filesystem:
//!
//! - v1 container -> canonical v2 container bytes (payload upgraded to v2
//!   checkpoint text, `checkpoint_version 2`, digests recomputed);
//! - v2 container -> validated canonical v2 container bytes (identical bytes
//!   for canonical input).
//!
//! Both [`migrate_text`] and [`migrate_binary`] accept the container and return
//! the canonical v2 container; future versions (`TRITRUNTIMESAVE 3`, ...) are
//! refused with [`MigrationError::FutureVersion`] before any decoding.
//!
//! # Adding a future version
//!
//! When a format gains version 3, bump [`current_version`] for that family,
//! extend `check_supported`'s accepted range, and add the upgrade arm for
//! `(family, 2)` in `upgrade_text` (or in `migrate_binary` for the binary
//! families) that maps parsed v2 data to v3 canonical output. The round-trip
//! check and the [`MigrationError`] contract stay unchanged.

use std::fmt;
use std::io;

use trit_anim::AnimationClip;
use trit_assets::ProjectConfig;
use trit_cook::{CookBundle, CookManifest};
use trit_replay::{RuntimeReplayError, SceneRuntimeReplay};
use trit_save::{migrate_runtime_save_container, SceneRuntimeSaveError};
use trit_scene::{ComponentRegistry, Prefab, PrefabLibrary, Scene, SceneDiff};
use trit_scene_runtime::SceneRuntimeCheckpoint;

/// Binary magic of the runtime replay format (`TRITSCENERTREPLAY`).
const REPLAY_MAGIC: &[u8; 17] = b"TRITSCENERTREPLAY";

/// How a format family is encoded on disk and in [`migrate_text`] /
/// [`migrate_binary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FormatEncoding {
    /// UTF-8 text with an LF-terminated header line (`<magic> <version>`).
    ///
    /// The `TRITRUNTIMESAVE` container is text in this sense even though
    /// [`migrate_binary`] also accepts it.
    Text,
    /// Binary container with a byte magic and a little-endian `u32` version.
    Binary,
}

/// The public data format families covered by the quality baseline.
///
/// Each family maps to one header or magic, one encoding ([`FormatFamily::encoding`])
/// and one frozen baseline version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FormatFamily {
    /// Scene text (`trit-scene 1`), handled by `trit_scene::Scene`.
    Scene,
    /// Prefab text (`trit-prefab 1`), handled by `trit_scene::Prefab`.
    Prefab,
    /// Prefab library text (`trit-prefab-lib 1`), handled by
    /// `trit_scene::PrefabLibrary`.
    PrefabLibrary,
    /// Component schema registry text (`trit-component-schema 1`), handled by
    /// `trit_scene::ComponentRegistry`.
    ComponentSchema,
    /// Scene diff text (`trit-scene-diff 1`), handled by
    /// `trit_scene::SceneDiff`.
    SceneDiff,
    /// Animation clip text (`trit-anim-clip 1`), handled by
    /// `trit_anim::AnimationClip`.
    AnimClip,
    /// Cook project configuration text (`trit-cook-project 1`), handled by
    /// `trit_assets::ProjectConfig`.
    CookProject,
    /// Cook manifest text (`trit-cook-manifest 1`), handled by
    /// `trit_cook::CookManifest`.
    CookManifest,
    /// Cook bundle text (`trit-cook-bundle 1`), handled by
    /// `trit_cook::CookBundle`.
    CookBundle,
    /// Runtime checkpoint text (`trit-scene-runtime-checkpoint 1` or `2`),
    /// handled by `trit_scene_runtime::SceneRuntimeCheckpoint`. Current
    /// version `2` adds the `system_states` section; version 1 remains
    /// readable and is upgraded to version 2.
    RuntimeCheckpoint,
    /// Runtime save container (`TRITRUNTIMESAVE 1` or `2`), handled by
    /// `trit_save::SceneRuntimeSaveLibrary` and
    /// `trit_save::migrate_runtime_save_container`. Current version `2` adds
    /// `checkpoint_version` and version 2 checkpoint payloads; version 1
    /// remains readable and is upgraded to version 2.
    SceneRuntimeSave,
    /// Runtime replay binary (`TRITSCENERTREPLAY` + version), handled by
    /// `trit_replay::SceneRuntimeReplay`.
    SceneReplayRuntime,
}

impl FormatFamily {
    /// Every supported family in documentation order.
    pub const ALL: [FormatFamily; 12] = [
        FormatFamily::Scene,
        FormatFamily::Prefab,
        FormatFamily::PrefabLibrary,
        FormatFamily::ComponentSchema,
        FormatFamily::SceneDiff,
        FormatFamily::AnimClip,
        FormatFamily::CookProject,
        FormatFamily::CookManifest,
        FormatFamily::CookBundle,
        FormatFamily::RuntimeCheckpoint,
        FormatFamily::SceneRuntimeSave,
        FormatFamily::SceneReplayRuntime,
    ];

    /// Stable short identifier (`scene`, `prefab`, `runtime_replay`, ...) used
    /// in diagnostics, documentation and test tables.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Scene => "scene",
            Self::Prefab => "prefab",
            Self::PrefabLibrary => "prefab_library",
            Self::ComponentSchema => "component_schema",
            Self::SceneDiff => "scene_diff",
            Self::AnimClip => "anim_clip",
            Self::CookProject => "cook_project",
            Self::CookManifest => "cook_manifest",
            Self::CookBundle => "cook_bundle",
            Self::RuntimeCheckpoint => "runtime_checkpoint",
            Self::SceneRuntimeSave => "runtime_save",
            Self::SceneReplayRuntime => "runtime_replay",
        }
    }

    /// Exact header name for text families (`trit-scene`, `TRITRUNTIMESAVE`,
    /// ...) or the magic bytes for binary families (`TRITSCENERTREPLAY`).
    #[must_use]
    pub const fn header(self) -> &'static str {
        match self {
            Self::Scene => "trit-scene",
            Self::Prefab => "trit-prefab",
            Self::PrefabLibrary => "trit-prefab-lib",
            Self::ComponentSchema => "trit-component-schema",
            Self::SceneDiff => "trit-scene-diff",
            Self::AnimClip => "trit-anim-clip",
            Self::CookProject => "trit-cook-project",
            Self::CookManifest => "trit-cook-manifest",
            Self::CookBundle => "trit-cook-bundle",
            Self::RuntimeCheckpoint => "trit-scene-runtime-checkpoint",
            Self::SceneRuntimeSave => "TRITRUNTIMESAVE",
            Self::SceneReplayRuntime => "TRITSCENERTREPLAY",
        }
    }

    /// Encoding of this family.
    #[must_use]
    pub const fn encoding(self) -> FormatEncoding {
        match self {
            Self::SceneReplayRuntime => FormatEncoding::Binary,
            _ => FormatEncoding::Text,
        }
    }

    /// Whether [`migrate_binary`] accepts this family (runtime replay and the
    /// runtime save container).
    #[must_use]
    pub const fn is_binary_entry_point(self) -> bool {
        matches!(self, Self::SceneRuntimeSave | Self::SceneReplayRuntime)
    }
}

impl fmt::Display for FormatFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A detected or supported `(family, version)` pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FormatVersion {
    /// The recognized format family.
    pub family: FormatFamily,
    /// The version found in the header/magic or the version being described.
    pub version: u32,
}

impl fmt::Display for FormatVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.family, self.version)
    }
}

/// Result of [`detect`]: a recognized family, its header version and encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DetectedFormat {
    /// The recognized format family.
    pub family: FormatFamily,
    /// The version read from the header/magic.
    pub version: u32,
    /// Encoding implied by the family.
    pub encoding: FormatEncoding,
}

impl DetectedFormat {
    /// The `(family, version)` pair without the encoding.
    #[must_use]
    pub const fn format_version(&self) -> FormatVersion {
        FormatVersion {
            family: self.family,
            version: self.version,
        }
    }
}

/// Why a migration failed.
#[derive(Debug)]
pub enum MigrationError {
    /// No known header or magic was recognized (empty input, garbage, a
    /// truncated header or a malformed version token).
    UnknownFormat,
    /// The header names a known family, but the version is neither the current
    /// one nor a future one (for example version `0`, when no public v0 format
    /// ever existed).
    UnsupportedVersion {
        /// Family read from the header.
        family: FormatFamily,
        /// Version found in the header.
        found: u32,
        /// Version this build supports ([`current_version`]).
        supported: u32,
    },
    /// The header names a known family and a version newer than this build
    /// supports. Refused instead of guessing at the layout.
    FutureVersion {
        /// Family read from the header.
        family: FormatFamily,
        /// Version found in the header.
        found: u32,
    },
    /// The document was recognized but rejected by the owning crate's strict
    /// parser or serializer, or it was passed to the wrong entry point (binary
    /// payload to [`migrate_text`] or a text-only family to [`migrate_binary`]).
    Parse(String),
    /// A filesystem operation failed while staging a runtime save container
    /// for validation under [`std::env::temp_dir`].
    Io(io::Error),
    /// The document exceeds the family's size limit ([`max_bytes`]).
    TooLarge,
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFormat => f.write_str("unrecognized format: no known header or magic"),
            Self::UnsupportedVersion {
                family,
                found,
                supported,
            } => write!(
                f,
                "{family}: version {found} is not supported (this build supports version {supported})"
            ),
            Self::FutureVersion { family, found } => write!(
                f,
                "{family}: version {found} is newer than the supported version {}",
                current_version(*family)
            ),
            Self::Parse(message) => write!(f, "invalid document: {message}"),
            Self::Io(error) => write!(f, "I/O error during migration: {error}"),
            Self::TooLarge => f.write_str("document exceeds the format size limit"),
        }
    }
}

impl std::error::Error for MigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// Result of a successful [`migrate_text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigratedText {
    /// Family detected from the header.
    pub family: FormatFamily,
    /// Version found in the input header (`1` or `2` for version 2 families,
    /// `1` for the others).
    pub from_version: u32,
    /// Version of the returned text ([`current_version`] of `family`: `2` for
    /// [`FormatFamily::RuntimeCheckpoint`] and
    /// [`FormatFamily::SceneRuntimeSave`], `1` for the others).
    pub to_version: u32,
    /// Canonical migrated text.
    pub text: String,
    /// `true` when the migration changed anything: the version was upgraded or
    /// the canonical output differs from the input text. A canonical document
    /// at [`current_version`] returns `migrated == false` and identical text.
    pub migrated: bool,
}

/// Result of a successful [`migrate_binary`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigratedBinary {
    /// Family detected from the magic.
    pub family: FormatFamily,
    /// Version found in the input header (`1` or `2` for
    /// [`FormatFamily::SceneRuntimeSave`], `1` for the replay format).
    pub from_version: u32,
    /// Version of the returned bytes ([`current_version`] of `family`).
    pub to_version: u32,
    /// `true` when the migration changed anything: the version was upgraded or
    /// the canonical encoding differs from the input bytes. Canonical payloads
    /// at [`current_version`] return `migrated == false` and identical bytes.
    pub migrated: bool,
    /// Canonical migrated bytes.
    pub bytes: Vec<u8>,
}

/// Current version of `family`.
///
/// [`FormatFamily::RuntimeCheckpoint`] and [`FormatFamily::SceneRuntimeSave`]
/// are at version `2` (with version `1` still accepted and upgraded by
/// migration); every other public format is still at version `1`.
#[must_use]
pub const fn current_version(family: FormatFamily) -> u32 {
    match family {
        FormatFamily::RuntimeCheckpoint | FormatFamily::SceneRuntimeSave => 2,
        FormatFamily::Scene
        | FormatFamily::Prefab
        | FormatFamily::PrefabLibrary
        | FormatFamily::ComponentSchema
        | FormatFamily::SceneDiff
        | FormatFamily::AnimClip
        | FormatFamily::CookProject
        | FormatFamily::CookManifest
        | FormatFamily::CookBundle
        | FormatFamily::SceneReplayRuntime => 1,
    }
}

/// Every supported format family in documentation order.
#[must_use]
pub fn supported_families() -> &'static [FormatFamily] {
    &FormatFamily::ALL
}

/// Largest accepted document size for `family`, in bytes.
///
/// For text families this bounds the UTF-8 text length (the same limits the
/// owning crates enforce); for [`FormatFamily::SceneRuntimeSave`] it is the
/// `.runtime.sav` container limit and for [`FormatFamily::SceneReplayRuntime`]
/// the encoded runtime replay limit.
#[must_use]
pub fn max_bytes(family: FormatFamily) -> Option<usize> {
    match family {
        FormatFamily::Scene | FormatFamily::Prefab => Some(trit_scene::MAX_TEXT_BYTES),
        FormatFamily::PrefabLibrary => Some(trit_scene::MAX_PREFAB_LIBRARY_BYTES),
        FormatFamily::ComponentSchema | FormatFamily::SceneDiff => Some(trit_scene::MAX_TEXT_BYTES),
        FormatFamily::AnimClip => Some(trit_anim::MAX_CLIP_TEXT_BYTES),
        FormatFamily::CookProject => Some(trit_assets::project::MAX_PROJECT_BYTES),
        FormatFamily::CookManifest => Some(trit_cook::MAX_MANIFEST_BYTES),
        FormatFamily::CookBundle => Some(trit_cook::MAX_BUNDLE_BYTES),
        FormatFamily::RuntimeCheckpoint => Some(trit_scene_runtime::MAX_CHECKPOINT_BYTES),
        FormatFamily::SceneRuntimeSave => Some(trit_save::MAX_SAVE_BYTES),
        FormatFamily::SceneReplayRuntime => Some(trit_replay::MAX_RUNTIME_REPLAY_BYTES),
    }
}

/// Recognizes a format family and version from the first bytes of a document.
///
/// Text families are recognized from an exact first line `<header> <version>`
/// where `<header>` is [`FormatFamily::header`] and `<version>` is a canonical
/// decimal `u32` (no leading zeros, no sign). A final `\n` is optional for
/// detection; extra tokens, `\r`, non-UTF-8 text, a truncated header or an
/// unknown name return `None`. The runtime replay format is recognized from
/// the 17-byte magic `TRITSCENERTREPLAY` followed by a little-endian `u32`
/// version (fewer than 21 bytes return `None`).
///
/// Detection deliberately returns versions other than the current one so that
/// [`migrate_text`] / [`migrate_binary`] can report
/// [`MigrationError::FutureVersion`] or [`MigrationError::UnsupportedVersion`].
#[must_use]
pub fn detect(bytes: &[u8]) -> Option<DetectedFormat> {
    if bytes.len() >= REPLAY_MAGIC.len() && &bytes[..REPLAY_MAGIC.len()] == REPLAY_MAGIC {
        let version_at = REPLAY_MAGIC.len();
        let version_end = version_at.checked_add(4)?;
        let raw = bytes.get(version_at..version_end)?;
        let version = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        return Some(DetectedFormat {
            family: FormatFamily::SceneReplayRuntime,
            version,
            encoding: FormatEncoding::Binary,
        });
    }
    let line_end = bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(bytes.len());
    let header = std::str::from_utf8(bytes.get(..line_end)?).ok()?;
    let (magic, version_token) = header.split_once(' ')?;
    let version = parse_canonical_u32(version_token)?;
    let family = FormatFamily::ALL
        .into_iter()
        .find(|family| family.encoding() == FormatEncoding::Text && family.header() == magic)?;
    Some(DetectedFormat {
        family,
        version,
        encoding: FormatEncoding::Text,
    })
}

/// Like [`detect`], but returns only the `(family, version)` pair.
#[must_use]
pub fn detect_format(bytes: &[u8]) -> Option<FormatVersion> {
    detect(bytes).map(|detected| detected.format_version())
}

/// Migrates a text document to the current canonical format version.
///
/// Accepts every text family in [`supported_families`] (including the
/// `TRITRUNTIMESAVE` text container). The steps are:
///
/// 1. [`detect`] the family and version; unknown headers return
///    [`MigrationError::UnknownFormat`].
/// 2. Check the version: anything newer than [`current_version`] is
///    [`MigrationError::FutureVersion`]; version `0` or any other version not
///    supported by this build is [`MigrationError::UnsupportedVersion`]. Both
///    version `1` and version `2` are accepted for
///    [`FormatFamily::RuntimeCheckpoint`] and
///    [`FormatFamily::SceneRuntimeSave`]; every other family accepts only
///    version `1`.
/// 3. Upgrade the document:
///    - `RuntimeCheckpoint`: a version 1 checkpoint is parsed with
///      `SceneRuntimeCheckpoint::from_text` and re-emitted with `try_to_text_v2`
///      (canonical version 2 text, including `system_states 0` when the
///      checkpoint is stateless); a version 2 checkpoint is validated and
///      re-emitted with `try_to_text` (which keeps version 2 for checkpoints
///      parsed from version 2 text, including stateful checkpoints).
///    - `SceneRuntimeSave`: the container is validated and re-encoded in
///      memory by `trit_save::migrate_runtime_save_container`; a version 1
///      container becomes a canonical version 2 container (payload upgraded to
///      version 2 checkpoint text, `checkpoint_version 2`, digests recomputed),
///      and a version 2 container is returned canonically.
///    - Every other family: version 1 is the frozen baseline, so the upgrade
///      is canonical re-serialization through the owning crate's strict parser
///      and `try_to_text` serializer.
/// 4. Verify the canonical output by parsing and re-serializing it a second
///    time; a mismatch is reported as [`MigrationError::Parse`].
///
/// `migrated` is `true` only when the version changed or the canonical output
/// differs from `text`; strict parsers already reject non-canonical documents,
/// so a canonical document at the current version returns identical text with
/// `migrated == false`.
pub fn migrate_text(text: &str) -> Result<MigratedText, MigrationError> {
    let detected = detect(text.as_bytes()).ok_or(MigrationError::UnknownFormat)?;
    check_supported(detected.family, detected.version)?;
    if detected.encoding == FormatEncoding::Binary {
        return Err(MigrationError::Parse(format!(
            "{} is a binary format; use migrate_binary",
            detected.family
        )));
    }
    let family = detected.family;
    let canonical = upgrade_text(family, detected.version, text)?;
    let reparsed = upgrade_text(family, current_version(family), &canonical)?;
    if reparsed != canonical {
        return Err(MigrationError::Parse(format!(
            "{family}: canonical text did not round-trip"
        )));
    }
    let to_version = current_version(family);
    let migrated = detected.version != to_version || canonical != text;
    Ok(MigratedText {
        family,
        from_version: detected.version,
        to_version,
        text: canonical,
        migrated,
    })
}

/// Migrates a binary or save-container document to the current canonical
/// format version.
///
/// Accepts [`FormatFamily::SceneReplayRuntime`] (binary
/// `TRITSCENERTREPLAY` + version) and [`FormatFamily::SceneRuntimeSave`]
/// (text `TRITRUNTIMESAVE` container). Text-only families passed here are
/// rejected with [`MigrationError::Parse`] naming [`migrate_text`]; callers
/// that do not know the format can branch on [`detect`].
///
/// - **Runtime replay**: the header version is checked first (future and
///   unknown versions are refused before any decode), then the whole payload
///   is decoded and validated with [`SceneRuntimeReplay::from_bytes`] and
///   re-encoded with [`SceneRuntimeReplay::to_bytes`]. A canonical v1 replay
///   re-encodes to identical bytes and is returned unchanged with
///   `migrated == false`; if re-encoding ever differs, the canonical encoding
///   is returned with `migrated == true`.
/// - **Runtime save**: the container (version 1 or 2) is validated end to end
///   in memory by `trit_save::migrate_runtime_save_container`: magic and
///   version, both digests, the payload checkpoint and its metadata (and
///   `checkpoint_version` for version 2 containers) are all checked. A
///   version 1 container is upgraded to canonical version 2 container bytes
///   (payload upgraded to version 2 checkpoint text, digests recomputed) with
///   `from_version = 1`, `to_version = 2`, `migrated = true`; a canonical
///   version 2 container is returned with identical bytes and
///   `migrated = false`.
pub fn migrate_binary(bytes: &[u8]) -> Result<MigratedBinary, MigrationError> {
    let detected = detect(bytes).ok_or(MigrationError::UnknownFormat)?;
    check_supported(detected.family, detected.version)?;
    let family = detected.family;
    if !family.is_binary_entry_point() {
        return Err(MigrationError::Parse(format!(
            "{family} is a text format; use migrate_text"
        )));
    }
    let to_version = current_version(family);
    match family {
        FormatFamily::SceneReplayRuntime => {
            let replay = SceneRuntimeReplay::from_bytes(bytes).map_err(|error| match error {
                RuntimeReplayError::UnsupportedVersion(found) => version_error(family, found),
                RuntimeReplayError::BadMagic => MigrationError::UnknownFormat,
                other => MigrationError::Parse(format!("runtime replay: {other}")),
            })?;
            let encoded = replay.to_bytes().map_err(|error| match error {
                RuntimeReplayError::LimitExceeded { .. } => MigrationError::TooLarge,
                other => MigrationError::Parse(format!("runtime replay re-encode: {other}")),
            })?;
            let migrated = encoded != bytes;
            Ok(MigratedBinary {
                family,
                from_version: detected.version,
                to_version,
                migrated,
                bytes: if migrated { encoded } else { bytes.to_vec() },
            })
        }
        FormatFamily::SceneRuntimeSave => {
            let migrated = migrate_runtime_save_container(bytes).map_err(save_error)?;
            if migrated.from_version != detected.version {
                return Err(MigrationError::Parse(format!(
                    "runtime save container: detected version {} disagrees with decoded version {}",
                    detected.version, migrated.from_version
                )));
            }
            if migrated.to_version != to_version {
                return Err(MigrationError::Parse(format!(
                    "runtime save container: migrated to version {} instead of {to_version}",
                    migrated.to_version
                )));
            }
            let changed = migrated.migrated || migrated.bytes != bytes;
            Ok(MigratedBinary {
                family,
                from_version: detected.version,
                to_version,
                migrated: changed,
                bytes: migrated.bytes,
            })
        }
        _ => Err(MigrationError::Parse(format!(
            "{family} is not a binary or save-container format; use migrate_text"
        ))),
    }
}

/// Refuses versions this build does not accept for `family`.
///
/// [`current_version`] families accept both the frozen version `1` baseline
/// and their current version (`1` or `2`). Anything above `current_version` is
/// a future version; version `0` and any other unknown version is unsupported.
fn check_supported(family: FormatFamily, found: u32) -> Result<(), MigrationError> {
    let supported = current_version(family);
    if found > supported {
        Err(MigrationError::FutureVersion { family, found })
    } else if found != 1 && found != supported {
        Err(MigrationError::UnsupportedVersion {
            family,
            found,
            supported,
        })
    } else {
        Ok(())
    }
}

/// Builds the version error for a family and version found during decoding.
fn version_error(family: FormatFamily, found: u32) -> MigrationError {
    match check_supported(family, found) {
        Err(error) => error,
        Ok(()) => MigrationError::Parse(format!("{family}: decoder rejected version {found}")),
    }
}

/// Upgrades a text document from `from_version` to [`current_version`] of
/// `family`.
///
/// Families still at version 1 use the frozen-baseline identity upgrade
/// (canonical re-serialization). The version 2 families upgrade v1 data to
/// canonical v2 output and canonicalize v2 input:
///
/// - `RuntimeCheckpoint`: v1 -> `from_text` -> `try_to_text_v2`; v2 ->
///   `from_text` -> `try_to_text` (keeps version 2 even without states).
/// - `SceneRuntimeSave`: both v1 and v2 go through
///   `trit_save::migrate_runtime_save_container`, which upgrades v1 containers
///   and canonicalizes v2 containers.
fn upgrade_text(
    family: FormatFamily,
    from_version: u32,
    text: &str,
) -> Result<String, MigrationError> {
    match (family, from_version) {
        (FormatFamily::RuntimeCheckpoint, 1) => {
            check_text_size(family, text)?;
            let value = SceneRuntimeCheckpoint::from_text(text).map_err(runtime_error)?;
            if value.format_version() != 1 {
                return Err(MigrationError::Parse(
                    "runtime_checkpoint: version 1 input decoded as version 2".to_owned(),
                ));
            }
            value.try_to_text_v2().map_err(runtime_error)
        }
        (FormatFamily::RuntimeCheckpoint, 2) => {
            check_text_size(family, text)?;
            let value = SceneRuntimeCheckpoint::from_text(text).map_err(runtime_error)?;
            value.try_to_text().map_err(runtime_error)
        }
        (FormatFamily::SceneRuntimeSave, 1) | (FormatFamily::SceneRuntimeSave, 2) => {
            let migrated = migrate_runtime_save_container(text.as_bytes()).map_err(save_error)?;
            if migrated.from_version != from_version {
                return Err(MigrationError::Parse(format!(
                    "runtime save container: expected version {from_version}, decoded version {}",
                    migrated.from_version
                )));
            }
            String::from_utf8(migrated.bytes).map_err(|_| {
                MigrationError::Parse("runtime save container is not UTF-8".to_owned())
            })
        }
        (_, 1) if current_version(family) == 1 => canonicalize_text(family, text),
        _ => Err(MigrationError::UnsupportedVersion {
            family,
            found: from_version,
            supported: current_version(family),
        }),
    }
}

/// Checks `text` against the family's documented size limit.
fn check_text_size(family: FormatFamily, text: &str) -> Result<(), MigrationError> {
    if let Some(limit) = max_bytes(family) {
        if text.len() > limit {
            return Err(MigrationError::TooLarge);
        }
    }
    Ok(())
}

/// Parses `text` with the owning crate's strict public parser and re-emits
/// canonical text after checking the family size limit.
fn canonicalize_text(family: FormatFamily, text: &str) -> Result<String, MigrationError> {
    check_text_size(family, text)?;
    match family {
        FormatFamily::Scene => {
            let value = Scene::from_text(text).map_err(scene_error)?;
            value.try_to_text().map_err(scene_error)
        }
        FormatFamily::Prefab => {
            let value = Prefab::from_text(text).map_err(scene_error)?;
            value.try_to_text().map_err(scene_error)
        }
        FormatFamily::PrefabLibrary => {
            let value = PrefabLibrary::from_text(text).map_err(scene_error)?;
            value.try_to_text().map_err(scene_error)
        }
        FormatFamily::ComponentSchema => {
            let value = ComponentRegistry::from_text(text).map_err(schema_error)?;
            value.try_to_text().map_err(schema_error)
        }
        FormatFamily::SceneDiff => {
            let value = SceneDiff::from_text(text).map_err(scene_error)?;
            value.try_to_text().map_err(scene_error)
        }
        FormatFamily::AnimClip => {
            let value = AnimationClip::from_text(text).map_err(anim_error)?;
            value.try_to_text().map_err(anim_error)
        }
        FormatFamily::CookProject => {
            let value = ProjectConfig::from_text(text).map_err(project_error)?;
            value.try_to_text().map_err(project_error)
        }
        FormatFamily::CookManifest => {
            let value = CookManifest::from_text(text).map_err(cook_manifest_error)?;
            value.try_to_text().map_err(cook_manifest_error)
        }
        FormatFamily::CookBundle => {
            let value = CookBundle::from_text(text).map_err(cook_bundle_error)?;
            value.try_to_text().map_err(cook_bundle_error)
        }
        FormatFamily::RuntimeCheckpoint => {
            let value = SceneRuntimeCheckpoint::from_text(text).map_err(runtime_error)?;
            value.try_to_text().map_err(runtime_error)
        }
        FormatFamily::SceneRuntimeSave => {
            let migrated = migrate_runtime_save_container(text.as_bytes()).map_err(save_error)?;
            String::from_utf8(migrated.bytes).map_err(|_| {
                MigrationError::Parse("runtime save container is not UTF-8".to_owned())
            })
        }
        FormatFamily::SceneReplayRuntime => Err(MigrationError::Parse(
            "runtime replay is a binary format; use migrate_binary".to_owned(),
        )),
    }
}

fn parse_error(error: impl fmt::Display) -> MigrationError {
    MigrationError::Parse(error.to_string())
}

fn scene_error(error: trit_scene::SceneError) -> MigrationError {
    match error {
        trit_scene::SceneError::TextTooLarge { .. } => MigrationError::TooLarge,
        other => parse_error(other),
    }
}

fn schema_error(error: trit_scene::SchemaError) -> MigrationError {
    match error {
        trit_scene::SchemaError::TextTooLarge { .. } => MigrationError::TooLarge,
        other => parse_error(other),
    }
}

fn anim_error(error: trit_anim::AnimError) -> MigrationError {
    match error {
        trit_anim::AnimError::TextTooLarge { .. } => MigrationError::TooLarge,
        other => parse_error(other),
    }
}

fn project_error(error: trit_assets::ProjectError) -> MigrationError {
    match error {
        trit_assets::ProjectError::TooLarge { .. } => MigrationError::TooLarge,
        other => parse_error(other),
    }
}

fn cook_manifest_error(error: trit_cook::CookError) -> MigrationError {
    match error {
        trit_cook::CookError::ManifestTooLarge { .. } => MigrationError::TooLarge,
        other => parse_error(other),
    }
}

fn cook_bundle_error(error: trit_cook::CookError) -> MigrationError {
    match error {
        trit_cook::CookError::BundleTooLarge { .. } => MigrationError::TooLarge,
        other => parse_error(other),
    }
}

fn runtime_error(error: trit_scene_runtime::SceneRuntimeError) -> MigrationError {
    match error {
        trit_scene_runtime::SceneRuntimeError::CheckpointTooLarge { .. } => {
            MigrationError::TooLarge
        }
        other => parse_error(other),
    }
}

fn save_error(error: SceneRuntimeSaveError) -> MigrationError {
    match error {
        SceneRuntimeSaveError::TooLarge { .. } => MigrationError::TooLarge,
        SceneRuntimeSaveError::Io(error) => MigrationError::Io(error),
        other => MigrationError::Parse(format!("runtime save container: {other}")),
    }
}

/// Parses a canonical decimal `u32` version token (digits only, no leading
/// zeros except for `0` itself, no sign, no whitespace).
fn parse_canonical_u32(token: &str) -> Option<u32> {
    let bytes = token.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    token.parse::<u32>().ok()
}
