use std::collections::BTreeMap;

use trit_anim::{
    AdvanceReport, AnimError, AnimEventBinding, AnimationClip, AnimationEvent,
    AnimationEventRouter, AnimationPlayer, AnimationStateMachine, Interpolation, Keyframe,
    KeyframeValue, LoopMode, Marker, PlayOptions, StateSelector, Track, TrackProperty, TrackTarget,
    TransitionCondition, TransitionLogic, MAX_EVENT_BINDINGS, MAX_ROUTED_EVENTS,
};
use trit_scene::{ComponentValue, EntityId, Q16_ONE};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn fired(clip: &str, name: &str) -> trit_anim::FiredMarker {
    trit_anim::FiredMarker {
        clip: clip.to_owned(),
        name: name.to_owned(),
        time_ns: 0,
    }
}

fn any(marker: &str, event: &str, payload: ComponentValue) -> AnimEventBinding {
    AnimEventBinding::any_clip(marker, event, payload)
}

fn for_clip(clip: &str, marker: &str, event: &str, payload: ComponentValue) -> AnimEventBinding {
    AnimEventBinding::for_clip(clip, marker, event, payload)
}

fn event_names(events: &[AnimationEvent]) -> Vec<&str> {
    events.iter().map(|event| event.event.as_str()).collect()
}

fn clip(name: &str, duration_ns: u64, markers: Vec<Marker>) -> AnimationClip {
    AnimationClip::new(
        name,
        duration_ns,
        vec![Track::new(
            TrackTarget::new(id(1), TrackProperty::Translation),
            vec![Keyframe::new(
                0,
                KeyframeValue::Vec3i([1, 0, 0]),
                Interpolation::Step,
            )],
        )],
        markers,
    )
    .unwrap()
}

#[test]
fn bind_validation_ids_and_queries() {
    let mut router = AnimationEventRouter::new();
    assert_eq!(router, AnimationEventRouter::default());
    assert!(router.is_empty());
    assert_eq!(router.len(), 0);
    assert!(router.bindings().is_empty());
    assert_eq!(router.route("walk", &[]).unwrap(), Vec::new());

    let first = router
        .bind(any("step", "footstep", ComponentValue::Int(1)))
        .unwrap();
    let second = router
        .bind(for_clip(
            "walk",
            "step",
            "walk_step",
            ComponentValue::Bool(true),
        ))
        .unwrap();
    let third = router
        .bind(any("land", "landed", ComponentValue::Null))
        .unwrap();
    assert_eq!(first.raw(), 0);
    assert_eq!(second.raw(), 1);
    assert_eq!(third.raw(), 2);
    assert_eq!(format!("{first}"), "binding-0");
    assert_eq!(router.len(), 3);
    assert!(!router.is_empty());
    assert_eq!(router.binding(first).unwrap().event, "footstep");
    assert_eq!(
        router.binding(second).unwrap().clip.as_deref(),
        Some("walk")
    );
    assert_eq!(router.binding(third).unwrap().marker, "land");
    let listed = router.bindings();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0].0, first);
    assert_eq!(listed[0].1.event, "footstep");
    assert_eq!(listed[1].0, second);
    assert_eq!(listed[2].0, third);

    // Unbind and rebind: identifiers are not reused and new bindings go last.
    assert!(router.unbind(second));
    assert!(!router.unbind(second));
    assert_eq!(router.len(), 2);
    assert!(router.binding(second).is_none());
    let fourth = router
        .bind(any("jump", "jumped", ComponentValue::Int(4)))
        .unwrap();
    assert_eq!(fourth.raw(), 3);
    let ids: Vec<u64> = router.bindings().iter().map(|(id, _)| id.raw()).collect();
    assert_eq!(ids, vec![0, 2, 3]);

    // Helper constructors and validate().
    let valid = AnimEventBinding::any_clip("m", "e", ComponentValue::Null);
    assert_eq!(valid.clip, None);
    assert_eq!(valid.marker, "m");
    assert_eq!(valid.event, "e");
    assert_eq!(valid.payload, ComponentValue::Null);
    assert_eq!(valid.validate(), Ok(()));
    let valid_clip = AnimEventBinding::for_clip("walk", "m", "e", ComponentValue::Null);
    assert_eq!(valid_clip.clip.as_deref(), Some("walk"));
    assert_eq!(valid_clip.validate(), Ok(()));

    // Invalid bindings are rejected without consuming an id or a slot.
    let before_len = router.len();
    let long = "x".repeat(65);
    let cases: Vec<(AnimEventBinding, &str)> = vec![
        (any("", "e", ComponentValue::Null), "marker"),
        (any(&long, "e", ComponentValue::Null), "marker"),
        (any("bad\nmarker", "e", ComponentValue::Null), "marker"),
        (any("m", "", ComponentValue::Null), "event"),
        (any("m", "Bad", ComponentValue::Null), "event"),
        (any("m", "has space", ComponentValue::Null), "event"),
        (any("m", "bad/slash", ComponentValue::Null), "event"),
        (any("m", &long, ComponentValue::Null), "event"),
        (for_clip("", "m", "e", ComponentValue::Null), "clip"),
        (for_clip(&long, "m", "e", ComponentValue::Null), "clip"),
        (
            for_clip("bad\nclip", "m", "e", ComponentValue::Null),
            "clip",
        ),
    ];
    for (binding, label) in cases {
        match router.bind(binding.clone()) {
            Err(AnimError::InvalidName { what, .. }) => {
                let expected = match label {
                    "marker" => "marker name",
                    "event" => "event name",
                    _ => "clip name",
                };
                assert_eq!(what, expected, "case {label}");
            }
            other => panic!("expected InvalidName for {label}, got {other:?}"),
        }
        assert!(matches!(
            binding.validate(),
            Err(AnimError::InvalidName { .. })
        ));
    }
    // Invalid payloads are rejected with InvalidBinding.
    for payload in [
        ComponentValue::Float(f64::NAN),
        ComponentValue::Float(f64::INFINITY),
        ComponentValue::Float(f64::NEG_INFINITY),
        ComponentValue::Text("x".repeat(4097)),
        ComponentValue::List(vec![ComponentValue::Null; 1025]),
    ] {
        let binding = any("m", "e", payload);
        assert!(matches!(
            router.bind(binding.clone()),
            Err(AnimError::InvalidBinding(_))
        ));
        assert!(matches!(
            binding.validate(),
            Err(AnimError::InvalidBinding(_))
        ));
    }
    assert_eq!(router.len(), before_len);
    // The next valid binding still gets the next sequential id.
    let next = router
        .bind(any("ok", "ok_event", ComponentValue::Int(9)))
        .unwrap();
    assert_eq!(next.raw(), 4);
}

