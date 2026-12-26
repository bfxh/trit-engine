// Round-trip, determinism and delta-size tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn full_roundtrip_covers_all_value_variants() {
    let mut snapshot = ReplicationSnapshot::new(u64::MAX);
    let mut map = BTreeMap::new();
    map.insert("zebra".to_owned(), ComponentValue::Null);
    map.insert(
        "ä".to_owned(),
        ComponentValue::Text("héllo 🌍 \u{0}\n\t\"quoted\"".to_owned()),
    );
    map.insert(
        "a".to_owned(),
        ComponentValue::List(vec![
            ComponentValue::Bool(true),
            ComponentValue::Bool(false),
            ComponentValue::Int(i64::MIN),
            ComponentValue::Int(i64::MAX),
            ComponentValue::Int(0),
            ComponentValue::Float(-1.5),
            ComponentValue::Float(0.25),
            ComponentValue::Float(f64::MAX),
            ComponentValue::Float(f64::MIN_POSITIVE),
            ComponentValue::Vec3i([i64::MIN, 0, i64::MAX]),
            ComponentValue::List(vec![
                ComponentValue::Null,
                ComponentValue::Map(BTreeMap::from([("k".to_owned(), ComponentValue::Int(-7))])),
            ]),
        ]),
    );
    put(
        &mut snapshot,
        entity(1),
        &[
            ("everything", ComponentValue::Map(map)),
            ("nothing", ComponentValue::Null),
            ("neg_zero", ComponentValue::Float(-0.0)),
            ("empty_list", ComponentValue::List(Vec::new())),
            ("empty_map", ComponentValue::Map(BTreeMap::new())),
            ("empty_text", ComponentValue::Text(String::new())),
        ],
    );
    // Entity with zero components.
    put(&mut snapshot, entity(2), &[]);
    // Extreme entity id.
    put(
        &mut snapshot,
        EntityId(u64::MAX),
        &[("id", ComponentValue::Int(1))],
    );

    let bytes = encode_full(&snapshot).unwrap();
    let decoded = decode_full(&bytes).unwrap();
    assert_eq!(decoded, snapshot);
    assert_eq!(decoded.tick, u64::MAX);
    let order: Vec<u64> = decoded.entities.keys().map(|id| id.get()).collect();
    assert_eq!(order, vec![1, 2, u64::MAX]);
    assert!(decoded.get(entity(2)).unwrap().is_empty());
    assert_eq!(
        decoded.get(entity(1)).unwrap()["everything"]
            .as_map()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["a", "zebra", "ä"],
        "map keys are stored and decoded in byte order"
    );
    // Re-encoding the decoded snapshot is byte-identical.
    assert_eq!(encode_full(&decoded).unwrap(), bytes);

    // Empty scene and empty snapshot round-trip as well.
    let empty = ReplicationSnapshot::new(0);
    let empty_bytes = encode_full(&empty).unwrap();
    assert_eq!(decode_full(&empty_bytes).unwrap(), empty);
    assert_eq!(encode_full(&empty).unwrap(), empty_bytes);
}

#[test]
fn encoding_is_deterministic_and_order_independent() {
    let mut first = ReplicationSnapshot::new(5);
    put(
        &mut first,
        entity(1),
        &[
            ("x", ComponentValue::Int(1)),
            ("y", ComponentValue::Float(-0.0)),
        ],
    );
    put(&mut first, entity(2), &[("m", ComponentValue::Bool(true))]);
    put(
        &mut first,
        entity(3),
        &[("t", ComponentValue::Text("t".into()))],
    );

    let mut rebuilt = ReplicationSnapshot::new(5);
    put(
        &mut rebuilt,
        entity(3),
        &[("t", ComponentValue::Text("t".into()))],
    );
    put(
        &mut rebuilt,
        entity(2),
        &[("m", ComponentValue::Bool(true))],
    );
    put(
        &mut rebuilt,
        entity(1),
        &[
            ("y", ComponentValue::Float(0.0)),
            ("x", ComponentValue::Int(1)),
        ],
    );

    let first_once = encode_full(&first).unwrap();
    let first_twice = encode_full(&first).unwrap();
    let rebuilt_once = encode_full(&rebuilt).unwrap();
    assert_eq!(first_once, first_twice);
    assert_eq!(first_once, rebuilt_once);

    // -0.0 is canonicalised to +0.0, so the bytes match a snapshot that
    // stores +0.0 from the start.
    assert!(first_once
        .windows(8)
        .any(|window| window == 0.0f64.to_bits().to_le_bytes()));
    assert!(!first_once
        .windows(8)
        .any(|window| window == (-0.0f64).to_bits().to_le_bytes()));

    // The header is the documented magic, kind and version.
    assert_eq!(&first_once[..8], MAGIC.as_slice());
    assert_eq!(first_once[8], KIND_FULL);
    assert_eq!(first_once[9], FORMAT_VERSION);
}

