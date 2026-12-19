//! Level packages: one manifest, several scene files, asset references.
//!
//! A package is a directory:
//!
//! ```text
//! level.manifest
//! scenes/scene-000.trit
//! scenes/scene-001.trit
//! assets/...            (referenced, not copied by this layer)
//! ```
//!
//! The manifest is the package layer; a scene file is the world layer. That
//! split is the point: scenes stay independently loadable, while the package
//! says which scenes belong to one level and which external assets it expects.
//! Assets are references (`name -> relative path`), not bytes: copying or
//! importing them is an editor/streaming concern.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use crate::{SceneError, World, WorldSet};

const PACK_HEADER_V1: &str = "trit-pack 1";
const PACK_HEADER_V2: &str = "trit-pack 2";
const MANIFEST: &str = "level.manifest";

/// The part of a package that is not its scenes.
///
/// A running loop owns the scenes; the package's name, asset table and scene
/// paths are what let it write those scenes back out as a package instead of a
/// lone scene file. Kept separate from [`LevelPack`] so a caller does not have
/// to hand the worlds back just to borrow the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackMeta {
    name: String,
    assets: Vec<Asset>,
    scene_files: Vec<String>,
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

fn parse_error(line: usize, message: impl Into<String>) -> PackError {
    PackError::Parse {
        line,
        message: message.into(),
    }
}

/// A set of scenes plus the manifest that names them.
#[derive(Debug, Default)]
pub struct LevelPack {
    name: String,
    assets: Vec<Asset>,
    scene_files: Vec<String>,
    worlds: WorldSet,
    next_asset: u64,
}

impl LevelPack {
    /// An empty package with a name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            next_asset: 1,
            ..Self::default()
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

    /// The package's name, asset table and scene paths, without its worlds.
    ///
    /// A caller that wants to save a different scene set under the same asset
    /// table (a running loop, an editor) keeps this and calls
    /// [`LevelPack::save_set`] with its own [`WorldSet`].
    pub fn meta(&self) -> PackMeta {
        PackMeta {
            name: self.name.clone(),
            assets: self.assets.clone(),
            scene_files: self.scene_files.clone(),
        }
    }

    /// Scene files, in load order.
    pub fn scene_files(&self) -> &[String] {
        &self.scene_files
    }

    /// Scenes, in manifest order.
    pub fn worlds(&self) -> &WorldSet {
        &self.worlds
    }

    /// Scenes, mutably.
    pub fn worlds_mut(&mut self) -> &mut WorldSet {
        &mut self.worlds
    }

    /// Consume the package and return its scenes (handy for `Runtime`).
    pub fn into_worlds(self) -> WorldSet {
        self.worlds
    }

    /// Add an external asset reference.
    ///
    /// The file is not checked here; [`LevelPack::missing_assets`] answers that
    /// against a concrete package directory.
    pub fn add_asset(
        &mut self,
        name: impl Into<String>,
        path: impl Into<String>,
    ) -> Result<u64, PackError> {
        let name = name.into();
        let path = path.into();
        validate_token(&name, "asset name", 0)?;
        validate_relative(&path, 0)?;
        if self.assets.iter().any(|asset| asset.name == name) {
            return Err(parse_error(0, format!("duplicate asset name `{name}`")));
        }
        let id = self.next_asset;
        self.next_asset = self.next_asset.saturating_add(1);
        self.assets.push(Asset { id, name, path });
        Ok(id)
    }

    /// Add a scene under the default path `scenes/scene-NNN.trit`.
    pub fn add_world(&mut self, world: World) -> Result<usize, PackError> {
        let path = format!("scenes/scene-{:03}.trit", self.scene_files.len());
        self.add_scene_file(world, path)
    }

