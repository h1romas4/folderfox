//! The UI part of `general.json`: what is shown and which features are on,
//! with its defaults and ready-made sets.

/// Fine-grained UI visibility & feature toggles so users can keep FolderFox as
/// minimal or as feature-rich as they prefer.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Internal schema version for one-time UI layout migrations.
    pub layout_version: u8,
    /// Show the left Sidebar.
    pub show_sidebar: bool,
    /// Show the compact tool-icon dock at the bottom of the Sidebar.
    pub show_sidebar_tools: bool,
    /// Tab look: "browser" (rounded tab grown out of the toolbar), "pills"
    /// (capsules) or "vertical" (a tab list at the top of the sidebar, no top
    /// tab strip).
    pub tab_style: String,
    /// A collapsed sidebar is a strip of place icons that slides the full
    /// panel out over the files on hover; off = the classic tool rail.
    pub sidebar_hover: bool,
    /// The command bar (new, cut, copy, sort, view...) over the files; off =
    /// the folder title with a few icons and the old toolbar buttons.
    pub command_bar: bool,
    /// File operations behind a toolbar button; off = a panel under the files.
    pub ops_button: bool,
    /// Show the bottom Status Bar.
    pub show_status_bar: bool,
    /// Show the clickable Git branch pill in the Status Bar.
    pub show_status_git: bool,
    /// Downloads of the plugins in the status bar and on the taskbar button.
    pub show_downloads: bool,
    /// The "Загрузки" tab and its history.
    /// Show the dedicated "Загрузки" tab in the UI.
    pub downloads_tab: bool,
    /// Record plugin download history in the background (migrated from legacy
    /// `downloads_tab = false` opt-out on upgrade from `layout_version < 4`).
    pub record_downloads: bool,
    /// Messages when a download starts, ends or fails.
    pub download_notes: bool,
    /// Show file metadata hover card near the cursor.
    pub hover_cards: bool,
    /// Show the expected move/copy destination under the drag preview label.
    pub drag_action_hint: bool,
    /// Subtle alternating row tint in the Details and List views.
    #[serde(default)]
    pub zebra_rows: bool,
    /// Hide file names under tiles in Grid/Photo view; the tooltip still shows the name.
    #[serde(default)]
    pub grid_hide_labels: bool,
    /// Feature toggles (hide unwanted buttons across toolbar, sidebar, and RMB):
    pub feat_git: bool,
    /// Ask for names, passwords and key passphrases git needs.
    pub feat_git_ask: bool,
    pub feat_disk_usage: bool,
    pub feat_shelf: bool,
    pub feat_tags: bool,
    pub feat_organizer: bool,
    pub feat_clouds: bool,
    /// Receiving files over LocalSend (LAN). Off by default (opens a listening port).
    pub feat_localsend: bool,
    /// Plain/explicit-TLS FTP profiles in the cloud dialog. Off by default.
    pub feat_ftp: bool,
    pub feat_dupes: bool,
    pub feat_terminal: bool,
    pub feat_recycle: bool,
    pub feat_quicklook: bool,
    /// WSL distributions in the sidebar (Windows).
    pub feat_wsl: bool,
    /// "Convert to" in the file context menu.
    pub feat_convert: bool,
    /// "New file" (text, Markdown, templates...) in the folder context menu.
    pub feat_new_file: bool,
    /// "Open file location" for shortcuts, links and search hits.
    pub feat_open_location: bool,
    /// Applications of the file type in "Open with".
    pub feat_open_with: bool,
    /// Photo folders of an Immich account open as a timeline.
    pub feat_timeline: bool,
    /// The disk analyzer shows rings instead of the map.
    pub disk_rings: bool,
    /// ... and colours by age instead of contents.
    pub disk_by_age: bool,
    /// "Run as administrator" in the context menu (Windows).
    pub feat_run_as_admin: bool,
    /// "Pin to Start" in the context menu (Windows).
    pub feat_pin_start: bool,
    /// Toolbar action buttons: order, visibility, separators and custom commands.
    #[serde(default)]
    pub toolbar: crate::toolbar::ToolbarLayout,
    /// Home page: "Quick access" section.
    #[serde(default = "default_true")]
    pub home_quick_access: bool,
    /// Home page: "Pinned" section.
    #[serde(default = "default_true")]
    pub home_pinned: bool,
    /// Home page: "Clouds & network" section.
    #[serde(default = "default_true")]
    pub home_clouds: bool,
    /// Home page: "Recent folders" section.
    #[serde(default = "default_true")]
    pub home_recent: bool,
    /// Home page: "Storage" section.
    #[serde(default = "default_true")]
    pub home_storage: bool,
    /// Drives hidden from the sidebar (paths as shown in the drive list).
    #[serde(default)]
    pub hidden_drives: Vec<String>,
}


impl Default for UiConfig {
    fn default() -> Self {
        Self::standard()
    }
}

