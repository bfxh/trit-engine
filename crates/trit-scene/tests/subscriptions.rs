use trit_scene::{
    ComponentValue, EntityId, Scene, SceneError, SceneEvent, SceneEventFilter, SceneEventKind,
    SceneSubscriptionId, MAX_SCENE_SUBSCRIPTIONS,
};

#[test]
fn subscribe_all_receives_only_subsequent_events_and_polls_advance_cursor() {
    let mut scene = Scene::new();
    let before = scene.spawn_named("before").unwrap();
    let sub = scene.subscribe(SceneEventFilter::All).unwrap();
    assert_eq!(sub.get(), 1);
    assert_eq!(scene.subscriptions_len(), 1);
    assert_eq!(scene.missed_events(sub), Some(0));

    let a = scene.spawn_named("a").unwrap();
    scene.set_name(a, "renamed").unwrap();
    let polled = scene.poll_events(sub).unwrap();
    assert_eq!(
        polled,
        vec![
            SceneEvent::Spawned { entity: a },
            SceneEvent::ComponentSet {
                entity: a,
                component: "name".to_owned()
            },
            SceneEvent::ComponentSet {
                entity: a,
                component: "name".to_owned()
            },
        ]
    );
    assert!(polled.iter().all(|event| event.entity() != before));
    assert!(scene.poll_events(sub).unwrap().is_empty());

    scene.set_visible(a, false).unwrap();
    let polled = scene.poll_events(sub).unwrap();
    assert_eq!(
        polled,
        vec![SceneEvent::ComponentSet {
            entity: a,
            component: "visible".to_owned()
        }]
    );
    assert!(scene.poll_events(sub).unwrap().is_empty());

    // The ordinary queue is untouched by subscription polling.
    assert_eq!(scene.queued_event_count(), 6);
    assert_eq!(scene.events().len(), 6);
    // Event helper methods.
    assert_eq!(polled[0].kind(), SceneEventKind::ComponentSet);
    assert_eq!(polled[0].entity(), a);
    assert_eq!(polled[0].component(), Some("visible"));
    assert_eq!(SceneEvent::Spawned { entity: a }.component(), None);
    assert_eq!(SceneEventKind::Spawned.name(), "spawned");
    assert_eq!(SceneEventKind::Despawned.name(), "despawned");
    assert_eq!(SceneEventKind::Reparented.name(), "reparented");
    assert_eq!(SceneEventKind::ComponentSet.name(), "component_set");
    assert_eq!(SceneEventKind::ComponentRemoved.name(), "component_removed");
}

