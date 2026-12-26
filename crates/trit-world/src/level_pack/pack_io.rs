//! Asset lookup, package file resolution, manifest text and package saving helpers.
//!
//! Split out of `level_pack.rs` in round 107; same code, own module.

use super::*;

pub(super) fn find_asset_by_id(assets: &[Asset], id: u64) -> Option<&Asset> {
    assets.iter().find(|asset| asset.id == id)
}

pub(super) fn find_asset_by_name<'a>(assets: &'a [Asset], name: &str) -> Option<&'a Asset> {
    assets.iter().find(|asset| asset.name == name)
}

pub(super) fn read_asset_limited(
    root: &Path,
    asset: &Asset,
    max_bytes: u64,
) -> Result<Vec<u8>, PackError> {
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

pub(super) fn resolve_package_file(root: &Path, relative: &str) -> Result<PathBuf, PackError> {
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

pub(super) fn manifest_text_for(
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

pub(super) fn scene_files_for(meta: &PackMeta, scenes: usize) -> Vec<String> {
    if meta.scene_files.len() == scenes {
        return meta.scene_files.clone();
    }
    (0..scenes)
        .map(|index| format!("scenes/scene-{index:03}.trit"))
        .collect()
}

pub(super) fn unknown_asset_refs_for<'a>(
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

pub(super) fn tick_mismatch<'a>(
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

pub(super) fn save_package(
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
