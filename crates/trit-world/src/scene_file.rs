//! Scene files: a world, or a set of worlds, as deterministic text.
//!
//! The format is deliberately boring: one record per line, integers in
//! millimetres, ids written down instead of re-derived. That is what makes a
//! round trip useful — a body keeps its id, a trigger keeps pointing at the same
//! body, and the solver sees the same boxes after a load.
//!
//! A file is not a save game of the whole engine: it holds the world layer
//! (`trit-world`) and nothing above it. The camera, input and frame history live
//! in the loop and are deliberately absent.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

use trit_spatial::{Aabb, Capsule, Shape};

use crate::{
    Body, Platform, StaticBody, StaticBox, Trigger, World, WorldSet,
    DEFAULT_STATIC_ROLLING_GRIP_PERMILLE,
};

const WORLD_HEADER_V1: &str = "trit-world 1";
const WORLD_HEADER_V2: &str = "trit-world 2";
const WORLD_HEADER_V3: &str = "trit-world 3";
const WORLD_HEADER_V4: &str = "trit-world 4";
const WORLD_HEADER_V5: &str = "trit-world 5";
const WORLD_HEADER_V6: &str = "trit-world 6";
const WORLD_HEADER_V7: &str = "trit-world 7";
const WORLD_HEADER_V8: &str = "trit-world 8";
const WORLD_HEADER_V9: &str = "trit-world 9";
const WORLD_HEADER_V10: &str = "trit-world 10";

/// Current world scene-text version written by [`World::to_scene_text`].
///
/// Version 2 adds explicit `zone` records, so an empty zone (one with only a
/// trigger or only a bounds rule) survives a save. Version 3 adds a per-body
/// `asset` id, so a level package can point one body at one asset. Version 4
/// appends a shape token: `box` or `capsule:<radius>:<half-height>`. Version 5
/// appends a per-static `asset` id. Version 6 appends a per-static shape token,
/// so a level can hold a vertical capsule as well as a box. Version 7 appends
/// a per-platform sideways friction token, `friction:<permille>`, so a
/// frictionless platform survives a save. Version 8 appends a sphere's
/// `spin:<x>:<y>:<z>` (milliradians per second) and
/// `quat:<x>:<y>:<z>:<w>` (Q30) after the shape token. A spherical body writes
/// the readable `sphere:<radius>` shape; a non-sphere writes zero spin and
/// identity orientation. Version 9 appends a per-platform rolling grip token,
/// `grip:<permille>`, after `friction:`. Version 10 appends a per-static rolling
/// grip token, `grip:<permille>`, after the static shape; a missing grip reads
/// as `1000`. Versions 1-9 still load; the next save writes version 10.
pub const SCENE_VERSION: u32 = 10;
const SET_HEADER: &str = "trit-scenes 1";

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

fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

/// A line reader that skips blank lines and `#` comments but keeps real line
/// numbers, so an error points at the file, not at "the third record".
struct Reader<'a> {
    lines: std::iter::Enumerate<std::str::Lines<'a>>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            lines: text.lines().enumerate(),
        }
    }

    fn next(&mut self) -> Option<(usize, &'a str)> {
        for (index, raw) in self.lines.by_ref() {
            let line = raw.trim();
            if !line.is_empty() && !line.starts_with('#') {
                return Some((index + 1, line));
            }
        }
        None
    }
}

