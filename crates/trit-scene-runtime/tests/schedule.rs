//! Integration tests for stage ordering and schedule validation.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use trit_scene::Scene;
use trit_scene_runtime::{
    Commands, Events, Order, Resources, SceneChanges, SceneRuntime, Schedule, ScheduleError,
    SimTime, Stage, System, SystemContext, SystemError, Timers, MAX_SYSTEMS, MAX_SYSTEM_NAME_BYTES,
};

type Log = Rc<RefCell<Vec<&'static str>>>;

fn log_system(log: &Log, label: &'static str) -> Box<dyn System> {
    let log = Rc::clone(log);
    Box::new(
        move |_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
            log.borrow_mut().push(label);
            Ok(())
        },
    )
}

fn ordered_names(schedule: &Schedule) -> Vec<String> {
    schedule
        .ordered_systems()
        .unwrap()
        .into_iter()
        .map(|(_, name)| name)
        .collect()
}

fn stage_label(stage: Stage) -> &'static str {
    match stage {
        Stage::First => "first",
        Stage::PreUpdate => "pre-update",
        Stage::Update => "update",
        Stage::PostUpdate => "post-update",
        Stage::Last => "last",
    }
}

#[test]
fn stages_run_in_fixed_order() {
    assert!(Stage::First < Stage::PreUpdate);
    assert!(Stage::PreUpdate < Stage::Update);
    assert!(Stage::Update < Stage::PostUpdate);
    assert!(Stage::PostUpdate < Stage::Last);
    assert_eq!(Stage::ALL.len(), 5);
    for (index, stage) in Stage::ALL.iter().enumerate() {
        assert_eq!(stage.index(), index);
    }
    assert_eq!(Stage::First.as_str(), "First");
    assert_eq!(Stage::PreUpdate.as_str(), "PreUpdate");
    assert_eq!(Stage::Update.as_str(), "Update");
    assert_eq!(Stage::PostUpdate.as_str(), "PostUpdate");
    assert_eq!(Stage::Last.as_str(), "Last");
    assert_eq!(Stage::Update.to_string(), "Update");
    assert_eq!(Stage::Last.index(), 4);

    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    for stage in Stage::ALL.iter().rev() {
        schedule
            .add_system(
                *stage,
                format!("sys-{}", stage.as_str()),
                log_system(&log, stage_label(*stage)),
            )
            .unwrap();
    }
    let stages: Vec<Stage> = schedule
        .ordered_systems()
        .unwrap()
        .into_iter()
        .map(|(stage, _)| stage)
        .collect();
    assert_eq!(stages, Stage::ALL.to_vec());

    let mut runtime = SceneRuntime::new(Scene::new(), 1).unwrap();
    for stage in Stage::ALL.iter().rev() {
        runtime
            .schedule_mut()
            .add_system(
                *stage,
                format!("run-{}", stage.as_str()),
                log_system(&log, stage_label(*stage)),
            )
            .unwrap();
    }
    runtime.step().unwrap();
    assert_eq!(
        *log.borrow(),
        vec!["first", "pre-update", "update", "post-update", "last"]
    );
}

#[test]
fn same_stage_uses_registration_order_and_stable_tie_break() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    for name in ["a", "b", "c"] {
        schedule
            .add_system(Stage::Update, name, log_system(&log, name))
            .unwrap();
    }
    let first = schedule.ordered_systems().unwrap();
    assert_eq!(
        first
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b", "c"]
    );
    for _ in 0..4 {
        assert_eq!(schedule.ordered_systems().unwrap(), first);
    }

    // "r3" has the smallest ready registration index once "r1" is blocked by it.
    let mut schedule = Schedule::new();
    for name in ["r0", "r1", "r2"] {
        schedule
            .add_system(Stage::Update, name, log_system(&log, name))
            .unwrap();
    }
    schedule
        .add_system_with_order(
            Stage::Update,
            "r3",
            Order::new().before("r1"),
            log_system(&log, "r3"),
        )
        .unwrap();
    assert_eq!(ordered_names(&schedule), vec!["r0", "r2", "r3", "r1"]);
    for _ in 0..3 {
        assert_eq!(ordered_names(&schedule), vec!["r0", "r2", "r3", "r1"]);
    }
}

