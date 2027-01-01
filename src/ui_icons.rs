//! UI icon overrides. GPUI caches monochrome SVG masks by asset path.
use gpui_kit::{App, AppContext as _, Global, SharedString};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{LazyLock, RwLock};

const PREFIX: &str = "folderfox-ui/";
const MAX_BYTES: u64 = 16 * 1024;
/// `Selection::name` of the bundled Fluent set; no folder can be called this.
const FLUENT: &str = "\0fluent";
type Assets = HashMap<String, Vec<u8>>;
static ASSETS: LazyLock<RwLock<Assets>> = LazyLock::new(Default::default);

#[derive(Default)]
struct Selection {
    name: String,
    revision: u64,
    count: usize,
}
impl Global for Selection {}

pub fn count(cx: &App) -> usize {
    cx.try_global::<Selection>().map_or(0, |s| s.count)
}

pub fn asset(path: &str) -> Option<Vec<u8>> {
    path.starts_with(PREFIX)
        .then(|| {
            ASSETS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(path)
                .cloned()
        })
        .flatten()
}

fn selected(files: &str, ui: &str) -> Option<String> {
    let name = if ui.is_empty() { files } else { ui };
    match crate::icon_theme::parse_setting(name) {
        crate::icon_theme::Mode::Folder(name)
            if !matches!(name.as_str(), "." | "..") && !name.contains(['/', '\\', ':']) =>
        {
            Some(name)
        }
        _ => None,
    }
}

// Permit only simple vector geometry. Never forward embedded images, CSS,
// references, filters, scripts or compressed content to GPUI's SVG parser.
fn valid_mask(bytes: &[u8]) -> bool {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut depth = 0;
    for _ in 0..512 {
        match reader.read_event() {
            Ok(event @ (Event::Start(_) | Event::Empty(_))) => {
                let empty = matches!(event, Event::Empty(_));
                let (Event::Start(tag) | Event::Empty(tag)) = event else {
                    unreachable!()
                };
                if !matches!(
                    tag.name().as_ref(),
                    "svg"
                        | "g"
                        | "path"
                        | "rect"
                        | "circle"
                        | "ellipse"
                        | "line"
                        | "polyline"
                        | "polygon"
                ) || depth > 12
                {
                    return false;
                }
                for attr in tag.attributes() {
                    let Ok(attr) = attr else { return false };
                    if !matches!(
                        attr.key.as_ref(),
                        "xmlns"
                            | "viewBox"
                            | "width"
                            | "height"
                            | "x"
                            | "y"
                            | "x1"
                            | "x2"
                            | "y1"
                            | "y2"
                            | "rx"
                            | "ry"
                            | "cx"
                            | "cy"
                            | "r"
                            | "d"
                            | "points"
                            | "transform"
                            | "opacity"
                            | "fill"
                            | "fill-opacity"
                            | "fill-rule"
                            | "stroke"
                            | "stroke-width"
                            | "stroke-opacity"
                            | "stroke-linecap"
                            | "stroke-linejoin"
                    ) {
                        return false;
                    }
                }
                if !empty {
                    depth += 1;
                }
            }
            Ok(Event::End(_)) => depth -= 1,
            Ok(Event::Text(t)) if t.as_ref().trim().is_empty() => {}
            Ok(Event::Comment(_) | Event::Decl(_)) => {}
            Ok(Event::Eof) => {
                let Ok(tree) = crate::viewers::svg::parse(bytes) else {
                    return false;
                };
                let size = tree.size();
                if !(1.0..=512.0).contains(&size.width()) || !(1.0..=512.0).contains(&size.height())
                {
                    return false;
                }
                let mut pix = resvg::tiny_skia::Pixmap::new(24, 24).unwrap();
                let scale = 24.0 / size.width().max(size.height());
                resvg::render(
                    &tree,
                    resvg::tiny_skia::Transform::from_scale(scale, scale),
                    &mut pix.as_mut(),
                );
                return pix.pixels().iter().any(|p| p.alpha() > 32);
            }
            _ => return false,
        }
    }
    false
}

