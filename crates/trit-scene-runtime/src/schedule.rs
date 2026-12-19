//! Stages, order constraints and the deterministic fixed-stage schedule.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::parallel::ParallelSystem;
use crate::system::System;

/// Maximum number of systems registered in one [`Schedule`].
pub const MAX_SYSTEMS: usize = 1024;
/// Maximum system-name length in bytes.
pub const MAX_SYSTEM_NAME_BYTES: usize = 64;

/// Fixed execution stages, ordered
/// `First < PreUpdate < Update < PostUpdate < Last`.
///
/// The derived ordering is the execution ordering: every system in an earlier
/// stage runs before every system in a later stage, regardless of registration
/// order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// First stage of a step (startup and input-independent setup).
    First,
    /// Stage before the main update.
    PreUpdate,
    /// Main update stage.
    Update,
    /// Stage after the main update.
    PostUpdate,
    /// Final stage of a step (cleanup and bookkeeping).
    Last,
}

impl Stage {
    /// Every stage in execution order.
    pub const ALL: [Stage; 5] = [
        Stage::First,
        Stage::PreUpdate,
        Stage::Update,
        Stage::PostUpdate,
        Stage::Last,
    ];

    /// Position of this stage in execution order (`First` is `0`).
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Stage::First => 0,
            Stage::PreUpdate => 1,
            Stage::Update => 2,
            Stage::PostUpdate => 3,
            Stage::Last => 4,
        }
    }

    /// Name of the stage (`First`, `PreUpdate`, `Update`, `PostUpdate`,
    /// `Last`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Stage::First => "First",
            Stage::PreUpdate => "PreUpdate",
            Stage::Update => "Update",
            Stage::PostUpdate => "PostUpdate",
            Stage::Last => "Last",
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Explicit ordering constraints for one system.
///
/// Every target must name a system registered in the **same stage**, and the
/// target may be registered before or after the constrained system.
/// Constraints are not checked when a system is added; they are checked by
/// [`Schedule::ordered_systems`] and at the start of every
/// [`crate::SceneRuntime::step`] / [`crate::SceneRuntime::advance`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Order {
    /// Systems that must run **after** this system.
    pub before: Vec<String>,
    /// Systems that must run **before** this system.
    pub after: Vec<String>,
}

impl Order {
    /// Creates empty constraints.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a system that must run after this system.
    #[must_use]
    pub fn before(mut self, name: impl Into<String>) -> Self {
        self.before.push(name.into());
        self
    }

    /// Adds a system that must run before this system.
    #[must_use]
    pub fn after(mut self, name: impl Into<String>) -> Self {
        self.after.push(name.into());
        self
    }
}

/// Why a schedule operation or an ordering validation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleError {
    /// A system with this name is already registered.
    DuplicateName(String),
    /// The name is empty, longer than [`MAX_SYSTEM_NAME_BYTES`], or contains a
    /// control character.
    InvalidName(String),
    /// No registered system has this name, or an order target does not exist.
    UnknownSystem(String),
    /// An order constraint refers to a system in a different stage.
    CrossStageOrder {
        /// The constrained system.
        system: String,
        /// Stage of the constrained system.
        system_stage: Stage,
        /// The referenced system.
        target: String,
        /// Stage of the referenced system.
        target_stage: Stage,
    },
    /// `before`/`after` constraints form a cycle (a self-reference is a cycle
    /// of one). The vector lists the cycle's system names in deterministic
    /// order, starting at the earliest-registered member.
    OrderCycle(Vec<String>),
    /// The named system is registered as a parallel system; use
    /// [`Schedule::remove_parallel_system`] to remove it.
    NotSequential(String),
    /// The named system is registered as a sequential system; use
    /// [`Schedule::remove_system`] to remove it.
    NotParallel(String),
    /// A capacity limit was exceeded.
    LimitExceeded {
        /// What was being limited (`systems`).
        what: &'static str,
        /// The configured limit.
        limit: usize,
    },
}

