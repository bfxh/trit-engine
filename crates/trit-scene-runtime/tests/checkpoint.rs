//! Integration tests for deterministic runtime checkpoints: capture, text
//! roundtrip, strict parsing, restore atomicity and deterministic continuation.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use trit_scene::{ComponentValue, EntityId, Scene, Transform};
use trit_scene_runtime::{
    EventFilter, EventRecord, Events, SceneChanges, SceneRuntime, SceneRuntimeCheckpoint,
    SceneRuntimeError, SimTime, Stage, SubscriptionId, SystemContext, SystemError, Timer,
    CHECKPOINT_HEADER, MAX_CHECKPOINT_BYTES,
};

const DT: u64 = 100;

fn sample_runtime() -> SceneRuntime {
    let mut scene = Scene::new();
    let root = scene.spawn_named("root").unwrap();
    scene
        .set_component(
            root,
            "render.asset",
            ComponentValue::Text("hero \"mesh\"\n".to_owned()),
        )
        .unwrap();
    let mut nested_map = BTreeMap::new();
    nested_map.insert("alpha".to_owned(), ComponentValue::Int(-5));
    nested_map.insert(
        "beta".to_owned(),
        ComponentValue::List(vec![ComponentValue::Bool(true), ComponentValue::Null]),
    );
    scene
        .set_component(root, "nested", ComponentValue::Map(nested_map))
        .unwrap();
    scene
        .set_transform(root, Transform::from_translation([10, 20, 30]))
        .unwrap();
    let child = scene.spawn_named("child").unwrap();
    scene
        .set_component(child, "hp", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_component(child, "speed", ComponentValue::Float(1.5))
        .unwrap();
    scene
        .set_transform(child, Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::with_events(scene, DT, Events::new(4).unwrap()).unwrap();
    runtime.resources_mut().insert("acc", 7i64).unwrap();
    runtime.resources_mut().insert("ratio", 0.5f64).unwrap();
    runtime.resources_mut().insert("flag", true).unwrap();
    runtime
        .resources_mut()
        .insert("nothing", ComponentValue::Null)
        .unwrap();
    runtime
        .resources_mut()
        .insert("offset", [1i64, -2, 3])
        .unwrap();
    runtime
        .resources_mut()
        .insert("title", "héllo \"world\"\n\\".to_owned())
        .unwrap();
    let mut inner = BTreeMap::new();
    inner.insert("k".to_owned(), ComponentValue::Text("v".to_owned()));
    runtime
        .resources_mut()
        .insert(
            "nested",
            ComponentValue::List(vec![ComponentValue::Int(1), ComponentValue::Map(inner)]),
        )
        .unwrap();

    runtime
        .timers_mut()
        .insert("a.repeat", Timer::repeating(150).unwrap())
        .unwrap();
    let mut once = Timer::once(250).unwrap();
    assert_eq!(once.tick(40), 0);
    runtime.timers_mut().insert("b.once", once).unwrap();
    let mut paused = Timer::repeating(80).unwrap();
    paused.pause();
    runtime.timers_mut().insert("c.paused", paused).unwrap();
    let mut done = Timer::once(50).unwrap();
    assert_eq!(done.tick(60), 1);
    runtime.timers_mut().insert("d.done", done).unwrap();

    let all_sub = runtime.events_mut().subscribe(EventFilter::All).unwrap();
    let name_sub = runtime
        .events_mut()
        .subscribe(EventFilter::name("hit").unwrap())
        .unwrap();
    assert_eq!(all_sub.get(), 1);
    assert_eq!(name_sub.get(), 2);
    runtime.events_mut().emit(0, "hit", 1i64).unwrap();
    runtime.events_mut().emit(0, "miss", 2i64).unwrap();
    assert_eq!(runtime.events_mut().poll_events(all_sub).unwrap().len(), 2);
    runtime.events_mut().emit(1, "hit", 3i64).unwrap();
    runtime.events_mut().emit(1, "miss", 4i64).unwrap();
    runtime.events_mut().emit(1, "hit", 5i64).unwrap();

    let report = runtime.advance(DT + 40, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(runtime.accumulator_ns(), 40);
    let report = runtime.advance(250, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 1);
    assert_eq!(report.accumulator_ns, 90);
    assert_eq!(runtime.accumulator_ns(), 90);
    assert_eq!(runtime.dropped_steps(), 1);
    assert_eq!(runtime.time().tick, 2);
    runtime
}

fn replace(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "baseline checkpoint missing {from:?}");
    text.replacen(from, to, 1)
}

fn scene_parts(text: &str) -> (&str, String) {
    let index = text
        .find("\nscene_bytes ")
        .expect("checkpoint has a scene block");
    (&text[..index + 1], text[index + 1..].to_owned())
}

fn replace_scene_block(text: &str, new_scene: &str) -> String {
    let (head, _) = scene_parts(text);
    format!("{head}scene_bytes {}\n{new_scene}", new_scene.len())
}

fn assert_invalid(text: &str, label: &str) {
    match SceneRuntimeCheckpoint::from_text(text) {
        Err(SceneRuntimeError::InvalidCheckpoint(message)) => {
            assert!(
                !message.is_empty(),
                "invalid checkpoint error must describe {label}"
            );
        }
        other => panic!("expected InvalidCheckpoint for {label}, got {other:?}"),
    }
}

#[test]
fn checkpoint_roundtrip_text_is_byte_stable_and_deterministic() {
    let runtime = sample_runtime();
    let checkpoint = runtime.checkpoint().unwrap();
    let text = checkpoint.to_text();
    assert!(text.starts_with(CHECKPOINT_HEADER));
    assert!(text.ends_with('\n'));
    assert_eq!(checkpoint.try_to_text().unwrap(), text);
    assert_eq!(checkpoint.to_text(), text);

    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(
        SceneRuntimeCheckpoint::from_text(&parsed.to_text()).unwrap(),
        checkpoint
    );
    assert_eq!(parsed.scene_text(), checkpoint.scene_text());
    assert_eq!(parsed.resources(), checkpoint.resources());
    assert_eq!(parsed.events(), checkpoint.events());
    assert_eq!(parsed.timers(), checkpoint.timers());
    assert_eq!(parsed.time(), checkpoint.time());
    assert_eq!(parsed.accumulator_ns(), checkpoint.accumulator_ns());
    assert_eq!(parsed.dropped_steps(), checkpoint.dropped_steps());
    assert_eq!(checkpoint.clone(), checkpoint);
    assert!(format!("{checkpoint:?}").contains("SceneRuntimeCheckpoint"));

    // Two independently constructed identical runtimes produce identical
    // checkpoints and byte-identical text.
    let other = sample_runtime();
    let other_checkpoint = other.checkpoint().unwrap();
    assert_eq!(other_checkpoint, checkpoint);
    assert_eq!(other_checkpoint.to_text(), text);
}

#[test]
fn checkpoint_accessors_match_runtime_and_excluded_state_resets() {
    let source = sample_runtime();
    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(checkpoint.scene_text(), source.scene().to_text());
    assert_eq!(checkpoint.resources(), source.resources());
    assert_eq!(checkpoint.events(), source.events());
    assert_eq!(checkpoint.timers(), source.timers());
    assert_eq!(checkpoint.time(), source.time());
    assert_eq!(checkpoint.fixed_dt_ns(), DT);
    assert_eq!(checkpoint.accumulator_ns(), 90);
    assert_eq!(checkpoint.dropped_steps(), 1);
    assert_eq!(checkpoint.time().tick, 2);
    assert_eq!(checkpoint.time().elapsed_ns, 200);
    assert_eq!(checkpoint.events().subscriptions_len(), 2);
    assert_eq!(
        checkpoint
            .events()
            .missed_events(SubscriptionId::new(2).unwrap()),
        Some(1)
    );

    // Destination has unrelated state, a system with private state, a pending
    // report and a change report.
    let counter = Rc::new(Cell::new(0u32));
    let counter_state = Rc::clone(&counter);
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    dest.scene_mut().spawn_named("stale").unwrap();
    dest.resources_mut().insert("stale", 1i64).unwrap();
    dest.schedule_mut()
        .add_system(
            Stage::Update,
            "counter",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let count = counter_state.get() + 1;
                    counter_state.set(count);
                    ctx.resources.insert("counter", i64::from(count))?;
                    let _ = ctx.scene.spawn_named("marker")?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    let report = dest.step().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(counter.get(), 1);
    assert!(dest.last_report().is_some());
    assert_eq!(dest.changes().tick, 1);
    assert_eq!(dest.changes().spawned, vec![EntityId(2)]);
    assert_eq!(dest.resources().get_i64("counter"), Some(1));
    assert_eq!(dest.resources().get_i64("stale"), Some(1));
    assert!(dest.events().is_empty());

    dest.restore_checkpoint(&checkpoint).unwrap();
    // Schedule and system state stay untouched.
    assert_eq!(counter.get(), 1);
    assert!(dest.schedule().contains("counter"));
    assert_eq!(dest.last_report(), None);
    assert_eq!(dest.changes(), &SceneChanges::empty(2));
    assert!(dest.changes().is_empty());
    // Persistent state was replaced by the checkpoint.
    assert_eq!(dest.scene(), source.scene());
    assert_eq!(dest.resources(), source.resources());
    assert_eq!(dest.events(), source.events());
    assert_eq!(dest.timers(), source.timers());
    assert_eq!(dest.time(), source.time());
    assert_eq!(dest.accumulator_ns(), 90);
    assert_eq!(dest.dropped_steps(), 1);
    assert_eq!(dest.scene().name(EntityId(1)), Some("root"));
    assert_eq!(dest.scene().name(EntityId(2)), Some("child"));
    assert!(!dest.resources().contains("counter"));
    assert!(!dest.resources().contains("stale"));

    // Subscriptions were restored with their cursors, missed counters and the
    // retained queue: the name filter missed the evicted first "hit".
    let name_sub = SubscriptionId::new(2).unwrap();
    assert_eq!(dest.events().missed_events(name_sub), Some(1));
    let polled = dest.events_mut().poll_events(name_sub).unwrap();
    assert_eq!(
        polled,
        vec![
            EventRecord {
                tick: 1,
                name: "hit".to_owned(),
                payload: ComponentValue::Int(3),
            },
            EventRecord {
                tick: 1,
                name: "hit".to_owned(),
                payload: ComponentValue::Int(5),
            },
        ]
    );
    assert_eq!(dest.events().missed_events(name_sub), Some(1));
    assert!(dest.events_mut().poll_events(name_sub).unwrap().is_empty());
    // The all-events subscription had read up to seq 2; it now reads the rest.
    let all_sub = SubscriptionId::new(1).unwrap();
    let polled = dest.events_mut().poll_events(all_sub).unwrap();
    assert_eq!(polled.len(), 3);
    assert_eq!(
        polled
            .iter()
            .map(|record| record.name.as_str())
            .collect::<Vec<_>>(),
        vec!["hit", "miss", "hit"]
    );

    // Continue running: the counter system picks up from the restored clock
    // and its own state continues at 2.
    let report = dest.step().unwrap();
    assert_eq!(counter.get(), 2);
    assert_eq!(report.tick, 3);
    assert_eq!(report.commands_applied, 0);
    assert_eq!(dest.resources().get_i64("counter"), Some(2));
    assert_eq!(dest.resources().get_i64("acc"), Some(7));
    assert_eq!(dest.scene().name(EntityId(3)), Some("marker"));
    assert_eq!(dest.changes().tick, 3);
    assert_eq!(dest.changes().spawned, vec![EntityId(3)]);
    // Restored timers were ticked by the new step.
    assert_eq!(dest.timers().get("a.repeat").unwrap().times_finished(), 2);
    // source was not mutated by checkpointing.
    assert_eq!(source.timers().get("a.repeat").unwrap().times_finished(), 1);
    assert_eq!(source.time().tick, 2);
}

fn add_continuation_system(runtime: &mut SceneRuntime) {
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "continue",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = i64::try_from(ctx.time.tick).unwrap();
                    let pending = ctx.commands.spawn(
                        Some(format!("t{tick}")),
                        None,
                        Some(Transform::from_translation([tick, 0, 0])),
                    )?;
                    ctx.commands.set_component(pending, "tick", tick)?;
                    ctx.resources.insert("last.tick", tick)?;
                    ctx.emit("step.event", tick)?;
                    Ok(())
                },
            ),
        )
        .unwrap();
}

