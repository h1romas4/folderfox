use core::prelude::v1::test;

use super::*;
use crate::bench::{Dir, measure};

#[test]
#[ignore = "benchmark"]
fn bench_json_settings() {
    let dir = Dir::new("settings");
    let general = dir.path().join("general.json");
    let appearance = dir.path().join("appearance.json");
    let (g, a) = (General::default(), Appearance::default());
    crate::util::write_json_atomic(&general, &g, false).unwrap();
    crate::util::write_json_atomic(&appearance, &a, false).unwrap();
    let size = |p: &std::path::Path| Some(std::fs::metadata(p).unwrap().len());

    // Saves include the fsync of the file and of its folder.
    measure("json_save_general", 50, size(&general), || {
        crate::util::write_json_atomic(&general, &g, false).unwrap()
    });
    measure("json_load_general", 100, size(&general), || {
        folderfox_core::config::load_json_field_resilient::<General>(&general)
    });
    measure("json_save_appearance", 50, size(&appearance), || {
        crate::util::write_json_atomic(&appearance, &a, false).unwrap()
    });
    measure("json_load_appearance", 100, size(&appearance), || load_appearance_from(&appearance));
}
