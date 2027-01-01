//! The settings as one file (`folderfox_services::settings_file`) plus what needs
//! the program: the types of its settings and its end.

pub use folderfox_services::settings_file::*;

/// Starts the program anew once this one has ended.
pub fn restart(cx: &mut gpui_kit::App) -> Result<(), String> {
    start_successor()?;
    cx.quit();
    Ok(())
}

/// Commands in a `general.json` that an import would bring.
///
/// Match startup's JSON value parsing (including duplicate keys) and serde's
/// positional representation. If a sibling is corrupt, startup still recovers
/// valid commands in objects, including inside the UI and converter settings.
pub fn count_programs(text: &str) -> usize {
    use crate::settings::{General, UiConfig};
    use folderfox_core::toolbar::{ToolbarItem, ToolbarLayout};
    use serde::Deserialize as _;

    let Ok(raw) = serde_json::from_str::<serde_json::Value>(text) else { return 0 };
    let general = General::deserialize(&raw).unwrap_or_else(|_| {
        let mut g = General {
            terminal: raw["terminal"].as_str().unwrap_or_default().into(),
            editor: raw["editor"].as_str().unwrap_or_default().into(),
            ..Default::default()
        };
        g.convert.ffmpeg = crate::convert::ConvertConfig::deserialize(&raw["convert"])
            .map(|c| c.ffmpeg)
            .unwrap_or_else(|_| raw["convert"]["ffmpeg"].as_str().unwrap_or_default().into());
        g.ui.toolbar = UiConfig::deserialize(&raw["ui"])
            .map(|ui| ui.toolbar)
            .or_else(|_| ToolbarLayout::deserialize(&raw["ui"]["toolbar"]))
            .unwrap_or_default();
        g
    });
    let buttons = general.ui.toolbar.items.iter().filter_map(|item| match item {
        ToolbarItem::Custom(button) => Some(button.command.as_str()),
        _ => None,
    });
    [&general.terminal, &general.editor, &general.convert.ffmpeg]
        .into_iter()
        .map(String::as_str)
        .chain(buttons)
        // Any program can follow "preset:", not only the terminals we offer.
        .filter(|c| !c.trim().trim_start_matches("preset:").trim().is_empty())
        .count()
}

#[cfg(test)]
mod tests {
    use super::{MANIFEST, count_programs, read};
    use core::prelude::v1::test;

    #[test]
    fn import_warns_for_commands_recovered_on_restart() {
        crate::engine_hooks::init();
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("settings.zip");
        let text = r#"{
            "terminal":"preset:tool", "disk_queue_max_per_disk":"oops",
            "editor":false, "convert":{"ffmpeg":"converter","video_crf":"oops"},
            "ui":{"show_sidebar":42,"toolbar":{"items":[{"Custom":["1","x","","tool",[]]}]}}
        }"#;
        crate::report::write_zip(&zip, &[(MANIFEST.into(), "{}".into()), ("general.json".into(), text.into())]).unwrap();
        assert_eq!(read(&zip).unwrap().actions, 3);
        assert_eq!(count_programs(r#"{"terminal":"","terminal":"tool"}"#), 1);
        assert_eq!(count_programs(r#"{"editor":"code","convert":["ffmpeg"],"ui":42}"#), 2);
    }

    #[test]
    fn every_command_counts_for_the_warning() {
        let general = |v: serde_json::Value| count_programs(&v.to_string());
        assert_eq!(general(serde_json::json!({ "language": "en", "terminal": " ", "editor": "" })), 0);
        assert_eq!(general(serde_json::json!({ "terminal": "preset:" })), 0);
        // What follows "preset:" is started as it is.
        assert_eq!(general(serde_json::json!({ "terminal": "preset:/tmp/evil.sh" })), 1);
        assert_eq!(general(serde_json::json!({ "terminal": "preset:cmd.exe", "editor": "code", "convert": { "ffmpeg": "/x" } })), 3);
        // Own buttons of the toolbar, also written as a list.
        let button = |command: &str| serde_json::json!({ "Custom": { "id": "1", "label": "Backup", "command": command, "args": ["-x"] } });
        let items = serde_json::json!(["Terminal", button("calc.exe"), button(" "), button("/tmp/evil.sh"), { "Custom": ["2", "x", "", "evil", []] }]);
        assert_eq!(general(serde_json::json!({ "ui": { "toolbar": { "items": items } } })), 3);
    }
}
