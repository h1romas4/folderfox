use super::FileOp;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::Foundation::GlobalFree;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::{
    DROPFILES, DragQueryFileW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING,
    HDROP, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Paths joined by NUL and terminated by a double NUL, as the shell expects.
fn multi_wide(paths: &[PathBuf]) -> Vec<u16> {
    let mut out = Vec::new();
    for p in paths {
        out.extend(p.as_os_str().encode_wide());
        out.push(0);
    }
    out.push(0);
    out
}

/// "name (копия).ext", "name (копия 2).ext"... next to `path`.
pub fn unique_name(path: &Path) -> PathBuf {
    super::unique_sibling(path)
}

fn shell_item(path: &Path) -> Result<windows::Win32::UI::Shell::IShellItem, String> {
    use windows::Win32::UI::Shell::SHCreateItemFromIDList;
    let _com = crate::winutil::ComGuard::sta();
    let raw = crate::fs::shell_pidl(path).map_err(|e| e.to_string())?;
    let pidl = unsafe { crate::winutil::OwnedPidl::from_raw(raw) }.ok_or_else(|| "null pidl".to_string())?;
    unsafe { SHCreateItemFromIDList(pidl.as_const()) }.map_err(|e| e.message())
}

const HRESULT_ERROR_CANCELLED: u32 = 0x8007_04C7;
const HRESULT_E_ABORT: u32 = 0x8000_4004;

/// Checks whether an MTP destination item is read-only before starting `IFileOperation`.
fn check_mtp_writable(item: &windows::Win32::UI::Shell::IShellItem) -> Result<(), String> {
    use windows::Win32::System::SystemServices::{SFGAO_FLAGS, SFGAO_READONLY};
    if let Ok(attrs) = unsafe { item.GetAttributes(SFGAO_READONLY) }
        && (attrs & SFGAO_READONLY) != SFGAO_FLAGS(0)
    {
        return Err(tr("Устройство доступно только для чтения").into());
    }
    Ok(())
}

/// Walks up `dest`'s shell parent chain until a storage root reports `PKEY_FreeSpace`.
fn query_mtp_free_space(dest: &windows::Win32::UI::Shell::IShellItem) -> Option<u64> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_FreeSpace;
    use windows::Win32::UI::Shell::{IShellItem2, SICHINT_CANONICAL};
    use windows::core::Interface as _;
    let mut cur = dest.clone();
    for _ in 0..32 {
        if let Ok(item2) = cur.cast::<IShellItem2>()
            && let Ok(free) = unsafe { item2.GetUInt64(&PKEY_FreeSpace) }
        {
            return Some(free);
        }
        let Ok(parent) = (unsafe { cur.GetParent() }) else {
            break;
        };
        if unsafe { cur.Compare(&parent, SICHINT_CANONICAL.0 as u32) } == Ok(0) {
            break;
        }
        cur = parent;
    }
    None
}

fn shell_item_display_name(item: &windows::Win32::UI::Shell::IShellItem) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY;
    unsafe {
        let pwstr = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s
    }
}

/// Checks whether `name` already exists inside `folder`.
/// Returns `Some(true)` if found, `Some(false)` only when confirmed absent,
/// and `None` if the shell folder does not support probing.
fn shell_child_exists(folder: &windows::Win32::UI::Shell::IShellItem, name: &str) -> Option<bool> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{BHID_SFObject, IShellFolder};
    let sf: IShellFolder = unsafe { folder.BindToHandler(None, &BHID_SFObject) }.ok()?;
    let wname: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut pidl = std::ptr::null_mut();
    match unsafe {
        sf.ParseDisplayName(
            HWND::default(),
            None,
            PCWSTR(wname.as_ptr()),
            None,
            &mut pidl,
            std::ptr::null_mut(),
        )
    } {
        Ok(()) => {
            if !pidl.is_null() {
                unsafe { CoTaskMemFree(Some(pidl as *const _)) };
            }
            Some(true)
        }
        Err(e) if matches!(e.code().0 as u32, 0x8007_0002 | 0x8007_0003) => Some(false),
        Err(_) => None,
    }
}