#[test]
fn entity_component_and_kind_filters_select_matching_events() {
    let mut scene = Scene::new();
    let root = scene.spawn_named("root").unwrap();
    let child = scene.spawn();
    scene.drain_events().for_each(drop);

    let entity_sub = scene.subscribe(SceneEventFilter::entity(root)).unwrap();
    let visible_filter = SceneEventFilter::component("visible").unwrap();
    assert_eq!(
        visible_filter,
        SceneEventFilter::Component("visible".to_owned())
    );
    let component_sub = scene.subscribe(visible_filter).unwrap();
    let set_sub = scene
        .subscribe(SceneEventFilter::kind(SceneEventKind::ComponentSet))
        .unwrap();
    let reparent_sub = scene
        .subscribe(SceneEventFilter::kind(SceneEventKind::Reparented))
        .unwrap();
    let removed_sub = scene
        .subscribe(SceneEventFilter::kind(SceneEventKind::ComponentRemoved))
        .unwrap();
    let spawned_sub = scene
        .subscribe(SceneEventFilter::kind(SceneEventKind::Spawned))
        .unwrap();
    let despawned_sub = scene
        .subscribe(SceneEventFilter::kind(SceneEventKind::Despawned))
        .unwrap();

    scene.set_parent(child, Some(root)).unwrap();
    scene
        .set_component(root, "visible", ComponentValue::Bool(false))
        .unwrap();
    scene
        .set_component(child, "hp", ComponentValue::Int(1))
        .unwrap();
    scene.remove_component(root, "visible").unwrap();
    let fresh = scene.spawn();
    scene.despawn(fresh);

    assert_eq!(
        scene.poll_events(entity_sub).unwrap(),
        vec![
            SceneEvent::ComponentSet {
                entity: root,
                component: "visible".to_owned()
            },
            SceneEvent::ComponentRemoved {
                entity: root,
                component: "visible".to_owned()
            },
        ]
    );
    assert_eq!(
        scene.poll_events(component_sub).unwrap(),
        vec![
            SceneEvent::ComponentSet {
                entity: root,
                component: "visible".to_owned()
            },
            SceneEvent::ComponentRemoved {
                entity: root,
                component: "visible".to_owned()
            },
        ]
    );
    assert_eq!(
        scene.poll_events(set_sub).unwrap(),
        vec![
            SceneEvent::ComponentSet {
                entity: root,
                component: "visible".to_owned()
            },
            SceneEvent::ComponentSet {
                entity: child,
                component: "hp".to_owned()
            },
        ]
    );
    assert_eq!(
        scene.poll_events(reparent_sub).unwrap(),
        vec![SceneEvent::Reparented {
            entity: child,
            old_parent: None,
            new_parent: Some(root)
        }]
    );
    assert_eq!(
        scene.poll_events(removed_sub).unwrap(),
        vec![SceneEvent::ComponentRemoved {
            entity: root,
            component: "visible".to_owned()
        }]
    );
    assert_eq!(
        scene.poll_events(spawned_sub).unwrap(),
        vec![SceneEvent::Spawned { entity: fresh }]
    );
    assert_eq!(
        scene.poll_events(despawned_sub).unwrap(),
        vec![SceneEvent::Despawned { entity: fresh }]
    );
    // All subscriptions are drained; second polls are empty.
    assert!(scene.poll_events(spawned_sub).unwrap().is_empty());
    assert!(scene.poll_events(despawned_sub).unwrap().is_empty());

    // Filter validation and direct matching.
    assert_eq!(
        SceneEventFilter::component("Bad"),
        Err(SceneError::InvalidComponentName("Bad".to_owned()))
    );
    let event = SceneEvent::ComponentSet {
        entity: root,
        component: "visible".to_owned(),
    };
    assert!(SceneEventFilter::All.matches(&event));
    assert!(SceneEventFilter::kind(SceneEventKind::ComponentSet).matches(&event));
    assert!(!SceneEventFilter::kind(SceneEventKind::Spawned).matches(&event));
    assert!(SceneEventFilter::entity(root).matches(&event));
    assert!(!SceneEventFilter::entity(child).matches(&event));
    assert!(SceneEventFilter::Component("visible".to_owned()).matches(&event));
    assert!(!SceneEventFilter::Component("hp".to_owned()).matches(&event));
    // A directly constructed invalid component filter never matches.
    assert!(!SceneEventFilter::Component("Bad".to_owned()).matches(&event));
    let spawned = SceneEvent::Spawned { entity: root };
    assert!(!SceneEventFilter::Component("visible".to_owned()).matches(&spawned));
}

