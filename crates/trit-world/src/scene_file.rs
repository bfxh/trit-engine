//! Scene files: a world, or a set of worlds, as deterministic text.
//!
//! The format is deliberately boring: one record per line, integers in
//! millimetres, ids written down instead of re-derived. That is what makes a
//! round trip useful — a body keeps its id, a trigger keeps pointing at the same
//! body, and the solver sees the same boxes after a load.
//!
//! A file is not a save game of the whole engine: it holds the world layer
//! (`trit-world`) and nothing above it. The camera, input and frame history live
//! in the loop and are deliberately absent.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

use trit_spatial::{Aabb, Capsule, Shape};

use crate::{
    Body, FieldKind, FieldSpec, Platform, StaticBody, StaticBox, Trigger, World, WorldField,
    WorldSet, DEFAULT_STATIC_FRICTION_PERMILLE, DEFAULT_STATIC_ROLLING_GRIP_PERMILLE,
};

mod decode;
mod encode;
mod parse_helpers;
mod reader;
mod world_io;

use self::decode::*;
use self::encode::*;
use self::parse_helpers::*;
use self::reader::*;
pub use self::reader::{SceneError, SCENE_VERSION};
