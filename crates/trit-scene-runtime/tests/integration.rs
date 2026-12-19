//! End-to-end integration tests combining systems, queries, resources, events,
//! prefabs and rollback.

use std::cell::Cell;
use std::rc::Rc;

use trit_scene::{ComponentValue, EntityId, Prefab, Scene, SceneEvent, Transform, Q30_ONE};
use trit_scene_runtime::{
    EventRecord, Order, SceneQuery, SceneRuntime, SceneRuntimeError, Stage, SystemContext,
    SystemError, Timer,
};

const ROT_Z_90_Q30: [i32; 4] = [0, 0, 759_250_125, 759_250_125];

#[test]
fn asset_pipeline_systems_order_events_world_transforms_and_rollback() {
    const DT: u64 = 10_000_000;

    let mut scene = Scene::new();
    let anchor = scene.spawn_named("anchor").unwrap();
    let hero = scene.spawn_named("hero").unwrap();
    scene
        .set_component(
            hero,
            "render.asset",
            ComponentValue::Text("hero.mesh".to_owned()),
        )
        .unwrap();
    scene
        .set_component(hero, "unit.health", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_transform(hero, Transform::from_translation([0, 0, 0]))
        .unwrap();
    let prop = scene.spawn_named("prop").unwrap();
    scene
        .set_component(
            prop,
            "render.asset",
            ComponentValue::Text("crate.mesh".to_owned()),
        )
        .unwrap();
    scene
        .set_component(prop, "expired", ComponentValue::Bool(true))
        .unwrap();
    scene
        .set_transform(prop, Transform::from_translation([10, 0, 0]))
        .unwrap();
    scene.set_visible(prop, false).unwrap();
    let _ = scene.drain_events().count();

    let fail_cleanup = Rc::new(Cell::new(false));
    let cleanup_flag = Rc::clone(&fail_cleanup);

    let expired_query = SceneQuery::new().with("expired").unwrap();
    let mut runtime = SceneRuntime::new(scene, DT).unwrap();
    runtime.resources_mut().insert("speed", 10i64).unwrap();
    runtime.resources_mut().insert("moves", 0i64).unwrap();

    // Register cleanup first; `Order::after("prepare")` still forces prepare to run first.
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "cleanup",
            Order::new().after("prepare"),
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    if !ctx
                        .events
                        .iter()
                        .any(|record| record.tick == tick && record.name == "asset.moved")
                    {
                        return Err(SystemError::new("prepare did not emit asset.moved first"));
                    }
                    if ctx.resources.get_i64("moves").unwrap_or(0) == 0 {
                        return Err(SystemError::new("prepare did not update moves"));
                    }
                    for id in ctx.query(&expired_query)? {
                        let attach = ctx.scene.parent(id).is_none();
                        ctx.scene
                            .set_parent(id, if attach { Some(anchor) } else { None })?;
                        ctx.emit("prop.reparented", attach)?;
                    }
                    let temp = ctx.scene.spawn_named("cleanup.temp")?;
                    ctx.scene.set_parent(temp, Some(anchor))?;
                    ctx.scene.set_component(
                        temp,
                        "cleanup.tick",
                        ComponentValue::Int(i64::try_from(tick).unwrap()),
                    )?;
                    ctx.emit("cleanup.done", i64::try_from(tick).unwrap())?;
                    if cleanup_flag.get() {
                        return Err(SystemError::new("cleanup exploded"));
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "prepare",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                let speed = ctx.resources.get_i64("speed").unwrap_or(0);
                let assets =
                    ctx.query(&SceneQuery::new().with("render.asset")?.visible_only(true))?;
                let mut moved = 0i64;
                for id in assets {
                    let local = ctx.scene.transform(id)?;
                    let translation = [
                        local.translation_mm[0] + speed,
                        local.translation_mm[1],
                        local.translation_mm[2],
                    ];
                    let updated = local
                        .with_translation(translation)
                        .with_rotation_q30(ROT_Z_90_Q30);
                    ctx.scene.set_transform(id, updated)?;
                    ctx.scene
                        .set_component(id, "unit.moving", ComponentValue::Bool(true))?;
                    let moves = ctx.resources.get_i64("moves").unwrap_or(0);
                    ctx.resources.insert("moves", moves + 1)?;
                    ctx.resources.insert("last.moved", translation)?;
                    ctx.emit("asset.moved", translation)?;
                    moved += 1;
                }
                if moved == 0 {
                    return Err(SystemError::new("no visible render assets"));
                }
                Ok(())
            }),
        )
        .unwrap();

    // Step 0: prepare moves/rotates the visible asset, cleanup attaches the hidden prop.
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.elapsed_ns, DT);
    assert_eq!(report.systems_run, 2);
    assert_eq!(report.events_emitted, 3);
    assert_eq!(report.scene_events, runtime.scene().queued_event_count());
    assert!(report.scene_events > 0);
    assert_eq!(runtime.resources().get_i64("speed"), Some(10));
    assert_eq!(runtime.resources().get_i64("moves"), Some(1));
    assert_eq!(
        runtime.resources().get_vec3i("last.moved"),
        Some([10, 0, 0])
    );

    assert_eq!(
        runtime.scene().transform(hero).unwrap().translation_mm,
        [10, 0, 0]
    );
    assert_eq!(
        runtime.scene().transform(hero).unwrap().rotation_q30,
        ROT_Z_90_Q30
    );
    assert_eq!(
        runtime.scene().get_component(hero, "unit.moving").unwrap(),
        Some(&ComponentValue::Bool(true))
    );
    assert_eq!(runtime.scene().parent(prop), Some(anchor));
    assert_eq!(runtime.scene().parent(hero), None);
    let temp1 = EntityId(4);
    assert_eq!(runtime.scene().parent(temp1), Some(anchor));
    assert_eq!(runtime.scene().children(anchor), &[prop, temp1]);
    assert_eq!(
        runtime
            .scene()
            .get_component(temp1, "cleanup.tick")
            .unwrap(),
        Some(&ComponentValue::Int(0))
    );

    // World transforms: hero rotated 90 degrees around Z; prop inherits anchor.
    let hero_world = runtime.scene().world_transform(hero).unwrap();
    assert_eq!(hero_world.translation, [10, 0, 0]);
    let q30 = i64::from(Q30_ONE);
    assert_eq!(hero_world.linear, [[0, -q30, 0], [q30, 0, 0], [0, 0, q30]]);
    assert_eq!(
        runtime.scene().world_transform(prop).unwrap().translation,
        [10, 0, 0]
    );
    assert_eq!(
        SceneQuery::new()
            .parent(Some(anchor))
            .run(runtime.scene())
            .unwrap(),
        vec![prop, temp1]
    );
    assert_eq!(
        SceneQuery::new()
            .roots_only(true)
            .run(runtime.scene())
            .unwrap(),
        vec![anchor, hero]
    );

    let records = runtime.events_mut().drain();
    assert_eq!(records.len(), 3);
    assert_eq!(
        records[0],
        EventRecord {
            tick: 0,
            name: "asset.moved".to_owned(),
            payload: ComponentValue::Vec3i([10, 0, 0]),
        }
    );
    assert_eq!(
        records[1],
        EventRecord {
            tick: 0,
            name: "prop.reparented".to_owned(),
            payload: ComponentValue::Bool(true),
        }
    );
    assert_eq!(
        records[2],
        EventRecord {
            tick: 0,
            name: "cleanup.done".to_owned(),
            payload: ComponentValue::Int(0),
        }
    );

    let scene_events = runtime.drain_scene_events();
    assert!(scene_events.iter().any(|event| matches!(
        event,
        SceneEvent::ComponentSet { entity, component }
            if *entity == hero && component == "unit.moving"
    )));
    assert!(scene_events.iter().any(|event| matches!(
        event,
        SceneEvent::Reparented {
            entity,
            new_parent: Some(parent),
            ..
        } if *entity == prop && *parent == anchor
    )));

    // Step 1 fails inside cleanup: prepare's move, cleanup's detach and spawned
    // temp entity, resources, events and clock are all rolled back.
    fail_cleanup.set(true);
    let scene_before = runtime.scene().clone();
    let resources_before = runtime.resources().clone();
    let events_before = runtime.events().clone();
    let time_before = runtime.time();
    let error = runtime.step().unwrap_err();
    match &error {
        SceneRuntimeError::SystemFailed {
            stage,
            system,
            error,
        } => {
            assert_eq!(*stage, Stage::Update);
            assert_eq!(system, "cleanup");
            assert_eq!(error.message(), "cleanup exploded");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(runtime.scene(), &scene_before);
    assert_eq!(runtime.resources(), &resources_before);
    assert_eq!(runtime.events(), &events_before);
    assert_eq!(runtime.time(), time_before);
    assert_eq!(runtime.tick_count(), 1);
    assert_eq!(runtime.resources().get_i64("moves"), Some(1));
    assert_eq!(
        runtime.resources().get_vec3i("last.moved"),
        Some([10, 0, 0])
    );
    assert_eq!(
        runtime.scene().transform(hero).unwrap().translation_mm,
        [10, 0, 0]
    );
    assert_eq!(runtime.scene().parent(prop), Some(anchor));
    assert_eq!(runtime.scene().children(anchor), &[prop, temp1]);
    assert_eq!(runtime.scene().next_id(), 5);
    assert!(runtime.events().is_empty());
    assert_eq!(runtime.scene().queued_event_count(), 0);
    assert_eq!(runtime.last_report().map(|report| report.tick), Some(1));

    // Step 2 succeeds: hero advances again, prop detaches, a new temp is spawned.
    fail_cleanup.set(false);
    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(report.systems_run, 2);
    assert_eq!(report.events_emitted, 3);
    assert_eq!(runtime.resources().get_i64("moves"), Some(2));
    assert_eq!(
        runtime.resources().get_vec3i("last.moved"),
        Some([20, 0, 0])
    );
    assert_eq!(
        runtime.scene().transform(hero).unwrap().translation_mm,
        [20, 0, 0]
    );
    assert_eq!(runtime.scene().parent(prop), None);
    assert_eq!(
        runtime.scene().world_transform(prop).unwrap().translation,
        [10, 0, 0]
    );
    let temp2 = EntityId(5);
    assert_eq!(runtime.scene().parent(temp2), Some(anchor));
    assert_eq!(runtime.scene().children(anchor), &[temp1, temp2]);
    assert_eq!(runtime.scene().next_id(), 6);
    assert_eq!(
        SceneQuery::new()
            .parent(Some(anchor))
            .run(runtime.scene())
            .unwrap(),
        vec![temp1, temp2]
    );
    let records = runtime.events_mut().drain();
    assert_eq!(records.len(), 3);
    assert_eq!(
        records[0],
        EventRecord {
            tick: 1,
            name: "asset.moved".to_owned(),
            payload: ComponentValue::Vec3i([20, 0, 0]),
        }
    );
    assert_eq!(
        records[1],
        EventRecord {
            tick: 1,
            name: "prop.reparented".to_owned(),
            payload: ComponentValue::Bool(false),
        }
    );
    assert_eq!(
        records[2],
        EventRecord {
            tick: 1,
            name: "cleanup.done".to_owned(),
            payload: ComponentValue::Int(1),
        }
    );
}

#[test]
fn prefab_instances_hierarchy_world_transforms_and_queries() {
    let mut template = Scene::new();
    let root = template.spawn_named("turret").unwrap();
    template
        .set_component(
            root,
            "render.asset",
            ComponentValue::Text("turret.mesh".to_owned()),
        )
        .unwrap();
    template
        .set_transform(root, Transform::from_translation([10, 20, 0]))
        .unwrap();
    let barrel = template.spawn_named("barrel").unwrap();
    template
        .set_component(
            barrel,
            "render.asset",
            ComponentValue::Text("barrel.mesh".to_owned()),
        )
        .unwrap();
    template
        .set_transform(barrel, Transform::from_translation([5, 0, 0]))
        .unwrap();
    template.set_parent(barrel, Some(root)).unwrap();
    let muzzle = template.spawn_named("muzzle").unwrap();
    template
        .set_component(
            muzzle,
            "audio.emitter",
            ComponentValue::Text("shot".to_owned()),
        )
        .unwrap();
    template
        .set_transform(muzzle, Transform::from_translation([0, 7, 0]))
        .unwrap();
    template.set_parent(muzzle, Some(barrel)).unwrap();

    let prefab = Prefab::capture(&template, root, "turret.prefab").unwrap();
    assert_eq!(prefab.name(), "turret.prefab");
    assert_eq!(prefab.len(), 3);
    assert!(!prefab.is_empty());
    assert_eq!(prefab.entities().len(), 3);
    assert_eq!(
        prefab.root().component("render.asset"),
        Some(&ComponentValue::Text("turret.mesh".to_owned()))
    );
    assert_eq!(prefab.entity(0).unwrap().parent(), None);
    assert_eq!(prefab.entity(1).unwrap().parent(), Some(0));
    assert_eq!(prefab.entity(2).unwrap().parent(), Some(1));
    assert_eq!(Prefab::from_text(&prefab.to_text()).unwrap(), prefab);

    let mut scene = Scene::new();
    let base = scene.spawn_named("base").unwrap();
    scene
        .set_transform(base, Transform::from_translation([100, 0, 0]))
        .unwrap();
    let instance1 = prefab
        .instantiate_at(
            &mut scene,
            Some(base),
            Some(Transform::from_translation([0, 50, 0])),
        )
        .unwrap();
    let instance2 = prefab.instantiate(&mut scene).unwrap();
    assert_eq!(instance1.len(), 3);
    assert_eq!(instance2.len(), 3);
    let root1 = instance1.entity(0).unwrap();
    let barrel1 = instance1.entity(1).unwrap();
    let muzzle1 = instance1.entity(2).unwrap();
    let root2 = instance2.entity(0).unwrap();
    let barrel2 = instance2.entity(1).unwrap();
    let muzzle2 = instance2.entity(2).unwrap();
    let all_ids = [base, root1, barrel1, muzzle1, root2, barrel2, muzzle2];
    let mut unique = all_ids.to_vec();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 7);

    assert_eq!(
        scene.world_transform(root1).unwrap().translation,
        [100, 50, 0]
    );
    assert_eq!(
        scene.world_transform(barrel1).unwrap().translation,
        [105, 50, 0]
    );
    assert_eq!(
        scene.world_transform(muzzle1).unwrap().translation,
        [105, 57, 0]
    );
    assert_eq!(
        scene.world_transform(root2).unwrap().translation,
        [10, 20, 0]
    );
    assert_eq!(
        scene.world_transform(muzzle2).unwrap().translation,
        [15, 27, 0]
    );
    assert_eq!(
        SceneQuery::new()
            .with("render.asset")
            .unwrap()
            .run(&scene)
            .unwrap(),
        vec![root1, barrel1, root2, barrel2]
    );
    assert_eq!(
        SceneQuery::new().roots_only(true).run(&scene).unwrap(),
        vec![base, root2]
    );
    assert_eq!(
        SceneQuery::new().parent(Some(base)).run(&scene).unwrap(),
        vec![root1]
    );
    assert_eq!(
        SceneQuery::new().parent(Some(barrel1)).run(&scene).unwrap(),
        vec![muzzle1]
    );

    let _ = scene.drain_events().count();
    let mut runtime = SceneRuntime::new(scene, 1_000).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "driver",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    match ctx.time.tick {
                        0 => ctx.scene.set_parent(root2, Some(base))?,
                        1 => {
                            ctx.scene
                                .set_transform(base, Transform::from_translation([200, 0, 0]))?;
                        }
                        _ => {
                            if !ctx.scene.despawn(base) {
                                return Err(SystemError::new("base missing"));
                            }
                        }
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();

    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 1);
    assert_eq!(report.systems_run, 1);
    assert!(report.scene_events > 0);
    assert_eq!(report.scene_events, runtime.scene().queued_event_count());
    assert_eq!(runtime.scene().parent(root2), Some(base));
    assert_eq!(runtime.scene().children(base), &[root1, root2]);
    assert_eq!(
        SceneQuery::new()
            .roots_only(true)
            .run(runtime.scene())
            .unwrap(),
        vec![base]
    );
    assert_eq!(
        SceneQuery::new()
            .parent(Some(base))
            .run(runtime.scene())
            .unwrap(),
        vec![root1, root2]
    );
    assert_eq!(
        runtime.scene().world_transform(root2).unwrap().translation,
        [110, 20, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(muzzle2)
            .unwrap()
            .translation,
        [115, 27, 0]
    );
    let _ = runtime.drain_scene_events();

    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 2);
    assert_eq!(
        runtime.scene().transform(base).unwrap().translation_mm,
        [200, 0, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(muzzle1)
            .unwrap()
            .translation,
        [205, 57, 0]
    );
    assert_eq!(
        runtime
            .scene()
            .world_transform(muzzle2)
            .unwrap()
            .translation,
        [215, 27, 0]
    );

    let report = runtime.step().unwrap();
    assert_eq!(report.tick, 3);
    assert!(runtime.scene().is_empty());
    assert!(SceneQuery::new().run(runtime.scene()).unwrap().is_empty());
    assert_eq!(runtime.scene().next_id(), 8);
    let events = runtime.drain_scene_events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, SceneEvent::Despawned { .. }))
            .count(),
        7
    );
    assert_eq!(template.len(), 3);
    assert_eq!(prefab.instantiate(&mut template).unwrap().len(), 3);
}