#[test]
fn restored_runtimes_continue_deterministically() {
    let source = sample_runtime();
    let checkpoint = source.checkpoint().unwrap();
    let mut first = SceneRuntime::new(Scene::new(), DT).unwrap();
    let mut second = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_continuation_system(&mut first);
    add_continuation_system(&mut second);
    first.restore_checkpoint(&checkpoint).unwrap();
    second.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(first.scene(), second.scene());

    for round in 0..4u64 {
        let left = first.step().unwrap();
        let right = second.step().unwrap();
        assert_eq!(left, right);
        assert_eq!(left.tick, 3 + round);
        assert_eq!(first.scene(), second.scene());
        assert_eq!(first.resources(), second.resources());
        assert_eq!(first.events(), second.events());
        assert_eq!(first.timers(), second.timers());
        assert_eq!(first.changes(), second.changes());
        assert_eq!(first.time(), second.time());
    }
    assert_eq!(first.time().tick, 6);
    assert_eq!(first.resources().get_i64("acc"), Some(7));
    assert_eq!(first.resources().get_i64("last.tick"), Some(5));
    assert!(first.scene().name(EntityId(3)).is_some());
    // The checkpoint source was not mutated.
    assert_eq!(source.time().tick, 2);
    assert_eq!(source.resources().get_i64("last.tick"), None);
}

