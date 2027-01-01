//! Opening files from a window: `ops::open_batch` plus the notifications.

use std::path::PathBuf;

use gpui_kit::{App, Window};

use crate::ops::{open_batch, open_failures_message_with_count};

/// Opens `path` off the window's thread and tells the user if it fails; the
/// file joins the recent files only once its program has started.
pub fn open_reporting(path: PathBuf, window: &mut Window, cx: &mut App) {
    open_all_reporting(vec![path], window, cx);
}

/// Opens files off the window thread (see `ops::open_batch`) and shows the
/// failures as they come, coalesced into one notification per burst.
pub fn open_all_reporting(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    use futures::StreamExt as _;
    use gpui_kit::component::WindowExt as _;
    let total = paths.len();
    let bg = cx.background_executor().clone();
    let (err_tx, mut err_rx) = futures::channel::mpsc::unbounded::<Vec<(String, String)>>();
    bg.spawn({
        let bg = bg.clone();
        async move {
            open_batch(
                paths,
                move |d| bg.timer(d),
                |msgs| {
                    let _ = err_tx.unbounded_send(msgs);
                },
            )
            .await;
        }
    })
    .detach();
    window
        .spawn(cx, async move |cx| {
            let mut failed_so_far = 0usize;
            while let Some(failed) = err_rx.next().await {
                failed_so_far += failed.len();
                if let Some(msg) = open_failures_message_with_count(&failed, failed_so_far, total) {
                    let _ = cx.update(|window, cx| window.push_notification(msg, cx));
                }
            }
        })
        .detach();
}
