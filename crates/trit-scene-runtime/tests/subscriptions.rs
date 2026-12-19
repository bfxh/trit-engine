//! Integration tests for event subscriptions, sequence cursors, missed events
//! and rollback/checkpoint interaction.

use std::cell::RefCell;
use std::rc::Rc;

use trit_scene::ComponentValue;
use trit_scene_runtime::{
    EventError, EventFilter, EventRecord, Events, Order, SceneRuntime, SceneRuntimeError, Stage,
    SubscriptionId, SystemContext, SystemError, MAX_SUBSCRIPTIONS,
};

fn record(tick: u64, name: &str, value: i64) -> EventRecord {
    EventRecord {
        tick,
        name: name.to_owned(),
        payload: ComponentValue::Int(value),
    }
}

#[test]
fn subscribe_all_receives_only_subsequent_events_and_polls_advance_cursor() {
    let mut events = Events::default();
    events.emit(0, "before", 0i64).unwrap();
    let sub = events.subscribe(EventFilter::All).unwrap();
    assert_eq!(events.subscriptions_len(), 1);
    assert_eq!(events.missed_events(sub), Some(0));
    assert_eq!(events.next_seq(), 1);

    events.emit(0, "a", 1i64).unwrap();
    events.emit(1, "b", 2i64).unwrap();
    assert_eq!(events.next_seq(), 3);
    assert_eq!(events.emitted_total(), 3);

    let polled = events.poll_events(sub).unwrap();
    assert_eq!(polled, vec![record(0, "a", 1), record(1, "b", 2)]);
    // Second poll without new events returns nothing (no duplicates).
    assert!(events.poll_events(sub).unwrap().is_empty());
    assert_eq!(events.missed_events(sub), Some(0));

    events.emit(2, "c", 3i64).unwrap();
    assert_eq!(events.poll_events(sub).unwrap(), vec![record(2, "c", 3)]);
    assert!(events.poll_events(sub).unwrap().is_empty());
    // Every record ever emitted is still queued and still visible via iter().
    assert_eq!(events.len(), 4);
}

#[test]
fn name_filter_receives_only_matching_events_and_skips_non_matching() {
    let mut events = Events::new(8).unwrap();
    let filter = EventFilter::name("hit").unwrap();
    assert_eq!(filter, EventFilter::Name("hit".to_owned()));
    assert!(filter.matches("hit"));
    assert!(!filter.matches("miss"));
    assert!(EventFilter::All.matches("anything"));
    assert!(EventFilter::all().matches("anything"));

    let hit_sub = events.subscribe(filter).unwrap();
    events.emit(0, "miss", 1i64).unwrap();
    events.emit(0, "hit", 2i64).unwrap();
    events.emit(0, "hit", 3i64).unwrap();
    events.emit(0, "other", 4i64).unwrap();

    assert_eq!(
        events.poll_events(hit_sub).unwrap(),
        vec![record(0, "hit", 2), record(0, "hit", 3)]
    );
    assert!(events.poll_events(hit_sub).unwrap().is_empty());

    // Non-matching events skipped by an earlier poll are never returned later,
    // even when they would match a future poll's window.
    events.emit(1, "miss", 5i64).unwrap();
    events.emit(1, "hit", 6i64).unwrap();
    assert_eq!(
        events.poll_events(hit_sub).unwrap(),
        vec![record(1, "hit", 6)]
    );
    assert_eq!(events.missed_events(hit_sub), Some(0));
}

