// Rejection tests for headers, values, duplicates and length prefixes.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn headers_truncation_trailing_and_oversize_are_rejected() {
    let snapshot = simple_snapshot(1, 7);
    let valid = encode_full(&snapshot).unwrap();

    // Empty or partial header.
    assert_eq!(decode_encoded(&[]), Err(NetcodeError::Truncated));
    assert_eq!(decode_encoded(b"TRIT"), Err(NetcodeError::Truncated));
    let mut short_header = MAGIC.to_vec();
    short_header.push(KIND_FULL);
    assert_eq!(decode_encoded(&short_header), Err(NetcodeError::Truncated));

    // Wrong magic.
    let mut wrong_magic = valid.clone();
    wrong_magic[0] = b'X';
    assert_eq!(
        decode_encoded(&wrong_magic),
        Err(NetcodeError::InvalidMagic)
    );

    // Unknown kind and unsupported version.
    let mut unknown_kind = MAGIC.to_vec();
    unknown_kind.push(9);
    unknown_kind.push(FORMAT_VERSION);
    assert_eq!(
        decode_encoded(&unknown_kind),
        Err(NetcodeError::UnknownKind(9))
    );
    let mut bad_version = MAGIC.to_vec();
    bad_version.push(KIND_FULL);
    bad_version.push(2);
    assert_eq!(
        decode_encoded(&bad_version),
        Err(NetcodeError::UnsupportedVersion(2))
    );

    // Truncated payloads at every prefix length.
    for cut in [MAGIC.len() + 2, valid.len() - 1] {
        assert_eq!(
            decode_encoded(&valid[..cut]),
            Err(NetcodeError::Truncated),
            "cut at {cut}"
        );
    }
    let mut delta_header_only = MAGIC.to_vec();
    delta_header_only.push(KIND_DELTA);
    delta_header_only.push(FORMAT_VERSION);
    assert_eq!(
        decode_encoded(&delta_header_only),
        Err(NetcodeError::Truncated)
    );

    // Trailing bytes.
    let mut trailing = valid.clone();
    trailing.push(0);
    assert_eq!(
        decode_encoded(&trailing),
        Err(NetcodeError::TrailingBytes(1))
    );
    let mut trailing_two = valid.clone();
    trailing_two.extend_from_slice(&[1, 2]);
    assert_eq!(
        decode_encoded(&trailing_two),
        Err(NetcodeError::TrailingBytes(2))
    );

    // Oversized input is refused before parsing.
    let oversized = vec![0u8; SNAPSHOT_BYTE_LIMIT + 1];
    assert_eq!(
        decode_encoded(&oversized),
        Err(NetcodeError::SnapshotTooLarge {
            bytes: SNAPSHOT_BYTE_LIMIT + 1,
            limit: SNAPSHOT_BYTE_LIMIT,
        })
    );

    // Oversized encoder output is refused as well.
    let mut big = ReplicationSnapshot::new(0);
    let text = "a".repeat(MAX_STRING_BYTES);
    for index in 1..=600u64 {
        put(
            &mut big,
            entity(index),
            &[
                ("a", ComponentValue::Text(text.clone())),
                ("b", ComponentValue::Text(text.clone())),
            ],
        );
    }
    assert!(matches!(
        encode_full(&big),
        Err(NetcodeError::SnapshotTooLarge {
            limit: SNAPSHOT_BYTE_LIMIT,
            ..
        })
    ));
}

#[test]
fn value_decoding_rejects_invalid_payloads() {
    // Non-finite floats: NaN, +inf, -inf.
    for bits in [
        f64::NAN.to_bits(),
        f64::INFINITY.to_bits(),
        f64::NEG_INFINITY.to_bits(),
    ] {
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_FLOAT);
        w.put_bytes(&bits.to_le_bytes());
        assert_eq!(decode_full(&w.bytes), Err(NetcodeError::NonFiniteFloat));
    }

    // Unknown value tag.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    write_name(&mut w, "x");
    w.put_u8(99);
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::UnknownValueTag(99))
    );

    // Invalid boolean payload byte.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    write_name(&mut w, "x");
    w.put_u8(TAG_BOOL);
    w.put_u8(2);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidBool(2)));

    // Invalid UTF-8 in text, map key and component name.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    write_name(&mut w, "x");
    w.put_u8(TAG_TEXT);
    w.put_varint(2);
    w.put_bytes(&[0xff, 0xfe]);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidUtf8));

    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    write_name(&mut w, "x");
    w.put_u8(TAG_MAP);
    w.put_varint(1);
    w.put_varint(1);
    w.put_bytes(&[0xff]);
    w.put_u8(TAG_NULL);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidUtf8));

    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(2);
    w.put_bytes(&[0xff, 0xfe]);
    w.put_u8(TAG_NULL);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidUtf8));

    // Invalid component names (uppercase, empty, too long).
    assert_eq!(
        decode_full(&raw_full_component(1, "Bad", &ComponentValue::Null)),
        Err(NetcodeError::InvalidComponentName("Bad".to_owned()))
    );
    let too_long = "a".repeat(MAX_COMPONENT_NAME_BYTES + 1);
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(2);
    write_name(&mut w, "a");
    w.put_u8(TAG_NULL);
    write_name(&mut w, &too_long);
    w.put_u8(TAG_NULL);
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::LengthLimit {
            what: "component name bytes",
            limit: MAX_COMPONENT_NAME_BYTES,
        })
    );
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(0);
    w.put_u8(TAG_NULL);
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::InvalidComponentName(String::new()))
    );
}