fn read_pack(dir: &Path) -> Assets {
    let mut out = Assets::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten().take(4096) {
        if out.len() >= 512 {
            break;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(stem) = name
            .strip_prefix("ui-")
            .and_then(|n| n.strip_suffix(".svg"))
        else {
            continue;
        };
        if stem.is_empty()
            || stem.len() > 80
            || !stem
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || !entry.file_type().is_ok_and(|t| t.is_file())
        {
            continue;
        }
        let Ok(file) = std::fs::File::open(entry.path()) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_ok()
            && bytes.len() <= MAX_BYTES as usize
            && valid_mask(&bytes)
        {
            out.insert(format!("icons/{stem}.svg"), bytes);
        }
    }
    out
}

fn publish(masks: Assets, cx: &mut App) {
    let mut paths = HashMap::new();
    let mut assets = Assets::new();
    for (name, bytes) in masks {
        let path = format!("{PREFIX}{}.svg", crate::catalog_http::sha256_hex(&bytes));
        paths.insert(name, SharedString::from(path.clone()));
        assets.insert(path, bytes);
    }
    *ASSETS.write().unwrap_or_else(|e| e.into_inner()) = assets;
    cx.global_mut::<Selection>().count = paths.len();
    gpui_kit::component::set_icon_resolver(cx, move |path, _| paths.get(path).cloned());
    cx.refresh_windows();
}

/// A WinUI preset brings Fluent icons unless an icon set was chosen: a pack,
/// or "Built-in" for the interface or (with the interface following) the files.
fn wanted(files: &str, ui: &str, fluent: bool) -> String {
    let builtin = ui == "builtin" || (ui.is_empty() && files == "builtin");
    selected(files, ui).unwrap_or_else(|| if fluent && !builtin { FLUENT.into() } else { String::new() })
}

fn fluent_masks() -> Assets {
    crate::fluent_icons::ICONS.iter().map(|&(name, bytes)| (name.to_string(), bytes.to_vec())).collect()
}

pub fn apply(files: &str, ui: &str, force: bool, cx: &mut App) {
    let name = wanted(files, ui, crate::ui::fluent());
    if !force && cx.try_global::<Selection>().is_some_and(|s| s.name == name) {
        return;
    }
    let revision = cx
        .try_global::<Selection>()
        .map_or(1, |s| s.revision.wrapping_add(1));
    cx.set_global(Selection {
        name: name.clone(),
        revision,
        count: 0,
    });
    if name.is_empty() {
        publish(Assets::new(), cx);
        return;
    }
    if name == FLUENT {
        publish(fluent_masks(), cx);
        return;
    }
    cx.spawn(async move |cx| {
        let masks = cx
            .background_spawn(async move {
                crate::icon_theme::icons_dir()
                    .map(|base| read_pack(&base.join(name).join("icons")))
                    .unwrap_or_default()
            })
            .await;
        cx.update(|cx| {
            if cx.global::<Selection>().revision == revision {
                publish(masks, cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[gpui_kit::test]
    fn resolver_swaps_masks_and_falls_back(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AssetSource as _;
        use gpui_kit::component::resolve_icon_path;
        cx.update(|cx| {
            cx.set_global(Selection::default());
            let mut last = String::new();
            for radius in [4, 9] {
                let bytes = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="{radius}"/></svg>"#).into_bytes();
                publish(HashMap::from([("icons/search.svg".into(), bytes.clone())]), cx);
                let path = resolve_icon_path("icons/search.svg".into(), cx);
                assert_ne!(path.as_ref(), last.as_str());
                assert_eq!(crate::FolderFoxAssets.load(&path).unwrap().unwrap().as_ref(), bytes);
                assert_eq!(resolve_icon_path("icons/copy.svg".into(), cx), "icons/copy.svg");
                last = path.to_string();
            }
            apply("a", "builtin", true, cx);
            assert_eq!(resolve_icon_path("icons/search.svg".into(), cx), "icons/search.svg");
            assert!(crate::FolderFoxAssets.load("stock/icons/file.svg").unwrap().is_some());
        });
    }

    #[test]
    fn fluent_set_only_where_nothing_else_was_chosen() {
        assert_eq!(wanted("", "", true), FLUENT);
        assert_eq!(wanted("system", "", true), FLUENT);
        assert_eq!(wanted("", "", false), "");
        assert_eq!(wanted("builtin", "", true), "");
        assert_eq!(wanted("", "builtin", true), "");
        assert_eq!(wanted("a", "", true), "a");
        assert_eq!(wanted("", "b", true), "b");
    }

    #[test]
    fn bundled_fluent_icons_are_valid_masks() {
        let mut seen = std::collections::HashSet::new();
        for (name, bytes) in crate::fluent_icons::ICONS {
            assert!(seen.insert(name), "{name} twice");
            assert!(valid_mask(bytes), "{name}");
        }
    }

    #[test]
    fn linked_independent_and_builtin() {
        assert_eq!(selected("a", "").as_deref(), Some("a"));
        assert_eq!(selected("a", "b").as_deref(), Some("b"));
        assert_eq!(selected("a", "builtin"), None);
        for input in ["theme:Papirus", "../x", "..", "C:\\bad", "/tmp"] {
            assert_eq!(selected(input, ""), None);
        }
    }

    #[test]
    fn partial_pack_ignores_invalid_masks_and_file_icons() {
        let dir = tempfile::tempdir().unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/></svg>"#;
        for name in ["ui-copy.svg", "folder.svg"] {
            std::fs::write(dir.path().join(name), svg).unwrap();
        }
        for (name, body) in [
            ("bad", "broken"),
            ("empty", "<svg/>"),
            ("image", "<svg><image/></svg>"),
        ] {
            std::fs::write(dir.path().join(format!("ui-{name}.svg")), body).unwrap();
        }
        let masks = read_pack(dir.path());
        assert_eq!(masks.len(), 1);
        assert!(masks.contains_key("icons/copy.svg"));
    }
}
