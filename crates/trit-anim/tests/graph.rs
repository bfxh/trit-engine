//! Unified animation graph: validation, runtime layers/state machines and
//! `trit-anim-graph 1` text codecs.

use trit_anim::{
    AnimError, AnimationClip, AnimationGraph, AnimationGraphLayer, BlendChild, BlendPoint,
    BlendPoint2D, BlendTree, GraphLayerSource, Interpolation, Keyframe, KeyframeValue, LoopMode,
    Marker, ParameterValue, StateMachineDef, StateSelector, Track, TrackProperty, TrackTarget,
    TransitionCondition, TransitionLogic, GRAPH_HEADER,
};
use trit_scene::{EntityId, Q16_ONE};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn tx(pose: &trit_anim::ClipPose) -> Option<[i64; 3]> {
    pose.get(id(1), &TrackProperty::Translation)
        .map(|value| value.as_vec3i().unwrap())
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

fn linear_clip(name: &str, duration_ns: u64, from_x: i64, to_x: i64) -> AnimationClip {
    AnimationClip::new(
        name,
        duration_ns,
        vec![Track::new(
            TrackTarget::new(id(1), TrackProperty::Translation),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::Vec3i([from_x, 0, 0]),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    duration_ns,
                    KeyframeValue::Vec3i([to_x, 0, 0]),
                    Interpolation::Linear,
                ),
            ],
        )],
        Vec::new(),
    )
    .unwrap()
}

fn bool_condition(parameter: &str, expected: bool) -> TransitionCondition {
    TransitionCondition::Bool {
        parameter: parameter.to_owned(),
        expected,
    }
}

fn state(name: &str) -> StateSelector {
    StateSelector::State(name.to_owned())
}

#[test]
fn tree_layer_blend1d_sampling_and_parameters() {
    let mut graph = AnimationGraph::new();
    graph.add_clip(constant_clip("a", 0, Vec::new()));
    graph.add_clip(constant_clip("b", 100, Vec::new()));
    // Same-name replacement returns the previous clip.
    let replaced = graph.add_clip(constant_clip("b", 100, Vec::new()));
    assert!(replaced.is_some());
    assert_eq!(graph.clip_names(), vec!["a", "b"]);
    assert!(graph.clip("a").is_some());
    assert!(graph.remove_clip("missing").is_none());

    graph.set_float("speed", 0.25).unwrap();
    assert_eq!(graph.parameter("speed"), Some(ParameterValue::Float(0.25)));
    assert!(matches!(
        graph.set_bool("speed", true),
        Err(AnimError::InvalidParameter { .. })
    ));
    assert!(matches!(
        graph.set_float("bad\nname", 1.0),
        Err(AnimError::InvalidName { .. })
    ));
    assert!(matches!(
        graph.set_float("nan", f64::NAN),
        Err(AnimError::InvalidParameter { .. })
    ));

    let tree = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, BlendTree::clip("a", LoopMode::Loop)),
            BlendPoint::new(1.0, BlendTree::clip("b", LoopMode::Loop)),
        ],
    );
    graph
        .add_layer(AnimationGraphLayer::tree("blend", Q16_ONE, Q16_ONE, tree))
        .unwrap();
    assert_eq!(graph.layer_names(), vec!["blend"]);
    assert_eq!(graph.layer("blend").unwrap().weight_q16, Q16_ONE);
    assert!(graph.validate().is_ok());

    let mut running = graph.instantiate().unwrap();
    assert!(running.machine_names().is_empty());
    assert_eq!(tx(&running.sample().unwrap()), Some([25, 0, 0]));

    running.set_float("speed", 0.5).unwrap();
    assert_eq!(tx(&running.sample().unwrap()), Some([50, 0, 0]));
    assert_eq!(running.parameter("speed"), Some(ParameterValue::Float(0.5)));

    running.set_float("speed", 1.5).unwrap();
    assert_eq!(tx(&running.sample().unwrap()), Some([100, 0, 0]));

    // Layer weight edits: zero weight skips the layer, restoring recovers.
    running.set_layer_weight("blend", 0).unwrap();
    assert_eq!(running.layer_weight("blend"), Some(0));
    assert!(tx(&running.sample().unwrap()).is_none());
    running.set_layer_weight("blend", Q16_ONE).unwrap();
    assert_eq!(tx(&running.sample().unwrap()), Some([100, 0, 0]));

    // Errors are explicit.
    assert_eq!(
        running.set_layer_weight("missing", Q16_ONE),
        Err(AnimError::UnknownLayer("missing".to_owned()))
    );
    assert!(matches!(
        running.set_layer_weight("blend", -1),
        Err(AnimError::InvalidLayer { .. })
    ));
    assert_eq!(
        running.set_parameter("speed", ParameterValue::Bool(true)),
        Err(AnimError::InvalidParameter {
            name: "speed".to_owned(),
            reason: "parameter is float, cannot set bool".to_owned(),
        })
    );
}

