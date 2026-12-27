//! Recorder and playback: deterministic replay of a real world, mod command
//! conversion, rollback on failed batches, empty replays and divergence detection.

mod common;

use common::{script_manifest, write_mod, TempDir};
use trit_kernel::Tick;
use trit_mod::{ApiVersion, Command, HostConfig, ModHost, ModId};
use trit_replay::{
    apply_command, digest_world, Replay, ReplayCommand, ReplayDivergence, ReplayEffect,
    ReplayEffectCounts, ReplayError, ReplayRecorder, WorldDigest, MAX_DT_NS, MAX_SIGNAL_BYTES,
};
use trit_world::{FieldKind, FieldSpec, JointKind, World, WorldJointSettings, QUAT_ONE};

type FailureCase = (ReplayCommand, fn(&ReplayError) -> bool);

/// 120 Hz fixed step, truncated to whole nanoseconds.
const DT: u64 = 1_000_000_000 / 120;

fn build_world() -> World {
    let mut world = World::new(2_000);
    world.zone_mut(1);
    world.zone_mut(2);
    world
}

/// Record a real world through zone creation, body spawn/move/velocity/asset,
/// statics, signals (Unicode, newline, empty) and despawns, plus a tick-only frame.
///
/// Returns the replay, the digest returned by each `step`, and the live world text
/// after each step.
fn demo() -> (Replay, Vec<WorldDigest>, Vec<String>) {
    let mut world = build_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let mut digests = Vec::new();
    let mut texts = Vec::new();

    let d0 = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::AddStatic {
                    zone: 1,
                    min_mm: [-1_000, 0, -1_000],
                    max_mm: [1_000, 50, 1_000],
                    asset: 11,
                },
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 100, 0],
                    half_mm: [50, 50, 50],
                    velocity_mm_s: [600, 0, 0],
                    mass: 1,
                    asset: 3,
                },
                ReplayCommand::Signal("开始\n🎉".to_owned()),
            ],
        )
        .unwrap();
    digests.push(d0);
    texts.push(world.to_scene_text());

    let d1 = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 1,
                    velocity_mm_s: [0, 500, 0],
                },
                ReplayCommand::SetBodyAsset {
                    zone: 1,
                    body: 1,
                    asset: 7,
                },
                ReplayCommand::SpawnBox {
                    zone: 2,
                    center_mm: [-200, 150, 30],
                    half_mm: [20, 30, 40],
                    velocity_mm_s: [0, 0, -100],
                    mass: 2,
                    asset: 0,
                },
                ReplayCommand::Signal(String::new()),
            ],
        )
        .unwrap();
    digests.push(d1);
    texts.push(world.to_scene_text());

    let d2 = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::Teleport {
                    zone: 1,
                    body: 1,
                    center_mm: [1_234, 300, -56],
                },
                ReplayCommand::RemoveStatic { zone: 1, id: 1 },
                ReplayCommand::Signal("line1\nline2\t✓".to_owned()),
            ],
        )
        .unwrap();
    digests.push(d2);
    texts.push(world.to_scene_text());

    let d3 = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::Despawn { zone: 2, body: 2 },
                ReplayCommand::Despawn { zone: 1, body: 1 },
            ],
        )
        .unwrap();
    digests.push(d3);
    texts.push(world.to_scene_text());

    let d4 = recorder.step(&mut world, &[]).unwrap();
    digests.push(d4);
    texts.push(world.to_scene_text());

    let replay = recorder.finish();
    (replay, digests, texts)
}

#[test]
fn recorded_world_replays_clean_and_reproduces_scene_text_every_frame() {
    let (replay, digests, texts) = demo();
    let initial = build_world();

    // Recording surface.
    assert_eq!(replay.dt_ns(), DT);
    assert_eq!(replay.len(), 5);
    assert!(!replay.is_empty());
    assert_eq!(replay.frames().len(), 5);
    assert_eq!(replay.initial_text(), initial.to_scene_text());
    assert_eq!(replay.initial_digest(), digest_world(&initial));
    for (index, frame) in replay.frames().iter().enumerate() {
        assert_eq!(frame.frame(), index as u64);
        assert_eq!(frame.digest(), digests[index]);
    }
    assert_eq!(replay.frames()[0].commands().len(), 3);
    assert_eq!(
        replay.frames()[0].commands()[2],
        ReplayCommand::Signal("开始\n🎉".to_owned())
    );
    assert!(
        replay.frames()[4].commands().is_empty(),
        "tick-only frame recorded"
    );
    assert_eq!(
        replay.frames()[1].commands()[3],
        ReplayCommand::Signal(String::new())
    );

    // Playback with a hook that captures the world text after each tick.
    let mut played = replay.clone();
    let mut seen_texts = Vec::new();
    let mut seen_indices = Vec::new();
    let report = played
        .play_with(|index, world| {
            seen_indices.push(index);
            seen_texts.push(world.to_scene_text());
        })
        .unwrap();
    assert!(report.is_clean());
    assert_eq!(report.divergence, None);
    assert_eq!(seen_indices, vec![0, 1, 2, 3, 4]);
    assert_eq!(
        seen_texts, texts,
        "the replayed world text matches the live world text after every frame"
    );

    // Report contents on a clean run.
    assert_eq!(report.frames_played, replay.len());
    assert_eq!(report.initial_digest, replay.initial_digest());
    assert_eq!(report.final_digest, *digests.last().unwrap());
    assert_eq!(report.final_digest, replay.frames()[4].digest());
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 2,
            statics_added: 1,
            fields_added: 0,
            joints_added: 0,
            triggers_added: 0,
            changed: 6,
            signals: 3,
        }
    );

    // `play` (no hook) agrees, can run again, and `into_result` passes clean reports.
    let again = replay.play().unwrap();
    assert_eq!(again, report);
    let clean = report.into_result().expect("clean report converts to Ok");
    assert_eq!(clean.final_digest, replay.frames()[4].digest());
}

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

