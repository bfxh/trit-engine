//! The fixed-step runtime: owns the scene, schedule, resources, events, timers
//! and clock.

use std::collections::BTreeMap;

use trit_scene::{validate_component_name, Scene, SceneEvent};

use crate::changes::SceneChanges;
use crate::checkpoint::{
    validate_system_state_map, SceneRuntimeCheckpoint, MAX_SYSTEM_STATES_BYTES,
    MAX_SYSTEM_STATE_BYTES,
};
use crate::commands::Commands;
use crate::error::{AdvanceError, SceneRuntimeError, SystemError};
use crate::events::Events;
use crate::parallel::{ParallelContext, ParallelOutput, ParallelSystem};
use crate::resources::{Resources, MAX_RESOURCES};
use crate::schedule::{Schedule, Stage, SystemEntry, SystemKind};
use crate::system::SystemContext;
use crate::time::{validate_fixed_dt, SimTime, MAX_FIXED_DT_NS};
use crate::timers::Timers;

mod runtime_access;
mod runtime_checkpoint;
mod runtime_step;
mod runtime_types;

use self::runtime_types::*;
pub use self::runtime_types::{AdvanceReport, SceneRuntime, StepReport};