fn resolve_shell_child(
    folder: &windows::Win32::UI::Shell::IShellItem,
    name: &str,
) -> Option<windows::Win32::UI::Shell::IShellItem> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{BHID_SFObject, IShellFolder, IShellItem, SHCreateItemWithParent};
    let sf: IShellFolder = unsafe { folder.BindToHandler(None, &BHID_SFObject) }.ok()?;
    let wname: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut pidl = std::ptr::null_mut();
    unsafe {
        sf.ParseDisplayName(
            HWND::default(),
            None,
            PCWSTR(wname.as_ptr()),
            None,
            &mut pidl,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    if pidl.is_null() {
        return None;
    }
    let item: Option<IShellItem> = unsafe { SHCreateItemWithParent(None, &sf, pidl as *const _) }.ok();
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };
    item
}

#[derive(Clone)]
struct PartialTarget {
    item: Option<windows_core::AgileReference<windows::Win32::UI::Shell::IShellItem>>,
    dest_folder: Option<windows_core::AgileReference<windows::Win32::UI::Shell::IShellItem>>,
    name: Option<String>,
}

impl PartialTarget {
    fn resolve(self) -> Option<windows::Win32::UI::Shell::IShellItem> {
        if let Some(item) = self.item
            && let Ok(resolved) = item.resolve()
        {
            return Some(resolved);
        }
        let folder = self.dest_folder?.resolve().ok()?;
        let name = self.name?;
        resolve_shell_child(&folder, &name)
    }
}

/// Best-effort silent deletion of newly created partial MTP items left behind after abort/cancel.
fn cleanup_partial_shell_items(targets: Vec<PartialTarget>) {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        FILEOPERATION_FLAGS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FileOperation, IFileOperation,
    };
    let items: Vec<_> = targets.into_iter().filter_map(PartialTarget::resolve).collect();
    if items.is_empty() {
        return;
    }
    unsafe {
        let Ok(op): windows::core::Result<IFileOperation> =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
        else {
            return;
        };
        let _ = op.SetOperationFlags(FILEOPERATION_FLAGS(
            FOF_SILENT.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0,
        ));
        for item in &items {
            let _ = op.DeleteItem(item, None);
        }
        let _ = op.PerformOperations();
    }
}

#[windows_core::implement(windows::Win32::UI::Shell::IFileOperationProgressSink)]
struct ShellProgressSink {
    job: std::sync::Arc<super::Job>,
    known_total_bytes: u64,
    tracker: std::sync::Mutex<super::MtpPartialTracker<PartialTarget>>,
}

impl ShellProgressSink {
    fn check_cancel(&self) -> windows_core::Result<()> {
        if self.job.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        Ok(())
    }

    fn on_pre_transfer(
        &self,
        dwflags: u32,
        psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        psznewname: &PCWSTR,
    ) -> windows_core::Result<()> {
        use windows::Win32::UI::Shell::TSF_OVERWRITE_EXIST;
        self.check_cancel()?;
        let explicit_name = if !psznewname.is_null() {
            unsafe { psznewname.to_string().ok() }.filter(|s| !s.is_empty())
        } else {
            None
        };
        let item_name = psiitem.as_ref().and_then(shell_item_display_name);
        let target_name = explicit_name.or(item_name);
        if let Some(ref name) = target_name {
            *self.job.current.lock().unwrap_or_else(|e| e.into_inner()) = name.clone();
        }
        let overwrite_flag = (dwflags & TSF_OVERWRITE_EXIST.0 as u32) != 0;
        let existed_before = if overwrite_flag {
            true
        } else if let (Some(folder), Some(name)) = (psidestinationfolder.as_ref(), target_name.as_deref()) {
            // Only treat as new when confirmed absent; unknown defaults to true (never delete pre-existing).
            shell_child_exists(folder, name).unwrap_or(true)
        } else {
            true
        };
        let target = PartialTarget {
            item: None,
            dest_folder: psidestinationfolder
                .as_ref()
                .and_then(|f| windows_core::AgileReference::new(f).ok()),
            name: target_name,
        };
        self.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_pre_item(target, existed_before);
        Ok(())
    }

