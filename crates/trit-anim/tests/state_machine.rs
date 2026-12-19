use trit_anim::{
    AnimError, AnimationClip, AnimationStateMachine, ApplyReport, Interpolation, Keyframe,
    KeyframeValue, LoopMode, Marker, ParameterValue, StateAdvanceReport, StateDef, StateSelector,
    Track, TrackProperty, TrackTarget, TransitionCondition, TransitionLogic, DEFAULT_SPEED_Q16,
    MAX_CONDITIONS_PER_TRANSITION, MAX_PARAMETERS, MAX_STATES, MAX_TRANSITIONS, MAX_TRIGGERS,
};
use trit_scene::{ComponentValue, EntityId, Scene, SceneError, SceneLimits, Transform, Q16_ONE};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn translation(target: u64, value: i64) -> Track {
    Track::new(
        TrackTarget::new(id(target), TrackProperty::Translation),
        vec![Keyframe::new(
            0,
            KeyframeValue::Vec3i([value, 0, 0]),
            Interpolation::Step,
        )],
    )
}

fn constant_clip(name: &str, duration_ns: u64, x: i64, markers: Vec<Marker>) -> AnimationClip {
    AnimationClip::new(name, duration_ns, vec![translation(1, x)], markers).unwrap()
}

fn tx(machine: &AnimationStateMachine) -> Option<[i64; 3]> {
    machine
        .current_pose()
        .ok()?
        .get(id(1), &TrackProperty::Translation)
        .map(|value| value.as_vec3i().unwrap())
}

fn fired_names(report: &StateAdvanceReport) -> Vec<&str> {
    report
        .fired_markers
        .iter()
        .map(|marker| marker.name.as_str())
        .collect()
}

fn state(name: &str) -> StateSelector {
    StateSelector::State(name.to_owned())
}

fn bool_cond(parameter: &str, expected: bool) -> TransitionCondition {
    TransitionCondition::Bool {
        parameter: parameter.to_owned(),
        expected,
    }
}

fn trigger_cond(parameter: &str) -> TransitionCondition {
    TransitionCondition::Trigger {
        parameter: parameter.to_owned(),
    }
}

/// Two-state machine `a -> b` whose only transition carries `condition`.
fn machine_with_transition(condition: TransitionCondition, fade_ns: u64) -> AnimationStateMachine {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 1_000, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, DEFAULT_SPEED_Q16)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, DEFAULT_SPEED_Q16)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![condition],
            TransitionLogic::All,
            fade_ns,
        )
        .unwrap();
    machine
}

#[test]
fn state_registration_validation_and_auto_start() {
    let mut machine = AnimationStateMachine::new();
    assert_eq!(machine, AnimationStateMachine::default());
    assert_eq!(machine.current_state(), None);
    assert_eq!(machine.previous_state(), None);
    assert_eq!(machine.active_clip(), None);
    assert_eq!(machine.state_time_ns(), None);
    assert_eq!(machine.state_position_ns(), None);
    assert_eq!(machine.player_state(), None);
    assert!(!machine.is_transitioning());
    assert!(machine.fired_markers().is_empty());
    assert_eq!(machine.state_count(), 0);
    assert_eq!(machine.advance(100), StateAdvanceReport::default());
    assert_eq!(machine.advance(u64::MAX), StateAdvanceReport::default());

    let mut scene = Scene::new();
    let entity = scene.spawn();
    let before = scene.to_text();
    assert_eq!(machine.apply(&mut scene).unwrap(), ApplyReport::default());
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.transform(entity).unwrap(), Transform::identity());

    machine.add_clip(constant_clip("idle", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("run", 1_000, 100, Vec::new()));

    assert!(matches!(
        machine.add_state("", "idle", LoopMode::Loop, Q16_ONE),
        Err(AnimError::InvalidName {
            what: "state name",
            ..
        })
    ));
    let long = "s".repeat(65);
    assert!(matches!(
        machine.add_state(&long, "idle", LoopMode::Loop, Q16_ONE),
        Err(AnimError::InvalidName {
            what: "state name",
            ..
        })
    ));
    assert!(matches!(
        machine.add_state("bad\nname", "idle", LoopMode::Loop, Q16_ONE),
        Err(AnimError::InvalidName {
            what: "state name",
            ..
        })
    ));
    assert_eq!(
        machine.add_state("idle", "missing", LoopMode::Loop, Q16_ONE),
        Err(AnimError::UnknownClip("missing".to_owned()))
    );
    for bad in [0, -1, i32::MIN] {
        assert_eq!(
            machine.add_state("idle", "idle", LoopMode::Loop, bad),
            Err(AnimError::InvalidSpeed(bad))
        );
    }
    // Nothing was registered by the rejected calls.
    assert_eq!(machine.state_count(), 0);
    assert_eq!(machine.current_state(), None);

    // The first valid state starts automatically from position 0.
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    assert_eq!(machine.current_state(), Some("idle"));
    assert_eq!(machine.previous_state(), None);
    assert_eq!(machine.active_clip(), Some("idle"));
    assert_eq!(machine.state_time_ns(), Some(0));
    assert_eq!(machine.state_position_ns(), Some(0));
    let stored = machine.state("idle").unwrap().clone();
    assert_eq!(
        stored,
        StateDef {
            name: "idle".to_owned(),
            clip: "idle".to_owned(),
            loop_mode: LoopMode::Loop,
            speed_q16: Q16_ONE,
        }
    );
    assert_eq!(machine.state("missing"), None);

    // Duplicate state names are rejected even with a different clip.
    assert_eq!(
        machine.add_state("idle", "run", LoopMode::Once, Q16_ONE),
        Err(AnimError::DuplicateState("idle".to_owned()))
    );

    // Adding a second state does not change the current state.
    machine
        .add_state("run", "run", LoopMode::Once, 2 * Q16_ONE)
        .unwrap();
    assert_eq!(machine.current_state(), Some("idle"));
    assert_eq!(machine.state_names(), vec!["idle", "run"]);
    assert_eq!(machine.state_count(), 2);
    assert_eq!(machine.clip_names(), vec!["idle", "run"]);
    assert!(machine.clip("idle").is_some());
    assert!(machine.clip("missing").is_none());

    let def = StateDef::new("x", "idle", LoopMode::PingPong);
    assert_eq!(def.speed_q16, DEFAULT_SPEED_Q16);
    assert_eq!(def.with_speed_q16(3 * Q16_ONE).speed_q16, 3 * Q16_ONE);
    assert!(StateSelector::state("idle").matches("idle"));
    assert!(!StateSelector::state("idle").matches("run"));
    assert!(StateSelector::Any.matches("anything"));
}