#[test]
fn restore_checkpoint_rejects_fixed_step_mismatch_without_mutation() {
    let mut source = SceneRuntime::new(Scene::new(), 20).unwrap();
    source.resources_mut().insert("x", 1i64).unwrap();
    source.events_mut().emit(0, "e", 1i64).unwrap();
    source.events_mut().subscribe(EventFilter::All).unwrap();
    source
        .timers_mut()
        .insert("t", Timer::repeating(20).unwrap())
        .unwrap();
    let report = source.advance(70, 5).unwrap();
    assert_eq!(report.steps_run, 3);
    assert_eq!(report.accumulator_ns, 10);
    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(checkpoint.fixed_dt_ns(), 20);

    let mut dest = SceneRuntime::new(Scene::new(), 10).unwrap();
    dest.scene_mut().spawn_named("keep").unwrap();
    dest.resources_mut().insert("keep", 2i64).unwrap();
    dest.events_mut().emit(0, "keep", 1i64).unwrap();
    dest.timers_mut()
        .insert("keep.timer", Timer::once(5).unwrap())
        .unwrap();
    dest.schedule_mut()
        .add_system(
            Stage::Last,
            "touch",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let _ = ctx.scene.spawn_named("changed")?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    dest.advance(25, 2).unwrap();

    let scene_before = dest.scene().clone();
    let resources_before = dest.resources().clone();
    let events_before = dest.events().clone();
    let timers_before = dest.timers().clone();
    let time_before = dest.time();
    let accumulator_before = dest.accumulator_ns();
    let dropped_before = dest.dropped_steps();
    let report_before = dest.last_report();
    let changes_before = dest.changes().clone();
    assert!(report_before.is_some());
    assert!(!changes_before.is_empty());

    let error = dest.restore_checkpoint(&checkpoint).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::CheckpointFixedStepMismatch {
            expected: 10,
            found: 20,
        }
    );
    let message = error.to_string();
    assert!(message.contains("10"));
    assert!(message.contains("20"));
    assert!(message.contains("fixed step"));

    assert_eq!(dest.scene(), &scene_before);
    assert_eq!(dest.resources(), &resources_before);
    assert_eq!(dest.events(), &events_before);
    assert_eq!(dest.timers(), &timers_before);
    assert_eq!(dest.time(), time_before);
    assert_eq!(dest.accumulator_ns(), accumulator_before);
    assert_eq!(dest.dropped_steps(), dropped_before);
    assert_eq!(dest.last_report(), report_before);
    assert_eq!(dest.changes(), &changes_before);
}

