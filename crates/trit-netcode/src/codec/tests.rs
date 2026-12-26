//! `tests` for `codec.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.
use super::*;
use crate::snapshot::MAX_SNAPSHOT_BYTES as SNAPSHOT_BYTE_LIMIT;
fn entity(raw: u64) -> EntityId {
    EntityId::new(raw).expect("valid entity id")
}
fn put(snapshot: &mut ReplicationSnapshot, id: EntityId, pairs: &[(&str, ComponentValue)]) {
    let components = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    assert!(snapshot.insert(id, components).unwrap().is_none());
}
fn simple_snapshot(tick: u64, value: i64) -> ReplicationSnapshot {
    let mut snapshot = ReplicationSnapshot::new(tick);
    put(
        &mut snapshot,
        entity(1),
        &[("v", ComponentValue::Int(value))],
    );
    snapshot
}
/// Builds header + payload with a `Writer`, bypassing validation on purpose
/// so individual decoders can be tested with hand-crafted bytes.
fn writer(kind: SnapshotKind) -> Writer {
    Writer::new(kind)
}
/// Wraps one entity with one component into a full message, without
/// validating the component name or value.
fn raw_full_component(entity_id: u64, name: &str, value: &ComponentValue) -> Vec<u8> {
    let mut w = writer(SnapshotKind::Full);
    w.put_varint(0);
    w.put_varint(1);
    w.put_varint(entity_id);
    w.put_varint(1);
    write_name(&mut w, name);
    encode_value(&mut w, value).unwrap();
    w.bytes
}

// The tests below live in `tests/*.rs`; `include!` keeps them in this module.
include!("tests/roundtrip.rs");
include!("tests/validation.rs");
include!("tests/history.rs");