    /// Add a scene under an explicit package-relative path.
    pub fn add_scene_file(
        &mut self,
        world: World,
        path: impl Into<String>,
    ) -> Result<usize, PackError> {
        let path = path.into();
        validate_relative(&path, 0)?;
        if self.scene_files.iter().any(|existing| existing == &path) {
            return Err(parse_error(0, format!("duplicate scene path `{path}`")));
        }
        self.scene_files.push(path);
        Ok(self.worlds.add(world))
    }

    /// Assets that do not resolve to regular files inside `dir`.
    pub fn missing_assets(&self, dir: impl AsRef<Path>) -> Vec<&Asset> {
        let root = dir.as_ref();
        self.assets
            .iter()
            .filter(|asset| resolve_package_file(root, &asset.path).is_err())
            .collect()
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

    /// Absolute path of a named asset inside `dir`.
    pub fn asset_path(&self, dir: impl AsRef<Path>, name: &str) -> Option<std::path::PathBuf> {
        self.asset_by_name(name)
            .map(|asset| dir.as_ref().join(&asset.path))
    }

    /// Absolute path of an asset by numeric id.
    pub fn asset_path_by_id(&self, dir: impl AsRef<Path>, id: u64) -> Option<std::path::PathBuf> {
        self.asset_by_id(id)
            .map(|asset| dir.as_ref().join(&asset.path))
    }

    /// The manifest text this package would write.
    pub fn manifest_text(&self) -> Result<String, PackError> {
        if let Some(error) =
            tick_mismatch(&self.scene_files, self.worlds.worlds(), self.worlds.ticks())
        {
            return Err(error);
        }
        manifest_text_for(
            &self.name,
            &self.assets,
            &self.scene_files,
            self.worlds.ticks(),
        )
    }

    /// Write a package from a metadata header and a live scene set.
    ///
    /// The worlds are borrowed, so a running loop can save without handing over
    /// ownership. Scene paths fall back to `scenes/scene-NNN.trit` when the
    /// header does not have one path per scene.
    pub fn save_set(
        meta: &PackMeta,
        worlds: &WorldSet,
        dir: impl AsRef<Path>,
    ) -> Result<(), PackError> {
        let scene_files = scene_files_for(meta, worlds.len());
        let scenes: Vec<&World> = worlds.worlds().iter().collect();
        save_package(
            &meta.name,
            &meta.assets,
            &scene_files,
            &scenes,
            worlds.ticks(),
            dir.as_ref(),
        )
    }

    /// Asset ids referenced by bodies or static boxes but not defined here.
    ///
    /// Returned sorted and unique. A standalone scene may carry any id; only a
    /// package promises that an id resolves to a path. Both kinds share the same
    /// asset id space, so a floor or a door must be declared just like a crate.
    pub fn unknown_asset_refs(&self) -> Vec<u64> {
        unknown_asset_refs_for(&self.assets, self.worlds.worlds().iter())
    }

    /// Write the package into `dir`.
    ///
    /// The directory must be absent or empty: writing over a non-empty package
    /// could leave scene files from the previous version behind, and a manifest
    /// that no longer mentions them is worse than a failed save.
    ///
    /// The write is staged in a sibling temporary directory and renamed into
    /// place only after every scene and the manifest are complete. A failure
    /// therefore leaves the target untouched instead of a half-written package.
    pub fn save(&self, dir: impl AsRef<Path>) -> Result<(), PackError> {
        if self.scene_files.len() != self.worlds.len() {
            return Err(PackError::Io(
                "scene file list and world count disagree".to_string(),
            ));
        }
        let scenes: Vec<&World> = self.worlds.worlds().iter().collect();
        save_package(
            &self.name,
            &self.assets,
            &self.scene_files,
            &scenes,
            self.worlds.ticks(),
            dir.as_ref(),
        )
    }

    /// Read a package from `dir`.
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, PackError> {
        let root = dir.as_ref();
        let text = std::fs::read_to_string(root.join(MANIFEST))?;
        let mut package = parse_manifest(&text)?;
        for path in &package.scene_files {
            let world = World::load_scene(resolve_package_file(root, path)?)?;
            if world.ticks() > package.worlds.ticks() {
                return Err(PackError::TickMismatch {
                    manifest: package.worlds.ticks(),
                    scene: path.clone(),
                    scene_ticks: world.ticks(),
                });
            }
            package.worlds.add(world);
        }
        if let Some(id) = package.unknown_asset_refs().first() {
            return Err(PackError::UnknownAsset(*id));
        }
        Ok(package)
    }
}

fn find_asset_by_id(assets: &[Asset], id: u64) -> Option<&Asset> {
    assets.iter().find(|asset| asset.id == id)
}

fn find_asset_by_name<'a>(assets: &'a [Asset], name: &str) -> Option<&'a Asset> {
    assets.iter().find(|asset| asset.name == name)
}