#[test]
fn checkpoint_capture_rejects_accumulator_not_below_fixed_step() {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    runtime.advance(150, 5).unwrap();
    assert_eq!(runtime.accumulator_ns(), 50);
    // Lowering fixed_dt_ns does not rescale the existing remainder.
    runtime
        .set_time(SimTime {
            tick: 1,
            elapsed_ns: 100,
            delta_ns: 20,
            fixed_dt_ns: 20,
        })
        .unwrap();
    let error = runtime.checkpoint().unwrap_err();
    assert!(matches!(error, SceneRuntimeError::InvalidCheckpoint(_)));
    assert!(error.to_string().contains("accumulator_ns"));

    runtime.reset_accumulator();
    let checkpoint = runtime.checkpoint().unwrap();
    assert_eq!(checkpoint.accumulator_ns(), 0);
    assert_eq!(checkpoint.fixed_dt_ns(), 20);
    let mut restored = SceneRuntime::new(Scene::new(), 20).unwrap();
    restored.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(restored.accumulator_ns(), 0);
    assert_eq!(restored.fixed_dt_ns(), 20);
}

#[test]
fn checkpoint_text_roundtrips_special_component_values() {
    let mut scene = Scene::new();
    let e = scene.spawn_named("values").unwrap();
    scene
        .set_component(
            e,
            "special",
            ComponentValue::Text("日本語 🚀 \u{7f} \u{0} \r\n\t\"\\".to_owned()),
        )
        .unwrap();
    scene
        .set_component(e, "negzero", ComponentValue::Float(-0.0))
        .unwrap();
    scene
        .set_component(e, "negative", ComponentValue::Float(-2.25))
        .unwrap();
    scene
        .set_component(e, "huge", ComponentValue::Float(1.0e300))
        .unwrap();
    scene
        .set_component(e, "tiny", ComponentValue::Float(1.0e-7))
        .unwrap();
    let mut map = BTreeMap::new();
    map.insert("empty".to_owned(), ComponentValue::List(Vec::new()));
    map.insert("空".to_owned(), ComponentValue::Map(BTreeMap::new()));
    map.insert(
        "nested".to_owned(),
        ComponentValue::Vec3i([i64::MIN, 0, i64::MAX]),
    );
    scene
        .set_component(e, "collection", ComponentValue::Map(map))
        .unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::new(scene, 1).unwrap();
    runtime
        .resources_mut()
        .insert("negzero", ComponentValue::Float(-0.0))
        .unwrap();
    runtime
        .resources_mut()
        .insert("huge", ComponentValue::Float(1.0e300))
        .unwrap();
    runtime
        .resources_mut()
        .insert("text", "line1\nline2\t\u{1}\u{7f}\"\\🚀".to_owned())
        .unwrap();
    runtime
        .resources_mut()
        .insert("empty.list", ComponentValue::List(Vec::new()))
        .unwrap();
    runtime
        .resources_mut()
        .insert("empty.map", ComponentValue::Map(BTreeMap::new()))
        .unwrap();

    let checkpoint = runtime.checkpoint().unwrap();
    let text = checkpoint.to_text();
    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(parsed.resources(), runtime.resources());
    assert_eq!(
        parsed.resources().get("negzero"),
        Some(&ComponentValue::Float(-0.0))
    );
    assert_eq!(
        parsed
            .resources()
            .get("text")
            .and_then(ComponentValue::as_str),
        Some("line1\nline2\t\u{1}\u{7f}\"\\🚀")
    );
    assert!(text.contains("negzero float:-0"));
    assert!(text.contains("\\u{1}"));
    assert!(text.contains("\\n"));
}

