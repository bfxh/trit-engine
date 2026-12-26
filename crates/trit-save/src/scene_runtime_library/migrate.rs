//! Runtime save container migration.
//!
//! Split out of `scene_runtime_library.rs` in round 107; same code, own module.

use super::*;

/// Validates a `TRITRUNTIMESAVE 1` or `TRITRUNTIMESAVE 2` container and
/// returns its canonical version 2 encoding.
///
/// The input is validated without reference to a slot directory: the embedded
/// `slot` and `generation` fields are checked for grammar and range, both
/// digests are verified, the payload is parsed as a [`SceneRuntimeCheckpoint`]
/// and all metadata (`tick`, `elapsed_ns`, `entities`, `resources`, `events`,
/// `timers`, and for version 2 containers `checkpoint_version`) is
/// cross-checked. No filesystem access happens.
///
/// - A **version 1** container is upgraded: its version 1 checkpoint payload
///   is converted to canonical version 2 checkpoint text (`to_text_v2`, so the
///   payload gains a `trit-scene-runtime-checkpoint 2` header and
///   `system_states 0`), the container is re-encoded as `TRITRUNTIMESAVE 2`
///   with `checkpoint_version 2`, the payload digest and body digest are
///   recomputed, and the result reports `from_version = 1`, `to_version = 2`,
///   `migrated = true`. The upgraded payload is semantically identical to the
///   version 1 checkpoint (no system states).
/// - A **version 2** container is re-encoded from its validated data. Because
///   decoding is strict, canonical input re-encodes to identical bytes
///   (`migrated = false`). `checkpoint_version` and the payload keep their
///   validated versions (`1` for a stateless version 1 payload, `2` for
///   version 2 payloads including stateful saves with system states).
///
/// Any malformed, corrupt or unknown-version container is rejected with
/// [`SceneRuntimeSaveError::Corrupt`] (`generation` is `0` when the container
/// could not be attributed) or [`SceneRuntimeSaveError::TooLarge`].
pub fn migrate_runtime_save_container(
    bytes: &[u8],
) -> Result<MigratedRuntimeSave, SceneRuntimeSaveError> {
    let decoded = scene_runtime_format::decode_standalone(bytes).map_err(|reason| {
        SceneRuntimeSaveError::Corrupt {
            generation: 0,
            reason,
        }
    })?;
    let from_version = u32::from(decoded.container_version);
    let checkpoint = decoded.checkpoint;
    // Version 1 containers are upgraded to version 2 checkpoint text; version
    // 2 containers keep the payload version recorded in `checkpoint_version`
    // (`to_text` re-emits v2 for v2 payloads, v1 for v1 payloads).
    let payload = if decoded.container_version == 1 {
        checkpoint.try_to_text_v2()
    } else {
        checkpoint.try_to_text()
    }
    .map_err(runtime_save_error)?;
    let verified =
        SceneRuntimeCheckpoint::from_text(&payload).map_err(SceneRuntimeSaveError::Runtime)?;
    let payload = verified.try_to_text().map_err(runtime_save_error)?;
    if verified != checkpoint {
        return Err(SceneRuntimeSaveError::Runtime(
            SceneRuntimeError::InvalidCheckpoint(
                "checkpoint state changed across migration".to_owned(),
            ),
        ));
    }
    let meta = checkpoint_meta(&verified).map_err(SceneRuntimeSaveError::Runtime)?;
    let checkpoint_version = u8::try_from(verified.format_version()).map_err(|_| {
        SceneRuntimeSaveError::Runtime(SceneRuntimeError::InvalidCheckpoint(
            "checkpoint format version is out of range".to_owned(),
        ))
    })?;
    let payload_digest = scene_payload_digest(payload.as_bytes());
    let entry = Entry {
        slot: &decoded.slot,
        generation: decoded.meta.generation,
        label: &decoded.meta.label,
        tick: meta.tick,
        elapsed_ns: meta.elapsed_ns,
        entities: meta.entities,
        resources: meta.resources,
        events: meta.events,
        timers: meta.timers,
        checkpoint_version,
        payload: &payload,
        payload_digest: &payload_digest,
    };
    let encoded = scene_runtime_format::encode(&entry)?;
    let migrated = encoded != bytes;
    Ok(MigratedRuntimeSave {
        from_version,
        to_version: 2,
        migrated,
        bytes: encoded,
    })
}