#[test]
fn registration_limits_are_enforced() {
    // States.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 100, 0, Vec::new()));
    for index in 0..MAX_STATES {
        machine
            .add_state(&format!("s{index}"), "a", LoopMode::Loop, Q16_ONE)
            .unwrap();
    }
    assert_eq!(machine.state_count(), MAX_STATES);
    assert_eq!(
        machine.add_state("overflow", "a", LoopMode::Loop, Q16_ONE),
        Err(AnimError::LimitExceeded {
            what: "states",
            limit: MAX_STATES,
            actual: MAX_STATES + 1,
        })
    );

    // Transitions and removal.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 100, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    let condition = bool_cond("go", true);
    let mut ids = Vec::new();
    for _ in 0..MAX_TRANSITIONS {
        ids.push(
            machine
                .add_transition(
                    state("a"),
                    "b",
                    vec![condition.clone()],
                    TransitionLogic::All,
                    0,
                )
                .unwrap(),
        );
    }
    assert_eq!(
        machine.add_transition(
            StateSelector::Any,
            "b",
            vec![condition.clone()],
            TransitionLogic::All,
            0
        ),
        Err(AnimError::LimitExceeded {
            what: "transitions",
            limit: MAX_TRANSITIONS,
            actual: MAX_TRANSITIONS + 1,
        })
    );
    let first_id = ids[0];
    assert!(machine.remove_transition(first_id));
    assert!(!machine.remove_transition(first_id));
    let replacement = machine
        .add_transition(state("a"), "b", vec![condition], TransitionLogic::All, 0)
        .unwrap();
    assert_eq!(replacement.raw(), MAX_TRANSITIONS as u64);
    assert_eq!(machine.transitions().len(), MAX_TRANSITIONS);

    // Conditions per transition.
    let mut machine = machine_with_transition(bool_cond("go", true), 0);
    let too_many = vec![bool_cond("go", true); MAX_CONDITIONS_PER_TRANSITION + 1];
    assert_eq!(
        machine.add_transition(state("a"), "b", too_many, TransitionLogic::All, 0),
        Err(AnimError::LimitExceeded {
            what: "transition conditions",
            limit: MAX_CONDITIONS_PER_TRANSITION,
            actual: MAX_CONDITIONS_PER_TRANSITION + 1,
        })
    );

    // Parameters.
    let mut machine = AnimationStateMachine::new();
    for index in 0..MAX_PARAMETERS {
        machine.set_bool(&format!("p{index}"), true).unwrap();
    }
    assert_eq!(
        machine.set_bool("overflow", true),
        Err(AnimError::LimitExceeded {
            what: "parameters",
            limit: MAX_PARAMETERS,
            actual: MAX_PARAMETERS + 1,
        })
    );
    // Updating an existing parameter still works at the limit.
    machine.set_bool("p0", false).unwrap();
    assert_eq!(machine.parameter("p0"), Some(ParameterValue::Bool(false)));

    // Triggers.
    let mut machine = AnimationStateMachine::new();
    for index in 0..MAX_TRIGGERS {
        machine.trigger(&format!("t{index}")).unwrap();
    }
    assert_eq!(
        machine.trigger("overflow"),
        Err(AnimError::LimitExceeded {
            what: "triggers",
            limit: MAX_TRIGGERS,
            actual: MAX_TRIGGERS + 1,
        })
    );
    // Re-triggering an existing trigger is idempotent even at the limit.
    machine.trigger("t0").unwrap();
    assert_eq!(machine.pending_triggers().len(), MAX_TRIGGERS);
}

