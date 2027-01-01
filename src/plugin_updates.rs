//! Updates of plugins (`folderfox_services::plugin_updates`) in the background
//! of the window.

use std::time::Duration;

use gpui_kit::{App, AppContext as _};

pub use folderfox_services::plugin_updates::*;

/// Looks for new versions once a day and installs them when the plugin is
/// idle, if the settings say so.
pub fn start_background(cx: &mut App) {
    if !published_target() {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(60)).await;
        loop {
            let g = cx.update(|cx| crate::settings::General::get(cx));
            if g.plugins.on && g.plugins.auto_update && !crate::plugins::list().is_empty() {
                let (mirror, lang) = (g.update_mirror.clone(), g.language.clone());
                let updated = cx
                    .background_spawn(async move {
                        check_daily(&mirror);
                        update_idle(&mirror, &lang)
                    })
                    .await;
                if !updated.is_empty() {
                    cx.update(|cx| {
                        tell(crate::i18n::trf("Плагин обновлён: {}", &[&updated.join(", ")]), cx);
                        cx.refresh_windows();
                    });
                }
            }
            // A plugin busy now is updated when it is done.
            cx.background_executor().timer(Duration::from_secs(1800)).await;
        }
    })
    .detach();
}

/// In the window in front, if any: an update is not worth more.
fn tell(text: String, cx: &mut App) {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::notification::Notification;
    if let Some(handle) = crate::workspace::latest_window(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            if window.is_window_active() {
                window.push_notification(Notification::success(text), cx);
            }
        });
    }
}
