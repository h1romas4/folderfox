//! What the file engine cannot do itself: the program hands it in once, first
//! thing in `main`. Work without it stops with a panic instead of quietly
//! doing less.

use std::any::Any;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::plugin_vfs::PluginVfs;

pub struct Hooks {
    /// Closes the folder watches of the window at and under these paths until
    /// the returned guard drops: on Windows an open watch blocks a move or delete.
    pub suspend_watches: fn(&[PathBuf]) -> WatchGuard,
    /// Virtual folders of plugins.
    pub plugins: &'static dyn PluginVfs,
}

pub type WatchGuard = Box<dyn Any + Send>;

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// The first call wins; later ones (tests) change nothing.
pub fn init(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

/// Panics when the program forgot `init`: called where work begins, so that
/// the caller fails and not a background thread.
pub(crate) fn hooks() -> &'static Hooks {
    #[cfg(test)]
    HOOKS.get_or_init(|| Hooks { suspend_watches: |_| Box::new(()), plugins: &tests::NoPlugins });
    HOOKS.get().expect("folderfox-engine: hooks::init was not called")
}

pub(crate) fn suspend_watches(targets: &[PathBuf]) -> WatchGuard {
    (hooks().suspend_watches)(targets)
}

/// The tests of the engine itself run without a window and without plugins.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use folderfox_plugin::VfsEntry;

    use crate::plugin_vfs::{PluginVfs, Prefs};

    pub struct NoPlugins;

    fn none<T>() -> Result<T, String> {
        Err(crate::i18n::tr("Плагин не установлен").into())
    }

    impl PluginVfs for NoPlugins {
        fn accounts(&self, _: &Prefs, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn list(&self, _: &str, _: &str, _: &Prefs) -> Result<Vec<VfsEntry>, String> {
            none()
        }
        fn download(&self, _: &str, _: &str, _: &Path, _: &Prefs) -> Result<(), String> {
            none()
        }
        fn upload(&self, _: &str, _: &Path, _: &str, _: &str, _: bool, _: &Prefs) -> Result<(), String> {
            none()
        }
        fn mkdir(&self, _: &str, _: &str, _: &str, _: &Prefs) -> Result<(), String> {
            none()
        }
        fn rename(&self, _: &str, _: &str, _: &str, _: &Prefs) -> Result<(), String> {
            none()
        }
        fn delete(&self, _: &str, _: &str, _: &Prefs) -> Result<(), String> {
            none()
        }
    }
}
