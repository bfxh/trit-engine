//! Candidate preparation, package scanning and entry resolution.
//!
//! Split out of `host.rs` in round 107; same code, own module.

use super::*;

/// Scans `root`, validates package policy and computes the deterministic load order.
///
/// Shared by [`ModHost::load`] and [`crate::scene_host::SceneModHost::load`]: everything
/// up to (but excluding) script compilation and `on_load` execution. Returns the sorted
/// candidates, the stable load order and the id -> version map used for optional
/// dependency activation.
/// Prepared candidates, load order and id -> version map for optional dependencies.
pub(crate) type PreparedCandidates = (Vec<Candidate>, Vec<ModId>, BTreeMap<ModId, Version>);

pub(crate) fn prepare_candidates(
    root: &Path,
    config: &HostConfig,
) -> Result<PreparedCandidates, LoadError> {
    let read_dir = fs::read_dir(root).map_err(|err| {
        LoadError::from(vec![Diagnostic::new(
            None,
            DiagCode::ScanFailed,
            format!("cannot read mod directory `{}`: {err}", root.display()),
        )])
    })?;
    let mut scan_diagnostics: Vec<Diagnostic> = Vec::new();
    let mut dirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in read_dir {
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.is_dir() && path.join("mod.toml").is_file() {
                    dirs.push((entry.file_name().to_string_lossy().into_owned(), path));
                }
            }
            Err(err) => scan_diagnostics.push(Diagnostic::new(
                None,
                DiagCode::ScanFailed,
                format!("cannot read an entry of `{}`: {err}", root.display()),
            )),
        }
    }
    if !scan_diagnostics.is_empty() {
        return Err(LoadError::from(scan_diagnostics));
    }
    dirs.sort();

    let mut candidates: Vec<Candidate> = Vec::new();
    for (dir_name, dir) in &dirs {
        match scan_package(dir, dir_name, config) {
            Ok(candidate) => candidates.push(candidate),
            Err(mut diagnostics) => scan_diagnostics.append(&mut diagnostics),
        }
    }
    if !scan_diagnostics.is_empty() {
        return Err(LoadError::from(scan_diagnostics));
    }

    candidates.sort_by(|a, b| {
        a.manifest
            .id
            .cmp(&b.manifest.id)
            .then_with(|| a.dir_name.cmp(&b.dir_name))
    });

    let mut duplicate_diagnostics = Vec::new();
    let mut start = 0;
    while start < candidates.len() {
        let mut end = start + 1;
        while end < candidates.len() && candidates[end].manifest.id == candidates[start].manifest.id
        {
            end += 1;
        }
        if end - start > 1 {
            for candidate in &candidates[start..end] {
                duplicate_diagnostics.push(Diagnostic::new(
                    Some(candidate.manifest.id.clone()),
                    DiagCode::DuplicateId,
                    format!(
                        "duplicate mod id `{}` (directory `{}`)",
                        candidate.manifest.id, candidate.dir_name
                    ),
                ));
            }
        }
        start = end;
    }
    if !duplicate_diagnostics.is_empty() {
        return Err(LoadError::from(duplicate_diagnostics));
    }

    let mut policy_diagnostics = Vec::new();
    for candidate in &candidates {
        let manifest = &candidate.manifest;
        let id = Some(manifest.id.clone());
        if manifest.kind != Kind::Script {
            policy_diagnostics.push(Diagnostic::new(
                id.clone(),
                DiagCode::UnsupportedKind,
                format!(
                    "kind `{}` is not hostable: this host runs `script` mods only (no native or data loader)",
                    manifest.kind
                ),
            ));
        }
        if !manifest.api.matches(config.api) {
            policy_diagnostics.push(Diagnostic::new(
                id.clone(),
                DiagCode::ApiIncompatible,
                format!(
                    "requires api {} but the host provides {}",
                    manifest.api, config.api
                ),
            ));
        }
        let mut declared: BTreeSet<&String> = BTreeSet::new();
        declared.extend(manifest.capabilities.read.iter());
        declared.extend(manifest.capabilities.write.iter());
        for capability in declared {
            if !config.allow_capabilities.contains(capability) {
                policy_diagnostics.push(Diagnostic::new(
                    id.clone(),
                    DiagCode::CapabilityDenied,
                    format!("capability `{capability}` is not in the host allowlist"),
                ));
            }
        }
    }
    if !policy_diagnostics.is_empty() {
        return Err(LoadError::from(policy_diagnostics));
    }

    let manifests: Vec<Manifest> = candidates
        .iter()
        .map(|candidate| candidate.manifest.clone())
        .collect();
    let order = stable_load_order(&manifests)?;
    let versions: BTreeMap<ModId, Version> = candidates
        .iter()
        .map(|candidate| (candidate.manifest.id.clone(), candidate.manifest.version))
        .collect();
    Ok((candidates, order, versions))
}

