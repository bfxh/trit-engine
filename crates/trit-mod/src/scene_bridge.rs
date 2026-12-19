//! Generic scene command bridge: typed commands, validation, atomic batch application and
//! a bounded queue.
//!
//! Mods never hold a mutable [`Scene`]: they emit [`SceneModCommand`] values; the host
//! validates them and applies them through [`apply_scene_commands`]. The bridge is layered
//! on the public [`trit_scene`] API only and never panics on scene limits.
//!
//! # Atomicity
//!
//! [`apply_scene_commands`] first checks the batch size against
//! [`SceneBridgeLimits::max_commands_per_batch`], then clones the whole [`Scene`] as a
//! backup (entities, `next_id`, queued events, `dropped_events` and limits). Commands are
//! validated and applied in order. When any command fails (validation error, missing
//! entity, cycle, hierarchy depth, component/value limit, entity/id exhaustion, ...), the
//! backup is written back over the scene, restoring every observable field exactly as it
//! was before the call (`Scene` text, identifiers, events, `next_id`, dropped event count),
//! and the error is returned. On success the report lists one [`SceneBridgeEffect`] per
//! command in command order.
//!
//! # Limits
//!
//! [`SceneBridgeLimits`] bounds the batch size, signal payload bytes and entity-name bytes;
//! scene-level limits (entities, components per entity, hierarchy depth, component value
//! shape, string bytes) stay enforced by [`trit_scene`]. A [`SceneModCommand::Signal`] does
//! not mutate the scene: it is validated against the signal byte limit, recorded in
//! [`SceneBridgeReport::signals`] and in the effects in command order, and nobody is
//! notified by the bridge itself.
//!
//! # Queue
//!
//! [`SceneCommandQueue`] is a bounded FIFO with a reject-newest overflow policy: pushing
//! into a full queue returns [`SceneQueueError::Full`], leaves the queue untouched and
//! increments [`SceneCommandQueue::rejected`]. Capacity `0` rejects every push.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::fmt;

use trit_scene::{
    validate_component_name, ComponentValue, EntityId, Prefab, Scene, SceneError, SceneLimits,
    Transform, COMPONENT_NAME, COMPONENT_TRANSFORM, MAX_COMPONENTS_PER_ENTITY, MAX_ENTITIES,
    MAX_HIERARCHY_DEPTH,
};

/// Maximum number of commands accepted in one [`apply_scene_commands`] batch by default.
pub const MAX_SCENE_COMMANDS_PER_BATCH: usize = 1_024;
/// Maximum byte length of a [`SceneModCommand::Signal`] payload by default (1 KiB).
pub const MAX_SCENE_SIGNAL_BYTES: usize = 1_024;
/// Maximum byte length accepted for entity names by default (1 KiB).
pub const MAX_SCENE_NAME_BYTES: usize = 1_024;
/// Default capacity of a [`SceneCommandQueue`].
pub const MAX_PENDING_SCENE_COMMANDS: usize = 4_096;

/// One scene-level command emitted by a mod script or WebAssembly module.
///
/// The command carries only plain scene data; applying it is the caller's job through
/// [`apply_scene_commands`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneModCommand {
    /// Spawn a new entity.
    Spawn {
        /// Optional `name` component (validated against the bridge name byte limit).
        name: Option<String>,
        /// Optional parent entity; the new entity starts as a root when `None`.
        parent: Option<EntityId>,
        /// Optional local transform stored as the `transform` component.
        transform: Option<Transform>,
        /// Additional components stored in ascending name order before `name` and
        /// `transform` are applied (so those two override same-named entries).
        components: BTreeMap<String, ComponentValue>,
    },
    /// Despawn an entity and all of its descendants. The entity must exist.
    Despawn {
        /// Entity to remove.
        entity: EntityId,
    },
    /// Insert or replace one component.
    SetComponent {
        /// Owning entity.
        entity: EntityId,
        /// Valid component name (`[a-z0-9_.-]`, 1..=64 bytes).
        name: String,
        /// Validated component value.
        value: ComponentValue,
    },
    /// Remove one component; removing an absent component is a successful no-op.
    RemoveComponent {
        /// Owning entity.
        entity: EntityId,
        /// Valid component name.
        name: String,
    },
    /// Reparent an entity (`parent = None` detaches it into a root).
    SetParent {
        /// Entity to move.
        entity: EntityId,
        /// New parent, or `None` to detach.
        parent: Option<EntityId>,
    },
    /// Replace an entity's local transform.
    SetTransform {
        /// Target entity.
        entity: EntityId,
        /// New local transform (validated: Q30 unit quaternion, positive Q16 scale).
        transform: Transform,
    },
    /// Replace an entity's `name` component.
    SetName {
        /// Target entity.
        entity: EntityId,
        /// New name text (validated against the bridge name byte limit).
        name: String,
    },
    /// Set an entity's `visible` component.
    SetVisible {
        /// Target entity.
        entity: EntityId,
        /// Visibility flag.
        visible: bool,
    },
    /// Instantiate a prefab atomically, optionally under a parent and with a root
    /// transform override.
    InstantiatePrefab {
        /// Validated prefab template.
        prefab: Prefab,
        /// Optional parent of the instantiated prefab root.
        parent: Option<EntityId>,
        /// Optional local transform replacing the root's `transform` component.
        root_override: Option<Transform>,
    },
    /// Emit a named signal. Does not mutate the scene; only recorded in the report.
    Signal(String),
}

