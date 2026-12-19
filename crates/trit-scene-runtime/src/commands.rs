//! Deferred scene commands buffered by systems and flushed after they finish.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene::{
    validate_component_name, ComponentValue, EntityId, Prefab, Scene, SceneError, Transform,
};

/// Maximum number of commands buffered in one [`Commands`] queue.
pub const MAX_COMMANDS: usize = 4096;

/// Process-unique pending-entity identifiers; `0` is never handed out.
static NEXT_PENDING_ID: AtomicU64 = AtomicU64::new(1);

/// An opaque handle to an entity that a queued [`Commands::spawn`] or
/// [`Commands::instantiate_prefab`] command will create when the queue is
/// applied.
///
/// Handles are `Copy`/`Ord`/`Hash`, are allocated from a process-unique
/// non-zero counter, and cannot be constructed outside this crate. A handle is
/// only valid inside the exact [`Commands`] queue that issued it (and clones
/// of that queue taken before the queue was cleared or applied): it may be
/// used by later commands of the same queue through [`CommandTarget::Pending`]
/// to reference the entity that the spawn/instantiate command will create.
///
/// The handle does not expose the numeric entity id; the actual [`EntityId`]
/// is allocated deterministically when the queue is flushed, in FIFO command
/// order. A pending handle never resolves in another system's queue, in a
/// later step's queue, or after [`Commands::clear`], because every queue
/// allocation starts from a fresh handle value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingEntity(u64);

impl PendingEntity {
    fn allocate() -> Self {
        // `fetch_add` wraps only after 2^64 allocations, which is unreachable;
        // skip `0` defensively so a handle can never collide with an invalid id.
        let raw = NEXT_PENDING_ID.fetch_add(1, Ordering::Relaxed);
        if raw == 0 {
            Self(NEXT_PENDING_ID.fetch_add(1, Ordering::Relaxed))
        } else {
            Self(raw)
        }
    }
}

/// The entity a queued command targets: either an already existing
/// [`EntityId`] or an entity created earlier in the same queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandTarget {
    /// A live scene entity identified by its stable id.
    Entity(EntityId),
    /// An entity that an earlier [`Commands::spawn`] or
    /// [`Commands::instantiate_prefab`] command in the same queue will create.
    Pending(PendingEntity),
}

impl From<EntityId> for CommandTarget {
    fn from(value: EntityId) -> Self {
        Self::Entity(value)
    }
}

impl From<PendingEntity> for CommandTarget {
    fn from(value: PendingEntity) -> Self {
        Self::Pending(value)
    }
}

/// Why a command could not be enqueued or applied.
///
/// Enqueue-time failures are [`CommandError::InvalidName`],
/// [`CommandError::InvalidValue`], [`CommandError::InvalidTransform`],
/// [`CommandError::UnknownPending`] and [`CommandError::LimitExceeded`].
/// Failures detected while flushing a queue into the scene are
/// [`CommandError::UnknownPending`], [`CommandError::EntityNotFound`] and
/// [`CommandError::Scene`] (cycles, hierarchy depth, entity/component limits,
/// invalid prefabs, overflowing transforms, and so on). Any apply-time failure
/// fails the whole step with [`crate::SceneRuntimeError::CommandFailed`] and
/// rolls the runtime back to its pre-step state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    /// Enqueuing would exceed [`MAX_COMMANDS`] commands.
    LimitExceeded {
        /// The configured limit ([`MAX_COMMANDS`]).
        limit: usize,
    },
    /// A component name passed to [`Commands::set_component`] or
    /// [`Commands::remove_component`] breaks the `[a-z0-9_.-]`, 1..=64 byte
    /// rule.
    InvalidName(String),
    /// A spawned entity name or component value failed
    /// [`ComponentValue::validate`].
    InvalidValue(SceneError),
    /// A transform passed to [`Commands::spawn`],
    /// [`Commands::instantiate_prefab`] or [`Commands::set_transform`] failed
    /// [`Transform::validate`].
    InvalidTransform(SceneError),
    /// The referenced [`PendingEntity`] was not created by this queue.
    UnknownPending(PendingEntity),
    /// The target entity does not exist in the scene when the command runs
    /// (for example it was despawned earlier, or never existed).
    EntityNotFound(EntityId),
    /// The underlying scene operation failed (cycle, hierarchy depth,
    /// capacity limit, invalid prefab, transform overflow, ...).
    Scene(SceneError),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LimitExceeded { limit } => write!(f, "command limit of {limit} exceeded"),
            Self::InvalidName(name) => write!(f, "invalid component name {name:?}"),
            Self::InvalidValue(error) => write!(f, "invalid command value: {error}"),
            Self::InvalidTransform(error) => write!(f, "invalid command transform: {error}"),
            Self::UnknownPending(pending) => {
                write!(
                    f,
                    "pending entity {pending:?} is not known to this command queue"
                )
            }
            Self::EntityNotFound(id) => write!(f, "entity {id} does not exist"),
            Self::Scene(error) => write!(f, "command failed: {error}"),
        }
    }
}