impl fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateName(name) => write!(f, "system {name:?} is already registered"),
            Self::InvalidName(name) => write!(
                f,
                "invalid system name {name:?} (must be 1..={MAX_SYSTEM_NAME_BYTES} bytes without control characters)"
            ),
            Self::UnknownSystem(name) => write!(f, "unknown system {name:?}"),
            Self::CrossStageOrder {
                system,
                system_stage,
                target,
                target_stage,
            } => write!(
                f,
                "system {system:?} in stage {system_stage} cannot be ordered against {target:?} in stage {target_stage}"
            ),
            Self::OrderCycle(names) => write!(f, "system order cycle: {}", names.join(" -> ")),
            Self::NotSequential(name) => write!(
                f,
                "system {name:?} is a parallel system; remove it with remove_parallel_system"
            ),
            Self::NotParallel(name) => write!(
                f,
                "system {name:?} is a sequential system; remove it with remove_system"
            ),
            Self::LimitExceeded { what, limit } => {
                write!(f, "{what} limit of {limit} exceeded")
            }
        }
    }
}

impl std::error::Error for ScheduleError {}

/// The execution kind of a registered system.
pub(crate) enum SystemKind {
    /// A sequential [`System`] that receives mutable access to the world.
    Sequential(Box<dyn System>),
    /// A [`ParallelSystem`] that receives a read-only snapshot.
    Parallel(Box<dyn ParallelSystem>),
}

/// One registered system with its schedule metadata.
pub(crate) struct SystemEntry {
    pub(crate) stage: Stage,
    pub(crate) name: String,
    pub(crate) order: Order,
    pub(crate) enabled: bool,
    pub(crate) kind: SystemKind,
}

impl SystemEntry {
    pub(crate) fn is_parallel(&self) -> bool {
        matches!(self.kind, SystemKind::Parallel(_))
    }

    /// Captures this system's private state (`None` for stateless systems).
    pub(crate) fn save_state(&self) -> Option<String> {
        match &self.kind {
            SystemKind::Sequential(system) => system.save_state(),
            SystemKind::Parallel(system) => system.save_state(),
        }
    }

    /// Loads private state into this system, forwarding any rejection reason.
    pub(crate) fn load_state(&mut self, state: &str) -> Result<(), String> {
        match &mut self.kind {
            SystemKind::Sequential(system) => system.load_state(state),
            SystemKind::Parallel(system) => system.load_state(state),
        }
    }
}

/// A deterministic, validated collection of systems grouped by [`Stage`].
///
/// Sequential systems ([`Schedule::add_system`]) and parallel systems
/// ([`Schedule::add_parallel_system`]) share one namespace, one registration
/// order and one set of `before`/`after` constraints, and count together
/// toward [`MAX_SYSTEMS`]:
///
/// 1. Stages run in the fixed order `First < PreUpdate < Update < PostUpdate < Last`.
/// 2. Within a stage, `before`/`after` constraints are resolved with Kahn's
///    algorithm. Among systems whose predecessors have all been placed, the
///    one with the smallest registration index is emitted first, so the
///    result never depends on hash-map iteration order. A sequential system
///    may be constrained before or after a parallel system and vice versa, as
///    long as both live in the same stage.
/// 3. During a step, consecutive enabled parallel systems in the resolved
///    execution plan run together as one parallel group on scoped threads; see
///    [`crate::ParallelSystem`] and [`crate::SceneRuntime::step`].
///
/// Disabled systems (see [`Schedule::set_enabled`]) stay in the graph and keep
/// their ordering constraints; they are only skipped when the runtime builds
/// its execution plan. [`Schedule::ordered_systems`], [`Schedule::contains`],
/// [`Schedule::len`], [`Schedule::system_names`], [`Schedule::enabled`] and
/// [`Schedule::set_enabled`] treat both kinds uniformly.
#[derive(Default)]
pub struct Schedule {
    pub(crate) systems: Vec<SystemEntry>,
}

impl fmt::Debug for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let described: Vec<(&Stage, &str, bool, &Order, &str)> = self
            .systems
            .iter()
            .map(|entry| {
                let kind = match &entry.kind {
                    SystemKind::Sequential(_) => "sequential",
                    SystemKind::Parallel(_) => "parallel",
                };
                (
                    &entry.stage,
                    entry.name.as_str(),
                    entry.enabled,
                    &entry.order,
                    kind,
                )
            })
            .collect();
        f.debug_struct("Schedule")
            .field("systems", &described)
            .finish()
    }
}

impl Schedule {
    /// Creates an empty schedule.
    #[must_use]
    pub fn new() -> Self {
        Self {
            systems: Vec::new(),
        }
    }

