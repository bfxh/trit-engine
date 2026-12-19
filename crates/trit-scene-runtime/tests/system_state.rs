//! Integration tests for system-private state in checkpoints (checkpoint text
//! version 2): save/load hooks, ordering, disabled systems, size limits,
//! strict v2 parsing, atomic restore with rollback and version 1 compatibility.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use trit_scene::Scene;
use trit_scene_runtime::{
    Events, ParallelContext, ParallelOutput, ParallelSystem, Resources, SceneChanges, SceneRuntime,
    SceneRuntimeCheckpoint, SceneRuntimeError, SimTime, Stage, StepReport, System, SystemContext,
    SystemError, Timers, CHECKPOINT_HEADER, CHECKPOINT_HEADER_V2, MAX_CHECKPOINT_BYTES,
    MAX_SYSTEM_STATES_BYTES, MAX_SYSTEM_STATE_BYTES,
};

const DT: u64 = 100;

type Log = Arc<Mutex<Vec<String>>>;

fn new_log() -> Log {
    Arc::new(Mutex::new(Vec::new()))
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().expect("log lock").clone()
}

fn clear(log: &Log) {
    log.lock().expect("log lock").clear();
}

/// Stateful sequential system whose state text is `count=<n>`.
struct CounterSystem {
    label: &'static str,
    count: u64,
    delta: u64,
    save_log: Option<Log>,
    load_log: Option<Log>,
    reject_load: bool,
}

impl CounterSystem {
    fn new(label: &'static str, count: u64, delta: u64) -> Self {
        Self {
            label,
            count,
            delta,
            save_log: None,
            load_log: None,
            reject_load: false,
        }
    }

    fn with_save_log(mut self, log: &Log) -> Self {
        self.save_log = Some(Arc::clone(log));
        self
    }

    fn with_load_log(mut self, log: &Log) -> Self {
        self.load_log = Some(Arc::clone(log));
        self
    }

    fn rejecting(mut self) -> Self {
        self.reject_load = true;
        self
    }
}

impl System for CounterSystem {
    fn run(&mut self, _ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        self.count = self.count.wrapping_add(self.delta);
        Ok(())
    }

    fn save_state(&self) -> Option<String> {
        if let Some(log) = &self.save_log {
            log.lock()
                .expect("log lock")
                .push(format!("save:{}", self.label));
        }
        Some(format!("count={}", self.count))
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if let Some(log) = &self.load_log {
            log.lock()
                .expect("log lock")
                .push(format!("load:{}:{state}", self.label));
        }
        if self.reject_load {
            return Err(format!("rejected state {state:?}"));
        }
        let rest = state
            .strip_prefix("count=")
            .ok_or_else(|| format!("bad counter state {state:?}"))?;
        let value: u64 = rest
            .parse()
            .map_err(|_| format!("bad counter value {rest:?}"))?;
        if value.to_string() != rest {
            return Err(format!("non-canonical counter value {rest:?}"));
        }
        self.count = value;
        Ok(())
    }
}

/// Stateful sequential system with a fixed save text; its `load_state` accepts
/// anything and records what it received.
struct FixedStateSystem {
    state: String,
    load_log: Option<Log>,
    reject_load: bool,
}

impl FixedStateSystem {
    fn new(state: impl Into<String>) -> Self {
        Self {
            state: state.into(),
            load_log: None,
            reject_load: false,
        }
    }

    fn with_load_log(mut self, log: &Log) -> Self {
        self.load_log = Some(Arc::clone(log));
        self
    }

    fn rejecting(mut self) -> Self {
        self.reject_load = true;
        self
    }
}

impl System for FixedStateSystem {
    fn run(&mut self, _ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    fn save_state(&self) -> Option<String> {
        Some(self.state.clone())
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if let Some(log) = &self.load_log {
            log.lock().expect("log lock").push(format!("load:{state}"));
        }
        if self.reject_load {
            return Err(format!("rejected state {state:?}"));
        }
        self.state = state.to_owned();
        Ok(())
    }
}

/// Stateful system that stores the empty string state (`Some("")`).
struct EmptyStateSystem {
    load_log: Option<Log>,
}

impl EmptyStateSystem {
    fn new(log: &Log) -> Self {
        Self {
            load_log: Some(Arc::clone(log)),
        }
    }
}

impl System for EmptyStateSystem {
    fn run(&mut self, _ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    fn save_state(&self) -> Option<String> {
        Some(String::new())
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if let Some(log) = &self.load_log {
            log.lock()
                .expect("log lock")
                .push(format!("load-empty:{state}"));
        }
        if state.is_empty() {
            Ok(())
        } else {
            Err("empty-state system only accepts the empty state".to_owned())
        }
    }
}

/// System that implements `save_state` returning `None` (no backup) but still
/// accepts and records non-empty state in `load_state`.
struct NoSaveSystem {
    value: String,
    load_log: Option<Log>,
}

impl System for NoSaveSystem {
    fn run(&mut self, _ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        Ok(())
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if let Some(log) = &self.load_log {
            log.lock()
                .expect("log lock")
                .push(format!("nosave-load:{state}"));
        }
        self.value = state.to_owned();
        Ok(())
    }
}

/// Stateful parallel system whose state text is `p=<n>`.
struct ParallelCounter {
    label: &'static str,
    value: u64,
    delta: u64,
    save_log: Option<Log>,
    load_log: Option<Log>,
}

impl ParallelCounter {
    fn new(label: &'static str, value: u64, delta: u64) -> Self {
        Self {
            label,
            value,
            delta,
            save_log: None,
            load_log: None,
        }
    }