#[test]
fn transition_validation_errors() {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 100, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    let ok = vec![bool_cond("go", true)];

    assert_eq!(
        machine.add_transition(state("a"), "missing", ok.clone(), TransitionLogic::All, 0),
        Err(AnimError::UnknownState("missing".to_owned()))
    );
    assert_eq!(
        machine.add_transition(state("missing"), "b", ok.clone(), TransitionLogic::All, 0),
        Err(AnimError::UnknownState("missing".to_owned()))
    );
    // Self transitions are rejected; empty conditions are rejected.
    assert!(matches!(
        machine.add_transition(state("a"), "a", ok.clone(), TransitionLogic::All, 0),
        Err(AnimError::InvalidTransition(_))
    ));
    assert!(matches!(
        machine.add_transition(StateSelector::Any, "b", Vec::new(), TransitionLogic::All, 0),
        Err(AnimError::InvalidTransition(_))
    ));
    // Malformed conditions.
    assert!(matches!(
        machine.add_transition(
            state("a"),
            "b",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 1001
            }],
            TransitionLogic::All,
            0
        ),
        Err(AnimError::InvalidTransition(_))
    ));
    for bad in [
        TransitionCondition::FloatGreater {
            parameter: "v".to_owned(),
            value: f64::NAN,
        },
        TransitionCondition::FloatLess {
            parameter: "v".to_owned(),
            value: f64::INFINITY,
        },
        TransitionCondition::FloatGreaterOrEqual {
            parameter: "v".to_owned(),
            value: f64::NEG_INFINITY,
        },
        TransitionCondition::FloatInRange {
            parameter: "v".to_owned(),
            min: 2.0,
            max: 1.0,
        },
        TransitionCondition::FloatInRange {
            parameter: "v".to_owned(),
            min: f64::NAN,
            max: 1.0,
        },
    ] {
        assert!(matches!(
            machine.add_transition(state("a"), "b", vec![bad], TransitionLogic::All, 0),
            Err(AnimError::InvalidTransition(_))
        ));
    }
    assert!(matches!(
        machine.add_transition(
            state("a"),
            "b",
            vec![bool_cond("", true)],
            TransitionLogic::All,
            0
        ),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));
    assert!(matches!(
        machine.add_transition(
            state("a"),
            "b",
            vec![trigger_cond("bad\u{0001}")],
            TransitionLogic::All,
            0
        ),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));

    // Nothing invalid was registered.
    assert!(machine.transitions().is_empty());

    // Boundary values are accepted: ExitTime 1000, InRange min == max, Any.
    let first = machine
        .add_transition(
            StateSelector::Any,
            "b",
            vec![
                TransitionCondition::ExitTime {
                    threshold_permille: 1000,
                },
                TransitionCondition::FloatInRange {
                    parameter: "v".to_owned(),
                    min: 1.0,
                    max: 1.0,
                },
            ],
            TransitionLogic::Any,
            25,
        )
        .unwrap();
    let second = machine
        .add_transition(state("a"), "b", ok, TransitionLogic::All, 0)
        .unwrap();
    assert_eq!(first.raw(), 0);
    assert_eq!(second.raw(), 1);
    assert_eq!(format!("{first}"), "transition-0");
    assert_eq!(machine.transitions().len(), 2);
    let stored = machine.transition(second).unwrap();
    assert_eq!(stored.to, "b");
    assert_eq!(stored.from, state("a"));
    assert_eq!(stored.logic, TransitionLogic::All);
    assert_eq!(stored.fade_ns, 0);
    let any = machine.transition(first).unwrap();
    assert_eq!(any.from, StateSelector::Any);
    assert_eq!(any.logic, TransitionLogic::Any);
    assert_eq!(any.fade_ns, 25);
    assert!(machine.transition(first).is_some());
    assert_eq!(machine.transitions()[1].id, second);
}

#[test]
fn bool_conditions_all_and_any_logic() {
    // All: both booleans must hold.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 1_000, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![bool_cond("walk", true), bool_cond("run", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("walk", true).unwrap();
    let report = machine.advance(0);
    assert!(!report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("a"));
    // Unset parameters are false.
    assert_eq!(machine.parameter("run"), None);
    machine.set_bool("run", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(report.previous_state.as_deref(), Some("a"));
    assert_eq!(report.current_state.as_deref(), Some("b"));
    assert_eq!(machine.current_state(), Some("b"));
    assert_eq!(machine.previous_state(), Some("a"));

    // Any: a single holding condition is enough.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 1_000, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![bool_cond("walk", true), bool_cond("run", true)],
            TransitionLogic::Any,
            0,
        )
        .unwrap();
    // Neither set: no transition.
    assert!(!machine.advance(0).transitioned);
    // One of them set: transition with Any logic.
    machine.set_bool("run", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("b"));

    // A Bool condition does not match a Float parameter of the same name.
    let mut machine = machine_with_transition(bool_cond("flag", true), 0);
    machine.set_float("flag", 1.0).unwrap();
    assert!(!machine.advance(0).transitioned);
    assert_eq!(machine.current_state(), Some("a"));
}

#[test]
fn float_conditions_and_inclusive_ranges() {
    let fires = |condition: TransitionCondition, value: Option<f64>| -> bool {
        let mut machine = machine_with_transition(condition, 0);
        if let Some(value) = value {
            machine.set_float("v", value).unwrap();
        }
        machine.advance(0).transitioned
    };
    let greater = |value: f64| TransitionCondition::FloatGreater {
        parameter: "v".to_owned(),
        value,
    };
    let less = |value: f64| TransitionCondition::FloatLess {
        parameter: "v".to_owned(),
        value,
    };
    let greater_eq = |value: f64| TransitionCondition::FloatGreaterOrEqual {
        parameter: "v".to_owned(),
        value,
    };
    let less_eq = |value: f64| TransitionCondition::FloatLessOrEqual {
        parameter: "v".to_owned(),
        value,
    };
    let in_range = |min: f64, max: f64| TransitionCondition::FloatInRange {
        parameter: "v".to_owned(),
        min,
        max,
    };

    // Missing parameter: every float condition is false.
    assert!(!fires(greater(0.0), None));
    assert!(!fires(less(0.0), None));
    assert!(!fires(greater_eq(0.0), None));
    assert!(!fires(less_eq(0.0), None));
    assert!(!fires(in_range(0.0, 1.0), None));

    assert!(!fires(greater(0.5), Some(0.5)));
    assert!(fires(greater(0.5), Some(0.6)));
    assert!(!fires(greater(0.5), Some(0.4)));

    assert!(!fires(less(0.5), Some(0.5)));
    assert!(fires(less(0.5), Some(0.4)));
    assert!(!fires(less(0.5), Some(0.6)));

    assert!(fires(greater_eq(0.5), Some(0.5)));
    assert!(fires(greater_eq(0.5), Some(0.6)));
    assert!(!fires(greater_eq(0.5), Some(0.4)));

    assert!(fires(less_eq(0.5), Some(0.5)));
    assert!(fires(less_eq(0.5), Some(0.4)));
    assert!(!fires(less_eq(0.5), Some(0.6)));

    // InRange is inclusive on both ends.
    assert!(!fires(in_range(0.0, 1.0), Some(-0.1)));
    assert!(fires(in_range(0.0, 1.0), Some(0.0)));
    assert!(fires(in_range(0.0, 1.0), Some(0.5)));
    assert!(fires(in_range(0.0, 1.0), Some(1.0)));
    assert!(!fires(in_range(0.0, 1.0), Some(1.1)));
    assert!(fires(in_range(2.0, 2.0), Some(2.0)));
    assert!(!fires(in_range(2.0, 2.0), Some(2.0001)));
}