#[test]
fn before_and_after_constraints_resolve_chains_and_forward_references() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule
        .add_system_with_order(
            Stage::Update,
            "c",
            Order::new().after("b"),
            log_system(&log, "c"),
        )
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Update,
            "b",
            Order::new().after("a"),
            log_system(&log, "b"),
        )
        .unwrap();
    schedule
        .add_system(Stage::Update, "a", log_system(&log, "a"))
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Last,
            "y",
            Order::new().before("x"),
            log_system(&log, "y"),
        )
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Last,
            "x",
            Order::new().after("y"),
            log_system(&log, "x"),
        )
        .unwrap();
    assert_eq!(
        schedule.ordered_systems().unwrap(),
        vec![
            (Stage::Update, "a".to_owned()),
            (Stage::Update, "b".to_owned()),
            (Stage::Update, "c".to_owned()),
            (Stage::Last, "y".to_owned()),
            (Stage::Last, "x".to_owned()),
        ]
    );

    // Registration order does not matter when constraints define a chain.
    let mut reversed = Schedule::new();
    reversed
        .add_system_with_order(
            Stage::First,
            "c",
            Order::new().after("b"),
            log_system(&log, "rc"),
        )
        .unwrap();
    reversed
        .add_system_with_order(
            Stage::First,
            "b",
            Order::new().after("a"),
            log_system(&log, "rb"),
        )
        .unwrap();
    reversed
        .add_system(Stage::First, "a", log_system(&log, "ra"))
        .unwrap();
    assert_eq!(ordered_names(&reversed), vec!["a", "b", "c"]);
}

#[test]
fn unknown_targets_and_removed_systems_are_reported() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule
        .add_system_with_order(
            Stage::Update,
            "a",
            Order::new().after("ghost"),
            log_system(&log, "a"),
        )
        .unwrap();
    assert_eq!(
        schedule.ordered_systems(),
        Err(ScheduleError::UnknownSystem("ghost".to_owned()))
    );
    match schedule.remove_system("missing") {
        Err(error) => assert_eq!(error, ScheduleError::UnknownSystem("missing".to_owned())),
        Ok(_) => panic!("expected UnknownSystem for missing"),
    }

    let mut schedule = Schedule::new();
    schedule
        .add_system_with_order(
            Stage::Update,
            "a",
            Order::new().before("b"),
            log_system(&log, "a"),
        )
        .unwrap();
    schedule
        .add_system(Stage::Update, "b", log_system(&log, "b"))
        .unwrap();
    assert_eq!(ordered_names(&schedule), vec!["a", "b"]);

    let mut removed = schedule.remove_system("b").unwrap();
    assert!(!schedule.contains("b"));
    assert_eq!(schedule.len(), 1);
    assert_eq!(
        schedule.ordered_systems(),
        Err(ScheduleError::UnknownSystem("b".to_owned()))
    );

    // The removed boxed system is returned intact and can still run.
    let mut scene = Scene::new();
    let mut resources = Resources::new();
    let mut events = Events::default();
    let time = SimTime {
        tick: 0,
        elapsed_ns: 0,
        delta_ns: 1,
        fixed_dt_ns: 1,
    };
    let mut timers = Timers::new();
    let mut commands = Commands::new();
    let changes = SceneChanges::empty(0);
    let mut ctx = SystemContext {
        time: &time,
        scene: &mut scene,
        resources: &mut resources,
        events: &mut events,
        timers: &mut timers,
        commands: &mut commands,
        changes: &changes,
    };
    removed.run(&mut ctx).unwrap();
    assert_eq!(*log.borrow(), vec!["b"]);
}