#[test]
fn route_matches_clip_filter_wildcard_and_markers() {
    let mut router = AnimationEventRouter::new();
    router
        .bind(for_clip(
            "walk",
            "step",
            "walk_step",
            ComponentValue::Int(1),
        ))
        .unwrap();
    router
        .bind(any(
            "step",
            "any_step",
            ComponentValue::Text("x".to_owned()),
        ))
        .unwrap();
    router
        .bind(for_clip(
            "run",
            "step",
            "run_step",
            ComponentValue::Bool(true),
        ))
        .unwrap();
    router
        .bind(any("land", "landed", ComponentValue::Null))
        .unwrap();

    // walk: matching clip binding + wildcard, in registration order.
    let events = router.route("walk", &[fired("walk", "step")]).unwrap();
    assert_eq!(event_names(&events), vec!["walk_step", "any_step"]);
    assert_eq!(events[0].clip, "walk");
    assert_eq!(events[0].marker, "step");
    assert_eq!(events[0].payload, ComponentValue::Int(1));
    assert_eq!(events[1].payload, ComponentValue::Text("x".to_owned()));

    // run: wildcard first (registered earlier), then the run-specific binding.
    let events = router.route("run", &[fired("run", "step")]).unwrap();
    assert_eq!(event_names(&events), vec!["any_step", "run_step"]);
    assert_eq!(events[0].clip, "run");
    assert_eq!(events[1].payload, ComponentValue::Bool(true));

    // Other clips only see the wildcard binding.
    let events = router.route("idle", &[fired("idle", "step")]).unwrap();
    assert_eq!(event_names(&events), vec!["any_step"]);
    assert_eq!(events[0].clip, "idle");

    // Marker names are matched exactly and case-sensitively.
    assert!(router
        .route("walk", &[fired("walk", "Step")])
        .unwrap()
        .is_empty());
    assert!(router
        .route("walk", &[fired("walk", "landing")])
        .unwrap()
        .is_empty());

    // The `clip` argument drives both filtering and the emitted clip; the
    // FiredMarker::clip field is not consulted.
    let events = router.route("idle", &[fired("walk", "land")]).unwrap();
    assert_eq!(event_names(&events), vec!["landed"]);
    assert_eq!(events[0].clip, "idle");
}

