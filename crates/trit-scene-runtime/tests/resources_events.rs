//! Integration tests for `Resources` and `Events`.

use trit_scene::{
    ComponentValue, SceneError, MAX_COLLECTION_LEN, MAX_STRING_BYTES, MAX_VALUE_DEPTH,
};
use trit_scene_runtime::{
    EventError, EventRecord, Events, Resources, SceneRuntimeError, DEFAULT_EVENT_CAPACITY,
    MAX_EVENT_CAPACITY, MAX_RESOURCES,
};

#[test]
fn resources_insert_get_replace_remove_and_typed_getters() {
    let mut resources = Resources::new();
    assert!(resources.is_empty());
    assert_eq!(resources.get("missing"), None);
    assert_eq!(resources.insert("player.hp", 100i64).unwrap(), None);
    assert_eq!(
        resources.insert("player.hp", 75i64).unwrap(),
        Some(ComponentValue::Int(100))
    );
    assert_eq!(resources.get_i64("player.hp"), Some(75));
    assert_eq!(resources.get_f64("player.hp"), None);
    assert_eq!(resources.get_bool("player.hp"), None);
    assert_eq!(resources.get_str("player.hp"), None);
    assert_eq!(resources.get_vec3i("player.hp"), None);

    resources.insert("speed", 1.5f64).unwrap();
    resources.insert("enabled", true).unwrap();
    resources.insert("title", "Demo").unwrap();
    resources.insert("offset", [1i64, -2, 3]).unwrap();
    assert_eq!(resources.get_f64("speed"), Some(1.5));
    assert_eq!(resources.get_bool("enabled"), Some(true));
    assert_eq!(resources.get_str("title"), Some("Demo"));
    assert_eq!(resources.get_vec3i("offset"), Some([1, -2, 3]));
    assert_eq!(resources.get_i64("speed"), None);
    assert_eq!(resources.get_bool("title"), None);
    assert_eq!(resources.get_str("offset"), None);
    assert_eq!(resources.get_vec3i("enabled"), None);

    assert!(resources.contains("speed"));
    assert_eq!(resources.len(), 5);
    assert_eq!(resources.remove("speed"), Some(ComponentValue::Float(1.5)));
    assert_eq!(resources.remove("speed"), None);
    assert!(!resources.contains("speed"));
    assert_eq!(resources.len(), 4);

    let snapshot = resources.clone();
    assert_eq!(resources, snapshot);
    resources.clear();
    assert!(resources.is_empty());
    assert_ne!(resources, snapshot);
    assert_eq!(Resources::default(), Resources::new());
}

#[test]
fn resources_iterate_in_sorted_name_order() {
    let mut resources = Resources::new();
    for (name, value) in [
        ("zeta", 1i64),
        ("alpha", 2),
        ("mid-1", 3),
        ("a.b", 4),
        ("a_b", 5),
        ("a0", 6),
    ] {
        resources.insert(name, value).unwrap();
    }
    let names: Vec<&str> = resources.iter().map(|(name, _)| name).collect();
    assert_eq!(names, vec!["a.b", "a0", "a_b", "alpha", "mid-1", "zeta"]);
    let pairs: Vec<(&str, i64)> = resources
        .iter()
        .map(|(name, value)| (name, value.as_i64().unwrap()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("a.b", 4),
            ("a0", 6),
            ("a_b", 5),
            ("alpha", 2),
            ("mid-1", 3),
            ("zeta", 1),
        ]
    );
    let mut via_ref = Vec::new();
    for (name, value) in &resources {
        via_ref.push((name, value.as_i64().unwrap()));
    }
    assert_eq!(via_ref, pairs);
}

