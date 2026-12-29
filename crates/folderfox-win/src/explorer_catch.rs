//! Optional interceptor for File Explorer (`CabinetWClass`) windows launched
//! directly via `explorer.exe /select,<file>` by download managers (IDM, etc.).
//!
//! Uses an out-of-context hook for window show and destroy events (no DLL
//! injection), queries `IShellWindows` for the window's folder and selection,
//! closes the Explorer window, and notifies FolderFox to open the same location.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Shell::{
    IFolderView2, IPersistFolder2, IShellBrowser, IShellItem, IShellWindows, IWebBrowserApp,
    SHGetNameFromIDList, SIGDN_FILESYSPATH, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW, GA_ROOT, GetAncestor, GetClassNameW, GetMessageW,
    KillTimer, MSG, OBJID_WINDOW, PostMessageW, SetTimer, TranslateMessage, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WM_TIMER,
};
use windows::core::{GUID, Interface as _};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaughtExplorer {
    pub folder: PathBuf,
    pub selected: Option<PathBuf>,
}

type CatchHandler = Box<dyn Fn(CaughtExplorer) + Send>;

static ON: AtomicBool = AtomicBool::new(false);
static RESET: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static QUIET_UNTIL: AtomicU64 = AtomicU64::new(0);
static HANDLER: Mutex<Option<CatchHandler>> = Mutex::new(None);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn set_enabled(on: bool, on_caught: impl Fn(CaughtExplorer) + Send + 'static) {
    if !on {
        ON.store(false, Ordering::Release);
        RESET.store(true, Ordering::Release);
        return;
    }
    if let Ok(mut h) = HANDLER.lock() {
        *h = Some(Box::new(on_caught));
    }
    ON.store(true, Ordering::Release);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("folderfox-explorer-catch".into())
        .spawn(run_loop);
}

thread_local! {
    // None marks a quiet or already processed window until its destruction.
    static WINDOWS: std::cell::RefCell<HashMap<isize, Option<Instant>>> = std::cell::RefCell::default();
}

fn reset_if_disabled() {
    // The setting can change on a different thread, even twice between ticks.
    if RESET.swap(false, Ordering::Acquire) {
        WINDOWS.with_borrow_mut(HashMap::clear);
    }
}

unsafe extern "system" fn on_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    let key = hwnd.0 as isize;
    if event == EVENT_OBJECT_DESTROY {
        // Class and ancestor queries can already fail for a destroyed HWND.
        WINDOWS.with_borrow_mut(|windows| windows.remove(&key));
        return;
    }
    if !ON.load(Ordering::Acquire) || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd || class_name(hwnd) != "CabinetWClass" {
        return;
    }
    remember_window(key, now_ms() < QUIET_UNTIL.load(Ordering::Relaxed));
}

