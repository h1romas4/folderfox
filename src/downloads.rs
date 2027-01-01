//! Shows the messages about the downloads of the plugins
//! (`folderfox_services::downloads`).
//!
//! A download often comes from a browser, with FolderFox behind it or only in
//! the tray: then the message is one of the system.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::channel::mpsc;
use futures::{FutureExt as _, StreamExt as _};
use gpui_kit::{App, AppContext as _};

pub use folderfox_services::downloads::*;

/// Messages that come this close together are told as one.
const GATHER: Duration = Duration::from_millis(900);

/// Shows the messages from now on; `open` shows a folder. Called once.
pub fn serve(cx: &mut App, open: fn(&Path, &mut App)) {
    let mut rx = notes();
    crate::download_list::load();
    crate::download_list::switch(crate::settings::General::get(cx).ui.record_downloads);
    cx.on_app_quit(|_| async { crate::download_list::save() }).detach();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            cx.background_spawn(async { crate::download_list::save() }).await;
        }
    })
    .detach();
    let mut clicks = system::start(cx);
    cx.spawn(async move |cx| {
        while let Some(dir) = clicks.next().await {
            cx.update(|cx| {
                open(&dir, cx);
                cx.activate(true);
            });
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(first) = rx.next().await {
            cx.background_executor().timer(GATHER).await;
            let mut notes = vec![first];
            while let Some(Some(note)) = rx.next().now_or_never() {
                notes.push(note);
            }
            cx.update(|cx| {
                if !crate::settings::General::get(cx).ui.download_notes {
                    return;
                }
                for m in messages(&notes) {
                    if !in_window(&m, open, cx) {
                        system::show(&m.title, &m.body, &m.dest, cx);
                    }
                }
            });
        }
    })
    .detach();
}

/// In the window the user looks at; false when there is none.
fn in_window(m: &Message, open: fn(&Path, &mut App), cx: &mut App) -> bool {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::notification::Notification;
    let Some(handle) = crate::workspace::latest_window(cx) else { return false };
    let dest = m.dest.clone();
    let (title, body, failed) = (m.title.clone(), m.body.clone(), m.failed);
    handle
        .update(cx, |_, window, cx| {
            if !window.is_window_active() {
                return false;
            }
            let note = if failed { Notification::error(body) } else { Notification::success(body) };
            window.push_notification(note.title(title).on_click(move |_, _, cx| open(&dest, cx)), cx);
            true
        })
        .unwrap_or(false)
}

/// Messages of the system. A click on one sends its folder.
#[cfg(windows)]
mod system {
    use super::*;

    pub fn start(_: &mut App) -> mpsc::UnboundedReceiver<PathBuf> {
        let (tx, rx) = mpsc::unbounded();
        folderfox_win::toast::on_click(move |dir| {
            let _ = tx.unbounded_send(PathBuf::from(dir));
        });
        rx
    }

    pub fn show(title: &str, body: &str, dest: &Path, _: &mut App) {
        folderfox_win::toast::show(title, body, dest.as_os_str());
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;
    use gpui_kit::SystemNotification;

    const TAG: &str = "download:";

    pub fn start(cx: &mut App) -> mpsc::UnboundedReceiver<PathBuf> {
        let (tx, rx) = mpsc::unbounded();
        cx.set_app_identity("folderfox", "FolderFox");
        cx.on_system_notification_response(move |answer, _| {
            if let Some((_, dir)) = answer.tag.strip_prefix(TAG).and_then(|t| t.split_once('|')) {
                let _ = tx.unbounded_send(PathBuf::from(dir));
            }
        });
        rx
    }

    pub fn show(title: &str, body: &str, dest: &Path, cx: &mut App) {
        cx.show_system_notification(SystemNotification {
            // The title too: a message replaces the one with the same tag.
            tag: format!("{TAG}{}|{}", title.replace('|', " "), dest.display()).into(),
            title: title.to_string().into(),
            body: body.to_string().into(),
            actions: Vec::new(),
        });
    }
}