    fn with_save_log(mut self, log: &Log) -> Self {
        self.save_log = Some(Arc::clone(log));
        self
    }

    fn with_load_log(mut self, log: &Log) -> Self {
        self.load_log = Some(Arc::clone(log));
        self
    }
}

impl ParallelSystem for ParallelCounter {
    fn run(&mut self, _ctx: &ParallelContext<'_>) -> Result<ParallelOutput, SystemError> {
        self.value = self.value.wrapping_add(self.delta);
        Ok(ParallelOutput::new())
    }

    fn save_state(&self) -> Option<String> {
        if let Some(log) = &self.save_log {
            log.lock()
                .expect("log lock")
                .push(format!("save:{}", self.label));
        }
        Some(format!("p={}", self.value))
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        if let Some(log) = &self.load_log {
            log.lock()
                .expect("log lock")
                .push(format!("load:{}:{state}", self.label));
        }
        let rest = state
            .strip_prefix("p=")
            .ok_or_else(|| format!("bad parallel state {state:?}"))?;
        let value: u64 = rest
            .parse()
            .map_err(|_| format!("bad parallel value {rest:?}"))?;
        if value.to_string() != rest {
            return Err(format!("non-canonical parallel value {rest:?}"));
        }
        self.value = value;
        Ok(())
    }
}

fn add_system(runtime: &mut SceneRuntime, stage: Stage, name: &str, system: impl System + 'static) {
    runtime
        .schedule_mut()
        .add_system(stage, name, Box::new(system))
        .unwrap();
}

fn add_parallel(
    runtime: &mut SceneRuntime,
    stage: Stage,
    name: &str,
    system: impl ParallelSystem + 'static,
) {
    runtime
        .schedule_mut()
        .add_parallel_system(stage, name, Box::new(system))
        .unwrap();
}

/// Snapshot of every runtime-owned field a checkpoint restore may touch.
struct RuntimeData {
    scene: Scene,
    resources: Resources,
    events: Events,
    timers: Timers,
    time: SimTime,
    accumulator_ns: u64,
    dropped_steps: u64,
    last_report: Option<StepReport>,
    changes: SceneChanges,
}

impl RuntimeData {
    fn capture(runtime: &SceneRuntime) -> Self {
        Self {
            scene: runtime.scene().clone(),
            resources: runtime.resources().clone(),
            events: runtime.events().clone(),
            timers: runtime.timers().clone(),
            time: runtime.time(),
            accumulator_ns: runtime.accumulator_ns(),
            dropped_steps: runtime.dropped_steps(),
            last_report: runtime.last_report(),
            changes: runtime.changes().clone(),
        }
    }