#[test]
fn cross_stage_targets_are_rejected() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule
        .add_system(Stage::Last, "target", log_system(&log, "target"))
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Update,
            "source",
            Order::new().after("target"),
            log_system(&log, "source"),
        )
        .unwrap();
    let error = schedule.ordered_systems().unwrap_err();
    assert_eq!(
        error,
        ScheduleError::CrossStageOrder {
            system: "source".to_owned(),
            system_stage: Stage::Update,
            target: "target".to_owned(),
            target_stage: Stage::Last,
        }
    );
    let message = error.to_string();
    assert!(message.contains("source"));
    assert!(message.contains("target"));
    assert!(message.contains("Update"));
    assert!(message.contains("Last"));

    let mut other = Schedule::new();
    other
        .add_system(Stage::First, "early", log_system(&log, "early"))
        .unwrap();
    other
        .add_system_with_order(
            Stage::PostUpdate,
            "late",
            Order::new().before("early"),
            log_system(&log, "late"),
        )
        .unwrap();
    assert!(matches!(
        other.ordered_systems(),
        Err(ScheduleError::CrossStageOrder {
            system_stage: Stage::PostUpdate,
            target_stage: Stage::First,
            ..
        })
    ));

    // The runtime refuses to run with an invalid schedule and runs nothing.
    let mut runtime = SceneRuntime::new(Scene::new(), 1).unwrap();
    runtime
        .schedule_mut()
        .add_system(Stage::Last, "target", log_system(&log, "target"))
        .unwrap();
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "source",
            Order::new().after("target"),
            log_system(&log, "source"),
        )
        .unwrap();
    let error = runtime.step().unwrap_err();
    assert!(matches!(
        error,
        trit_scene_runtime::SceneRuntimeError::Schedule(_)
    ));
    assert!(!log.borrow().contains(&"target"));
}

#[test]
fn self_reference_is_a_cycle() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule
        .add_system_with_order(
            Stage::Update,
            "solo",
            Order::new().before("solo"),
            log_system(&log, "solo"),
        )
        .unwrap();
    assert_eq!(
        schedule.ordered_systems(),
        Err(ScheduleError::OrderCycle(vec!["solo".to_owned()]))
    );

    let mut schedule = Schedule::new();
    schedule
        .add_system_with_order(
            Stage::First,
            "also-solo",
            Order::new().after("also-solo"),
            log_system(&log, "also-solo"),
        )
        .unwrap();
    assert_eq!(
        schedule.ordered_systems(),
        Err(ScheduleError::OrderCycle(vec!["also-solo".to_owned()]))
    );
}

#[test]
fn cycles_are_detected_deterministically() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule
        .add_system_with_order(
            Stage::Update,
            "a",
            Order::new().before("b"),
            log_system(&log, "a"),
        )
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Update,
            "b",
            Order::new().before("c"),
            log_system(&log, "b"),
        )
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Update,
            "c",
            Order::new().before("a"),
            log_system(&log, "c"),
        )
        .unwrap();

    let result = schedule.ordered_systems();
    let names = match &result {
        Err(ScheduleError::OrderCycle(names)) => names.clone(),
        other => panic!("expected OrderCycle, got {other:?}"),
    };
    assert_eq!(names.len(), 3);
    assert_eq!(names[0], "a");
    let unique: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let expected: BTreeSet<&str> = ["a", "b", "c"].into_iter().collect();
    assert_eq!(unique, expected);
    for _ in 0..3 {
        assert_eq!(schedule.ordered_systems(), result);
    }
    let message = result.unwrap_err().to_string();
    assert!(message.contains("cycle"));
    assert!(message.contains("a"));

    // A cycle parked behind an acyclic node still fails deterministically.
    let mut schedule = Schedule::new();
    schedule
        .add_system(Stage::Update, "free", log_system(&log, "free"))
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Update,
            "x",
            Order::new().after("free").before("y"),
            log_system(&log, "x"),
        )
        .unwrap();
    schedule
        .add_system_with_order(
            Stage::Update,
            "y",
            Order::new().before("x"),
            log_system(&log, "y"),
        )
        .unwrap();
    match schedule.ordered_systems() {
        Err(ScheduleError::OrderCycle(names)) => {
            assert_eq!(names.len(), 2);
            assert_eq!(names[0], "x");
            assert!(names.contains(&"y".to_owned()));
        }
        other => panic!("expected OrderCycle, got {other:?}"),
    }
}

