//! The updater (`folderfox_services::updater`) in the running program: the daily
//! check, the redraws while it goes on and the restart.

use std::time::Duration;

use gpui_kit::{App, AppContext as _};

pub use folderfox_services::updater::*;

/// Looks for an update once a day, 30 s after the start at the earliest.
pub fn start_background(cx: &mut App) {
    let mut daily = Daily::start();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(30)).await;
        loop {
            if cx.update(|cx| crate::settings::General::get(cx).auto_update) && daily.due() {
                cx.update(|cx| check(false, cx));
            }
            // The program can stay in the tray for weeks.
            cx.background_executor().timer(Duration::from_secs(3600)).await;
        }
    })
    .detach();
}

/// Checks in the background; the windows are redrawn as it goes on.
pub fn check(force: bool, cx: &mut App) {
    let Some(turn) = Turn::take() else { return };
    let mirror = crate::settings::General::get(cx).update_mirror;
    let work = cx.background_spawn(async move {
        let _turn = turn;
        check_and_stage(&mirror, force)
    });
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        while progress().is_some() {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        publish(&work.await, force);
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// Ends the program and starts the new version.
pub fn restart(cx: &mut App) -> Result<(), String> {
    restart_guard(crate::has_active_jobs())?;
    crate::settings_file::restart(cx)
}