fn step_host(
    host: &mut ModHost,
    world: &mut World,
    recorder: &mut ReplayRecorder,
    texts: &mut Vec<String>,
) -> usize {
    let commands: Vec<ReplayCommand> = host
        .drain_commands()
        .into_iter()
        .map(|queued| ReplayCommand::from(queued.command))
        .collect();
    let count = commands.len();
    recorder
        .step(world, &commands)
        .expect("recorded step succeeds");
    texts.push(world.to_scene_text());
    count
}

#[test]
fn mod_commands_convert_and_drive_a_recorded_replay() {
    // Direct conversion of every mod command; SpawnBox gains asset = 0.
    assert_eq!(
        ReplayCommand::from(Command::SpawnBox {
            zone: 7,
            center_mm: [0, 500, 0],
            half_mm: [50, 50, 50],
            velocity_mm_s: [1, 2, 3],
            mass: 4,
        }),
        ReplayCommand::SpawnBox {
            zone: 7,
            center_mm: [0, 500, 0],
            half_mm: [50, 50, 50],
            velocity_mm_s: [1, 2, 3],
            mass: 4,
            asset: 0,
        }
    );
    assert_eq!(
        ReplayCommand::from(Command::Despawn { zone: 7, body: 1 }),
        ReplayCommand::Despawn { zone: 7, body: 1 }
    );
    assert_eq!(
        ReplayCommand::from(Command::Teleport {
            zone: 7,
            body: 1,
            center_mm: [10, 20, 30],
        }),
        ReplayCommand::Teleport {
            zone: 7,
            body: 1,
            center_mm: [10, 20, 30],
        }
    );
    assert_eq!(
        ReplayCommand::from(Command::SetVelocity {
            zone: 7,
            body: 1,
            velocity_mm_s: [4, 5, 6],
        }),
        ReplayCommand::SetVelocity {
            zone: 7,
            body: 1,
            velocity_mm_s: [4, 5, 6],
        }
    );
    assert_eq!(
        ReplayCommand::from(Command::EmitSignal("信号\n".to_owned())),
        ReplayCommand::Signal("信号\n".to_owned())
    );

    // Real mod package -> ModHost queue -> conversion -> recorder -> replay.
    let temp = TempDir::new("mod-flow");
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
    let mut host = ModHost::load(temp.path(), &config).expect("load mod host");
    let spawner = ModId::parse("demo:spawner").unwrap();
    assert!(host.get(&spawner).unwrap().active);

    let mut world = World::new(2_000);
    // Zones exist before replay commands target them; the mod script spawns in zone 7.
    world.zone_mut(7);
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let mut texts = Vec::new();

    // on_load: spawn + signal, then the world ticks once for that frame.
    assert_eq!(
        step_host(&mut host, &mut world, &mut recorder, &mut texts),
        2
    );
    {
        let body = world
            .zone(7)
            .and_then(|zone| zone.body(1))
            .expect("spawned body");
        assert_eq!(body.center_mm, [0, 500, 0]);
        assert_eq!(body.half_mm, [50, 50, 50]);
        assert_eq!(body.mass, 1);
        assert_eq!(body.asset, 0);
    }

    host.tick(Tick(0));
    assert_eq!(
        step_host(&mut host, &mut world, &mut recorder, &mut texts),
        0
    );

    // Tick 1: teleport to x = 1000 and velocity 600 mm/s; one 120 Hz step moves 5 mm.
    host.tick(Tick(1));
    assert_eq!(
        step_host(&mut host, &mut world, &mut recorder, &mut texts),
        2
    );
    {
        let body = world.zone(7).and_then(|zone| zone.body(1)).expect("body 1");
        assert_eq!(body.center_mm, [1_005, 500, 0]);
        assert_eq!(body.velocity_mm_s, [600, 0, 0]);
    }

    host.tick(Tick(2));
    assert_eq!(
        step_host(&mut host, &mut world, &mut recorder, &mut texts),
        1
    );
    {
        let body = world.zone(7).and_then(|zone| zone.body(1)).expect("body 1");
        assert_eq!(body.center_mm, [1_005, 500, 0]);
        assert_eq!(body.velocity_mm_s, [0, 0, 0]);
    }

    host.tick(Tick(3));
    assert_eq!(
        step_host(&mut host, &mut world, &mut recorder, &mut texts),
        1
    );
    assert!(world.zone(7).and_then(|zone| zone.body(1)).is_none());

    host.tick(Tick(4));
    assert_eq!(
        step_host(&mut host, &mut world, &mut recorder, &mut texts),
        0
    );

    assert!(host.diagnostics().is_empty());
    assert!(host.get(&spawner).unwrap().active);
    let final_text = world.to_scene_text();

    let replay = recorder.finish();
    assert_eq!(replay.len(), 6);
    assert_eq!(replay.frames()[0].frame(), 0);
    assert_eq!(
        replay.frames()[0].commands(),
        &[
            ReplayCommand::SpawnBox {
                zone: 7,
                center_mm: [0, 500, 0],
                half_mm: [50, 50, 50],
                velocity_mm_s: [0, 0, 0],
                mass: 1,
                asset: 0,
            },
            ReplayCommand::Signal("spawned".to_owned()),
        ]
    );

    let mut played = replay.clone();
    let mut seen = Vec::new();
    let report = played
        .play_with(|_, world| seen.push(world.to_scene_text()))
        .unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.frames_played, 6);
    assert_eq!(seen, texts);
    assert_eq!(seen.last().unwrap(), &final_text);
    assert_eq!(report.final_digest, replay.frames()[5].digest());
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 1,
            statics_added: 0,
            fields_added: 0,
            joints_added: 0,
            triggers_added: 0,
            changed: 4, // teleport, set_velocity, set_velocity, despawn
            signals: 1,
        }
    );

    // A converted signal also applies directly and leaves the world untouched.
    let signal = ReplayCommand::from(Command::EmitSignal("direct".to_owned()));
    let before = digest_world(&world);
    assert_eq!(
        apply_command(&mut world, &signal).unwrap(),
        ReplayEffect::Signal("direct".to_owned())
    );
    assert_eq!(digest_world(&world), before);
}