#[test]
fn trigger_fires_once_and_is_consumed() {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 1_000, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![trigger_cond("go")],
            TransitionLogic::All,
            0,
        )
        .unwrap();

    // A pending trigger set while in `a` fires once and is consumed.
    machine.trigger("go").unwrap();
    assert!(machine.is_trigger_set("go"));
    assert_eq!(machine.pending_triggers(), vec!["go"]);
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("b"));
    assert!(!machine.is_trigger_set("go"));
    assert!(machine.pending_triggers().is_empty());
    // It does not retrigger on later advances.
    assert!(!machine.advance(0).transitioned);
    machine.start_state("a").unwrap();
    assert!(!machine.advance(0).transitioned);

    // Setting it again fires again; unrelated pending triggers survive.
    machine.trigger("go").unwrap();
    machine.trigger("other").unwrap();
    assert!(machine.advance(0).transitioned);
    assert!(!machine.is_trigger_set("go"));
    assert!(machine.is_trigger_set("other"));
    assert_eq!(machine.pending_triggers(), vec!["other"]);

    // Trigger satisfied under All while another condition fails stays pending
    // until the transition actually fires.
    machine
        .add_transition(
            state("b"),
            "a",
            vec![trigger_cond("back"), bool_cond("allow", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.trigger("back").unwrap();
    let report = machine.advance(0);
    assert!(!report.transitioned);
    assert!(machine.is_trigger_set("back"));
    machine.set_bool("allow", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("a"));
    assert!(!machine.is_trigger_set("back"));

    // Under Any logic every trigger referenced by the fired transition is
    // consumed, even the ones that were not needed to satisfy the logic.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 1_000, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![trigger_cond("t1"), trigger_cond("t2")],
            TransitionLogic::Any,
            0,
        )
        .unwrap();
    machine.trigger("t1").unwrap();
    machine.trigger("t2").unwrap();
    assert!(machine.advance(0).transitioned);
    assert!(machine.pending_triggers().is_empty());

    // Triggers live in a namespace independent of parameters.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 1_000, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![trigger_cond("go")],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("go", false).unwrap();
    machine.trigger("go").unwrap();
    assert!(machine.advance(0).transitioned);
    assert_eq!(machine.parameter("go"), Some(ParameterValue::Bool(false)));
    assert!(!machine.is_trigger_set("go"));

    // Trigger names are validated.
    assert!(matches!(
        machine.trigger(""),
        Err(AnimError::InvalidName {
            what: "trigger name",
            ..
        })
    ));
    assert!(matches!(
        machine.trigger("bad\u{0007}"),
        Err(AnimError::InvalidName {
            what: "trigger name",
            ..
        })
    ));
    let long = "t".repeat(65);
    assert!(matches!(
        machine.trigger(&long),
        Err(AnimError::InvalidName {
            what: "trigger name",
            ..
        })
    ));
}

#[test]
fn exit_time_once_states() {
    // Once clip: progress is clip_time / duration, clamped.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("play", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("play", "play", LoopMode::Once, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("play"),
            "idle",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 500,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(!machine.advance(49).transitioned);
    assert_eq!(machine.state_time_ns(), Some(49));
    let report = machine.advance(1);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("idle"));
    assert_eq!(machine.state_time_ns(), Some(0));

    // ExitTime 1000 fires on the advance that completes the Once clip.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("play", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("play", "play", LoopMode::Once, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("play"),
            "idle",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 1000,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(!machine.advance(99).transitioned);
    let report = machine.advance(1);
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("idle"));

    // A Once state that reaches its end without a matching transition stays
    // at its end pose and progress stays at 1000.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("hold", 100, 5, Vec::new()));
    machine.add_clip(constant_clip("next", 100, 9, Vec::new()));
    machine
        .add_state("hold", "hold", LoopMode::Once, Q16_ONE)
        .unwrap();
    machine
        .add_state("next", "next", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("hold"),
            "next",
            vec![
                TransitionCondition::ExitTime {
                    threshold_permille: 1000,
                },
                bool_cond("go", true),
            ],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(!machine.advance(500).transitioned);
    assert_eq!(machine.state_time_ns(), Some(100));
    assert_eq!(tx(&machine), Some([5, 0, 0]));
    machine.start_state("next").unwrap();
    machine.start_state("hold").unwrap();
    // After restarting, `hold` starts from 0 again; finishing it again keeps
    // progress at 1000.
    machine.advance(1000);
    machine.set_bool("go", true).unwrap();
    assert!(machine.advance(0).transitioned);
    assert_eq!(machine.current_state(), Some("next"));
}