#[test]
fn delta_roundtrip_and_typed_decoders() {
    let base = simple_snapshot(10, 1);
    let mut current = simple_snapshot(11, 2);
    put(&mut current, entity(2), &[("new", ComponentValue::Null)]);
    let delta = compute_delta(&base, &current).unwrap();
    let delta_bytes = encode_delta(&delta).unwrap();
    let full_bytes = encode_full(&current).unwrap();

    assert_eq!(decode_delta(&delta_bytes).unwrap(), delta);
    assert_eq!(
        decode_encoded(&delta_bytes).unwrap(),
        DecodedSnapshot::Delta(delta.clone())
    );
    assert_eq!(
        decode_encoded(&full_bytes).unwrap(),
        DecodedSnapshot::Full(current.clone())
    );
    let decoded = decode_encoded(&delta_bytes).unwrap();
    assert_eq!(decoded.kind(), SnapshotKind::Delta);
    assert_eq!(decoded.tick(), 11);
    assert_eq!(decoded.base_tick(), Some(10));
    let decoded_full = decode_encoded(&full_bytes).unwrap();
    assert_eq!(decoded_full.kind(), SnapshotKind::Full);
    assert_eq!(decoded_full.tick(), 11);
    assert_eq!(decoded_full.base_tick(), None);

    // Typed decoders reject the other kind.
    assert_eq!(
        decode_full(&delta_bytes),
        Err(NetcodeError::UnexpectedKind {
            expected: SnapshotKind::Full,
            got: SnapshotKind::Delta,
        })
    );
    assert_eq!(
        decode_delta(&full_bytes),
        Err(NetcodeError::UnexpectedKind {
            expected: SnapshotKind::Delta,
            got: SnapshotKind::Full,
        })
    );

    // Applying the decoded delta reproduces the current snapshot exactly,
    // including entity order and component text.
    let decoded_delta = decode_delta(&delta_bytes).unwrap();
    let applied = decoded_delta.apply(&base).unwrap();
    assert_eq!(applied, current);
    assert_eq!(encode_full(&applied).unwrap(), full_bytes);
    assert_eq!(applied.get(entity(1)).unwrap()["v"], ComponentValue::Int(2));
}

#[test]
fn delta_is_much_smaller_than_full_for_a_small_change() {
    let build = |tick: u64, special: i64| {
        let mut snapshot = ReplicationSnapshot::new(tick);
        for index in 1..=100u64 {
            let x = if index == 42 { special } else { index as i64 };
            put(
                &mut snapshot,
                entity(index),
                &[
                    (
                        "position",
                        ComponentValue::Vec3i([x, (index * 2) as i64, -(index as i64)]),
                    ),
                    ("label", ComponentValue::Text(format!("entity-{index:03}"))),
                ],
            );
        }
        snapshot
    };
    let base = build(100, 42);
    let current = build(101, 9_999);

    let full_bytes = encode_full(&current).unwrap();
    let delta = compute_delta(&base, &current).unwrap();
    let delta_bytes = encode_delta(&delta).unwrap();
    let encoded_delta = EncodedSnapshot {
        bytes: delta_bytes.clone(),
        kind: SnapshotKind::Delta,
        base_tick: Some(100),
        tick: 101,
    };
    let full = EncodedSnapshot {
        bytes: full_bytes.clone(),
        kind: SnapshotKind::Full,
        base_tick: None,
        tick: 101,
    };

    assert!(
        delta_bytes.len() * 2 < full_bytes.len(),
        "delta of {} bytes should be less than half of full {} bytes",
        delta_bytes.len(),
        full_bytes.len()
    );
    assert_eq!(delta.removed_entities.len(), 0);
    assert_eq!(delta.entities.len(), 1);

    let decoded = encoded_delta.decode().unwrap();
    match decoded {
        DecodedSnapshot::Delta(decoded_delta) => {
            assert_eq!(decoded_delta, delta);
            assert_eq!(decoded_delta.apply(&base).unwrap(), current);
        }
        DecodedSnapshot::Full(_) => panic!("expected delta"),
    }
    assert_eq!(
        full.decode().unwrap(),
        DecodedSnapshot::Full(current.clone())
    );
    assert_eq!(decode_full(&full_bytes).unwrap(), current);
}
