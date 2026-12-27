//! Scene-file format constants, `SceneError`, `Reader` and primitive token readers.

use super::*;

pub(super) const WORLD_HEADER_V1: &str = "trit-world 1";

pub(super) const WORLD_HEADER_V2: &str = "trit-world 2";

pub(super) const WORLD_HEADER_V3: &str = "trit-world 3";

pub(super) const WORLD_HEADER_V4: &str = "trit-world 4";

pub(super) const WORLD_HEADER_V5: &str = "trit-world 5";

pub(super) const WORLD_HEADER_V6: &str = "trit-world 6";

pub(super) const WORLD_HEADER_V7: &str = "trit-world 7";

pub(super) const WORLD_HEADER_V8: &str = "trit-world 8";

pub(super) const WORLD_HEADER_V9: &str = "trit-world 9";

pub(super) const WORLD_HEADER_V10: &str = "trit-world 10";

pub(super) const WORLD_HEADER_V11: &str = "trit-world 11";

pub(super) const WORLD_HEADER_V12: &str = "trit-world 12";

pub(super) const WORLD_HEADER_V13: &str = "trit-world 13";

pub(super) const WORLD_HEADER_V14: &str = "trit-world 14";

pub(super) const WORLD_HEADER_V15: &str = "trit-world 15";

pub(super) const WORLD_HEADER_V16: &str = "trit-world 16";

pub(super) const WORLD_HEADER_V17: &str = "trit-world 17";

pub(super) const WORLD_HEADER_V18: &str = "trit-world 18";

pub(super) const WORLD_HEADER_V19: &str = "trit-world 19";

pub(super) const WORLD_HEADER_V20: &str = "trit-world 20";

/// Current world scene-text version written by [`World::to_scene_text`].
///
/// Version 2 adds explicit `zone` records, so an empty zone (one with only a
/// trigger or only a bounds rule) survives a save. Version 3 adds a per-body
/// `asset` id, so a level package can point one body at one asset. Version 4
/// appends a shape token: `box` or `capsule:<radius>:<half-height>`. Version 5
/// appends a per-static `asset` id. Version 6 appends a per-static shape token,
/// so a level can hold a vertical capsule as well as a box. Version 7 appends
/// a per-platform sideways friction token, `friction:<permille>`, so a
/// frictionless platform survives a save. Version 8 appends a body's
/// `spin:<x>:<y>:<z>` (milliradians per second) and
/// `quat:<x>:<y>:<z>:<w>` (Q30) after the shape token. A spherical body writes
/// the readable `sphere:<radius>` shape; a non-sphere writes zero spin and
/// identity orientation. Version 9 appends a per-platform rolling grip token,
/// `grip:<permille>`, after `friction:`. Version 10 appends a per-static rolling
/// grip token, `grip:<permille>`, after the static shape; a missing grip reads
/// as `1000`. Version 11 adds a fourth number to the `next` line (`next field`)
/// and `field` records (`field <id> <zone> <enabled> <kind> ...`) for the
/// integer force fields; a version 1-10 file loads with no fields and
/// `next field = 1`. Version 12 adds the full wind field record
/// (`field <id> <zone> <enabled> storm <cx> <cz> <time_us> <height> <rc0>
/// <vmax> <wmax> <amb> <wdx> <wdz> <gust> <suction> <tornado> <drag>`), the
/// integer twin of `NsWind.windAt`. Versions 1-11 still load; the next save
/// writes version 12. Version 13 adds a fifth number to the `next` line
/// (`next joint`) and `joint` records (`joint <id> <zone> <a> <b> <kind> ...`)
/// for the integer joints: `distance` (anchors + rest), `hinge` (anchors +
/// two axes in micro-units) and `spring` (anchors + rest + stiffness N/m +
/// damping N·s/m). Versions 1-12 load with no joints and `next joint = 1`.
/// Version 14 lets every shape carry its `spin` and `quat`: boxes and
/// capsules now have angular dynamics, so a rotated or spinning box survives
/// a save; versions 1-13 files with a box/capsule spin or orientation are
/// still rejected only when the format itself did not allow them (v8+ loads
/// them for every shape). Version 15 appends optional joint settings after the
/// parameters: `break:<kg·mm/s>` (break threshold; absent = unbreakable) and
/// `collide:1` (connected bodies still collide; absent = they skip contacts).
/// Version 16 adds optional hinge actuator tokens:
/// `limits:<min_urad>:<max_urad>` (angle limits in microradians, about body
/// `a`'s hinge axis) and `motor:<target_mrad_s>:<max_torque_mnm>` (target
/// relative angular velocity and torque cap). Versions 1-15 load with default
/// joint settings (no limits, no motor); the next save writes 16.
/// Version 17 appends `angle:<urad>` to hinge joint records: the cumulative
/// unwrapped hinge angle in microradians (may exceed `[-π, π]`, so stops can
/// sit beyond one turn). Versions 1-16 load; a v16-or-older hinge without an
/// angle token starts from its current wrapped body pose. The next save
/// writes 17. Version 18 appends an optional per-body Coulomb friction token,
/// `friction:<permille>`, after `quat:`; it is written only when the value
/// differs from the default 500, and a missing token reads as 500. Versions
/// 1-17 still load; the next save writes 18. Version 19 adds an optional
/// per-static Coulomb friction token, `friction:<permille>`, after `grip:`
/// (written only when different from the default 500), an optional
/// `sleep_enabled 1` world record, and optional `asleep <zone> <body>` records
/// for bodies whose sleeping flag is set. Version 18 and older load awake with
/// sleeping disabled; the next save writes 19. Version 20 adds an optional
/// `solver <push_passes> <swept> <sweep_passes> <impulses> <max_slides>
/// <contacts>` record (flags are `0`/`1`, `max_slides >= 1`), so the solver
/// options that change physics or observed contacts survive a save and a
/// replay; a missing record reads as the `World::new` defaults
/// (`16, 1, 3, 1, 4, 0`), and the next save writes 20.
pub const SCENE_VERSION: u32 = 20;

