//! IK metadata and solver: validated inverse-kinematics chain descriptions
//! stored alongside animations, checked against a scene and round-tripped as
//! deterministic text, plus a pure FABRIK solver ([`solve_ik_chain`],
//! [`solve_ik_chain_scene`]).
//!
//! # Model
//!
//! An [`IkChain`] names a chain (`1..=64` bytes, no control characters, unique
//! within one [`IkMetadata`]), a non-zero `root` entity, an ordered list of
//! `joints` (`2..=[`MAX_IK_JOINTS_PER_CHAIN`]` distinct non-zero entities), the
//! `effector` entity, an optional `pole` target, a blend `weight` in
//! `0.0..=1.0` (finite `f32`), an `iterations` count in
//! `1..=[`MAX_IK_ITERATIONS`]` and a non-negative `tolerance_mm`.
//!
//! Validation rules for one chain ([`IkChain::validate`]):
//!
//! - the name follows the shared name rule;
//! - `root`, every joint, `effector` and `pole` (when present) are non-zero;
//! - `joints` has between 2 and [`MAX_IK_JOINTS_PER_CHAIN`] entries with no
//!   duplicates;
//! - `effector` must be the **last** element of `joints`;
//! - `pole`, when present, must differ from `root` and must not be one of the
//!   `joints`;
//! - `weight` is finite and lies in `0.0..=1.0`;
//! - `iterations` lies in `1..=[`MAX_IK_ITERATIONS`]`.
//!
//! [`IkMetadata`] holds between 0 and [`MAX_IK_CHAINS`] chains with unique
//! names and at most [`MAX_IK_JOINTS`] joints in total across all chains.
//! [`IkMetadata::add_chain`] validates the chain, uniqueness and all limits
//! before inserting, so a failed call leaves the metadata unchanged.
//! `chains` is public so callers can edit the list directly; call
//! [`IkMetadata::validate`] afterwards to re-check every rule (including
//! totals and duplicate names).
//!
//! # Scene checks
//!
//! - [`IkMetadata::validate_scene`] validates the metadata and then checks
//!   that `root`, every joint, `effector` and `pole` exist in the scene. It
//!   does **not** require any hierarchy shape.
//! - [`IkMetadata::validate_scene_hierarchy`] additionally checks, for each
//!   chain, that `root` is an ancestor of the first joint (or the first joint
//!   itself) and that every joint is an ancestor of the next joint along
//!   `Scene::parent` links. Intermediate entities between two listed joints
//!   are allowed; `effector` is the last joint by definition.
//!
//! # Text format (`trit-anim-ik 1`)
//!
//! ```text
//! trit-anim-ik 1
//! chain "<escaped name>"
//! root <entity>
//! effector <entity>
//! pole none | pole <entity>
//! weight <canonical f32>
//! iterations <u16>
//! tolerance_mm <u32>
//! joints <j0> <j1> ...
//! end
//! ```
//!
//! Chains appear in stored order and the seven fields of every block appear
//! exactly once in the order shown. Names use the shared string escaping,
//! entity identifiers and numbers are canonical decimal (`u64`, `u16`, `u32`,
//! canonical `f32` where the parsed value must render back to the same
//! token), and one optional trailing newline is accepted; output always ends
//! with one newline. Parsing is strict: unknown fields, missing or reordered
//! fields, trailing data, limit violations and semantic rule violations are
//! rejected with a 1-based line number (or 0 for document-wide failures), and
//! a failed parse never returns partial metadata. Documents larger than
//! [`MAX_IK_TEXT_BYTES`] are rejected.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use trit_scene::{EntityId, Scene};

use crate::clip::validate_name;
use crate::codec::{
    canonical_f32, document_lines_with_limit, parse_canonical_bounded_u64, parse_canonical_f32,
    parse_canonical_u64, parse_entity_token, parse_error, parse_name_token, push_escaped_string,
    split_tokens,
}; // canonical u64 is used for `iterations`
use crate::error::AnimError;

mod metadata;
mod parse;
mod solve;
mod types;

pub use self::metadata::IkMetadata;
use self::parse::*;
pub use self::solve::{solve_ik_chain, solve_ik_chain_scene, IkSolution};
pub use self::types::{
    IkChain, DEFAULT_IK_ITERATIONS, DEFAULT_IK_TOLERANCE_MM, IK_FORMAT_VERSION, IK_HEADER,
    MAX_IK_CHAINS, MAX_IK_ITERATIONS, MAX_IK_JOINTS, MAX_IK_JOINTS_PER_CHAIN, MAX_IK_TEXT_BYTES,
    MIN_IK_ITERATIONS,
};
