//! CVar registry, validation, archive persistence and atomic file I/O.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::value::{
    parse_bool_strict, parse_float_strict, parse_int_strict, parse_quoted_strict, valid_name,
    CvarAccess, CvarDef, CvarRange, CvarValue, CvarValueError, SetOutcome, MAX_CVARS,
    MAX_CVAR_DESCRIPTION_LEN, MAX_CVAR_TEXT_BYTES, MAX_ENUM_VALUES,
};

mod archive;
mod atomic;
mod errors;
mod registry_impl;

use self::archive::*;
pub use self::errors::{
    ArchiveReport, ConfigIoError, CvarError, ARCHIVE_HEADER, MAX_ARCHIVE_BYTES,
};
pub use self::registry_impl::CvarRegistry;
