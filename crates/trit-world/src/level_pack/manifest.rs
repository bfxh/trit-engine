//! Token / relative-path validation and manifest parsing.
//!
//! Split out of `level_pack.rs` in round 107; same code, own module.

use super::*;

pub(super) fn validate_token(value: &str, what: &str, line: usize) -> Result<(), PackError> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err(parse_error(
            line,
            format!("{what} must be non-empty and contain no whitespace"),
        ));
    }
    Ok(())
}

pub(super) fn validate_relative(path: &str, line: usize) -> Result<(), PackError> {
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

pub(super) fn parse_manifest(text: &str) -> Result<LevelPack, PackError> {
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