#[test]
fn invalid_filter_name_and_subscription_limit() {
    assert_eq!(
        EventFilter::name("Bad").unwrap_err(),
        EventError::InvalidName("Bad".to_owned())
    );
    let mut events = Events::new(4).unwrap();
    let error = events
        .subscribe(EventFilter::Name("has space".to_owned()))
        .unwrap_err();
    assert_eq!(error, EventError::InvalidName("has space".to_owned()));
    assert_eq!(events.subscriptions_len(), 0);

    let mut ids = Vec::new();
    for index in 0..MAX_SUBSCRIPTIONS {
        let id = events.subscribe(EventFilter::All).unwrap();
        assert_eq!(id.get(), u64::try_from(index + 1).unwrap());
        ids.push(id);
    }
    assert_eq!(events.subscriptions_len(), MAX_SUBSCRIPTIONS);
    let error = events.subscribe(EventFilter::All).unwrap_err();
    assert_eq!(
        error,
        EventError::LimitExceeded {
            what: "subscriptions",
            limit: MAX_SUBSCRIPTIONS,
        }
    );
    assert!(error.to_string().contains("subscriptions limit"));
    assert_eq!(events.subscriptions_len(), MAX_SUBSCRIPTIONS);

    // An invalid filter is rejected before the limit check.
    assert!(matches!(
        events.subscribe(EventFilter::Name("UPPER".to_owned())),
        Err(EventError::InvalidName(_))
    ));

    let first = ids[0];
    assert!(events.unsubscribe(first));
    assert!(!events.unsubscribe(first));
    assert_eq!(events.subscriptions_len(), MAX_SUBSCRIPTIONS - 1);
    let replacement = events.subscribe(EventFilter::All).unwrap();
    assert_eq!(
        replacement.get(),
        u64::try_from(MAX_SUBSCRIPTIONS + 1).unwrap()
    );
    assert_eq!(events.subscriptions_len(), MAX_SUBSCRIPTIONS);

    assert_eq!(SubscriptionId::new(0), None);
    assert_eq!(SubscriptionId::new(7).unwrap().get(), 7);
    assert_eq!(SubscriptionId::new(7).unwrap().to_string(), "7");
}

#[test]
fn unknown_subscription_errors_and_missed_events_none() {
    let mut events = Events::new(4).unwrap();
    let unknown = SubscriptionId::new(99).unwrap();
    let error = events.poll_events(unknown).unwrap_err();
    assert_eq!(error, EventError::UnknownSubscription(unknown));
    assert!(error.to_string().contains("unknown subscription"));
    assert!(error.to_string().contains("99"));
    assert_eq!(events.missed_events(unknown), None);
    assert!(!events.unsubscribe(unknown));

    let sub = events.subscribe(EventFilter::All).unwrap();
    events.emit(0, "a", 1i64).unwrap();
    assert!(events.unsubscribe(sub));
    assert_eq!(
        events.poll_events(sub),
        Err(EventError::UnknownSubscription(sub))
    );
    assert_eq!(events.missed_events(sub), None);
    assert_eq!(events.subscriptions_len(), 0);
    // The unread record stays queued for other consumers.
    assert_eq!(events.len(), 1);
}

#[test]
fn evicted_unread_events_count_as_missed_and_are_not_returned() {
    let mut events = Events::new(3).unwrap();
    let all = events.subscribe(EventFilter::All).unwrap();
    let hits = events.subscribe(EventFilter::name("hit").unwrap()).unwrap();

    events.emit(0, "hit", 1i64).unwrap(); // seq 0
    events.emit(0, "miss", 2i64).unwrap(); // seq 1
    events.emit(0, "hit", 3i64).unwrap(); // seq 2
    events.emit(1, "hit", 4i64).unwrap(); // seq 3 evicts seq 0 (unread hit)
    assert_eq!(events.missed_events(all), Some(1));
    assert_eq!(events.missed_events(hits), Some(1));
    events.emit(1, "miss", 5i64).unwrap(); // seq 4 evicts seq 1 (unread miss)
    assert_eq!(events.missed_events(all), Some(2));
    assert_eq!(events.missed_events(hits), Some(1));
    events.emit(2, "hit", 6i64).unwrap(); // seq 5 evicts seq 2 (unread hit)
    assert_eq!(events.missed_events(all), Some(3));
    assert_eq!(events.missed_events(hits), Some(2));
    assert_eq!(events.dropped_events(), 3);

    // Queue now holds seq 3, 4, 5.
    let all_records = events.poll_events(all).unwrap();
    assert_eq!(
        all_records,
        vec![
            record(1, "hit", 4),
            record(1, "miss", 5),
            record(2, "hit", 6)
        ]
    );
    let hit_records = events.poll_events(hits).unwrap();
    assert_eq!(hit_records, vec![record(1, "hit", 4), record(2, "hit", 6)]);
    assert!(events.poll_events(all).unwrap().is_empty());
    assert!(events.poll_events(hits).unwrap().is_empty());
    assert_eq!(events.missed_events(all), Some(3));
    assert_eq!(events.missed_events(hits), Some(2));

    // After polling, later evictions of already-read records are not missed.
    events.emit(3, "hit", 7i64).unwrap(); // seq 6 evicts seq 3 (already read)
    assert_eq!(events.missed_events(all), Some(3));
    assert_eq!(events.missed_events(hits), Some(2));
    assert_eq!(events.poll_events(all).unwrap(), vec![record(3, "hit", 7)]);
    assert_eq!(events.poll_events(hits).unwrap(), vec![record(3, "hit", 7)]);
}