#[test]
fn empty_replay_is_clean_roundtrips_and_never_calls_the_hook() {
    let world = build_world();
    let recorder = ReplayRecorder::new(&world, DT).unwrap();
    let replay = recorder.finish();
    assert!(replay.is_empty());
    assert_eq!(replay.len(), 0);
    assert_eq!(replay.initial_digest(), digest_world(&world));
    assert_eq!(replay.initial_text(), world.to_scene_text());

    let mut calls = 0;
    let mut replay_for_hook = replay.clone();
    let report = replay_for_hook.play_with(|_, _| calls += 1).unwrap();
    assert_eq!(calls, 0);
    assert!(report.is_clean());
    assert_eq!(report.divergence, None);
    assert_eq!(report.frames_played, 0);
    assert_eq!(report.final_digest, replay.initial_digest());
    assert_eq!(report.initial_digest, replay.initial_digest());
    assert_eq!(report.effects, ReplayEffectCounts::default());
    assert!(report.into_result().is_ok());

    let bytes = replay.to_bytes();
    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.to_bytes(), bytes);
    let report = decoded.play().unwrap();
    assert!(report.is_clean());
    assert_eq!(report.final_digest, decoded.initial_digest());
}

#[test]
fn failed_batch_restores_world_and_leaves_recorder_unchanged() {
    let mut world = build_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let frame0_digest = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 100, 0],
                    half_mm: [50, 50, 50],
                    velocity_mm_s: [1, 2, 3],
                    mass: 1,
                    asset: 0,
                },
                ReplayCommand::AddStatic {
                    zone: 1,
                    min_mm: [-1_000, -200, -1_000],
                    max_mm: [1_000, -100, 1_000],
                    asset: 0,
                },
                ReplayCommand::Signal("ok".to_owned()),
            ],
        )
        .unwrap();
    let before_text = world.to_scene_text();
    let before_digest = digest_world(&world);
    let before_ticks = world.ticks();
    assert_eq!(frame0_digest, before_digest);
    assert_eq!(before_ticks, 1);

    // A batch that starts with valid mutations (a new body would get id 2, a
    // velocity change and a signal) and ends with an invalid spawn: everything in
    // the batch must roll back, including the id counter and the tick count.
    let error = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [500, 100, 0],
                    half_mm: [10, 10, 10],
                    velocity_mm_s: [0, 0, 0],
                    mass: 1,
                    asset: 0,
                },
                ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 1,
                    velocity_mm_s: [9, 9, 9],
                },
                ReplayCommand::Signal("never recorded".to_owned()),
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 0, 0],
                    half_mm: [10, 0, 10],
                    velocity_mm_s: [0, 0, 0],
                    mass: 1,
                    asset: 0,
                },
            ],
        )
        .expect_err("invalid spawn rejects the whole batch");
    assert!(
        matches!(error, ReplayError::NonPositiveHalf([10, 0, 10])),
        "{error}"
    );
    assert_eq!(world.to_scene_text(), before_text);
    assert_eq!(digest_world(&world), before_digest);
    assert_eq!(world.ticks(), before_ticks);
    assert_eq!(world.body_count(), 1);
    assert!(
        world.zone(1).unwrap().body(2).is_none(),
        "partial spawn leaked"
    );
    assert_eq!(
        world.zone(1).unwrap().body(1).unwrap().velocity_mm_s,
        [1, 2, 3]
    );
    assert_eq!(world.zone(1).unwrap().statics().len(), 1);

    // Other failure kinds also restore the world and consume no frame.
    let failures: Vec<FailureCase> = vec![
        (ReplayCommand::Despawn { zone: 9, body: 1 }, |error| {
            matches!(error, ReplayError::ZoneNotFound(9))
        }),
        (
            ReplayCommand::SpawnBox {
                zone: 0,
                center_mm: [0, 0, 0],
                half_mm: [10, 10, 10],
                velocity_mm_s: [0, 0, 0],
                mass: 1,
                asset: 0,
            },
            |error| matches!(error, ReplayError::ZoneNotFound(0)),
        ),
        (
            ReplayCommand::Teleport {
                zone: 1,
                body: 99,
                center_mm: [0, 0, 0],
            },
            |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 99 }),
        ),
        (ReplayCommand::RemoveStatic { zone: 1, id: 99 }, |error| {
            matches!(error, ReplayError::StaticNotFound { zone: 1, id: 99 })
        }),
        (
            ReplayCommand::SpawnBox {
                zone: 1,
                center_mm: [0, 0, 0],
                half_mm: [101_000, 101_000, 101_000],
                velocity_mm_s: [0, 0, 0],
                mass: 1,
                asset: 0,
            },
            |error| matches!(error, ReplayError::BoundsTooLarge { .. }),
        ),
        (
            ReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES + 1)),
            |error| {
                matches!(
                    error,
                    ReplayError::LimitExceeded {
                        what: "signal bytes",
                        ..
                    }
                )
            },
        ),
    ];
    for (command, check) in failures {
        let batch = [
            ReplayCommand::SetVelocity {
                zone: 1,
                body: 1,
                velocity_mm_s: [7, 7, 7],
            },
            command,
        ];
        let error = recorder
            .step(&mut world, &batch)
            .expect_err("batch must fail");
        assert!(check(&error), "unexpected error: {error}");
        assert_eq!(world.to_scene_text(), before_text);
        assert_eq!(digest_world(&world), before_digest);
        assert_eq!(world.ticks(), before_ticks);
    }

    // The recorder did not advance: the next successful frame is frame 1 and the
    // next spawned body still gets id 2.
    let digest1 = recorder
        .step(
            &mut world,
            &[ReplayCommand::SpawnBox {
                zone: 1,
                center_mm: [500, 100, 0],
                half_mm: [10, 10, 10],
                velocity_mm_s: [0, 0, 0],
                mass: 1,
                asset: 0,
            }],
        )
        .unwrap();
    assert!(
        world.zone(1).unwrap().body(2).is_some(),
        "id 2 was not consumed by failed batches"
    );
    assert!(world.zone(1).unwrap().body(3).is_none());
    assert_eq!(world.ticks(), 2);
    let final_text = world.to_scene_text();

    let replay = recorder.finish();
    assert_eq!(replay.len(), 2);
    assert_eq!(replay.frames()[0].frame(), 0);
    assert_eq!(replay.frames()[1].frame(), 1);
    assert_eq!(replay.frames()[0].digest(), frame0_digest);
    assert_eq!(replay.frames()[1].digest(), digest1);

    let mut seen = Vec::new();
    let mut played = replay.clone();
    let report = played
        .play_with(|_, world| seen.push(world.to_scene_text()))
        .unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.frames_played, 2);
    assert_eq!(seen, vec![before_text, final_text.clone()]);
    assert_eq!(report.final_digest, digest1);
}

