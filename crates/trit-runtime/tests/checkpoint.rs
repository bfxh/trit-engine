use std::path::PathBuf;

use trit_input::InputFrame;
use trit_kernel::prelude::*;
use trit_latency::PresentPolicy;
use trit_runtime::{
    CameraFollow, CheckpointError, GameState, LevelPack, Runtime, RuntimeCheckpoint, RuntimeEvent,
    TimerId, World,
};
use trit_view_adapter::{
    CameraDrive, CameraDriveState, HashBackend, InputEvent, InputKind, PointerSample,
};
use trit_world::Aabb;

const STEP: u64 = 10_000_000;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn runtime() -> Runtime {
    let mut graph = FrameGraph::new();
    let root = graph.add_root("Universe", FrameKind::Universe).unwrap();
    Runtime::new(graph, WorldPos::new(root, Vec3Mm::ZERO), 0.2, 89.0)
        .with_fixed_step_ns(STEP)
        .with_state(GameState::Headless)
}

fn world() -> World {
    let mut world = World::new(1_000);
    world.spawn(1, Aabb::new([-100; 3], [100; 3]), [1_000, 0, 0], 1);
    world
}

fn advance(runtime: &mut Runtime, dt: u64) {
    runtime
        .frame_with_dt(&mut HashBackend::default(), &[], CLEAR, dt, |_, _| {})
        .unwrap();
}

fn decoded(runtime: &Runtime) -> RuntimeCheckpoint {
    RuntimeCheckpoint::from_text(&runtime.checkpoint().to_text()).unwrap()
}