fn read_asset_limited(root: &Path, asset: &Asset, max_bytes: u64) -> Result<Vec<u8>, PackError> {
    let path = resolve_package_file(root, &asset.path)?;
    let file = std::fs::File::open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(PackError::Io(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let check_size = |size| {
        if size > max_bytes {
            Err(PackError::AssetTooLarge {
                id: asset.id,
                size,
                limit: max_bytes,
            })
        } else {
            Ok(())
        }
    };
    check_size(metadata.len())?;
    let mut bytes = Vec::new();
    (&file).take(max_bytes).read_to_end(&mut bytes)?;
    // Detect growth without reading even one byte beyond the caller's limit.
    check_size(file.metadata()?.len())?;
    Ok(bytes)
}

fn resolve_package_file(root: &Path, relative: &str) -> Result<PathBuf, PackError> {
    validate_relative(relative, 0)?;
    let root = std::fs::canonicalize(root)
        .map_err(|error| PackError::Io(format!("{}: {error}", root.display())))?;
    let joined = root.join(relative);
    let candidate = std::fs::canonicalize(&joined)
        .map_err(|error| PackError::Io(format!("{}: {error}", joined.display())))?;
    if !candidate.starts_with(&root) {
        return Err(PackError::Io(format!(
            "{relative} resolves outside package root {}",
            root.display()
        )));
    }
    if !std::fs::metadata(&candidate)?.is_file() {
        return Err(PackError::Io(format!(
            "{} is not a regular file",
            candidate.display()
        )));
    }
    Ok(candidate)
}

fn manifest_text_for(
    name: &str,
    assets: &[Asset],
    scene_files: &[String],
    ticks: u64,
) -> Result<String, PackError> {
    validate_token(name, "package name", 0)?;
    let mut out = String::new();
    let _ = writeln!(out, "{PACK_HEADER_V2}");
    let _ = writeln!(out, "name {name}");
    let _ = writeln!(out, "ticks {ticks}");
    for asset in assets {
        validate_token(&asset.name, "asset name", 0)?;
        validate_relative(&asset.path, 0)?;
        let _ = writeln!(out, "asset {} {} {}", asset.id, asset.name, asset.path);
    }
    for path in scene_files {
        validate_relative(path, 0)?;
        let _ = writeln!(out, "scene {path}");
    }
    let _ = writeln!(out, "end");
    Ok(out)
}

fn scene_files_for(meta: &PackMeta, scenes: usize) -> Vec<String> {
    if meta.scene_files.len() == scenes {
        return meta.scene_files.clone();
    }
    (0..scenes)
        .map(|index| format!("scenes/scene-{index:03}.trit"))
        .collect()
}

fn unknown_asset_refs_for<'a>(
    assets: &[Asset],
    worlds: impl IntoIterator<Item = &'a World>,
) -> Vec<u64> {
    let mut unknown: Vec<u64> = Vec::new();
    for world in worlds {
        for zone in world.zones() {
            for body in zone.bodies() {
                if body.asset != 0
                    && !assets.iter().any(|asset| asset.id == body.asset)
                    && !unknown.contains(&body.asset)
                {
                    unknown.push(body.asset);
                }
            }
            for wall in zone.statics() {
                let asset = world.static_asset(wall.id()).unwrap_or(0);
                if asset != 0
                    && !assets.iter().any(|known| known.id == asset)
                    && !unknown.contains(&asset)
                {
                    unknown.push(asset);
                }
            }
        }
    }
    unknown.sort_unstable();
    unknown
}

fn tick_mismatch<'a>(
    scene_files: &[String],
    worlds: impl IntoIterator<Item = &'a World>,
    ticks: u64,
) -> Option<PackError> {
    scene_files.iter().zip(worlds).find_map(|(path, world)| {
        (world.ticks() > ticks).then(|| PackError::TickMismatch {
            manifest: ticks,
            scene: path.clone(),
            scene_ticks: world.ticks(),
        })
    })
}