#[test]
fn exit_time_loop_and_pingpong_progress() {
    // Loop: progress is position-in-cycle / duration, so 1000 is unreachable.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("run", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("run", "run", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("run"),
            "idle",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 1000,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    for _ in 0..5 {
        assert!(!machine.advance(100).transitioned);
    }
    assert!(!machine.advance(999).transitioned);
    assert_eq!(machine.state_time_ns(), Some(99));
    assert_eq!(machine.current_state(), Some("run"));

    // Loop: a 750 permille threshold fires late in the cycle, and a wrap
    // resets the cycle progress.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("run", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("run", "run", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("run"),
            "idle",
            vec![
                TransitionCondition::ExitTime {
                    threshold_permille: 750,
                },
                bool_cond("armed", true),
            ],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    // Advance past the threshold while not armed: wraps to progress ~100.
    assert!(!machine.advance(110).transitioned);
    assert_eq!(machine.state_time_ns(), Some(10));
    machine.set_bool("armed", true).unwrap();
    // Still early in the new cycle: no transition.
    assert!(!machine.advance(60).transitioned);
    assert_eq!(machine.state_time_ns(), Some(70));
    let report = machine.advance(5);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("idle"));

    // PingPong: progress is mapped clip time / duration, peaking at 1000 when
    // the raw position reaches the duration and falling afterwards.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("pp", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("pp", "pp", LoopMode::PingPong, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("pp"),
            "idle",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 1000,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(!machine.advance(99).transitioned);
    let report = machine.advance(1);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("idle"));

    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("pp", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("pp", "pp", LoopMode::PingPong, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("pp"),
            "idle",
            vec![
                TransitionCondition::ExitTime {
                    threshold_permille: 500,
                },
                bool_cond("armed", true),
            ],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    // Raw 150 maps back to clip time 50 -> progress 500.
    assert!(!machine.advance(150).transitioned);
    assert_eq!(machine.state_time_ns(), Some(50));
    machine.set_bool("armed", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("idle"));
    // ExitTime 0 always holds.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("b", 100, 100, Vec::new()));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 0,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(machine.advance(0).transitioned);
}

#[test]
fn any_selector_order_and_self_transition_skip() {
    // Any registered first wins over a state-specific transition.
    let mut machine = AnimationStateMachine::new();
    for (name, x) in [("a", 0), ("b", 100), ("c", 200)] {
        machine.add_clip(constant_clip(name, 1_000, x, Vec::new()));
        machine
            .add_state(name, name, LoopMode::Loop, Q16_ONE)
            .unwrap();
    }
    machine
        .add_transition(
            StateSelector::Any,
            "b",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "c",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("go", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("b"));
    // From `b`, the Any -> b transition is skipped as a self transition, so
    // nothing fires even though `go` still holds.
    assert!(!machine.advance(0).transitioned);
    assert_eq!(machine.current_state(), Some("b"));

    // State-specific registered first wins over Any.
    let mut machine = AnimationStateMachine::new();
    for (name, x) in [("a", 0), ("b", 100), ("c", 200)] {
        machine.add_clip(constant_clip(name, 1_000, x, Vec::new()));
        machine
            .add_state(name, name, LoopMode::Loop, Q16_ONE)
            .unwrap();
    }
    machine
        .add_transition(
            state("a"),
            "c",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine
        .add_transition(
            StateSelector::Any,
            "b",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("go", true).unwrap();
    assert!(machine.advance(0).transitioned);
    assert_eq!(machine.current_state(), Some("c"));
    // From `c`, the Any -> b transition now matches and fires.
    assert!(machine.advance(0).transitioned);
    assert_eq!(machine.current_state(), Some("b"));
    assert_eq!(machine.previous_state(), Some("c"));

    // Any -> a is skipped while a is current, letting the state-specific
    // a -> b transition win; from b the Any -> a transition fires.
    let mut machine = AnimationStateMachine::new();
    for (name, x) in [("a", 0), ("b", 100)] {
        machine.add_clip(constant_clip(name, 1_000, x, Vec::new()));
        machine
            .add_state(name, name, LoopMode::Loop, Q16_ONE)
            .unwrap();
    }
    machine
        .add_transition(
            StateSelector::Any,
            "a",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("go", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("b"));
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("a"));
    assert_eq!(report.previous_state.as_deref(), Some("b"));
}

#[test]
fn single_transition_per_advance_and_markers_across_transitions() {
    // Conditions true for both a -> b and b -> c, but only one fires per tick.
    let mut machine = AnimationStateMachine::new();
    for (name, x) in [("a", 0), ("b", 100), ("c", 200)] {
        machine.add_clip(constant_clip(name, 1_000, x, Vec::new()));
        machine
            .add_state(name, name, LoopMode::Loop, Q16_ONE)
            .unwrap();
    }
    machine
        .add_transition(
            state("a"),
            "b",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine
        .add_transition(
            state("b"),
            "c",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("go", true).unwrap();
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("b"));
    assert_eq!(report.previous_state.as_deref(), Some("a"));
    assert_eq!(machine.current_state(), Some("b"));
    assert_eq!(tx(&machine), Some([100, 0, 0]));
    let report = machine.advance(0);
    assert!(report.transitioned);
    assert_eq!(report.current_state.as_deref(), Some("c"));
    assert_eq!(report.previous_state.as_deref(), Some("b"));
    let report = machine.advance(0);
    assert!(!report.transitioned);
    assert_eq!(report.previous_state, None);
    assert_eq!(report.current_state.as_deref(), Some("c"));
    // The persistent previous-state query survives non-transition ticks.
    assert_eq!(machine.previous_state(), Some("b"));

    // Markers: the finishing tick of a Once clip reports its end marker and
    // transitions in the same advance; the new state's time-0 marker fires on
    // the following advance.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip(
        "done",
        100,
        0,
        vec![Marker::new(100, "done_end")],
    ));
    machine.add_clip(constant_clip(
        "idle",
        100,
        100,
        vec![Marker::new(0, "idle_start")],
    ));
    machine
        .add_state("done", "done", LoopMode::Once, Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("done"),
            "idle",
            vec![TransitionCondition::ExitTime {
                threshold_permille: 1000,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(machine.advance(99).fired_markers.is_empty());
    let report = machine.advance(1);
    assert!(report.transitioned);
    assert_eq!(fired_names(&report), vec!["done_end"]);
    assert_eq!(report.current_state.as_deref(), Some("idle"));
    assert!(!report.transition_finished);
    assert_eq!(machine.fired_markers().len(), 1);
    assert_eq!(machine.fired_markers()[0].name, "done_end");
    // New state's time-0 marker fires on the next advance, even with dt = 0.
    let report = machine.advance(0);
    assert!(!report.transitioned);
    assert_eq!(fired_names(&report), vec!["idle_start"]);
    assert_eq!(machine.fired_markers()[0].clip, "idle");
    // And does not fire again.
    assert!(machine.advance(0).fired_markers.is_empty());
    assert!(machine.fired_markers().is_empty());
}

#[test]
fn crossfade_markers_and_transition_finished() {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip(
        "a",
        1_000,
        0,
        vec![Marker::new(0, "a0"), Marker::new(50, "a50")],
    ));
    machine.add_clip(constant_clip(
        "b",
        1_000,
        100,
        vec![Marker::new(0, "b0"), Marker::new(200, "b200")],
    ));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            100,
        )
        .unwrap();

    // First advance fires a's time-0 marker.
    let report = machine.advance(10);
    assert_eq!(fired_names(&report), vec!["a0"]);
    assert!(!report.transitioned);

    // Trigger the transition: a advances to raw 20 first (marker a50 not yet
    // reached), then the transition starts b at position 0.
    machine.set_bool("go", true).unwrap();
    let report = machine.advance(10);
    assert!(report.transitioned);
    assert!(!report.transition_finished);
    assert!(report.fired_markers.is_empty());
    assert_eq!(report.current_state.as_deref(), Some("b"));
    assert_eq!(report.previous_state.as_deref(), Some("a"));
    assert!(machine.is_transitioning());
    assert_eq!(machine.active_clip(), Some("b"));
    assert_eq!(machine.state_time_ns(), Some(0));
    // Weight 0 before any further advance: the outgoing value shows.
    assert_eq!(tx(&machine), Some([0, 0, 0]));
    // Repeating the same condition mid-fade would retarget, so clear it.
    machine.set_bool("go", false).unwrap();

    // Advance 50: outgoing a moves to 70 (its a50 marker is suppressed and
    // never reported), incoming b starts at raw 50 and fires its time-0
    // marker; fade progress is 50/100.
    let report = machine.advance(50);
    assert!(!report.transitioned);
    assert!(!report.transition_finished);
    assert_eq!(fired_names(&report), vec!["b0"]);
    assert_eq!(report.fired_markers[0].clip, "b");
    assert_eq!(tx(&machine), Some([50, 0, 0]));
    assert!(machine.is_transitioning());
    assert_eq!(machine.player_state().unwrap().fade_elapsed_ns, 50);

    let report = machine.advance(25);
    assert!(!report.transition_finished);
    assert_eq!(tx(&machine), Some([75, 0, 0]));

    // The fourth quarter completes the crossfade.
    let report = machine.advance(25);
    assert!(!report.transitioned);
    assert!(report.transition_finished);
    assert!(!machine.is_transitioning());
    assert_eq!(tx(&machine), Some([100, 0, 0]));
    assert_eq!(machine.state_time_ns(), Some(100));
    // Completion is only reported on the completing tick.
    let report = machine.advance(10);
    assert!(!report.transition_finished);
    assert_eq!(tx(&machine), Some([100, 0, 0]));

    // Markers belong to b now: raw 110 -> 200 reaches b200.
    let report = machine.advance(90);
    assert_eq!(fired_names(&report), vec!["b200"]);
    assert!(!report.transitioned);
}

#[test]
fn start_state_seek_and_queries() {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 1_000, 0, vec![Marker::new(50, "am")]));
    machine.add_clip(constant_clip(
        "b",
        1_000,
        100,
        vec![Marker::new(0, "b0"), Marker::new(100, "b100")],
    ));
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();

    assert_eq!(
        machine.start_state("missing"),
        Err(AnimError::UnknownState("missing".to_owned()))
    );
    assert!(machine
        .advance(60)
        .fired_markers
        .iter()
        .any(|m| m.name == "am"));
    assert_eq!(machine.state_time_ns(), Some(60));
    assert_eq!(machine.previous_state(), None);

    // Restarting the current state clears the previous state.
    machine.start_state("a").unwrap();
    assert_eq!(machine.state_time_ns(), Some(0));
    assert_eq!(machine.previous_state(), None);
    machine.advance(10);

    // Switching to b is immediate (no fade) and restarts from 0.
    machine.start_state("b").unwrap();
    assert_eq!(machine.current_state(), Some("b"));
    assert_eq!(machine.previous_state(), Some("a"));
    assert_eq!(machine.active_clip(), Some("b"));
    assert_eq!(machine.state_time_ns(), Some(0));
    assert!(!machine.is_transitioning());
    let report = machine.advance(0);
    assert!(!report.transitioned);
    assert_eq!(fired_names(&report), vec!["b0"]);
    assert_eq!(machine.previous_state(), Some("a"));

    // Seek moves the active layer and skips passed markers.
    machine.seek(50).unwrap();
    assert_eq!(machine.state_time_ns(), Some(50));
    assert_eq!(machine.state_position_ns(), Some(50));
    let report = machine.advance(10);
    assert!(report.fired_markers.is_empty());
    assert_eq!(machine.state_time_ns(), Some(60));
    assert_eq!(machine.previous_state(), Some("a"));
    assert_eq!(machine.player_state().unwrap().clip, "b");

    machine.seek(5_000).unwrap();
    assert_eq!(machine.state_position_ns(), Some(1_000));
    // State `b` loops, so the duration boundary maps back to clip time 0.
    assert_eq!(machine.state_time_ns(), Some(0));

    // Seek with no active clip reports NoActiveClip.
    let mut empty = AnimationStateMachine::new();
    assert_eq!(empty.seek(10), Err(AnimError::NoActiveClip));
}

#[test]
fn parameter_validation_types_and_helpers() {
    let mut machine = AnimationStateMachine::new();
    machine.set_bool("flag", true).unwrap();
    machine.set_float("speed", 1.5).unwrap();
    assert_eq!(machine.parameter("flag"), Some(ParameterValue::Bool(true)));
    assert_eq!(machine.parameter("speed"), Some(ParameterValue::Float(1.5)));
    // -0.0 is canonicalized to +0.0.
    machine.set_float("zero", -0.0).unwrap();
    match machine.parameter("zero") {
        Some(ParameterValue::Float(value)) => {
            assert_eq!(value, 0.0);
            assert!(value.is_sign_positive());
        }
        other => panic!("expected float zero, got {other:?}"),
    }
    // Same-type updates are allowed.
    machine.set_bool("flag", false).unwrap();
    machine.set_float("speed", 2.0).unwrap();
    assert_eq!(machine.parameter("flag"), Some(ParameterValue::Bool(false)));

    // Type changes are rejected and leave the value untouched.
    assert!(matches!(
        machine.set_float("flag", 1.0),
        Err(AnimError::InvalidParameter { name, .. }) if name == "flag"
    ));
    assert!(matches!(
        machine.set_bool("speed", true),
        Err(AnimError::InvalidParameter { name, .. }) if name == "speed"
    ));
    assert_eq!(machine.parameter("flag"), Some(ParameterValue::Bool(false)));
    assert_eq!(machine.parameter("speed"), Some(ParameterValue::Float(2.0)));

    // Non-finite floats are rejected through every entry point.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            machine.set_float("bad", bad),
            Err(AnimError::InvalidParameter { name, .. }) if name == "bad"
        ));
        assert!(matches!(
            machine.set_parameter("bad", ParameterValue::Float(bad)),
            Err(AnimError::InvalidParameter { name, .. }) if name == "bad"
        ));
    }
    assert_eq!(machine.parameter("bad"), None);

    // Invalid parameter names.
    assert!(matches!(
        machine.set_bool("", true),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));
    assert!(matches!(
        machine.set_float("bad\nname", 1.0),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));
    let long = "p".repeat(65);
    assert!(matches!(
        machine.set_parameter(&long, ParameterValue::Bool(true)),
        Err(AnimError::InvalidName {
            what: "parameter name",
            ..
        })
    ));

    // parameters() is sorted by name.
    let names: Vec<&str> = machine.parameters().keys().map(String::as_str).collect();
    assert_eq!(names, vec!["flag", "speed", "zero"]);

    // ParameterValue helpers.
    assert_eq!(ParameterValue::Bool(true).kind(), "bool");
    assert_eq!(ParameterValue::Float(1.0).kind(), "float");
    assert_eq!(ParameterValue::Bool(true).as_bool(), Some(true));
    assert_eq!(ParameterValue::Bool(true).as_f64(), None);
    assert_eq!(ParameterValue::Float(0.5).as_f64(), Some(0.5));
    assert_eq!(ParameterValue::Float(0.5).as_bool(), None);
}

