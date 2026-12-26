//! Shape/body/static parsing helpers: corners, spin, quat, shape, body push.
//!
//! Split out of `scene_file.rs` in round 107; same code, own module.

use super::*;

pub(super) fn corners(
    tokens: &[&str],
    start: usize,
    line: usize,
) -> Result<([i64; 3], [i64; 3]), SceneError> {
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

pub(super) fn box_from_center(
    center: [i64; 3],
    half: [i64; 3],
    line: usize,
) -> Result<Aabb, SceneError> {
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

pub(super) fn parse_spin(token: &str, line: usize) -> Result<[i64; 3], SceneError> {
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

pub(super) fn parse_quat(token: &str, line: usize) -> Result<[i32; 4], SceneError> {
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
pub(super) fn parse_shape(token: &str, half: [i64; 3], line: usize) -> Result<Shape, SceneError> {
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

pub(super) fn push_body(world: &mut World, zone: u64, body: Body) {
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
pub(super) fn push_static_shape(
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