    /// Adds an enabled sequential system with no ordering constraints.
    ///
    /// The name must be 1..=64 bytes, non-empty and free of control
    /// characters, and must not already be registered (sequential and
    /// parallel systems share the namespace).
    pub fn add_system(
        &mut self,
        stage: Stage,
        name: impl Into<String>,
        system: Box<dyn System>,
    ) -> Result<&mut Self, ScheduleError> {
        self.add_system_with_order(stage, name, Order::default(), system)
    }

    /// Adds an enabled sequential system with explicit `before`/`after`
    /// constraints.
    ///
    /// Order targets are not resolved here, so a system may reference another
    /// system that is registered later. Unknown, cross-stage, self-referencing
    /// or cyclic constraints are reported when the order is validated by
    /// [`Schedule::ordered_systems`] or when the runtime runs a step.
    pub fn add_system_with_order(
        &mut self,
        stage: Stage,
        name: impl Into<String>,
        order: Order,
        system: Box<dyn System>,
    ) -> Result<&mut Self, ScheduleError> {
        self.register(stage, name.into(), order, SystemKind::Sequential(system))
    }

    /// Adds an enabled parallel system with no ordering constraints.
    ///
    /// Names, duplicates, ordering constraints and the [`MAX_SYSTEMS`] limit
    /// are shared with sequential systems; see [`Schedule::add_system`].
    pub fn add_parallel_system(
        &mut self,
        stage: Stage,
        name: impl Into<String>,
        system: Box<dyn ParallelSystem>,
    ) -> Result<&mut Self, ScheduleError> {
        self.add_parallel_system_with_order(stage, name, Order::default(), system)
    }

    /// Adds an enabled parallel system with explicit `before`/`after`
    /// constraints.
    ///
    /// Constraints may reference sequential or parallel systems in the same
    /// stage and are validated by [`Schedule::ordered_systems`] or when the
    /// runtime runs a step, exactly like sequential systems.
    pub fn add_parallel_system_with_order(
        &mut self,
        stage: Stage,
        name: impl Into<String>,
        order: Order,
        system: Box<dyn ParallelSystem>,
    ) -> Result<&mut Self, ScheduleError> {
        self.register(stage, name.into(), order, SystemKind::Parallel(system))
    }

    fn register(
        &mut self,
        stage: Stage,
        name: String,
        order: Order,
        kind: SystemKind,
    ) -> Result<&mut Self, ScheduleError> {
        validate_system_name(&name)?;
        if self.contains(&name) {
            return Err(ScheduleError::DuplicateName(name));
        }
        if self.systems.len() >= MAX_SYSTEMS {
            return Err(ScheduleError::LimitExceeded {
                what: "systems",
                limit: MAX_SYSTEMS,
            });
        }
        self.systems.push(SystemEntry {
            stage,
            name,
            order,
            enabled: true,
            kind,
        });
        Ok(self)
    }

    /// Removes a sequential system and returns it.
    ///
    /// Other systems whose `before`/`after` constraints still name the removed
    /// system make ordering validation fail with
    /// [`ScheduleError::UnknownSystem`] until they are updated or removed.
    ///
    /// Only sequential systems can be removed here: naming an unknown system
    /// returns [`ScheduleError::UnknownSystem`], and naming a parallel system
    /// returns [`ScheduleError::NotSequential`] without removing anything (use
    /// [`Schedule::remove_parallel_system`] for parallel systems).
    pub fn remove_system(&mut self, name: &str) -> Result<Box<dyn System>, ScheduleError> {
        let index = self
            .position(name)
            .ok_or_else(|| ScheduleError::UnknownSystem(name.to_owned()))?;
        if !matches!(self.systems[index].kind, SystemKind::Sequential(_)) {
            return Err(ScheduleError::NotSequential(name.to_owned()));
        }
        match self.systems.remove(index).kind {
            SystemKind::Sequential(system) => Ok(system),
            SystemKind::Parallel(_) => unreachable!("checked sequential above"),
        }
    }