    fn assert_matches(&self, runtime: &SceneRuntime, label: &str) {
        assert_eq!(runtime.scene(), &self.scene, "{label}: scene");
        assert_eq!(runtime.resources(), &self.resources, "{label}: resources");
        assert_eq!(runtime.events(), &self.events, "{label}: events");
        assert_eq!(runtime.timers(), &self.timers, "{label}: timers");
        assert_eq!(runtime.time(), self.time, "{label}: time");
        assert_eq!(
            runtime.accumulator_ns(),
            self.accumulator_ns,
            "{label}: accumulator"
        );
        assert_eq!(
            runtime.dropped_steps(),
            self.dropped_steps,
            "{label}: dropped"
        );
        assert_eq!(
            runtime.last_report(),
            self.last_report,
            "{label}: last_report"
        );
        assert_eq!(runtime.changes(), &self.changes, "{label}: changes");
    }
}

fn replace(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "baseline missing {from:?}");
    text.replacen(from, to, 1)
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
fn system_state_save_load_order_includes_disabled_and_parallel_systems() {
    let log = new_log();
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    // Registered out of alphabetical order and mixed sequential / parallel.
    add_system(
        &mut source,
        Stage::Update,
        "zeta",
        CounterSystem::new("zeta", 1, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    add_system(
        &mut source,
        Stage::First,
        "alpha",
        CounterSystem::new("alpha", 10, 100)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    source.schedule_mut().set_enabled("alpha", false).unwrap();
    add_parallel(
        &mut source,
        Stage::Update,
        "beta",
        ParallelCounter::new("beta", 5, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    add_system(
        &mut source,
        Stage::Last,
        "middle",
        CounterSystem::new("middle", 100, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    source.step().unwrap();
    source.step().unwrap();
    clear(&log);

    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(
        entries(&log),
        vec!["save:alpha", "save:beta", "save:middle", "save:zeta"],
        "save_state is called in ascending system-name byte order"
    );
    let states = checkpoint.system_states();
    assert_eq!(
        states.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["alpha", "beta", "middle", "zeta"]
    );
    assert_eq!(states.get("alpha").map(String::as_str), Some("count=10"));
    assert_eq!(states.get("beta").map(String::as_str), Some("p=7"));
    assert_eq!(states.get("middle").map(String::as_str), Some("count=102"));
    assert_eq!(states.get("zeta").map(String::as_str), Some("count=3"));
    assert_eq!(checkpoint.format_version(), 2);

    let text = checkpoint.to_text();
    assert!(text.starts_with(CHECKPOINT_HEADER_V2));
    assert!(text.contains("\nsystem_states 4\n"));
    let alpha_at = text.find("\nsystem \"alpha\" 8\ncount=10\n").unwrap();
    let beta_at = text.find("\nsystem \"beta\" 3\np=7\n").unwrap();
    let middle_at = text.find("\nsystem \"middle\" 9\ncount=102\n").unwrap();
    let zeta_at = text.find("\nsystem \"zeta\" 7\ncount=3\n").unwrap();
    assert!(alpha_at < beta_at && beta_at < middle_at && middle_at < zeta_at);

    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(parsed.system_states(), checkpoint.system_states());

    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "zeta",
        CounterSystem::new("zeta", 0, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    add_system(
        &mut dest,
        Stage::First,
        "alpha",
        CounterSystem::new("alpha", 0, 100)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    dest.schedule_mut().set_enabled("alpha", false).unwrap();
    add_parallel(
        &mut dest,
        Stage::Update,
        "beta",
        ParallelCounter::new("beta", 0, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    add_system(
        &mut dest,
        Stage::Last,
        "middle",
        CounterSystem::new("middle", 0, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    clear(&log);
    dest.restore_checkpoint(&parsed).unwrap();
    assert_eq!(
        entries(&log),
        vec![
            "save:alpha",
            "save:beta",
            "save:middle",
            "save:zeta",
            "load:alpha:count=10",
            "load:beta:p=7",
            "load:middle:count=102",
            "load:zeta:count=3",
        ],
        "targets are backed up then loaded in ascending system-name byte order"
    );
    assert_eq!(dest.checkpoint().unwrap(), checkpoint);

    // The disabled system's state is preserved and loading it restored its
    // private counter: re-enabling it continues from 10 (not from 0).
    clear(&log);
    dest.schedule_mut().set_enabled("alpha", true).unwrap();
    dest.step().unwrap();
    source.schedule_mut().set_enabled("alpha", true).unwrap();
    source.step().unwrap();
    let dest_after = dest.checkpoint().unwrap();
    let source_after = source.checkpoint().unwrap();
    assert_eq!(dest_after, source_after);
    assert_eq!(
        dest_after.system_states().get("alpha").map(String::as_str),
        Some("count=110")
    );
    assert_eq!(
        dest_after.system_states().get("zeta").map(String::as_str),
        Some("count=4")
    );
    assert_eq!(
        dest_after.system_states().get("beta").map(String::as_str),
        Some("p=8")
    );
}

#[test]
fn stateless_checkpoint_emits_exact_v1_bytes_and_v2_is_semantic() {
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    runtime.scene_mut().spawn_named("entity").unwrap();
    runtime.resources_mut().insert("score", 3i64).unwrap();
    add_system(
        &mut runtime,
        Stage::Update,
        "closure",
        |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
            let score = ctx.resources.get_i64("score").unwrap_or(0);
            ctx.resources.insert("score", score + 1)?;
            Ok(())
        },
    );
    runtime.step().unwrap();

    let checkpoint = runtime.checkpoint().unwrap();
    assert!(checkpoint.system_states().is_empty());
    assert_eq!(checkpoint.format_version(), 1);
    let v1 = checkpoint.to_text();
    assert!(v1.starts_with(&format!("{CHECKPOINT_HEADER}\n")));
    assert!(!v1.contains("system_states"));
    assert_eq!(checkpoint.try_to_text().unwrap(), v1);
    let parsed_v1 = SceneRuntimeCheckpoint::from_text(&v1).unwrap();
    assert_eq!(parsed_v1, checkpoint);
    assert_eq!(parsed_v1.format_version(), 1);
    assert_eq!(parsed_v1.to_text(), v1);

    let v2 = checkpoint.to_text_v2();
    assert!(v2.starts_with(&format!("{CHECKPOINT_HEADER_V2}\n")));
    assert!(v2.contains("\nsystem_states 0\nscene_bytes "));
    assert_eq!(checkpoint.try_to_text_v2().unwrap(), v2);
    assert_ne!(v1, v2);
    assert_eq!(checkpoint.format_version(), 1, "to_text_v2 does not mutate");

    let parsed_v2 = SceneRuntimeCheckpoint::from_text(&v2).unwrap();
    assert_eq!(
        parsed_v2, checkpoint,
        "semantic equality ignores text version"
    );
    assert_eq!(parsed_v1, parsed_v2);
    assert_eq!(parsed_v2.format_version(), 2);
    assert_eq!(parsed_v2.to_text(), v2, "parsed v2 keeps emitting v2");
    assert_eq!(parsed_v2.to_text_v2(), v2);
    assert!(parsed_v2.system_states().is_empty());
    assert_eq!(parsed_v2.time(), checkpoint.time());
    assert_eq!(parsed_v2.resources(), checkpoint.resources());
}

#[test]
fn v1_and_empty_v2_checkpoints_preserve_current_system_state_without_loads() {
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    source.resources_mut().insert("from.source", true).unwrap();
    source.step().unwrap();
    let checkpoint = source.checkpoint().unwrap();
    let v1_text = checkpoint.to_text();
    assert!(v1_text.starts_with(&format!("{CHECKPOINT_HEADER}\n")));
    let v2_text = checkpoint.to_text_v2();
    let parsed_v1 = SceneRuntimeCheckpoint::from_text(&v1_text).unwrap();
    let parsed_v2 = SceneRuntimeCheckpoint::from_text(&v2_text).unwrap();

    let log = new_log();
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 42, 1).with_load_log(&log),
    );
    dest.restore_checkpoint(&parsed_v1).unwrap();
    assert!(
        entries(&log).is_empty(),
        "v1 restore must not call load_state"
    );
    assert_eq!(dest.time(), source.time());
    assert_eq!(dest.resources(), source.resources());
    assert_eq!(
        dest.checkpoint()
            .unwrap()
            .system_states()
            .get("alpha")
            .map(String::as_str),
        Some("count=42")
    );

    let mut dest_empty_v2 = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest_empty_v2,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 99, 1).with_load_log(&log),
    );
    dest_empty_v2.restore_checkpoint(&parsed_v2).unwrap();
    assert!(
        entries(&log).is_empty(),
        "v2 checkpoint with zero system states must not call load_state"
    );
    assert_eq!(
        dest_empty_v2
            .checkpoint()
            .unwrap()
            .system_states()
            .get("alpha")
            .map(String::as_str),
        Some("count=99")
    );
    let mut dest_v2_stateful = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest_v2_stateful,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 50, 1).with_load_log(&log),
    );
    dest_v2_stateful.restore_checkpoint(&parsed_v2).unwrap();
    assert_eq!(
        dest_v2_stateful
            .checkpoint()
            .unwrap()
            .system_states()
            .get("alpha")
            .map(String::as_str),
        Some("count=50")
    );

    // The preserved state keeps counting from 42 after continuing to step.
    dest.step().unwrap();
    assert_eq!(
        dest.checkpoint()
            .unwrap()
            .system_states()
            .get("alpha")
            .map(String::as_str),
        Some("count=43")
    );
}

#[test]
fn empty_string_state_is_stored_distinct_from_none_and_restored() {
    let log = new_log();
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "empty",
        EmptyStateSystem::new(&log),
    );
    add_system(
        &mut source,
        Stage::Update,
        "stateless",
        |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) },
    );
    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(checkpoint.system_states().len(), 1);
    assert_eq!(
        checkpoint.system_states().get("empty").map(String::as_str),
        Some("")
    );
    assert!(!checkpoint.system_states().contains_key("stateless"));
    let text = checkpoint.to_text();
    assert!(text.starts_with(CHECKPOINT_HEADER_V2));
    assert!(text.contains("\nsystem_states 1\nsystem \"empty\" 0\n\nscene_bytes "));
    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(
        parsed.system_states().get("empty").map(String::as_str),
        Some("")
    );

    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    dest.schedule_mut()
        .add_system(
            Stage::Update,
            "empty",
            Box::new(EmptyStateSystem::new(&log)),
        )
        .unwrap();
    dest.schedule_mut()
        .add_system(
            Stage::Update,
            "stateless",
            Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) }),
        )
        .unwrap();
    clear(&log);
    dest.restore_checkpoint(&parsed).unwrap();
    assert_eq!(entries(&log), vec!["load-empty:"]);

    // The default trait implementations: stateless default accepts only the
    // empty state and rejects non-empty state text.
    struct Defaults;
    impl System for Defaults {
        fn run(&mut self, _ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
            Ok(())
        }
    }
    let mut defaults = Defaults;
    assert_eq!(defaults.save_state(), None);
    assert_eq!(defaults.load_state(""), Ok(()));
    assert_eq!(
        defaults.load_state("anything"),
        Err("system does not accept state".to_owned())
    );
}

#[test]
fn state_size_limits_are_enforced_on_capture_builder_and_parser() {
    let oversized = "x".repeat(MAX_SYSTEM_STATE_BYTES + 1);
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut runtime,
        Stage::Update,
        "big",
        FixedStateSystem::new(oversized.clone()),
    );
    match runtime.checkpoint() {
        Err(SceneRuntimeError::InvalidSystemState { system, message }) => {
            assert_eq!(system, "big");
            assert!(message.contains("limit"), "{message}");
        }
        other => panic!("expected InvalidSystemState, got {other:?}"),
    }