#[test]
fn evicted_unread_matching_events_count_as_missed_and_are_not_returned() {
    let mut scene = Scene::with_event_capacity(3);
    let all = scene.subscribe(SceneEventFilter::All).unwrap(); // cursor 0
    let a_sub = scene
        .subscribe(SceneEventFilter::entity(EntityId(1)))
        .unwrap();
    let a = scene.spawn(); // seq 0 (entity 1)
    assert_eq!(a, EntityId(1));
    let b = scene.spawn(); // seq 1 (entity 2)
    let c = scene.spawn(); // seq 2 (entity 3)
    let d = scene.spawn(); // seq 3 evicts seq 0 (Spawned a)
    assert_eq!(scene.dropped_events(), 1);
    assert_eq!(scene.missed_events(all), Some(1));
    assert_eq!(scene.missed_events(a_sub), Some(1));

    let e = scene.spawn(); // seq 4 evicts seq 1 (Spawned b, non-matching for a_sub)
    assert_eq!(scene.missed_events(all), Some(2));
    assert_eq!(scene.missed_events(a_sub), Some(1));
    assert_eq!(scene.dropped_events(), 2);

    let all_events = scene.poll_events(all).unwrap();
    assert_eq!(
        all_events,
        vec![
            SceneEvent::Spawned { entity: c },
            SceneEvent::Spawned { entity: d },
            SceneEvent::Spawned { entity: e },
        ]
    );
    assert!(scene.poll_events(all).unwrap().is_empty());
    assert!(scene.poll_events(a_sub).unwrap().is_empty());
    assert_eq!(scene.missed_events(all), Some(2));
    assert_eq!(scene.missed_events(a_sub), Some(1));

    // Later evictions of already-read events are not counted as missed.
    let f = scene.spawn(); // seq 5 evicts seq 2 (read by all)
    assert_eq!(scene.missed_events(all), Some(2));
    assert_eq!(scene.missed_events(a_sub), Some(1));
    assert_eq!(
        scene.poll_events(all).unwrap(),
        vec![SceneEvent::Spawned { entity: f }]
    );
    let _ = b;

    // Zero-capacity queues drop every event immediately and count matching
    // events as missed for unread subscriptions.
    let mut zero = Scene::with_event_capacity(0);
    let zero_sub = zero.subscribe(SceneEventFilter::All).unwrap();
    let zero_component = zero
        .subscribe(SceneEventFilter::component("hp").unwrap())
        .unwrap();
    let z = zero.spawn();
    zero.set_component(z, "hp", ComponentValue::Int(1)).unwrap();
    assert_eq!(zero.missed_events(zero_sub), Some(2));
    assert_eq!(zero.missed_events(zero_component), Some(1));
    assert_eq!(zero.dropped_events(), 2);
    assert!(zero.poll_events(zero_sub).unwrap().is_empty());
    assert!(zero.poll_events(zero_component).unwrap().is_empty());
    zero.set_visible(z, false).unwrap();
    assert_eq!(zero.missed_events(zero_sub), Some(3));
    assert_eq!(zero.missed_events(zero_component), Some(1));
}

#[test]
fn unsubscribe_unknown_ids_and_unknown_subscription_errors() {
    let mut scene = Scene::new();
    let first = scene.subscribe(SceneEventFilter::All).unwrap();
    let second = scene.subscribe(SceneEventFilter::all()).unwrap();
    assert_eq!((first.get(), second.get()), (1, 2));
    assert_eq!(SceneSubscriptionId::new(0), None);
    assert_eq!(SceneSubscriptionId::new(7).unwrap().get(), 7);
    assert_eq!(SceneSubscriptionId::new(7).unwrap().to_string(), "7");

    let unknown = SceneSubscriptionId::new(99).unwrap();
    assert_eq!(
        scene.poll_events(unknown),
        Err(SceneError::UnknownSubscription(unknown))
    );
    let rendered = scene.poll_events(unknown).unwrap_err().to_string();
    assert!(rendered.contains("unknown scene subscription"));
    assert!(rendered.contains("99"));
    assert_eq!(scene.missed_events(unknown), None);
    assert!(!scene.unsubscribe(unknown));

    assert!(scene.unsubscribe(first));
    assert!(!scene.unsubscribe(first));
    assert_eq!(scene.subscriptions_len(), 1);
    assert_eq!(scene.missed_events(first), None);
    let _ = scene.spawn();
    assert_eq!(
        scene.poll_events(first),
        Err(SceneError::UnknownSubscription(first))
    );
    // The unread event stays available for the remaining subscription.
    assert_eq!(scene.poll_events(second).unwrap().len(), 1);
    assert!(scene.unsubscribe(second));
    assert_eq!(scene.subscriptions_len(), 0);
    // Unsubscribed ids are retired and never reused.
    let third = scene.subscribe(SceneEventFilter::All).unwrap();
    assert_eq!(third.get(), 3);
}