#[test]
fn failure_on_a_fresh_recorder_records_nothing() {
    let mut world = build_world();
    let before = world.to_scene_text();
    let before_digest = digest_world(&world);
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let error = recorder
        .step(
            &mut world,
            &[
                ReplayCommand::AddStatic {
                    zone: 1,
                    min_mm: [0, 0, 0],
                    max_mm: [10, 10, 10],
                    asset: 0,
                },
                ReplayCommand::Despawn { zone: 1, body: 1 },
            ],
        )
        .expect_err("missing body fails the batch");
    assert!(
        matches!(error, ReplayError::BodyNotFound { zone: 1, body: 1 }),
        "{error}"
    );
    assert_eq!(world.to_scene_text(), before);
    assert_eq!(digest_world(&world), before_digest);
    assert_eq!(world.ticks(), 0);
    assert!(world.zone(1).unwrap().statics().is_empty());

    let replay = recorder.finish();
    assert!(replay.is_empty());
    let report = replay.play().unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 0);
    assert_eq!(report.final_digest, before_digest);
}

#[test]
fn play_with_hook_injection_reports_divergence_and_stops() {
    let (replay, digests, _) = demo();

    // Inject a teleport after frame 1's tick: frame 1's digest must differ.
    let mut tampered = replay.clone();
    let mut calls = Vec::new();
    let mut injected = None;
    let report = tampered
        .play_with(|index, world| {
            calls.push(index);
            if index == 1 {
                assert!(world.teleport_body(1, 1, [10_000, 500, 0]));
                injected = Some(digest_world(world));
            }
        })
        .unwrap();
    assert_eq!(calls, vec![0, 1], "playback stops after the diverged frame");
    let injected = injected.expect("hook ran on frame 1");
    assert!(!report.is_clean());
    let divergence = report.divergence.expect("divergence");
    assert_eq!(
        divergence,
        ReplayDivergence {
            frame: 1,
            expected: digests[1],
            actual: injected,
        }
    );
    assert_ne!(divergence.expected, divergence.actual);
    assert_eq!(report.frames_played, 1);
    assert_eq!(report.final_digest, injected);
    assert_eq!(report.initial_digest, replay.initial_digest());
    // Frames 0 and 1 (up to the hook) applied their commands.
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 2,
            statics_added: 1,
            fields_added: 0,
            joints_added: 0,
            triggers_added: 0,
            changed: 2,
            signals: 2,
        }
    );
    match report.clone().into_result() {
        Err(ReplayError::Diverged(diverged)) => assert_eq!(diverged, divergence),
        other => panic!("expected Diverged, got {other:?}"),
    }
    assert!(report
        .into_result()
        .unwrap_err()
        .to_string()
        .contains("frame 1"));

    // The replay itself was not modified and still plays clean.
    let clean = tampered.play().unwrap();
    assert!(clean.is_clean());
    assert_eq!(clean.final_digest, *digests.last().unwrap());

    // Divergence on a middle frame: nothing after it runs, final digest is the
    // digest captured right after the hook's mutation.
    let mut middle = replay.clone();
    let mut calls = Vec::new();
    let mut injected = None;
    let report = middle
        .play_with(|index, world| {
            calls.push(index);
            if index == 2 {
                assert!(world.add_static(2, trit_world::Aabb::new([0, 0, 0], [5, 5, 5])) > 0);
                injected = Some(digest_world(world));
            }
        })
        .unwrap();
    assert_eq!(calls, vec![0, 1, 2]);
    let injected = injected.unwrap();
    let divergence = report.divergence.expect("divergence");
    assert_eq!(divergence.frame, 2);
    assert_eq!(divergence.expected, digests[2]);
    assert_eq!(divergence.actual, injected);
    assert_eq!(report.frames_played, 2);
    assert_eq!(report.final_digest, injected);

    // Divergence on the last frame is still reported with frames_played == len - 1.
    let mut last = replay.clone();
    let mut calls = Vec::new();
    let mut injected = None;
    let report = last
        .play_with(|index, world| {
            calls.push(index);
            if index == 4 {
                world.zone_mut(9); // a new empty zone changes the scene text
                injected = Some(digest_world(world));
            }
        })
        .unwrap();
    assert_eq!(calls, vec![0, 1, 2, 3, 4]);
    let injected = injected.unwrap();
    let divergence = report.divergence.expect("divergence");
    assert_eq!(divergence.frame, 4);
    assert_eq!(divergence.expected, digests[4]);
    assert_eq!(divergence.actual, injected);
    assert_ne!(report.final_digest, digests[4]);
    assert_eq!(report.frames_played, 4);
    assert_eq!(report.final_digest, injected);
}

