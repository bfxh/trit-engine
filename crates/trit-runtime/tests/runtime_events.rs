use trit_kernel::prelude::*;
use trit_runtime::{GameState, Runtime, RuntimeEvent, TimerError, World, MAX_RUNTIME_EVENTS};
use trit_view_adapter::{HashBackend, InputEvent, InputKind};

const STEP: u64 = 10_000_000;

fn runtime() -> Runtime {
    let mut graph = FrameGraph::new();
    let root = graph.add_root("Universe", FrameKind::Universe).unwrap();
    Runtime::new(graph, WorldPos::new(root, Vec3Mm::ZERO), 0.02, 89.0)
        .with_fixed_step_ns(STEP)
        .with_state(GameState::Headless)
}

fn advance(rt: &mut Runtime, backend: &mut HashBackend, dt: u64) {
    rt.frame_with_dt(backend, &[], [0.0; 4], dt, |_, _| {})
        .unwrap();
}

#[test]
fn timers_follow_steps_not_frames_and_repeat_without_drift() {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let id = rt.schedule_timer(2, Some(2)).unwrap();
    advance(&mut rt, &mut backend, STEP / 2);
    assert_eq!(rt.drain_events().count(), 0);
    advance(&mut rt, &mut backend, STEP / 2);
    assert_eq!(rt.drain_events().count(), 0);
    advance(&mut rt, &mut backend, STEP * 3);
    assert_eq!(
        rt.drain_events().collect::<Vec<_>>(),
        vec![
            RuntimeEvent::TimerFired { id, tick: Tick(1) },
            RuntimeEvent::TimerFired { id, tick: Tick(3) },
        ]
    );
    assert!(rt.cancel_timer(id));
    assert!(!rt.cancel_timer(id));
    advance(&mut rt, &mut backend, STEP * 2);
    assert_eq!(rt.drain_events().count(), 0);
    assert_eq!(rt.timer_count(), 0);
}

#[test]
fn timer_delay_zero_fires_on_next_step_and_invalid_interval_is_rejected() {
    let mut rt = runtime();
    let id = rt.schedule_timer(0, None).unwrap();
    assert_eq!(rt.schedule_timer(1, Some(0)), Err(TimerError::ZeroInterval));
    assert!(rt.timer_pending(id));
    advance(&mut rt, &mut HashBackend::default(), STEP);
    assert_eq!(
        rt.drain_events().collect::<Vec<_>>(),
        vec![RuntimeEvent::TimerFired { id, tick: Tick(0) }]
    );
    assert!(!rt.timer_pending(id));
}

#[test]
fn timers_freeze_during_pause_and_do_not_count_discarded_backlog() {
    let mut rt = runtime().with_max_steps(2);
    let mut backend = HashBackend::default();
    rt.set_state(GameState::Running).unwrap();
    let id = rt.schedule_timer(3, None).unwrap();
    rt.set_state(GameState::Paused).unwrap();
    rt.drain_events().for_each(drop);
    advance(&mut rt, &mut backend, STEP * 100);
    assert_eq!(rt.tick_count(), 0);
    assert!(rt.timer_pending(id));
    assert_eq!(rt.drain_events().count(), 0);
    rt.set_state(GameState::Running).unwrap();
    rt.set_state(GameState::Headless).unwrap();
    rt.drain_events().for_each(drop);
    advance(&mut rt, &mut backend, STEP * 10);
    assert_eq!(rt.tick_count(), 2);
    assert!(rt.timer_pending(id));
    advance(&mut rt, &mut backend, STEP);
    assert_eq!(
        rt.drain_events().collect::<Vec<_>>(),
        vec![RuntimeEvent::TimerFired { id, tick: Tick(2) }]
    );
}