impl std::error::Error for CommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidValue(error) | Self::InvalidTransform(error) | Self::Scene(error) => {
                Some(error)
            }
            _ => None,
        }
    }
}

impl From<SceneError> for CommandError {
    fn from(error: SceneError) -> Self {
        match error {
            SceneError::EntityNotFound(id) => Self::EntityNotFound(id),
            other => Self::Scene(other),
        }
    }
}

impl From<CommandError> for crate::error::SystemError {
    fn from(error: CommandError) -> Self {
        Self::new(error.to_string())
    }
}

type EmptyResult = Result<(), CommandError>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Command {
    Spawn {
        pending: PendingEntity,
        name: Option<String>,
        parent: Option<CommandTarget>,
        transform: Option<Transform>,
    },
    InstantiatePrefab {
        pending: PendingEntity,
        prefab: Prefab,
        parent: Option<CommandTarget>,
        transform: Option<Transform>,
    },
    Despawn {
        target: CommandTarget,
    },
    SetComponent {
        target: CommandTarget,
        name: String,
        value: ComponentValue,
    },
    RemoveComponent {
        target: CommandTarget,
        name: String,
    },
    SetTransform {
        target: CommandTarget,
        transform: Transform,
    },
    SetParent {
        target: CommandTarget,
        parent: Option<CommandTarget>,
    },
    SetName {
        target: CommandTarget,
        name: String,
    },
    SetVisible {
        target: CommandTarget,
        visible: bool,
    },
}

/// A FIFO buffer of deferred scene mutations produced by a system.
///
/// Systems never mutate the scene from a [`crate::ParallelSystem`]; sequential
/// systems may either edit `ctx.scene` directly or enqueue commands here (or
/// both). The runtime gives every sequential system (and every
/// [`crate::ParallelSystem`] output) its own `Commands` queue and flushes it
/// immediately after that execution unit succeeds, in FIFO order:
///
/// - A [`Commands::spawn`] or [`Commands::instantiate_prefab`] command returns
///   a [`PendingEntity`] handle. Later commands of the same queue may address
///   the entity that the command will create via [`CommandTarget::Pending`]
///   (for example to parent a new child under it, set components, or despawn
///   it). Using a pending handle that this queue did not issue, or that was
///   issued after the referencing command, is rejected at enqueue time with
///   [`CommandError::UnknownPending`].
/// - Entity ids are allocated by the normal scene operations in FIFO order
///   when the queue is applied, so the resulting scene, ids and lifecycle
///   events are deterministic and identical to direct scene calls.
/// - Enqueue-time validation checks the limit ([`MAX_COMMANDS`]), component
///   names (`[a-z0-9_.-]`, 1..=64 bytes), entity names / component values
///   ([`ComponentValue::validate`]), transforms ([`Transform::validate`]) and
///   pending-handle membership. A rejected enqueue has no side effects.
/// - Apply-time failures (missing target entity, a pending target that was
///   despawned earlier, parent cycles, hierarchy depth, entity/component
///   limits, invalid prefab structure, ...) abort the flush. The runtime then
///   rolls the entire step back (scene, resources, events, timers, time) and
///   reports [`crate::SceneRuntimeError::CommandFailed`] with the stage,
///   system name and [`CommandError`]. The failed queue is discarded, so its
///   pending handles never leak into later steps.
/// - Applying a queue deletes its commands and clears its pending handles;
///   the queue cannot be replayed twice.
///
/// `Commands` is a plain value: queues compare equal when their queued
/// commands are equal; pending handles are process-unique values compared by
/// identity, so two independent queues that spawned pending entities only
/// compare equal if their handles coincide (clones do).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commands {
    queue: VecDeque<Command>,
    pending: BTreeSet<PendingEntity>,
}