fn tokens(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

fn expect(tokens: &[&str], count: usize, line: usize) -> Result<(), SceneError> {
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

fn number<T: std::str::FromStr>(
    tokens: &[&str],
    index: usize,
    line: usize,
    what: &str,
) -> Result<T, SceneError> {
    tokens[index]
        .parse()
        .map_err(|_| parse_error(line, format!("{what} `{}` is not a number", tokens[index])))
}

fn i64_at(tokens: &[&str], index: usize, line: usize, what: &str) -> Result<i64, SceneError> {
    number(tokens, index, line, what)
}

fn u64_at(tokens: &[&str], index: usize, line: usize, what: &str) -> Result<u64, SceneError> {
    number(tokens, index, line, what)
}

fn u32_at(tokens: &[&str], index: usize, line: usize, what: &str) -> Result<u32, SceneError> {
    number(tokens, index, line, what)
}

fn u16_at(tokens: &[&str], index: usize, line: usize, what: &str) -> Result<u16, SceneError> {
    number(tokens, index, line, what)
}

fn corners(tokens: &[&str], start: usize, line: usize) -> Result<([i64; 3], [i64; 3]), SceneError> {
    let min = [
        i64_at(tokens, start, line, "min x")?,
        i64_at(tokens, start + 1, line, "min y")?,
        i64_at(tokens, start + 2, line, "min z")?,
    ];
    let max = [
        i64_at(tokens, start + 3, line, "max x")?,
        i64_at(tokens, start + 4, line, "max y")?,
        i64_at(tokens, start + 5, line, "max z")?,
    ];
    if (0..3).any(|axis| min[axis] > max[axis]) {
        return Err(parse_error(line, "min corner is greater than max corner"));
    }
    Ok((min, max))
}

fn box_from_center(center: [i64; 3], half: [i64; 3], line: usize) -> Result<Aabb, SceneError> {
    if half.iter().any(|extent| *extent < 0) {
        return Err(parse_error(line, "half extent is negative"));
    }
    let min = [
        center[0]
            .checked_sub(half[0])
            .ok_or_else(|| parse_error(line, "centre - half overflows"))?,
        center[1]
            .checked_sub(half[1])
            .ok_or_else(|| parse_error(line, "centre - half overflows"))?,
        center[2]
            .checked_sub(half[2])
            .ok_or_else(|| parse_error(line, "centre - half overflows"))?,
    ];
    let max = [
        center[0]
            .checked_add(half[0])
            .ok_or_else(|| parse_error(line, "centre + half overflows"))?,
        center[1]
            .checked_add(half[1])
            .ok_or_else(|| parse_error(line, "centre + half overflows"))?,
        center[2]
            .checked_add(half[2])
            .ok_or_else(|| parse_error(line, "centre + half overflows"))?,
    ];
    Ok(Aabb { min, max })
}

fn parse_spin(token: &str, line: usize) -> Result<[i64; 3], SceneError> {
    let Some(rest) = token.strip_prefix("spin:") else {
        return Err(parse_error(
            line,
            format!("expected `spin:<x>:<y>:<z>`, found `{token}`"),
        ));
    };
    let mut parts = rest.split(':');
    let (Some(x), Some(y), Some(z), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(parse_error(line, format!("malformed spin `{token}`")));
    };
    let parse = |value: &str, axis: &str| {
        value
            .parse::<i64>()
            .map_err(|_| parse_error(line, format!("malformed spin {axis} `{token}`")))
    };
    let spin = [parse(x, "x")?, parse(y, "y")?, parse(z, "z")?];
    if spin
        .iter()
        .any(|value| *value < -crate::MAX_BODY_SPIN_MRAD_S || *value > crate::MAX_BODY_SPIN_MRAD_S)
    {
        return Err(parse_error(line, format!("spin out of range `{token}`")));
    }
    Ok(spin)
}

fn parse_quat(token: &str, line: usize) -> Result<[i32; 4], SceneError> {
    let Some(rest) = token.strip_prefix("quat:") else {
        return Err(parse_error(
            line,
            format!("expected `quat:<x>:<y>:<z>:<w>`, found `{token}`"),
        ));
    };
    let mut parts = rest.split(':');
    let (Some(x), Some(y), Some(z), Some(w), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(parse_error(line, format!("malformed quat `{token}`")));
    };
    let parse = |value: &str, axis: &str| {
        value
            .parse::<i32>()
            .map_err(|_| parse_error(line, format!("malformed quat {axis} `{token}`")))
    };
    let quat = [
        parse(x, "x")?,
        parse(y, "y")?,
        parse(z, "z")?,
        parse(w, "w")?,
    ];
    if !crate::quat_is_unit(quat) {
        return Err(parse_error(
            line,
            format!("quat is not unit length `{token}`"),
        ));
    }
    Ok(quat)
}

/// Read a body shape token and check it agrees with the stored half extents.
///
/// The half extents stay on the line for every older reader; the token only
/// says whether those extents describe a box or a capsule. Disagreement is a
/// corrupt file, not a shape to guess at.
fn parse_shape(token: &str, half: [i64; 3], line: usize) -> Result<Shape, SceneError> {
    if token == "box" {
        return Ok(Shape::Box);
    }
    if let Some(rest) = token.strip_prefix("sphere:") {
        let radius: i64 = rest
            .parse()
            .map_err(|_| parse_error(line, format!("malformed sphere `{token}`")))?;
        if radius <= 0 {
            return Err(parse_error(line, format!("sphere out of range `{token}`")));
        }
        let capsule = Capsule::new(radius, 0);
        if capsule.half_extents() != half {
            return Err(parse_error(
                line,
                format!("sphere `{token}` does not match half extents {half:?}"),
            ));
        }
        return Ok(Shape::Capsule(capsule));
    }
    let Some(rest) = token.strip_prefix("capsule:") else {
        return Err(parse_error(line, format!("unknown body shape `{token}`")));
    };
    let mut parts = rest.split(':');
    let (Some(radius), Some(half_height), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(parse_error(line, format!("malformed capsule `{token}`")));
    };
    let radius: i64 = radius
        .parse()
        .map_err(|_| parse_error(line, format!("malformed capsule radius `{token}`")))?;
    let half_height: i64 = half_height
        .parse()
        .map_err(|_| parse_error(line, format!("malformed capsule height `{token}`")))?;
    if radius <= 0 || half_height < 0 {
        return Err(parse_error(line, format!("capsule out of range `{token}`")));
    }
    let capsule = Capsule::new(radius, half_height);
    if capsule.half_extents() != half {
        return Err(parse_error(
            line,
            format!("capsule `{token}` does not match half extents {half:?}"),
        ));
    }
    Ok(Shape::Capsule(capsule))
}

fn push_body(world: &mut World, zone: u64, body: Body) {
    let aabb = body.aabb();
    let shape = body.shape;
    let center = body.center_mm;
    let velocity = body.velocity_mm_s;
    let mass = body.mass;
    let id = body.id;
    let zone_ref = world.zone_mut(zone);
    zone_ref.grid.insert(aabb);
    zone_ref.bodies.push(body);
    match shape {
        Shape::Capsule(capsule) => {
            world
                .sim
                .space_mut(zone)
                .add_capsule_mass(id, center, capsule, velocity, mass);
        }
        Shape::Box => {
            world
                .sim
                .space_mut(zone)
                .add_body_mass(id, aabb, velocity, mass);
        }
    }
    world
        .sim
        .space_mut(zone)
        .set_body_filter(body.id, body.layer, body.mask);
}

#[allow(clippy::too_many_arguments)]
fn push_static_shape(
    world: &mut World,
    zone: u64,
    id: u64,
    aabb: Aabb,
    shape: Shape,
    layer: u16,
    mask: u16,
    asset: u64,
) {
    let zone_ref = world.zone_mut(zone);
    let static_body = match shape {
        Shape::Box => StaticBox::new_filtered(id, aabb, layer, mask),
        Shape::Capsule(capsule) => {
            let center = aabb.center();
            StaticBody::new_capsule_filtered(id, center, capsule, layer, mask)
        }
    };
    zone_ref.statics.push(static_body);
    zone_ref.static_grid.insert(aabb);
    if asset != 0 {
        world.static_assets.insert(id, asset);
    }
    match shape {
        Shape::Box => {
            world.sim.space_mut(zone).add_static_id(id, aabb);
            world.sim.space_mut(zone).set_static_filter(id, layer, mask);
        }
        Shape::Capsule(capsule) => {
            let center = aabb.center();
            world
                .sim
                .space_mut(zone)
                .add_static_capsule_id_filtered(id, center, capsule, layer, mask);
        }
    }
}

impl World {
    /// This world as deterministic scene text.
    ///
    /// Records are sorted (zone, id) so the same world always produces the same
    /// bytes; ids and `next_*` counters are written, not re-derived, so adding a
    /// body after a load cannot reuse a live id.
    pub fn to_scene_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{WORLD_HEADER_V10}");
        write_world_lines(self, &mut out);
        out
    }

    /// Read one world from scene text.
    pub fn from_scene_text(text: &str) -> Result<Self, SceneError> {
        let mut reader = Reader::new(text);
        let (line, header) = reader
            .next()
            .ok_or_else(|| parse_error(1, "empty scene file"))?;
        if header != WORLD_HEADER_V1
            && header != WORLD_HEADER_V2
            && header != WORLD_HEADER_V3
            && header != WORLD_HEADER_V4
            && header != WORLD_HEADER_V5
            && header != WORLD_HEADER_V6
            && header != WORLD_HEADER_V7
            && header != WORLD_HEADER_V8
            && header != WORLD_HEADER_V9
            && header != WORLD_HEADER_V10
        {
            return Err(parse_error(
                line,
                format!("expected `{WORLD_HEADER_V1}` to `{WORLD_HEADER_V10}`"),
            ));
        }
        let world = parse_world(&mut reader, line)?;
        if let Some((line, trailing)) = reader.next() {
            return Err(parse_error(
                line,
                format!("trailing line `{trailing}` after `end`"),
            ));
        }
        Ok(world)
    }

    /// Write this world to `path`.
    pub fn save_scene(&self, path: impl AsRef<Path>) -> io::Result<()> {
        std::fs::write(path, self.to_scene_text())
    }

    /// Read a world from `path`.
    pub fn load_scene(path: impl AsRef<Path>) -> Result<Self, SceneError> {
        let text = std::fs::read_to_string(path)?;
        Self::from_scene_text(&text)
    }
}

impl WorldSet {
    /// This set as deterministic scene text, one `scene` block per world.
    pub fn to_scenes_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{SET_HEADER}");
        let _ = writeln!(out, "ticks {}", self.ticks());
        for world in self.worlds() {
            let _ = writeln!(out, "scene");
            write_world_lines(world, &mut out);
        }
        let _ = writeln!(out, "end");
        out
    }

    /// Read a set from scene text.
    pub fn from_scenes_text(text: &str) -> Result<Self, SceneError> {
        let mut reader = Reader::new(text);
        let (line, header) = reader
            .next()
            .ok_or_else(|| parse_error(1, "empty scene set file"))?;
        if header != SET_HEADER {
            return Err(parse_error(line, format!("expected `{SET_HEADER}`")));
        }

        let (line, ticks_line) = reader
            .next()
            .ok_or_else(|| parse_error(line, "missing `ticks`"))?;
        let tokens = tokens(ticks_line);
        expect(&tokens, 2, line)?;
        if tokens[0] != "ticks" {
            return Err(parse_error(line, "expected `ticks`"));
        }
        let ticks = u64_at(&tokens, 1, line, "ticks")?;

        let mut set = Self::new();
        loop {
            let (line, record) = reader
                .next()
                .ok_or_else(|| parse_error(line, "missing final `end`"))?;
            match record {
                "scene" => {
                    let world = parse_world(&mut reader, line)?;
                    set.add(world);
                }
                "end" => break,
                other => {
                    return Err(parse_error(
                        line,
                        format!("expected `scene` or `end`, got `{other}`"),
                    ))
                }
            }
        }
        if let Some((line, trailing)) = reader.next() {
            return Err(parse_error(
                line,
                format!("trailing line `{trailing}` after `end`"),
            ));
        }
        set.ticks = ticks;
        Ok(set)
    }

    /// Write this set to `path`.
    pub fn save_scenes(&self, path: impl AsRef<Path>) -> io::Result<()> {
        std::fs::write(path, self.to_scenes_text())
    }

    /// Read a set from `path`.
    pub fn load_scenes(path: impl AsRef<Path>) -> Result<Self, SceneError> {
        let text = std::fs::read_to_string(path)?;
        Self::from_scenes_text(&text)
    }
}

