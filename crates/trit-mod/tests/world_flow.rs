//! End-to-end data flow: real mod package + real script -> `ModHost` command queue ->
//! a real `trit-world` `World`. The host never touches the world; the test's applier does.

mod common;

use common::{script_manifest, write_mod, TempDir};
use trit_kernel::Tick;
use trit_mod::{ApiVersion, Command, Hook, HostConfig, ModHost, ModId, QueuedCommand};
use trit_world::{Aabb, World};

const DEMO_SCRIPT: &str = r#"
fn on_load {
    emit spawn_box(zone = 7, center = [0, 500, 0], half = [50, 50, 50], velocity = [0, 0, 0], mass = 1)
    emit signal(text = "spawned")
}
fn on_tick {
    if tick == 1 {
        emit teleport(zone = 7, body = 1, center = [1000, 500, 0])
        emit set_velocity(zone = 7, body = 1, velocity = [600, 0, 0])
    }
    if tick == 2 {
        emit set_velocity(zone = 7, body = 1, velocity = [0, 0, 0])
    }
    if tick == 3 {
        emit despawn(zone = 7, body = 1)
    }
}
"#;

/// Apply one queued command to the world outside the host.
fn apply(world: &mut World, queued: &QueuedCommand, signals: &mut Vec<String>) -> bool {
    match &queued.command {
        Command::SpawnBox {
            zone,
            center_mm,
            half_mm,
            velocity_mm_s,
            mass,
        } => {
            let aabb = Aabb::new(
                [
                    center_mm[0] - half_mm[0],
                    center_mm[1] - half_mm[1],
                    center_mm[2] - half_mm[2],
                ],
                [
                    center_mm[0] + half_mm[0],
                    center_mm[1] + half_mm[1],
                    center_mm[2] + half_mm[2],
                ],
            );
            world.spawn(*zone, aabb, *velocity_mm_s, *mass) == 1
        }
        Command::Despawn { zone, body } => world.despawn(*zone, *body),
        Command::Teleport {
            zone,
            body,
            center_mm,
        } => world.teleport_body(*zone, *body, *center_mm),
        Command::SetVelocity {
            zone,
            body,
            velocity_mm_s,
        } => world.set_velocity(*zone, *body, *velocity_mm_s),
        Command::EmitSignal(text) => {
            signals.push(text.clone());
            true
        }
    }
}

#[test]
fn script_commands_drive_a_real_world_through_the_queue() {
    let temp = TempDir::new("world-flow");
    let manifest = script_manifest(
        "demo:spawner",
        "1.0.0",
        "runtime",
        "[capabilities]\nread = [\"world.zone\"]\nwrite = [\"world.entity.command\"]\n",
    );
    write_mod(&temp, "spawner", &manifest, DEMO_SCRIPT);
    let config = HostConfig::new(ApiVersion::new(1, 0, 0))
        .allow("world.zone")
        .allow("world.entity.command");

    let mut host = ModHost::load(temp.path(), &config).expect("load");
    let spawner = ModId::parse("demo:spawner").unwrap();
    assert!(host.get(&spawner).unwrap().active);

    let mut world = World::new(2_000);
    let mut signals: Vec<String> = Vec::new();

    // on_load: one spawn command and one signal, both at tick 0 / Hook::Load.
    let load = host.drain_commands();
    assert_eq!(load.len(), 2);
    assert_eq!(
        load[0].origin,
        trit_mod::CommandOrigin {
            tick: Tick(0),
            hook: Hook::Load,
            mod_id: spawner.clone(),
            sequence: 0
        }
    );
    assert_eq!(load[1].origin.sequence, 1);
    for queued in &load {
        assert!(apply(&mut world, queued, &mut signals), "{queued:?}");
    }
    assert_eq!(signals, vec!["spawned".to_owned()]);
    assert_eq!(world.body_count(), 1);
    {
        let body = world
            .zone(7)
            .and_then(|zone| zone.body(1))
            .expect("spawned body 1 in zone 7");
        assert_eq!(body.center_mm, [0, 500, 0]);
        assert_eq!(body.half_mm, [50, 50, 50]);
        assert_eq!(body.velocity_mm_s, [0, 0, 0]);
        assert_eq!(body.mass, 1);
    }

    // Tick 0: the script has nothing to say yet.
    host.tick(Tick(0));
    assert!(host.drain_commands().is_empty());

    // Tick 1: teleport + set_velocity both apply; one 120 Hz world step moves the body 5 mm.
    host.tick(Tick(1));
    let step1 = host.drain_commands();
    assert_eq!(step1.len(), 2);
    assert_eq!(
        step1[0].command,
        Command::Teleport {
            zone: 7,
            body: 1,
            center_mm: [1000, 500, 0],
        }
    );
    assert_eq!(
        step1[1].command,
        Command::SetVelocity {
            zone: 7,
            body: 1,
            velocity_mm_s: [600, 0, 0],
        }
    );
    assert_eq!(step1[0].origin.tick, Tick(1));
    assert_eq!(step1[0].origin.hook, Hook::Tick);
    assert_eq!(step1[0].origin.sequence, 0);
    assert_eq!(step1[1].origin.sequence, 1);
    for queued in &step1 {
        assert!(apply(&mut world, queued, &mut signals), "{queued:?}");
    }
    {
        let body = world.zone(7).and_then(|zone| zone.body(1)).expect("body 1");
        assert_eq!(body.center_mm, [1000, 500, 0]);
        assert_eq!(body.velocity_mm_s, [600, 0, 0]);
    }
    let stats = world.tick(1_000_000_000 / 120);
    assert_eq!(stats.bodies, 1);
    {
        let body = world.zone(7).and_then(|zone| zone.body(1)).expect("body 1");
        assert_eq!(body.center_mm[0], 1005, "600 mm/s * 1/120 s = 5 mm");
        assert_eq!(body.center_mm[1], 500);
    }

    // Tick 2: velocity is reset to zero and the world step keeps the body in place.
    host.tick(Tick(2));
    let step2 = host.drain_commands();
    assert_eq!(step2.len(), 1);
    assert_eq!(
        step2[0].command,
        Command::SetVelocity {
            zone: 7,
            body: 1,
            velocity_mm_s: [0, 0, 0],
        }
    );
    assert!(apply(&mut world, &step2[0], &mut signals));
    let _ = world.tick(1_000_000_000 / 120);
    {
        let body = world.zone(7).and_then(|zone| zone.body(1)).expect("body 1");
        assert_eq!(body.center_mm, [1005, 500, 0]);
        assert_eq!(body.velocity_mm_s, [0, 0, 0]);
    }

    // Tick 3: despawn removes the body from the world.
    host.tick(Tick(3));
    let step3 = host.drain_commands();
    assert_eq!(step3.len(), 1);
    assert_eq!(step3[0].command, Command::Despawn { zone: 7, body: 1 });
    assert!(apply(&mut world, &step3[0], &mut signals));
    assert_eq!(world.body_count(), 0);
    assert!(world.zone(7).and_then(|zone| zone.body(1)).is_none());

    // Tick 4: nothing left to emit; no traps were hit along the way.
    host.tick(Tick(4));
    assert!(host.drain_commands().is_empty());
    assert!(host.diagnostics().is_empty());
    assert_eq!(signals, vec!["spawned".to_owned()]);
    assert!(host.get(&spawner).unwrap().active);
}
