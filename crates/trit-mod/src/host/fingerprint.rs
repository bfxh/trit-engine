//! FNV-128 fingerprint helpers for loaded mod packages.
//!
//! Split out of `host.rs` in round 107; same code, own module.

use super::*;

pub(super) const FNV128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;

pub(super) const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

pub(super) fn fnv_feed(hash: &mut u128, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u128::from(*byte);
        *hash = hash.wrapping_mul(FNV128_PRIME);
    }
}

pub(super) fn fnv_str(hash: &mut u128, text: &str) {
    fnv_feed(hash, &(text.len() as u64).to_le_bytes());
    fnv_feed(hash, text.as_bytes());
}

pub(super) fn fnv_opt_str(hash: &mut u128, text: Option<&str>) {
    match text {
        Some(text) => {
            fnv_feed(hash, &[1]);
            fnv_str(hash, text);
        }
        None => fnv_feed(hash, &[0]),
    }
}

pub(super) fn compute_fingerprint(manifest: &Manifest, script_source: &[u8]) -> Fingerprint {
    let mut hash = FNV128_OFFSET;
    fnv_str(&mut hash, manifest.id.as_str());
    fnv_str(&mut hash, &manifest.version.to_string());
    fnv_str(&mut hash, manifest.kind.as_str());
    fnv_str(&mut hash, &manifest.api.to_string());
    fnv_str(&mut hash, manifest.side.as_str());
    fnv_str(&mut hash, manifest.authority.as_str());
    fnv_str(&mut hash, manifest.determinism.as_str());
    fnv_str(&mut hash, manifest.load_phase.as_str());
    fnv_opt_str(&mut hash, manifest.entry.script.as_deref());
    fnv_opt_str(&mut hash, manifest.entry.data.as_deref());
    for table in [
        &manifest.dependencies,
        &manifest.optional,
        &manifest.conflicts,
    ] {
        fnv_feed(&mut hash, &(table.len() as u64).to_le_bytes());
        for (id, req) in table {
            fnv_str(&mut hash, id.as_str());
            fnv_str(&mut hash, &req.to_string());
        }
    }
    for set in [&manifest.capabilities.read, &manifest.capabilities.write] {
        fnv_feed(&mut hash, &(set.len() as u64).to_le_bytes());
        for capability in set {
            fnv_str(&mut hash, capability);
        }
    }
    fnv_feed(&mut hash, &(script_source.len() as u64).to_le_bytes());
    fnv_feed(&mut hash, script_source);
    Fingerprint(hash)
}