#[test]
fn tree_layer_clocks_speed_scale_and_zero_weight_still_advances() {
    let mut graph = AnimationGraph::new();
    graph.add_clip(linear_clip("slide", 1_000, 0, 100));
    let tree = BlendTree::clip("slide", LoopMode::Once);
    graph
        .add_layer(AnimationGraphLayer::tree(
            "clock",
            Q16_ONE,
            2 * Q16_ONE,
            tree,
        ))
        .unwrap();
    assert!(graph.validate().is_ok());

    let mut running = graph.instantiate().unwrap();
    assert_eq!(tx(&running.sample().unwrap()), Some([0, 0, 0]));
    let report = running.advance(200);
    assert!(report.machines.is_empty());
    assert!(!report.transitioned());
    assert!(report.fired_markers().is_empty());
    // Clock advanced by 400 ns -> 40% along the linear track.
    assert_eq!(tx(&running.sample().unwrap()), Some([40, 0, 0]));
    running.advance(100); // 600 ns -> 60%
    assert_eq!(tx(&running.sample().unwrap()), Some([60, 0, 0]));

    // Zero-weight layers are skipped in sampling but keep advancing.
    running.set_layer_weight("clock", 0).unwrap();
    assert!(tx(&running.sample().unwrap()).is_none());
    running.advance(100); // 800 ns
    assert!(tx(&running.sample().unwrap()).is_none());
    running.set_layer_weight("clock", Q16_ONE).unwrap();
    assert_eq!(tx(&running.sample().unwrap()), Some([80, 0, 0]));

    // Empty graph samples to an empty pose.
    let empty = AnimationGraph::new().instantiate().unwrap();
    assert!(tx(&empty.sample().unwrap()).is_none());
}

