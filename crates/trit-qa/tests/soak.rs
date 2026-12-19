//! Soak and scale checks: 10k-entity scene indexing/transforms, max-size
//! replication deltas and a deterministic high-loss reliable-UDP transfer over
//! a virtual link.

use std::collections::{BTreeMap, VecDeque};

use trit_netcode::{
    compute_delta, decode_encoded, encode_delta, encode_full, DecodedSnapshot, ReliableConfig,
    ReliableConnection, ReplicationSnapshot, MAX_SNAPSHOT_ENTITIES,
};
use trit_scene::{ComponentValue, EntityId, Scene, SceneIndex, Transform};

const SCENE_ENTITIES: usize = 10_000;

fn entity_components(index: usize, offset: i64) -> BTreeMap<String, ComponentValue> {
    let mut map = BTreeMap::new();
    map.insert(
        "transform".to_owned(),
        Transform::from_translation([
            index as i64 * 10 + offset,
            (index % 64) as i64 * 5,
            -(index as i64),
        ])
        .to_component_value()
        .unwrap(),
    );
    map.insert(
        "velocity".to_owned(),
        ComponentValue::Vec3i([(index % 9) as i64 - 4, offset, 1]),
    );
    map.insert(
        "tag".to_owned(),
        ComponentValue::Text(format!("entity-{}", index % 32)),
    );
    map
}

#[test]
fn ten_thousand_entity_scene_index_and_world_transforms() {
    let mut scene = Scene::new();
    let mut ids = Vec::with_capacity(SCENE_ENTITIES);
    for index in 0..SCENE_ENTITIES {
        let id = scene.spawn();
        ids.push(id);
        scene
            .set_name(id, &format!("node_{:05}", index % 500))
            .unwrap();
        scene
            .set_transform(
                id,
                Transform::from_translation([index as i64 * 10, (index % 64) as i64 * 5, 0]),
            )
            .unwrap();
        scene
            .set_component(
                id,
                "mover",
                ComponentValue::Vec3i([(index % 11) as i64 - 5, 1, 0]),
            )
            .unwrap();
        scene.set_visible(id, index % 2 == 0).unwrap();
        if index > 0 && index % 1000 != 0 {
            // Ten shallow trees of 1000 nodes each (indices 0, 1000, ..., 9000
            // are roots; every other node is a direct child of its tree root).
            let root = ids[(index / 1000) * 1000];
            scene.set_parent(id, Some(root)).unwrap();
        }
    }
    assert_eq!(scene.len(), SCENE_ENTITIES);
    let index = SceneIndex::build(&scene);
    assert_eq!(index.len(), SCENE_ENTITIES);
    assert_eq!(index.entities_with_component("mover").len(), SCENE_ENTITIES);
    assert_eq!(index.entities_with_component("missing").len(), 0);
    assert_eq!(index.visible_entities().len(), SCENE_ENTITIES / 2);
    assert_eq!(index.hidden_entities().len(), SCENE_ENTITIES / 2);
    assert_eq!(index.roots().len(), 10);
    let last = ids[SCENE_ENTITIES - 1];
    // Root 9000 has local y = (9000 % 64) * 5 = 200 and child 9999 has local
    // y = (9999 % 64) * 5 = 75, so its world y is 275.
    assert_eq!(scene.world_transform(last).unwrap().translation[1], 275);
    assert_eq!(index.children(ids[0]).len(), 999);
    assert_eq!(index.descendants(ids[0]).len(), 999);
    let named = index.entities_named("node_00000");
    assert_eq!(named.len(), 20);

    // Mutating 1% of the transforms stays consistent under world transforms.
    for index in (0..SCENE_ENTITIES).step_by(100) {
        let id = ids[index];
        let transform = scene.transform(id).unwrap();
        scene
            .set_transform(id, transform.with_translation([7, 8, 9]))
            .unwrap();
    }
    assert_eq!(
        scene.world_transform(ids[0]).unwrap().translation,
        [7, 8, 9]
    );
    // A rebuilt index agrees with the existing structure.
    let rebuilt = SceneIndex::build(&scene);
    assert_eq!(rebuilt.len(), index.len());
    assert_eq!(rebuilt.roots(), index.roots());
}

