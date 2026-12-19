#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! **Generic scene layer** — stable entities, ordered named components,
//! hierarchical transforms, prefabs, scene composition and lifecycle events.
//!
//! This crate is `std`-only and has no dependencies. It knows nothing about
//! bodies, physics, rendering or frame loops: a scene is a self-contained tree
//! of [`EntityId`]s, [`ComponentValue`]s and local [`Transform`]s, persisted as
//! deterministic versioned text ([`Scene::to_text`] / [`Scene::from_text`]).
//!
//! - **Identity**: [`EntityId`]s are non-zero, monotonic and never reused.
//! - **Components**: validated names (`[a-z0-9_.-]`, 1..=64 bytes) mapped to
//!   finite [`ComponentValue`]s in a `BTreeMap`; typed helpers store ordinary
//!   components named `transform`, `name` and `visible`.
//! - **Hierarchy**: insertion-ordered children, cycle and depth checks, and
//!   world transforms recomputed deterministically from local TRS.
//! - **Lifecycle**: a bounded queue of [`SceneEvent`]s; overflow drops the
//!   oldest event and increments [`Scene::dropped_events`]. Sequence-cursor
//!   subscriptions ([`Scene::subscribe`], [`Scene::poll_events`],
//!   [`Scene::missed_events`]) filter by entity, component or event kind and
//!   record matching events evicted before they were read.
//! - **Prefabs and composition**: capture a subtree, instantiate it repeatedly
//!   with fresh ids, flatten nested prefabs with [`Prefab::embed`], store named
//!   prefabs and non-flattened nested definitions ([`NestedPrefabDef`],
//!   [`NestedPrefabRef`]) in a [`PrefabLibrary`] with deterministic
//!   `trit-prefab-lib 1` (flat-only) or `trit-prefab-lib 2` (with nested
//!   definitions) text, or copy another scene atomically with
//!   [`Scene::compose`].
//! - **Runtime prefab instances**: [`PrefabInstanceRegistry`] tracks instances
//!   instantiated from a library, records component overrides
//!   ([`PrefabInstanceRegistry::set_override`] /
//!   [`PrefabInstanceRegistry::clear_override`]) and refreshes live scene
//!   entities when library definitions change
//!   ([`PrefabInstanceRegistry::refresh_instance`] /
//!   [`PrefabInstanceRegistry::refresh_all`]), preserving entity ids by
//!   expanded local id and reporting added/removed/updated entities in a
//!   [`RefreshReport`].
//! - **Schemas**: [`ComponentSchema`] / [`ValueKind`] describe accepted value
//!   shapes and bounds; [`ComponentRegistry`] validates component values and
//!   whole scenes (without mutating them) and round-trips as
//!   `trit-component-schema 1` text.
//! - **Diffs and patches**: [`diff_scenes`] records the operations that turn one
//!   scene into another as a [`SceneDiff`] (`trit-scene-diff 1` text);
//!   [`apply_patch`] applies it atomically, rejecting a conflicting base scene.
//! - **Index**: [`SceneIndex`] is an immutable, deterministic snapshot with
//!   sorted lookups by component name and entity name, hierarchy queries
//!   (`descendants`, `ancestors`, `subtree`, `entity_path`, `depth`),
//!   visibility groups (`visible_entities`, `hidden_entities`) and combined
//!   component filters; [`SceneIndex::try_build`] validates component values
//!   before indexing.
//!
//! Limits are collected in [`SceneLimits`] and crate constants such as
//! [`MAX_ENTITIES`], [`MAX_HIERARCHY_DEPTH`], [`MAX_TEXT_BYTES`],
//! [`MAX_PREFAB_LIBRARY_ENTRIES`], [`MAX_COMPONENT_SCHEMAS`],
//! [`MAX_SCENE_SUBSCRIPTIONS`], [`MAX_PREFAB_NESTING_DEPTH`] and
//! [`MAX_PREFAB_INSTANCES`].

mod codec;
mod diff;
mod events;
mod id;
mod index;
mod library;
mod limits;
mod prefab;
mod prefab_runtime;
mod scene;
mod schema;
mod transform;
mod value;

pub use codec::{PREFAB_FORMAT_VERSION, PREFAB_HEADER, SCENE_FORMAT_VERSION, SCENE_HEADER};
pub use diff::{
    apply_patch, diff_scenes, SceneDiff, SceneDiffSummary, SceneOp, SCENE_DIFF_FORMAT_VERSION,
    SCENE_DIFF_HEADER,
};
pub use events::{SceneEvent, SceneEventFilter, SceneEventKind, SceneSubscriptionId};
pub use id::EntityId;
pub use index::SceneIndex;
pub use library::{
    NestedPrefabDef, NestedPrefabRef, PrefabComponentOverride, PrefabLibrary,
    PREFAB_LIBRARY_FORMAT_VERSION, PREFAB_LIBRARY_FORMAT_VERSION_V2, PREFAB_LIBRARY_HEADER,
    PREFAB_LIBRARY_HEADER_V2,
};
pub use limits::{
    SceneLimits, DEFAULT_EVENT_CAPACITY, MAX_COLLECTION_LEN, MAX_COMPONENTS_PER_ENTITY,
    MAX_COMPONENT_NAME_BYTES, MAX_COMPONENT_SCHEMAS, MAX_ENTITIES, MAX_HIERARCHY_DEPTH,
    MAX_NESTED_PREFAB_REFS, MAX_PREFAB_INSTANCES, MAX_PREFAB_LIBRARY_BYTES,
    MAX_PREFAB_LIBRARY_ENTRIES, MAX_PREFAB_NAME_BYTES, MAX_PREFAB_NESTING_DEPTH,
    MAX_PREFAB_OVERRIDES_PER_REF, MAX_SCENE_SUBSCRIPTIONS, MAX_STRING_BYTES, MAX_TEXT_BYTES,
    MAX_VALUE_DEPTH, MAX_VALUE_NODES, MAX_VALUE_TEXT_BYTES,
};
pub use prefab::{Prefab, PrefabEntity, PrefabInstance};
pub use prefab_runtime::{
    PrefabInstanceRegistry, PrefabOverrideKey, RefreshReport, TrackedPrefabInstance,
};
pub use scene::{
    component_name_is_valid, Entity, Scene, SceneError, SceneMapping, COMPONENT_NAME,
    COMPONENT_TRANSFORM, COMPONENT_VISIBLE,
};
pub use schema::{
    ComponentRegistry, ComponentSchema, SchemaError, ValueKind, COMPONENT_SCHEMA_FORMAT_VERSION,
    COMPONENT_SCHEMA_HEADER,
};
pub use transform::{
    quaternion_to_matrix_q30, AffineTransform, Transform, Q16_ONE, Q30_ONE,
    QUATERNION_NORM_TOLERANCE_Q60,
};
pub use value::{is_valid_component_name, validate_component_name, ComponentValue};