#[test]
fn apply_delegates_and_scene_errors_are_atomic() {
    let mut scene = Scene::new();
    let one = scene.spawn();
    let _two = scene.spawn();

    let a = AnimationClip::new(
        "a",
        1_000,
        vec![translation(one.raw(), 0), translation(99, 7)],
        Vec::new(),
    )
    .unwrap();
    let b = AnimationClip::new("b", 1_000, vec![translation(one.raw(), 100)], Vec::new()).unwrap();
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(a);
    machine.add_clip(b);
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![bool_cond("go", true)],
            TransitionLogic::All,
            100,
        )
        .unwrap();

    // State `a` applies its track and reports the missing entity 99 (as an
    // entity id, not the raw track entity used above).
    let report = machine.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 1);
    assert_eq!(report.applied_entities, 1);
    assert_eq!(report.missing_entities, vec![id(99)]);
    assert_eq!(scene.transform(one).unwrap().translation_mm, [0, 0, 0]);

    // Trigger and advance halfway through the fade.
    machine.set_bool("go", true).unwrap();
    assert!(machine.advance(10).transitioned);
    machine.set_bool("go", false).unwrap();
    machine.advance(50);
    // Mid-fade the outgoing-only track for entity 99 is still present.
    let report = machine.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 1);
    assert_eq!(report.missing_entities, vec![id(99)]);
    assert_eq!(scene.transform(one).unwrap().translation_mm, [50, 0, 0]);

    // Completing the fade releases the outgoing layer; entity 99 vanishes.
    let report = machine.advance(50);
    assert!(report.transition_finished);
    let report = machine.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 1);
    assert_eq!(report.missing_entities, Vec::new());
    assert_eq!(scene.transform(one).unwrap().translation_mm, [100, 0, 0]);

    // A scene write failure restores the scene verbatim and leaves the
    // machine usable.
    let limits = SceneLimits {
        max_components_per_entity: 1,
        ..SceneLimits::default()
    };
    let mut limited = Scene::with_limits(limits);
    let first = limited.spawn();
    let second = limited.spawn();
    limited
        .set_component(second, "tag", ComponentValue::Int(1))
        .unwrap();
    let snapshot = limited.to_text();
    let clip = AnimationClip::new(
        "bad",
        100,
        vec![
            translation(first.raw(), 5),
            Track::new(
                TrackTarget::new(second, TrackProperty::Component("extra".to_owned())),
                vec![Keyframe::new(0, KeyframeValue::Int(2), Interpolation::Step)],
            ),
        ],
        Vec::new(),
    )
    .unwrap();
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(clip);
    machine
        .add_state("bad", "bad", LoopMode::Loop, Q16_ONE)
        .unwrap();
    let error = machine.apply(&mut limited).unwrap_err();
    assert_eq!(
        error,
        AnimError::Scene(SceneError::LimitExceeded {
            what: "components",
            limit: 1,
        })
    );
    assert_eq!(limited.to_text(), snapshot);
    assert_eq!(limited.transform(first).unwrap(), Transform::identity());
    assert_eq!(limited.get_component(second, "extra").unwrap(), None);
    // The machine still samples fine after the failed apply.
    let pose = machine.current_pose().unwrap();
    assert_eq!(pose.len(), 2);
    let first_target = trit_anim::TrackTarget::new(first, TrackProperty::Translation);
    assert_eq!(
        pose.value(&first_target),
        Some(&KeyframeValue::Vec3i([5, 0, 0]))
    );
}