    // A state exactly at the per-system limit is accepted and round-trips.
    let exact = "y".repeat(MAX_SYSTEM_STATE_BYTES);
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut runtime,
        Stage::Update,
        "exact",
        FixedStateSystem::new(exact.clone()),
    );
    let checkpoint = runtime.checkpoint().unwrap();
    assert_eq!(
        checkpoint.system_states().get("exact").map(String::len),
        Some(MAX_SYSTEM_STATE_BYTES)
    );
    let text = checkpoint.to_text();
    assert!(text.len() < MAX_CHECKPOINT_BYTES);
    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);

    // Oversized states are rejected by the builder and by the text parser.
    let mut map = BTreeMap::new();
    map.insert("big".to_owned(), oversized.clone());
    match checkpoint.clone().with_system_states(map) {
        Err(SceneRuntimeError::InvalidSystemState { system, message }) => {
            assert_eq!(system, "big");
            assert!(message.contains("limit"), "{message}");
        }
        other => panic!("expected InvalidSystemState, got {other:?}"),
    }
    let plain = SceneRuntime::new(Scene::new(), DT)
        .unwrap()
        .checkpoint()
        .unwrap();
    // Names with spaces are valid system names and are quoted in v2 text.
    let mut map = BTreeMap::new();
    map.insert("with space".to_owned(), "state".to_owned());
    let spaced = plain.clone().with_system_states(map).unwrap();
    let spaced_text = spaced.to_text();
    assert!(spaced_text.contains("system \"with space\" 5\nstate\n"));
    let spaced_parsed = SceneRuntimeCheckpoint::from_text(&spaced_text).unwrap();
    assert_eq!(spaced_parsed, spaced);
    assert_eq!(spaced_parsed.to_text(), spaced_text);
    for bad_name in [String::new(), "has\u{1}control".to_owned(), "n".repeat(65)] {
        let mut map = BTreeMap::new();
        map.insert(bad_name.clone(), "state".to_owned());
        assert!(
            matches!(
                plain.clone().with_system_states(map),
                Err(SceneRuntimeError::InvalidSystemState { .. })
            ),
            "name {bad_name:?} must be rejected"
        );
    }

    let tampered = text.replacen(
        &format!("system \"exact\" {MAX_SYSTEM_STATE_BYTES}\n"),
        &format!("system \"exact\" {}\n", MAX_SYSTEM_STATE_BYTES + 1),
        1,
    );
    assert_invalid(&tampered, "state length above per-system limit");
    let non_canonical = text.replacen(
        &format!("system \"exact\" {MAX_SYSTEM_STATE_BYTES}\n"),
        &format!("system \"exact\" 0{MAX_SYSTEM_STATE_BYTES}\n"),
        1,
    );
    assert_invalid(&non_canonical, "non-canonical state length");

    // The combined state limit (32 MiB) is enforced by the builder.
    let chunk = "z".repeat(MAX_SYSTEM_STATE_BYTES);
    let count = MAX_SYSTEM_STATES_BYTES / MAX_SYSTEM_STATE_BYTES + 1;
    let mut total_map = BTreeMap::new();
    for index in 0..count {
        total_map.insert(format!("s{index:04}"), chunk.clone());
    }
    let small_runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    match small_runtime
        .checkpoint()
        .unwrap()
        .with_system_states(total_map)
    {
        Err(SceneRuntimeError::InvalidSystemState { message, .. }) => {
            assert!(message.contains("total system state"), "{message}");
        }
        other => panic!("expected InvalidSystemState for total limit, got {other:?}"),
    }
}