pub(crate) fn scan_package(
    dir: &Path,
    dir_name: &str,
    config: &HostConfig,
) -> Result<Candidate, Vec<Diagnostic>> {
    let base = fs::canonicalize(dir).map_err(|err| {
        vec![Diagnostic::new(
            None,
            DiagCode::EntryPath,
            format!("mod directory `{dir_name}` cannot be resolved: {err}"),
        )]
    })?;
    let manifest_bytes = fs::read(base.join("mod.toml")).map_err(|err| {
        vec![Diagnostic::new(
            None,
            DiagCode::ManifestRead,
            format!("`{dir_name}/mod.toml` cannot be read: {err}"),
        )]
    })?;
    if manifest_bytes.len() > config.budgets.max_manifest_bytes {
        return Err(vec![Diagnostic::new(
            None,
            DiagCode::ManifestRead,
            format!(
                "`{dir_name}/mod.toml` is {} bytes, limit is {}",
                manifest_bytes.len(),
                config.budgets.max_manifest_bytes
            ),
        )]);
    }
    let manifest_text = String::from_utf8(manifest_bytes).map_err(|_| {
        vec![Diagnostic::new(
            None,
            DiagCode::ManifestRead,
            format!("`{dir_name}/mod.toml` is not valid UTF-8"),
        )]
    })?;
    let manifest = parse_manifest(&manifest_text).map_err(|err: ManifestError| {
        vec![Diagnostic::new(
            None,
            DiagCode::ManifestInvalid,
            format!("`{dir_name}/mod.toml`: {err}"),
        )]
    })?;

    let mod_id = Some(manifest.id.clone());
    let mut diagnostics = Vec::new();
    let mut script_source = String::new();
    let mut script_bytes: Vec<u8> = Vec::new();
    let mut compile_error: Option<String> = None;

    if manifest.kind == Kind::Script {
        match &manifest.entry.script {
            Some(relative) => match resolve_entry(&base, relative, false) {
                Ok(path) => match fs::read(&path) {
                    Ok(bytes) => match String::from_utf8(bytes.clone()) {
                        Ok(text) => {
                            script_source = text;
                            script_bytes = bytes;
                        }
                        Err(_) => {
                            script_bytes = bytes;
                            compile_error =
                                Some(format!("entry.script `{relative}` is not valid UTF-8"));
                        }
                    },
                    Err(err) => diagnostics.push(Diagnostic::new(
                        mod_id.clone(),
                        DiagCode::EntryPath,
                        format!("entry.script `{relative}` cannot be read: {err}"),
                    )),
                },
                Err(why) => diagnostics.push(Diagnostic::new(
                    mod_id.clone(),
                    DiagCode::EntryPath,
                    format!("entry.script `{relative}` {why}"),
                )),
            },
            None => diagnostics.push(Diagnostic::new(
                mod_id.clone(),
                DiagCode::EntryPath,
                "kind `script` requires entry.script".to_owned(),
            )),
        }
        if let Some(relative) = &manifest.entry.data {
            if let Err(why) = resolve_entry(&base, relative, true) {
                diagnostics.push(Diagnostic::new(
                    mod_id.clone(),
                    DiagCode::EntryPath,
                    format!("entry.data `{relative}` {why}"),
                ));
            }
        }
    }

    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    let fingerprint = compute_fingerprint(&manifest, &script_bytes);
    Ok(Candidate {
        dir_name: dir_name.to_owned(),
        manifest,
        fingerprint,
        script_source,
        compile_error,
    })
}

/// Resolve an entry path against the canonical mod directory: canonicalize (following
/// symlinks), require the result to stay under `base`, then require a regular file (or a
/// file/directory when `allow_dir`). Lexical safety (`..`, absolute paths) was already
/// enforced by manifest parsing; this is the filesystem half of the check.
pub(super) fn resolve_entry(
    base: &Path,
    relative: &str,
    allow_dir: bool,
) -> Result<PathBuf, String> {
    let joined = base.join(relative);
    let canonical =
        fs::canonicalize(&joined).map_err(|err| format!("cannot be resolved: {err}"))?;
    if !canonical.starts_with(base) {
        return Err("escapes the mod directory".to_owned());
    }
    let metadata = fs::metadata(&canonical).map_err(|err| format!("cannot be inspected: {err}"))?;
    if metadata.is_dir() {
        if allow_dir {
            return Ok(canonical);
        }
        return Err("is a directory, expected a regular file".to_owned());
    }
    if !metadata.is_file() {
        return Err("is not a regular file".to_owned());
    }
    Ok(canonical)
}