/// Limits applied by the scene command bridge.
///
/// The defaults are [`MAX_SCENE_COMMANDS_PER_BATCH`] commands per batch,
/// [`MAX_SCENE_SIGNAL_BYTES`] bytes per signal and [`MAX_SCENE_NAME_BYTES`] bytes per name.
/// Scene-level limits remain owned by the [`Scene`] itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneBridgeLimits {
    /// Maximum commands accepted by one [`apply_scene_commands`] call.
    pub max_commands_per_batch: usize,
    /// Maximum byte length of a signal payload.
    pub max_signal_bytes: usize,
    /// Maximum byte length of an entity name (`Spawn::name`, `SetName::name`).
    pub max_name_bytes: usize,
}

impl Default for SceneBridgeLimits {
    fn default() -> Self {
        Self {
            max_commands_per_batch: MAX_SCENE_COMMANDS_PER_BATCH,
            max_signal_bytes: MAX_SCENE_SIGNAL_BYTES,
            max_name_bytes: MAX_SCENE_NAME_BYTES,
        }
    }
}

impl From<&SceneBridgeLimits> for SceneBridgeLimits {
    fn from(limits: &SceneBridgeLimits) -> Self {
        limits.clone()
    }
}

/// Why a scene command was rejected or a batch failed.
///
/// Every variant leaves the target [`Scene`] untouched when returned from
/// [`apply_scene_commands`]. [`SceneBridgeError::Scene`] wraps a [`SceneError`] and is
/// returned by [`Error::source`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneBridgeError {
    /// The batch had more commands than [`SceneBridgeLimits::max_commands_per_batch`].
    TooManyCommands {
        /// Number of commands supplied.
        count: usize,
        /// Configured batch limit.
        limit: usize,
    },
    /// A signal payload exceeded [`SceneBridgeLimits::max_signal_bytes`].
    SignalTooLong {
        /// Actual payload length in bytes.
        bytes: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// An entity name exceeded [`SceneBridgeLimits::max_name_bytes`].
    NameTooLong {
        /// Actual name length in bytes.
        bytes: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// A `Spawn` command carried more components than the scene accepts.
    TooManyComponents {
        /// Number of components requested.
        count: usize,
        /// Configured per-entity limit.
        limit: usize,
    },
    /// A [`trit_scene`] operation rejected the command (missing entity, invalid component
    /// name or value, invalid transform, self-parent, cycle, hierarchy depth, entity /
    /// component / value limits, prefab validation or identifier exhaustion).
    Scene(SceneError),
}

impl fmt::Display for SceneBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyCommands { count, limit } => {
                write!(f, "batch of {count} commands exceeds limit {limit}")
            }
            Self::SignalTooLong { bytes, limit } => {
                write!(f, "signal of {bytes} bytes exceeds limit {limit}")
            }
            Self::NameTooLong { bytes, limit } => {
                write!(f, "name of {bytes} bytes exceeds limit {limit}")
            }
            Self::TooManyComponents { count, limit } => {
                write!(f, "{count} components exceed the per-entity limit {limit}")
            }
            Self::Scene(error) => write!(f, "{error}"),
        }
    }
}

impl Error for SceneBridgeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::TooManyCommands { .. }
            | Self::SignalTooLong { .. }
            | Self::NameTooLong { .. }
            | Self::TooManyComponents { .. } => None,
        }
    }
}

impl From<SceneError> for SceneBridgeError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

