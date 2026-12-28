//! World text encoding (`write_world_lines`).

use super::*;

pub(super) fn write_world_lines(world: &World, out: &mut String) {
    let _ = writeln!(out, "cell_mm {}", world.cell_mm);
    let _ = writeln!(out, "ticks {}", world.ticks);
    let _ = writeln!(
        out,
        "next {} {} {} {} {}",
        world.next_body, world.next_static, world.next_trigger, world.next_field, world.next_joint
    );
    if world.sleep_enabled {
        let _ = writeln!(out, "sleep_enabled 1");
    }
    let sim = world.sim();
    let _ = writeln!(
        out,
        "solver {} {} {} {} {} {}",
        sim.push_passes(),
        u8::from(sim.swept()),
        sim.sweep_passes(),
        u8::from(sim.impulses()),
        sim.max_slides(),
        u8::from(sim.contacts_enabled())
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
        if world.is_derived_body(body.id) {
            continue;
        }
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
        let friction = if body.friction_permille != crate::DEFAULT_BODY_FRICTION_PERMILLE {
            format!(" friction:{}", body.friction_permille)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "body {zone} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {shape} {spin} {quat}{friction}",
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
    for (zone, body) in &world.sleeping {
        let _ = writeln!(out, "asleep {zone} {body}");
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
        let friction = world.static_friction_value(wall.id());
        let friction = if friction != DEFAULT_STATIC_FRICTION_PERMILLE {
            format!(" friction:{friction}")
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "static {zone} {} {} {} {} {} {} {} {} {} {} {shape} grip:{}{friction}",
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

    let mut fields: Vec<&WorldField> = world.fields().iter().collect();
    fields.sort_unstable_by_key(|field| field.id);
    for field in fields {
        let enabled = u8::from(field.spec.enabled);
        match field.spec.kind {
            FieldKind::PointGravity {
                center_mm,
                gm_mm3_s2,
                softening_mm,
                max_accel_mm_s2,
            } => {
                let _ = writeln!(
                    out,
                    "field {} {} {enabled} gravity {} {} {} {} {} {}",
                    field.id,
                    field.zone,
                    center_mm[0],
                    center_mm[1],
                    center_mm[2],
                    gm_mm3_s2,
                    softening_mm,
                    max_accel_mm_s2
                );
            }
            FieldKind::Buoyancy {
                reference_y_mm,
                brunt_n2_micro_s2,
                max_accel_mm_s2,
            } => {
                let _ = writeln!(
                    out,
                    "field {} {} {enabled} buoyancy {} {} {}",
                    field.id, field.zone, reference_y_mm, brunt_n2_micro_s2, max_accel_mm_s2
                );
            }
            FieldKind::BoxAccel {
                min_mm,
                max_mm,
                accel_mm_s2,
            } => {
                let _ = writeln!(
                    out,
                    "field {} {} {enabled} box {} {} {} {} {} {} {} {} {}",
                    field.id,
                    field.zone,
                    min_mm[0],
                    min_mm[1],
                    min_mm[2],
                    max_mm[0],
                    max_mm[1],
                    max_mm[2],
                    accel_mm_s2[0],
                    accel_mm_s2[1],
                    accel_mm_s2[2]
                );
            }
            FieldKind::WindDrag {
                velocity_mm_s,
                drag_micro_s,
            } => {
                let _ = writeln!(
                    out,
                    "field {} {} {enabled} wind {} {} {} {}",
                    field.id,
                    field.zone,
                    velocity_mm_s[0],
                    velocity_mm_s[1],
                    velocity_mm_s[2],
                    drag_micro_s
                );
            }
            FieldKind::Wind(wind) => {
                let _ = writeln!(
                    out,
                    "field {} {} {enabled} storm {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
                    field.id,
                    field.zone,
                    wind.center_x_mm,
                    wind.center_z_mm,
                    wind.time_us,
                    wind.height_mm,
                    wind.core_radius_mm,
                    wind.vortex_max_mm_s,
                    wind.updraft_max_mm_s,
                    wind.ambient_mm_s,
                    wind.wind_dir_micro[0],
                    wind.wind_dir_micro[1],
                    wind.gust_mm_s,
                    wind.suction_micro,
                    u8::from(wind.tornado),
                    wind.drag_micro_s
                );
            }
        }
    }

    let mut joints: Vec<&crate::WorldJoint> = world.joints().iter().collect();
    joints.sort_unstable_by_key(|joint| joint.id);
    for joint in joints {
        let mut line = match joint.kind {
            crate::JointKind::Distance {
                anchor_a_mm,
                anchor_b_mm,
                rest_mm,
            } => format!(
                "joint {} {} {} {} distance {} {} {} {} {} {} {rest_mm}",
                joint.id,
                joint.zone,
                joint.a,
                joint.b,
                anchor_a_mm[0],
                anchor_a_mm[1],
                anchor_a_mm[2],
                anchor_b_mm[0],
                anchor_b_mm[1],
                anchor_b_mm[2]
            ),
            crate::JointKind::Hinge {
                anchor_a_mm,
                anchor_b_mm,
                axis_a_micro,
                axis_b_micro,
            } => format!(
                "joint {} {} {} {} hinge {} {} {} {} {} {} {} {} {} {} {} {}",
                joint.id,
                joint.zone,
                joint.a,
                joint.b,
                anchor_a_mm[0],
                anchor_a_mm[1],
                anchor_a_mm[2],
                anchor_b_mm[0],
                anchor_b_mm[1],
                anchor_b_mm[2],
                axis_a_micro[0],
                axis_a_micro[1],
                axis_a_micro[2],
                axis_b_micro[0],
                axis_b_micro[1],
                axis_b_micro[2]
            ),
            crate::JointKind::Spring {
                anchor_a_mm,
                anchor_b_mm,
                rest_mm,
                stiffness_n_m,
                damping_ns_m,
            } => format!(
                "joint {} {} {} {} spring {} {} {} {} {} {} {rest_mm} {stiffness_n_m} {damping_ns_m}",
                joint.id,
                joint.zone,
                joint.a,
                joint.b,
                anchor_a_mm[0],
                anchor_a_mm[1],
                anchor_a_mm[2],
                anchor_b_mm[0],
                anchor_b_mm[1],
                anchor_b_mm[2]
            ),
        };
        if let Some(limit) = joint.settings.break_impulse {
            line.push_str(&format!(" break:{limit}"));
        }
        if joint.settings.collide_connected {
            line.push_str(" collide:1");
        }
        if let Some([min, max]) = joint.settings.limits_urad {
            line.push_str(&format!(" limits:{min}:{max}"));
        }
        if let Some(motor) = joint.settings.motor {
            line.push_str(&format!(
                " motor:{}:{}",
                motor.target_velocity_mrad_s, motor.max_torque_mnm
            ));
        }
        if matches!(joint.kind, crate::JointKind::Hinge { .. }) {
            let angle = world.hinge_angle_urad(joint.id).unwrap_or(joint.angle_urad);
            line.push_str(&format!(" angle:{angle}"));
        }
        let _ = writeln!(out, "{line}");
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
