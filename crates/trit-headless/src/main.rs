//! **sample** — M0 coordinate/zone demo. The smallest end-to-end use of the kernel.
//!
//! M0 headless demo: build a small frame/zone graph, resolve coordinates,
//! locate zones, exercise origin rebase, and print a camera-relative vector.
//!
//! This binary does not render. It is the acceptance harness for the coordinate
//! and zone kernel before any GPU work starts.

use std::error::Error;

use trit_kernel::prelude::*;

fn main() -> Result<(), Box<dyn Error>> {
    run()
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut frames = FrameGraph::new();
    let universe = frames.add_root("Universe", FrameKind::Universe)?;
    let sol = frames.add_child(
        universe,
        "Sol",
        FrameKind::StarSystem,
        FrameTransform::from_translation(Vec3Mm::ZERO),
    )?;

    // 1 AU in millimetres. This is intentionally far beyond f32 precision.
    let one_au_mm = 149_597_870_700_000_i64;
    let terra = frames.add_child(
        sol,
        "Terra",
        FrameKind::Planet,
        FrameTransform::new(
            Vec3Mm::new(one_au_mm, 0, 0),
            Quat::from_axis_angle([0.0, 0.0, 1.0], 0.30),
        ),
    )?;

    let surface = frames.add_child(
        terra,
        "Terra.Surface",
        FrameKind::Surface,
        FrameTransform::from_translation(Vec3Mm::new(0, 6_371_000_000, 0)),
    )?;

    let landing = frames.add_child(
        surface,
        "Terra.Landing",
        FrameKind::LandingZone,
        FrameTransform::from_translation(Vec3Mm::new(0, 0, 0)),
    )?;

    let ship = frames.add_child(
        landing,
        "Ship.Grid",
        FrameKind::LocalGrid,
        FrameTransform::new(
            Vec3Mm::new(10_000, 0, 0),
            Quat::from_axis_angle([0.0, 0.0, 1.0], 0.10),
        ),
    )?;

    let part = frames.add_child(
        ship,
        "Ship.Part",
        FrameKind::Part,
        FrameTransform::from_translation(Vec3Mm::new(500, 500, 500)),
    )?;

    let mut zones = ZoneGraph::new();
    let system_zone = zones.add_root(
        "system",
        sol,
        bounds(200_000_000_000_000),
        SimulationLevel::Background,
        AuthorityId::new(10),
    )?;
    let planet_zone = zones.add_child(
        system_zone,
        "planet",
        terra,
        bounds(7_000_000_000),
        SimulationLevel::Active,
        AuthorityId::new(11),
    )?;
    let surface_zone = zones.add_child(
        planet_zone,
        "surface",
        surface,
        bounds(1_000_000_000),
        SimulationLevel::Active,
        AuthorityId::new(12),
    )?;
    let landing_zone = zones.add_child(
        surface_zone,
        "landing",
        landing,
        bounds(100_000),
        SimulationLevel::Active,
        AuthorityId::new(13),
    )?;
    let ship_zone = zones.add_child(
        landing_zone,
        "ship",
        ship,
        bounds(5_000),
        SimulationLevel::Active,
        AuthorityId::new(14),
    )?;
    let _cabin_zone = zones.add_child(
        ship_zone,
        "ship.cabin",
        ship,
        bounds(500),
        SimulationLevel::Dormant,
        AuthorityId::new(15),
    )?;

    println!("TRIT M0 headless: frames + zones");
    println!();

    println!("== frames ==");
    for frame in frames.iter() {
        let world = frames.world_transform(frame.id())?;
        println!(
            "id={} parent={} kind={} name={} local={} world={}",
            frame.id(),
            frame
                .parent()
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".to_string()),
            frame.kind(),
            frame.name(),
            frame.transform().translation_mm,
            world.translation_mm
        );
    }

    println!();
    println!("== frame paths ==");
    for frame in frames.iter() {
        let names = frames
            .path(frame.id())?
            .iter()
            .filter_map(|id| frames.get(*id))
            .map(|f| f.name())
            .collect::<Vec<_>>()
            .join(" > ");
        println!("{}: {}", frame.name(), names);
    }

    println!();
    println!("== world positions ==");
    let orbit = WorldPos::new(sol, Vec3Mm::new(130_000_000_000_000, 0, 0));
    let surface_point = WorldPos::new(surface, Vec3Mm::new(100, 0, 0));
    let landing_point = WorldPos::new(landing, Vec3Mm::new(10, 0, 0));
    let ship_point = WorldPos::new(ship, Vec3Mm::new(100, 0, 0));
    let part_point = WorldPos::new(part, Vec3Mm::ZERO);

    for (name, position) in [
        ("orbit", orbit),
        ("surface", surface_point),
        ("landing", landing_point),
        ("ship", ship_point),
        ("part", part_point),
    ] {
        let resolved = frames.resolve(position)?;
        println!(
            "{}: frame={} local={} world={} depth={}",
            name,
            position.frame,
            position.local_mm,
            resolved.world_mm,
            resolved.frame_path.len()
        );
    }

    println!();
    println!("== zone lookup ==");
    for (name, frame, point) in [
        ("orbit", sol, Vec3Mm::new(130_000_000_000_000, 0, 0)),
        ("surface", surface, Vec3Mm::new(100, 0, 0)),
        ("landing", landing, Vec3Mm::new(10, 0, 0)),
        ("ship", ship, Vec3Mm::new(100, 0, 0)),
    ] {
        let hit = zones
            .locate_hit(frame, point)
            .ok_or_else(|| std::io::Error::other("zone lookup unexpectedly failed"))?;
        println!(
            "{} -> zone={} name={} depth={} volume={} path={}",
            name,
            hit.zone,
            zones.get(hit.zone).map(|z| z.name()).unwrap_or("<missing>"),
            hit.depth,
            hit.volume_mm3,
            zone_path_names(&zones, hit.zone)
        );
    }

    println!();
    println!("== zone transition ==");
    let transition = zones.transition(Some(surface_zone), landing, Vec3Mm::new(10, 0, 0))?;
    println!(
        "from={} to={} path={}",
        transition
            .from
            .map(|id| zones.get(id).map(|z| z.name()).unwrap_or("<missing>"))
            .unwrap_or("-"),
        zones
            .get(transition.to)
            .map(|z| z.name())
            .unwrap_or("<missing>"),
        zone_path_names(&zones, transition.to)
    );

    println!();
    println!("== origin rebase ==");
    let landing_before = frames.world_transform(landing)?;
    let event = frames.rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))?;
    let landing_after = frames.world_transform(landing)?;
    println!(
        "frame={} old={} new={} delta={}",
        event.frame, event.old_origin_mm, event.new_origin_mm, event.delta_mm
    );
    println!(
        "landing world before={} after={} preserved={}",
        landing_before.translation_mm,
        landing_after.translation_mm,
        landing_before.translation_mm == landing_after.translation_mm
    );
    println!(
        "landing local after rebase={}",
        frames
            .get(landing)
            .ok_or_else(|| std::io::Error::other("landing frame missing after rebase"))?
            .transform()
            .translation_mm
    );

    println!();
    println!("== render relative ==");
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let relative = frames.render_relative(camera, part_point)?;
    println!(
        "camera={} point={} -> [{:.6}, {:.6}, {:.6}] m",
        camera.frame, part_point.frame, relative[0], relative[1], relative[2]
    );

    println!();
    println!("== time ==");
    let mut time = WorldTime::new(60)?;
    for _ in 0..3 {
        time.advance()?;
    }
    println!(
        "tick={} tick_hz={} seconds={:.6}",
        time.tick(),
        time.tick_hz(),
        time.seconds()
    );

    println!();
    println!("M0 OK");
    Ok(())
}

fn bounds(size: i64) -> ZoneBounds {
    ZoneBounds::new(Vec3Mm::splat(-size), Vec3Mm::splat(size)).expect("valid bounds")
}

fn zone_path_names(zones: &ZoneGraph, zone: ZoneId) -> String {
    zones
        .path(zone)
        .map(|path| {
            path.iter()
                .filter_map(|id| zones.get(*id))
                .map(|z| z.name())
                .collect::<Vec<_>>()
                .join(" > ")
        })
        .unwrap_or_else(|_| "<cycle>".to_string())
}