pub(super) const SET_HEADER: &str = "trit-scenes 1";

/// Why a scene file could not be read or written.
#[derive(Debug)]
pub enum SceneError {
    /// The text did not match the format.
    Parse {
        /// 1-based line number in the input.
        line: usize,
        /// What was wrong.
        message: String,
    },
    /// The file could not be read or written.
    Io(String),
}

impl std::fmt::Display for SceneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse { line, message } => write!(f, "scene line {line}: {message}"),
            Self::Io(message) => write!(f, "scene io: {message}"),
        }
    }
}

impl std::error::Error for SceneError {}

impl From<io::Error> for SceneError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

pub(super) fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

/// A line reader that skips blank lines and `#` comments but keeps real line
/// numbers, so an error points at the file, not at "the third record".
pub(super) struct Reader<'a> {
    pub(super) lines: std::iter::Enumerate<std::str::Lines<'a>>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(text: &'a str) -> Self {
        Self {
            lines: text.lines().enumerate(),
        }
    }

    pub(super) fn next(&mut self) -> Option<(usize, &'a str)> {
        for (index, raw) in self.lines.by_ref() {
            let line = raw.trim();
            if !line.is_empty() && !line.starts_with('#') {
                return Some((index + 1, line));
            }
        }
        None
    }
}

pub(super) fn tokens(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

pub(super) fn expect(tokens: &[&str], count: usize, line: usize) -> Result<(), SceneError> {
    if tokens.len() == count {
        Ok(())
    } else {
        Err(parse_error(
            line,
            format!(
                "expected {count} fields on `{}`, found {}",
                tokens[0],
                tokens.len()
            ),
        ))
    }
}

pub(super) fn number<T: std::str::FromStr>(
    tokens: &[&str],
    index: usize,
    line: usize,
    what: &str,
) -> Result<T, SceneError> {
    tokens[index]
        .parse()
        .map_err(|_| parse_error(line, format!("{what} `{}` is not a number", tokens[index])))
}

pub(super) fn i64_at(
    tokens: &[&str],
    index: usize,
    line: usize,
    what: &str,
) -> Result<i64, SceneError> {
    number(tokens, index, line, what)
}

pub(super) fn u64_at(
    tokens: &[&str],
    index: usize,
    line: usize,
    what: &str,
) -> Result<u64, SceneError> {
    number(tokens, index, line, what)
}

pub(super) fn u32_at(
    tokens: &[&str],
    index: usize,
    line: usize,
    what: &str,
) -> Result<u32, SceneError> {
    number(tokens, index, line, what)
}

pub(super) fn u16_at(
    tokens: &[&str],
    index: usize,
    line: usize,
    what: &str,
) -> Result<u16, SceneError> {
    number(tokens, index, line, what)
}