#[test]
fn v2_text_roundtrips_special_state_content_byte_stably() {
    let state = "line1\nline2\r\n\0\u{1}\t\"quotes\" \\ backslash 🌍 中文";
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut runtime,
        Stage::Update,
        "special",
        FixedStateSystem::new(state),
    );
    let checkpoint = runtime.checkpoint().unwrap();
    let text = checkpoint.to_text();
    assert!(text.starts_with(CHECKPOINT_HEADER_V2));
    assert!(text.contains(&format!("system \"special\" {}\n{state}\n", state.len())));
    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(
        parsed.system_states().get("special").map(String::as_str),
        Some(state)
    );
    let restored = parsed.try_to_text().unwrap();
    assert_eq!(restored, text);
}

#[test]
fn v2_checkpoint_text_rejects_malformed_system_sections() {
    let log = new_log();
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut runtime,
        Stage::Update,
        "alpha",
        FixedStateSystem::new("abc").with_load_log(&log),
    );
    add_system(
        &mut runtime,
        Stage::Update,
        "zeta",
        FixedStateSystem::new("é🌍").with_load_log(&log),
    );
    let baseline = runtime.checkpoint().unwrap().to_text();
    assert!(SceneRuntimeCheckpoint::from_text(&baseline).is_ok());
    assert!(baseline.contains("system \"alpha\" 3\nabc\nsystem \"zeta\" 6\né🌍\n"));

    // Header version 3 / 0 is an explicit InvalidCheckpoint, not "wrong version 2".
    assert_invalid(
        &replace(
            &baseline,
            CHECKPOINT_HEADER_V2,
            "trit-scene-runtime-checkpoint 3",
        ),
        "future checkpoint version",
    );
    assert_invalid(
        &replace(
            &baseline,
            CHECKPOINT_HEADER_V2,
            "trit-scene-runtime-checkpoint 0",
        ),
        "unknown checkpoint version",
    );
    assert_invalid(
        &replace(
            &baseline,
            CHECKPOINT_HEADER_V2,
            "trit-scene-runtime-checkpoint",
        ),
        "header without version",
    );

    // Missing, wrong or excessive system state count.
    assert_invalid(
        &replace(&baseline, "system_states 2\n", ""),
        "missing system_states section",
    );
    assert_invalid(
        &replace(&baseline, "system_states 2\n", "system_states 3\n"),
        "count larger than blocks",
    );
    assert_invalid(
        &replace(&baseline, "system_states 2\n", "system_states 1\n"),
        "count smaller than blocks",
    );
    assert_invalid(
        &replace(&baseline, "system_states 2\n", "system_states 02\n"),
        "non-canonical count",
    );
    assert_invalid(
        &replace(&baseline, "system_states 2\n", "system_states 1025\n"),
        "count above MAX_SYSTEMS",
    );

    // Names: duplicate, descending, invalid, malformed header tokens.
    let alpha_header = "system \"alpha\" 3\n";
    let zeta_header = "system \"zeta\" 6\n";
    assert_invalid(
        &replace(&baseline, zeta_header, "system \"alpha\" 6\n"),
        "duplicate system name",
    );
    assert_invalid(
        &replace(&baseline, zeta_header, "system \"aaa\" 6\n"),
        "descending system names",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"bad\u{1}\" 3\n"),
        "raw control character in quoted system name",
    );
    assert_invalid(
        &replace(
            &baseline,
            alpha_header,
            &format!("system \"{}\" 3\n", "n".repeat(65)),
        ),
        "over-long system name",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system alpha 3\n"),
        "unquoted system name",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alpha 3\n"),
        "unclosed quote in system name",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alpha\" 3 extra\n"),
        "extra system header token",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alpha\"\n"),
        "missing state length",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"\\u{61}lpha\" 3\n"),
        "non-canonical escape in system name",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alp\\qha\" 3\n"),
        "illegal escape in system name",
    );

    // Lengths: non-canonical, negative, splitting a UTF-8 code point, truncated.
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alpha\" 03\n"),
        "leading zero state length",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alpha\" +3\n"),
        "signed state length",
    );
    assert_invalid(
        &replace(&baseline, alpha_header, "system \"alpha\" -3\n"),
        "negative state length",
    );
    assert_invalid(
        &replace(&baseline, zeta_header, "system \"zeta\" 5\n"),
        "length splits UTF-8 code point",
    );
    assert_invalid(
        &replace(&baseline, zeta_header, "system \"zeta\" 7\n"),
        "length runs past the state into the terminator",
    );
    assert_invalid(
        &replace(&baseline, zeta_header, "system \"zeta\" 99\n"),
        "truncated state block",
    );
    assert_invalid(
        &replace(
            &baseline,
            zeta_header,
            "system \"zeta\" 99999999999999999999\n",
        ),
        "overflowing state length",
    );

    // Block terminator, extra lines, trailing data and injected section.
    assert_invalid(
        &replace(&baseline, "abc\nsystem \"zeta\"", "abc system \"zeta\""),
        "missing newline terminator after state block",
    );
    assert_invalid(
        &replace(
            &baseline,
            "\nsystem_states 2\n",
            "\nunknown_line 1\nsystem_states 2\n",
        ),
        "unknown line before system_states",
    );
    assert_invalid(
        &replace(
            &baseline,
            "system \"zeta\" 6\né🌍\nscene_bytes",
            "system \"zeta\" 6\né🌍\nsystem \"extra\" 0\n\nscene_bytes",
        ),
        "undeclared extra system state",
    );
    assert_invalid(&format!("{baseline}extra"), "trailing data after scene");
    assert_invalid(
        &replace(&baseline, "scene_bytes ", "system_states 0\nscene_bytes "),
        "duplicate system_states section",
    );
    let truncated = &baseline[..baseline.len() - 10];
    assert_invalid(truncated, "truncated v2 document");
}