impl UiConfig {
    pub fn all() -> Self {
        Self {
            layout_version: 4,
            show_sidebar: true,
            show_sidebar_tools: true,
            tab_style: "browser".into(),
            sidebar_hover: true,
            command_bar: true,
            ops_button: true,
            show_status_bar: true,
            show_status_git: true,
            show_downloads: true,
            downloads_tab: true,
            record_downloads: true,
            download_notes: true,
            hover_cards: true,
            drag_action_hint: true,
            zebra_rows: false,
            grid_hide_labels: false,
            feat_git: true,
            feat_git_ask: true,
            feat_disk_usage: true,
            feat_shelf: true,
            feat_tags: true,
            feat_organizer: true,
            feat_clouds: true,
            feat_localsend: false,
            feat_ftp: false,
            feat_dupes: true,
            feat_terminal: true,
            feat_recycle: true,
            feat_quicklook: true,
            feat_wsl: true,
            feat_convert: true,
            feat_new_file: true,
            feat_open_location: true,
            feat_open_with: true,
            feat_timeline: true,
            disk_rings: false,
            disk_by_age: false,
            feat_run_as_admin: true,
            feat_pin_start: true,
            toolbar: crate::toolbar::ToolbarLayout::default(),
            home_quick_access: true,
            home_pinned: true,
            home_clouds: true,
            home_recent: true,
            home_storage: true,
            hidden_drives: Vec::new(),
        }
    }

    pub fn standard() -> Self {
        Self {
            layout_version: 4,
            show_sidebar: true,
            show_sidebar_tools: true,
            tab_style: "browser".into(),
            sidebar_hover: true,
            command_bar: true,
            ops_button: true,
            show_status_bar: true,
            show_status_git: true,
            show_downloads: true,
            downloads_tab: true,
            record_downloads: true,
            download_notes: true,
            hover_cards: true,
            drag_action_hint: true,
            zebra_rows: false,
            grid_hide_labels: false,
            feat_git: true,
            feat_git_ask: true,
            feat_disk_usage: true,
            feat_shelf: true,
            feat_tags: true,
            feat_organizer: false,
            feat_clouds: true,
            feat_localsend: false,
            feat_ftp: false,
            feat_dupes: false,
            feat_terminal: true,
            feat_recycle: true,
            feat_quicklook: true,
            feat_wsl: true,
            feat_convert: true,
            feat_new_file: true,
            feat_open_location: true,
            feat_open_with: true,
            feat_timeline: true,
            disk_rings: false,
            disk_by_age: false,
            feat_run_as_admin: true,
            feat_pin_start: true,
            toolbar: crate::toolbar::ToolbarLayout::default(),
            home_quick_access: true,
            home_pinned: true,
            home_clouds: true,
            home_recent: true,
            home_storage: true,
            hidden_drives: Vec::new(),
        }
    }

    /// Scenario preset for photo & document review: preview/Quick Look, tags,
    /// conversions and timeline enabled without developer/Git clutter.
    pub fn media() -> Self {
        Self {
            feat_git: false,
            show_status_git: false,
            feat_terminal: false,
            feat_disk_usage: true,
            feat_shelf: true,
            feat_tags: true,
            feat_convert: true,
            feat_quicklook: true,
            feat_timeline: true,
            ..Self::standard()
        }
    }

    pub fn minimal() -> Self {
        Self {
            layout_version: 4,
            show_sidebar: true,
            show_sidebar_tools: false,
            tab_style: "browser".into(),
            sidebar_hover: true,
            command_bar: true,
            ops_button: true,
            show_status_bar: true,
            show_status_git: false,
            show_downloads: true,
            downloads_tab: true,
            record_downloads: true,
            download_notes: true,
            hover_cards: true,
            drag_action_hint: true,
            zebra_rows: false,
            grid_hide_labels: false,
            feat_git: false,
            feat_git_ask: true,
            feat_disk_usage: false,
            feat_shelf: false,
            feat_tags: false,
            feat_organizer: false,
            feat_clouds: false,
            feat_localsend: false,
            feat_ftp: false,
            feat_dupes: false,
            feat_terminal: true,
            feat_recycle: true,
            feat_quicklook: true,
            feat_wsl: true,
            feat_convert: true,
            feat_new_file: true,
            feat_open_location: true,
            feat_open_with: true,
            feat_timeline: true,
            disk_rings: false,
            disk_by_age: false,
            feat_run_as_admin: true,
            feat_pin_start: true,
            toolbar: crate::toolbar::ToolbarLayout::default(),
            home_quick_access: true,
            home_pinned: true,
            home_clouds: true,
            home_recent: true,
            home_storage: true,
            hidden_drives: Vec::new(),
        }
    }
}

/// Comparison key of a drive path: exact on Linux, case-insensitive without a
/// trailing separator on Windows.
fn drive_key(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        raw.trim_end_matches(['\\', '/']).to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

impl UiConfig {
    /// Whether `path` is hidden from the sidebar drive list.
    pub fn is_drive_hidden(&self, path: &std::path::Path) -> bool {
        let key = drive_key(path);
        self.hidden_drives.iter().any(|entry| drive_key(std::path::Path::new(entry)) == key)
    }

    /// Hides `path` from the sidebar, or shows it again when already hidden.
    pub fn toggle_hidden_drive(&mut self, path: &std::path::Path) {
        let key = drive_key(path);
        if let Some(pos) = self
            .hidden_drives
            .iter()
            .position(|entry| drive_key(std::path::Path::new(entry)) == key)
        {
            self.hidden_drives.remove(pos);
        } else {
            self.hidden_drives.push(path.to_string_lossy().into_owned());
        }
    }
}

fn default_true() -> bool {
    true
}

/// Formats a path for clipboard "Copy path" according to `fmt` ("raw" | "quoted" | "forward_slash").
pub fn format_copy_path(path: &std::path::Path, fmt: &str) -> String {
    let raw = path.to_string_lossy();
    match fmt {
        "quoted" => format!("\"{}\"", raw.replace('"', "\\\"")),
        "forward_slash" => raw.replace('\\', "/"),
        _ => raw.into_owned(),
    }
}

#[cfg(test)]
#[path = "ui_config_tests.rs"]
mod tests;
