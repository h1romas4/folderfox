//! Virtual folders of plugins as the cloud code sees them. The plugins
//! themselves run in the program, which hands them over in `hooks::Hooks`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use folderfox_plugin::{Values, VfsEntry};
use serde::{Deserialize, Serialize};

use crate::hooks::hooks;
use crate::i18n::tr;

/// Saved in the general settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub on: bool,
    /// Installed plugins that are switched off.
    pub off: BTreeSet<String>,
    /// Options by plugin.
    pub values: BTreeMap<String, Values>,
    /// New versions are installed when the plugin has nothing to do.
    pub auto_update: bool,
    /// Developer Mode: allows installing and running unsigned local plugins.
    #[serde(default)]
    pub allow_unsigned_local: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            on: true,
            off: BTreeSet::new(),
            values: BTreeMap::new(),
            auto_update: true,
            allow_unsigned_local: false,
        }
    }
}

impl Prefs {
    pub fn active(&self, id: &str) -> bool {
        self.on && !self.off.contains(id)
    }
}

/// What the program does for `cloud://plugin:<id>/...`. Every call blocks
/// until the plugin answers or its time is up.
pub trait PluginVfs: Sync {
    /// Id and name (in the language `lang`) of every plugin with virtual folders that may run.
    fn accounts(&self, prefs: &Prefs, lang: &str) -> Vec<(String, String)>;
    fn list(&self, plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<Vec<VfsEntry>, String>;
    fn download(&self, plugin_id: &str, remote_path: &str, local_dest: &Path, prefs: &Prefs) -> Result<(), String>;
    fn upload(
        &self,
        plugin_id: &str,
        local_src: &Path,
        remote_dir: &str,
        name: &str,
        overwrite: bool,
        prefs: &Prefs,
    ) -> Result<(), String>;
    fn mkdir(&self, plugin_id: &str, parent_path: &str, name: &str, prefs: &Prefs) -> Result<(), String>;
    fn rename(&self, plugin_id: &str, remote_path: &str, new_name: &str, prefs: &Prefs) -> Result<(), String>;
    fn delete(&self, plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<(), String>;
}

/// The plugins of the running program.
pub(crate) fn plugins() -> &'static dyn PluginVfs {
    hooks().plugins
}

/// Normalizes and validates a VFS remote path component-by-component.
/// Rejects NUL, control characters, backslashes, `.`, `..`, empty interior
/// segments (`a//b`), and rejects the root path when `allow_root == false`.
pub fn normalize_remote_path(path: &str, allow_root: bool) -> Result<String, String> {
    if path.contains('\0') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(tr("Недопустимый путь").into());
    }
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return if allow_root {
            Ok(String::new())
        } else {
            Err(tr("Недопустимый путь").into())
        };
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if !valid_remote_name(seg) {
            return Err(tr("Недопустимый путь").into());
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

pub fn valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('\0')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}