/// What one applied command did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneBridgeEffect {
    /// A `Spawn` command created this entity.
    Spawned(EntityId),
    /// An `InstantiatePrefab` command created these entities: `root` is the prefab root and
    /// `entities` lists every created entity in prefab local-id order (ascending ids).
    Instantiated {
        /// Root entity of the instantiated prefab.
        root: EntityId,
        /// Every created entity in prefab local-id order.
        entities: Vec<EntityId>,
    },
    /// A `Despawn` command removed this entity (and its descendants).
    Despawned(EntityId),
    /// A mutating command was applied (`SetComponent`, `RemoveComponent`, `SetParent`,
    /// `SetTransform`, `SetName`, `SetVisible`).
    Applied,
    /// A `Signal` command was recorded; the scene was not modified.
    Signal(String),
}

/// Result of one successful [`apply_scene_commands`] batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneBridgeReport {
    /// One effect per command, in command order.
    pub effects: Vec<SceneBridgeEffect>,
    /// Number of entities spawned by this batch (`Spawn` counts 1, `InstantiatePrefab`
    /// counts every created entity).
    pub spawned: usize,
    /// Signal payloads in command order.
    pub signals: Vec<String>,
}

/// Validates one command using [`SceneBridgeLimits::default`].
///
/// With `scene = Some(scene)` existence, component capacity, reparent cycles, hierarchy
/// depth, prefab fit and entity capacity are checked against that scene without mutating
/// it. With `scene = None` only static properties are checked (name/signal length,
/// component names and values, transform validity, prefab structure and override),
/// because entity references cannot be resolved without a scene.
pub fn validate_command(
    command: &SceneModCommand,
    scene: Option<&Scene>,
) -> Result<(), SceneBridgeError> {
    validate_command_with_limits(command, scene, &SceneBridgeLimits::default())
}

