//! The plugins (`folderfox_services::plugins`) with the settings of the program.

pub use folderfox_services::plugins::*;

/// Applies the settings, see `apply_settings`.
pub fn apply(g: &crate::settings::General) {
    apply_settings(&g.language, &g.plugins, &g.convert);
}
