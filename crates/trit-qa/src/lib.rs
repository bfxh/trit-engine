#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Quality baseline for the engine's public data formats: golden compatibility
//! fixtures, deterministic fuzzing, performance budgets and format migration.
//!
//! - [`mod@migration`]: format family detection, version checks and text/binary
//!   migration. Version 1 of every public format is the first frozen baseline,
//!   so the v1 migration is canonical re-serialization; future versions add an
//!   upgrade branch in one place.
//! - [`mod@bench`]: deterministic benchmark workloads, [`bench::BenchReport`] and
//!   budget evaluation, shared by `examples/quality_bench.rs` and
//!   `tests/bench_smoke.rs`.
//!
//! The integration tests in `tests/` freeze the cross-version compatibility
//! baseline (`tests/fixtures/`), fuzz every text and binary parser with a fixed
//! seed, and check the migration rules from [`migration`]. The crate is
//! `std`-only apart from the internal engine crates it exercises.

pub mod bench;
pub mod migration;