#[test]
fn new_validates_dt_and_rejects_worlds_whose_text_cannot_be_reloaded() {
    let world = build_world();
    match ReplayRecorder::new(&world, 0) {
        Err(ReplayError::ZeroDt) => {}
        other => panic!("expected ZeroDt, got {other:?}"),
    }
    assert_eq!(
        ReplayError::ZeroDt.to_string(),
        "dt_ns must be greater than zero"
    );

    match ReplayRecorder::new(&world, MAX_DT_NS + 1) {
        Err(ReplayError::LimitExceeded {
            what: "dt_ns",
            value,
            max,
        }) => {
            assert_eq!(value, MAX_DT_NS + 1);
            assert_eq!(max, MAX_DT_NS);
        }
        other => panic!("expected dt limit, got {other:?}"),
    }

    // The maximum accepted step is stored verbatim.
    let recorder = ReplayRecorder::new(&world, MAX_DT_NS).unwrap();
    let replay = recorder.finish();
    assert_eq!(replay.dt_ns(), MAX_DT_NS);

    // Zone 0 cannot be written to scene text, so recording from such a world is
    // refused up front instead of failing a later rollback or playback.
    let mut zero_zone = World::new(2_000);
    zero_zone.zone_mut(0);
    match ReplayRecorder::new(&zero_zone, DT) {
        Err(ReplayError::Scene(_)) => {}
        other => panic!("expected Scene error, got {other:?}"),
    }
    let mut spawned_in_zero = World::new(2_000);
    spawned_in_zero.spawn(0, trit_world::Aabb::new([0, 0, 0], [10, 10, 10]), [0; 3], 1);
    assert!(matches!(
        ReplayRecorder::new(&spawned_in_zero, DT),
        Err(ReplayError::Scene(_))
    ));

    // A world restored from scene text is always a valid recording start.
    let restored = World::from_scene_text(&world.to_scene_text()).unwrap();
    let replay = ReplayRecorder::new(&restored, DT).unwrap().finish();
    assert_eq!(replay.initial_digest(), digest_world(&world));
}

