//! World text parsing (`parse_world`).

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
    if !(4..=6).contains(&fields.len()) {
        return Err(parse_error(
            line,
            format!("expected 4 to 6 fields on `next`, found {}", fields.len()),
        ));
    }
    if fields[0] != "next" {
        return Err(parse_error(line, "expected `next`"));
    }
    let next_body = u64_at(&fields, 1, line, "next body")?;
    let next_static = u64_at(&fields, 2, line, "next static")?;
    let next_trigger = u64_at(&fields, 3, line, "next trigger")?;
    let next_field = if fields.len() >= 5 {
        u64_at(&fields, 4, line, "next field")?
    } else {
        1
    };
    let next_joint = if fields.len() == 6 {
        u64_at(&fields, 5, line, "next joint")?
    } else {
        1
    };

    let mut world = World::new(cell_mm);
    world.ticks = ticks;
    let mut body_ids = HashSet::new();
    let mut static_ids = HashSet::new();
    let mut trigger_ids = HashSet::new();
    let mut platform_ids = HashSet::new();
    let mut field_ids = HashSet::new();
    let mut world_fields: Vec<WorldField> = Vec::new();
    let mut joint_ids = HashSet::new();
    let mut world_joints: Vec<(usize, crate::WorldJoint, bool)> = Vec::new();
    let mut platforms: Vec<(usize, Platform)> = Vec::new();
    let mut sleep_enabled = false;
    let mut solver_seen = false;
    let mut sleep_enabled_seen = false;
    let mut sleeping_ids = HashSet::new();
    let mut sleeping_entries: Vec<(usize, u64, u64)> = Vec::new();

    loop {
        let (line, text) = reader
            .next()
            .ok_or_else(|| parse_error(line, "missing `end`"))?;
        let fields = tokens(text);
        match fields[0] {
            "solver" => {
                expect(&fields, 7, line)?;
                if solver_seen {
                    return Err(parse_error(line, "duplicate `solver` record"));
                }
                let byte = |index: usize| -> Result<u8, SceneError> {
                    let value = u64_at(&fields, index, line, "solver option")?;
                    u8::try_from(value).map_err(|_| {
                        parse_error(line, format!("solver option `{value}` exceeds 255"))
                    })
                };
                let flag = |index: usize, name: &str| -> Result<bool, SceneError> {
                    match fields[index] {
                        "0" => Ok(false),
                        "1" => Ok(true),
                        other => Err(parse_error(
                            line,
                            format!("`{name}` must be 0 or 1, found `{other}`"),
                        )),
                    }
                };
                let push_passes = byte(1)?;
                let swept = flag(2, "swept")?;
                let sweep_passes = byte(3)?;
                let impulses = flag(4, "impulses")?;
                let max_slides = byte(5)?;
                let contacts = flag(6, "contacts")?;
                if max_slides == 0 {
                    return Err(parse_error(line, "`max_slides` must be at least 1"));
                }
                world.sim = world
                    .sim
                    .with_push_passes(push_passes)
                    .with_swept(swept)
                    .with_sweep_passes(sweep_passes)
                    .with_impulses(impulses)
                    .with_max_slides(max_slides)
                    .with_contacts(contacts);
                solver_seen = true;
            }
            "sleep_enabled" => {
                expect(&fields, 2, line)?;
                if sleep_enabled_seen {
                    return Err(parse_error(line, "duplicate `sleep_enabled` record"));
                }
                sleep_enabled = match fields[1] {
                    "0" => false,
                    "1" => true,
                    other => {
                        return Err(parse_error(
                            line,
                            format!("`sleep_enabled` must be 0 or 1, found `{other}`"),
                        ))
                    }
                };
                sleep_enabled_seen = true;
            }
            "asleep" => {
                expect(&fields, 3, line)?;
                let zone = u64_at(&fields, 1, line, "zone")?;
                let body = u64_at(&fields, 2, line, "body id")?;
                if zone == 0 || body == 0 {
                    return Err(parse_error(line, "zone and body id start at 1"));
                }
                if !sleeping_ids.insert((zone, body)) {
                    return Err(parse_error(
                        line,
                        format!("duplicate sleeping body {body} in zone {zone}"),
                    ));
                }
                sleeping_entries.push((line, zone, body));
            }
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
                if !matches!(fields.len(), 19..=21 | 23 | 24) {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected 19 to 21, 23 or 24 fields on `body`, found {}",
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
                let (angular_velocity, orientation) = if fields.len() >= 23 {
                    (parse_spin(fields[21], line)?, parse_quat(fields[22], line)?)
                } else {
                    ([0; 3], crate::IDENTITY_ORIENTATION_Q30)
                };
                let friction_permille = if fields.len() == 24 {
                    let token = fields[23];
                    let Some(rest) = token.strip_prefix("friction:") else {
                        return Err(parse_error(line, format!("unknown body token `{token}`")));
                    };
                    let value: u16 = rest.parse().map_err(|_| {
                        parse_error(line, format!("malformed body friction `{token}`"))
                    })?;
                    if value > crate::MAX_BODY_FRICTION_PERMILLE {
                        return Err(parse_error(
                            line,
                            format!("body friction `{token}` exceeds 1000"),
                        ));
                    }
                    value
                } else {
                    crate::DEFAULT_BODY_FRICTION_PERMILLE
                };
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
                    friction_permille,
                };
                // Validate the box before mutating the world.
                box_from_center(center, half, line)?;
                push_body(&mut world, zone, body);
            }
            "static" => {
                if !(11..=15).contains(&fields.len()) {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected 11 to 15 fields on `static`, found {}",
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
                let grip = if fields.len() >= 14 {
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
                let friction = if fields.len() == 15 {
                    let token = fields[14];
                    let Some(rest) = token.strip_prefix("friction:") else {
                        return Err(parse_error(line, format!("unknown static token `{token}`")));
                    };
                    let value: u16 = rest.parse().map_err(|_| {
                        parse_error(line, format!("malformed static friction `{token}`"))
                    })?;
                    if value > 1_000 {
                        return Err(parse_error(
                            line,
                            format!("static friction `{token}` exceeds 1000"),
                        ));
                    }
                    value
                } else {
                    DEFAULT_STATIC_FRICTION_PERMILLE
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
                if friction != DEFAULT_STATIC_FRICTION_PERMILLE {
                    world.set_static_friction(zone, id, friction);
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
            "field" => {
                if fields.len() < 5 {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected at least 5 fields on `field`, found {}",
                            fields.len()
                        ),
                    ));
                }
                let id = u64_at(&fields, 1, line, "field id")?;
                let zone = u64_at(&fields, 2, line, "zone")?;
                if zone == 0 || id == 0 {
                    return Err(parse_error(line, "zone and field id start at 1"));
                }
                if !field_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate field id {id}")));
                }
                let enabled = match fields[3] {
                    "0" => false,
                    "1" => true,
                    other => {
                        return Err(parse_error(
                            line,
                            format!("field enabled flag must be 0 or 1, found `{other}`"),
                        ))
                    }
                };
                let kind = match fields[4] {
                    "gravity" => {
                        expect(&fields, 11, line)?;
                        FieldKind::PointGravity {
                            center_mm: [
                                i64_at(&fields, 5, line, "center x")?,
                                i64_at(&fields, 6, line, "center y")?,
                                i64_at(&fields, 7, line, "center z")?,
                            ],
                            gm_mm3_s2: i64_at(&fields, 8, line, "gm")?,
                            softening_mm: i64_at(&fields, 9, line, "softening")?,
                            max_accel_mm_s2: i64_at(&fields, 10, line, "max accel")?,
                        }
                    }
                    "buoyancy" => {
                        expect(&fields, 8, line)?;
                        FieldKind::Buoyancy {
                            reference_y_mm: i64_at(&fields, 5, line, "reference y")?,
                            brunt_n2_micro_s2: i64_at(&fields, 6, line, "brunt n2")?,
                            max_accel_mm_s2: i64_at(&fields, 7, line, "max accel")?,
                        }
                    }
                    "box" => {
                        expect(&fields, 14, line)?;
                        FieldKind::BoxAccel {
                            min_mm: [
                                i64_at(&fields, 5, line, "min x")?,
                                i64_at(&fields, 6, line, "min y")?,
                                i64_at(&fields, 7, line, "min z")?,
                            ],
                            max_mm: [
                                i64_at(&fields, 8, line, "max x")?,
                                i64_at(&fields, 9, line, "max y")?,
                                i64_at(&fields, 10, line, "max z")?,
                            ],
                            accel_mm_s2: [
                                i64_at(&fields, 11, line, "accel x")?,
                                i64_at(&fields, 12, line, "accel y")?,
                                i64_at(&fields, 13, line, "accel z")?,
                            ],
                        }
                    }
                    "wind" => {
                        expect(&fields, 9, line)?;
                        FieldKind::WindDrag {
                            velocity_mm_s: [
                                i64_at(&fields, 5, line, "wind x")?,
                                i64_at(&fields, 6, line, "wind y")?,
                                i64_at(&fields, 7, line, "wind z")?,
                            ],
                            drag_micro_s: i64_at(&fields, 8, line, "drag")?,
                        }
                    }
                    "storm" => {
                        expect(&fields, 19, line)?;
                        let tornado = match fields[17] {
                            "0" => false,
                            "1" => true,
                            other => {
                                return Err(parse_error(
                                    line,
                                    format!("storm tornado flag must be 0 or 1, found `{other}`"),
                                ))
                            }
                        };
                        FieldKind::Wind(crate::WindField {
                            center_x_mm: i64_at(&fields, 5, line, "storm center x")?,
                            center_z_mm: i64_at(&fields, 6, line, "storm center z")?,
                            time_us: i64_at(&fields, 7, line, "storm time")?,
                            height_mm: i64_at(&fields, 8, line, "storm height")?,
                            core_radius_mm: i64_at(&fields, 9, line, "storm core radius")?,
                            vortex_max_mm_s: i64_at(&fields, 10, line, "storm vortex max")?,
                            updraft_max_mm_s: i64_at(&fields, 11, line, "storm updraft max")?,
                            ambient_mm_s: i64_at(&fields, 12, line, "storm ambient")?,
                            wind_dir_micro: [
                                i64_at(&fields, 13, line, "storm wind dir x")?,
                                i64_at(&fields, 14, line, "storm wind dir z")?,
                            ],
                            gust_mm_s: i64_at(&fields, 15, line, "storm gust")?,
                            suction_micro: i64_at(&fields, 16, line, "storm suction")?,
                            tornado,
                            drag_micro_s: i64_at(&fields, 18, line, "storm drag")?,
                        })
                    }
                    other => {
                        return Err(parse_error(line, format!("unknown field kind `{other}`")))
                    }
                };
                world_fields.push(WorldField {
                    id,
                    zone,
                    spec: FieldSpec { enabled, kind },
                });
            }
            "joint" => {
                if fields.len() < 6 {
                    return Err(parse_error(
                        line,
                        format!(
                            "expected at least 6 fields on `joint`, found {}",
                            fields.len()
                        ),
                    ));
                }
                let id = u64_at(&fields, 1, line, "joint id")?;
                let zone = u64_at(&fields, 2, line, "zone")?;
                let a = u64_at(&fields, 3, line, "joint body a")?;
                let b = u64_at(&fields, 4, line, "joint body b")?;
                if zone == 0 || id == 0 || a == 0 || b == 0 {
                    return Err(parse_error(line, "zone, joint and body ids start at 1"));
                }
                if a == b {
                    return Err(parse_error(line, "a joint needs two different bodies"));
                }
                if !joint_ids.insert(id) {
                    return Err(parse_error(line, format!("duplicate joint id {id}")));
                }
                let anchors = |at: usize| -> Result<([i64; 3], [i64; 3]), SceneError> {
                    Ok((
                        [
                            i64_at(&fields, at, line, "anchor a x")?,
                            i64_at(&fields, at + 1, line, "anchor a y")?,
                            i64_at(&fields, at + 2, line, "anchor a z")?,
                        ],
                        [
                            i64_at(&fields, at + 3, line, "anchor b x")?,
                            i64_at(&fields, at + 4, line, "anchor b y")?,
                            i64_at(&fields, at + 5, line, "anchor b z")?,
                        ],
                    ))
                };
                let kind = match fields[5] {
                    "distance" => {
                        if fields.len() < 13 {
                            return Err(parse_error(
                                line,
                                format!(
                                    "expected at least 13 fields on a distance joint, found {}",
                                    fields.len()
                                ),
                            ));
                        }
                        let (anchor_a_mm, anchor_b_mm) = anchors(6)?;
                        crate::JointKind::Distance {
                            anchor_a_mm,
                            anchor_b_mm,
                            rest_mm: i64_at(&fields, 12, line, "rest length")?,
                        }
                    }
                    "hinge" => {
                        if fields.len() < 18 {
                            return Err(parse_error(
                                line,
                                format!(
                                    "expected at least 18 fields on a hinge joint, found {}",
                                    fields.len()
                                ),
                            ));
                        }
                        let (anchor_a_mm, anchor_b_mm) = anchors(6)?;
                        crate::JointKind::Hinge {
                            anchor_a_mm,
                            anchor_b_mm,
                            axis_a_micro: [
                                i64_at(&fields, 12, line, "axis a x")?,
                                i64_at(&fields, 13, line, "axis a y")?,
                                i64_at(&fields, 14, line, "axis a z")?,
                            ],
                            axis_b_micro: [
                                i64_at(&fields, 15, line, "axis b x")?,
                                i64_at(&fields, 16, line, "axis b y")?,
                                i64_at(&fields, 17, line, "axis b z")?,
                            ],
                        }
                    }
                    "spring" => {
                        if fields.len() < 15 {
                            return Err(parse_error(
                                line,
                                format!(
                                    "expected at least 15 fields on a spring joint, found {}",
                                    fields.len()
                                ),
                            ));
                        }
                        let (anchor_a_mm, anchor_b_mm) = anchors(6)?;
                        crate::JointKind::Spring {
                            anchor_a_mm,
                            anchor_b_mm,
                            rest_mm: i64_at(&fields, 12, line, "rest length")?,
                            stiffness_n_m: i64_at(&fields, 13, line, "stiffness")?,
                            damping_ns_m: i64_at(&fields, 14, line, "damping")?,
                        }
                    }
                    other => {
                        return Err(parse_error(line, format!("unknown joint kind `{other}`")))
                    }
                };
                if !kind.is_valid() {
                    return Err(parse_error(line, "joint parameters out of domain"));
                }
                let base = match fields[5] {
                    "distance" => 13,
                    "hinge" => 18,
                    "spring" => 15,
                    _ => unreachable!("every known kind returned above"),
                };
                let is_hinge = matches!(kind, crate::JointKind::Hinge { .. });
                let (settings, angle_urad) = joint_settings(&fields, base, line, is_hinge)?;
                world_joints.push((
                    line,
                    crate::WorldJoint {
                        id,
                        zone,
                        a,
                        b,
                        kind,
                        settings,
                        angle_urad: angle_urad.unwrap_or(0),
                    },
                    angle_urad.is_some(),
                ));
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
    if next_field <= field_ids.iter().copied().max().unwrap_or(0) {
        return Err(parse_error(
            start,
            "`next field` does not exceed the largest field id",
        ));
    }
    if next_joint <= joint_ids.iter().copied().max().unwrap_or(0) {
        return Err(parse_error(
            start,
            "`next joint` does not exceed the largest joint id",
        ));
    }
    world.next_body = next_body;
    world.next_static = next_static;
    world.next_trigger = next_trigger;
    world.next_field = next_field;
    world.next_joint = next_joint;
    world_fields.sort_unstable_by_key(|field| field.id);
    world.fields = world_fields;
    for (line, mut joint, explicit_angle) in world_joints {
        let Some(zone) = world.zone(joint.zone) else {
            return Err(parse_error(
                line,
                format!("joint {} is in missing zone {}", joint.id, joint.zone),
            ));
        };
        let (Some(body_a), Some(body_b)) = (zone.body(joint.a), zone.body(joint.b)) else {
            return Err(parse_error(
                line,
                format!(
                    "joint {} names a body that does not exist in zone {}",
                    joint.id, joint.zone
                ),
            ));
        };
        // Older scene versions have no `angle:` token: start the cumulative
        // hinge angle at the current wrapped body pose instead of zero, so a
        // v16 save of a pre-rotated hinge keeps its pose.
        if !explicit_angle && matches!(joint.kind, crate::JointKind::Hinge { .. }) {
            joint.angle_urad =
                crate::joints::hinge_angle_of_bodies(body_a, body_b, &joint.kind).unwrap_or(0);
        }
        world.joints.push(joint);
    }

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

    world.set_sleeping_enabled(sleep_enabled);
    for (line, zone, body) in sleeping_entries {
        let Some(zone_ref) = world.zone(zone) else {
            return Err(parse_error(
                line,
                format!("sleeping body {body} is in missing zone {zone}"),
            ));
        };
        let Some(record) = zone_ref.body(body) else {
            return Err(parse_error(
                line,
                format!("sleeping body {body} does not exist in zone {zone}"),
            ));
        };
        if record.mass == 0 {
            return Err(parse_error(
                line,
                format!("sleeping body {body} in zone {zone} is immovable"),
            ));
        }
        if !world.sleep_body(zone, body) {
            return Err(parse_error(
                line,
                format!("could not restore sleeping body {body} in zone {zone}"),
            ));
        }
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
                .filter(|body| body.broad_aabb().overlaps(&trigger.aabb))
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

/// Parses optional trailing joint settings: `break:<kg·mm/s>`,
/// `collide:<0|1>`, `limits:<min_urad>:<max_urad>`,
/// `motor:<target_mrad_s>:<max_torque_mnm>` and (hinge only, v17+)
/// `angle:<urad>`. Absent tokens mean [`WorldJointSettings::default`] and
/// `None` for the cumulative angle.
fn joint_settings(
    fields: &[&str],
    start: usize,
    line: usize,
    is_hinge: bool,
) -> Result<(crate::WorldJointSettings, Option<i64>), SceneError> {
    let mut settings = crate::WorldJointSettings::default();
    let mut angle_urad = None;
    let mut saw_break = false;
    let mut saw_collide = false;
    let mut saw_limits = false;
    let mut saw_motor = false;
    let mut saw_angle = false;
    for token in &fields[start..] {
        if let Some(value) = token.strip_prefix("break:") {
            if saw_break {
                return Err(parse_error(line, "duplicate `break:` on joint"));
            }
            let limit = value.parse::<i64>().map_err(|_| {
                parse_error(line, format!("invalid joint break threshold `{value}`"))
            })?;
            settings.break_impulse = Some(limit);
            saw_break = true;
        } else if let Some(value) = token.strip_prefix("collide:") {
            if saw_collide {
                return Err(parse_error(line, "duplicate `collide:` on joint"));
            }
            settings.collide_connected = match value {
                "0" => false,
                "1" => true,
                _ => {
                    return Err(parse_error(
                        line,
                        format!("joint `collide:` must be 0 or 1, found `{value}`"),
                    ))
                }
            };
            saw_collide = true;
        } else if let Some(value) = token.strip_prefix("limits:") {
            if saw_limits {
                return Err(parse_error(line, "duplicate `limits:` on joint"));
            }
            let Some((min, max)) = value.split_once(':') else {
                return Err(parse_error(
                    line,
                    format!("joint `limits:` expects min:max, found `{value}`"),
                ));
            };
            let min = min
                .parse::<i64>()
                .map_err(|_| parse_error(line, format!("invalid joint lower limit `{min}`")))?;
            let max = max
                .parse::<i64>()
                .map_err(|_| parse_error(line, format!("invalid joint upper limit `{max}`")))?;
            settings.limits_urad = Some([min, max]);
            saw_limits = true;
        } else if let Some(value) = token.strip_prefix("motor:") {
            if saw_motor {
                return Err(parse_error(line, "duplicate `motor:` on joint"));
            }
            let Some((target, torque)) = value.split_once(':') else {
                return Err(parse_error(
                    line,
                    format!("joint `motor:` expects target:torque, found `{value}`"),
                ));
            };
            let target_velocity_mrad_s = target
                .parse::<i64>()
                .map_err(|_| parse_error(line, format!("invalid joint motor target `{target}`")))?;
            let max_torque_mnm = torque
                .parse::<i64>()
                .map_err(|_| parse_error(line, format!("invalid joint motor torque `{torque}`")))?;
            settings.motor = Some(crate::WorldJointMotor {
                target_velocity_mrad_s,
                max_torque_mnm,
            });
            saw_motor = true;
        } else if let Some(value) = token.strip_prefix("angle:") {
            if !is_hinge {
                return Err(parse_error(line, "`angle:` is only valid on a hinge joint"));
            }
            if saw_angle {
                return Err(parse_error(line, "duplicate `angle:` on joint"));
            }
            let angle = value
                .parse::<i64>()
                .map_err(|_| parse_error(line, format!("invalid joint angle `{value}`")))?;
            angle_urad = Some(angle);
            saw_angle = true;
        } else {
            return Err(parse_error(
                line,
                format!("unknown joint setting `{token}`"),
            ));
        }
    }
    if !settings.is_valid() {
        return Err(parse_error(line, "joint settings out of domain"));
    }
    Ok((settings, angle_urad))
}