#[test]
fn route_order_duplicates_and_multiple_bindings() {
    let mut router = AnimationEventRouter::new();
    router
        .bind(any("hit", "e1", ComponentValue::Int(1)))
        .unwrap();
    router
        .bind(for_clip("walk", "hit", "e2", ComponentValue::Int(2)))
        .unwrap();
    router
        .bind(any("hit", "e3", ComponentValue::Int(3)))
        .unwrap();
    router
        .bind(for_clip("run", "hit", "e4", ComponentValue::Int(4)))
        .unwrap();

    // Within one marker: bindings in registration order.
    let events = router.route("walk", &[fired("walk", "hit")]).unwrap();
    assert_eq!(event_names(&events), vec!["e1", "e2", "e3"]);

    // Repeated markers produce repeated events in marker order.
    let events = router
        .route("walk", &[fired("walk", "hit"), fired("walk", "hit")])
        .unwrap();
    assert_eq!(
        event_names(&events),
        vec!["e1", "e2", "e3", "e1", "e2", "e3"]
    );

    // Duplicate identical bindings each emit their own event.
    let mut router = AnimationEventRouter::new();
    let duplicate = any("ping", "pong", ComponentValue::Int(7));
    router.bind(duplicate.clone()).unwrap();
    router.bind(duplicate).unwrap();
    let events = router.route("any", &[fired("any", "ping")]).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], events[1]);
    assert_eq!(
        events[0],
        AnimationEvent {
            clip: "any".to_owned(),
            marker: "ping".to_owned(),
            event: "pong".to_owned(),
            payload: ComponentValue::Int(7),
        }
    );

    // Across markers: fired-marker order wins over binding order.
    let mut router = AnimationEventRouter::new();
    router
        .bind(any("second_marker", "ev_second", ComponentValue::Null))
        .unwrap();
    router
        .bind(any("first_marker", "ev_first", ComponentValue::Null))
        .unwrap();
    let events = router
        .route(
            "walk",
            &[
                fired("walk", "first_marker"),
                fired("walk", "second_marker"),
            ],
        )
        .unwrap();
    assert_eq!(event_names(&events), vec!["ev_first", "ev_second"]);
    assert_eq!(events[0].marker, "first_marker");
    assert_eq!(events[1].marker, "second_marker");
}

#[test]
fn route_empty_unmatched_and_invalid_clip_names() {
    let mut router = AnimationEventRouter::new();
    assert_eq!(router.route("walk", &[]).unwrap(), Vec::new());
    router
        .bind(any("known", "ev", ComponentValue::Null))
        .unwrap();
    assert!(router.route("walk", &[]).unwrap().is_empty());
    assert!(router
        .route("walk", &[fired("walk", "unknown")])
        .unwrap()
        .is_empty());
    assert!(router
        .route("walk", &[fired("walk", "unknown"), fired("walk", "other")])
        .unwrap()
        .is_empty());

    // The clip argument is validated even when there are no markers.
    for bad in [String::new(), "c".repeat(65), "bad\nclip".to_owned()] {
        assert!(matches!(
            router.route(&bad, &[]),
            Err(AnimError::InvalidName {
                what: "clip name",
                ..
            })
        ));
    }

    // route_advance routes AdvanceReport::fired_markers.
    assert_eq!(
        router
            .route_advance(&AdvanceReport::default(), "walk")
            .unwrap(),
        Vec::new()
    );
    let report = AdvanceReport {
        fired_markers: vec![fired("walk", "known")],
        finished: false,
        transition_finished: false,
    };
    let events = router.route_advance(&report, "walk").unwrap();
    assert_eq!(event_names(&events), vec!["ev"]);
    assert_eq!(events[0].clip, "walk");
}

