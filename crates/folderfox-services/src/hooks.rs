//! What this crate cannot know itself: the program hands it in once, first
//! thing in `main`. Work without it stops with a panic instead of quietly
//! doing less.

use std::sync::OnceLock;

pub struct Hooks {
    /// Version of the program: what updates are compared with and what servers,
    /// reports and settings files are told. Never the version of this crate.
    pub app_version: &'static str,
    /// Commands in the text of a `general.json`: only the program knows the
    /// types of its settings.
    pub count_programs: fn(&str) -> usize,
    /// How much the picture caches of the window hold, for the problem report.
    pub cache_stats: fn() -> CacheStats,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CacheStats {
    pub thumb_entries: usize,
    pub thumb_bytes: usize,
    pub icons_shell: usize,
    pub icons_pack: usize,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// The first call wins; later ones (tests) change nothing.
pub fn init(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

/// Panics when the program forgot `init`.
pub(crate) fn hooks() -> &'static Hooks {
    #[cfg(test)]
    HOOKS.get_or_init(|| Hooks {
        app_version: env!("CARGO_PKG_VERSION"),
        count_programs: tests::count_programs,
        cache_stats: CacheStats::default,
    });
    HOOKS.get().expect("folderfox-services: hooks::init was not called")
}

pub(crate) fn app_version() -> &'static str {
    hooks().app_version
}

#[cfg(test)]
mod tests {
    /// Enough for the tests here; the real count is tested in the program.
    pub fn count_programs(text: &str) -> usize {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return 0 };
        ["terminal", "editor"].iter().filter(|k| v[**k].as_str().is_some_and(|s| !s.is_empty())).count()
    }
}