fn write_world_lines(world: &World, out: &mut String) {
    let _ = writeln!(out, "cell_mm {}", world.cell_mm);
    let _ = writeln!(out, "ticks {}", world.ticks);
    let _ = writeln!(
        out,
        "next {} {} {}",
        world.next_body, world.next_static, world.next_trigger
    );

    let mut zone_ids: Vec<u64> = world.zones().iter().map(|zone| zone.id()).collect();
    zone_ids.sort_unstable();
    for zone in zone_ids {
        let _ = writeln!(out, "zone {zone}");
    }

    let mut bodies: Vec<(u64, &Body)> = world
        .zones()
        .iter()
        .flat_map(|zone| zone.bodies().iter().map(|body| (zone.id(), body)))
        .collect();
    bodies.sort_unstable_by_key(|(zone, body)| (*zone, body.id));
    for (zone, body) in bodies {
        let shape = match body.shape {
            Shape::Box => "box".to_string(),
            Shape::Capsule(capsule) if capsule.half_height_mm == 0 => {
                format!("sphere:{}", capsule.radius_mm)
            }
            Shape::Capsule(capsule) => {
                format!("capsule:{}:{}", capsule.radius_mm, capsule.half_height_mm)
            }
        };
        let spin = format!(
            "spin:{}:{}:{}",
            body.angular_velocity_mrad_s[0],
            body.angular_velocity_mrad_s[1],
            body.angular_velocity_mrad_s[2]
        );
        let quat = format!(
            "quat:{}:{}:{}:{}",
            body.orientation_q30[0],
            body.orientation_q30[1],
            body.orientation_q30[2],
            body.orientation_q30[3]
        );
        let _ = writeln!(
            out,
            "body {zone} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {shape} {spin} {quat}",
            body.id,
            body.half_mm[0],
            body.half_mm[1],
            body.half_mm[2],
            body.center_mm[0],
            body.center_mm[1],
            body.center_mm[2],
            body.prev_center_mm[0],
            body.prev_center_mm[1],
            body.prev_center_mm[2],
            body.velocity_mm_s[0],
            body.velocity_mm_s[1],
            body.velocity_mm_s[2],
            body.mass,
            body.layer,
            body.mask,
            body.stuck_ticks,
            body.asset
        );
    }

    let mut statics: Vec<(u64, &StaticBox)> = world
        .zones()
        .iter()
        .flat_map(|zone| zone.statics().iter().map(|wall| (zone.id(), wall)))
        .collect();
    statics.sort_unstable_by_key(|(zone, wall)| (*zone, wall.id()));
    for (zone, wall) in statics {
        let aabb = wall.aabb();
        let shape = match wall.shape() {
            Shape::Box => "box".to_string(),
            Shape::Capsule(capsule) => {
                format!("capsule:{}:{}", capsule.radius_mm, capsule.half_height_mm)
            }
        };
        let _ = writeln!(
            out,
            "static {zone} {} {} {} {} {} {} {} {} {} {} {shape} grip:{}",
            wall.id(),
            aabb.min[0],
            aabb.min[1],
            aabb.min[2],
            aabb.max[0],
            aabb.max[1],
            aabb.max[2],
            wall.layer(),
            wall.mask(),
            world.static_asset(wall.id()).unwrap_or(0),
            world.static_rolling_grip_value(wall.id())
        );
    }

    let mut platforms: Vec<&Platform> = world.platforms.values().collect();
    platforms.sort_unstable_by_key(|platform| platform.id);
    for platform in platforms {
        let _ = writeln!(
            out,
            "platform {} {} {} {} {} friction:{} grip:{}",
            platform.zone,
            platform.id,
            platform.velocity_mm_s[0],
            platform.velocity_mm_s[1],
            platform.velocity_mm_s[2],
            platform.friction_permille,
            platform.rolling_grip_permille
        );
    }

    let mut triggers: Vec<&Trigger> = world.triggers().iter().collect();
    triggers.sort_unstable_by_key(|trigger| trigger.id);
    for trigger in triggers {
        let _ = writeln!(
            out,
            "trigger {} {} {} {} {} {} {} {}",
            trigger.zone,
            trigger.id,
            trigger.aabb.min[0],
            trigger.aabb.min[1],
            trigger.aabb.min[2],
            trigger.aabb.max[0],
            trigger.aabb.max[1],
            trigger.aabb.max[2]
        );
    }

    for (zone, aabb) in world.bounds_all() {
        let _ = writeln!(
            out,
            "bounds {zone} {} {} {} {} {} {}",
            aabb.min[0], aabb.min[1], aabb.min[2], aabb.max[0], aabb.max[1], aabb.max[2]
        );
    }
    let _ = writeln!(out, "end");
}