fn save_package(
    name: &str,
    assets: &[Asset],
    scene_files: &[String],
    worlds: &[&World],
    ticks: u64,
    root: &Path,
) -> Result<(), PackError> {
    if scene_files.len() != worlds.len() {
        return Err(PackError::Io(
            "scene file list and world count disagree".to_string(),
        ));
    }
    if let Some(error) = tick_mismatch(scene_files, worlds.iter().copied(), ticks) {
        return Err(error);
    }
    if let Some(id) = unknown_asset_refs_for(assets, worlds.iter().copied()).first() {
        return Err(PackError::UnknownAsset(*id));
    }
    let manifest = manifest_text_for(name, assets, scene_files, ticks)?;
    if root.exists() {
        if !root.is_dir() {
            return Err(PackError::NotEmpty(root.display().to_string()));
        }
        let mut entries = std::fs::read_dir(root)?;
        if entries.next().is_some() {
            return Err(PackError::NotEmpty(root.display().to_string()));
        }
    }

    let parent = root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let leaf = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("package");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!(".{leaf}.tmp-{}-{nanos}", std::process::id()));
    if temp.exists() {
        std::fs::remove_dir_all(&temp)?;
    }
    std::fs::create_dir_all(&temp)?;

    let staged = (|| -> Result<(), PackError> {
        for (path, world) in scene_files.iter().zip(worlds) {
            let target = temp.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(target, world.to_scene_text())?;
        }
        std::fs::write(temp.join(MANIFEST), &manifest)?;
        Ok(())
    })();
    if let Err(error) = staged {
        let _ = std::fs::remove_dir_all(&temp);
        return Err(error);
    }

    if root.exists() {
        std::fs::remove_dir(root)?;
    }
    if let Err(error) = std::fs::rename(&temp, root) {
        let _ = std::fs::remove_dir_all(&temp);
        return Err(error.into());
    }
    Ok(())
}

fn validate_token(value: &str, what: &str, line: usize) -> Result<(), PackError> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err(parse_error(
            line,
            format!("{what} must be non-empty and contain no whitespace"),
        ));
    }
    Ok(())
}

fn validate_relative(path: &str, line: usize) -> Result<(), PackError> {
    if path.is_empty() || path.contains('\\') {
        return Err(parse_error(
            line,
            "path must be non-empty and use `/` separators",
        ));
    }
    if path == MANIFEST {
        return Err(parse_error(
            line,
            "a scene or asset path cannot be the manifest itself",
        ));
    }
    if path.contains(':') {
        return Err(parse_error(
            line,
            "path must not contain Windows drive prefixes or alternate data streams",
        ));
    }
    if path.split('/').any(|part| part == "." || part == "..") {
        return Err(parse_error(
            line,
            "path must be relative to the package root and contain no `.` or `..`",
        ));
    }
    let path = Path::new(path);
    if path.is_absolute() {
        return Err(parse_error(
            line,
            "path must be relative to the package root",
        ));
    }
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(parse_error(
                line,
                "path must be relative to the package root and contain no `.` or `..`",
            ));
        }
    }
    Ok(())
}