#[test]
fn speed_q16_scales_state_time_and_exit_time() {
    // 2x speed: 10 real ns advance the state clip by 20 ns.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("fast", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("idle", 100, 100, Vec::new()));
    machine
        .add_state("fast", "fast", LoopMode::Loop, 2 * Q16_ONE)
        .unwrap();
    machine
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("fast"),
            "idle",
            vec![
                TransitionCondition::ExitTime {
                    threshold_permille: 500,
                },
                bool_cond("armed", true),
            ],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    assert!(!machine.advance(10).transitioned);
    assert_eq!(machine.state_time_ns(), Some(20));
    // Raw 40 -> 60 at 2x while not armed: progress 300, 600.
    assert!(!machine.advance(20).transitioned);
    assert_eq!(machine.state_time_ns(), Some(60));
    assert!(!machine.advance(10).transitioned);
    assert_eq!(machine.state_time_ns(), Some(80));
    machine.start_state("fast").unwrap();
    machine.set_bool("armed", true).unwrap();
    // 2x speed: raw reaches 50 after 25 real ns -> progress 500 -> fires.
    assert!(!machine.advance(24).transitioned);
    let report = machine.advance(1);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("idle"));

    // 0.5x speed rounds ties away from zero: 3 ns * 0.5 = 1.5 -> 2.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("slow", 100, 0, Vec::new()));
    machine
        .add_state("slow", "slow", LoopMode::Once, Q16_ONE / 2)
        .unwrap();
    machine.advance(3);
    assert_eq!(machine.state_time_ns(), Some(2));
    machine.advance(3);
    assert_eq!(machine.state_time_ns(), Some(4));
    // 1/65536x speed: 32767 ns -> 0.49998 -> 0; 32768 ns -> 0.5 -> 1.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("slow", 1_000_000, 0, Vec::new()));
    machine
        .add_state("slow", "slow", LoopMode::Once, 1)
        .unwrap();
    machine.advance(32_767);
    assert_eq!(machine.state_time_ns(), Some(0));
    machine.advance(32_768);
    assert_eq!(machine.state_time_ns(), Some(1));
}

