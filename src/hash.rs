//! `folderfox_core::hash`; its benchmarks stay here, with the app's harness.

pub use folderfox_core::hash::*;

#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicU64};

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
#[path = "hash_bench.rs"]
mod bench;