#[test]
fn restore_rejects_unknown_system_before_mutating_data_or_systems() {
    let log = new_log();
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 10, 0),
    );
    add_system(
        &mut source,
        Stage::Update,
        "ghost",
        FixedStateSystem::new("ghostly"),
    );
    source.step().unwrap();
    let checkpoint = source.checkpoint().unwrap();
    assert!(checkpoint.system_states().contains_key("ghost"));

    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    dest.scene_mut().spawn_named("existing").unwrap();
    dest.resources_mut().insert("stale", 1i64).unwrap();
    dest.timers_mut()
        .insert("stale.timer", trit_scene_runtime::Timer::once(50).unwrap())
        .unwrap();
    dest.events_mut().emit(0, "stale.event", 1i64).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 5, 1)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    dest.schedule_mut()
        .add_system(
            Stage::Last,
            "mutator",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                let _ = ctx.scene.spawn_named("marker")?;
                Ok(())
            }),
        )
        .unwrap();
    dest.step().unwrap();
    let before_data = RuntimeData::capture(&dest);
    let before_states = dest.checkpoint().unwrap().system_states().clone();
    assert_eq!(
        before_states.get("alpha").map(String::as_str),
        Some("count=6")
    );
    assert!(dest.last_report().is_some());
    assert!(!dest.changes().is_empty());
    clear(&log);

    let error = dest.restore_checkpoint(&checkpoint).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::CheckpointSystemMismatch {
            system: "ghost".to_owned(),
        }
    );
    assert!(error.to_string().contains("ghost"));
    assert!(
        entries(&log).is_empty(),
        "no system may be loaded when a name is unknown"
    );
    before_data.assert_matches(&dest, "after unknown system rejection");
    assert_eq!(dest.checkpoint().unwrap().system_states(), &before_states);

    // A disabled registered system still counts as present.
    let mut dest_disabled = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest_disabled,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 1, 0),
    );
    add_system(
        &mut dest_disabled,
        Stage::Update,
        "ghost",
        FixedStateSystem::new("old").with_load_log(&log),
    );
    dest_disabled
        .schedule_mut()
        .set_enabled("ghost", false)
        .unwrap();
    clear(&log);
    dest_disabled.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(entries(&log), vec!["load:ghostly"]);
    assert_eq!(
        dest_disabled
            .checkpoint()
            .unwrap()
            .system_states()
            .get("alpha")
            .map(String::as_str),
        Some("count=10")
    );
}