    fn on_post_transfer(
        &self,
        hr: windows_core::HRESULT,
        psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        let ok = hr.is_ok();
        if ok {
            self.job.done_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let created = psinewlycreated
            .as_ref()
            .and_then(|item| windows_core::AgileReference::new(item).ok())
            .map(|item| PartialTarget { item: Some(item), dest_folder: None, name: None });
        self.tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_post_item(ok, created);
        Ok(())
    }
}

impl windows::Win32::UI::Shell::IFileOperationProgressSink_Impl for ShellProgressSink_Impl {
    fn StartOperations(&self) -> windows_core::Result<()> {
        self.check_cancel()
    }

    fn FinishOperations(&self, _hrresult: windows_core::HRESULT) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &PCWSTR,
        _hrrename: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        dwflags: u32,
        psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        psznewname: &PCWSTR,
    ) -> windows_core::Result<()> {
        self.on_pre_transfer(dwflags, psiitem, psidestinationfolder, psznewname)
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &PCWSTR,
        hrmove: windows_core::HRESULT,
        psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        self.on_post_transfer(hrmove, psinewlycreated)
    }

    fn PreCopyItem(
        &self,
        dwflags: u32,
        psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        psznewname: &PCWSTR,
    ) -> windows_core::Result<()> {
        self.on_pre_transfer(dwflags, psiitem, psidestinationfolder, psznewname)
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: windows_core::HRESULT,
        psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        self.on_post_transfer(hrcopy, psinewlycreated)
    }

