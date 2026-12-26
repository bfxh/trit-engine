//! Level packages: one manifest, several scene files, asset references.
//!
//! A package is a directory:
//!
//! ```text
//! level.manifest
//! scenes/scene-000.trit
//! scenes/scene-001.trit
//! assets/...            (referenced, not copied by this layer)
//! ```
//!
//! The manifest is the package layer; a scene file is the world layer. That
//! split is the point: scenes stay independently loadable, while the package
//! says which scenes belong to one level and which external assets it expects.
//! Assets are references (`name -> relative path`), not bytes: copying or
//! importing them is an editor/streaming concern.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use crate::{SceneError, World, WorldSet};

mod manifest;
mod pack_impl;
mod pack_io;
mod types;

use self::manifest::*;
use self::pack_io::*;
use self::types::*;
pub use self::types::{Asset, LevelPack, PackError, PackMeta};