/// Like [`validate_command`], with explicit limits.
pub fn validate_command_with_limits(
    command: &SceneModCommand,
    scene: Option<&Scene>,
    limits: &SceneBridgeLimits,
) -> Result<(), SceneBridgeError> {
    match command {
        SceneModCommand::Spawn {
            name,
            parent,
            transform,
            components,
        } => {
            if let Some(name) = name {
                check_name(name, limits)?;
                ComponentValue::Text(name.clone()).validate()?;
            }
            if let Some(transform) = transform {
                transform.validate()?;
            }
            if let Some(parent) = parent {
                require_entity(scene, *parent)?;
                if let Some(scene) = scene {
                    let parent_depth = depth_of(scene, *parent);
                    if parent_depth + 1 > scene.limits().max_hierarchy_depth {
                        return Err(SceneBridgeError::Scene(
                            SceneError::HierarchyDepthExceeded {
                                limit: scene.limits().max_hierarchy_depth,
                            },
                        ));
                    }
                }
            }
            if components.len() > MAX_COMPONENTS_PER_ENTITY {
                return Err(SceneBridgeError::TooManyComponents {
                    count: components.len(),
                    limit: MAX_COMPONENTS_PER_ENTITY,
                });
            }
            for (name, value) in components {
                validate_component_name(name)?;
                value.validate()?;
            }
            let mut final_names: BTreeSet<&str> = components.keys().map(String::as_str).collect();
            if name.is_some() {
                final_names.insert(COMPONENT_NAME);
            }
            if transform.is_some() {
                final_names.insert(COMPONENT_TRANSFORM);
            }
            let component_limit = scene.map_or(MAX_COMPONENTS_PER_ENTITY, |scene| {
                scene.limits().max_components_per_entity
            });
            if final_names.len() > component_limit {
                return Err(SceneBridgeError::Scene(SceneError::LimitExceeded {
                    what: "components",
                    limit: component_limit,
                }));
            }
            if let Some(scene) = scene {
                if scene.len() >= scene.limits().max_entities {
                    return Err(SceneBridgeError::Scene(SceneError::LimitExceeded {
                        what: "entities",
                        limit: scene.limits().max_entities,
                    }));
                }
            }
            Ok(())
        }
        SceneModCommand::Despawn { entity } => require_entity(scene, *entity),
        SceneModCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            require_entity(scene, *entity)?;
            validate_component_name(name)?;
            value.validate()?;
            if let Some(scene) = scene {
                if let Some(target) = scene.entity(*entity) {
                    if !target.has_component(name)
                        && target.components().len() >= scene.limits().max_components_per_entity
                    {
                        return Err(SceneBridgeError::Scene(SceneError::LimitExceeded {
                            what: "components",
                            limit: scene.limits().max_components_per_entity,
                        }));
                    }
                }
            }
            Ok(())
        }
        SceneModCommand::RemoveComponent { entity, name } => {
            require_entity(scene, *entity)?;
            validate_component_name(name)?;
            Ok(())
        }
        SceneModCommand::SetParent { entity, parent } => {
            require_entity(scene, *entity)?;
            let Some(parent_id) = parent else {
                return Ok(());
            };
            require_entity(scene, *parent_id)?;
            if parent_id == entity {
                return Err(SceneBridgeError::Scene(SceneError::SelfParent(*entity)));
            }
            let Some(scene) = scene else {
                return Ok(());
            };
            let mut cursor = Some(*parent_id);
            let mut steps = 0usize;
            while let Some(current) = cursor {
                if current == *entity {
                    return Err(SceneBridgeError::Scene(SceneError::Cycle(*entity)));
                }
                cursor = scene.parent(current);
                steps += 1;
                if steps > scene.len() {
                    return Err(SceneBridgeError::Scene(SceneError::Cycle(*entity)));
                }
            }
            let parent_depth = depth_of(scene, *parent_id);
            let height = subtree_height(scene, *entity);
            if parent_depth + 1 + height > scene.limits().max_hierarchy_depth {
                return Err(SceneBridgeError::Scene(
                    SceneError::HierarchyDepthExceeded {
                        limit: scene.limits().max_hierarchy_depth,
                    },
                ));
            }
            Ok(())
        }
        SceneModCommand::SetTransform { entity, transform } => {
            require_entity(scene, *entity)?;
            transform.validate()?;
            Ok(())
        }
        SceneModCommand::SetName { entity, name } => {
            require_entity(scene, *entity)?;
            check_name(name, limits)?;
            ComponentValue::Text(name.clone()).validate()?;
            Ok(())
        }
        SceneModCommand::SetVisible { entity, .. } => require_entity(scene, *entity),
        SceneModCommand::InstantiatePrefab {
            prefab,
            parent,
            root_override,
        } => {
            if let Some(parent) = parent {
                require_entity(scene, *parent)?;
            }
            if let Some(transform) = root_override {
                transform.validate()?;
            }
            if let Some(scene) = scene {
                let count = prefab.entities.len();
                if scene.len().saturating_add(count) > scene.limits().max_entities {
                    return Err(SceneBridgeError::Scene(SceneError::LimitExceeded {
                        what: "entities",
                        limit: scene.limits().max_entities,
                    }));
                }
                if let Some(parent) = parent {
                    let parent_depth = depth_of(scene, *parent).saturating_add(1);
                    let height = prefab_height(prefab);
                    if parent_depth.saturating_add(height) > scene.limits().max_hierarchy_depth {
                        return Err(SceneBridgeError::Scene(
                            SceneError::HierarchyDepthExceeded {
                                limit: scene.limits().max_hierarchy_depth,
                            },
                        ));
                    }
                }
            }
            let probe_limits = match scene {
                Some(scene) => SceneLimits {
                    event_capacity: 0,
                    ..scene.limits().clone()
                },
                None => SceneLimits {
                    max_entities: MAX_ENTITIES,
                    max_components_per_entity: MAX_COMPONENTS_PER_ENTITY,
                    max_hierarchy_depth: MAX_HIERARCHY_DEPTH,
                    event_capacity: 0,
                },
            };
            let mut probe = Scene::with_limits(probe_limits);
            prefab.instantiate_at(&mut probe, None, *root_override)?;
            Ok(())
        }
        SceneModCommand::Signal(text) => check_signal(text, limits),
    }
}

