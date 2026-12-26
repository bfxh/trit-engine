//! Manifest model enums and records: kind, side, authority, determinism, load phase, entries, capabilities, manifest.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

/// Mod kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// Data-only definitions.
    Data,
    /// Bytecode script hosted by this crate.
    Script,
    /// Native library (parsed, never loaded here).
    Native,
    /// Asset-only package.
    Asset,
    /// Full game pack.
    Game,
}

impl Kind {
    /// Parse one of `data`, `script`, `native`, `asset`, `game`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "data" => Self::Data,
            "script" => Self::Script,
            "native" => Self::Native,
            "asset" => Self::Asset,
            "game" => Self::Game,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Script => "script",
            Self::Native => "native",
            Self::Asset => "asset",
            Self::Game => "game",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which side loads the mod.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    /// Client only.
    Client,
    /// Server only.
    Server,
    /// Both sides.
    Both,
}

impl Side {
    /// Parse one of `client`, `server`, `both`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "client" => Self::Client,
            "server" => Self::Server,
            "both" => Self::Both,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
            Self::Both => "both",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who may change authoritative state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Authority {
    /// Authoritative on the server; requires side `server`/`both` and determinism `D1`/`D2`.
    Server,
    /// Local presentation only; requires side `client`/`both`.
    Client,
    /// Shared read plus server-validated commands; requires side `both`.
    Shared,
}

impl Authority {
    /// Parse one of `server`, `client`, `shared`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "server" => Self::Server,
            "client" => Self::Client,
            "shared" => Self::Shared,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
            Self::Shared => "shared",
        }
    }
}

impl fmt::Display for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Determinism class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Determinism {
    /// Visual only.
    D0,
    /// Replay-consistent on the same binary/platform.
    D1,
    /// Bit-exact across platforms.
    D2,
}

impl Determinism {
    /// Parse one of `D0`, `D1`, `D2`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "D0" => Self::D0,
            "D1" => Self::D1,
            "D2" => Self::D2,
            _ => return None,
        })
    }

    /// Canonical name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::D0 => "D0",
            Self::D1 => "D1",
            Self::D2 => "D2",
        }
    }
}

impl fmt::Display for Determinism {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Load phase, earliest to latest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LoadPhase {
    /// Data definitions only; no scripts.
    Data,
    /// Registry construction only; no scripts.
    Registry,
    /// World setup: scripts run `on_load` only.
    World,
    /// Per-tick runtime: scripts run `on_load` and `on_tick`.
    Runtime,
}

impl LoadPhase {
    /// Parse one of `data`, `registry`, `world`, `runtime`.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "data" => Self::Data,
            "registry" => Self::Registry,
            "world" => Self::World,
            "runtime" => Self::Runtime,
            _ => return None,
        })
    }

    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Registry => "registry",
            Self::World => "world",
            Self::Runtime => "runtime",
        }
    }

    /// Order rank: `data` 0 < `registry` 1 < `world` 2 < `runtime` 3.
    pub fn rank(self) -> u8 {
        match self {
            Self::Data => 0,
            Self::Registry => 1,
            Self::World => 2,
            Self::Runtime => 3,
        }
    }
}

impl fmt::Display for LoadPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Entry paths relative to the mod directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Script source path (required for `kind = "script"`, rejected at load for other kinds).
    pub script: Option<String>,
    /// Optional data file or directory path.
    pub data: Option<String>,
}

/// Declared read/write capabilities. These are admission-control declarations, not a sandbox.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Capabilities {
    /// Read capabilities.
    pub read: BTreeSet<String>,
    /// Write capabilities.
    pub write: BTreeSet<String>,
}

impl Capabilities {
    /// True when neither read nor write capabilities are declared.
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty()
    }
}

/// A parsed and validated `mod.toml` manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Global mod id.
    pub id: ModId,
    /// Mod version.
    pub version: Version,
    /// Mod kind.
    pub kind: Kind,
    /// Target API requirement.
    pub api: ApiReq,
    /// Load side.
    pub side: Side,
    /// Authority level.
    pub authority: Authority,
    /// Determinism class.
    pub determinism: Determinism,
    /// Load phase.
    pub load_phase: LoadPhase,
    /// Entry paths.
    pub entry: Entry,
    /// Required dependencies: id -> version constraint.
    pub dependencies: BTreeMap<ModId, VersionReq>,
    /// Optional dependencies: id -> version constraint.
    pub optional: BTreeMap<ModId, VersionReq>,
    /// Conflicts: id -> version constraint.
    pub conflicts: BTreeMap<ModId, VersionReq>,
    /// Declared capabilities.
    pub capabilities: Capabilities,
}
