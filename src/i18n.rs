//! Interface language: `folderfox_core::i18n` (tables, `tr`, `trf`, `say`)
//! plus what needs the system and the components. The tests that the sources
//! have every translation live here: they read tables of the program.

pub use folderfox_core::i18n::*;

/// The built-in language matching the system: Russian for a Russian system,
/// German for a German system, Chinese for a Chinese system, English otherwise.
/// Used as the default until the user picks one.
pub fn system_language() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: no arguments, returns the user's UI language id.
        let lang = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        match lang & 0x3ff {
            0x19 => "ru",
            0x07 => "de",
            0x04 => "zh",
            _ => "en",
        }
    }
    #[cfg(not(windows))]
    {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        // POSIX order: LANGUAGE (first entry), LC_ALL, LC_MESSAGES, LANG.
        let locale = var("LANGUAGE")
            .map(|v| v.split(':').next().unwrap_or("").to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| var("LC_ALL"))
            .or_else(|| var("LC_MESSAGES"))
            .or_else(|| var("LANG"));
        lang_of_locale(locale.as_deref().unwrap_or(""))
    }
}

/// `ru_RU.UTF-8`, `ru`, `ru-RU` -> "ru"; `de_DE.UTF-8` -> "de";
/// `zh_CN.UTF-8` -> "zh"; anything else (incl. C/POSIX) -> "en".
#[cfg_attr(windows, allow(dead_code))]
fn lang_of_locale(locale: &str) -> &'static str {
    let code = locale.split(['_', '-', '.', '@']).next().unwrap_or("");
    if code.eq_ignore_ascii_case("ru") {
        "ru"
    } else if code.eq_ignore_ascii_case("de") {
        "de"
    } else if code.eq_ignore_ascii_case("zh") {
        "zh"
    } else {
        "en"
    }
}

#[cfg(test)]
mod system_language_tests {
    use super::lang_of_locale;

    #[test]
    fn locale_names_map_to_built_in_languages() {
        for ru in ["ru_RU.UTF-8", "ru", "ru-RU", "RU_ru", "ru_UA.UTF-8@euro"] {
            assert_eq!(lang_of_locale(ru), "ru", "{ru}");
        }
        for de in ["de_DE.UTF-8", "de", "de-AT", "DE_de", "de_CH.UTF-8"] {
            assert_eq!(lang_of_locale(de), "de", "{de}");
        }
        for zh in ["zh_CN.UTF-8", "zh", "zh-CN", "zh_TW.UTF-8", "ZH_hk"] {
            assert_eq!(lang_of_locale(zh), "zh", "{zh}");
        }
        for en in ["en_US.UTF-8", "C.UTF-8", "POSIX", "", "fr_FR.UTF-8", "rue_UA"] {
            assert_eq!(lang_of_locale(en), "en", "{en}");
        }
    }

    #[test]
    fn system_language_detects_german_and_chinese_locales() {
        assert_eq!(lang_of_locale("de_DE.UTF-8"), "de");
        assert_eq!(lang_of_locale("zh_CN.UTF-8"), "zh");
    }
}