/// Applies a batch of scene commands atomically to `scene`.
///
/// The batch-size limit is checked before anything else. Then the scene is cloned as a
/// backup; each command is validated with [`validate_command_with_limits`] and applied. If
/// any command fails, the backup is restored over `scene` (entities, identifiers, next
/// identifier, queued events, dropped-event counter and limits all return to their
/// pre-call values) and the error is returned. On success the scene reflects every command
/// and the returned [`SceneBridgeReport`] lists one effect per command in order.
///
/// `limits` accepts a [`SceneBridgeLimits`] or a reference to one.
pub fn apply_scene_commands(
    scene: &mut Scene,
    commands: &[SceneModCommand],
    limits: impl Into<SceneBridgeLimits>,
) -> Result<SceneBridgeReport, SceneBridgeError> {
    let limits = limits.into();
    if commands.len() > limits.max_commands_per_batch {
        return Err(SceneBridgeError::TooManyCommands {
            count: commands.len(),
            limit: limits.max_commands_per_batch,
        });
    }
    let backup = scene.clone();
    let mut report = SceneBridgeReport::default();
    for command in commands {
        match apply_one(scene, command, &limits) {
            Ok(effect) => {
                match &effect {
                    SceneBridgeEffect::Spawned(_) => report.spawned += 1,
                    SceneBridgeEffect::Instantiated { entities, .. } => {
                        report.spawned += entities.len();
                    }
                    SceneBridgeEffect::Signal(text) => report.signals.push(text.clone()),
                    SceneBridgeEffect::Despawned(_) | SceneBridgeEffect::Applied => {}
                }
                report.effects.push(effect);
            }
            Err(error) => {
                *scene = backup;
                return Err(error);
            }
        }
    }
    Ok(report)
}

fn apply_one(
    scene: &mut Scene,
    command: &SceneModCommand,
    limits: &SceneBridgeLimits,
) -> Result<SceneBridgeEffect, SceneBridgeError> {
    validate_command_with_limits(command, Some(scene), limits)?;
    match command {
        SceneModCommand::Spawn {
            name,
            parent,
            transform,
            components,
        } => {
            let id = scene.try_spawn()?;
            for (component, value) in components {
                scene.set_component(id, component, value.clone())?;
            }
            if let Some(name) = name {
                scene.set_name(id, name)?;
            }
            if let Some(transform) = transform {
                scene.set_transform(id, *transform)?;
            }
            if let Some(parent) = parent {
                scene.set_parent(id, Some(*parent))?;
            }
            Ok(SceneBridgeEffect::Spawned(id))
        }
        SceneModCommand::Despawn { entity } => {
            if !scene.despawn(*entity) {
                return Err(SceneBridgeError::Scene(SceneError::EntityNotFound(*entity)));
            }
            Ok(SceneBridgeEffect::Despawned(*entity))
        }
        SceneModCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            scene.set_component(*entity, name, value.clone())?;
            Ok(SceneBridgeEffect::Applied)
        }
        SceneModCommand::RemoveComponent { entity, name } => {
            scene.remove_component(*entity, name)?;
            Ok(SceneBridgeEffect::Applied)
        }
        SceneModCommand::SetParent { entity, parent } => {
            scene.set_parent(*entity, *parent)?;
            Ok(SceneBridgeEffect::Applied)
        }
        SceneModCommand::SetTransform { entity, transform } => {
            scene.set_transform(*entity, *transform)?;
            Ok(SceneBridgeEffect::Applied)
        }
        SceneModCommand::SetName { entity, name } => {
            scene.set_name(*entity, name)?;
            Ok(SceneBridgeEffect::Applied)
        }
        SceneModCommand::SetVisible { entity, visible } => {
            scene.set_visible(*entity, *visible)?;
            Ok(SceneBridgeEffect::Applied)
        }
        SceneModCommand::InstantiatePrefab {
            prefab,
            parent,
            root_override,
        } => {
            let instance = prefab.instantiate_at(scene, *parent, *root_override)?;
            let entities: Vec<EntityId> = instance.map.values().copied().collect();
            Ok(SceneBridgeEffect::Instantiated {
                root: instance.root,
                entities,
            })
        }
        SceneModCommand::Signal(text) => Ok(SceneBridgeEffect::Signal(text.clone())),
    }
}

fn check_name(name: &str, limits: &SceneBridgeLimits) -> Result<(), SceneBridgeError> {
    if name.len() > limits.max_name_bytes {
        return Err(SceneBridgeError::NameTooLong {
            bytes: name.len(),
            limit: limits.max_name_bytes,
        });
    }
    Ok(())
}

fn check_signal(text: &str, limits: &SceneBridgeLimits) -> Result<(), SceneBridgeError> {
    if text.len() > limits.max_signal_bytes {
        return Err(SceneBridgeError::SignalTooLong {
            bytes: text.len(),
            limit: limits.max_signal_bytes,
        });
    }
    Ok(())
}

fn require_entity(scene: Option<&Scene>, entity: EntityId) -> Result<(), SceneBridgeError> {
    if let Some(scene) = scene {
        if !scene.contains(entity) {
            return Err(SceneBridgeError::Scene(SceneError::EntityNotFound(entity)));
        }
    }
    Ok(())
}