#[test]
fn decoding_rejects_duplicates_unsorted_entries_zero_ids_and_bad_varints() {
    // Duplicate and unsorted components within one entity.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(2);
    write_name(&mut w, "a");
    w.put_u8(TAG_NULL);
    write_name(&mut w, "a");
    w.put_u8(TAG_NULL);
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::DuplicateEntry("component"))
    );

    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(2);
    write_name(&mut w, "b");
    w.put_u8(TAG_NULL);
    write_name(&mut w, "a");
    w.put_u8(TAG_NULL);
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::UnsortedEntries("component"))
    );

    // Duplicate and unsorted map keys.
    let map_tags = |first: &str, second: &str| {
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_MAP);
        w.put_varint(2);
        for key in [first, second] {
            w.put_len(key.len());
            w.put_bytes(key.as_bytes());
            w.put_u8(TAG_NULL);
        }
        w.bytes
    };
    assert_eq!(
        decode_full(&map_tags("k", "k")),
        Err(NetcodeError::DuplicateEntry("map key"))
    );
    assert_eq!(
        decode_full(&map_tags("z", "a")),
        Err(NetcodeError::UnsortedEntries("map key"))
    );
    assert!(decode_full(&map_tags("a", "z")).is_ok());

    // Zero entity id.
    assert_eq!(
        decode_full(&raw_full_component(0, "x", &ComponentValue::Null)),
        Err(NetcodeError::ZeroEntityId)
    );

    // Duplicate and unsorted entity ids.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(2);
    for _ in 0..2 {
        w.put_varint(1);
        w.put_varint(0);
    }
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::DuplicateEntry("entity"))
    );

    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(2);
    for id in [2u64, 1] {
        w.put_varint(id);
        w.put_varint(0);
    }
    assert_eq!(
        decode_full(&w.bytes),
        Err(NetcodeError::UnsortedEntries("entity"))
    );

    // Non-canonical and overflowing varints.
    let mut w = writer(SnapshotKind::Full);
    w.put_bytes(&[0x80, 0x00]);
    w.put_varint(0);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidVarint));

    let mut w = writer(SnapshotKind::Full);
    w.put_bytes(&[0xff; 10]);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidVarint));

    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_bytes(&[0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02]);
    assert_eq!(decode_full(&w.bytes), Err(NetcodeError::InvalidVarint));

    // Varint boundary values decode correctly: u64::MAX as tick.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(u64::MAX);
    w.put_varint(0);
    let snapshot = decode_full(&w.bytes).unwrap();
    assert_eq!(snapshot.tick, u64::MAX);
    assert!(snapshot.is_empty());

    // Delta structure errors: zero removed entity, unsorted/duplicate
    // removed components, and overlap between removed and added.
    let mut w = writer(SnapshotKind::Delta);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(0);
    w.put_varint(0);
    assert_eq!(decode_delta(&w.bytes), Err(NetcodeError::ZeroEntityId));

    let removed_components_delta = |names: &[&str]| {
        let mut w = writer(SnapshotKind::Delta);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(0);
        w.put_varint(0);
        w.put_len(names.len());
        for name in names {
            write_name(&mut w, name);
        }
        w.bytes
    };
    assert_eq!(
        decode_delta(&removed_components_delta(&["b", "a"])),
        Err(NetcodeError::UnsortedEntries("removed component"))
    );
    assert_eq!(
        decode_delta(&removed_components_delta(&["a", "a"])),
        Err(NetcodeError::DuplicateEntry("removed component"))
    );
    assert!(decode_delta(&removed_components_delta(&["a", "b"])).is_ok());

    let mut w = writer(SnapshotKind::Delta);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(1);
    write_name(&mut w, "a");
    w.put_u8(TAG_NULL);
    w.put_varint(0);
    w.put_varint(1);
    write_name(&mut w, "a");
    assert!(matches!(
        decode_delta(&w.bytes),
        Err(NetcodeError::InvalidDelta(_))
    ));

    // Delta entities must be sorted and unique.
    let mut w = writer(SnapshotKind::Delta);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(0);
    w.put_varint(2);
    for id in [2u64, 1] {
        w.put_varint(id);
        w.put_varint(0);
        w.put_varint(0);
        w.put_varint(0);
    }
    assert_eq!(
        decode_delta(&w.bytes),
        Err(NetcodeError::UnsortedEntries("entity"))
    );
}