#[test]
fn subscription_limit_is_256_and_failed_subscribe_changes_nothing() {
    assert_eq!(MAX_SCENE_SUBSCRIPTIONS, 256);
    let mut scene = Scene::new();
    let mut ids = Vec::new();
    for index in 0..MAX_SCENE_SUBSCRIPTIONS {
        let id = scene.subscribe(SceneEventFilter::All).unwrap();
        assert_eq!(id.get(), u64::try_from(index + 1).unwrap());
        ids.push(id);
    }
    assert_eq!(scene.subscriptions_len(), MAX_SCENE_SUBSCRIPTIONS);
    assert_eq!(
        scene.subscribe(SceneEventFilter::All),
        Err(SceneError::LimitExceeded {
            what: "scene subscriptions",
            limit: MAX_SCENE_SUBSCRIPTIONS
        })
    );
    assert_eq!(scene.subscriptions_len(), MAX_SCENE_SUBSCRIPTIONS);
    // Invalid filters are rejected even when the limit is reached.
    assert!(matches!(
        SceneEventFilter::component("Bad"),
        Err(SceneError::InvalidComponentName(_))
    ));
    assert!(matches!(
        scene.subscribe(SceneEventFilter::Component("Bad Name".to_owned())),
        Err(SceneError::InvalidComponentName(_))
    ));
    assert_eq!(scene.subscriptions_len(), MAX_SCENE_SUBSCRIPTIONS);

    // Unsubscribing frees one slot; the replacement gets a fresh id.
    assert!(scene.unsubscribe(ids[0]));
    let replacement = scene.subscribe(SceneEventFilter::All).unwrap();
    assert_eq!(
        replacement.get(),
        u64::try_from(MAX_SCENE_SUBSCRIPTIONS + 1).unwrap()
    );
    assert_eq!(scene.subscriptions_len(), MAX_SCENE_SUBSCRIPTIONS);
    // Events emitted now are visible to the replacement but not to the retired id.
    let entity = scene.spawn();
    assert_eq!(
        scene.poll_events(replacement).unwrap(),
        vec![SceneEvent::Spawned { entity }]
    );
    assert_eq!(
        scene.poll_events(ids[0]),
        Err(SceneError::UnknownSubscription(ids[0]))
    );
}

#[test]
fn existing_event_queue_and_drain_are_independent_of_subscriptions() {
    let mut scene = Scene::new();
    let sub = scene.subscribe(SceneEventFilter::All).unwrap();
    let a = scene.spawn_named("a").unwrap();
    let _b = scene.spawn_named("b").unwrap();
    let queued = scene.events();
    assert_eq!(queued.len(), 4);

    let drained: Vec<SceneEvent> = scene.drain_events().collect();
    assert_eq!(drained, queued);
    assert_eq!(scene.queued_event_count(), 0);
    assert_eq!(scene.dropped_events(), 0);

    // Drained events are not delivered and are not counted as missed.
    assert!(scene.poll_events(sub).unwrap().is_empty());
    assert_eq!(scene.missed_events(sub), Some(0));

    scene.set_name(a, "a2").unwrap();
    assert_eq!(
        scene.poll_events(sub).unwrap(),
        vec![SceneEvent::ComponentSet {
            entity: a,
            component: "name".to_owned()
        }]
    );
    assert!(scene.poll_events(sub).unwrap().is_empty());
    assert_eq!(scene.missed_events(sub), Some(0));
    // Ordinary queued events still work exactly as before.
    assert_eq!(
        scene.events(),
        vec![SceneEvent::ComponentSet {
            entity: a,
            component: "name".to_owned()
        }]
    );
    assert_eq!(scene.dropped_events(), 0);
}