#[test]
fn clip_replacement_and_state_transitions_use_current_registry() {
    let mut machine = AnimationStateMachine::new();
    let old_a = constant_clip("a", 1_000, 0, Vec::new());
    assert_eq!(machine.add_clip(old_a.clone()), None);
    assert_eq!(
        machine.add_clip(constant_clip("b", 1_000, 100, Vec::new())),
        None
    );
    machine
        .add_state("a", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("b", "b", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("a"),
            "b",
            vec![trigger_cond("next")],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine
        .add_transition(
            state("b"),
            "a",
            vec![trigger_cond("back")],
            TransitionLogic::All,
            0,
        )
        .unwrap();

    // Replace clip "a" while the old snapshot is playing.
    let new_a = constant_clip("a", 1_000, 7, Vec::new());
    assert_eq!(machine.add_clip(new_a.clone()), Some(old_a));
    assert_eq!(machine.clip("a"), Some(&new_a));
    assert_eq!(tx(&machine), Some([0, 0, 0]));

    // Entering `a` again resolves the new clip from the registry.
    machine.trigger("next").unwrap();
    assert!(machine.advance(0).transitioned);
    assert_eq!(tx(&machine), Some([100, 0, 0]));
    machine.trigger("back").unwrap();
    assert!(machine.advance(0).transitioned);
    assert_eq!(machine.current_state(), Some("a"));
    assert_eq!(tx(&machine), Some([7, 0, 0]));
    assert_eq!(machine.clip_names(), vec!["a", "b"]);

    // A replaced clip updates the state's future entries, while the state
    // definition itself still names the same clip.
    assert_eq!(machine.state("a").unwrap().clip, "a");

    // ExitTime uses the duration of the active layer's snapshot: replacing a
    // clip with a different duration mid-state does not change progress until
    // the state is entered again.
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("x", 100, 0, Vec::new()));
    machine.add_clip(constant_clip("y", 100, 100, Vec::new()));
    machine
        .add_state("x", "x", LoopMode::Once, Q16_ONE)
        .unwrap();
    machine
        .add_state("y", "y", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_transition(
            state("x"),
            "y",
            vec![
                TransitionCondition::ExitTime {
                    threshold_permille: 500,
                },
                bool_cond("go", true),
            ],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    machine.set_bool("go", true).unwrap();
    assert!(!machine.advance(10).transitioned);
    // Replace "x" with a 400 ns clip while the 100 ns snapshot is playing.
    assert!(machine
        .add_clip(constant_clip("x", 400, 0, Vec::new()))
        .is_some());
    // Raw 50 of the old 100 ns layer is progress 500 -> transition fires.
    assert!(machine.advance(40).transitioned);
    assert_eq!(machine.current_state(), Some("y"));
    // Re-entering "x" now plays the 400 ns replacement: raw 50 is only 125
    // permille, so the transition does not fire yet.
    machine.start_state("x").unwrap();
    assert!(!machine.advance(50).transitioned);
    assert_eq!(machine.state_time_ns(), Some(50));
    // 200 ns of 400 ns is exactly 500 permille.
    assert!(machine.advance(150).transitioned);
    assert_eq!(machine.current_state(), Some("y"));
}
