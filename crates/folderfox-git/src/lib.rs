//! `folderfox-git`: hardened `git` invocation and what the Git window reads and
//! writes, without any UI.
//!
//! Everything here starts processes or reads the disk: never call it on the
//! GPUI UI thread.

pub mod git_data;
pub mod gitcmd;
pub mod repo;

pub(crate) use folderfox_core::{i18n, util};

// Ignored benchmarks, see docs/DEVELOPING.md.
#[cfg(test)]
mod git_data_bench;