impl Default for Commands {
    fn default() -> Self {
        Self::new()
    }
}

impl Commands {
    /// Creates an empty command queue with capacity [`MAX_COMMANDS`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            pending: BTreeSet::new(),
        }
    }

    /// Number of queued commands (each spawn/instantiate counts as one).
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether no command is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Discards all queued commands and invalidates every pending handle of
    /// this queue. Afterwards the queue can be reused for new commands.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.pending.clear();
    }

    /// Enqueues spawning a new entity.
    ///
    /// `name`, when `Some`, is stored as the entity's `name` component (its
    /// text value is validated on enqueue); `transform`, when `Some`, is stored
    /// as the `transform` component; `parent`, when `Some`, attaches the new
    /// entity under that target. Commands are applied in order: the entity is
    /// spawned, then transform, then parent, then the next command runs.
    ///
    /// Returns the [`PendingEntity`] handle identifying the entity that the
    /// command will create so later commands of this queue can reference it.
    pub fn spawn(
        &mut self,
        name: Option<String>,
        parent: Option<CommandTarget>,
        transform: Option<Transform>,
    ) -> Result<PendingEntity, CommandError> {
        if let Some(name) = &name {
            ComponentValue::Text(name.clone())
                .validate()
                .map_err(CommandError::InvalidValue)?;
        }
        if let Some(transform) = &transform {
            transform
                .validate()
                .map_err(CommandError::InvalidTransform)?;
        }
        if let Some(parent) = parent {
            self.check_target(parent)?;
        }
        self.check_capacity()?;
        let pending = PendingEntity::allocate();
        self.queue.push_back(Command::Spawn {
            pending,
            name,
            parent,
            transform,
        });
        self.pending.insert(pending);
        Ok(pending)
    }

    /// Enqueues instantiating `prefab` and returns a pending handle for the
    /// instance root.
    ///
    /// The root is optionally attached under `parent` and optionally receives
    /// a local `transform` override, exactly like
    /// [`Prefab::instantiate_at`]. Child entities created inside the prefab
    /// are not exposed as pending handles; they receive fresh ids in prefab
    /// local-id order during the flush. The prefab structure is validated when
    /// the command is applied; an invalid prefab fails the flush and rolls the
    /// step back.
    pub fn instantiate_prefab(
        &mut self,
        prefab: &Prefab,
        parent: Option<CommandTarget>,
        transform: Option<Transform>,
    ) -> Result<PendingEntity, CommandError> {
        if let Some(transform) = &transform {
            transform
                .validate()
                .map_err(CommandError::InvalidTransform)?;
        }
        if let Some(parent) = parent {
            self.check_target(parent)?;
        }
        self.check_capacity()?;
        let pending = PendingEntity::allocate();
        self.queue.push_back(Command::InstantiatePrefab {
            pending,
            prefab: prefab.clone(),
            parent,
            transform,
        });
        self.pending.insert(pending);
        Ok(pending)
    }

    /// Enqueues despawning `target` and its descendants.
    ///
    /// At apply time the target must be a live entity; otherwise the flush
    /// fails with [`CommandError::EntityNotFound`] (or
    /// [`CommandError::UnknownPending`] if the handle is not from this queue).
    pub fn despawn(&mut self, target: impl Into<CommandTarget>) -> EmptyResult {
        let target = target.into();
        self.check_target(target)?;
        self.check_capacity()?;
        self.queue.push_back(Command::Despawn { target });
        Ok(())
    }

    /// Enqueues storing `value` under `name` on `target`.
    ///
    /// The component name must satisfy the component-name rule (otherwise
    /// [`CommandError::InvalidName`]) and the value must pass
    /// [`ComponentValue::validate`] (otherwise [`CommandError::InvalidValue`]).
    pub fn set_component(
        &mut self,
        target: impl Into<CommandTarget>,
        name: &str,
        value: impl Into<ComponentValue>,
    ) -> EmptyResult {
        let target = target.into();
        validate_component_name(name).map_err(|_| CommandError::InvalidName(name.to_owned()))?;
        let value = value.into();
        value.validate().map_err(CommandError::InvalidValue)?;
        self.check_target(target)?;
        self.check_capacity()?;
        self.queue.push_back(Command::SetComponent {
            target,
            name: name.to_owned(),
            value,
        });
        Ok(())
    }

    /// Enqueues removing the component `name` from `target`.
    ///
    /// Removing an absent component is a no-op (same as
    /// [`Scene::remove_component`]). The name is validated on enqueue.
    pub fn remove_component(
        &mut self,
        target: impl Into<CommandTarget>,
        name: &str,
    ) -> EmptyResult {
        let target = target.into();
        validate_component_name(name).map_err(|_| CommandError::InvalidName(name.to_owned()))?;
        self.check_target(target)?;
        self.check_capacity()?;
        self.queue.push_back(Command::RemoveComponent {
            target,
            name: name.to_owned(),
        });
        Ok(())
    }

    /// Enqueues replacing `target`'s local transform.
    ///
    /// The transform is validated on enqueue with [`Transform::validate`].
    pub fn set_transform(
        &mut self,
        target: impl Into<CommandTarget>,
        transform: impl Into<Transform>,
    ) -> EmptyResult {
        let target = target.into();
        let transform = transform.into();
        transform
            .validate()
            .map_err(CommandError::InvalidTransform)?;
        self.check_target(target)?;
        self.check_capacity()?;
        self.queue
            .push_back(Command::SetTransform { target, transform });
        Ok(())
    }

    /// Enqueues changing `target`'s parent, or detaching it when `parent` is
    /// `None`.
    ///
    /// Cycles, self-parenting and hierarchy-depth violations are detected when
    /// the command is applied and fail the flush with [`CommandError::Scene`].
    pub fn set_parent(
        &mut self,
        target: impl Into<CommandTarget>,
        parent: Option<CommandTarget>,
    ) -> EmptyResult {
        let target = target.into();
        self.check_target(target)?;
        if let Some(parent) = parent {
            self.check_target(parent)?;
        }
        self.check_capacity()?;
        self.queue.push_back(Command::SetParent { target, parent });
        Ok(())
    }

    /// Enqueues replacing `target`'s `name` component.
    ///
    /// The name text is validated on enqueue with [`ComponentValue::validate`]
    /// (for example the 4096-byte string limit applies).
    pub fn set_name(
        &mut self,
        target: impl Into<CommandTarget>,
        name: impl Into<String>,
    ) -> EmptyResult {
        let target = target.into();
        let name = name.into();
        ComponentValue::Text(name.clone())
            .validate()
            .map_err(CommandError::InvalidValue)?;
        self.check_target(target)?;
        self.check_capacity()?;
        self.queue.push_back(Command::SetName { target, name });
        Ok(())
    }

    /// Enqueues setting `target`'s `visible` component to a boolean.
    pub fn set_visible(&mut self, target: impl Into<CommandTarget>, visible: bool) -> EmptyResult {
        let target = target.into();
        self.check_target(target)?;
        self.check_capacity()?;
        self.queue
            .push_back(Command::SetVisible { target, visible });
        Ok(())
    }

    /// Applies every queued command to `scene` in FIFO order.
    ///
    /// Used by the runtime when flushing an execution unit; not part of the
    /// public API. On success the queue and its pending handles are cleared.
    /// On failure the failing command and all later commands stay unapplied (the
    /// caller rolls the whole step back and discards the queue).
    pub(crate) fn apply(&mut self, scene: &mut Scene) -> Result<(), CommandError> {
        let mut resolved: BTreeMap<PendingEntity, EntityId> = BTreeMap::new();
        while let Some(command) = self.queue.pop_front() {
            apply_command(scene, &mut resolved, command)?;
        }
        self.pending.clear();
        Ok(())
    }

    fn check_capacity(&self) -> Result<(), CommandError> {
        if self.queue.len() >= MAX_COMMANDS {
            Err(CommandError::LimitExceeded {
                limit: MAX_COMMANDS,
            })
        } else {
            Ok(())
        }
    }

    fn check_target(&self, target: CommandTarget) -> Result<(), CommandError> {
        if let CommandTarget::Pending(pending) = target {
            if !self.pending.contains(&pending) {
                return Err(CommandError::UnknownPending(pending));
            }
        }
        Ok(())
    }
}