#[test]
fn poll_after_partial_read_and_eviction_counts_only_unread_evictions() {
    let mut events = Events::new(2).unwrap();
    let sub = events.subscribe(EventFilter::All).unwrap();
    events.emit(0, "a", 0i64).unwrap(); // seq 0
    events.emit(0, "b", 1i64).unwrap(); // seq 1
    assert_eq!(
        events.poll_events(sub).unwrap(),
        vec![record(0, "a", 0), record(0, "b", 1)]
    );

    events.emit(0, "c", 2i64).unwrap(); // seq 2 evicts seq 0 (read)
    events.emit(0, "d", 3i64).unwrap(); // seq 3 evicts seq 1 (read)
    assert_eq!(events.missed_events(sub), Some(0));

    events.emit(0, "e", 4i64).unwrap(); // seq 4 evicts seq 2 (unread)
    assert_eq!(events.missed_events(sub), Some(1));
    assert_eq!(
        events.poll_events(sub).unwrap(),
        vec![record(0, "d", 3), record(0, "e", 4)]
    );
    // seq 4 was read before it could be evicted: not missed.
    events.emit(0, "f", 5i64).unwrap();
    assert_eq!(events.missed_events(sub), Some(1));
    assert_eq!(events.poll_events(sub).unwrap(), vec![record(0, "f", 5)]);
}

#[test]
fn unsubscribe_stops_delivery_and_new_subscription_starts_at_tail() {
    let mut events = Events::new(8).unwrap();
    events.emit(0, "old", 0i64).unwrap();
    let first = events.subscribe(EventFilter::All).unwrap();
    events.emit(0, "a", 1i64).unwrap();
    // Created at next_seq == 2: must not receive "old" (seq 0) or "a" (seq 1).
    let second = events.subscribe(EventFilter::All).unwrap();
    assert!(second.get() > first.get());

    assert!(events.unsubscribe(first));
    assert!(!events.unsubscribe(first));
    assert_eq!(
        events.poll_events(first),
        Err(EventError::UnknownSubscription(first))
    );
    assert!(events.poll_events(second).unwrap().is_empty());

    events.emit(0, "b", 2i64).unwrap();
    assert_eq!(events.poll_events(second).unwrap(), vec![record(0, "b", 2)]);

    let third = events.subscribe(EventFilter::All).unwrap();
    assert!(third.get() > second.get());
    events.emit(0, "c", 3i64).unwrap();
    assert_eq!(events.poll_events(third).unwrap(), vec![record(0, "c", 3)]);
    // The second subscription is still live and reads "c" exactly once too.
    assert_eq!(events.poll_events(second).unwrap(), vec![record(0, "c", 3)]);
    assert!(events.poll_events(second).unwrap().is_empty());
    assert!(events.poll_events(third).unwrap().is_empty());
}

#[test]
fn drain_and_clear_discard_without_counting_missed() {
    let mut events = Events::new(4).unwrap();
    let sub = events.subscribe(EventFilter::All).unwrap();
    events.emit(0, "a", 1i64).unwrap();
    events.emit(0, "b", 2i64).unwrap();
    assert_eq!(events.drain().len(), 2);
    assert!(events.poll_events(sub).unwrap().is_empty());
    assert_eq!(events.missed_events(sub), Some(0));

    events.emit(0, "c", 3i64).unwrap();
    assert_eq!(events.poll_events(sub).unwrap(), vec![record(0, "c", 3)]);

    events.emit(0, "d", 4i64).unwrap();
    events.emit(0, "e", 5i64).unwrap();
    events.clear();
    assert!(events.poll_events(sub).unwrap().is_empty());
    assert_eq!(events.missed_events(sub), Some(0));

    events.emit(0, "f", 6i64).unwrap();
    assert_eq!(events.poll_events(sub).unwrap(), vec![record(0, "f", 6)]);
    assert_eq!(events.emitted_total(), 6);
    assert_eq!(events.dropped_events(), 0);
    assert_eq!(events.missed_events(sub), Some(0));
}