#[test]
fn checkpoint_text_rejects_bad_header_fields_ordering_and_trailing_data() {
    let baseline = sample_runtime().checkpoint().unwrap().to_text();
    assert!(SceneRuntimeCheckpoint::from_text(&baseline).is_ok());

    assert_invalid("", "empty input");
    assert_invalid(
        &replace(
            &baseline,
            CHECKPOINT_HEADER,
            "trit-scene-runtime-checkpoint 2",
        ),
        "wrong version",
    );
    assert_invalid(
        &replace(
            &baseline,
            CHECKPOINT_HEADER,
            "trit-scene-runtime-checkpoint 1 ",
        ),
        "header trailing space",
    );
    assert_invalid(
        &replace(
            &baseline,
            "accumulator_ns 90\ndropped_steps 1\n",
            "dropped_steps 1\naccumulator_ns 90\n",
        ),
        "out-of-order fields",
    );
    assert_invalid(
        &replace(
            &baseline,
            "accumulator_ns 90\n",
            "accumulator_ns 90\naccumulator_ns 90\n",
        ),
        "duplicate field",
    );
    assert_invalid(
        &replace(&baseline, "dropped_steps 1\n", ""),
        "missing dropped_steps",
    );
    assert_invalid(
        &replace(&baseline, "accumulator_ns 90\n", ""),
        "missing accumulator_ns",
    );
    assert_invalid(
        &replace(&baseline, "accumulator_ns 90", "accumulator_ns 090"),
        "non-canonical accumulator",
    );
    assert_invalid(
        &replace(&baseline, "accumulator_ns 90", "accumulator_ns +90"),
        "sign on accumulator",
    );
    assert_invalid(
        &replace(&baseline, "time 2 200 100 100", "time 2 200 100"),
        "time missing token",
    );
    assert_invalid(
        &replace(&baseline, "time 2 200 100 100", "time 2 200 100 100 0"),
        "time extra token",
    );
    assert_invalid(
        &replace(&baseline, "time 2 200 100 100", "time 2 200 90 100"),
        "time delta mismatch",
    );
    assert_invalid(
        &replace(&baseline, "time 2 200 100 100", "time 2 200 100 0"),
        "zero fixed step",
    );
    assert_invalid(
        &replace(
            &baseline,
            "time 2 200 100 100",
            "time 2 200 1000000001 1000000001",
        ),
        "fixed step too large",
    );
    assert_invalid(
        &replace(&baseline, "accumulator_ns 90", "accumulator_ns 100"),
        "accumulator reaches fixed step",
    );
    assert_invalid(
        &replace(&baseline, "accumulator_ns 90", "accumulator_ns 190"),
        "accumulator above fixed step",
    );
    assert_invalid(
        &replace(&baseline, "resources 7\n", ""),
        "missing resources header",
    );
    assert_invalid(
        &replace(&baseline, "resources 7\n", "resources 7\nresources 7\n"),
        "duplicate resources header",
    );
    assert_invalid(&replace(&baseline, "\n", "\r\n"), "raw carriage return");
    // Truncated documents.
    for cut in [1usize, 5, 20, 100] {
        let truncated = &baseline[..baseline.len() - cut];
        assert_invalid(truncated, "truncated document");
    }
    let header_end = baseline.find('\n').unwrap() + 1;
    assert_invalid(&baseline[..header_end], "header only");
    // Missing final newline of embedded canonical scene text.
    assert_invalid(
        baseline.strip_suffix('\n').unwrap(),
        "missing final scene newline",
    );
    // Trailing data after the length-prefixed scene block.
    assert_invalid(&format!("{baseline}extra"), "trailing data in scene block");
    assert_invalid(&format!("{baseline}\n"), "trailing newline");
    assert_invalid(
        &replace(&baseline, "scene_bytes ", "scene_bytes 0\ntrailing\n"),
        "malformed scene block",
    );
    let (head, tail) = scene_parts(&baseline);
    let scene_len: usize = tail
        .strip_prefix("scene_bytes ")
        .and_then(|rest| rest.split_once('\n'))
        .map(|(len, _)| len.parse().unwrap())
        .unwrap();
    assert_invalid(
        &format!(
            "{head}scene_bytes {}\n{}",
            scene_len + 1,
            &tail[tail.find('\n').unwrap() + 1..]
        ),
        "scene length too large",
    );
    assert_invalid(
        &format!(
            "{head}scene_bytes {}\n{}",
            scene_len - 1,
            &tail[tail.find('\n').unwrap() + 1..]
        ),
        "scene length too small",
    );
    assert_invalid(&format!("{head}missing_scene_line\n"), "missing scene line");
}