    /// Removes a parallel system and returns it.
    ///
    /// Only parallel systems can be removed here: naming an unknown system
    /// returns [`ScheduleError::UnknownSystem`], and naming a sequential
    /// system returns [`ScheduleError::NotParallel`] without removing anything
    /// (use [`Schedule::remove_system`] for sequential systems). Constraints
    /// naming the removed system are handled exactly as in
    /// [`Schedule::remove_system`].
    pub fn remove_parallel_system(
        &mut self,
        name: &str,
    ) -> Result<Box<dyn ParallelSystem>, ScheduleError> {
        let index = self
            .position(name)
            .ok_or_else(|| ScheduleError::UnknownSystem(name.to_owned()))?;
        if !self.systems[index].is_parallel() {
            return Err(ScheduleError::NotParallel(name.to_owned()));
        }
        match self.systems.remove(index).kind {
            SystemKind::Parallel(system) => Ok(system),
            SystemKind::Sequential(_) => unreachable!("checked parallel above"),
        }
    }

    /// Enables or disables a system (sequential or parallel). Disabled systems
    /// keep their place and constraints and are skipped when the runtime
    /// executes a step.
    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<(), ScheduleError> {
        let entry = self
            .systems
            .iter_mut()
            .find(|entry| entry.name == name)
            .ok_or_else(|| ScheduleError::UnknownSystem(name.to_owned()))?;
        entry.enabled = enabled;
        Ok(())
    }

