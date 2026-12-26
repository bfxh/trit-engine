//! `LevelPack` impl.
//!
//! Split out of `level_pack.rs` in round 107; same code, own module.

use super::*;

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
