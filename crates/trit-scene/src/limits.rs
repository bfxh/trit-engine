//! Hard limits and the configurable per-scene limit set.

/// Maximum number of live entities in one scene by default.
pub const MAX_ENTITIES: usize = 65_536;
/// Maximum number of components on one entity by default.
pub const MAX_COMPONENTS_PER_ENTITY: usize = 64;
/// Maximum component-name length in bytes.
pub const MAX_COMPONENT_NAME_BYTES: usize = 64;
/// Maximum byte length of one text string or map key inside a component value.
pub const MAX_STRING_BYTES: usize = 4096;
/// Maximum nesting depth of `List`/`Map` values (the root value is at depth 0).
pub const MAX_VALUE_DEPTH: usize = 32;
/// Maximum number of entries in one `List` or `Map`.
pub const MAX_COLLECTION_LEN: usize = 1024;
/// Maximum number of value nodes (including the root) in one component value.
pub const MAX_VALUE_NODES: usize = 8192;
/// Maximum total text bytes (strings plus map keys) in one component value.
pub const MAX_VALUE_TEXT_BYTES: usize = 64 * 1024;
/// Maximum hierarchy depth in edges; a root is at depth 0.
pub const MAX_HIERARCHY_DEPTH: usize = 64;
/// Maximum accepted size of one scene or prefab text document (16 MiB).
pub const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// Default event-queue capacity; overflow drops the oldest queued event.
pub const DEFAULT_EVENT_CAPACITY: usize = 1024;
/// Maximum byte length of a prefab name.
pub const MAX_PREFAB_NAME_BYTES: usize = 64;
/// Maximum number of prefabs stored in one [`crate::PrefabLibrary`].
pub const MAX_PREFAB_LIBRARY_ENTRIES: usize = 1024;
/// Maximum accepted size of one prefab-library text document (16 MiB).
pub const MAX_PREFAB_LIBRARY_BYTES: usize = MAX_TEXT_BYTES;
/// Maximum number of component schemas registered in one
/// [`crate::ComponentRegistry`].
pub const MAX_COMPONENT_SCHEMAS: usize = 512;
/// Maximum number of live event subscriptions on one [`crate::Scene`].
pub const MAX_SCENE_SUBSCRIPTIONS: usize = 256;
/// Maximum nesting depth of nested prefab definitions. A flat prefab has
/// nesting depth 0; a nested definition that directly references flat prefabs
/// has depth 1, and so on.
pub const MAX_PREFAB_NESTING_DEPTH: usize = 32;
/// Maximum number of nested prefab references in one
/// [`crate::NestedPrefabDef`].
pub const MAX_NESTED_PREFAB_REFS: usize = 256;
/// Maximum number of component overrides on one [`crate::NestedPrefabRef`].
pub const MAX_PREFAB_OVERRIDES_PER_REF: usize = 256;
/// Maximum number of tracked prefab instances in one
/// [`crate::PrefabInstanceRegistry`].
pub const MAX_PREFAB_INSTANCES: usize = 1024;

/// Limits applied to one scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneLimits {
    /// Maximum live entities.
    pub max_entities: usize,
    /// Maximum components on a single entity.
    pub max_components_per_entity: usize,
    /// Maximum hierarchy depth in edges (root depth 0).
    pub max_hierarchy_depth: usize,
    /// Event queue capacity; `0` drops every event.
    pub event_capacity: usize,
}

impl Default for SceneLimits {
    fn default() -> Self {
        Self {
            max_entities: MAX_ENTITIES,
            max_components_per_entity: MAX_COMPONENTS_PER_ENTITY,
            max_hierarchy_depth: MAX_HIERARCHY_DEPTH,
            event_capacity: DEFAULT_EVENT_CAPACITY,
        }
    }
}