fn remember_window(key: isize, quiet: bool) {
    reset_if_disabled();
    WINDOWS.with_borrow_mut(|windows| {
        windows.entry(key).or_insert_with(|| (!quiet).then(Instant::now));
    });
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn run_loop() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hook = SetWinEventHook(
            EVENT_OBJECT_DESTROY,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if hook.is_invalid() {
            return;
        }
        let timer = SetTimer(None, 0, 200, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER {
                poll_waiting();
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(None, timer);
    }
}

fn poll_waiting() {
    reset_if_disabled();
    let due: Vec<(isize, Instant)> = WINDOWS.with_borrow(|windows| {
        windows.iter()
            .filter_map(|(&key, &first)| Some((key, first?)))
            .filter(|(_, t)| t.elapsed() >= Duration::from_millis(550))
            .collect()
    });
    for (key, first) in due {
        if !ON.load(Ordering::Acquire) {
            return;
        }
        let caught = read_explorer_place(key);
        if caught.is_none() && first.elapsed() < Duration::from_secs(4) {
            continue;
        }
        // COM may pump events while resolving the folder, including HWND reuse.
        reset_if_disabled();
        if ON.load(Ordering::Acquire) && finish_pending(key, first) && let Some(caught) = caught {
            let _ = unsafe { PostMessageW(Some(HWND(key as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            if let Ok(h) = HANDLER.lock()
                && let Some(f) = h.as_ref()
            {
                f(caught);
            }
        }
    }
}

fn finish_pending(key: isize, first: Instant) -> bool {
    WINDOWS.with_borrow_mut(|windows| {
        let Some(slot) = windows.get_mut(&key) else { return false };
        slot.take_if(|t| *t == first).is_some()
    })
}

#[test]
fn destroy_and_disable_forget_quiet_and_pending_windows_before_handle_reuse() {
    let key = 123isize;
    for quiet in [true, false] {
        remember_window(key, quiet);
        let pending = WINDOWS.with_borrow(|windows| windows[&key]);
        assert_eq!(pending.is_none(), quiet);
        remember_window(key, !quiet);
        assert_eq!(WINDOWS.with_borrow(|windows| windows[&key]), pending);
        unsafe {
            on_event(
                HWINEVENTHOOK::default(), EVENT_OBJECT_DESTROY, HWND(key as *mut _),
                OBJID_WINDOW.0, 0, 0, 0,
            );
        }
        let first = pending.unwrap_or_else(Instant::now);
        let next = first + Duration::from_secs(1);
        WINDOWS.with_borrow_mut(|windows| assert_eq!(windows.insert(key, Some(next)), None));
        assert!(!finish_pending(key, first));
        assert!(finish_pending(key, next));
        assert!(!finish_pending(key, next));
        WINDOWS.with_borrow_mut(HashMap::clear);
    }
    // Disable and re-enable before the next timer tick.
    remember_window(10, true);
    remember_window(20, false);
    RESET.store(true, Ordering::Release);
    remember_window(10, false);
    WINDOWS.with_borrow(|windows| {
        assert_eq!(windows.len(), 1);
        assert!(windows[&10].is_some());
    });
    WINDOWS.with_borrow_mut(HashMap::clear);
}

fn read_explorer_place(target_hwnd: isize) -> Option<CaughtExplorer> {
    const SID_STOPLEVELBROWSER: GUID = GUID::from_u128(0x4c96be40_915c_11cf_99d3_00aa004ae837);
    unsafe {
        let list: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let count = list.Count().ok()?;
        for i in 0..count {
            let v = VARIANT::from(i);
            let Ok(disp) = list.Item(&v) else { continue };
            let Ok(wb) = disp.cast::<IWebBrowserApp>() else { continue };
            let Ok(hwnd) = wb.HWND() else { continue };
            if hwnd.0 != target_hwnd {
                continue;
            }
            let Ok(sp) = wb.cast::<IServiceProvider>() else { continue };
            let Ok(browser) = sp.QueryService::<IShellBrowser>(&SID_STOPLEVELBROWSER) else { continue };
            let Ok(view) = browser.QueryActiveShellView() else { continue };
            let Ok(fv) = view.cast::<IFolderView2>() else { continue };
            let Ok(pf) = fv.GetFolder::<IPersistFolder2>() else { continue };
            let Ok(pidl) = pf.GetCurFolder() else { continue };
            let folder = SHGetNameFromIDList(pidl, SIGDN_FILESYSPATH).ok().and_then(|pw| {
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const _));
                s.map(PathBuf::from)
            });
            CoTaskMemFree(Some(pidl as *const _));
            let folder = folder.filter(|p| p.is_dir())?;
            let selected = fv
                .GetFocusedItem()
                .ok()
                .and_then(|idx| fv.GetItem::<IShellItem>(idx).ok())
                .and_then(|item| {
                    let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                    let s = pw.to_string().ok();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s.map(PathBuf::from)
                });
            return Some(CaughtExplorer { folder, selected });
        }
    }
    None
}
