use super::UiConfig;
use std::path::Path;

use core::prelude::v1::test;

#[test]
fn toggle_and_check_hidden_drives() {
    let mut ui = UiConfig::default();
    assert!(!ui.is_drive_hidden(Path::new("/mnt/data")));
    ui.toggle_hidden_drive(Path::new("/mnt/data"));
    assert!(ui.is_drive_hidden(Path::new("/mnt/data")));
    assert!(!ui.is_drive_hidden(Path::new("/mnt/other")));
    assert_eq!(ui.hidden_drives, vec!["/mnt/data".to_string()]);
    ui.toggle_hidden_drive(Path::new("/mnt/data"));
    assert!(!ui.is_drive_hidden(Path::new("/mnt/data")));
    assert!(ui.hidden_drives.is_empty());
    // A missing key in older settings keeps every drive visible.
    let old: UiConfig = serde_json::from_str(r#"{"tab_style":"browser"}"#).unwrap();
    assert!(old.hidden_drives.is_empty());
    ui.toggle_hidden_drive(Path::new("/media/usb"));
    let back: UiConfig = serde_json::from_str(&serde_json::to_string(&ui).unwrap()).unwrap();
    assert!(back.is_drive_hidden(Path::new("/media/usb")));
}

#[cfg(windows)]
#[test]
fn windows_drive_keys_ignore_case_and_trailing_separator() {
    let mut ui = UiConfig::default();
    ui.toggle_hidden_drive(Path::new("D:\\"));
    assert!(ui.is_drive_hidden(Path::new("d:\\")));
    assert!(ui.is_drive_hidden(Path::new("D:")));
    assert!(!ui.is_drive_hidden(Path::new("E:\\")));
}
