// Snapshot history, delta selection and encoded metadata tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn history_selects_delta_or_full_and_records_ack() {
    assert_eq!(
        SnapshotHistory::new(0),
        Err(NetcodeError::InvalidHistoryCapacity {
            capacity: 0,
            limit: MAX_HISTORY_CAPACITY,
        })
    );
    assert_eq!(
        SnapshotHistory::new(MAX_HISTORY_CAPACITY + 1),
        Err(NetcodeError::InvalidHistoryCapacity {
            capacity: MAX_HISTORY_CAPACITY + 1,
            limit: MAX_HISTORY_CAPACITY,
        })
    );

    let default_history = SnapshotHistory::default();
    assert_eq!(default_history.capacity(), DEFAULT_HISTORY_CAPACITY);
    assert!(default_history.is_empty());
    assert_eq!(default_history.len(), 0);
    assert_eq!(default_history.last_acked_tick(), None);

    let s0 = simple_snapshot(0, 10);
    let s1 = simple_snapshot(1, 11);
    let s2 = simple_snapshot(2, 12);

    let mut history = SnapshotHistory::new(2).unwrap();
    history.push(s0.clone()).unwrap();
    history.push(s1.clone()).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history.get(0), Some(&s0));
    assert_eq!(history.get(1), Some(&s1));
    assert_eq!(history.get(2), None);

    // Invalid snapshots are rejected without changing the history.
    let mut invalid = ReplicationSnapshot::new(9);
    invalid.entities.insert(EntityId(0), BTreeMap::new());
    assert!(history.push(invalid).is_err());
    assert_eq!(history.len(), 2);

    // Pushing the same tick replaces the stored snapshot.
    let s1_updated = simple_snapshot(1, 111);
    history.push(s1_updated.clone()).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history.get(1), Some(&s1_updated));

    // Capacity evicts the oldest pushed snapshot.
    history.push(s2.clone()).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history.get(0), None);
    assert_eq!(history.get(1), Some(&s1_updated));
    assert_eq!(history.get(2), Some(&s2));

    // Without an acknowledgement (or with an unknown baseline tick) the
    // encoder emits a full snapshot.
    let full = history.encode_for(None, &s2).unwrap();
    assert_eq!(full.kind, SnapshotKind::Full);
    assert_eq!(full.base_tick, None);
    assert_eq!(full.tick, 2);
    assert_eq!(full.bytes, encode_full(&s2).unwrap());
    assert_eq!(full.decode().unwrap(), DecodedSnapshot::Full(s2.clone()));

    let missing_baseline = history.encode_for(Some(0), &s2).unwrap();
    assert_eq!(missing_baseline.kind, SnapshotKind::Full);
    assert_eq!(missing_baseline.base_tick, None);
    assert_eq!(missing_baseline.bytes, full.bytes);

    let invalid_current = {
        let mut snapshot = ReplicationSnapshot::new(3);
        snapshot.entities.insert(EntityId(0), BTreeMap::new());
        snapshot
    };
    assert!(history.encode_for(None, &invalid_current).is_err());

    // With a known acknowledged baseline the encoder emits a delta.
    let delta_encoded = history.encode_for(Some(1), &s2).unwrap();
    assert_eq!(delta_encoded.kind, SnapshotKind::Delta);
    assert_eq!(delta_encoded.base_tick, Some(1));
    assert_eq!(delta_encoded.tick, 2);
    let expected_delta = compute_delta(&s1_updated, &s2).unwrap();
    assert_eq!(delta_encoded.bytes, encode_delta(&expected_delta).unwrap());
    match delta_encoded.decode().unwrap() {
        DecodedSnapshot::Delta(delta) => {
            assert_eq!(delta, expected_delta);
            assert_eq!(delta.apply(history.get(1).unwrap()).unwrap(), s2);
        }
        DecodedSnapshot::Full(_) => panic!("expected delta"),
    }
    // For a client already at tick 2 the delta is empty but still valid.
    let empty_delta = history.encode_for(Some(2), &s2).unwrap();
    assert_eq!(empty_delta.kind, SnapshotKind::Delta);
    assert_eq!(empty_delta.base_tick, Some(2));
    match empty_delta.decode().unwrap() {
        DecodedSnapshot::Delta(delta) => {
            assert!(delta.is_empty());
            assert_eq!(delta.apply(&s2).unwrap(), s2);
        }
        DecodedSnapshot::Full(_) => panic!("expected delta"),
    }

    // Acknowledgements are monotonic.
    history.ack(3);
    assert_eq!(history.last_acked_tick(), Some(3));
    history.ack(2);
    assert_eq!(history.last_acked_tick(), Some(3));
    history.ack(7);
    assert_eq!(history.last_acked_tick(), Some(7));
}

#[test]
fn encoded_snapshot_decode_verifies_metadata() {
    let base = simple_snapshot(4, 1);
    let current = simple_snapshot(5, 2);
    let full = EncodedSnapshot {
        bytes: encode_full(&current).unwrap(),
        kind: SnapshotKind::Full,
        base_tick: None,
        tick: 5,
    };
    let delta = EncodedSnapshot {
        bytes: encode_delta(&compute_delta(&base, &current).unwrap()).unwrap(),
        kind: SnapshotKind::Delta,
        base_tick: Some(4),
        tick: 5,
    };
    assert_eq!(full.decode().unwrap(), DecodedSnapshot::Full(current));
    assert_eq!(
        delta.decode().unwrap(),
        DecodedSnapshot::Delta(compute_delta(&base, &simple_snapshot(5, 2)).unwrap())
    );

    let mut wrong_tick = full.clone();
    wrong_tick.tick = 6;
    assert_eq!(
        wrong_tick.decode(),
        Err(NetcodeError::MetadataMismatch("tick"))
    );

    let mut wrong_kind = full.clone();
    wrong_kind.kind = SnapshotKind::Delta;
    wrong_kind.base_tick = Some(4);
    assert_eq!(
        wrong_kind.decode(),
        Err(NetcodeError::MetadataMismatch("kind"))
    );

    let mut full_with_base = full.clone();
    full_with_base.base_tick = Some(4);
    assert_eq!(
        full_with_base.decode(),
        Err(NetcodeError::MetadataMismatch("base_tick"))
    );

    let mut wrong_base = delta.clone();
    wrong_base.base_tick = Some(3);
    assert_eq!(
        wrong_base.decode(),
        Err(NetcodeError::MetadataMismatch("base_tick"))
    );

    let mut wrong_delta_tick = delta;
    wrong_delta_tick.tick = 99;
    assert_eq!(
        wrong_delta_tick.decode(),
        Err(NetcodeError::MetadataMismatch("tick"))
    );

    let mut wrong_delta_kind = full;
    wrong_delta_kind.kind = SnapshotKind::Delta;
    wrong_delta_kind.base_tick = Some(4);
    assert_eq!(
        wrong_delta_kind.decode(),
        Err(NetcodeError::MetadataMismatch("kind"))
    );
}