fn build_deterministic_runtime(reverse: bool) -> SceneRuntime {
    let mut runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
    runtime.resources_mut().insert("acc", 0i64).unwrap();
    let mut entries = vec![
        ("a", Order::new().before("b")),
        ("b", Order::new().after("a").before("c")),
        ("c", Order::new().after("b")),
    ];
    if reverse {
        entries.reverse();
    }
    for (name, order) in entries {
        let label = name.to_owned();
        runtime
            .schedule_mut()
            .add_system_with_order(
                Stage::Update,
                name,
                order,
                Box::new(
                    move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                        let acc = ctx.resources.get_i64("acc").unwrap_or(0);
                        let digit = match label.as_str() {
                            "a" => 1,
                            "b" => 2,
                            _ => 3,
                        };
                        let next = acc * 10 + digit;
                        ctx.resources.insert("acc", next)?;
                        ctx.emit("step", next)?;
                        let marker = ctx.scene.spawn();
                        ctx.scene.set_component(
                            marker,
                            "by",
                            ComponentValue::Text(label.clone()),
                        )?;
                        Ok(())
                    },
                ),
            )
            .unwrap();
    }
    runtime
}

#[test]
fn ordering_constraints_make_outcome_independent_of_registration_order() {
    let mut forward = build_deterministic_runtime(false);
    let mut reverse = build_deterministic_runtime(true);
    assert_eq!(
        forward.schedule().ordered_systems(),
        reverse.schedule().ordered_systems()
    );
    assert_eq!(
        forward.schedule().ordered_systems().unwrap(),
        vec![
            (Stage::Update, "a".to_owned()),
            (Stage::Update, "b".to_owned()),
            (Stage::Update, "c".to_owned()),
        ]
    );

    for _ in 0..4 {
        forward.step().unwrap();
    }
    let report = reverse.advance(400, 4).unwrap();
    assert_eq!(report.steps_run, 4);
    assert_eq!(report.dropped_steps, 0);
    assert_eq!(report.accumulator_ns, 0);
    assert_eq!(report.last.unwrap().tick, 4);

    assert_eq!(forward.scene(), reverse.scene());
    assert_eq!(forward.resources(), reverse.resources());
    assert_eq!(forward.events(), reverse.events());
    assert_eq!(forward.time(), reverse.time());
    assert_eq!(forward.resources().get_i64("acc"), Some(123_123_123_123));
    assert_eq!(forward.tick_count(), 4);
    assert_eq!(forward.events().len(), 12);
    let ticks: Vec<u64> = forward.events().iter().map(|record| record.tick).collect();
    assert_eq!(ticks, vec![0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3]);
    assert_eq!(forward.scene().len(), 12);
    assert_eq!(
        forward.scene().entity(EntityId(1)).unwrap().component("by"),
        Some(&ComponentValue::Text("a".to_owned()))
    );
    assert_eq!(
        forward.scene().entity(EntityId(3)).unwrap().component("by"),
        Some(&ComponentValue::Text("c".to_owned()))
    );
}