fn resolve_target(
    scene: &Scene,
    resolved: &BTreeMap<PendingEntity, EntityId>,
    target: CommandTarget,
) -> Result<EntityId, CommandError> {
    let id = match target {
        CommandTarget::Entity(id) => id,
        CommandTarget::Pending(pending) => *resolved
            .get(&pending)
            .ok_or(CommandError::UnknownPending(pending))?,
    };
    if !scene.contains(id) {
        return Err(CommandError::EntityNotFound(id));
    }
    Ok(id)
}

fn apply_command(
    scene: &mut Scene,
    resolved: &mut BTreeMap<PendingEntity, EntityId>,
    command: Command,
) -> Result<(), CommandError> {
    match command {
        Command::Spawn {
            pending,
            name,
            parent,
            transform,
        } => {
            let parent_id = match parent {
                Some(target) => Some(resolve_target(scene, resolved, target)?),
                None => None,
            };
            let id = match name {
                Some(name) => scene.spawn_named(&name)?,
                None => scene.try_spawn()?,
            };
            if let Some(transform) = transform {
                scene.set_transform(id, transform)?;
            }
            if let Some(parent_id) = parent_id {
                scene.set_parent(id, Some(parent_id))?;
            }
            resolved.insert(pending, id);
            Ok(())
        }
        Command::InstantiatePrefab {
            pending,
            prefab,
            parent,
            transform,
        } => {
            let parent_id = match parent {
                Some(target) => Some(resolve_target(scene, resolved, target)?),
                None => None,
            };
            let instance = prefab.instantiate_at(scene, parent_id, transform)?;
            resolved.insert(pending, instance.root);
            Ok(())
        }
        Command::Despawn { target } => {
            let id = resolve_target(scene, resolved, target)?;
            if !scene.despawn(id) {
                return Err(CommandError::EntityNotFound(id));
            }
            Ok(())
        }
        Command::SetComponent {
            target,
            name,
            value,
        } => {
            let id = resolve_target(scene, resolved, target)?;
            scene.set_component(id, &name, value)?;
            Ok(())
        }
        Command::RemoveComponent { target, name } => {
            let id = resolve_target(scene, resolved, target)?;
            scene.remove_component(id, &name)?;
            Ok(())
        }
        Command::SetTransform { target, transform } => {
            let id = resolve_target(scene, resolved, target)?;
            scene.set_transform(id, transform)?;
            Ok(())
        }
        Command::SetParent { target, parent } => {
            let child = resolve_target(scene, resolved, target)?;
            let parent_id = match parent {
                Some(target) => Some(resolve_target(scene, resolved, target)?),
                None => None,
            };
            scene.set_parent(child, parent_id)?;
            Ok(())
        }
        Command::SetName { target, name } => {
            let id = resolve_target(scene, resolved, target)?;
            scene.set_name(id, &name)?;
            Ok(())
        }
        Command::SetVisible { target, visible } => {
            let id = resolve_target(scene, resolved, target)?;
            scene.set_visible(id, visible)?;
            Ok(())
        }
    }
}
