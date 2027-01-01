//! The icon catalog (`folderfox_services::icon_store`) with the icon folder of
//! the program.

pub use folderfox_services::icon_store::*;

/// Downloads and installs a pack (`install_pack_into`) and finds it at once.
pub fn install_pack(entry: &CatalogIconPack) -> Result<String, String> {
    let pack_name = install_pack_into(crate::icon_theme::icons_dir(), entry)?;
    crate::icon_theme::rescan();
    Ok(pack_name)
}