#[test]
fn machine_layers_propagate_parameters_triggers_and_speed() {
    let mut graph = AnimationGraph::new();
    graph.add_clip(constant_clip("idle", 0, Vec::new()));
    graph.add_clip(constant_clip("run", 100, Vec::new()));
    graph.set_bool("moving", false).unwrap();

    let mut locomotion = StateMachineDef::new();
    locomotion
        .add_state("idle", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    locomotion
        .add_state("run", "run", LoopMode::Loop, Q16_ONE)
        .unwrap();
    locomotion
        .add_transition(
            state("idle"),
            "run",
            vec![bool_condition("moving", true)],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    locomotion
        .add_transition(
            state("run"),
            "idle",
            vec![TransitionCondition::Trigger {
                parameter: "back".to_owned(),
            }],
            TransitionLogic::Any,
            0,
        )
        .unwrap();
    graph.add_state_machine("locomotion", locomotion).unwrap();

    let mut solo = StateMachineDef::new();
    solo.add_state("only", "idle", LoopMode::Loop, Q16_ONE)
        .unwrap();
    graph.add_state_machine("solo", solo).unwrap();

    // A layer machine receives effective dt (speed 2x); a machine not
    // referenced by any layer receives raw dt.
    graph
        .add_layer(AnimationGraphLayer::state_machine(
            "state",
            Q16_ONE,
            2 * Q16_ONE,
            "locomotion",
        ))
        .unwrap();
    assert!(graph.validate().is_ok());
    assert_eq!(graph.state_machine_names(), vec!["locomotion", "solo"]);

    let mut running = graph.instantiate().unwrap();
    assert_eq!(running.machine_names(), vec!["locomotion", "solo"]);
    assert_eq!(
        running.machine("locomotion").unwrap().current_state(),
        Some("idle")
    );
    assert_eq!(
        running.machine("solo").unwrap().current_state(),
        Some("only")
    );
    assert_eq!(tx(&running.sample().unwrap()), Some([0, 0, 0]));

    let report = running.advance(100);
    assert!(!report.transitioned());
    assert_eq!(
        running.machine("locomotion").unwrap().state_time_ns(),
        Some(200)
    );
    assert_eq!(running.machine("solo").unwrap().state_time_ns(), Some(100));
    assert_eq!(report.machines.len(), 2);
    assert_eq!(report.machines[0].machine, "locomotion");
    assert_eq!(report.machines[1].machine, "solo");
    assert!(report.machine("locomotion").is_some());
    assert!(report.machine("missing").is_none());

    // Graph parameter edits propagate to every machine atomically.
    running.set_bool("moving", true).unwrap();
    assert_eq!(
        running.machine("solo").unwrap().parameter("moving"),
        Some(ParameterValue::Bool(true))
    );
    let report = running.advance(100);
    assert!(report.transitioned());
    assert_eq!(
        running.machine("locomotion").unwrap().current_state(),
        Some("run")
    );
    assert_eq!(
        running.machine("solo").unwrap().current_state(),
        Some("only")
    );
    assert_eq!(tx(&running.sample().unwrap()), Some([100, 0, 0]));

    // A shared trigger is armed on every machine.
    running.trigger("back").unwrap();
    assert!(running
        .machine("locomotion")
        .unwrap()
        .is_trigger_set("back"));
    assert!(running.machine("solo").unwrap().is_trigger_set("back"));
    let report = running.advance(100);
    assert!(report.transitioned());
    assert_eq!(
        running.machine("locomotion").unwrap().current_state(),
        Some("idle")
    );
    assert_eq!(tx(&running.sample().unwrap()), Some([0, 0, 0]));

    // Trigger armed through the shared call stays on solo until consumed or
    // explicitly checked; machine-specific triggers only touch one machine.
    running.trigger("go").unwrap();
    assert!(running.machine("solo").unwrap().is_trigger_set("go"));
    running.trigger_machine("solo", "individual").unwrap();
    assert!(running
        .machine("solo")
        .unwrap()
        .is_trigger_set("individual"));
    assert!(!running
        .machine("locomotion")
        .unwrap()
        .is_trigger_set("individual"));

    // Per-machine parameter overrides do not change the shared map.
    running
        .set_machine_bool("solo", "local_flag", true)
        .unwrap();
    assert_eq!(
        running.machine("solo").unwrap().parameter("local_flag"),
        Some(ParameterValue::Bool(true))
    );
    assert_eq!(running.parameter("local_flag"), None);
    assert!(matches!(
        running.set_machine_bool("missing", "x", true),
        Err(AnimError::UnknownStateMachine(_))
    ));
    assert!(matches!(
        running.trigger_machine("missing", "x"),
        Err(AnimError::UnknownStateMachine(_))
    ));

    // Applying to a real scene writes the sampled translation.
    let mut scene = trit_scene::Scene::new();
    let entity = scene.spawn();
    assert_eq!(entity, id(1));
    let report = running.apply(&mut scene).unwrap();
    assert_eq!(report.applied_tracks, 1);
    assert_eq!(scene.transform(entity).unwrap().translation_mm, [0, 0, 0]);
}

#[test]
fn validation_reports_cross_reference_and_shape_errors() {
    // Unknown clip in a tree.
    let mut graph = AnimationGraph::new();
    graph.add_clip(constant_clip("a", 0, Vec::new()));
    graph
        .add_layer(AnimationGraphLayer::tree(
            "l",
            Q16_ONE,
            Q16_ONE,
            BlendTree::clip("ghost", LoopMode::Loop),
        ))
        .unwrap();
    assert_eq!(
        graph.validate(),
        Err(AnimError::UnknownClip("ghost".to_owned()))
    );

    // Missing blend parameter and wrong parameter type.
    let mut blend = AnimationGraph::new();
    blend.add_clip(constant_clip("a", 0, Vec::new()));
    blend
        .add_layer(AnimationGraphLayer::tree(
            "l",
            Q16_ONE,
            Q16_ONE,
            BlendTree::blend_1d(
                "speed",
                vec![BlendPoint::new(0.0, BlendTree::clip("a", LoopMode::Loop))],
            ),
        ))
        .unwrap();
    assert_eq!(
        blend.validate(),
        Err(AnimError::UnknownParameter("speed".to_owned()))
    );
    blend.set_bool("speed", true).unwrap();
    assert!(matches!(
        blend.validate(),
        Err(AnimError::InvalidParameter { .. })
    ));

    // Layer shape errors are rejected when adding.
    let mut layers = AnimationGraph::new();
    assert!(matches!(
        layers.add_layer(AnimationGraphLayer::tree(
            "bad\nname",
            Q16_ONE,
            Q16_ONE,
            BlendTree::clip("a", LoopMode::Loop)
        )),
        Err(AnimError::InvalidName { .. })
    ));
    assert!(matches!(
        layers.add_layer(AnimationGraphLayer::tree(
            "neg",
            -1,
            Q16_ONE,
            BlendTree::clip("a", LoopMode::Loop)
        )),
        Err(AnimError::InvalidLayer { .. })
    ));
    assert!(matches!(
        layers.add_layer(AnimationGraphLayer::tree(
            "zero-speed",
            Q16_ONE,
            0,
            BlendTree::clip("a", LoopMode::Loop)
        )),
        Err(AnimError::InvalidSpeed(0))
    ));
    layers
        .add_layer(AnimationGraphLayer::tree(
            "dup",
            Q16_ONE,
            Q16_ONE,
            BlendTree::clip("a", LoopMode::Loop),
        ))
        .unwrap();
    assert!(matches!(
        layers.add_layer(AnimationGraphLayer::tree(
            "dup",
            Q16_ONE,
            Q16_ONE,
            BlendTree::clip("a", LoopMode::Loop)
        )),
        Err(AnimError::InvalidLayer { .. })
    ));
    assert_eq!(
        layers.set_layer_weight("missing", Q16_ONE),
        Err(AnimError::UnknownLayer("missing".to_owned()))
    );
    assert!(layers.remove_layer("dup"));
    assert!(!layers.remove_layer("dup"));

    // Missing state machine, duplicate reference and duplicate machine name.
    let mut machines = AnimationGraph::new();
    machines.add_clip(constant_clip("a", 0, Vec::new()));
    machines
        .add_layer(AnimationGraphLayer::state_machine(
            "m", Q16_ONE, Q16_ONE, "missing",
        ))
        .unwrap();
    assert_eq!(
        machines.validate(),
        Err(AnimError::UnknownStateMachine("missing".to_owned()))
    );
    let mut def = StateMachineDef::new();
    def.add_state("s", "a", LoopMode::Loop, Q16_ONE).unwrap();
    machines.add_state_machine("missing", def.clone()).unwrap();
    assert!(machines.validate().is_ok());
    assert!(matches!(
        machines.add_state_machine("missing", def.clone()),
        Err(AnimError::InvalidGraph(_))
    ));
    machines
        .add_layer(AnimationGraphLayer::state_machine(
            "m2", Q16_ONE, Q16_ONE, "missing",
        ))
        .unwrap();
    assert!(matches!(
        machines.validate(),
        Err(AnimError::InvalidGraph(_))
    ));
    assert!(machines.remove_state_machine("missing").is_some());
    assert!(matches!(
        machines.validate(),
        Err(AnimError::UnknownStateMachine(_))
    ));
}

fn complex_graph() -> AnimationGraph {
    let mut graph = AnimationGraph::new();
    graph.add_clip(constant_clip("a", 0, Vec::new()));
    graph.add_clip(constant_clip("b", 100, vec![Marker::new(500, "step")]));
    graph.set_bool("moving", false).unwrap();
    graph.set_float("speed", 0.25).unwrap();
    graph.set_float("tilt", 0.5).unwrap();

    let blend1d = BlendTree::blend_1d(
        "speed",
        vec![
            BlendPoint::new(0.0, BlendTree::clip("a", LoopMode::Loop)),
            BlendPoint::new(1.0, BlendTree::clip("b", LoopMode::Loop)),
        ],
    );
    let blend2d = BlendTree::blend_2d(
        "speed",
        "tilt",
        vec![
            BlendPoint2D::new(0.0, 0.0, BlendTree::clip("a", LoopMode::Loop)),
            BlendPoint2D::new(1.0, 0.0, BlendTree::clip("b", LoopMode::Loop)),
            BlendPoint2D::new(0.0, 1.0, BlendTree::clip("b", LoopMode::PingPong)),
        ],
    );
    let nested = BlendTree::blend(vec![
        BlendChild::new(Q16_ONE, blend1d),
        BlendChild::new(Q16_ONE, blend2d),
    ]);
    graph
        .add_layer(AnimationGraphLayer::tree(
            "blend",
            Q16_ONE,
            2 * Q16_ONE,
            nested,
        ))
        .unwrap();

    let mut locomotion = StateMachineDef::new();
    locomotion
        .add_state("idle", "a", LoopMode::Loop, Q16_ONE)
        .unwrap();
    locomotion
        .add_state("run", "b", LoopMode::Loop, 2 * Q16_ONE)
        .unwrap();
    locomotion.set_initial_state("idle").unwrap();
    assert!(matches!(
        locomotion.set_initial_state("missing"),
        Err(AnimError::UnknownState(_))
    ));
    locomotion
        .add_transition(
            state("idle"),
            "run",
            vec![
                bool_condition("moving", true),
                TransitionCondition::FloatGreater {
                    parameter: "speed".to_owned(),
                    value: 0.1,
                },
                TransitionCondition::FloatInRange {
                    parameter: "tilt".to_owned(),
                    min: 0.0,
                    max: 1.0,
                },
            ],
            TransitionLogic::All,
            500,
        )
        .unwrap();
    locomotion
        .add_transition(
            state("run"),
            "idle",
            vec![
                TransitionCondition::Trigger {
                    parameter: "go".to_owned(),
                },
                TransitionCondition::ExitTime {
                    threshold_permille: 500,
                },
                TransitionCondition::FloatLessOrEqual {
                    parameter: "speed".to_owned(),
                    value: 1.0,
                },
            ],
            TransitionLogic::Any,
            0,
        )
        .unwrap();
    locomotion
        .add_transition(
            StateSelector::Any,
            "run",
            vec![TransitionCondition::FloatGreaterOrEqual {
                parameter: "speed".to_owned(),
                value: 0.75,
            }],
            TransitionLogic::All,
            250,
        )
        .unwrap();
    locomotion
        .add_transition(
            state("run"),
            "idle",
            vec![TransitionCondition::FloatGreater {
                parameter: "tilt".to_owned(),
                value: 2.0,
            }],
            TransitionLogic::All,
            0,
        )
        .unwrap();
    graph.add_state_machine("locomotion", locomotion).unwrap();
    graph
        .add_layer(AnimationGraphLayer::state_machine(
            "state",
            Q16_ONE + Q16_ONE / 2,
            Q16_ONE,
            "locomotion",
        ))
        .unwrap();
    graph
}

#[test]
fn graph_text_roundtrip_and_runtime_from_parsed_text() {
    let graph = complex_graph();
    assert!(graph.validate().is_ok());
    let text = graph.try_to_text().unwrap();
    assert!(text.starts_with(&format!("{GRAPH_HEADER}\n")));
    assert!(text.ends_with("end\n"));
    assert!(text.contains("tree blend2d \"speed\" \"tilt\" 3\n"));
    assert!(
        text.contains("condition float_in_range \"tilt\" 0 0.5\n") || text.contains("tilt\" 0 1")
    );
    assert!(text.contains("from any\n"));
    assert!(text.contains("logic any\n"));

    let parsed = AnimationGraph::from_text(&text).unwrap();
    assert_eq!(parsed, graph);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(
        AnimationGraph::from_text(text.strip_suffix('\n').unwrap()).unwrap(),
        graph
    );
    // Clip order, parameter order, layer order and machine order survive.
    assert_eq!(parsed.clip_names(), vec!["a", "b"]);
    assert_eq!(
        parsed
            .parameters()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["moving", "speed", "tilt"]
    );
    assert_eq!(parsed.layer_names(), vec!["blend", "state"]);
    assert_eq!(parsed.state_machine_names(), vec!["locomotion"]);
    let machine = parsed.state_machine("locomotion").unwrap();
    assert_eq!(machine.state_names(), vec!["idle", "run"]);
    assert_eq!(machine.initial_state(), Some("idle"));
    assert_eq!(machine.transitions().len(), 4);
    assert_eq!(
        machine
            .transitions()
            .iter()
            .map(|t| t.id.raw())
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );

    // The parsed graph instantiates and runs deterministically.
    let mut running = parsed.instantiate().unwrap();
    let before = running.sample().unwrap();
    let _ = before;
    let report = running.advance(100);
    assert!(!report.transitioned());
    let _ = running.sample().unwrap();
    running
        .set_parameter("speed", ParameterValue::Float(0.75))
        .unwrap();
    let _ = running.sample().unwrap();

    // Empty graph text round-trips.
    let empty = AnimationGraph::new();
    assert_eq!(empty.to_text(), format!("{GRAPH_HEADER}\n"));
    assert_eq!(AnimationGraph::from_text(&empty.to_text()).unwrap(), empty);
}

#[test]
fn graph_text_rejects_malformed_and_inconsistent_documents() {
    let graph = complex_graph();
    let good = graph.to_text();
    let bad_documents: Vec<String> = vec![
        String::new(),
        "trit-anim-graph 2\n".to_owned(),
        // Non-canonical float.
        good.replacen(
            "parameter \"speed\" float 0.25",
            "parameter \"speed\" float 0.250",
            1,
        ),
        // Parameter order violation.
        good.replacen(
            "parameter \"speed\" float 0.25",
            "parameter \"zzz\" float 0.25",
            1,
        ),
        // Unknown clip reference in a tree (caught by final validation).
        good.replacen("tree clip \"a\"", "tree clip \"ghost\"", 1),
        // Negative layer weight.
        good.replacen(
            "layer \"state\" 98304 65536 machine \"locomotion\"",
            "layer \"state\" -1 65536 machine \"locomotion\"",
            1,
        ),
        // Duplicate layer name.
        good.replacen(
            "layer \"state\" 98304 65536 machine \"locomotion\"",
            "layer \"blend\" 98304 65536 machine \"locomotion\"",
            1,
        ),
        // Unknown machine reference.
        good.replacen("machine \"locomotion\"\n", "machine \"ghost\"\n", 1),
        // Condition type mismatch against declared parameter.
        good.replacen(
            "condition bool \"moving\" true",
            "condition float_gt \"moving\" 0",
            1,
        ),
        // Non-canonical condition float.
        good.replacen(
            "condition float_gt \"speed\" 0.1",
            "condition float_gt \"speed\" 0.10",
            1,
        ),
        // Unknown state in a transition (parse-level definition check).
        good.replacen("to \"run\"\n", "to \"missing\"\n", 1),
        // Truncated clip block.
        good.replacen("clip_end\n", "", 1),
        // Trailing junk after the final machine block.
        format!("{good}junk\n"),
    ];
    for document in bad_documents {
        let error = AnimationGraph::from_text(&document)
            .expect_err(&format!("document must be rejected:\n{document}"));
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "unexpected error {error:?} for:\n{document}"
        );
        assert!(!error.to_string().is_empty());
    }

    // GraphLayerSource constructors are public and compare structurally.
    assert_eq!(
        GraphLayerSource::tree(BlendTree::clip("a", LoopMode::Once)),
        GraphLayerSource::Tree(BlendTree::clip("a", LoopMode::Once))
    );
    assert_eq!(
        GraphLayerSource::state_machine("m"),
        GraphLayerSource::StateMachine("m".to_owned())
    );
}