#[test]
fn scene_lifecycle_events_keep_stable_handles_and_active_scene_changes() {
    let mut rt = runtime();
    let a = rt.attach_scene(World::new(1000));
    let b = rt.attach_scene(World::new(1000));
    assert!(rt.set_active_scene(b));
    assert!(rt.set_active_scene(b));
    assert!(rt.remove_scene(a).is_some());
    assert_eq!(rt.active_scene(), Some(b));
    assert!(rt.remove_scene(b).is_some());
    assert!(rt.remove_scene(b).is_none());
    assert!(!rt.set_active_scene(a));
    assert_eq!(
        rt.drain_events().collect::<Vec<_>>(),
        vec![
            RuntimeEvent::SceneAttached(a),
            RuntimeEvent::ActiveSceneChanged {
                previous: None,
                current: Some(a)
            },
            RuntimeEvent::SceneAttached(b),
            RuntimeEvent::ActiveSceneChanged {
                previous: Some(a),
                current: Some(b)
            },
            RuntimeEvent::SceneRemoved(a),
            RuntimeEvent::SceneRemoved(b),
            RuntimeEvent::ActiveSceneChanged {
                previous: Some(b),
                current: None
            },
        ]
    );
    let c = rt.attach_scene(World::new(1000));
    assert!(c.get() > b.get());
}

#[test]
fn illegal_state_transitions_emit_nothing_and_do_not_change_state() {
    let mut rt = runtime();
    assert!(rt.set_state(GameState::Paused).is_err());
    assert_eq!(rt.state(), GameState::Headless);
    assert_eq!(rt.drain_events().count(), 0);
    rt.set_state(GameState::Running).unwrap();
    assert_eq!(
        rt.drain_events().collect::<Vec<_>>(),
        vec![RuntimeEvent::StateChanged {
            from: GameState::Headless,
            to: GameState::Running
        },]
    );
}

#[test]
fn notification_queue_is_bounded_and_discloses_every_lost_event() {
    let mut rt = runtime();
    let id = rt.schedule_timer(1, Some(1)).unwrap();
    let mut backend = HashBackend::default();
    for _ in 0..MAX_RUNTIME_EVENTS + 7 {
        advance(&mut rt, &mut backend, STEP);
    }
    assert_eq!(rt.dropped_notifications(), 7);
    let events = rt.drain_events().collect::<Vec<_>>();
    assert_eq!(events.len(), MAX_RUNTIME_EVENTS);
    assert_eq!(events[0], RuntimeEvent::TimerFired { id, tick: Tick(7) });
    assert_eq!(rt.drain_events().count(), 0);
}

#[test]
fn pausing_discards_pending_events_held_keys_and_partial_step_time() {
    let mut rt = runtime();
    rt.set_state(GameState::Running).unwrap();
    let mut backend = HashBackend::default();
    let mut frame = trit_input::InputFrame::held([87]);
    frame.events.push(InputEvent {
        frame_id: 0,
        kind: InputKind::Key,
        hit: None,
        text: None,
    });
    rt.frame_with_input_dt(&mut backend, frame, &[], [0.0; 4], STEP / 2, |_, _| {
        panic!("no step")
    })
    .unwrap();
    assert_eq!(rt.held_keys(), &[87]);
    rt.set_state(GameState::Paused).unwrap();
    assert!(rt.held_keys().is_empty());
    rt.set_state(GameState::Running).unwrap();
    rt.set_state(GameState::Headless).unwrap();
    advance(&mut rt, &mut backend, STEP / 2);
    assert_eq!(rt.tick_count(), 0, "pre-pause partial time is not replayed");
    rt.frame_with_dt(&mut backend, &[], [0.0; 4], STEP / 2, |_, step| {
        assert!(step.events.is_empty());
        assert!(step.held.is_empty());
    })
    .unwrap();
    assert_eq!(rt.tick_count(), 1);
}

#[test]
fn supplied_keys_are_normalised_and_do_not_leak_into_backend_input() {
    let mut rt = runtime();
    let mut backend = HashBackend::default();
    let frame = trit_input::InputFrame {
        held: vec![87, 65, 87],
        ..Default::default()
    };
    rt.frame_with_input_dt(&mut backend, frame, &[], [0.0; 4], STEP, |_, step| {
        assert_eq!(step.held, &[65, 87]);
    })
    .unwrap();
    rt.frame_with_dt(&mut backend, &[], [0.0; 4], STEP, |_, step| {
        assert!(step.held.is_empty())
    })
    .unwrap();
    rt.reset_input();
    assert!(rt.held_keys().is_empty());
}
