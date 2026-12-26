//! Versioned binary persistence for [`SceneReplay`].
//!
//! # Format (version 1)
//!
//! The scene replay format is independent from the world replay format. All
//! integer fields are little-endian. The file starts with a 27-byte header:
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 15   | magic `TRITSCENEREPLAY` (ASCII) |
//! | 15     | 4    | format version (`u32`, currently `1`) |
//! | 19     | 8    | checksum: FNV-1a 64 of every byte after this field |
//! | 27     | ...  | payload |
//!
//! Payload, in order:
//!
//! - `dt_ns` (`u64`, validated to be in `1..=MAX_DT_NS`);
//! - initial scene text: `u32` byte length followed by UTF-8 bytes;
//! - initial digest: 16 bytes ([`WorldDigest::as_bytes`]);
//! - frame count (`u32`, at most [`crate::MAX_FRAMES`]);
//! - frames, each: frame index (`u64`, consecutive from `0`), 16-byte digest,
//!   command count (`u32`, at most [`crate::MAX_COMMANDS_PER_FRAME`]), then
//!   commands tagged as described below.
//!
//! Command encoding (tag byte first, then payload):
//!
//! - `1` `Spawn`: optional parent entity (`u8` present + `u64`), optional name
//!   (`u8` present + `u32` length + UTF-8 bytes), optional transform (`u8`
//!   present + 52 bytes);
//! - `2` `Despawn`: entity (`u64`);
//! - `3` `SetParent`: entity (`u64`), optional parent entity;
//! - `4` `SetTransform`: entity (`u64`), transform (52 bytes);
//! - `5` `SetName`: entity (`u64`), name (`u32` length + UTF-8 bytes);
//! - `6` `SetVisible`: entity (`u64`), boolean (`u8`, `0` or `1`);
//! - `7` `SetComponent`: entity (`u64`), component name (`u32` length +
//!   UTF-8 bytes), component value (recursive value encoding);
//! - `8` `RemoveComponent`: entity (`u64`), component name;
//! - `9` `InstantiatePrefab`: optional parent entity, optional root transform
//!   override, prefab text (`u32` length + [`Prefab::to_text`] UTF-8 bytes);
//! - `10` `Signal`: text (`u32` length + UTF-8 bytes, at most
//!   [`crate::MAX_SIGNAL_BYTES`]).
//!
//! An optional entity is `0u8` for `None` or `1u8` followed by `u64` for
//! `Some`. A transform is `translation_mm` (`[i64; 3]`, 24 bytes),
//! `rotation_q30` (`[i32; 4]`, 16 bytes) and `scale_q16` (`[i32; 3]`, 12 bytes),
//! all little-endian.
//!
//! Component values are tagged recursively:
//!
//! - `0` `Null`;
//! - `1` `Bool(false)`, `2` `Bool(true)`;
//! - `3` `Int`: `i64` little-endian;
//! - `4` `Float`: `f64` bits little-endian (decoding rejects non-finite values);
//! - `5` `Text`: `u32` length + UTF-8 bytes;
//! - `6` `Vec3i`: three `i64` little-endian;
//! - `7` `List`: `u32` entry count followed by values;
//! - `8` `Map`: `u32` entry count followed by (`u32` key length + UTF-8 key
//!   bytes, value) pairs in key order.
//!
//! The checksum is a non-cryptographic change detector, not a signature.
//! Decoding is strict: every declared length and count is checked against its
//! hard limit and the remaining bytes before memory is allocated or bytes are
//! copied, component values are bounded by `trit-scene`'s depth, node, string and
//! text limits, truncated or trailing data is rejected, unknown tags, invalid
//! UTF-8, non-finite floats, duplicate or skipped frame indices, zero or
//! too-large `dt_ns`, oversized frames and bad prefab text are refused, and the
//! decoded initial scene text must parse and digest to the stored initial digest.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{
    ComponentValue, EntityId, Prefab, Scene, SceneError, Transform, MAX_COLLECTION_LEN,
    MAX_STRING_BYTES, MAX_TEXT_BYTES, MAX_VALUE_DEPTH, MAX_VALUE_NODES, MAX_VALUE_TEXT_BYTES,
};

use crate::digest::{digest_text, fnv1a_64, WorldDigest};
use crate::scene_command::SceneReplayCommand;
use crate::scene_replay::{validate_scene_dt, SceneReplay, SceneReplayError, SceneReplayFrame};
use crate::{
    MAX_COMMANDS_PER_FRAME, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES, MAX_INITIAL_WORLD_BYTES,
    MAX_SCENE_REPLAY_BYTES, MAX_SIGNAL_BYTES,
};

mod atomic;
mod cursor;
mod decode;
mod encode;
mod layout;
mod replay_impl;

#[cfg(test)]
use self::atomic::NEXT_STAGE;
use self::cursor::*;
use self::decode::*;
use self::encode::*;
use self::layout::*;
pub(crate) use self::layout::{
    scene_command_encoded_len, scene_initial_payload_len, SCENE_FORMAT_VERSION,
    SCENE_FRAME_OVERHEAD, SCENE_HEADER_LEN, SCENE_MAGIC,
};

#[cfg(test)]
mod tests;