    fn PreDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _hrdelete: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: windows_core::HRESULT,
        _psinewitem: windows_core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> windows_core::Result<()> {
        self.check_cancel()?;
        if let Some((done, total)) =
            super::map_shell_progress(self.known_total_bytes, iworktotal, iworksofar)
        {
            self.job.total_bytes.store(total, std::sync::atomic::Ordering::Relaxed);
            self.job.done_bytes.store(done, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

/// Runs `f` on a new IFileOperation and performs it: the shell shows its
/// own progress and conflict dialogs.
fn with_file_operation_flags(
    flags: u32,
    f: impl FnOnce(&windows::Win32::UI::Shell::IFileOperation) -> windows::core::Result<()>,
) -> Result<(), String> {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{FileOperation, IFileOperation};
    unsafe {
        let _com = crate::winutil::ComGuard::sta();
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| e.message())?;
        // Without its flags (undo, recycle) the operation is another
        // one: a delete instead of a move to the Recycle Bin.
        op.SetOperationFlags(windows::Win32::UI::Shell::FILEOPERATION_FLAGS(
            flags | windows::Win32::UI::Shell::FOFX_SHOWELEVATIONPROMPT.0,
        )).map_err(|e| e.to_string())?;
        f(&op).map_err(|e| e.message())?;
        match op.PerformOperations() {
            // Success may still mean the user stopped some of it.
            Ok(()) if op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) => Err(tr("отменено").into()),
            Ok(()) => Ok(()),
            // Cancelled in the shell's dialog or via progress sink E_ABORT.
            Err(e) if matches!(e.code().0 as u32, HRESULT_ERROR_CANCELLED | HRESULT_E_ABORT) => {
                Err(tr("отменено").into())
            }
            Err(e) => Err(e.message()),
        }
    }
}

fn with_file_operation(
    f: impl FnOnce(&windows::Win32::UI::Shell::IFileOperation) -> windows::core::Result<()>,
) -> Result<(), String> {
    with_file_operation_flags(FOF_ALLOWUNDO.0, f)
}

/// Ask Windows for the access needed by a transfer without creating or
/// modifying anything. Route denials to Shell before starting native work.
pub(super) fn needs_shell_access(job: &super::Job, sources: &[PathBuf], dest: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_DATA,
    };
    let denied = |path: &Path, access: u32| {
        std::fs::OpenOptions::new()
            .access_mode(access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
    };
    if denied(dest, FILE_ADD_FILE.0) {
        return true;
    }
    let mut checked_folder = false;
    for src in sources {
        if !job.proceed() {
            break;
        }
        if !checked_folder && src.is_dir() {
            checked_folder = true;
            if denied(dest, FILE_ADD_SUBDIRECTORY.0) {
                return true;
            }
        }
        let access = FILE_READ_DATA.0 | if job.op == FileOp::Move { DELETE.0 } else { 0 };
        if denied(src, access) {
            return true;
        }
    }
    false
}

/// Runs a shell/MTP copy or move inside FolderFox's Job panel with preflight
/// read-only & free-space checks, live progress, cancellation, and partial cleanup.
pub fn shell_transfer_job(
    job: &std::sync::Arc<super::Job>,
    op: FileOp,
    sources: &[PathBuf],
    dest: &Path,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        FILEOPERATION_FLAGS, FOF_NOCONFIRMMKDIR, FOF_SILENT, FOFX_NOMINIMIZEBOX, FileOperation,
        IFileOperation, IFileOperationProgressSink,
    };
    let _com = crate::winutil::ComGuard::sta();
    let dest_item = shell_item(dest)?;
    let mut known_total_bytes = 0u64;
    let mut known_total_files = 0u64;

    if matches!(crate::location::Location::parse(dest), crate::location::Location::Shell(_)) {
        check_mtp_writable(&dest_item)?;
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
        let (local_bytes, local_files) = super::scan_local_source_totals(sources, &job.cancel);
        if job.cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        if local_bytes > 0 {
            let free = query_mtp_free_space(&dest_item);
            super::check_mtp_space(local_bytes, free)?;
        }
        known_total_bytes = local_bytes;
        known_total_files = local_files;
    }

    if known_total_bytes > 0 {
        job.total_bytes.store(known_total_bytes, Ordering::Relaxed);
    }
    job.total_files.store(
        if known_total_files > 0 { known_total_files } else { sources.len() as u64 },
        Ordering::Relaxed,
    );

    let mut items = Vec::with_capacity(sources.len());
    for p in sources {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(tr("отменено").into());
        }
        items.push(shell_item(p)?);
    }

    let sink_obj = windows_core::ComObject::new(ShellProgressSink {
        job: job.clone(),
        known_total_bytes,
        tracker: std::sync::Mutex::new(super::MtpPartialTracker::default()),
    });
    let sink: IFileOperationProgressSink = sink_obj.to_interface();

    let (result, aborted) = unsafe {
        let fo: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| e.message())?;
        let flags = FOF_ALLOWUNDO.0 | FOF_SILENT.0 | FOF_NOCONFIRMMKDIR.0 | FOFX_NOMINIMIZEBOX.0
            | windows::Win32::UI::Shell::FOFX_SHOWELEVATIONPROMPT.0;
        fo.SetOperationFlags(FILEOPERATION_FLAGS(flags)).map_err(|e| e.message())?;
        let cookie = fo.Advise(&sink).map_err(|e| e.message())?;
        let queue_res = (|| -> windows::core::Result<()> {
            for item in &items {
                match op {
                    FileOp::Copy => fo.CopyItem(item, &dest_item, PCWSTR::null(), None)?,
                    FileOp::Move => fo.MoveItem(item, &dest_item, PCWSTR::null(), None)?,
                    _ => {}
                }
            }
            Ok(())
        })();
        let out = match queue_res {
            Err(e) => (Err(e.message()), false),
            Ok(()) => match fo.PerformOperations() {
                Ok(()) if fo.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) => {
                    (Err(tr("отменено").into()), true)
                }
                Ok(()) => (Ok(()), false),
                Err(e)
                    if job.cancel.load(Ordering::Relaxed)
                        || matches!(e.code().0 as u32, HRESULT_ERROR_CANCELLED | HRESULT_E_ABORT) =>
                {
                    (Err(tr("отменено").into()), true)
                }
                Err(e) => (Err(e.message()), true),
            },
        };
        let _ = fo.Unadvise(cookie);
        out
    };

    let cleanup_targets = sink_obj
        .tracker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish(aborted || job.cancel.load(Ordering::Relaxed));
    if !cleanup_targets.is_empty() {
        cleanup_partial_shell_items(cleanup_targets);
    }

    if result.is_ok() {
        let total = job.total_bytes.load(Ordering::Relaxed);
        if total > 0 {
            job.done_bytes.store(total, Ordering::Relaxed);
        }
    }
    result
}

