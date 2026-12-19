//! `trit-anim-sm 1` state machine snapshots: full runtime round trips and
//! strict rejection of malformed documents.

use trit_anim::{
    AnimError, AnimationClip, AnimationStateMachine, Interpolation, Keyframe, KeyframeValue,
    LoopMode, Marker, ParameterValue, StateSelector, Track, TrackProperty, TrackTarget,
    TransitionCondition, TransitionLogic, STATE_MACHINE_HEADER,
};
use trit_scene::{EntityId, Q16_ONE};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn constant_clip(name: &str, x: i64, markers: Vec<Marker>) -> AnimationClip {
    AnimationClip::new(
        name,
        1_000,
        vec![Track::new(
            TrackTarget::new(id(1), TrackProperty::Translation),
            vec![Keyframe::new(
                0,
                KeyframeValue::Vec3i([x, 0, 0]),
                Interpolation::Step,
            )],
        )],
        markers,
    )
    .unwrap()
}

fn state(name: &str) -> StateSelector {
    StateSelector::State(name.to_owned())
}

fn bool_condition(parameter: &str, expected: bool) -> TransitionCondition {
    TransitionCondition::Bool {
        parameter: parameter.to_owned(),
        expected,
    }
}

fn rich_machine() -> AnimationStateMachine {
    let mut machine = AnimationStateMachine::new();
    machine.add_clip(constant_clip("a", 0, vec![Marker::new(300, "hit")]));
    machine.add_clip(constant_clip("b", 100, vec![Marker::new(400, "enter")]));
    machine
        .add_state("idle", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    machine
        .add_state("run", "b", LoopMode::Loop, 2 * Q16_ONE)
        .unwrap();
    machine
        .set_parameter("moving", ParameterValue::Bool(false))
        .unwrap();
    machine
        .set_parameter("speed", ParameterValue::Float(0.5))
        .unwrap();
    machine
        .add_transition(
            state("idle"),
            "run",
            vec![
                bool_condition("moving", true),
                TransitionCondition::FloatGreater {
                    parameter: "speed".to_owned(),
                    value: 0.25,
                },
            ],
            TransitionLogic::All,
            1_000,
        )
        .unwrap();
    machine
        .add_transition(
            state("run"),
            "idle",
            vec![
                TransitionCondition::Trigger {
                    parameter: "back".to_owned(),
                },
                TransitionCondition::ExitTime {
                    threshold_permille: 500,
                },
            ],
            TransitionLogic::Any,
            0,
        )
        .unwrap();
    machine.trigger("queued").unwrap();
    machine
}

#[test]
fn full_snapshot_roundtrips_mid_crossfade_and_advances_identically() {
    let mut machine = rich_machine();
    let report = machine.advance(350);
    assert_eq!(machine.current_state(), Some("idle"));
    assert_eq!(machine.state_time_ns(), Some(350));
    assert_eq!(report.fired_markers.len(), 1);
    assert_eq!(report.fired_markers[0].name, "hit");
    assert_eq!(machine.fired_markers().len(), 1);

    machine
        .set_parameter("moving", ParameterValue::Bool(true))
        .unwrap();
    let report = machine.advance(100);
    assert!(report.transitioned);
    assert_eq!(machine.current_state(), Some("run"));
    assert_eq!(machine.previous_state(), Some("idle"));
    assert!(machine.is_transitioning());

    let text = machine.try_to_text().unwrap();
    assert!(text.starts_with(&format!("{STATE_MACHINE_HEADER}\n")));
    assert!(text.contains("clip_begin\n"));
    assert!(text.contains("trigger \"queued\"\n"));
    assert!(text.contains("current \"run\"\n"));
    assert!(text.contains("previous \"idle\"\n"));
    assert!(text.contains("player paused false\n"));
    assert!(text.contains("layer active "));
    assert!(text.contains("layer outgoing "));
    assert!(text.ends_with('\n'));

    let mut restored = AnimationStateMachine::from_text(&text).unwrap();
    assert_eq!(restored, machine);
    assert_eq!(restored.to_text(), text);
    assert_eq!(
        AnimationStateMachine::from_text(text.strip_suffix('\n').unwrap()).unwrap(),
        machine
    );
    // Observable runtime state matches.
    assert_eq!(restored.current_state(), machine.current_state());
    assert_eq!(restored.previous_state(), machine.previous_state());
    assert_eq!(restored.active_clip(), machine.active_clip());
    assert_eq!(restored.state_time_ns(), machine.state_time_ns());
    assert_eq!(restored.fired_markers(), machine.fired_markers());
    assert_eq!(restored.is_transitioning(), machine.is_transitioning());
    assert_eq!(restored.player_state(), machine.player_state());
    assert_eq!(restored.parameters(), machine.parameters());
    assert_eq!(restored.pending_triggers(), machine.pending_triggers());

    // Both continue through fade completion, state time, trigger transitions
    // and marker firing with byte-identical snapshots at every step.
    for dt in [100u64, 250, 400, 700, 1_000, 2_500] {
        let original_report = machine.advance(dt);
        let restored_report = restored.advance(dt);
        assert_eq!(original_report, restored_report, "dt {dt}");
        assert_eq!(restored.to_text(), machine.to_text(), "dt {dt}");
    }
}

#[test]
fn empty_once_and_pingpong_machines_roundtrip() {
    // Empty machine.
    let empty = AnimationStateMachine::new();
    let text = empty.to_text();
    assert!(text.starts_with(STATE_MACHINE_HEADER));
    assert!(text.contains("current none\n"));
    assert!(text.contains("previous none\n"));
    let parsed = AnimationStateMachine::from_text(&text).unwrap();
    assert_eq!(parsed, empty);
    assert_eq!(parsed.to_text(), text);

    // Once clip: advance near the end, serialize, finish playback on both.
    let mut once = AnimationStateMachine::new();
    let clip = AnimationClip::new(
        "blink",
        1_000,
        vec![Track::new(
            TrackTarget::new(id(1), TrackProperty::Translation),
            vec![Keyframe::new(
                0,
                KeyframeValue::Vec3i([7, 0, 0]),
                Interpolation::Step,
            )],
        )],
        Vec::new(),
    )
    .unwrap();
    once.add_clip(clip);
    once.add_state("blinking", "blink", LoopMode::Once, Q16_ONE)
        .unwrap();
    once.advance(400);
    let text = once.to_text();
    let mut restored = AnimationStateMachine::from_text(&text).unwrap();
    assert_eq!(restored, once);
    assert_eq!(restored.to_text(), text);
    let original_report = once.advance(700);
    let restored_report = restored.advance(700);
    assert_eq!(original_report, restored_report);
    assert_eq!(restored.to_text(), once.to_text());
    // Once playback at the end keeps the final state text stable on both.
    assert_eq!(once.advance(500).current_state, Some("blinking".to_owned()));
    assert_eq!(restored.advance(500), once.advance(0));

    // PingPong state with a paused-independent running clock.
    let mut pingpong = AnimationStateMachine::new();
    pingpong.add_clip(constant_clip("pp", 9, vec![Marker::new(0, "start")]));
    pingpong
        .add_state("sway", "pp", LoopMode::PingPong, Q16_ONE)
        .unwrap();
    let report = pingpong.advance(250);
    assert!(report.fired_markers.iter().any(|m| m.name == "start"));
    let text = pingpong.to_text();
    let mut restored = AnimationStateMachine::from_text(&text).unwrap();
    assert_eq!(restored, pingpong);
    assert_eq!(restored.to_text(), text);
    for dt in [100u64, 600, 1_200] {
        assert_eq!(pingpong.advance(dt), restored.advance(dt));
        assert_eq!(restored.to_text(), pingpong.to_text());
    }
}

#[test]
fn malformed_snapshots_are_rejected() {
    let machine = rich_machine();
    let mut machine = machine;
    machine.advance(350);
    let good = machine.to_text();

    let bad_documents: Vec<String> = vec![
        String::new(),
        "trit-anim-sm 2\n".to_owned(),
        // Unknown clip in a state line.
        good.replacen("state \"idle\" \"a\"", "state \"idle\" \"ghost\"", 1),
        // Unknown state target in a transition.
        good.replacen("to \"run\"\n", "to \"ghost\"\n", 1),
        // Non-canonical condition float.
        good.replacen(
            "condition float_gt \"speed\" 0.25",
            "condition float_gt \"speed\" 0.250",
            1,
        ),
        // Unordered state names.
        good.replacen("state \"idle\" \"a\"", "state \"zz\" \"a\"", 1),
        // Duplicate transition ids.
        good.replacen("transition 1\n", "transition 0\n", 1),
        // Missing transition end.
        good.replacen(
            "condition exit_time 500\nend\n",
            "condition exit_time 500\n",
            1,
        ),
        // Trailing garbage.
        format!("{good}junk\n"),
        // Missing clip block terminator.
        good.replacen("clip_end\n", "", 1),
        // Non-canonical active_duration.
        good.replacen("active_duration_ns 1000", "active_duration_ns 01000", 1),
        // Invalid exit-time threshold.
        good.replacen("condition exit_time 500", "condition exit_time 1001", 1),
        // Wrong player line.
        good.replacen("player paused false", "player paused maybe", 1),
    ];
    for (case, document) in bad_documents.into_iter().enumerate() {
        let error = AnimationStateMachine::from_text(&document)
            .expect_err(&format!("case {case} must be rejected:\n{document}"));
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "unexpected error {error:?} for:\n{document}"
        );
        assert!(!error.to_string().is_empty());
    }
}