fn parse_manifest(text: &str) -> Result<LevelPack, PackError> {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('#')
        })
        .map(|(index, line)| (index + 1, line.trim()));

    let (line, header) = lines
        .next()
        .ok_or_else(|| parse_error(1, "empty manifest"))?;
    let v1 = header == PACK_HEADER_V1;
    if !v1 && header != PACK_HEADER_V2 {
        return Err(parse_error(
            line,
            format!("expected `{PACK_HEADER_V1}` or `{PACK_HEADER_V2}`"),
        ));
    }

    let mut name = None;
    let mut ticks = None;
    let mut assets = Vec::new();
    let mut scene_files = Vec::new();
    let mut asset_names = HashSet::new();
    let mut asset_ids = HashSet::new();
    let mut next_asset = 1u64;
    let mut scene_paths = HashSet::new();

    loop {
        let (line, raw) = lines
            .next()
            .ok_or_else(|| parse_error(line, "missing `end`"))?;
        let fields: Vec<&str> = raw.split_whitespace().collect();
        match fields[0] {
            "name" => {
                if fields.len() != 2 {
                    return Err(parse_error(line, "expected `name <name>`"));
                }
                if name.is_some() {
                    return Err(parse_error(line, "duplicate `name`"));
                }
                validate_token(fields[1], "package name", line)?;
                name = Some(fields[1].to_string());
            }
            "ticks" => {
                if fields.len() != 2 {
                    return Err(parse_error(line, "expected `ticks <n>`"));
                }
                if ticks.is_some() {
                    return Err(parse_error(line, "duplicate `ticks`"));
                }
                ticks = Some(fields[1].parse::<u64>().map_err(|_| {
                    parse_error(line, format!("ticks `{}` is not a number", fields[1]))
                })?);
            }
            "asset" => {
                let (id, name, path) = if v1 {
                    if fields.len() != 3 {
                        return Err(parse_error(line, "expected `asset <name> <path>`"));
                    }
                    (next_asset, fields[1], fields[2])
                } else {
                    if fields.len() != 4 {
                        return Err(parse_error(line, "expected `asset <id> <name> <path>`"));
                    }
                    let id = fields[1].parse::<u64>().map_err(|_| {
                        parse_error(line, format!("asset id `{}` is not a number", fields[1]))
                    })?;
                    if id == 0 {
                        return Err(parse_error(line, "asset id starts at 1"));
                    }
                    (id, fields[2], fields[3])
                };
                validate_token(name, "asset name", line)?;
                validate_relative(path, line)?;
                if !asset_names.insert(name.to_string()) {
                    return Err(parse_error(line, format!("duplicate asset name `{name}`")));
                }
                if !asset_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate asset id `{id}`")));
                }
                next_asset = next_asset.max(id.saturating_add(1));
                assets.push(Asset {
                    id,
                    name: name.to_string(),
                    path: path.to_string(),
                });
            }
            "scene" => {
                if fields.len() != 2 {
                    return Err(parse_error(line, "expected `scene <path>`"));
                }
                validate_relative(fields[1], line)?;
                if !scene_paths.insert(fields[1].to_string()) {
                    return Err(parse_error(
                        line,
                        format!("duplicate scene path `{}`", fields[1]),
                    ));
                }
                scene_files.push(fields[1].to_string());
            }
            "end" => {
                if fields.len() != 1 {
                    return Err(parse_error(line, "expected `end`"));
                }
                break;
            }
            other => {
                return Err(parse_error(line, format!("unknown record `{other}`")));
            }
        }
    }

    if let Some((line, trailing)) = lines.next() {
        return Err(parse_error(
            line,
            format!("trailing line `{trailing}` after `end`"),
        ));
    }
    let name = name.ok_or_else(|| parse_error(1, "missing `name`"))?;
    let ticks = ticks.ok_or_else(|| parse_error(1, "missing `ticks`"))?;
    let mut worlds = WorldSet::new();
    worlds.ticks = ticks;
    Ok(LevelPack {
        name,
        assets,
        scene_files,
        worlds,
        next_asset,
    })
}