#[test]
fn length_prefixes_are_bounded_and_checked_against_remaining_input() {
    // Huge entity count exceeds the hard limit.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1_000_000);
    assert_eq!(
        decode_encoded(&w.bytes),
        Err(NetcodeError::LengthLimit {
            what: "entities",
            limit: MAX_SNAPSHOT_ENTITIES,
        })
    );

    // Entity count larger than the remaining bytes is truncated, not an
    // allocation request.
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(5);
    assert_eq!(decode_encoded(&w.bytes), Err(NetcodeError::Truncated));

    // Huge string length exceeds the per-string limit; a plausible length
    // larger than the remaining bytes is truncated.
    let text_payload = |len: u64, body: &[u8]| {
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_TEXT);
        w.put_varint(len);
        w.put_bytes(body);
        w.bytes
    };
    assert_eq!(
        decode_full(&text_payload(u64::MAX, &[])),
        Err(NetcodeError::LengthLimit {
            what: "string bytes",
            limit: MAX_STRING_BYTES,
        })
    );
    assert_eq!(
        decode_full(&text_payload(100, b"short")),
        Err(NetcodeError::Truncated)
    );

    // Huge list count exceeds MAX_COLLECTION_LEN.
    let list_payload = |count: u64| {
        let mut w = writer(SnapshotKind::Full);
        w.put_varint(0);
        w.put_varint(1);
        w.put_varint(1);
        w.put_varint(1);
        write_name(&mut w, "x");
        w.put_u8(TAG_LIST);
        w.put_varint(count);
        w.bytes
    };
    assert_eq!(
        decode_full(&list_payload(MAX_COLLECTION_LEN as u64 + 1)),
        Err(NetcodeError::LengthLimit {
            what: "list items",
            limit: MAX_COLLECTION_LEN,
        })
    );
    assert_eq!(
        decode_full(&list_payload(1000)),
        Err(NetcodeError::Truncated)
    );

    // Nesting deeper than MAX_VALUE_DEPTH is rejected.
    let mut nested = ComponentValue::Null;
    for _ in 0..=MAX_VALUE_DEPTH {
        nested = ComponentValue::List(vec![nested]);
    }
    assert_eq!(
        decode_full(&raw_full_component(1, "x", &nested)),
        Err(NetcodeError::LengthLimit {
            what: "value depth",
            limit: MAX_VALUE_DEPTH,
        })
    );

    // Too many value nodes.
    let wide = ComponentValue::List(
        (0..9)
            .map(|_| ComponentValue::List(vec![ComponentValue::Null; 1024]))
            .collect(),
    );
    assert_eq!(
        decode_full(&raw_full_component(1, "x", &wide)),
        Err(NetcodeError::LengthLimit {
            what: "value nodes",
            limit: MAX_VALUE_NODES,
        })
    );

    // Too many total text bytes inside one value.
    let long = "a".repeat(MAX_STRING_BYTES);
    let text_heavy = ComponentValue::List(
        (0..17)
            .map(|_| ComponentValue::Text(long.clone()))
            .collect(),
    );
    assert_eq!(
        decode_full(&raw_full_component(1, "x", &text_heavy)),
        Err(NetcodeError::LengthLimit {
            what: "value text bytes",
            limit: MAX_VALUE_TEXT_BYTES,
        })
    );

    // A delta component count above the per-entity limit is refused.
    let mut w = writer(SnapshotKind::Delta);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(1);
    w.put_varint(MAX_COMPONENTS_PER_ENTITY as u64 + 1);
    assert_eq!(
        decode_delta(&w.bytes),
        Err(NetcodeError::LengthLimit {
            what: "added components",
            limit: MAX_COMPONENTS_PER_ENTITY,
        })
    );
}