#[test]
fn duplicate_and_invalid_names_are_rejected() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    schedule
        .add_system(Stage::Update, "dup", log_system(&log, "dup"))
        .unwrap();
    let duplicate = schedule
        .add_system(Stage::Update, "dup", log_system(&log, "dup-2"))
        .unwrap_err();
    assert_eq!(duplicate, ScheduleError::DuplicateName("dup".to_owned()));
    assert_eq!(
        duplicate.to_string(),
        "system \"dup\" is already registered"
    );
    assert_eq!(schedule.len(), 1);

    let long_name = "x".repeat(MAX_SYSTEM_NAME_BYTES + 1);
    for bad in [
        "",
        "\n",
        "line\nbreak",
        "tab\tname",
        "nul\0name",
        "del\u{7f}name",
        long_name.as_str(),
    ] {
        let error = schedule
            .add_system(Stage::Update, bad, log_system(&log, "bad"))
            .unwrap_err();
        assert_eq!(error, ScheduleError::InvalidName(bad.to_owned()));
        assert!(error.to_string().contains("invalid system name"));
    }
    assert_eq!(schedule.len(), 1);

    let max_len = "y".repeat(MAX_SYSTEM_NAME_BYTES);
    schedule
        .add_system(Stage::Update, max_len.clone(), log_system(&log, "max"))
        .unwrap();
    assert!(schedule.contains("dup"));
    assert!(schedule.contains(&max_len));
    assert_eq!(schedule.len(), 2);
    assert!(!schedule.is_empty());
    assert_eq!(
        schedule.system_names(Stage::Update),
        vec!["dup".to_owned(), max_len]
    );
    assert!(schedule.system_names(Stage::Last).is_empty());
    assert!(format!("{schedule:?}").contains("dup"));
}

#[test]
fn disabled_systems_are_skipped_and_keep_their_order() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut runtime = SceneRuntime::new(Scene::new(), 10).unwrap();
    runtime
        .schedule_mut()
        .add_system(Stage::Update, "a", log_system(&log, "a"))
        .unwrap();
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "b",
            Order::new().after("a"),
            log_system(&log, "b"),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "c",
            Order::new().after("b"),
            log_system(&log, "c"),
        )
        .unwrap();

    runtime.schedule_mut().set_enabled("b", false).unwrap();
    assert_eq!(runtime.schedule().enabled("a"), Some(true));
    assert_eq!(runtime.schedule().enabled("b"), Some(false));
    assert_eq!(runtime.schedule().enabled("missing"), None);
    assert_eq!(
        runtime.schedule().system_names(Stage::Update),
        vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
    );
    // ordered_systems still lists disabled systems in their constrained order.
    assert_eq!(ordered_names(runtime.schedule()), vec!["a", "b", "c"]);
    assert_eq!(runtime.schedule().len(), 3);
    assert!(!runtime.schedule().is_empty());

    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 2);
    assert_eq!(*log.borrow(), vec!["a", "c"]);

    runtime.schedule_mut().set_enabled("b", true).unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 3);
    assert_eq!(*log.borrow(), vec!["a", "c", "a", "b", "c"]);

    runtime.schedule_mut().set_enabled("a", false).unwrap();
    runtime.schedule_mut().set_enabled("c", false).unwrap();
    let report = runtime.step().unwrap();
    assert_eq!(report.systems_run, 1);
    assert_eq!(*log.borrow(), vec!["a", "c", "a", "b", "c", "b"]);

    let error = runtime
        .schedule_mut()
        .set_enabled("missing", true)
        .unwrap_err();
    assert_eq!(error, ScheduleError::UnknownSystem("missing".to_owned()));
}

#[test]
fn system_capacity_limit_is_enforced() {
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut schedule = Schedule::new();
    for index in 0..MAX_SYSTEMS {
        schedule
            .add_system(Stage::Update, format!("s{index}"), log_system(&log, "s"))
            .unwrap();
    }
    assert_eq!(schedule.len(), MAX_SYSTEMS);
    assert_eq!(schedule.ordered_systems().unwrap().len(), MAX_SYSTEMS);
    let error = schedule
        .add_system(Stage::Update, "overflow", log_system(&log, "overflow"))
        .unwrap_err();
    assert_eq!(
        error,
        ScheduleError::LimitExceeded {
            what: "systems",
            limit: MAX_SYSTEMS,
        }
    );
    assert_eq!(schedule.len(), MAX_SYSTEMS);
    assert!(!schedule.contains("overflow"));
}
