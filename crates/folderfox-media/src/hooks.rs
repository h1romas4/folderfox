//! What this crate cannot know itself: the program hands it in once, first
//! thing in `main`. Work without it stops with a panic instead of quietly
//! doing less.

use std::path::PathBuf;
use std::sync::OnceLock;

pub struct Hooks {
    /// Version of the program: a preview worker of another version is refused.
    pub app_version: &'static str,
    /// Finds a program by its bare name: `PATH`, then what was downloaded from
    /// the settings.
    pub find_executable: fn(&str) -> Option<PathBuf>,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// The first call wins; later ones (tests) change nothing.
pub fn init(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

/// Panics when the program forgot `init`: called where work begins, so that
/// the caller fails and not a background thread.
pub(crate) fn hooks() -> &'static Hooks {
    #[cfg(test)]
    HOOKS.get_or_init(|| Hooks {
        app_version: env!("CARGO_PKG_VERSION"),
        find_executable: folderfox_core::util::find_on_path,
    });
    HOOKS.get().expect("folderfox-media: hooks::init was not called")
}