fn replace_field(text: &str, name: &str, value: &str) -> String {
    let (header, worlds) = text.split_once("\nworlds\n").unwrap();
    let prefix = format!("{name} ");
    let changed = header
        .lines()
        .map(|line| {
            if line.starts_with(&prefix) {
                format!("{name} {value}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{changed}\nworlds\n{worlds}")
}

#[test]
fn empty_session_round_trip_keeps_frame_tick_camera_and_settings() {
    let mut source = runtime()
        .with_smoothing(0.5)
        .with_max_steps(3)
        .with_interpolation(0.75)
        .with_position_interpolation(false)
        .with_camera_extrapolation(true)
        .with_policy(PresentPolicy {
            queue_depth: 2,
            vsync: true,
            late_latch: false,
        });
    let mut backend = HashBackend::default().with_pointer(PointerSample::new(999_999, 30.0, -10.0));
    for _ in 0..4 {
        source
            .advance_with_dt(&mut backend, STEP, |camera, _| camera.local_mm.x += 123)
            .expect("advance");
    }
    let text = source.checkpoint().to_text();
    let checkpoint = RuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(checkpoint.to_text(), text);
    let mut restored = runtime().with_rendering(true);
    restored.restore_checkpoint(checkpoint).unwrap();
    assert_eq!(restored.checkpoint().to_text(), text);
    assert_eq!(restored.camera(), source.camera());
    assert_eq!(restored.drive().snapshot(), source.drive().snapshot());
    assert_eq!(restored.tick_count(), 4);
    assert_eq!(restored.skipped_frames(), 4);
    assert_eq!(restored.scene_count(), 0);
    assert_eq!(restored.state(), GameState::Headless);
    assert!(!restored.render_enabled());
    assert_eq!(restored.policy(), source.policy());
    let old_pose = restored.drive().pose();
    let mut new_device = HashBackend::default().with_pointer(PointerSample::new(1, 1.0, 0.0));
    let next = restored
        .advance_with_dt(&mut new_device, STEP, |_, _| {})
        .expect("advance");
    assert_eq!(next.frame_id, 4);
    assert_eq!(next.tick, Tick(4));
    assert_ne!(
        next.pose.yaw_deg, old_pose.yaw_deg,
        "old device timestamps are not replayed"
    );
}

#[test]
fn variable_step_session_and_rendered_frame_counts_round_trip() {
    let mut graph = FrameGraph::new();
    let root = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let mut source = Runtime::new(graph, WorldPos::new(root, Vec3Mm::ZERO), 0.2, 89.0);
    for _ in 0..3 {
        source
            .frame_with_dt(&mut HashBackend::default(), &[], CLEAR, STEP / 2, |_, _| {})
            .unwrap()
            .unwrap();
    }
    let checkpoint = decoded(&source);
    let mut restored = runtime();
    restored.restore_checkpoint(checkpoint).unwrap();
    assert_eq!(restored.step_ns(), None);
    assert_eq!(restored.tick_count(), 3);
    assert_eq!(restored.rendered_frames(), 3);
    assert!(restored.render_enabled());
    assert!(
        restored.traces().is_empty(),
        "latency history is not session state"
    );
    restored
        .frame_with_dt(&mut HashBackend::default(), &[], CLEAR, 1, |_, _| {})
        .unwrap()
        .unwrap();
    assert_eq!(restored.tick_count(), 4);
    assert_eq!(restored.rendered_frames(), 4);
}

#[test]
fn multiple_scenes_keep_stable_ids_active_views_and_world_ticks() {
    let mut source = runtime();
    let mut pre_ticked = world();
    pre_ticked.tick(STEP);
    pre_ticked.tick(STEP);
    let a = source.attach_scene(pre_ticked);
    let removed = source.attach_scene(world());
    let c = source.attach_scene(world());
    source.remove_scene(removed).unwrap();
    let mut backend = HashBackend::default();
    source
        .frame_owned_dt(&mut backend, CLEAR, 1, STEP, |camera, _| {
            camera.local_mm.x = 111
        })
        .unwrap();
    let camera_a = source.camera();
    assert!(source.set_active_scene(c));
    source
        .frame_owned_dt(&mut backend, CLEAR, 1, STEP + STEP / 4, |camera, _| {
            camera.local_mm.x = 333
        })
        .unwrap();
    let camera_c = source.camera();
    let text = source.checkpoint().to_text();
    let mut restored = runtime();
    restored
        .restore_checkpoint(RuntimeCheckpoint::from_text(&text).unwrap())
        .unwrap();
    assert_eq!(restored.checkpoint().to_text(), text);
    assert_eq!(restored.scene_ids(), &[a, c]);
    assert_eq!(restored.active_scene(), Some(c));
    assert_eq!(restored.camera(), camera_c);
    assert_eq!(restored.alpha(), 0.25);
    assert_eq!(
        restored.scenes().to_scenes_text(),
        source.scenes().to_scenes_text()
    );
    assert_eq!(
        restored.scene(a).unwrap().ticks(),
        4,
        "world ticks may predate runtime ticks"
    );
    assert_eq!(restored.tick_count(), 2);
    assert!(restored.set_active_scene(a));
    assert_eq!(restored.camera(), camera_a);
    assert!(restored.set_active_scene(c));
    assert_eq!(restored.camera(), camera_c);
    assert!(!restored.set_active_scene(removed));
    let fresh = restored.attach_scene(world());
    assert_eq!(fresh.get(), c.get() + 1);
    restored.remove_scene(fresh).unwrap();
    source.advance_owned_dt(&mut backend, STEP * 3 / 4).unwrap();
    restored
        .advance_owned_dt(&mut backend, STEP * 3 / 4)
        .unwrap();
    assert_eq!(
        restored.scenes().to_scenes_text(),
        source.scenes().to_scenes_text()
    );
    assert_eq!(restored.tick_count(), source.tick_count());
    assert_eq!(restored.alpha(), 0.0);
}

fn timer_events(runtime: &mut Runtime) -> Vec<(TimerId, Tick)> {
    runtime
        .drain_events()
        .filter_map(|event| {
            if let RuntimeEvent::TimerFired { id, tick } = event {
                Some((id, tick))
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn timers_keep_remaining_ticks_cancelled_handle_watermark_and_repeat_restore() {
    let mut source = runtime();
    let once = source.schedule_timer(3, None).unwrap();
    let repeating = source.schedule_timer(3, Some(2)).unwrap();
    let cancelled = source.schedule_timer(10, None).unwrap();
    assert!(source.cancel_timer(cancelled));
    advance(&mut source, STEP);
    let checkpoint = decoded(&source);
    let mut restored = runtime();
    for _ in 0..2 {
        restored.restore_checkpoint(checkpoint.clone()).unwrap();
        assert_eq!(restored.timer_count(), 2);
        assert!(restored.timer_pending(once));
        assert!(restored.timer_pending(repeating));
        assert!(!restored.timer_pending(cancelled));
        assert!(timer_events(&mut restored).is_empty());
        let fresh = restored.schedule_timer(10, None).unwrap();
        assert!(fresh.get() > cancelled.get());
        assert!(restored.cancel_timer(fresh));
        advance(&mut restored, STEP);
        assert!(timer_events(&mut restored).is_empty());
        advance(&mut restored, STEP);
        assert_eq!(
            timer_events(&mut restored),
            vec![(once, Tick(2)), (repeating, Tick(2))]
        );
        assert!(!restored.timer_pending(once));
        advance(&mut restored, STEP * 2);
        assert_eq!(timer_events(&mut restored), vec![(repeating, Tick(4))]);
    }
}

#[test]
fn pause_restores_without_ticks_and_resume_uses_a_fresh_frame_clock() {
    let mut source = runtime();
    source.set_state(GameState::Running).unwrap();
    let timer = source.schedule_timer(2, None).unwrap();
    advance(&mut source, STEP);
    source.set_state(GameState::Paused).unwrap();
    advance(&mut source, STEP * 100);
    let text = source.checkpoint().to_text();
    let mut restored = runtime();
    restored
        .restore_checkpoint(RuntimeCheckpoint::from_text(&text).unwrap())
        .unwrap();
    assert_eq!(restored.state(), GameState::Paused);
    assert_eq!(restored.tick_count(), 1);
    assert_eq!(restored.checkpoint().to_text(), text);
    advance(&mut restored, STEP * 100);
    assert_eq!(restored.tick_count(), 1);
    assert!(restored.timer_pending(timer));
    assert!(restored.drain_events().next().is_none());
    restored.set_state(GameState::Running).unwrap();
    restored
        .frame_with(&mut HashBackend::default(), &[], CLEAR, |_, _| {})
        .unwrap()
        .unwrap();
    assert_eq!(restored.tick_count(), 2);
    assert_eq!(timer_events(&mut restored), vec![(timer, Tick(1))]);
}

#[test]
fn camera_follow_restores_but_existing_pack_metadata_is_retained() {
    let mut pack = LevelPack::new("destination-assets");
    pack.add_world(world()).unwrap();
    let mut restored = runtime().with_level_pack(pack);
    let pack_before = format!("{:?}", restored.pack_meta());
    let mut source = runtime().with_world(world());
    let scene = source.scene_ids()[0];
    let body = source.scene(scene).unwrap().bodies().next().unwrap().id;
    let follow = CameraFollow {
        scene,
        zone: 1,
        body,
        eye_mm: 1_700,
    };
    source.set_camera_follow(Some(follow));
    source
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .unwrap();
    restored.restore_checkpoint(decoded(&source)).unwrap();
    assert_eq!(restored.camera_follow(), Some(follow));
    assert_eq!(format!("{:?}", restored.pack_meta()), pack_before);
    source
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .unwrap();
    restored
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .unwrap();
    assert_eq!(restored.camera(), source.camera());
}

fn queued_runtime() -> Runtime {
    let mut runtime = runtime().with_world(world());
    runtime.schedule_timer(20, None).unwrap();
    let input = InputFrame {
        held: vec![87],
        events: vec![InputEvent {
            frame_id: 7,
            kind: InputKind::Key,
            hit: None,
            text: Some("pending".into()),
        }],
        ..InputFrame::none()
    };
    runtime
        .frame_with_input_dt(
            &mut HashBackend::default(),
            input,
            &[],
            CLEAR,
            STEP / 4,
            |_, _| panic!("no step expected"),
        )
        .unwrap();
    assert_eq!(runtime.pending_events(), 1);
    assert_eq!(runtime.held_keys(), &[87]);
    runtime
}

#[test]
fn successful_restore_clears_short_lived_input_events_and_latency() {
    let mut restored = queued_runtime();
    restored.restore_checkpoint(decoded(&runtime())).unwrap();
    assert_eq!(restored.pending_events(), 0);
    assert!(restored.held_keys().is_empty());
    assert_eq!(restored.timer_count(), 0);
    assert!(restored.traces().is_empty());
    assert!(restored.drain_events().next().is_none());
    assert_eq!(restored.dropped_events(), 0);
    assert_eq!(restored.dropped_steps(), 0);
    assert_eq!(restored.dropped_notifications(), 0);
    advance(&mut restored, STEP);
}

#[test]
fn invalid_versions_duplicate_missing_overflow_and_nonfinite_fields_are_rejected() {
    let mut source = runtime();
    source.attach_scene(world());
    source.attach_scene(world());
    source.schedule_timer(3, Some(2)).unwrap();
    let text = source.checkpoint().to_text();
    let bad = vec![
        text.replacen("TRIT_RUNTIME_CHECKPOINT 2", "TRIT_RUNTIME_CHECKPOINT 99", 1),
        text.replacen("next_tick 0", "next_tick 0\nnext_tick 0", 1),
        text.replacen("max_steps 8\n", "", 1),
        replace_field(&text, "next_tick", "18446744073709551616"),
        replace_field(&text, "max_steps", "4294967296"),
        replace_field(&text, "max_steps", "0"),
        replace_field(&text, "active_scene", "2"),
        replace_field(&text, "next_scene_id", "2"),
        replace_field(&text, "next_scene_id", "0"),
        replace_field(&text, "scene_count", "1"),
        text.replacen("scene 2 ", "scene 1 ", 1),
        text.replacen("scene 1 ", "scene 0 ", 1),
        replace_field(&text, "timer_clock", "1 1"),
        replace_field(&text, "timer", "0 3 2"),
        replace_field(&text, "timer", "2 3 2"),
        replace_field(&text, "timer", "1 0 2"),
        replace_field(&text, "timer", "1 3 0"),
        text.replacen(
            "timer_count 1\ntimer 1 3 2",
            "timer_count 2\ntimer 1 3 2\ntimer 1 3 2",
            1,
        ),
        replace_field(&text, "interpolation_alpha", "NaN"),
        replace_field(&text, "interpolation_alpha", "1.1"),
        replace_field(&text, "drive_yaw", "inf 0"),
        replace_field(&text, "drive_yaw", "0 180"),
        replace_field(&text, "drive_pitch", "90 0"),
        replace_field(&text, "drive_sensitivity", "NaN"),
        replace_field(&text, "drive_max_pitch", "90"),
        replace_field(&text, "drive_tau_ns", "0"),
        replace_field(&text, "drive_tau_ns", "-1"),
        replace_field(&text, "drive_tau_ns", "inf"),
        replace_field(&text, "step_ns", "0"),
        replace_field(&text, "accumulator_ns", &STEP.to_string()),
        replace_field(&text, "step_ns", "none").replacen("accumulator_ns 0", "accumulator_ns 1", 1),
        replace_field(&text, "render_enabled", "1"),
        replace_field(&text, "policy", "0 false true"),
        replace_field(&text, "camera", "1 9223372036854775808 0 0"),
        format!("{text}unexpected\n"),
    ];
    let destination = queued_runtime();
    let before = format!("{destination:?}");
    for (index, bad) in bad.iter().enumerate() {
        assert!(
            RuntimeCheckpoint::from_text(bad).is_err(),
            "bad case {index} was accepted: {bad}"
        );
        assert_eq!(format!("{destination:?}"), before);
    }
    let crlf = text.replace('\n', "\r\n");
    assert!(RuntimeCheckpoint::from_text(&crlf).is_ok());
}

#[test]
fn absent_camera_or_inactive_view_frame_refuses_restore_without_any_mutation() {
    let source = runtime();
    let mut destination = queued_runtime();
    let before = format!("{destination:?}");
    let absent_camera = replace_field(&source.checkpoint().to_text(), "camera", "999 0 0 0");
    let checkpoint = RuntimeCheckpoint::from_text(&absent_camera).unwrap();
    assert!(matches!(
        destination.restore_checkpoint(checkpoint),
        Err(CheckpointError::MissingFrame(FrameId(999)))
    ));
    assert_eq!(format!("{destination:?}"), before);
    let mut source = runtime();
    source.attach_scene(world());
    source.attach_scene(world());
    let text = source.checkpoint().to_text();
    let absent_view = text.replacen("scene 2 1 0 0 0", "scene 2 999 0 0 0", 1);
    assert_ne!(absent_view, text);
    let checkpoint = RuntimeCheckpoint::from_text(&absent_view).unwrap();
    assert!(matches!(
        destination.restore_checkpoint(checkpoint),
        Err(CheckpointError::MissingFrame(FrameId(999)))
    ));
    assert_eq!(format!("{destination:?}"), before);
}

#[test]
fn shutdown_cannot_be_resurrected_or_even_restored_to_shutdown() {
    let running = decoded(&runtime());
    let mut destination = queued_runtime();
    destination.set_state(GameState::Shutdown).unwrap();
    let shutdown = decoded(&destination);
    let before = format!("{destination:?}");
    for checkpoint in [running, shutdown] {
        assert!(matches!(
            destination.restore_checkpoint(checkpoint),
            Err(CheckpointError::Shutdown)
        ));
        assert_eq!(format!("{destination:?}"), before);
    }
    let mut alive = runtime();
    alive.restore_checkpoint(decoded(&destination)).unwrap();
    assert_eq!(alive.state(), GameState::Shutdown);
    assert!(alive
        .frame_with_dt(&mut HashBackend::default(), &[], CLEAR, STEP, |_, _| {})
        .is_err());
}

#[test]
fn camera_drive_state_is_named_bit_exact_and_has_no_old_device_axis() {
    let mut drive = CameraDrive::new(0.123_456_79, 89.9).with_smoothing(0.67);
    drive.apply(PointerSample::new(999_999, 17.25, -8.5));
    let mut state = drive.snapshot();
    state.pitch_deg = -0.0;
    let mut restored = CameraDrive::from_state(state).unwrap();
    let snapshot = restored.snapshot();
    assert_eq!(snapshot, state);
    assert_eq!(snapshot.pitch_deg.to_bits(), state.pitch_deg.to_bits());
    assert_eq!(snapshot.yaw_deg.to_bits(), state.yaw_deg.to_bits());
    assert_eq!(
        snapshot.smoothing_tau_ns.unwrap().to_bits(),
        state.smoothing_tau_ns.unwrap().to_bits()
    );
    assert!(restored.apply(PointerSample::new(1, 1.0, 0.0)));
    for bad in [
        CameraDriveState {
            yaw_deg: f32::NAN,
            ..state
        },
        CameraDriveState {
            yaw_target_deg: 180.0,
            ..state
        },
        CameraDriveState {
            pitch_deg: 90.0,
            ..state
        },
        CameraDriveState {
            pitch_target_deg: -90.0,
            ..state
        },
        CameraDriveState {
            max_pitch_deg: -1.0,
            ..state
        },
        CameraDriveState {
            sensitivity_deg_per_px: f32::INFINITY,
            ..state
        },
        CameraDriveState {
            smoothing_tau_ns: Some(0.0),
            ..state
        },
        CameraDriveState {
            smoothing_tau_ns: Some(f64::NAN),
            ..state
        },
    ] {
        assert!(CameraDrive::from_state(bad).is_none());
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("trit-checkpoint-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn checkpoint_preserves_sleeping_bodies_and_static_friction() {
    let mut world = World::new(1_000);
    let wall = world.add_static(1, Aabb::new([-500, -100, -500], [500, 0, 500]));
    assert!(world.set_static_friction(1, wall, 250));
    let body = world.spawn(1, Aabb::new([-100; 3], [100; 3]), [0; 3], 1);
    world.set_sleeping_enabled(true);
    assert!(world.sleep_body(1, body));

    let source = runtime().with_world(world);
    let checkpoint = decoded(&source);
    let text = checkpoint.to_text();
    assert!(text.contains("sleep_enabled 1\n"), "{text}");
    assert!(text.contains(&format!("asleep 1 {body}\n")), "{text}");
    assert!(text.contains("grip:1000 friction:250"), "{text}");

    let mut restored = runtime();
    restored.restore_checkpoint(checkpoint).unwrap();
    assert_eq!(restored.checkpoint().to_text(), text);
    let restored_world = restored.world().expect("restored world");
    assert!(restored_world.sleep_enabled());
    assert!(restored_world.is_sleeping(1, body));
    assert_eq!(restored_world.static_friction(wall), Some(250));
}

#[test]
fn file_round_trip_and_failed_commit_never_truncate_an_existing_destination() {
    let dir = TempDir::new();
    let path = dir.0.join("session 存档.txt");
    let mut source = runtime().with_world(world());
    source
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .unwrap();
    let checkpoint = source.checkpoint();
    checkpoint.save(&path).unwrap();
    let loaded = RuntimeCheckpoint::load(&path).unwrap();
    assert_eq!(loaded.to_text(), checkpoint.to_text());
    let mut restored = runtime();
    restored.restore_checkpoint(loaded).unwrap();
    assert_eq!(restored.checkpoint().to_text(), checkpoint.to_text());
    let original = std::fs::read(&path).unwrap();
    source
        .advance_owned_dt(&mut HashBackend::default(), STEP)
        .unwrap();
    match source.checkpoint().save(&path) {
        Ok(()) => assert_eq!(
            RuntimeCheckpoint::load(&path).unwrap().to_text(),
            source.checkpoint().to_text()
        ),
        Err(CheckpointError::Io(_)) => assert_eq!(std::fs::read(&path).unwrap(), original),
        Err(error) => panic!("unexpected save failure: {error}"),
    }
    let blocked = dir.0.join("existing-directory");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(blocked.join("keep.txt"), b"do not remove").unwrap();
    assert!(checkpoint.save(&blocked).is_err());
    assert_eq!(
        std::fs::read(blocked.join("keep.txt")).unwrap(),
        b"do not remove"
    );
    assert_eq!(
        std::fs::read_dir(&dir.0).unwrap().count(),
        2,
        "stages are cleaned after failed commits"
    );
    assert!(RuntimeCheckpoint::load(dir.0.join("missing.txt")).is_err());
    assert!(checkpoint
        .save(dir.0.join("missing-parent").join("session.txt"))
        .is_err());
}

#[cfg(windows)]
#[test]
fn windows_locked_destination_is_unchanged_after_rename_failure() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new();
    let path = dir.0.join("locked.txt");
    std::fs::write(&path, b"previous checkpoint").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert!(matches!(
        runtime().checkpoint().save(&path),
        Err(CheckpointError::Io(_))
    ));
    drop(lock);
    assert_eq!(std::fs::read(&path).unwrap(), b"previous checkpoint");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}