pub fn shell_op(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
    let _com = crate::winutil::ComGuard::sta();
    let dest_item = dest.map(shell_item).transpose()?;
    if matches!(op, FileOp::Copy | FileOp::Move)
        && let (Some(dest_path), Some(di)) = (dest, dest_item.as_ref())
        && matches!(crate::location::Location::parse(dest_path), crate::location::Location::Shell(_))
    {
        check_mtp_writable(di)?;
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let (local_bytes, _) = super::scan_local_source_totals(sources, &cancel);
        if local_bytes > 0 {
            let free = query_mtp_free_space(di);
            super::check_mtp_space(local_bytes, free)?;
        }
    }
    let items: Vec<_> = sources.iter().map(|p| shell_item(p)).collect::<Result<_, _>>()?;
    with_file_operation(|fo| unsafe {
        for item in &items {
            match (op, &dest_item) {
                (FileOp::Copy, Some(d)) => fo.CopyItem(item, d, PCWSTR::null(), None)?,
                (FileOp::Move, Some(d)) => fo.MoveItem(item, d, PCWSTR::null(), None)?,
                // Phones have no Recycle Bin; the shell asks before deleting.
                (FileOp::Recycle | FileOp::DeletePermanently, _) => fo.DeleteItem(item, None)?,
                _ => {}
            }
        }
        Ok(())
    })
}

pub fn shell_rename(path: &Path, name: &str) -> Result<(), String> {
    let item = shell_item(path)?;
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    with_file_operation(|fo| unsafe { fo.RenameItem(&item, PCWSTR(name.as_ptr()), None) })
}

pub fn shell_new_folder(parent: &Path, name: &str) -> Result<(), String> {
    let _com = crate::winutil::ComGuard::sta();
    let dest = shell_item(parent)?;
    if matches!(crate::location::Location::parse(parent), crate::location::Location::Shell(_)) {
        check_mtp_writable(&dest)?;
    }
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    with_file_operation(|fo| unsafe {
        fo.NewItem(&dest, 0x10, PCWSTR(name.as_ptr()), PCWSTR::null(), None)
    })
}

/// Copies a shell item (a file on a phone) into a temp folder and returns
/// its path there, for opening with the default app. The copy is
/// read-only: what is saved to it does not get back to the phone.
pub fn copy_out(path: &Path) -> Result<PathBuf, String> {
    let base = super::open_temp_dir("shell", &path.to_string_lossy());
    let dir = super::new_copy_dir(&base, std::time::Duration::from_secs(60)).map_err(|e| e.to_string())?;
    let copy = copy_into(path, &dir)?;
    if let Ok(made) = std::fs::metadata(&copy) {
        crate::cloud_vfs::seal_copy(&copy, &made);
    }
    Ok(copy)
}