#[test]
fn subscriptions_and_sequence_survive_runtime_rollback() {
    let runtime_events = Events::new(8).unwrap();
    let mut runtime =
        SceneRuntime::with_events(trit_scene::Scene::new(), 10, runtime_events).unwrap();
    let recorded_sub: Rc<RefCell<Option<SubscriptionId>>> = Rc::new(RefCell::new(None));
    let recorder = Rc::clone(&recorded_sub);
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "emitter",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    let sub = ctx.events.subscribe(EventFilter::All)?;
                    *recorder.borrow_mut() = Some(sub);
                    ctx.emit("tick.event", i64::try_from(tick).unwrap())?;
                    Ok(())
                },
            ),
        )
        .unwrap();
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "failer",
            Order::new().after("emitter"),
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                if ctx.time.tick == 1 {
                    return Err(SystemError::new("fail at tick 1"));
                }
                Ok(())
            }),
        )
        .unwrap();

    runtime.step().unwrap();
    assert_eq!(runtime.events().subscriptions_len(), 1);
    assert_eq!(runtime.events().len(), 1);
    let before = runtime.events().clone();
    let sub_from_step0 = recorded_sub.borrow().unwrap();
    assert_eq!(sub_from_step0.get(), 1);
    assert_eq!(runtime.events().missed_events(sub_from_step0), Some(0));

    // Tick 1: emitter subscribes (id 2) and emits, then failer fails; the
    // entire events state rolls back to just after step 0.
    let error = runtime.step().unwrap_err();
    assert!(matches!(error, SceneRuntimeError::SystemFailed { .. }));
    assert_eq!(runtime.events(), &before);
    assert_eq!(runtime.events().subscriptions_len(), 1);
    assert_eq!(runtime.events().len(), 1);
    assert_eq!(runtime.events().next_seq(), 1);
    let sub_from_failed_step = recorded_sub.borrow().unwrap();
    assert_eq!(sub_from_failed_step.get(), 2);
    assert_eq!(
        runtime.events_mut().poll_events(sub_from_failed_step),
        Err(EventError::UnknownSubscription(sub_from_failed_step))
    );
    assert_eq!(runtime.events().missed_events(sub_from_failed_step), None);
    // The step-0 subscription was created before step 0's event, so it reads it.
    assert_eq!(
        runtime.events_mut().poll_events(sub_from_step0).unwrap(),
        vec![record(0, "tick.event", 0)]
    );

    runtime.schedule_mut().set_enabled("failer", false).unwrap();
    runtime.step().unwrap();
    let sub_from_step1 = recorded_sub.borrow().unwrap();
    assert_eq!(sub_from_step1.get(), 2);
    assert_eq!(runtime.events().len(), 2);
    let polled = runtime.events_mut().poll_events(sub_from_step1).unwrap();
    assert_eq!(polled, vec![record(1, "tick.event", 1)]);
    assert!(runtime
        .events_mut()
        .poll_events(sub_from_step1)
        .unwrap()
        .is_empty());
    // Step 0's subscription has only the new tick-1 event left to read.
    assert_eq!(
        runtime.events_mut().poll_events(sub_from_step0).unwrap(),
        vec![record(1, "tick.event", 1)]
    );
}

#[test]
fn events_clone_and_eq_include_subscriptions_sequence_and_counters() {
    let mut events = Events::new(8).unwrap();
    events.emit(0, "a", 1i64).unwrap();
    let sub = events.subscribe(EventFilter::All).unwrap();
    events.emit(0, "b", 2i64).unwrap();
    let snapshot = events.clone();
    assert_eq!(events, snapshot);
    assert_eq!(snapshot.missed_events(sub), Some(0));

    let clone_polled = snapshot.clone();
    assert_eq!(events.poll_events(sub).unwrap(), vec![record(0, "b", 2)]);
    // Polling advanced the cursor, so the pre-poll snapshot differs.
    assert_ne!(events, clone_polled);
    // The snapshot still returns the event when polled itself.
    let mut snapshot_polled = clone_polled;
    assert_eq!(
        snapshot_polled.poll_events(sub).unwrap(),
        vec![record(0, "b", 2)]
    );
    assert_eq!(events, snapshot_polled);

    events.emit(0, "c", 3i64).unwrap();
    assert_ne!(events, snapshot_polled);
    assert_eq!(events.next_seq(), 3);
    assert_eq!(snapshot_polled.next_seq(), 2);
}