    /// Whether the named system is enabled, or `None` when it is not registered.
    #[must_use]
    pub fn enabled(&self, name: &str) -> Option<bool> {
        self.systems
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.enabled)
    }

    /// Whether a system with this name is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.position(name).is_some()
    }

    /// Number of registered systems (enabled and disabled).
    #[must_use]
    pub fn len(&self) -> usize {
        self.systems.len()
    }

    /// Whether no system is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.systems.is_empty()
    }

    /// Names registered in `stage`, in registration order (disabled systems
    /// included).
    #[must_use]
    pub fn system_names(&self, stage: Stage) -> Vec<String> {
        self.systems
            .iter()
            .filter(|entry| entry.stage == stage)
            .map(|entry| entry.name.clone())
            .collect()
    }

    /// Validates all ordering constraints and returns every registered system
    /// (enabled or disabled) in deterministic execution order.
    ///
    /// Fails with [`ScheduleError::UnknownSystem`] for a missing target,
    /// [`ScheduleError::CrossStageOrder`] when a target lives in another
    /// stage, and [`ScheduleError::OrderCycle`] when constraints form a cycle.
    /// Calling it repeatedly always yields the same result.
    pub fn ordered_systems(&self) -> Result<Vec<(Stage, String)>, ScheduleError> {
        let order = self.resolve_order()?;
        Ok(order
            .into_iter()
            .map(|index| {
                let entry = &self.systems[index];
                (entry.stage, entry.name.clone())
            })
            .collect())
    }

    /// Validates the order and returns the indices of enabled systems in
    /// execution order.
    pub(crate) fn execution_plan(&self) -> Result<Vec<usize>, ScheduleError> {
        let order = self.resolve_order()?;
        Ok(order
            .into_iter()
            .filter(|&index| self.systems[index].enabled)
            .collect())
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.systems.iter().position(|entry| entry.name == name)
    }

    /// Index of the registered system named `name` (sequential or parallel,
    /// enabled or disabled), or `None` when no such system exists.
    pub(crate) fn index_of(&self, name: &str) -> Option<usize> {
        self.position(name)
    }

    /// Indices of every registered system (sequential and parallel, enabled
    /// and disabled) in ascending system-name byte order.
    pub(crate) fn indices_by_name(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.systems.len()).collect();
        indices.sort_by(|&left, &right| {
            self.systems[left]
                .name
                .as_bytes()
                .cmp(self.systems[right].name.as_bytes())
        });
        indices
    }

    /// Registered name of the system at `index`.
    pub(crate) fn name_at(&self, index: usize) -> &str {
        &self.systems[index].name
    }

    /// Captures the private state of the system at `index`.
    pub(crate) fn save_state_at(&self, index: usize) -> Option<String> {
        self.systems[index].save_state()
    }

    /// Loads private state into the system at `index`.
    pub(crate) fn load_state_at(&mut self, index: usize, state: &str) -> Result<(), String> {
        self.systems[index].load_state(state)
    }

    /// Resolves and validates the global execution order as indices into
    /// `self.systems`.
    fn resolve_order(&self) -> Result<Vec<usize>, ScheduleError> {
        let mut by_name: BTreeMap<&str, usize> = BTreeMap::new();
        for (index, entry) in self.systems.iter().enumerate() {
            by_name.insert(entry.name.as_str(), index);
        }

        // edges[u] holds every v such that u must run before v.
        let mut edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); self.systems.len()];
        for (index, entry) in self.systems.iter().enumerate() {
            for target in entry.order.before.iter().chain(entry.order.after.iter()) {
                let Some(&target_index) = by_name.get(target.as_str()) else {
                    return Err(ScheduleError::UnknownSystem(target.clone()));
                };
                let target_entry = &self.systems[target_index];
                if target_entry.stage != entry.stage {
                    return Err(ScheduleError::CrossStageOrder {
                        system: entry.name.clone(),
                        system_stage: entry.stage,
                        target: target.clone(),
                        target_stage: target_entry.stage,
                    });
                }
            }
            for target in &entry.order.before {
                if let Some(&target_index) = by_name.get(target.as_str()) {
                    edges[index].insert(target_index);
                }
            }
            for target in &entry.order.after {
                if let Some(&target_index) = by_name.get(target.as_str()) {
                    edges[target_index].insert(index);
                }
            }
        }

        let mut ordered = Vec::with_capacity(self.systems.len());
        for stage in Stage::ALL {
            let nodes: Vec<usize> = (0..self.systems.len())
                .filter(|&index| self.systems[index].stage == stage)
                .collect();
            if nodes.is_empty() {
                continue;
            }
            // Local indices follow registration order, so comparing local
            // indices compares registration indices.
            let mut local_of = vec![usize::MAX; self.systems.len()];
            for (local, &global) in nodes.iter().enumerate() {
                local_of[global] = local;
            }
            let count = nodes.len();
            let mut successors: Vec<Vec<usize>> = vec![Vec::new(); count];
            let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); count];
            let mut indegree: Vec<usize> = vec![0; count];
            for (local, &global) in nodes.iter().enumerate() {
                for &target_global in &edges[global] {
                    let target_local = local_of[target_global];
                    successors[local].push(target_local);
                    predecessors[target_local].push(local);
                    indegree[target_local] += 1;
                }
            }

            // Kahn's algorithm; `ready` is ordered by registration index.
            let mut ready: BTreeSet<usize> = (0..count).filter(|&l| indegree[l] == 0).collect();
            let mut stage_order: Vec<usize> = Vec::with_capacity(count);
            let mut emitted = vec![false; count];
            while let Some(&local) = ready.iter().next() {
                ready.remove(&local);
                emitted[local] = true;
                stage_order.push(nodes[local]);
                for &next in &successors[local] {
                    indegree[next] -= 1;
                    if indegree[next] == 0 {
                        ready.insert(next);
                    }
                }
            }

            if stage_order.len() < count {
                // Every remaining node has a remaining predecessor, so walking
                // the smallest remaining predecessor must repeat a node and
                // reveal a genuine cycle.
                let start = (0..count)
                    .find(|&local| !emitted[local])
                    .expect("a cycle leaves at least one node unemitted");
                let mut path: Vec<usize> = Vec::new();
                let mut position = vec![usize::MAX; count];
                let mut current = start;
                loop {
                    if position[current] != usize::MAX {
                        let mut cycle = path[position[current]..].to_vec();
                        let (min_pos, _) = cycle
                            .iter()
                            .enumerate()
                            .min_by_key(|&(_, &local)| local)
                            .expect("cycle is non-empty");
                        cycle.rotate_left(min_pos);
                        let names = cycle
                            .iter()
                            .map(|&local| self.systems[nodes[local]].name.clone())
                            .collect();
                        return Err(ScheduleError::OrderCycle(names));
                    }
                    position[current] = path.len();
                    path.push(current);
                    current = *predecessors[current]
                        .iter()
                        .filter(|&&pred| !emitted[pred])
                        .min()
                        .expect("remaining node has a remaining predecessor");
                }
            }
            ordered.extend(stage_order);
        }
        Ok(ordered)
    }
}

pub(crate) fn validate_system_name(name: &str) -> Result<(), ScheduleError> {
    if name.is_empty() || name.len() > MAX_SYSTEM_NAME_BYTES || name.chars().any(char::is_control) {
        Err(ScheduleError::InvalidName(name.to_owned()))
    } else {
        Ok(())
    }
}