#[test]
fn checkpoint_text_rejects_invalid_values_names_and_resources() {
    let baseline = sample_runtime().checkpoint().unwrap().to_text();
    let bad_values = [
        "float:NaN".to_owned(),
        "float:inf".to_owned(),
        "float:-inf".to_owned(),
        "float:1.0".to_owned(),
        "float:+1.5".to_owned(),
        "float:1e3".to_owned(),
        "float:1.5 ".to_owned(),
        "int:+1".to_owned(),
        "int:01".to_owned(),
        "int:-0".to_owned(),
        "int:999999999999999999999999".to_owned(),
        "text:\"unterminated".to_owned(),
        "text:\"raw\u{1}control\"".to_owned(),
        "text:\"bad\\q\"".to_owned(),
        "text:\"\\u{41}\"".to_owned(),
        "text:\"\\u{7F}\"".to_owned(),
        "text:\"\\u{000041}\"".to_owned(),
        "text:\"\\u{}\"".to_owned(),
        "list[int:1,]".to_owned(),
        "list[int:1".to_owned(),
        "map{\"b\":int:1,\"a\":int:2}".to_owned(),
        "map{\"a\":int:1,\"a\":int:2}".to_owned(),
        "vec3i(01,2,3)".to_owned(),
        "vec3i(1,2)".to_owned(),
        "nullx".to_owned(),
        "int:1 extra".to_owned(),
        "unknown".to_owned(),
        format!("{}null{}", "list[".repeat(34), "]".repeat(34)),
        format!("list[{}null]", "null,".repeat(1025)),
    ];
    for bad in &bad_values {
        let tampered = replace(
            &baseline,
            "resource acc int:7",
            &format!("resource acc {bad}"),
        );
        assert_invalid(&tampered, &format!("resource value {bad}"));
    }

    assert_invalid(
        &replace(&baseline, "resource acc int:7", "resource Bad int:7"),
        "invalid resource name",
    );
    assert_invalid(
        &replace(
            &baseline,
            "resource acc int:7\nresource flag true\n",
            "resource flag true\nresource acc int:7\n",
        ),
        "resources out of order",
    );
    assert_invalid(
        &replace(&baseline, "resource flag true\n", "resource acc int:7\n"),
        "duplicate resource",
    );
    assert_invalid(
        &replace(&baseline, "resource acc int:7\n", ""),
        "resources count mismatch",
    );
    assert_invalid(
        &replace(&baseline, "resources 7\n", "resources 8\n"),
        "resources count too large",
    );
    let too_many = format!("resources {}\n", 4097);
    assert_invalid(
        &replace(&baseline, "resources 7\n", &too_many),
        "resources over capacity",
    );

    // Values inside events use the same strict canonical grammar.
    assert_invalid(
        &replace(&baseline, "event 2 1 hit int:3", "event 2 1 hit float:NaN"),
        "invalid event payload",
    );
    assert_invalid(
        &replace(&baseline, "event 2 1 hit int:3", "event 2 1 hit int:03"),
        "non-canonical event payload",
    );
    assert_invalid(
        &replace(&baseline, "event 2 1 hit int:3", "event 2 1 Bad int:3"),
        "invalid event name",
    );
}

