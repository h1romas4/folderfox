//! `folderfox_core::util` plus what needs the app: the TLS provider and the
//! programs downloaded from the settings.

use std::path::PathBuf;

pub use folderfox_core::util::*;

static TLS_ONCE: std::sync::Once = std::sync::Once::new();

/// Installs the ring CryptoProvider for rustls. `ureq` is built with
/// `rustls-no-provider`, so its agents use this process-wide default.
#[allow(deprecated)] // ring is required to keep aws-lc-rs out of the build
pub fn ensure_tls_provider() {
    TLS_ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Searches `PATH` for an executable file named `name`, then the programs
/// downloaded from the settings.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    find_on_path(name).or_else(|| crate::deps::path(&format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}