#[test]
fn binding_and_routed_event_limits() {
    let mut router = AnimationEventRouter::new();
    for index in 0..MAX_EVENT_BINDINGS {
        router
            .bind(any("tick", "tick_event", ComponentValue::Int(index as i64)))
            .unwrap();
    }
    assert_eq!(router.len(), MAX_EVENT_BINDINGS);
    assert_eq!(
        router.bind(any("extra", "extra_event", ComponentValue::Null)),
        Err(AnimError::LimitExceeded {
            what: "event bindings",
            limit: MAX_EVENT_BINDINGS,
            actual: MAX_EVENT_BINDINGS + 1,
        })
    );

    // A single marker matching every binding produces exactly the routed
    // event limit and is still accepted.
    let events = router.route("walk", &[fired("walk", "tick")]).unwrap();
    assert_eq!(events.len(), MAX_ROUTED_EVENTS);
    assert_eq!(events[0].payload, ComponentValue::Int(0));
    assert_eq!(
        events[MAX_ROUTED_EVENTS - 1].payload,
        ComponentValue::Int((MAX_ROUTED_EVENTS - 1) as i64)
    );

    // A second marker would exceed the limit: the call fails atomically.
    let error = router
        .route("walk", &[fired("walk", "tick"), fired("walk", "tick")])
        .unwrap_err();
    assert_eq!(
        error,
        AnimError::LimitExceeded {
            what: "routed events",
            limit: MAX_ROUTED_EVENTS,
            actual: MAX_ROUTED_EVENTS + 1,
        }
    );

    // Unbinding frees a binding slot and the next bind gets a fresh id.
    let first = router.bindings()[0].0;
    assert!(router.unbind(first));
    let rebound = router
        .bind(any("tick", "tick_event", ComponentValue::Int(-1)))
        .unwrap();
    assert_eq!(rebound.raw(), MAX_EVENT_BINDINGS as u64);
    assert_eq!(router.len(), MAX_EVENT_BINDINGS);
    let events = router.route("walk", &[fired("walk", "tick")]).unwrap();
    assert_eq!(events.len(), MAX_ROUTED_EVENTS);
    assert_eq!(events[0].payload, ComponentValue::Int(1));
    assert_eq!(
        events[MAX_ROUTED_EVENTS - 1].payload,
        ComponentValue::Int(-1)
    );
}

#[test]
fn unbind_and_rebind_order_in_router() {
    let mut router = AnimationEventRouter::new();
    let a = router.bind(any("m", "ea", ComponentValue::Null)).unwrap();
    let b = router.bind(any("m", "eb", ComponentValue::Null)).unwrap();
    let c = router.bind(any("m", "ec", ComponentValue::Null)).unwrap();
    assert_eq!(
        event_names(&router.route("x", &[fired("x", "m")]).unwrap()),
        vec!["ea", "eb", "ec"]
    );

    assert!(router.unbind(b));
    assert!(!router.unbind(b));
    let d = router.bind(any("m", "ed", ComponentValue::Null)).unwrap();
    assert_eq!(d.raw(), 3);
    let order: Vec<u64> = router.bindings().iter().map(|(id, _)| id.raw()).collect();
    assert_eq!(order, vec![0, 2, 3]);
    assert_eq!(
        event_names(&router.route("x", &[fired("x", "m")]).unwrap()),
        vec!["ea", "ec", "ed"]
    );

    assert!(router.unbind(a));
    assert!(router.unbind(c));
    let e = router.bind(any("m", "ee", ComponentValue::Null)).unwrap();
    assert_eq!(e.raw(), 4);
    let order: Vec<u64> = router.bindings().iter().map(|(id, _)| id.raw()).collect();
    assert_eq!(order, vec![3, 4]);
    assert_eq!(
        event_names(&router.route("x", &[fired("x", "m")]).unwrap()),
        vec!["ed", "ee"]
    );
    assert_eq!(router.len(), 2);
}

