//! What the program hands to its library crates: to the file engine
//! (`hooks::Hooks`) the folder watches of its panes and the virtual folders of
//! its plugins, to `folderfox-media` its version and the search for programs,
//! to `folderfox-services` its version, what it knows of its settings and the
//! size of its caches.

use folderfox_services::hooks::CacheStats;

use crate::hooks::Hooks;

/// Must run before any file operation or preview, in every mode of the program.
pub fn init() {
    crate::hooks::init(Hooks {
        suspend_watches: |targets| Box::new(crate::pane::suspend_watches_under(targets)),
        plugins: &folderfox_services::plugins::Vfs,
    });
    folderfox_media::hooks::init(folderfox_media::hooks::Hooks {
        app_version: env!("CARGO_PKG_VERSION"),
        find_executable: crate::util::find_executable,
    });
    folderfox_services::hooks::init(folderfox_services::hooks::Hooks {
        app_version: env!("CARGO_PKG_VERSION"),
        count_programs: crate::settings_file::count_programs,
        cache_stats,
    });
}

fn cache_stats() -> CacheStats {
    let (thumb_entries, thumb_bytes) = crate::preview::ThumbCache::memory_stats();
    let (icons_shell, icons_pack) = crate::icons::IconCache::memory_stats();
    CacheStats { thumb_entries, thumb_bytes, icons_shell, icons_pack }
}

#[cfg(test)]
mod tests {
    /// Every mode of the program (`convert`, `--look`, `--pick`...) starts in
    /// `main` and may touch files, so nothing goes before the hooks.
    #[test]
    fn main_registers_the_hooks_first() {
        let main = include_str!("main.rs").replace("\r\n", "\n");
        assert!(main.contains("\nfn main() {\n    engine_hooks::init();\n"));
    }

    /// The crates have versions of their own; updates, reports and servers
    /// must be told the one of the program.
    #[test]
    fn services_know_the_version_of_the_program() {
        super::init();
        assert_eq!(folderfox_services::updater::current_version(), env!("CARGO_PKG_VERSION"));
    }
}
