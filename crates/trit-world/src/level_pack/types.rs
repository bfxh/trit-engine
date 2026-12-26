//! Level-pack constants, metadata, assets, errors and the `LevelPack` record.
//!
//! Split out of `level_pack.rs` in round 107; same code, own module.

use super::*;

pub(super) const PACK_HEADER_V1: &str = "trit-pack 1";

pub(super) const PACK_HEADER_V2: &str = "trit-pack 2";

pub(super) const MANIFEST: &str = "level.manifest";

/// The part of a package that is not its scenes.
///
/// A running loop owns the scenes; the package's name, asset table and scene
/// paths are what let it write those scenes back out as a package instead of a
/// lone scene file. Kept separate from [`LevelPack`] so a caller does not have
/// to hand the worlds back just to borrow the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackMeta {
    pub(super) name: String,
    pub(super) assets: Vec<Asset>,
    pub(super) scene_files: Vec<String>,
}

impl PackMeta {
    /// An empty package header with a name and no assets or scene paths.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            assets: Vec::new(),
            scene_files: Vec::new(),
        }
    }

    /// Package name, as written in the manifest.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Assets this package references, in manifest order.
    pub fn assets(&self) -> &[Asset] {
        &self.assets
    }

    /// Find an asset reference by numeric id without accessing the filesystem.
    pub fn asset_by_id(&self, id: u64) -> Option<&Asset> {
        find_asset_by_id(&self.assets, id)
    }

    /// Find an asset reference by exact name without accessing the filesystem.
    pub fn asset_by_name(&self, name: &str) -> Option<&Asset> {
        find_asset_by_name(&self.assets, name)
    }

    /// Resolve a named asset to a canonical regular file inside the canonical package root.
    pub fn resolve_asset(&self, dir: impl AsRef<Path>, name: &str) -> Result<PathBuf, PackError> {
        let asset = self
            .asset_by_name(name)
            .ok_or_else(|| PackError::UnknownAssetName(name.to_string()))?;
        resolve_package_file(dir.as_ref(), &asset.path)
    }

    /// Resolve an asset id to a canonical regular file inside the canonical package root.
    pub fn resolve_asset_by_id(
        &self,
        dir: impl AsRef<Path>,
        id: u64,
    ) -> Result<PathBuf, PackError> {
        let asset = self.asset_by_id(id).ok_or(PackError::UnknownAsset(id))?;
        resolve_package_file(dir.as_ref(), &asset.path)
    }

    /// Read a named asset's raw bytes without decoding, importing or caching them.
    pub fn read_asset(&self, dir: impl AsRef<Path>, name: &str) -> Result<Vec<u8>, PackError> {
        self.read_asset_limited(dir, name, u64::MAX)
    }

    /// Read an asset id's raw bytes without decoding, importing or caching them.
    pub fn read_asset_by_id(&self, dir: impl AsRef<Path>, id: u64) -> Result<Vec<u8>, PackError> {
        self.read_asset_by_id_limited(dir, id, u64::MAX)
    }

    /// Read at most `max_bytes` from a named asset, returning `AssetTooLarge` instead of truncating.
    pub fn read_asset_limited(
        &self,
        dir: impl AsRef<Path>,
        name: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>, PackError> {
        let asset = self
            .asset_by_name(name)
            .ok_or_else(|| PackError::UnknownAssetName(name.to_string()))?;
        read_asset_limited(dir.as_ref(), asset, max_bytes)
    }

    /// Read at most `max_bytes` from an asset id, returning `AssetTooLarge` instead of truncating.
    pub fn read_asset_by_id_limited(
        &self,
        dir: impl AsRef<Path>,
        id: u64,
        max_bytes: u64,
    ) -> Result<Vec<u8>, PackError> {
        let asset = self.asset_by_id(id).ok_or(PackError::UnknownAsset(id))?;
        read_asset_limited(dir.as_ref(), asset, max_bytes)
    }

    /// Scene paths, in load order, when the package still has one path per scene.
    pub fn scene_files(&self) -> &[String] {
        &self.scene_files
    }
}

/// One external asset a package expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    /// Numeric id written into a body's `asset` field.
    pub id: u64,
    /// Stable name used by scenes / tools.
    pub name: String,
    /// Path relative to the package root, using `/` separators.
    pub path: String,
}

/// Why a package could not be read or written.
#[derive(Debug)]
pub enum PackError {
    /// The manifest did not match the format.
    Parse {
        /// 1-based line in the manifest.
        line: usize,
        /// What was wrong.
        message: String,
    },
    /// A file operation failed.
    Io(String),
    /// A scene file failed to parse.
    Scene(SceneError),
    /// `save` refuses to mix a new package into an existing directory.
    NotEmpty(String),
    /// An asset id is not defined in the manifest.
    UnknownAsset(u64),
    /// An asset name is not defined in the manifest.
    UnknownAssetName(String),
    /// An asset exceeds the caller's byte limit.
    AssetTooLarge {
        /// The requested asset id.
        id: u64,
        /// File size observed on the opened file.
        size: u64,
        /// Maximum number of bytes the caller permits.
        limit: u64,
    },
    /// The package clock is behind one of its scene files.
    TickMismatch {
        /// Tick count written in the manifest.
        manifest: u64,
        /// Scene file that is ahead.
        scene: String,
        /// Tick count stored in that scene.
        scene_ticks: u64,
    },
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse { line, message } => write!(f, "pack line {line}: {message}"),
            Self::Io(message) => write!(f, "pack io: {message}"),
            Self::Scene(error) => write!(f, "pack scene: {error}"),
            Self::NotEmpty(path) => write!(f, "pack directory is not empty: {path}"),
            Self::UnknownAsset(id) => write!(f, "unknown asset id {id}"),
            Self::UnknownAssetName(name) => write!(f, "unknown asset name `{name}`"),
            Self::AssetTooLarge { id, size, limit } => {
                write!(f, "asset {id} is {size} bytes, exceeding limit {limit}")
            }
            Self::TickMismatch {
                manifest,
                scene,
                scene_ticks,
            } => write!(
                f,
                "pack tick {manifest} is behind scene {scene} at tick {scene_ticks}"
            ),
        }
    }
}

impl std::error::Error for PackError {}

impl From<io::Error> for PackError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<SceneError> for PackError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

pub(super) fn parse_error(line: usize, message: impl Into<String>) -> PackError {
    PackError::Parse {
        line,
        message: message.into(),
    }
}

/// A set of scenes plus the manifest that names them.
#[derive(Debug, Default)]
pub struct LevelPack {
    pub(super) name: String,
    pub(super) assets: Vec<Asset>,
    pub(super) scene_files: Vec<String>,
    pub(super) worlds: WorldSet,
    pub(super) next_asset: u64,
}
