//! Mod host: directory scan, governance checks, stable load order, fingerprints and
//! bounded command emission.
//!
//! What this host is: an in-process governance gate (manifest, dependencies, conflicts,
//! cycles, API range, capability allowlist, entry containment) plus a deterministic script
//! runner that only produces a sorted command queue. It never holds a mutable world.
//! Governance failures reject the load; script compile errors and runtime traps disable only
//! the offending mod and are reported through [`ModHost::diagnostics`].
//!
//! What it is not: no WASM engine, no native loading, no encryption or signatures (the
//! fingerprint is a deterministic non-cryptographic digest), and the capability allowlist is
//! admission control rather than a security sandbox. Entry containment canonicalizes paths
//! once; it does not defend against a concurrent untrusted writer swapping files afterwards.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use trit_kernel::Tick;

use crate::manifest::{
    parse_manifest, ApiVersion, Authority, Capabilities, Determinism, Kind, LoadPhase, Manifest,
    ManifestError, ModId, Side, Version,
};
use crate::script::{Budgets, Command, Hook, RuntimeError, Script, ScriptState, Value};

mod fingerprint;
mod mod_host;
mod package;
mod resolve;
mod types;

use self::fingerprint::*;
pub(crate) use self::mod_host::Candidate;
pub use self::mod_host::ModHost;
pub(crate) use self::package::prepare_candidates;
pub(crate) use self::resolve::enabled_optional;
pub use self::resolve::{
    stable_load_order, CommandOrigin, Compatibility, LoadedMod, Mismatch, ModEntry, QueuedCommand,
};
pub use self::types::{DiagCode, Diagnostic, Fingerprint, HostConfig, LoadError};