fn copy_into(path: &Path, dir: &Path) -> Result<PathBuf, String> {
    let raw_name = crate::fs::display_name(path);
    let safe_name = Path::new(&raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .unwrap_or("item")
        .to_string();
    let target = dir.join(&safe_name);
    shell_op(FileOp::Copy, &[path.to_path_buf()], Some(dir))?;
    if target.exists() {
        return Ok(target);
    }
    // Explorer display name can omit extensions on some MTP devices: fall back to the file created inside `dir`.
    if let Ok(mut rd) = std::fs::read_dir(dir)
        && let Some(Ok(first)) = rd.next()
        && first.path().is_file()
    {
        return Ok(first.path());
    }
    Err(tr("файл не скопировался").to_string())
}

/// Opens `path` with its program, never on the window's thread:
/// launching a program can show SmartScreen, UAC or a compatibility
/// prompt, whose modal message loop there ran the app's timers while it
/// was busy and crashed it ("RefCell already borrowed"). Returns at once;
/// an error only goes to the log. Callers that tell the user about a
/// failure use `ops_ui::open_reporting` of the app.
pub fn open(path: &Path) -> Result<(), String> {
    let owned = path.to_path_buf();
    std::thread::Builder::new()
        .name("folderfox-open".into())
        .spawn(move || {
            if let Err(e) = open_wait(&owned) {
                folderfox_core::log::note(format!("open failed: {e}"));
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The shell call itself; blocks until the program starts or fails.
/// Off the window's thread only.
pub fn open_wait(path: &Path) -> Result<(), String> {
    let _com = crate::winutil::ComGuard::sta();
    open_here(path)
}

fn open_here(path: &Path) -> Result<(), String> {
    // A file on a phone has no path to hand to its app: copy it out first.
    let copied;
    let path = if matches!(crate::location::Location::parse(path), crate::location::Location::Shell(_)) {
        copied = copy_out(path)?;
        copied.as_path()
    } else {
        path
    };
    // Launch Windows Photos / Media Player with sibling files so Back/Next works.
    if folderfox_win::neighbours::opens_in_windows_media_app(path)
        && folderfox_win::neighbours::launch_with_neighbours(path, "System.ItemNameDisplay", true).is_ok()
    {
        return Ok(());
    }
    let file = wide(path);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(trf("ShellExecute вернул {}", &[&(result.0 as isize)]))
    }
}

pub fn file_op(op: FileOp, sources: &[PathBuf], dest: Option<&Path>) -> Result<(), String> {
    // Fast parallel permanent delete or instant local-drive Recycle Bin move;
    // fall back to Shell only for locked/UAC/cloud/network/policy items.
    let remaining: Vec<PathBuf>;
    let sources = if op == FileOp::DeletePermanently {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let out = folderfox_win::fastdelete::delete_many(sources, &cancel);
        if out.failed.is_empty() {
            return Ok(());
        }
        remaining = out.failed.into_iter().map(|(p, _)| p).collect();
        &remaining[..]
    } else if op == FileOp::Recycle && super::FAST_RECYCLE.load(std::sync::atomic::Ordering::Relaxed) {
        let out = folderfox_win::fast_recycle::recycle_many(sources);
        if out.fallback.is_empty() {
            return Ok(());
        }
        remaining = out.fallback;
        &remaining[..]
    } else {
        sources
    };
    shell_part(op, sources, dest, 0)
}

/// Delete / trash as a job: the fast paths report progress and can be
/// cancelled; whatever they cannot do goes to the shell (its own dialog).
pub fn delete_job(job: &super::Job, op: FileOp, sources: &[PathBuf]) -> Result<(), String> {
    use std::sync::atomic::Ordering::Relaxed;
    let remaining: Vec<PathBuf>;
    let mut failures = std::collections::HashMap::new();
    let stop = || !job.proceed();
    if op == FileOp::DeletePermanently {
        *job.current.lock().unwrap_or_else(|e| e.into_inner()) = tr("подсчёт…").to_string();
        let out = folderfox_win::fastdelete::delete_many_with(
            sources,
            &stop,
            Some(&job.total_files),
            Some(&job.done_files),
        );
        if job.cancel.load(Relaxed) {
            return Err(tr("отменено").into());
        }
        if out.failed.is_empty() {
            return Ok(());
        }
        remaining = out.failed.into_iter().map(|(path, reason)| {
            failures.entry(path.clone()).or_insert(reason);
            path
        }).collect();
    } else if op == FileOp::Recycle && super::FAST_RECYCLE.load(Relaxed) {
        job.total_files.store(sources.len() as u64, Relaxed);
        let mut fallback = Vec::new();
        for chunk in sources.chunks(64) {
            if stop() {
                return Err(tr("отменено").into());
            }
            *job.current.lock().unwrap_or_else(|e| e.into_inner()) = chunk[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            fallback.extend(folderfox_win::fast_recycle::recycle_many(chunk).fallback);
            job.done_files.fetch_add(chunk.len() as u64, Relaxed);
        }
        if fallback.is_empty() {
            return Ok(());
        }
        remaining = fallback;
    } else {
        remaining = sources.to_vec();
    }
    if !job.proceed() {
        return Err(tr("отменено").into());
    }
    // A bad PIDL must not abort the entire batch. Process children first
    // and never retry a parent recursively over an explicitly skipped item.
    let mut pending = remaining;
    pending.sort_by_cached_key(|p| std::cmp::Reverse(p.components().count()));
    let mut blocked = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    for path in pending {
        if !seen.insert(path.clone()) || blocked.contains(&path) {
            continue;
        }
        loop {
            if !job.proceed() {
                return Err(tr("отменено").into());
            }
            if super::queue::entry_gone(&path) {
                break;
            }
            let result = if super::is_protected_delete_target(&path) {
                Err(tr("Системный каталог защищён").to_string())
            } else {
                // The queue owns retry/skip. Stop on the first failure for
                // this one item, retaining UAC and the recycle warning.
                use windows::Win32::UI::Shell::{FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE};
                let flags = FOF_NOERRORUI.0 | FOF_SILENT.0 | FOFX_EARLYFAILURE.0;
                shell_part(op, std::slice::from_ref(&path), None, flags)
            };
            if super::queue::entry_gone(&path) {
                break;
            }
            let reason = result.err().filter(|s| !s.trim().is_empty())
                .or_else(|| failures.get(&path).filter(|s| !s.trim().is_empty()).cloned())
                .unwrap_or_else(|| tr("Объект остался на диске").into());
            if !job.retry_delete(&path, &reason) {
                blocked.extend(path.ancestors().skip(1).map(Path::to_path_buf));
                break;
            }
        }
    }
    if job.skipped_count.load(Relaxed) > 0 {
        return Err(tr("Не всё удалось удалить: файл занят или нет прав").into());
    }
    Ok(())
}

/// The shell (`IFileOperation`) part of `file_op`.
fn shell_part(op: FileOp, sources: &[PathBuf], dest: Option<&Path>, extra_flags: u32) -> Result<(), String> {
    let _com = crate::winutil::ComGuard::sta();
    let items: Vec<_> = sources.iter().map(|p| shell_item(p)).collect::<Result<_, _>>()?;
    let dest_item = dest.map(shell_item).transpose()?;
    let flags = match op {
        FileOp::Copy | FileOp::Move => FOF_ALLOWUNDO.0,
        // WANTNUKEWARNING: ask when an item can't go to Recycle Bin (network/removable/huge).
        FileOp::Recycle => FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0,
        FileOp::DeletePermanently => FOF_NOCONFIRMATION.0,
    };
    with_file_operation_flags(flags | extra_flags, |fo| unsafe {
        for item in &items {
            match (op, &dest_item) {
                (FileOp::Copy, Some(d)) => fo.CopyItem(item, d, PCWSTR::null(), None)?,
                (FileOp::Move, Some(d)) => fo.MoveItem(item, d, PCWSTR::null(), None)?,
                (FileOp::Recycle | FileOp::DeletePermanently, _) => fo.DeleteItem(item, None)?,
                _ => {}
            }
        }
        Ok(())
    })
}

/// Opens the clipboard for our window. Another app often holds it for a
/// moment, so retry briefly. A NULL owner would make SetClipboardData fail
/// after EmptyClipboard, hence the active window handle.
unsafe fn open_clipboard() -> windows::core::Result<()> {
    let owner = unsafe { GetActiveWindow() };
    let owner = (!owner.is_invalid()).then_some(owner);
    let mut last = Ok(());
    for _ in 0..10 {
        last = unsafe { OpenClipboard(owner) };
        if last.is_ok() {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    last
}

/// Copies `bytes` into a new movable global block and hands it to the
/// clipboard. On failure the block is freed; on success the clipboard owns it.
unsafe fn set_global(format: u32, bytes: &[u8], zeroed_prefix: usize) -> windows::core::Result<()> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, zeroed_prefix + bytes.len())?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(windows::core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.add(zeroed_prefix), bytes.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
            let _ = GlobalFree(Some(mem));
            return Err(e);
        }
        Ok(())
    }
}

pub fn clipboard_set(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    // DROPFILES header followed by the double-NUL wide path list.
    let list = multi_wide(paths);
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    let mut payload = Vec::with_capacity(std::mem::size_of::<DROPFILES>() + list.len() * 2);
    payload.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            &header as *const DROPFILES as *const u8,
            std::mem::size_of::<DROPFILES>(),
        )
    });
    payload.extend(list.iter().flat_map(|c| c.to_le_bytes()));
    let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };

    unsafe {
        open_clipboard().map_err(|e| e.to_string())?;
        let result = (|| -> windows::core::Result<()> {
            EmptyClipboard()?;
            // The drop effect goes first: without it a cut would paste as a copy.
            let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if format != 0 {
                set_global(format, &effect.to_le_bytes(), 0)?;
            }
            set_global(CF_HDROP.0 as u32, &payload, 0)?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result.map_err(|e| e.to_string())
    }
}

pub fn shell_verb(path: &Path, verb: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::{SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    let file = wide(path);
    let verb_w: Vec<u16> = verb.encode_utf16().chain(std::iter::once(0)).collect();
    let dir = path.parent().map(wide);
    unsafe {
        let _com = crate::winutil::ComGuard::sta();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            // Verbs of context menu handlers (pin to Start) need the item's menu.
            fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC,
            lpVerb: PCWSTR(verb_w.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).map_err(|e| e.message().to_string())
    }
}

pub fn resolve_shortcut(path: &Path) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface as _;
    let file = wide(path);
    unsafe {
        let _com = crate::winutil::ComGuard::sta();
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(PCWSTR(file.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (len > 0).then(|| PathBuf::from(OsString::from_wide(&buf[..len])))
    }
}

pub fn clipboard_forget() {}

pub fn clipboard_get() -> Option<(Vec<PathBuf>, bool)> {
    unsafe {
        open_clipboard().ok()?;
        let result = (|| {
            let handle = GetClipboardData(CF_HDROP.0 as u32).ok()?;
            let drop = HDROP(handle.0);
            let count = DragQueryFileW(drop, u32::MAX, None);
            let mut paths = Vec::with_capacity((count as usize).min(100_000));
            for i in 0..count {
                let len = DragQueryFileW(drop, i, None) as usize;
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; len + 1];
                let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                if got > 0 {
                    paths.push(PathBuf::from(OsString::from_wide(&buf[..got])));
                }
            }
            if paths.is_empty() {
                return None;
            }

            let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            let cut = if format != 0 {
                match GetClipboardData(format) {
                    Ok(h) if !h.is_invalid() => {
                        let mem = HGLOBAL(h.0);
                        let sz = GlobalSize(mem);
                        let p = GlobalLock(mem) as *const u32;
                        let cut = !p.is_null()
                            && sz >= std::mem::size_of::<u32>()
                            && (std::ptr::read_unaligned(p) & DROPEFFECT_MOVE) != 0;
                        let _ = GlobalUnlock(mem);
                        cut
                    }
                    _ => false,
                }
            } else {
                false
            };
            Some((paths, cut))
        })();
        let _ = CloseClipboard();
        result
    }
}