#[test]
fn payloads_all_variants_roundtrip_and_validate() {
    let mut map = BTreeMap::new();
    map.insert("enabled".to_owned(), ComponentValue::Bool(true));
    map.insert("count".to_owned(), ComponentValue::Int(3));
    let payloads: Vec<(&str, ComponentValue)> = vec![
        ("p_null", ComponentValue::Null),
        ("p_bool", ComponentValue::Bool(true)),
        ("p_int", ComponentValue::Int(-42)),
        ("p_float", ComponentValue::Float(1.5)),
        ("p_text", ComponentValue::Text("hello".to_owned())),
        ("p_vec", ComponentValue::Vec3i([1, 2, 3])),
        (
            "p_list",
            ComponentValue::List(vec![
                ComponentValue::Int(1),
                ComponentValue::Text("a".to_owned()),
            ]),
        ),
        ("p_map", ComponentValue::Map(map)),
    ];
    let mut router = AnimationEventRouter::new();
    let mut markers = Vec::new();
    for (marker, payload) in &payloads {
        router.bind(any(marker, "ev", payload.clone())).unwrap();
        let mut marker_info = fired("clips", marker);
        marker_info.time_ns = 250;
        markers.push(marker_info);
    }
    let events = router.route("clips", &markers).unwrap();
    assert_eq!(events.len(), payloads.len());
    for (event, (marker, payload)) in events.iter().zip(payloads.iter()) {
        assert_eq!(event.clip, "clips");
        assert_eq!(event.marker, *marker);
        assert_eq!(event.event, "ev");
        assert_eq!(event.payload, *payload);
    }
    // The router is unchanged by routing; a second identical route matches.
    let again = router.route("clips", &markers).unwrap();
    assert_eq!(events, again);

    // Invalid payloads fail validation on bind and via validate().
    let nested_too_deep = {
        let mut value = ComponentValue::Null;
        for _ in 0..40 {
            value = ComponentValue::List(vec![value]);
        }
        value
    };
    let mut too_many_nodes = Vec::new();
    for _ in 0..8 {
        too_many_nodes.push(ComponentValue::List(vec![ComponentValue::Null; 1024]));
    }
    for payload in [nested_too_deep, ComponentValue::List(too_many_nodes)] {
        let binding = any("m", "e", payload);
        assert!(matches!(
            router.bind(binding),
            Err(AnimError::InvalidBinding(_))
        ));
    }
}

#[test]
fn router_default_clone_and_equality() {
    let mut router = AnimationEventRouter::new();
    assert_eq!(router, AnimationEventRouter::default());
    router.bind(any("m", "e", ComponentValue::Int(1))).unwrap();
    let clone = router.clone();
    assert_eq!(clone, router);
    let mut other = AnimationEventRouter::new();
    other.bind(any("m", "e", ComponentValue::Int(1))).unwrap();
    assert_eq!(other, router);
    other.bind(any("m2", "e2", ComponentValue::Null)).unwrap();
    assert_ne!(other, router);
    // Unbinding returns to a smaller router, not the default.
    let mut emptied = AnimationEventRouter::new();
    let only = emptied.bind(any("m", "e", ComponentValue::Null)).unwrap();
    assert!(emptied.unbind(only));
    assert_eq!(emptied.len(), 0);
    assert!(emptied.is_empty());
    assert_eq!(emptied.bindings(), Vec::new());
}

#[test]
fn route_advance_with_player_markers_integration() {
    let mut player = AnimationPlayer::new();
    player.add_clip(clip(
        "walk",
        1_000,
        vec![
            Marker::new(0, "start"),
            Marker::new(500, "step"),
            Marker::new(1_000, "end"),
        ],
    ));
    player.add_clip(clip("run", 1_000, vec![Marker::new(100, "step")]));

    let mut router = AnimationEventRouter::new();
    router
        .bind(any("step", "footstep.sfx", ComponentValue::Float(1.0)))
        .unwrap();
    router
        .bind(for_clip(
            "walk",
            "step",
            "walk_step",
            ComponentValue::Int(1),
        ))
        .unwrap();
    router
        .bind(any("start", "anim_start", ComponentValue::Bool(true)))
        .unwrap();
    router
        .bind(for_clip("run", "step", "run_step", ComponentValue::Int(2)))
        .unwrap();
    router
        .bind(any("end", "anim_end", ComponentValue::Null))
        .unwrap();

    player
        .play(
            "walk",
            PlayOptions {
                loop_mode: LoopMode::Loop,
                ..PlayOptions::default()
            },
        )
        .unwrap();

    // Markers at time 0 fire on the first advance, even with dt = 0.
    let report = player.advance(0);
    assert_eq!(route_names(&report, "walk", &router), ["anim_start"]);

    // Crossing raw 500 fires "step".
    let report = player.advance(500);
    assert_eq!(
        route_names(&report, "walk", &router),
        ["footstep.sfx", "walk_step"]
    );

    // Crossing raw 1000 hits the time-0 marker of the next cycle ("start")
    // and the end-of-cycle marker ("end"), in clip order.
    let report = player.advance(500);
    assert_eq!(
        route_names(&report, "walk", &router),
        ["anim_start", "anim_end"]
    );
    let events = router.route_advance(&report, "walk").unwrap();
    assert_eq!(events[0].marker, "start");
    assert_eq!(events[1].marker, "end");
    assert!(events.iter().all(|event| event.clip == "walk"));

    // Nothing new on the next tick.
    let report = player.advance(100);
    assert!(report.fired_markers.is_empty());
    assert!(route_names(&report, "walk", &router).is_empty());

    // Switch to "run": the run-specific binding replaces walk_step.
    player
        .play(
            "run",
            PlayOptions {
                loop_mode: LoopMode::Loop,
                ..PlayOptions::default()
            },
        )
        .unwrap();
    let report = player.advance(100);
    assert_eq!(report.fired_markers.len(), 1);
    assert_eq!(
        route_names(&report, "run", &router),
        ["footstep.sfx", "run_step"]
    );
}

