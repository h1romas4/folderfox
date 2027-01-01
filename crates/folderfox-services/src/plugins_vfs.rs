//! The plugins as the file engine sees them (`folderfox_engine::hooks`).

use std::path::Path;

use folderfox_plugin::VfsEntry;

use crate::plugin_vfs::{PluginVfs, Prefs};

/// The virtual folders of the plugins, for the file engine.
pub struct Vfs;

impl PluginVfs for Vfs {
    fn accounts(&self, prefs: &Prefs, lang: &str) -> Vec<(String, String)> {
        super::vfs_plugins(prefs)
            .into_iter()
            .map(|p| {
                let name = p.manifest.name.get(lang).to_string();
                (p.manifest.id, name)
            })
            .collect()
    }

    fn list(&self, plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<Vec<VfsEntry>, String> {
        super::vfs_list(plugin_id, remote_path, prefs)
    }

    fn download(&self, plugin_id: &str, remote_path: &str, local_dest: &Path, prefs: &Prefs) -> Result<(), String> {
        super::vfs_download(plugin_id, remote_path, local_dest, prefs)
    }

    fn upload(
        &self,
        plugin_id: &str,
        local_src: &Path,
        remote_dir: &str,
        name: &str,
        overwrite: bool,
        prefs: &Prefs,
    ) -> Result<(), String> {
        super::vfs_upload(plugin_id, local_src, remote_dir, name, overwrite, prefs)
    }

    fn mkdir(&self, plugin_id: &str, parent_path: &str, name: &str, prefs: &Prefs) -> Result<(), String> {
        super::vfs_mkdir(plugin_id, parent_path, name, prefs)
    }

    fn rename(&self, plugin_id: &str, remote_path: &str, new_name: &str, prefs: &Prefs) -> Result<(), String> {
        super::vfs_rename(plugin_id, remote_path, new_name, prefs)
    }

    fn delete(&self, plugin_id: &str, remote_path: &str, prefs: &Prefs) -> Result<(), String> {
        super::vfs_delete(plugin_id, remote_path, prefs)
    }
}
