//! Addresses of the program's own places ("folderfox:home", `trash:///`,
//! `disk:///<dir>`...): pure text checks, no disk access. Code asks
//! `Location::parse` of the engine instead of calling the `is_*` checks.

use std::path::{Path, PathBuf};

/// The start page ("Главная"): drives, pinned and recent folders. A pane
/// shows it like a folder that has no entries; the workspace draws it.
pub const HOME: &str = "folderfox:home";

pub fn is_home(path: &Path) -> bool {
    path.as_os_str() == HOME
}

/// A Windows Shell / MTP namespace path (`::{...}`).
pub fn is_shell_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("::")
}

/// The Recycle Bin.
pub mod trash_page {
    use super::*;

    pub const URI: &str = "trash:///";

    pub fn is_trash(path: &Path) -> bool {
        path.to_str().is_some_and(|s| s.strip_prefix("trash:").is_some_and(|rest| rest.chars().all(|c| c == '/')))
    }
}

/// "Недавние".
pub mod recent_page {
    use super::*;

    pub const URI: &str = "recent:///";

    pub fn is_recent(path: &Path) -> bool {
        path.to_str().is_some_and(|s| s.trim_end_matches('/') == "recent:")
    }
}

/// The downloads manager.
pub mod downloads_page {
    use super::*;

    pub const URI: &str = "downloads:///";

    pub fn is_page(path: &Path) -> bool {
        path.to_str().is_some_and(|s| s.trim_end_matches('/') == "downloads:")
    }
}

/// The disk usage analyzer (`disk:///<folder>`).
pub mod disk_page {
    use super::*;

    /// The page with all drives; a folder follows for its analysis.
    pub const URI: &str = "disk:///";

    pub fn is_page(path: &Path) -> bool {
        path.to_str().is_some_and(|p| p.starts_with(URI) || p == "disk:" || p == "disk:/" || p == "disk://")
    }

    /// The page that analyzes `dir`.
    pub fn page(dir: &Path) -> PathBuf {
        page_with(URI, dir)
    }

    /// The folder a page is about; `None` for the one with all drives.
    pub fn target(page: &Path) -> Option<PathBuf> {
        target_with(URI, page)
    }

    /// The page one level up.
    pub fn up(path: &Path) -> Option<PathBuf> {
        let dir = target(path)?;
        Some(match dir.parent() {
            Some(p) => page_of_root(p),
            None => PathBuf::from(URI),
        })
    }

    pub fn page_of_root(dir: &Path) -> PathBuf {
        if !cfg!(windows) && dir == Path::new("/") { PathBuf::from(format!("{URI}.")) } else { page(dir) }
    }
}

/// The embedded Git view (`git:///<folder>`).
pub mod git_page {
    use super::*;

    /// Virtual tab URI prefix for the embedded Git view (`git:///<folder>`).
    pub const URI: &str = "git:///";

    pub fn is_page(path: &Path) -> bool {
        path.to_str().is_some_and(|p| p.starts_with(URI) || p == "git:" || p == "git:/" || p == "git://")
    }

    /// The virtual tab path for the Git view of `dir`.
    pub fn page(dir: &Path) -> PathBuf {
        page_with(URI, dir)
    }

    /// The folder a `git:///` tab inspects.
    pub fn target(page: &Path) -> Option<PathBuf> {
        target_with(URI, page)
    }

    pub fn title(page: &Path) -> String {
        match target(page) {
            Some(dir) => {
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dir.to_string_lossy().into_owned());
                format!("Git: {name}")
            }
            None => "Git".into(),
        }
    }
}

fn page_with(uri: &str, dir: &Path) -> PathBuf {
    let dir = dir.to_string_lossy();
    PathBuf::from(format!("{uri}{}", if cfg!(windows) { &dir } else { dir.trim_start_matches('/') }))
}

fn target_with(uri: &str, page: &Path) -> Option<PathBuf> {
    let rest = page.to_str()?.strip_prefix(uri)?;
    // The root of a Linux system is told from the page without a folder by a dot.
    match rest {
        "" => None,
        _ if cfg!(windows) => Some(PathBuf::from(rest)),
        "." => Some(PathBuf::from("/")),
        _ => Some(PathBuf::from(format!("/{rest}"))),
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    #[test]
    fn pages_keep_their_folder() {
        let dir = if cfg!(windows) { Path::new("C:\\a b") } else { Path::new("/a b/c") };
        assert_eq!(disk_page::target(&disk_page::page(dir)).as_deref(), Some(dir));
        assert_eq!(git_page::target(&git_page::page(dir)).as_deref(), Some(dir));
        assert_eq!(disk_page::target(Path::new(disk_page::URI)), None);
        assert_eq!(git_page::title(Path::new(git_page::URI)), "Git");
        if !cfg!(windows) {
            let root = disk_page::page_of_root(Path::new("/"));
            assert_eq!(root, Path::new("disk:///."));
            assert_eq!(disk_page::target(&root).as_deref(), Some(Path::new("/")));
        }
    }

    #[test]
    fn places_are_told_apart() {
        let own = [HOME, trash_page::URI, recent_page::URI, downloads_page::URI, disk_page::URI, git_page::URI];
        for (i, uri) in own.iter().enumerate() {
            let p = Path::new(uri);
            let checks = [
                is_home(p),
                trash_page::is_trash(p),
                recent_page::is_recent(p),
                downloads_page::is_page(p),
                disk_page::is_page(p),
                git_page::is_page(p),
            ];
            assert_eq!(checks.iter().position(|c| *c), Some(i), "{uri}");
            assert_eq!(checks.iter().filter(|c| **c).count(), 1, "{uri}");
            assert!(!is_shell_path(p));
        }
        assert!(is_shell_path(Path::new("::{20D04FE0}")));
        assert!(!trash_page::is_trash(Path::new("trash:///name")));
    }
}