fn route_names(report: &AdvanceReport, clip: &str, router: &AnimationEventRouter) -> Vec<String> {
    router
        .route_advance(report, clip)
        .unwrap()
        .into_iter()
        .map(|event| event.event)
        .collect()
}

#[test]
fn route_state_machine_markers_integration() {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(clip("idle", 100, vec![Marker::new(0, "idle_enter")]));
    machine.add_clip(clip(
        "attack",
        100,
        vec![
            Marker::new(0, "swing_start"),
            Marker::new(50, "hit"),
            Marker::new(100, "attack_end"),
        ],
    ));
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("attack", "attack", LoopMode::Once, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            StateSelector::State("idle".to_owned()),
            "attack",
            vec![TransitionCondition::Trigger {
                parameter: "attack".to_owned(),
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine
        .add_transition(
            StateSelector::State("attack".to_owned()),
            "idle",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 1000,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();

    let mut router = AnimationEventRouter::new();
    router
        .bind(any("hit", "combat.hit", ComponentValue::Vec3i([1, 2, 3])))
        .unwrap();
    router
        .bind(any(
            "swing_start",
            "sfx.swing",
            ComponentValue::Text("whoosh".to_owned()),
        ))
        .unwrap();
    router
        .bind(for_clip(
            "idle",
            "idle_enter",
            "anim.idle",
            ComponentValue::Null,
        ))
        .unwrap();
    router
        .bind(any(
            "attack_end",
            "anim.attack_end",
            ComponentValue::Bool(true),
        ))
        .unwrap();

    // Auto-started idle fires its time-0 marker on the first advance.
    let report = machine.advance(0);
    assert_eq!(report.fired_markers.len(), 1);
    let events = router.route("idle", &report.fired_markers).unwrap();
    assert_eq!(event_names(&events), vec!["anim.idle"]);
    assert_eq!(events[0].clip, "idle");
    // fired_markers() exposes the same markers of the most recent advance.
    assert_eq!(machine.fired_markers(), &report.fired_markers);

    // Triggering the attack transition consumes the trigger; the new clip's
    // markers start firing on the next advance.
    machine.trigger("attack").unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("attack"));
    assert!(report.fired_markers.is_empty());
    assert!(router
        .route("attack", &report.fired_markers)
        .unwrap()
        .is_empty());

    let report = machine.advance(0);
    assert_eq!(report.fired_markers.len(), 1);
    let events = router.route("attack", &report.fired_markers).unwrap();
    assert_eq!(event_names(&events), vec!["sfx.swing"]);
    assert_eq!(events[0].payload, ComponentValue::Text("whoosh".to_owned()));

    let report = machine.advance(50);
    let events = router.route("attack", &report.fired_markers).unwrap();
    assert_eq!(event_names(&events), vec!["combat.hit"]);
    assert_eq!(events[0].marker, "hit");
    assert_eq!(events[0].payload, ComponentValue::Vec3i([1, 2, 3]));

    // The tick that finishes the Once clip fires `attack_end` and transitions
    // back to idle; routing the tick's markers with the pre-transition clip
    // yields the attack event.
    let report = machine.advance(50);
    assert_eq!(report.fired_markers.len(), 1);
    assert_eq!(report.fired_markers[0].name, "attack_end");
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("idle"));
    assert_eq!(report.previous_state.as_deref(), Some("attack"));
    // Build an AdvanceReport-shaped call to exercise route_advance with the
    // same markers.
    let advance_report = AdvanceReport {
        fired_markers: report.fired_markers.clone(),
        finished: true,
        transition_finished: false,
    };
    let events = router.route_advance(&advance_report, "attack").unwrap();
    assert_eq!(event_names(&events), vec!["anim.attack_end"]);
    assert_eq!(events[0].payload, ComponentValue::Bool(true));

    // The next advance fires idle's entry marker again.
    let report = machine.advance(0);
    let events = router.route("idle", &report.fired_markers).unwrap();
    assert_eq!(event_names(&events), vec!["anim.idle"]);
    assert!(!machine.is_trigger_set("attack"));
}