#[test]
fn resources_reject_invalid_names_and_values_without_mutation() {
    let mut resources = Resources::new();
    resources.insert("keep", 5i64).unwrap();
    let long_name = "n".repeat(65);
    for bad in [
        "",
        "Upper",
        "has space",
        "slash/name",
        "dot!",
        long_name.as_str(),
    ] {
        let error = resources.insert(bad, 1i64).unwrap_err();
        assert_eq!(
            error,
            SceneRuntimeError::InvalidResourceName(bad.to_owned())
        );
        assert!(error.to_string().contains("invalid resource name"));
    }
    assert_eq!(resources.len(), 1);
    assert_eq!(resources.get_i64("keep"), Some(5));

    let nan = resources.insert("nan", f64::NAN).unwrap_err();
    assert!(matches!(
        nan,
        SceneRuntimeError::InvalidResourceValue(SceneError::InvalidComponentValue(_))
    ));
    let inf = resources.insert("inf", f64::INFINITY).unwrap_err();
    assert!(matches!(
        inf,
        SceneRuntimeError::InvalidResourceValue(SceneError::InvalidComponentValue(_))
    ));
    let neg_inf = resources.insert("neg", f64::NEG_INFINITY).unwrap_err();
    assert!(matches!(
        neg_inf,
        SceneRuntimeError::InvalidResourceValue(SceneError::InvalidComponentValue(_))
    ));

    let long_text = "x".repeat(MAX_STRING_BYTES + 1);
    let error = resources.insert("long-text", long_text).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidResourceValue(SceneError::StringTooLong {
            bytes: MAX_STRING_BYTES + 1,
            limit: MAX_STRING_BYTES,
        })
    );

    let long_list = ComponentValue::List(vec![ComponentValue::Null; MAX_COLLECTION_LEN + 1]);
    let error = resources.insert("long-list", long_list).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidResourceValue(SceneError::ValueTooLong {
            len: MAX_COLLECTION_LEN + 1,
            limit: MAX_COLLECTION_LEN,
        })
    );

    let mut deep = ComponentValue::Null;
    for _ in 0..=MAX_VALUE_DEPTH {
        deep = ComponentValue::List(vec![deep]);
    }
    let error = resources.insert("deep", deep).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidResourceValue(SceneError::ValueTooDeep {
            limit: MAX_VALUE_DEPTH,
        })
    );

    // A failed overwrite leaves the previous value intact.
    let error = resources.insert("keep", f64::NAN).unwrap_err();
    assert!(matches!(
        error,
        SceneRuntimeError::InvalidResourceValue(SceneError::InvalidComponentValue(_))
    ));
    assert_eq!(resources.get_i64("keep"), Some(5));
    assert_eq!(resources.len(), 1);
    assert!(!resources.contains("nan"));
    assert!(!resources.contains("long-text"));
    assert!(!resources.contains("long-list"));
    assert!(!resources.contains("deep"));
}

#[test]
fn resources_enforce_capacity_but_allow_replacement() {
    let mut resources = Resources::new();
    for index in 0..MAX_RESOURCES {
        resources
            .insert(&format!("r{index}"), i64::try_from(index).unwrap())
            .unwrap();
    }
    assert_eq!(resources.len(), MAX_RESOURCES);

    let error = resources.insert("one-too-many", 1i64).unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::LimitExceeded {
            what: "resources",
            limit: MAX_RESOURCES,
        }
    );
    assert_eq!(resources.len(), MAX_RESOURCES);
    assert!(!resources.contains("one-too-many"));

    // Replacing an existing resource is allowed at capacity.
    assert_eq!(
        resources.insert("r0", -1i64).unwrap(),
        Some(ComponentValue::Int(0))
    );
    assert_eq!(resources.get_i64("r0"), Some(-1));
    let error = resources
        .insert("r0", ComponentValue::Float(f64::NAN))
        .unwrap_err();
    assert_eq!(
        error,
        SceneRuntimeError::InvalidResourceValue(SceneError::InvalidComponentValue(
            "float must be finite".to_owned()
        ))
    );
    assert_eq!(resources.get_i64("r0"), Some(-1));

    // Removing one entry makes room for exactly one new resource.
    assert_eq!(resources.remove("r1"), Some(ComponentValue::Int(1)));
    assert_eq!(resources.insert("new-after-remove", 9i64).unwrap(), None);
    assert_eq!(resources.len(), MAX_RESOURCES);
    assert_eq!(
        resources.insert("still-full", 0i64).unwrap_err(),
        SceneRuntimeError::LimitExceeded {
            what: "resources",
            limit: MAX_RESOURCES,
        }
    );

    let snapshot = resources.clone();
    assert_eq!(snapshot, resources);
}

#[test]
fn events_fifo_eviction_drain_and_clear() {
    let mut events = Events::new(3).unwrap();
    assert_eq!(events.capacity(), 3);
    assert!(events.is_empty());
    assert_eq!(events.dropped_events(), 0);
    assert_eq!(events.emitted_total(), 0);

    for index in 0..5u64 {
        let name = format!("event.{index}");
        events
            .emit(index, name.as_str(), i64::try_from(index).unwrap())
            .unwrap();
    }
    assert_eq!(events.len(), 3);
    assert_eq!(events.dropped_events(), 2);
    assert_eq!(events.emitted_total(), 5);

    let records: Vec<EventRecord> = events.iter().cloned().collect();
    assert_eq!(
        records[0],
        EventRecord {
            tick: 2,
            name: "event.2".to_owned(),
            payload: ComponentValue::Int(2),
        }
    );
    assert_eq!(records[1].tick, 3);
    assert_eq!(records[1].name, "event.3");
    assert_eq!(records[1].payload, ComponentValue::Int(3));
    assert_eq!(records[2].tick, 4);
    assert_eq!(records[2].name, "event.4");
    assert_eq!(records[2].payload, ComponentValue::Int(4));

    let mut via_ref = Vec::new();
    for record in &events {
        via_ref.push(record.tick);
    }
    assert_eq!(via_ref, vec![2, 3, 4]);

    let drained = events.drain();
    assert_eq!(drained, records);
    assert!(events.is_empty());
    // Draining keeps the counters.
    assert_eq!(events.dropped_events(), 2);
    assert_eq!(events.emitted_total(), 5);

    events.emit(5, "after", true).unwrap();
    assert_eq!(
        events.take_events(),
        vec![EventRecord {
            tick: 5,
            name: "after".to_owned(),
            payload: ComponentValue::Bool(true),
        }]
    );
    assert!(events.is_empty());
    assert_eq!(events.emitted_total(), 6);

    events.emit(6, "clear-me", 1i64).unwrap();
    events.clear();
    assert!(events.is_empty());
    assert_eq!(events.dropped_events(), 2);
    assert_eq!(events.emitted_total(), 7);
}