/// Switches the language (see `folderfox_core::i18n::set_language`) and tells
/// the ready-made components and the tray.
pub fn set_language(code: &str) {
    let mode = folderfox_core::i18n::set_language(code);
    // The ready-made components have their own words.
    gpui_kit::component::set_locale(match mode {
        MODE_RU => "ru",
        MODE_ZH => "zh-CN",
        _ => "en",
    });
    #[cfg(windows)]
    folderfox_win::tray::set_labels(tr("Открыть FolderFox"), tr("Выход"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use folderfox_core::i18n::parse;

    /// German and Simplified Chinese entries that are present must be valid
    /// and preserve placeholders; missing keys fall back to English at runtime
    /// so adding a new UI string never blocks CI on every language table.
    #[test]
    fn builtin_languages_entries_are_valid_and_keep_placeholders() {
        let en = parse(include_str!("../i18n/en.tsv"));
        for (code, text) in [("de", include_str!("../i18n/de.tsv")), ("zh", include_str!("../i18n/zh.tsv"))] {
            let table = parse(text);
            assert!(!table.is_empty(), "{code}: translation table is empty");
            for (ru, translated) in table.iter() {
                assert!(en.contains_key(ru), "{code}: unknown key not in en.tsv: {ru:?}");
                assert!(!translated.trim().is_empty(), "{code}: empty translation for {ru:?}");
                assert_eq!(
                    translated.matches("{}").count(),
                    ru.matches("{}").count(),
                    "{code}: {{}} placeholder count differs for {ru:?} => {translated:?}"
                );
                let braces = |s: &str| s.matches('{').count();
                assert_eq!(
                    braces(translated),
                    braces(ru),
                    "{code}: placeholder count differs for {ru:?} => {translated:?}"
                );
                assert!(!translated.contains('\t') && !translated.contains('\n'), "{code}: bad character in {ru:?}");
            }
        }
    }

    #[test]
    fn builtin_tsv_files_have_no_duplicate_keys_and_match_en_coverage() {
        use std::collections::HashSet;

        fn tsv_keys(name: &str, text: &'static str) -> HashSet<&'static str> {
            let mut keys = HashSet::new();
            for (i, line) in text.lines().enumerate() {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    continue;
                }
                let (key, value) =
                    line.split_once('\t').unwrap_or_else(|| panic!("{name}:{}: missing tab", i + 1));
                assert!(!key.is_empty() && !value.is_empty(), "{name}:{}: empty key or value", i + 1);
                assert!(!value.contains('\t'), "{name}:{}: extra tab", i + 1);
                assert!(keys.insert(key), "{name}:{}: duplicate key {key:?}", i + 1);
            }
            keys
        }

        let en = tsv_keys("en.tsv", include_str!("../i18n/en.tsv"));
        let de = tsv_keys("de.tsv", include_str!("../i18n/de.tsv"));
        let zh = tsv_keys("zh.tsv", include_str!("../i18n/zh.tsv"));
        assert!(!en.is_empty());
        for (name, keys) in [("de.tsv", &de), ("zh.tsv", &zh)] {
            let mut missing: Vec<&str> = en.difference(keys).copied().collect();
            missing.sort_unstable();
            assert!(missing.is_empty(), "{name} is missing keys from en.tsv: {missing:?}");
        }
    }

    /// Every `tr("…")` / `trf("…")` in the sources has an English line, and
    /// both sides use the same placeholders.
    #[test]
    fn english_covers_the_sources() {
        let en = parse(include_str!("../i18n/en.tsv"));
        let mut missing = Vec::new();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut stack = vec![root.join("src")];
        stack.extend(
            std::fs::read_dir(root.join("crates")).unwrap().flatten().map(|e| e.path().join("src")).filter(|p| p.is_dir()),
        );
        let re = regex::Regex::new(r#"\btrf?\(\s*"((?:[^"\\]|\\.)*)""#).unwrap();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("i18n.rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    for c in re.captures_iter(&text) {
                        // Rust string escapes as they appear in the source.
                        let key = c[1].replace("\\\"", "\"").replace("\\\\", "\\").replace("\\n", "\n");
                        match en.get(key.as_str()) {
                            None => missing.push(format!("{}: {key}", p.display())),
                            Some(t) => {
                                let count = |s: &str| s.matches('{').count();
                                if count(&key) != count(t) {
                                    missing.push(format!("placeholders differ: {key} => {t}"));
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(missing.is_empty(), "no English for:\n{}", missing.join("\n"));
    }

    /// A file that holds only tests or benchmarks of its sibling.
    fn is_test_file(path: &std::path::Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name == "tests.rs" || name.ends_with("_tests.rs") || name.ends_with("_bench.rs")
    }

    /// The sources of the program and its crates without their tests.
    fn sources() -> Vec<(String, String)> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut stack = vec![root.join("src"), root.join("crates")];
        let mut out = Vec::new();
        // Only an inline test module ends a file: after `mod x;` code goes on.
        let test_mod = regex::Regex::new(r"#\[cfg\(test\)\]\nmod \w+ \{").unwrap();
        while let Some(dir) = stack.pop() {
            for p in std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    if !p.ends_with("tests") {
                        stack.push(p);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") && !is_test_file(&p) {
                    // CRLF checkouts (Windows, autocrlf) split on the same marker.
                    let text = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
                    let code = test_mod.split(&text).next().unwrap();
                    let code: String =
                        code.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
                    let name = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                    out.push((name, code));
                }
            }
        }
        out
    }

    /// `format!` places ("{e:?}") as the table has them ("{}").
    fn as_key(literal: &str) -> String {
        let place = regex::Regex::new(r"\{[^{}]*\}").unwrap();
        let joined = regex::Regex::new(r"\\\n\s*").unwrap().replace_all(literal, "").into_owned();
        place.replace_all(&joined.replace("\\\"", "\"").replace("\\\\", "\\"), "{}").into_owned()
    }

    /// A Russian text anywhere in the code has an English one: a library
    /// crate cannot call `tr`, its texts go through `say` / `label`.
    #[test]
    fn no_russian_without_english() {
        // Not texts of the window: sample data, input in both languages,
        // tables that hold every language themselves.
        const OWN: &[&str] = &[
            "src/i18n.rs",
            "crates/folderfox-core/src/i18n.rs",
            "src/devdata.rs",
            "crates/folderfox-services/src/disk_tree.rs",
            "crates/folderfox-media/src/viewers/numfmt.rs",
            "crates/folderfox-media/src/viewers/font.rs",
            "crates/folderfox-setup/src/i18n.rs",
            "crates/folderfox-core/src/layouts.rs",
        ];
        const PARTS: &[&str] = &["парол"];
        let keys: std::collections::HashSet<String> =
            parse(include_str!("../i18n/en.tsv")).keys().map(|k| as_key(k)).collect();
        let re = regex::Regex::new(r#""((?:[^"\\]|\\[\s\S])*)""#).unwrap();
        let cyrillic = |s: &str| s.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c));
        let mut missing = Vec::new();
        for (name, code) in sources().iter().filter(|(n, _)| !OWN.contains(&n.as_str())) {
            for c in re.captures_iter(code).filter(|c| cyrillic(&c[1])) {
                let key = as_key(&c[1]);
                if !keys.contains(&key) && !PARTS.contains(&key.as_str()) {
                    missing.push(format!("{name}: {key}"));
                }
            }
        }
        assert!(missing.is_empty(), "no English for:\n{}", missing.join("\n"));
    }

    /// An English error has a Russian text, so that a Russian window does
    /// not show it as it is.
    #[test]
    fn no_english_error_without_russian() {
        // Programs without a window of the app, and talk between processes.
        const OWN: &[&str] = &[
            "crates/folderfox-setup/",
            "crates/folderfox-preview-protocol/",
            "crates/folderfox-win/src/lockers.rs",
            "crates/folderfox-services/src/instance.rs",
            "src/api.rs",
        ];
        // Names of system calls and protocols: the same in every language.
        const AS_IS: &[&str] = &[
            "LIMIT_EXCEEDED",
            "{} wrong password",
            "mpv_create",
            "null pidl",
            "null IStream",
            "empty HGLOBAL",
            "unsupported TYMED",
            "GetData: {}",
            "OleGetClipboard: {}",
            "IStream::Read failed: {}",
            "CryptProtectData failed: {}",
            "CryptUnprotectData failed: {}",
            "FSCTL_QUERY_USN_JOURNAL: {}",
            "FSCTL_ENUM_USN_DATA: {}",
            "STA error: {}",
            "RegCreateKeyExW({}): {}",
            "RegSetValueExW({}): {}",
            "RegOpenKeyExW({}): {}",
            "RegDeleteValueW({}): {}",
            "SFTP: {}",
            "Cloudreve: {}",
            "Cloudreve {}: {}",
            "Immich ({}): {}",
            "rar: {}",
            "{} (gio: {})",
        ];
        let known: std::collections::HashSet<String> =
            templates().map(as_key).collect();
        let res = [
            r#"(?:\bErr|\bok_or|\bbail)\(\s*(?:format!\(\s*)?"((?:[^"\\]|\\.)*)""#,
            r#"\bok_or_else\(\|\|\s*(?:format!\(\s*)?"((?:[^"\\]|\\.)*)""#,
            r#"\bmap_err\(\|\w+(?::[^|]*)?\|\s*format!\(\s*"((?:[^"\\]|\\.)*)""#,
        ]
        .map(|r| regex::Regex::new(r).unwrap());
        let mut missing = Vec::new();
        for (name, code) in sources().iter().filter(|(n, _)| !OWN.iter().any(|o| n.starts_with(o))) {
            for c in res.iter().flat_map(|r| r.captures_iter(code)) {
                let key = as_key(&c[1]);
                let words = key.split(|c: char| !c.is_ascii_alphabetic()).any(|w| w.len() > 2);
                if words && !known.contains(&key) && !AS_IS.contains(&key.as_str()) {
                    missing.push(format!("{name}: {key}"));
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "no Russian for:\n{}", missing.join("\n"));
    }

    /// The switches of the settings take their texts as plain arguments.
    #[test]
    fn english_covers_the_settings_pages() {
        let en = parse(include_str!("../i18n/en.tsv"));
        let re = regex::Regex::new(r#""((?:[^"\\\n]|\\.)*[а-яё](?:[^"\\\n]|\\.)*)""#).unwrap();
        // Every `src/settings*.rs` and `src/settings/`, so that a split stays covered,
        // and what of the settings lives in `folderfox-services`.
        let files: Vec<(String, String)> = sources()
            .into_iter()
            .filter(|(name, _)| name.starts_with("src/settings") || name.starts_with("crates/folderfox-services/src/settings"))
            .collect();
        assert!(!files.is_empty(), "no settings sources");
        let missing: Vec<String> = files
            .iter()
            .flat_map(|(_, code)| re.captures_iter(code))
            .map(|c| c[1].replace("\\\"", "\"").replace("\\\\", "\\"))
            .filter(|key| !en.contains_key(key.as_str()))
            .collect();
        assert!(missing.is_empty(), "no English for:\n{}", missing.join("\n"));
    }

    /// Strings that live in static tables (and are translated where shown)
    /// have English lines too.
    #[test]
    fn english_covers_static_tables() {
        let en = parse(include_str!("../i18n/en.tsv"));
        let mut keys: Vec<&str> = Vec::new();
        for (_, label, hint) in crate::preview::KINDS {
            keys.push(label);
            keys.push(hint);
        }
        for def in crate::keymap::actions() {
            keys.push(def.label);
            keys.push(def.group);
        }
        keys.extend(crate::keymap::GROUPS);
        keys.extend(crate::settings::ACCENTS.iter().map(|(name, _)| *name));
        keys.extend(crate::themes::ROLES.iter().map(|(_, name)| *name));
        keys.extend(crate::themes::PRESETS.iter().map(|p| p.name));
        keys.extend(crate::pane::COLUMNS);
        keys.extend(["Б", "КБ", "МБ", "ГБ", "ТБ"]);
        // Category labels are translated inside `label()`: compare with Russian.
        let cat: Vec<&str> = crate::fs::Category::ALL.iter().map(|c| c.label()).collect();
        keys.extend(cat);
        let missing: Vec<&&str> =
            keys.iter().filter(|k| k.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c)) && !en.contains_key(**k)).collect();
        assert!(missing.is_empty(), "no English for: {missing:?}");
    }
}
