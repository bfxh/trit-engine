//! World text parsing (`parse_world`).
//!
//! Split out of `scene_file.rs` in round 107; same code, own module.

use super::*;

pub(super) fn parse_world(reader: &mut Reader<'_>, start: usize) -> Result<World, SceneError> {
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