#[test]
fn max_size_snapshot_delta_roundtrip() {
    let entities = MAX_SNAPSHOT_ENTITIES;
    let mut base = ReplicationSnapshot::new(1);
    for index in 0..entities {
        let id = EntityId::new(index as u64 + 1).unwrap();
        base.insert(id, entity_components(index, 0)).unwrap();
    }
    assert_eq!(base.len(), entities);
    let base_full = encode_full(&base).unwrap();

    // Next tick: 1% of entities changed, 5 removed, 5 added (net zero).
    let mut target = base.clone();
    target.tick = 2;
    for index in (0..entities).step_by(100) {
        let id = EntityId::new(index as u64 + 1).unwrap();
        target.insert(id, entity_components(index, 7)).unwrap();
    }
    let mut removed_ids = Vec::new();
    for index in 0..5 {
        let id = EntityId::new(100 + index as u64).unwrap();
        assert!(target.remove(id).is_some());
        removed_ids.push(id);
    }
    for (index, &id) in removed_ids.iter().enumerate() {
        // Reuse the removed ids with fresh components.
        target
            .insert(id, entity_components(entities + index, 3))
            .unwrap();
    }
    assert_eq!(target.len(), entities);

    let delta = compute_delta(&base, &target).unwrap();
    assert!(!delta.is_empty());
    let delta_bytes = encode_delta(&delta).unwrap();
    assert!(
        delta_bytes.len() * 10 < base_full.len(),
        "delta {} bytes should be far smaller than full {} bytes",
        delta_bytes.len(),
        base_full.len()
    );

    match decode_encoded(&delta_bytes).unwrap() {
        DecodedSnapshot::Delta(decoded) => {
            assert_eq!(decoded, delta);
            let applied = decoded.apply(&base).unwrap();
            assert_eq!(applied, target);
            assert_eq!(applied.tick, 2);
            assert_eq!(applied.len(), entities);
        }
        other => panic!("expected delta, got {other:?}"),
    }
    match decode_encoded(&base_full).unwrap() {
        DecodedSnapshot::Full(full) => assert_eq!(full, base),
        other => panic!("expected full, got {other:?}"),
    }

    // One more entity cannot be inserted beyond the snapshot limit.
    let extra = EntityId::new(entities as u64 + 100).unwrap();
    assert!(target
        .insert(extra, entity_components(entities, 0))
        .is_err());
}

/// 31% deterministic periodic loss (every 5th and every 7th datagram in both
/// directions) with 5 ms base latency and deterministic per-datagram jitter,
/// 200 messages of 300 bytes, virtual time only.
#[test]
fn reliable_udp_soak_delivers_200_messages_under_31_percent_loss() {
    const MESSAGES: usize = 200;
    const LATENCY_NS: u64 = 5_000_000;
    let config = ReliableConfig::default();
    let mut sender = ReliableConnection::new(config, 99, 0).unwrap();
    let mut receiver = ReliableConnection::new(config, 99, 0).unwrap();
    let messages: Vec<Vec<u8>> = (0..MESSAGES)
        .map(|index| vec![(index as u8).wrapping_mul(13).wrapping_add(7); 300])
        .collect();
    for message in &messages {
        sender.send(message).unwrap();
    }

    let mut queue: VecDeque<(u64, bool, Vec<u8>)> = VecDeque::new();
    let mut delivered: Vec<Vec<u8>> = Vec::new();
    let mut now = 0u64;
    let mut sent = 0u64;
    let mut dropped = 0u64;
    let mut steps = 0usize;
    while delivered.len() < messages.len() || sender.stats().in_flight_packets > 0 {
        steps += 1;
        assert!(steps < 500_000, "virtual lossy link did not converge");
        let mut produced = false;
        let queue_datagram = |produced: &mut bool,
                              queue: &mut VecDeque<(u64, bool, Vec<u8>)>,
                              sent: &mut u64,
                              dropped: &mut u64,
                              datagram: Vec<u8>,
                              to_receiver: bool| {
            *produced = true;
            *sent += 1;
            if sent.is_multiple_of(5) || sent.is_multiple_of(7) {
                *dropped += 1;
                return;
            }
            let jitter = ((*sent).wrapping_mul(2_654_435_761) % 4) * 1_000_000;
            queue.push_back((now + LATENCY_NS + jitter, to_receiver, datagram));
        };
        for datagram in sender.poll_transmit(now).unwrap() {
            queue_datagram(
                &mut produced,
                &mut queue,
                &mut sent,
                &mut dropped,
                datagram,
                true,
            );
        }
        for datagram in receiver.poll_transmit(now).unwrap() {
            queue_datagram(
                &mut produced,
                &mut queue,
                &mut sent,
                &mut dropped,
                datagram,
                false,
            );
        }
        if let Some(next) = queue.iter().map(|entry| entry.0).min() {
            if next > now {
                now = next;
            }
        }
        let mut due_now = false;
        let mut remaining = VecDeque::new();
        while let Some((due, to_receiver, datagram)) = queue.pop_front() {
            if due <= now {
                due_now = true;
                if to_receiver {
                    if let Ok(messages) = receiver.on_datagram(&datagram, now) {
                        delivered.extend(messages);
                    }
                } else {
                    let _ = sender.on_datagram(&datagram, now);
                }
            } else {
                remaining.push_back((due, to_receiver, datagram));
            }
        }
        queue = remaining;
        if !produced && !due_now {
            now += 5_000_000;
        }
    }
    assert_eq!(delivered, messages);
    assert!(dropped > 0);
    let retransmits = sender.stats().retransmits + receiver.stats().retransmits;
    assert!(
        retransmits >= 30,
        "loss must cause many retransmissions, got {retransmits}"
    );
    assert_eq!(sender.stats().in_flight_packets, 0);
    assert!(receiver.stats().messages_delivered as usize >= MESSAGES);
}