fn parse_world(reader: &mut Reader<'_>, start: usize) -> Result<World, SceneError> {
    let (line, text) = reader
        .next()
        .ok_or_else(|| parse_error(start, "missing `cell_mm`"))?;
    let mut fields = tokens(text);
    expect(&fields, 2, line)?;
    if fields[0] != "cell_mm" {
        return Err(parse_error(line, "expected `cell_mm`"));
    }
    let cell_mm = i64_at(&fields, 1, line, "cell_mm")?;
    if cell_mm < trit_sim::SKIN_MM * 2 {
        return Err(parse_error(
            line,
            format!("cell_mm must be at least {}", trit_sim::SKIN_MM * 2),
        ));
    }

    let (line, text) = reader
        .next()
        .ok_or_else(|| parse_error(line, "missing `ticks`"))?;
    fields = tokens(text);
    expect(&fields, 2, line)?;
    if fields[0] != "ticks" {
        return Err(parse_error(line, "expected `ticks`"));
    }
    let ticks = u64_at(&fields, 1, line, "ticks")?;

    let (line, text) = reader
        .next()
        .ok_or_else(|| parse_error(line, "missing `next`"))?;
    fields = tokens(text);
    expect(&fields, 4, line)?;
    if fields[0] != "next" {
        return Err(parse_error(line, "expected `next`"));
    }
    let next_body = u64_at(&fields, 1, line, "next body")?;
    let next_static = u64_at(&fields, 2, line, "next static")?;
    let next_trigger = u64_at(&fields, 3, line, "next trigger")?;

    let mut world = World::new(cell_mm);
    world.ticks = ticks;
    let mut body_ids = HashSet::new();
    let mut static_ids = HashSet::new();
    let mut trigger_ids = HashSet::new();
    let mut platform_ids = HashSet::new();
    let mut platforms: Vec<(usize, Platform)> = Vec::new();

    loop {
        let (line, text) = reader
            .next()
            .ok_or_else(|| parse_error(line, "missing `end`"))?;
        let fields = tokens(text);
        match fields[0] {
            "zone" => {
                expect(&fields, 2, line)?;
                let id = u64_at(&fields, 1, line, "zone id")?;
                if id == 0 {
                    return Err(parse_error(line, "zone id starts at 1"));
                }
                if world.zone(id).is_some() {
                    return Err(parse_error(line, format!("duplicate zone {id}")));
                }
                world.zone_mut(id);
            }
            "body" => {
                if !matches!(fields.len(), 19..=21 | 23) {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected 19 to 21 or 23 fields on `body`, found {}",
                            fields.len()
                        ),
                    ));
                }
                let zone = u64_at(&fields, 1, line, "zone")?;
                let id = u64_at(&fields, 2, line, "body id")?;
                if zone == 0 || id == 0 {
                    return Err(parse_error(line, "zone and body id start at 1"));
                }
                if !body_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate body id {id}")));
                }
                let half = [
                    i64_at(&fields, 3, line, "half x")?,
                    i64_at(&fields, 4, line, "half y")?,
                    i64_at(&fields, 5, line, "half z")?,
                ];
                let center = [
                    i64_at(&fields, 6, line, "centre x")?,
                    i64_at(&fields, 7, line, "centre y")?,
                    i64_at(&fields, 8, line, "centre z")?,
                ];
                let prev = [
                    i64_at(&fields, 9, line, "previous x")?,
                    i64_at(&fields, 10, line, "previous y")?,
                    i64_at(&fields, 11, line, "previous z")?,
                ];
                let velocity = [
                    i64_at(&fields, 12, line, "velocity x")?,
                    i64_at(&fields, 13, line, "velocity y")?,
                    i64_at(&fields, 14, line, "velocity z")?,
                ];
                let asset = if fields.len() >= 20 {
                    u64_at(&fields, 19, line, "asset")?
                } else {
                    0
                };
                let shape = if fields.len() >= 21 {
                    parse_shape(fields[20], half, line)?
                } else {
                    Shape::Box
                };
                let (angular_velocity, orientation) = if fields.len() == 23 {
                    (parse_spin(fields[21], line)?, parse_quat(fields[22], line)?)
                } else {
                    ([0; 3], crate::IDENTITY_ORIENTATION_Q30)
                };
                let spherical =
                    matches!(shape, Shape::Capsule(capsule) if capsule.half_height_mm == 0);
                if !spherical
                    && (angular_velocity != [0; 3]
                        || orientation != crate::IDENTITY_ORIENTATION_Q30)
                {
                    return Err(parse_error(
                        line,
                        "only a sphere may carry orientation or spin",
                    ));
                }
                let body = Body {
                    id,
                    half_mm: half,
                    center_mm: center,
                    prev_center_mm: prev,
                    velocity_mm_s: velocity,
                    orientation_q30: orientation,
                    prev_orientation_q30: orientation,
                    angular_velocity_mrad_s: angular_velocity,
                    support_velocity_mm_s: [0; 3],
                    mass: u32_at(&fields, 15, line, "mass")?,
                    layer: u16_at(&fields, 16, line, "layer")?,
                    mask: u16_at(&fields, 17, line, "mask")?,
                    stuck_ticks: u32_at(&fields, 18, line, "stuck ticks")?,
                    shape,
                    asset,
                };
                // Validate the box before mutating the world.
                box_from_center(center, half, line)?;
                push_body(&mut world, zone, body);
            }
            "static" => {
                if !(11..=14).contains(&fields.len()) {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected 11 to 14 fields on `static`, found {}",
                            fields.len()
                        ),
                    ));
                }
                let zone = u64_at(&fields, 1, line, "zone")?;
                let id = u64_at(&fields, 2, line, "static id")?;
                if zone == 0 || id == 0 {
                    return Err(parse_error(line, "zone and static id start at 1"));
                }
                if !static_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate static id {id}")));
                }
                let (min, max) = corners(&fields, 3, line)?;
                let layer = u16_at(&fields, 9, line, "layer")?;
                let mask = u16_at(&fields, 10, line, "mask")?;
                let asset = if fields.len() >= 12 {
                    u64_at(&fields, 11, line, "asset")?
                } else {
                    0
                };
                let aabb = Aabb { min, max };
                let shape = if fields.len() >= 13 {
                    let half = [
                        (max[0] - min[0]) / 2,
                        (max[1] - min[1]) / 2,
                        (max[2] - min[2]) / 2,
                    ];
                    parse_shape(fields[12], half, line)?
                } else {
                    Shape::Box
                };
                let grip = if fields.len() == 14 {
                    let token = fields[13];
                    let Some(rest) = token.strip_prefix("grip:") else {
                        return Err(parse_error(line, format!("unknown static token `{token}`")));
                    };
                    let value: u16 = rest.parse().map_err(|_| {
                        parse_error(line, format!("malformed static grip `{token}`"))
                    })?;
                    if value > 1_000 {
                        return Err(parse_error(
                            line,
                            format!("static grip `{token}` exceeds 1000"),
                        ));
                    }
                    value
                } else {
                    DEFAULT_STATIC_ROLLING_GRIP_PERMILLE
                };
                if let Shape::Capsule(capsule) = shape {
                    let center = aabb.center();
                    if capsule.aabb(center) != aabb {
                        return Err(parse_error(line, "static capsule does not match its box"));
                    }
                }
                push_static_shape(&mut world, zone, id, aabb, shape, layer, mask, asset);
                if grip != DEFAULT_STATIC_ROLLING_GRIP_PERMILLE {
                    world.set_static_rolling_grip(zone, id, grip);
                }
            }
            "platform" => {
                if !(6..=8).contains(&fields.len()) {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected 6 to 8 fields on `platform`, found {}",
                            fields.len()
                        ),
                    ));
                }
                let zone = u64_at(&fields, 1, line, "zone")?;
                let id = u64_at(&fields, 2, line, "platform id")?;
                if zone == 0 || id == 0 {
                    return Err(parse_error(line, "zone and platform id start at 1"));
                }
                if !platform_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate platform id {id}")));
                }
                let velocity_mm_s = [
                    i64_at(&fields, 3, line, "velocity x")?,
                    i64_at(&fields, 4, line, "velocity y")?,
                    i64_at(&fields, 5, line, "velocity z")?,
                ];
                let friction_permille = if fields.len() >= 7 {
                    let token = fields[6];
                    let Some(rest) = token.strip_prefix("friction:") else {
                        return Err(parse_error(
                            line,
                            format!("unknown platform token `{token}`"),
                        ));
                    };
                    let value: u16 = rest.parse().map_err(|_| {
                        parse_error(line, format!("malformed platform friction `{token}`"))
                    })?;
                    if value > 1_000 {
                        return Err(parse_error(
                            line,
                            format!("platform friction `{token}` exceeds 1000"),
                        ));
                    }
                    value
                } else {
                    1_000
                };
                let rolling_grip_permille = if fields.len() == 8 {
                    let token = fields[7];
                    let Some(rest) = token.strip_prefix("grip:") else {
                        return Err(parse_error(
                            line,
                            format!("unknown platform token `{token}`"),
                        ));
                    };
                    let value: u16 = rest.parse().map_err(|_| {
                        parse_error(line, format!("malformed platform grip `{token}`"))
                    })?;
                    if value > 1_000 {
                        return Err(parse_error(
                            line,
                            format!("platform grip `{token}` exceeds 1000"),
                        ));
                    }
                    value
                } else {
                    0
                };
                platforms.push((
                    line,
                    Platform {
                        zone,
                        id,
                        velocity_mm_s,
                        friction_permille,
                        rolling_grip_permille,
                    },
                ));
            }
            "trigger" => {
                expect(&fields, 9, line)?;
                let zone = u64_at(&fields, 1, line, "zone")?;
                let id = u64_at(&fields, 2, line, "trigger id")?;
                if zone == 0 || id == 0 {
                    return Err(parse_error(line, "zone and trigger id start at 1"));
                }
                if !trigger_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate trigger id {id}")));
                }
                let (min, max) = corners(&fields, 3, line)?;
                world.zone_mut(zone);
                world.triggers.push(Trigger {
                    id,
                    zone,
                    aabb: Aabb { min, max },
                });
                world.trigger_inside.insert(id, Vec::new());
            }
            "bounds" => {
                expect(&fields, 8, line)?;
                let zone = u64_at(&fields, 1, line, "zone")?;
                if zone == 0 {
                    return Err(parse_error(line, "zone starts at 1"));
                }
                let (min, max) = corners(&fields, 2, line)?;
                world.bounds.insert(zone, Aabb { min, max });
            }
            "end" => {
                expect(&fields, 1, line)?;
                break;
            }
            other => {
                return Err(parse_error(line, format!("unknown record `{other}`")));
            }
        }
    }

    if next_body <= body_ids.iter().copied().max().unwrap_or(0) {
        return Err(parse_error(
            start,
            "`next body` does not exceed the largest body id",
        ));
    }
    if next_static <= static_ids.iter().copied().max().unwrap_or(0) {
        return Err(parse_error(
            start,
            "`next static` does not exceed the largest static id",
        ));
    }
    if next_trigger <= trigger_ids.iter().copied().max().unwrap_or(0) {
        return Err(parse_error(
            start,
            "`next trigger` does not exceed the largest trigger id",
        ));
    }
    world.next_body = next_body;
    world.next_static = next_static;
    world.next_trigger = next_trigger;

    for (line, platform) in platforms {
        let Some(zone) = world.zone(platform.zone) else {
            return Err(parse_error(
                line,
                format!(
                    "platform {} is in missing zone {}",
                    platform.id, platform.zone
                ),
            ));
        };
        if !zone.statics().iter().any(|wall| wall.id() == platform.id) {
            return Err(parse_error(
                line,
                format!("platform {} has no matching static box", platform.id),
            ));
        }
        world.platforms.insert(platform.id, platform);
    }

    // A body that overlaps a trigger at load time is already inside: the first
    // tick must not report a spurious `Enter`.
    let now: Vec<(u64, Vec<u64>)> = world
        .triggers
        .iter()
        .filter_map(|trigger| {
            let zone = world.zone(trigger.zone)?;
            let mut inside: Vec<u64> = zone
                .grid()
                .query(trigger.aabb)
                .into_iter()
                .filter_map(|index| zone.bodies().get(index as usize))
                .filter(|body| body.aabb().overlaps(&trigger.aabb))
                .map(|body| body.id)
                .collect();
            inside.sort_unstable();
            inside.dedup();
            Some((trigger.id, inside))
        })
        .collect();
    for (id, inside) in now {
        world.trigger_inside.insert(id, inside);
    }

    Ok(world)
}