fn depth_of(scene: &Scene, id: EntityId) -> usize {
    let mut depth = 0usize;
    let mut cursor = scene.parent(id);
    let mut steps = 0usize;
    while let Some(current) = cursor {
        depth += 1;
        steps += 1;
        if steps > scene.len() {
            break;
        }
        cursor = scene.parent(current);
    }
    depth
}

fn subtree_height(scene: &Scene, id: EntityId) -> usize {
    let mut height = 0usize;
    let mut stack: Vec<(EntityId, usize)> = scene
        .children(id)
        .iter()
        .map(|&child| (child, 1usize))
        .collect();
    while let Some((current, depth)) = stack.pop() {
        height = height.max(depth);
        for &child in scene.children(current) {
            stack.push((child, depth.saturating_add(1)));
        }
    }
    height
}

fn prefab_height(prefab: &Prefab) -> usize {
    let mut depths = vec![0usize; prefab.entities.len()];
    let mut height = 0usize;
    for (index, entity) in prefab.entities.iter().enumerate().skip(1) {
        if let Some(parent) = entity.parent {
            let parent_depth = depths.get(parent as usize).copied().unwrap_or(0);
            depths[index] = parent_depth.saturating_add(1);
            height = height.max(depths[index]);
        }
    }
    height
}

/// Why a [`SceneCommandQueue::push`] was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneQueueError {
    /// The queue is at capacity; the new command was rejected and not stored.
    Full {
        /// Configured maximum number of queued commands.
        limit: usize,
    },
}

impl fmt::Display for SceneQueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full { limit } => write!(f, "scene command queue is full (limit {limit})"),
        }
    }
}

impl Error for SceneQueueError {}

/// Bounded FIFO queue of [`SceneModCommand`] values with reject-newest overflow handling.
///
/// The queue never drops or overwrites stored commands: when `len() == capacity()`, `push`
/// returns [`SceneQueueError::Full`], leaves the contents unchanged and increments
/// [`rejected`](Self::rejected). A capacity of `0` rejects every push. Popping and draining
/// return commands in FIFO order; rejected counts are cumulative and never reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneCommandQueue {
    capacity: usize,
    commands: VecDeque<SceneModCommand>,
    rejected: u64,
}

impl SceneCommandQueue {
    /// Creates an empty queue that accepts at most `capacity` commands (`0` accepts none).
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            commands: VecDeque::new(),
            rejected: 0,
        }
    }

    /// Creates an empty queue with [`MAX_PENDING_SCENE_COMMANDS`] capacity.
    pub fn with_default_capacity() -> Self {
        Self::new(MAX_PENDING_SCENE_COMMANDS)
    }

    /// Configured maximum number of stored commands.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of commands currently stored.
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// Whether no command is stored.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Cumulative number of pushes rejected because the queue was full.
    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    /// Appends one command at the back unless the queue is full.
    ///
    /// On overflow the command is rejected (newest rejected, nothing dropped) and
    /// [`rejected`](Self::rejected) is incremented by one.
    pub fn push(&mut self, command: SceneModCommand) -> Result<(), SceneQueueError> {
        if self.commands.len() >= self.capacity {
            self.rejected = self.rejected.saturating_add(1);
            return Err(SceneQueueError::Full {
                limit: self.capacity,
            });
        }
        self.commands.push_back(command);
        Ok(())
    }

    /// Removes and returns the oldest command.
    pub fn pop(&mut self) -> Option<SceneModCommand> {
        self.commands.pop_front()
    }

    /// Borrows the oldest command without removing it.
    pub fn peek(&self) -> Option<&SceneModCommand> {
        self.commands.front()
    }

    /// Removes and returns every stored command in FIFO order.
    pub fn drain(&mut self) -> Vec<SceneModCommand> {
        self.commands.drain(..).collect()
    }

    /// Removes every stored command without touching the rejected counter.
    pub fn clear(&mut self) {
        self.commands.clear();
    }

    /// Iterates stored commands from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &SceneModCommand> {
        self.commands.iter()
    }
}

impl Default for SceneCommandQueue {
    fn default() -> Self {
        Self::with_default_capacity()
    }
}

impl From<SceneCommandQueue> for Vec<SceneModCommand> {
    fn from(mut queue: SceneCommandQueue) -> Self {
        queue.drain()
    }
}