#[test]
fn replay_seed_carries_force_fields_through_recording_and_playback() {
    use trit_world::{Aabb, FieldKind, FieldSpec};

    let mut world = World::new(2_000);
    world.spawn(1, Aabb::new([-50, 950, -50], [50, 1_050, 50]), [0; 3], 1);
    let wind = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [300, 0, -100],
        drag_micro_s: 500_000,
    });
    let buoyancy = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 1_000,
        brunt_n2_micro_s2: 40_000,
        max_accel_mm_s2: 500,
    });
    assert_eq!(world.add_field(1, wind), 1);
    assert_eq!(world.add_field(1, buoyancy), 2);
    let fields = world.fields().to_vec();

    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let digest0 = recorder.step(&mut world, &[]).unwrap();
    let text0 = world.to_scene_text();
    let digest1 = recorder.step(&mut world, &[]).unwrap();
    let text1 = world.to_scene_text();
    assert_ne!(text0, text1, "the fields actually move the body");
    let replay = recorder.finish();

    assert!(replay.initial_text().starts_with("trit-world 20\n"));
    assert!(
        replay
            .initial_text()
            .contains("field 1 1 1 wind 300 0 -100 500000\n"),
        "{}",
        replay.initial_text()
    );
    assert!(
        replay
            .initial_text()
            .contains("field 2 1 1 buoyancy 1000 40000 500\n"),
        "{}",
        replay.initial_text()
    );
    assert_eq!(
        replay.initial_digest(),
        digest_world(&World::from_scene_text(replay.initial_text()).unwrap())
    );

    // The binary replay file also keeps the field records in its seed text.
    let bytes = replay.to_bytes();
    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.initial_text(), replay.initial_text());

    let mut played = decoded;
    let mut seen = Vec::new();
    let report = played
        .play_with(|_, replayed_world| {
            seen.push((
                replayed_world.fields().to_vec(),
                replayed_world.to_scene_text(),
            ));
        })
        .unwrap();
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0, fields, "playback keeps both fields");
    assert_eq!(seen[0].1, text0);
    assert_eq!(seen[1].1, text1);
    assert_eq!(report.initial_digest, replay.initial_digest());
    assert_eq!(report.final_digest, digest1);
    assert_eq!(digest0, replay.frames()[0].digest());
}

#[test]
fn field_commands_add_set_and_remove_fields_during_replay() {
    let mut world = build_world();
    world.spawn(
        1,
        trit_world::Aabb::new([-50, 950, -50], [50, 1_050, 50]),
        [0; 3],
        1,
    );
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();

    // Frame 0: no field yet, the body stays put.
    recorder.step(&mut world, &[]).unwrap();
    let still = world.to_scene_text();

    // Frame 1: add point gravity below the body; it starts falling.
    let gravity = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0, 0, 0],
        gm_mm3_s2: 1_000_000_000,
        softening_mm: 100,
        max_accel_mm_s2: 9_800,
    });
    recorder
        .step(
            &mut world,
            &[ReplayCommand::AddField {
                zone: 1,
                spec: gravity,
            }],
        )
        .unwrap();
    let pulled = world.to_scene_text();
    assert_ne!(pulled, still, "the added field moves the body");
    assert!(pulled.contains("field 1 1 1 gravity 0 0 0 1000000000 100 9800\n"));

    // Frame 2: swap the same field id to wind drag; the spec is replaced in place.
    let wind = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [500, 0, 0],
        drag_micro_s: 500_000,
    });
    recorder
        .step(&mut world, &[ReplayCommand::SetField { id: 1, spec: wind }])
        .unwrap();
    let blown = world.to_scene_text();
    assert_ne!(blown, pulled);
    assert!(blown.contains("field 1 1 1 wind 500 0 0 500000\n"));

    // Frame 3: remove field 1 and add a new field in zone 2; the id counter moves on.
    let buoyancy = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 1_000,
        brunt_n2_micro_s2: 40_000,
        max_accel_mm_s2: 500,
    });
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::RemoveField { id: 1 },
                ReplayCommand::AddField {
                    zone: 2,
                    spec: buoyancy,
                },
            ],
        )
        .unwrap();
    let replaced = world.to_scene_text();
    assert!(replaced.contains("field 2 2 1 buoyancy 1000 40000 500\n"));
    assert!(!replaced.contains("field 1 "));

    let replay = recorder.finish();
    assert_eq!(replay.len(), 4);
    assert_eq!(replay.frames()[0].commands().len(), 0);
    assert_eq!(replay.frames()[1].commands().len(), 1);
    assert_eq!(replay.frames()[2].commands().len(), 1);
    assert_eq!(replay.frames()[3].commands().len(), 2);

    // Binary roundtrip keeps the field commands and playback matches the live world.
    let decoded = Replay::from_bytes(&replay.to_bytes()).unwrap();
    assert_eq!(decoded, replay);

    let mut played = decoded;
    let mut texts = Vec::new();
    let report = played
        .play_with(|_, replayed| texts.push(replayed.to_scene_text()))
        .unwrap();
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(texts, vec![still, pulled, blown, replaced]);
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 0,
            statics_added: 0,
            fields_added: 2,
            joints_added: 0,
            triggers_added: 0,
            changed: 2, // set_field, remove_field
            signals: 0,
        }
    );
    assert_eq!(report.final_digest, replay.frames()[3].digest());
}