#[test]
fn load_state_failure_rolls_back_previous_systems_and_keeps_runtime_data() {
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    source.scene_mut().spawn_named("source entity").unwrap();
    let _ = source.scene_mut().drain_events().count();
    source
        .resources_mut()
        .insert("source.resource", 7i64)
        .unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 10, 0),
    );
    add_system(
        &mut source,
        Stage::Update,
        "beta",
        CounterSystem::new("beta", 20, 0),
    );
    add_system(
        &mut source,
        Stage::Update,
        "gamma",
        CounterSystem::new("gamma", 30, 0),
    );
    source.step().unwrap();
    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(
        checkpoint.system_states().get("alpha").map(String::as_str),
        Some("count=10")
    );
    assert_eq!(
        checkpoint.system_states().get("beta").map(String::as_str),
        Some("count=20")
    );
    assert_eq!(
        checkpoint.system_states().get("gamma").map(String::as_str),
        Some("count=30")
    );

    let log = new_log();
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    dest.scene_mut().spawn_named("dest entity").unwrap();
    dest.resources_mut().insert("dest.resource", 1i64).unwrap();
    dest.timers_mut()
        .insert("dest.timer", trit_scene_runtime::Timer::once(25).unwrap())
        .unwrap();
    dest.events_mut().emit(0, "dest.event", 2i64).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 1, 0)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    add_system(
        &mut dest,
        Stage::Update,
        "beta",
        CounterSystem::new("beta", 2, 0)
            .with_save_log(&log)
            .with_load_log(&log),
    );
    add_system(
        &mut dest,
        Stage::Update,
        "gamma",
        CounterSystem::new("gamma", 3, 0)
            .with_save_log(&log)
            .with_load_log(&log)
            .rejecting(),
    );
    dest.step().unwrap();
    let before_data = RuntimeData::capture(&dest);
    let before_states = dest.checkpoint().unwrap().system_states().clone();
    assert!(dest.last_report().is_some());
    clear(&log);

    let error = dest.restore_checkpoint(&checkpoint).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidSystemState {
            system: "gamma".to_owned(),
            message: "rejected state \"count=30\"".to_owned(),
        }
    );
    assert!(error.to_string().contains("gamma"));
    assert_eq!(
        entries(&log),
        vec![
            "save:alpha",
            "save:beta",
            "save:gamma",
            "load:alpha:count=10",
            "load:beta:count=20",
            "load:gamma:count=30",
            "load:beta:count=2",
            "load:alpha:count=1",
        ],
        "backups run in name order; rollback restores loaded systems in reverse order"
    );
    before_data.assert_matches(&dest, "after load_state failure");
    assert_eq!(dest.checkpoint().unwrap().system_states(), &before_states);

    // The same checkpoint restores cleanly into a runtime whose systems all
    // accept their state.
    let mut dest_ok = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest_ok,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 0, 0),
    );
    add_system(
        &mut dest_ok,
        Stage::Update,
        "beta",
        CounterSystem::new("beta", 0, 0),
    );
    add_system(
        &mut dest_ok,
        Stage::Update,
        "gamma",
        CounterSystem::new("gamma", 0, 0),
    );
    dest_ok.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(dest_ok.checkpoint().unwrap(), checkpoint);
    assert_eq!(dest_ok.scene(), source.scene());
    assert_eq!(dest_ok.resources(), source.resources());
}

#[test]
fn load_state_failure_on_first_system_changes_nothing() {
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "only",
        CounterSystem::new("only", 77, 0),
    );
    let checkpoint = source.checkpoint().unwrap();

    let log = new_log();
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    dest.resources_mut().insert("keep", 5i64).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "only",
        CounterSystem::new("only", 12, 0)
            .with_save_log(&log)
            .with_load_log(&log)
            .rejecting(),
    );
    let before_data = RuntimeData::capture(&dest);
    let before_states = dest.checkpoint().unwrap().system_states().clone();
    clear(&log);
    let error = dest.restore_checkpoint(&checkpoint).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidSystemState {
            system: "only".to_owned(),
            message: "rejected state \"count=77\"".to_owned(),
        }
    );
    assert_eq!(
        entries(&log),
        vec!["save:only", "load:only:count=77"],
        "nothing to roll back when the first load fails"
    );
    before_data.assert_matches(&dest, "after first-system failure");
    assert_eq!(dest.checkpoint().unwrap().system_states(), &before_states);
}

#[test]
fn rollback_restores_only_systems_with_some_backup_when_one_has_none() {
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "alpha",
        FixedStateSystem::new("A"),
    );
    add_system(
        &mut source,
        Stage::Update,
        "beta",
        FixedStateSystem::new("B"),
    );
    add_system(
        &mut source,
        Stage::Update,
        "gamma",
        FixedStateSystem::new("C"),
    );
    let checkpoint = source.checkpoint().unwrap();

    let log = new_log();
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "alpha",
        FixedStateSystem::new("old").with_load_log(&log),
    );
    dest.schedule_mut()
        .add_system(
            Stage::Update,
            "beta",
            Box::new(NoSaveSystem {
                value: "old".to_owned(),
                load_log: Some(Arc::clone(&log)),
            }),
        )
        .unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "gamma",
        FixedStateSystem::new("old gamma")
            .with_load_log(&log)
            .rejecting(),
    );
    let before_data = RuntimeData::capture(&dest);
    let error = dest.restore_checkpoint(&checkpoint).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidSystemState {
            system: "gamma".to_owned(),
            message: "rejected state \"C\"".to_owned(),
        }
    );
    // beta has no backup and is skipped during rollback; alpha is restored
    // from its `Some("old")` backup.
    assert_eq!(
        entries(&log),
        vec!["load:A", "nosave-load:B", "load:C", "load:old"]
    );
    before_data.assert_matches(&dest, "after partial rollback");
}

#[test]
fn fixed_step_mismatch_is_checked_before_system_mismatch_and_loads() {
    let mut source = SceneRuntime::new(Scene::new(), DT * 2).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "ghost",
        FixedStateSystem::new("state"),
    );
    let checkpoint = source.checkpoint().unwrap();

    let log = new_log();
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        "other",
        CounterSystem::new("other", 1, 0).with_load_log(&log),
    );
    let before_data = RuntimeData::capture(&dest);
    let error = dest.restore_checkpoint(&checkpoint).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::CheckpointFixedStepMismatch {
            expected: DT,
            found: DT * 2,
        }
    );
    assert!(entries(&log).is_empty());
    before_data.assert_matches(&dest, "after fixed-step mismatch");
}