#[test]
fn timer_driven_system_fires_on_fixed_steps() {
    const DT: u64 = 20_000_000;
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    runtime.resources_mut().insert("fired", 0i64).unwrap();
    let mut timer = Timer::repeating(50_000_000).unwrap();
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "ticker",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let completed = timer.tick(ctx.time.delta_ns);
                    if completed > 0 {
                        let fired = ctx.resources.get_i64("fired").unwrap_or(0);
                        ctx.resources
                            .insert("fired", fired + i64::from(completed))?;
                        ctx.emit("timer.fired", i64::from(completed))?;
                    }
                    ctx.resources
                        .insert("timer.elapsed", i64::try_from(timer.elapsed_ns()).unwrap())?;
                    ctx.resources.insert(
                        "timer.finished",
                        i64::try_from(timer.times_finished()).unwrap(),
                    )?;
                    Ok(())
                },
            ),
        )
        .unwrap();

    let mut reports = Vec::new();
    for _ in 0..6 {
        reports.push(runtime.step().unwrap());
    }
    let emitted: Vec<usize> = reports.iter().map(|report| report.events_emitted).collect();
    assert_eq!(emitted, vec![0, 0, 1, 0, 1, 0]);
    assert_eq!(runtime.resources().get_i64("fired"), Some(2));
    assert_eq!(runtime.resources().get_i64("timer.finished"), Some(2));
    assert_eq!(
        runtime.resources().get_i64("timer.elapsed"),
        Some(20_000_000)
    );
    let records = runtime.events_mut().drain();
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0],
        EventRecord {
            tick: 2,
            name: "timer.fired".to_owned(),
            payload: ComponentValue::Int(1),
        }
    );
    assert_eq!(
        records[1],
        EventRecord {
            tick: 4,
            name: "timer.fired".to_owned(),
            payload: ComponentValue::Int(1),
        }
    );
    assert_eq!(runtime.tick_count(), 6);
    assert_eq!(runtime.time().elapsed_ns, 6 * DT);
}