#[test]
fn joint_commands_add_set_and_remove_joints_during_replay() {
    let mut world = build_world();
    world.spawn(
        1,
        trit_world::Aabb::new([-25, 975, -25], [25, 1_025, 25]),
        [0; 3],
        1,
    );
    world.spawn(
        1,
        trit_world::Aabb::new([275, 975, -25], [325, 1_025, 25]),
        [0; 3],
        1,
    );
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();

    // Frame 0: a distance joint at the current separation holds both bodies.
    let distance = JointKind::Distance {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 300,
    };
    recorder
        .step(
            &mut world,
            &[ReplayCommand::AddJoint {
                zone: 1,
                a: 1,
                b: 2,
                kind: distance,
            }],
        )
        .unwrap();
    let held = world.to_scene_text();
    assert!(held.contains("joint 1 1 1 2 distance 0 0 0 0 0 0 300\n"));

    // Frame 1: swap it to a tighter spring; the bodies are pulled together.
    let spring = JointKind::Spring {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 200,
        stiffness_n_m: 500,
        damping_ns_m: 50,
    };
    recorder
        .step(
            &mut world,
            &[ReplayCommand::SetJoint {
                id: 1,
                kind: spring,
            }],
        )
        .unwrap();
    let pulled = world.to_scene_text();
    assert_ne!(pulled, held);
    let separation = world.zone(1).unwrap().body(2).unwrap().center_mm[0]
        - world.zone(1).unwrap().body(1).unwrap().center_mm[0];
    assert!(
        separation < 300,
        "spring pulls the bodies closer: {separation}"
    );
    assert!(pulled.contains("spring 0 0 0 0 0 0 200 500 50\n"));

    // Frame 2: remove the joint; the record is gone and the id is retired.
    recorder
        .step(&mut world, &[ReplayCommand::RemoveJoint { id: 1 }])
        .unwrap();
    let free = world.to_scene_text();
    assert!(!free.contains("joint "));

    let replay = recorder.finish();
    assert_eq!(replay.len(), 3);
    assert_eq!(replay.frames()[0].commands().len(), 1);
    assert_eq!(replay.frames()[1].commands().len(), 1);
    assert_eq!(replay.frames()[2].commands().len(), 1);

    // Binary roundtrip keeps the joint commands and playback matches the live world.
    let decoded = Replay::from_bytes(&replay.to_bytes()).unwrap();
    assert_eq!(decoded, replay);

    let mut played = decoded;
    let mut texts = Vec::new();
    let report = played
        .play_with(|_, replayed| texts.push(replayed.to_scene_text()))
        .unwrap();
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(texts, vec![held, pulled, free]);
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 0,
            statics_added: 0,
            fields_added: 0,
            joints_added: 1,
            triggers_added: 0,
            changed: 2, // set_joint, remove_joint
            signals: 0,
        }
    );
    assert_eq!(report.final_digest, replay.frames()[2].digest());
}

#[test]
fn joint_settings_commands_record_and_replay_cleanly() {
    let mut world = build_world();
    world.spawn(
        1,
        trit_world::Aabb::new([-525, 975, -25], [-475, 1_025, 25]),
        [0; 3],
        1,
    );
    world.spawn(
        1,
        trit_world::Aabb::new([475, 975, -25], [525, 1_025, 25]),
        [0; 3],
        1,
    );
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let distance = JointKind::Distance {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 1_000,
    };
    recorder
        .step(
            &mut world,
            &[ReplayCommand::AddJoint {
                zone: 1,
                a: 1,
                b: 2,
                kind: distance,
            }],
        )
        .unwrap();
    let held = world.to_scene_text();
    assert!(held.contains("joint 1 1 1 2 distance 0 0 0 0 0 0 1000\n"));

    // Frame 1: pull the bodies apart and arm a break threshold lower than the
    // resulting joint load; the joint breaks during the tick.
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 1,
                    velocity_mm_s: [-400, 0, 0],
                },
                ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 2,
                    velocity_mm_s: [400, 0, 0],
                },
                ReplayCommand::SetJointSettings {
                    id: 1,
                    settings: WorldJointSettings {
                        limits_urad: None,
                        motor: None,
                        break_impulse: Some(100),
                        collide_connected: true,
                    },
                },
            ],
        )
        .unwrap();
    assert!(world.joint(1).is_none(), "threshold breaks the joint");
    let broken = world.to_scene_text();
    assert!(!broken.contains("joint "));

    // Frame 2: a fresh joint with an unlimited threshold and filtered contacts
    // survives the tick with its settings intact.
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::AddJoint {
                    zone: 1,
                    a: 1,
                    b: 2,
                    kind: JointKind::Distance {
                        anchor_a_mm: [0; 3],
                        anchor_b_mm: [0; 3],
                        rest_mm: 1_100,
                    },
                },
                ReplayCommand::SetJointSettings {
                    id: 2,
                    settings: WorldJointSettings {
                        limits_urad: None,
                        motor: None,
                        break_impulse: None,
                        collide_connected: true,
                    },
                },
            ],
        )
        .unwrap();
    let kept = world.to_scene_text();
    assert!(kept.contains("joint 2 1 1 2 distance 0 0 0 0 0 0 1100 collide:1\n"));

    let replay = recorder.finish();
    let decoded = Replay::from_bytes(&replay.to_bytes()).unwrap();
    assert_eq!(decoded, replay);
    let mut played = decoded;
    let mut texts = Vec::new();
    let report = played
        .play_with(|_, replayed| texts.push(replayed.to_scene_text()))
        .unwrap();
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(texts, vec![held, broken, kept]);
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 0,
            statics_added: 0,
            fields_added: 0,
            joints_added: 2,
            triggers_added: 0,
            changed: 4, // two SetVelocity, two SetJointSettings
            signals: 0,
        }
    );
}