#[test]
fn empty_system_state_map_builder_keeps_version_and_state_equality() {
    let runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    let stateless = runtime.checkpoint().unwrap();
    assert_eq!(stateless.format_version(), 1);
    let with_empty = stateless
        .clone()
        .with_system_states(BTreeMap::new())
        .unwrap();
    assert_eq!(with_empty, stateless);
    assert_eq!(with_empty.format_version(), 1);
    assert_eq!(with_empty.to_text(), stateless.to_text());

    let mut map = BTreeMap::new();
    map.insert("beta".to_owned(), "new state".to_owned());
    let with_state = stateless.clone().with_system_states(map).unwrap();
    assert_ne!(with_state, stateless);
    assert_eq!(
        with_state.system_states().get("beta").map(String::as_str),
        Some("new state")
    );
    assert_eq!(with_state.format_version(), 2);
    assert!(with_state.to_text().starts_with(CHECKPOINT_HEADER_V2));
    let parsed = SceneRuntimeCheckpoint::from_text(&with_state.to_text()).unwrap();
    assert_eq!(parsed, with_state);
    assert_eq!(parsed.to_text(), with_state.to_text());

    // Replacing the states with an empty map keeps the version 2 emission
    // flag of a checkpoint that already emitted version 2 text.
    let cleared = with_state.with_system_states(BTreeMap::new()).unwrap();
    assert_eq!(cleared, stateless);
    assert_eq!(cleared.format_version(), 2);
    let cleared_text = cleared.to_text();
    assert!(cleared_text.starts_with(CHECKPOINT_HEADER_V2));
    assert!(cleared_text.contains("\nsystem_states 0\n"));
}

#[test]
fn restored_stateful_runtimes_step_deterministically_after_restore() {
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 5, 3),
    );
    add_parallel(
        &mut source,
        Stage::Update,
        "beta",
        ParallelCounter::new("beta", 7, 2),
    );
    source.step().unwrap();
    source.step().unwrap();
    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(
        checkpoint.system_states().get("alpha").map(String::as_str),
        Some("count=11")
    );
    assert_eq!(
        checkpoint.system_states().get("beta").map(String::as_str),
        Some("p=11")
    );

    let mut first = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut first,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 0, 3),
    );
    add_parallel(
        &mut first,
        Stage::Update,
        "beta",
        ParallelCounter::new("beta", 0, 2),
    );
    first.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(first.last_report(), None, "restore clears last_report");
    assert_eq!(
        first.changes(),
        &SceneChanges::empty(checkpoint.time().tick)
    );

    let mut second = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut second,
        Stage::Update,
        "alpha",
        CounterSystem::new("alpha", 99, 3),
    );
    add_parallel(
        &mut second,
        Stage::Update,
        "beta",
        ParallelCounter::new("beta", 99, 2),
    );
    second.restore_checkpoint(&checkpoint).unwrap();

    for _ in 0..4 {
        let left = first.step().unwrap();
        let right = second.step().unwrap();
        assert_eq!(left, right);
        assert_eq!(first.checkpoint().unwrap(), second.checkpoint().unwrap());
    }
    assert_eq!(first.time().tick, checkpoint.time().tick + 4);
    let final_checkpoint = first.checkpoint().unwrap();
    assert_eq!(
        final_checkpoint
            .system_states()
            .get("alpha")
            .map(String::as_str),
        Some("count=23")
    );
    assert_eq!(
        final_checkpoint
            .system_states()
            .get("beta")
            .map(String::as_str),
        Some("p=19")
    );
}

#[test]
fn closure_systems_keep_stateless_defaults_for_sequential_and_parallel() {
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "seq",
            Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) }),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "par",
            Box::new(
                |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    Ok(ParallelOutput::new())
                },
            ),
        )
        .unwrap();
    runtime.step().unwrap();
    let checkpoint = runtime.checkpoint().unwrap();
    assert!(checkpoint.system_states().is_empty());
    assert_eq!(checkpoint.format_version(), 1);
    let text = checkpoint.to_text();
    assert!(text.starts_with(&format!("{CHECKPOINT_HEADER}\n")));
    assert!(!text.contains("system_states"));
    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    dest.schedule_mut()
        .add_system(
            Stage::Update,
            "seq",
            Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) }),
        )
        .unwrap();
    dest.schedule_mut()
        .add_parallel_system(
            Stage::Update,
            "par",
            Box::new(
                |_ctx: &ParallelContext<'_>| -> Result<ParallelOutput, SystemError> {
                    Ok(ParallelOutput::new())
                },
            ),
        )
        .unwrap();
    dest.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(dest.time(), runtime.time());
}

#[test]
fn system_names_with_spaces_quotes_and_unicode_roundtrip() {
    let name = "sys name \"q\" \\ 名";
    let log = new_log();
    let mut source = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut source,
        Stage::Update,
        name,
        FixedStateSystem::new("state"),
    );
    let checkpoint = source.checkpoint().unwrap();
    assert_eq!(
        checkpoint.system_states().get(name).map(String::as_str),
        Some("state")
    );
    let text = checkpoint.to_text();
    assert!(
        text.contains("system \"sys name \\\"q\\\" \\\\ 名\" 5\nstate\n"),
        "{text}"
    );
    let parsed = SceneRuntimeCheckpoint::from_text(&text).unwrap();
    assert_eq!(parsed, checkpoint);
    assert_eq!(parsed.to_text(), text);

    let mut dest = SceneRuntime::new(Scene::new(), DT).unwrap();
    add_system(
        &mut dest,
        Stage::Update,
        name,
        FixedStateSystem::new("old").with_load_log(&log),
    );
    dest.restore_checkpoint(&parsed).unwrap();
    assert_eq!(entries(&log), vec!["load:state"]);
    assert_eq!(dest.checkpoint().unwrap(), checkpoint);
}