#[test]
fn scene_text_roundtrip_drops_subscriptions_and_clone_preserves_them() {
    let mut scene = Scene::new();
    let sub = scene.subscribe(SceneEventFilter::All).unwrap();
    let a = scene.spawn_named("a").unwrap();
    assert_eq!(scene.subscriptions_len(), 1);
    let text = scene.to_text();
    assert!(!text.contains("subscription"));

    let mut restored = Scene::from_text(&text).unwrap();
    assert_eq!(restored.to_text(), text);
    assert_eq!(restored.subscriptions_len(), 0);
    assert_eq!(restored.missed_events(sub), None);
    assert_eq!(
        restored.poll_events(sub),
        Err(SceneError::UnknownSubscription(sub))
    );
    // Sequence and subscription ids reset: the first new subscription is id 1.
    let restored_sub = restored.subscribe(SceneEventFilter::All).unwrap();
    assert_eq!(restored_sub.get(), 1);
    restored.set_name(a, "restored").unwrap();
    assert_eq!(
        restored.poll_events(restored_sub).unwrap(),
        vec![SceneEvent::ComponentSet {
            entity: a,
            component: "name".to_owned()
        }]
    );

    // Clone copies subscriptions, cursor state and the event sequence.
    assert_eq!(scene.poll_events(sub).unwrap().len(), 2);
    let mut clone = scene.clone();
    assert_eq!(clone.subscriptions_len(), 1);
    assert_eq!(clone.poll_events(sub).unwrap(), Vec::<SceneEvent>::new());
    clone.set_name(a, "clone").unwrap();
    assert_eq!(
        clone.poll_events(sub).unwrap(),
        vec![SceneEvent::ComponentSet {
            entity: a,
            component: "name".to_owned()
        }]
    );
    // The original scene did not receive the clone's mutation.
    assert!(scene.poll_events(sub).unwrap().is_empty());
    assert_eq!(scene.name(a), Some("a"));
    assert_eq!(clone.name(a), Some("clone"));
    // Subscription id allocation is cloned too.
    let next_in_original = scene.subscribe(SceneEventFilter::All).unwrap();
    let next_in_clone = clone.subscribe(SceneEventFilter::All).unwrap();
    assert_eq!(next_in_original.get(), 2);
    assert_eq!(next_in_clone.get(), 2);
}

#[test]
fn scene_clone_rollback_restores_subscriptions_events_and_equality_semantics() {
    let mut scene = Scene::new();
    let sub = scene
        .subscribe(SceneEventFilter::component("hp").unwrap())
        .unwrap();
    let root = scene.spawn_named("root").unwrap();
    scene
        .set_component(root, "hp", ComponentValue::Int(1))
        .unwrap();
    let backup = scene.clone();
    assert_eq!(backup, scene, "equality ignores subscription bookkeeping");
    let text = scene.to_text();

    // Mutate then roll back by restoring the clone.
    scene
        .set_component(root, "hp", ComponentValue::Int(2))
        .unwrap();
    let _ = scene.spawn();
    assert_ne!(scene.to_text(), text);
    scene = backup.clone();
    assert_eq!(scene.to_text(), text);
    assert_eq!(scene.subscriptions_len(), 1);
    assert_eq!(scene.missed_events(sub), Some(0));
    // Events queued before the backup survived and are delivered exactly once.
    let polled = scene.poll_events(sub).unwrap();
    assert_eq!(
        polled,
        vec![SceneEvent::ComponentSet {
            entity: root,
            component: "hp".to_owned()
        }]
    );
    assert!(scene.poll_events(sub).unwrap().is_empty());

    // Rollback restores dropped/missed accounting too.
    let mut small = Scene::with_event_capacity(1);
    let small_sub = small.subscribe(SceneEventFilter::All).unwrap();
    let snapshot = small.clone();
    let _ = small.spawn();
    let _ = small.spawn(); // evicts the first spawn -> missed 1
    assert_eq!(small.missed_events(small_sub), Some(1));
    assert_eq!(small.dropped_events(), 1);
    small = snapshot;
    assert_eq!(small.missed_events(small_sub), Some(0));
    assert_eq!(small.dropped_events(), 0);
    assert!(small.poll_events(small_sub).unwrap().is_empty());

    // Equality ignores subscriptions: a plain scene and a subscribed clone
    // with the same entities, events and limits compare equal.
    let mut plain = Scene::new();
    let mut subscribed = plain.clone();
    let _ = subscribed.subscribe(SceneEventFilter::All).unwrap();
    let _ = plain.spawn();
    let _ = subscribed.spawn();
    assert_eq!(plain, subscribed);
    assert_eq!(plain.to_text(), subscribed.to_text());
    // Limits still participate in equality.
    let limited = Scene::with_limits(trit_scene::SceneLimits {
        max_entities: 1,
        ..trit_scene::SceneLimits::default()
    });
    assert_ne!(plain, limited);
}