#[test]
fn events_capacity_bounds_and_default() {
    let events = Events::default();
    assert_eq!(events.capacity(), DEFAULT_EVENT_CAPACITY);
    assert!(events.is_empty());
    assert_eq!(events.dropped_events(), 0);
    assert_eq!(events.emitted_total(), 0);

    let error = Events::new(0).unwrap_err();
    assert_eq!(error, EventError::InvalidCapacity(0));
    assert!(error.to_string().contains("event capacity"));
    let too_large = MAX_EVENT_CAPACITY + 1;
    assert_eq!(
        Events::new(too_large).unwrap_err(),
        EventError::InvalidCapacity(too_large)
    );
    let max = Events::new(MAX_EVENT_CAPACITY).unwrap();
    assert_eq!(max.capacity(), MAX_EVENT_CAPACITY);

    let mut one = Events::new(1).unwrap();
    one.emit(0, "a", 1i64).unwrap();
    one.emit(1, "b", 2i64).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one.dropped_events(), 1);
    assert_eq!(one.emitted_total(), 2);
    assert_eq!(
        one.iter().next().map(|record| record.name.as_str()),
        Some("b")
    );
    assert_eq!(
        one.take_events(),
        vec![EventRecord {
            tick: 1,
            name: "b".to_owned(),
            payload: ComponentValue::Int(2),
        }]
    );
}

#[test]
fn events_reject_invalid_names_and_payloads_without_side_effects() {
    let mut events = Events::new(2).unwrap();
    events.emit(0, "ok", 1i64).unwrap();

    let long_name = "n".repeat(65);
    for bad in [
        "",
        "Bad",
        "has space",
        "UPPER",
        "bad/name",
        long_name.as_str(),
    ] {
        let error = events.emit(1, bad, 1i64).unwrap_err();
        assert_eq!(error, EventError::InvalidName(bad.to_owned()));
        assert!(error.to_string().contains("invalid event name"));
    }

    let nan = events.emit(1, "nan", f64::NAN).unwrap_err();
    assert!(matches!(
        nan,
        EventError::InvalidValue(SceneError::InvalidComponentValue(_))
    ));
    let inf = events.emit(1, "inf", f64::INFINITY).unwrap_err();
    assert!(matches!(
        inf,
        EventError::InvalidValue(SceneError::InvalidComponentValue(_))
    ));
    let long_text = "x".repeat(MAX_STRING_BYTES + 1);
    let error = events.emit(1, "long", long_text).unwrap_err();
    assert_eq!(
        error,
        EventError::InvalidValue(SceneError::StringTooLong {
            bytes: MAX_STRING_BYTES + 1,
            limit: MAX_STRING_BYTES,
        })
    );
    let too_long = ComponentValue::List(vec![ComponentValue::Null; MAX_COLLECTION_LEN + 1]);
    let error = events.emit(1, "list", too_long).unwrap_err();
    assert_eq!(
        error,
        EventError::InvalidValue(SceneError::ValueTooLong {
            len: MAX_COLLECTION_LEN + 1,
            limit: MAX_COLLECTION_LEN,
        })
    );

    // Nothing changed: same single record, no drops, same emitted total.
    assert_eq!(events.len(), 1);
    assert_eq!(events.dropped_events(), 0);
    assert_eq!(events.emitted_total(), 1);
    assert_eq!(
        events.iter().next(),
        Some(&EventRecord {
            tick: 0,
            name: "ok".to_owned(),
            payload: ComponentValue::Int(1),
        })
    );

    // Clones capture queue and counters for rollback.
    let snapshot = events.clone();
    events.emit(1, "second", 2i64).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events.dropped_events(), 0);
    assert_eq!(events.emitted_total(), 2);

    // Rejected emits on a full queue do not evict anything or count a drop.
    let full_snapshot = events.clone();
    let error = events.emit(2, "bad name", 3i64).unwrap_err();
    assert_eq!(error, EventError::InvalidName("bad name".to_owned()));
    let error = events.emit(2, "nan", f64::NAN).unwrap_err();
    assert!(matches!(
        error,
        EventError::InvalidValue(SceneError::InvalidComponentValue(_))
    ));
    assert_eq!(events, full_snapshot);
    assert_eq!(events.len(), 2);
    assert_eq!(events.dropped_events(), 0);
    assert_eq!(events.emitted_total(), 2);

    events.emit(2, "third", 3i64).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events.dropped_events(), 1);
    assert_eq!(events.emitted_total(), 3);
    assert_ne!(events, snapshot);
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot.dropped_events(), 0);
    assert_eq!(snapshot.emitted_total(), 1);
    events = snapshot.clone();
    assert_eq!(events, snapshot);
}