#[test]
fn checkpoint_text_rejects_invalid_timers_events_and_subscriptions() {
    let baseline = sample_runtime().checkpoint().unwrap().to_text();
    let repeat_line = "timer a.repeat 150 true 50 200 1 false false";
    let once_line = "timer b.once 250 false 240 240 0 false false";
    assert!(baseline.contains(repeat_line));
    assert!(baseline.contains(once_line));

    // Timer invariants.
    for (replacement, label) in [
        ("timer a.repeat 0 true 0 0 0 false false", "zero duration"),
        (
            "timer a.repeat 150 true 150 200 1 false false",
            "repeat elapsed == duration",
        ),
        (
            "timer a.repeat 150 true 50 40 1 false false",
            "repeat total < elapsed",
        ),
        (
            "timer a.repeat 150 true 50 200 1 false true",
            "repeat finished",
        ),
        (
            "timer a.repeat 150 TRUE 50 200 1 false false",
            "non-canonical bool",
        ),
        ("timer a.repeat 150 1 50 200 1 false false", "numeric bool"),
    ] {
        assert_invalid(&replace(&baseline, repeat_line, replacement), label);
    }
    for (replacement, label) in [
        (
            "timer b.once 250 false 240 240 1 false false",
            "unfinished once with completion",
        ),
        (
            "timer b.once 250 false 250 250 0 false false",
            "unfinished once at duration",
        ),
        (
            "timer b.once 250 false 240 300 1 false true",
            "finished once elapsed mismatch",
        ),
        (
            "timer b.once 250 false 250 249 1 false true",
            "finished once total mismatch",
        ),
        (
            "timer b.once 250 false 240 240 0 false true",
            "finished once zero completions",
        ),
        (
            "timer b.once 250 false 240 240 0 false false extra",
            "timer extra token",
        ),
    ] {
        assert_invalid(&replace(&baseline, once_line, replacement), label);
    }
    assert_invalid(
        &replace(
            &baseline,
            "timer a.repeat 150 true 50 200 1 false false\ntimer b.once",
            "timer b.once 250 false 240 240 0 false false\ntimer a.repeat 150 true 50 200 1 false false\ntimer b.once",
        ),
        "timers out of order",
    );
    assert_invalid(
        &replace(&baseline, "timer b.once 250", "timer a.repeat 250"),
        "duplicate timer",
    );
    assert_invalid(
        &replace(&baseline, "timer a.repeat 150", "timer Bad 150"),
        "invalid timer name",
    );
    assert_invalid(
        &replace(&baseline, "timers 4\n", "timers 5\n"),
        "timers count too large",
    );

    // Event counters, ordering and names.
    for (from, to, label) in [
        ("events_capacity 4", "events_capacity 0", "zero capacity"),
        (
            "events_capacity 4",
            "events_capacity 70000",
            "capacity too large",
        ),
        (
            "events_capacity 4",
            "events_capacity 04",
            "non-canonical capacity",
        ),
        ("events 4\n", "events 5\n", "event count over capacity"),
        ("events 4\n", "events 3\n", "event count mismatch"),
        (
            "events_dropped 1",
            "events_dropped 2",
            "dropped over emitted",
        ),
        (
            "events_dropped 1",
            "events_dropped +1",
            "non-canonical dropped",
        ),
        (
            "events_emitted_total 5",
            "events_emitted_total 4",
            "emitted too small",
        ),
        (
            "events_next_seq 5",
            "events_next_seq 4",
            "next_seq mismatch",
        ),
        (
            "events_next_subscription_id 3",
            "events_next_subscription_id 0",
            "zero next subscription id",
        ),
        (
            "events_next_subscription_id 3",
            "events_next_subscription_id 2",
            "next subscription id not above ids",
        ),
        (
            "event 2 1 hit int:3",
            "event 9 1 hit int:3",
            "event seq out of order",
        ),
        (
            "event 2 1 hit int:3",
            "event 2 1 hit",
            "event missing value",
        ),
        (
            "event 1 0 miss int:2\nevent 2 1 hit int:3",
            "event 2 1 hit int:3\nevent 1 0 miss int:2",
            "event lines out of order",
        ),
        (
            "event 2 1 hit int:3",
            "event 01 1 hit int:3",
            "non-canonical event seq",
        ),
    ] {
        assert_invalid(&replace(&baseline, from, to), label);
    }

    // Subscription validation.
    for (from, to, label) in [
        (
            "subscription 1 2 0 all",
            "subscription 0 2 0 all",
            "zero subscription id",
        ),
        (
            "subscription 1 2 0 all",
            "subscription 1 6 0 all",
            "cursor past next_seq",
        ),
        (
            "subscription 1 2 0 all",
            "subscription 1 2 0 any",
            "unknown filter",
        ),
        (
            "subscription 1 2 0 all",
            "subscription 1 2 0 all extra",
            "extra filter token",
        ),
        (
            "subscription 2 0 1 name hit",
            "subscription 2 0 1 name Bad",
            "invalid filter name",
        ),
        (
            "subscription 2 0 1 name hit",
            "subscription 2 0 1 name",
            "missing filter name",
        ),
        (
            "subscription 2 0 1 name hit",
            "subscription 1 0 1 name hit",
            "duplicate subscription id",
        ),
        (
            "subscription 2 0 1 name hit",
            "subscription 2 x 1 name hit",
            "bad cursor token",
        ),
    ] {
        assert_invalid(&replace(&baseline, from, to), label);
    }
    assert_invalid(
        &replace(&baseline, "subscriptions 2\n", "subscriptions 3\n"),
        "subscription count mismatch",
    );
    assert_invalid(
        &replace(&baseline, "subscriptions 2\n", "subscriptions 257\n"),
        "subscriptions over limit",
    );

    // Embedded scene text is validated with the scene parser.
    assert_invalid(
        &replace_scene_block(&baseline, "trit-scene 1\nnext_id 0\n"),
        "scene with zero next_id",
    );
    assert_invalid(
        &replace_scene_block(&baseline, "not-a-scene\n"),
        "scene bad header",
    );
    assert_invalid(
        &replace_scene_block(&baseline, "trit-scene 1\r\nnext_id 1\r\n"),
        "scene raw carriage return",
    );
    assert_invalid(&replace_scene_block(&baseline, ""), "empty scene text");
}

#[test]
fn checkpoint_text_enforces_maximum_document_size() {
    let oversized = "x".repeat(MAX_CHECKPOINT_BYTES + 1);
    let error = SceneRuntimeCheckpoint::from_text(&oversized).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::CheckpointTooLarge {
            bytes: MAX_CHECKPOINT_BYTES + 1,
            limit: MAX_CHECKPOINT_BYTES,
        }
    );
    assert!(error.to_string().contains("checkpoint"));
    assert!(error.to_string().contains("exceeds"));
}