#[test]
fn orientation_and_spin_commands_record_and_replay_cleanly() {
    let mut world = build_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let scale = QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;

    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 300, 0],
                    half_mm: [100, 100, 100],
                    velocity_mm_s: [0, 0, 0],
                    mass: 1,
                    asset: 0,
                },
                ReplayCommand::SetBodyOrientation {
                    zone: 1,
                    body: 1,
                    orientation_q30: [0, 0, s, c],
                },
                ReplayCommand::SetBodySpin {
                    zone: 1,
                    body: 1,
                    spin_mrad_s: [0, 0, 1_200],
                },
            ],
        )
        .unwrap();
    // One tick-only frame so the recorded state includes the integrated
    // orientation and spin, not only the command-time values.
    recorder.step(&mut world, &[]).unwrap();
    let replay = recorder.finish();

    let played = replay.clone();
    let report = played.play().unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.frames_played, 2);
    assert_eq!(report.effects.bodies_spawned, 1);
    assert_eq!(report.effects.changed, 2, "orientation + spin");

    // Both commands survive the version-6 binary codec.
    let decoded = Replay::from_bytes(&replay.to_bytes()).unwrap();
    assert_eq!(decoded, replay);
    assert!(decoded.play().unwrap().is_clean());
}

#[test]
fn sleep_and_static_friction_commands_record_and_replay_cleanly() {
    let mut world = build_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::AddStatic {
                    zone: 1,
                    min_mm: [-500, -100, -500],
                    max_mm: [500, 0, 500],
                    asset: 0,
                },
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 100, 0],
                    half_mm: [100, 100, 100],
                    velocity_mm_s: [0, 0, 0],
                    mass: 1,
                    asset: 0,
                },
                ReplayCommand::SetWorldSleeping { enabled: true },
                ReplayCommand::SetStaticFriction {
                    zone: 1,
                    id: 1,
                    friction_permille: 250,
                },
                ReplayCommand::SetBodySleeping {
                    zone: 1,
                    body: 1,
                    sleeping: true,
                },
            ],
        )
        .unwrap();
    // The sleeping body stays put under gravity and contact ticks.
    recorder.step(&mut world, &[]).unwrap();
    assert!(world.is_sleeping(1, 1));
    let replay = recorder.finish();

    let decoded = Replay::from_bytes(&replay.to_bytes()).unwrap();
    assert_eq!(decoded, replay);
    let mut texts = Vec::new();
    let report = decoded
        .clone()
        .play_with(|_, replayed| texts.push(replayed.to_scene_text()))
        .unwrap();
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(
        report.effects,
        ReplayEffectCounts {
            bodies_spawned: 1,
            statics_added: 1,
            fields_added: 0,
            joints_added: 0,
            triggers_added: 0,
            changed: 3, // sleep enable, static friction, body sleep
            signals: 0,
        }
    );
    assert!(texts[0].contains("sleep_enabled 1\n"), "{}", texts[0]);
    assert!(texts[0].contains("asleep 1 1\n"), "{}", texts[0]);
    assert!(texts[0].contains("grip:1000 friction:250"), "{}", texts[0]);
    assert!(texts[1].contains("asleep 1 1\n"), "{}", texts[1]);
    assert!(texts[1].contains("grip:1000 friction:250"), "{}", texts[1]);
}

#[test]
fn solver_configuration_and_trigger_effects_survive_replay_roundtrip() {
    let mut world = World::new(2_000)
        .with_push_passes(3)
        .with_swept(false)
        .with_sweep_passes(2)
        .with_impulses(false)
        .with_max_slides(7)
        .with_contacts(true);
    world.zone_mut(1);
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    recorder
        .step(
            &mut world,
            &[ReplayCommand::AddTrigger {
                zone: 1,
                min_mm: [-100, -100, -100],
                max_mm: [100, 100, 100],
            }],
        )
        .unwrap();
    let replay = recorder.finish();
    let mut decoded = Replay::from_bytes(&replay.to_bytes()).unwrap();

    let mut observed = None;
    let report = decoded
        .play_with(|_, world| {
            if observed.is_none() {
                let sim = world.sim();
                observed = Some((
                    sim.push_passes(),
                    sim.swept(),
                    sim.sweep_passes(),
                    sim.impulses(),
                    sim.max_slides(),
                    sim.contacts_enabled(),
                ));
            }
        })
        .unwrap();
    assert_eq!(observed, Some((3, false, 2, false, 7, true)));
    assert_eq!(report.effects.triggers_added, 1);
    assert_eq!(report.final_digest, digest_world(&world));
    assert!(decoded.to_bytes() == replay.to_bytes());
}
