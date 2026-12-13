//! Fail-closed Recycle Bin move on Windows using COM `IFileOperation` +
//! `IFileOperationProgressSink`. Used exclusively by `delete_to_bin` ("Clean up duplicates…"):
//! never falls back to a permanent delete, aborts in `PreDeleteItem` unless the shell has
//! `TSF_DELETE_RECYCLE_IF_POSSIBLE` set, and confirms in `PostDeleteItem` that a Recycle Bin
//! `IShellItem` was created.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{E_ABORT, E_NOINTERFACE, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows_sys::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::UI::Shell::{
    COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
    COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_RECYCLE_UNKNOWN_ERROR, COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO,
    FOF_NO_UI, FOF_WANTNUKEWARNING, FOFX_ADDUNDORECORD, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
    SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_sys::core::{BOOL, GUID, HRESULT, IID_IUnknown, IUnknown_Vtbl, PCWSTR};

const CLSID_FILE_OPERATION: GUID = GUID::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
const IID_IFILE_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
const IID_IFILE_OPERATION_PROGRESS_SINK: GUID = GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

/// Flags passed to `IFileOperation::SetOperationFlags`: silent/no-UI, recycle-on-delete with undo
/// record, refuse silent permanent deletion (`FOF_WANTNUKEWARNING`), and stop on first failure.
const RECYCLE_ONLY_FLAGS: u32 =
    FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD | FOF_WANTNUKEWARNING | FOFX_EARLYFAILURE;

#[repr(C)]
#[allow(non_snake_case)]
struct IFileOperationVtbl {
    base: IUnknown_Vtbl,
    Advise: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32) -> HRESULT,
    Unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    SetOperationFlags: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    SetProgressMessage: usize,
    SetProgressDialog: usize,
    SetProperties: usize,
    SetOwnerWindow: usize,
    ApplyPropertiesToItem: usize,
    ApplyPropertiesToItems: usize,
    RenameItem: usize,
    RenameItems: usize,
    MoveItem: usize,
    MoveItems: usize,
    CopyItem: usize,
    CopyItems: usize,
    DeleteItem: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
    DeleteItems: usize,
    NewItem: usize,
    PerformOperations: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    GetAnyOperationsAborted: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HRESULT,
}

#[repr(C)]
#[allow(non_snake_case)]
struct IFileOperationProgressSinkVtbl {
    base: IUnknown_Vtbl,
    StartOperations: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    FinishOperations: unsafe extern "system" fn(*mut c_void, HRESULT) -> HRESULT,
    PreRenameItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR) -> HRESULT,
    PostRenameItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR, HRESULT, *mut c_void) -> HRESULT,
    PreMoveItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, PCWSTR) -> HRESULT,
    PostMoveItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, PCWSTR, HRESULT, *mut c_void) -> HRESULT,
    PreCopyItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, PCWSTR) -> HRESULT,
    PostCopyItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, PCWSTR, HRESULT, *mut c_void) -> HRESULT,
    PreDeleteItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT,
    PostDeleteItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, HRESULT, *mut c_void) -> HRESULT,
    PreNewItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR) -> HRESULT,
    PostNewItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR, PCWSTR, u32, HRESULT, *mut c_void) -> HRESULT,
    UpdateProgress: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT,
    ResetTimer: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    PauseTimer: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    ResumeTimer: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

#[derive(Default)]
pub(super) struct SinkState {
    pub(super) refused_permanent: bool,
    pub(super) item_error: Option<HRESULT>,
    pub(super) missing_bin_item: bool,
    pub(super) recycled: bool,
}

#[repr(C)]
struct RecycleSink {
    vtbl: *const IFileOperationProgressSinkVtbl,
    refs: AtomicU32,
    state: Arc<Mutex<SinkState>>,
}

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

unsafe extern "system" fn sink_query_interface(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_NOINTERFACE;
    }
    // SAFETY: `iid` is non-null when COM calls QueryInterface; checked before dereferencing.
    if !iid.is_null() && unsafe { guid_eq(&*iid, &IID_IUnknown) || guid_eq(&*iid, &IID_IFILE_OPERATION_PROGRESS_SINK) }
    {
        // SAFETY: `this` is a live `RecycleSink` and `out` is non-null.
        unsafe {
            sink_add_ref(this);
            *out = this;
        }
        S_OK
    } else {
        // SAFETY: `out` is non-null.
        unsafe { *out = ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn sink_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a live `RecycleSink`.
    let sink = unsafe { &*(this as *const RecycleSink) };
    sink.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn sink_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a live `RecycleSink` allocated with `Box::into_raw`.
    let sink = unsafe { &*(this as *const RecycleSink) };
    let prev = sink.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        // SAFETY: refcount reached 0; reclaim the heap allocation once.
        drop(unsafe { Box::from_raw(this as *mut RecycleSink) });
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn ok0(_: *mut c_void) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_hr(_: *mut c_void, _: HRESULT) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_u32_u32(_: *mut c_void, _: u32, _: u32) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_pre_rename(_: *mut c_void, _: u32, _: *mut c_void, _: PCWSTR) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_post_rename(
    _: *mut c_void,
    _: u32,
    _: *mut c_void,
    _: PCWSTR,
    _: HRESULT,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_pre_move_copy(
    _: *mut c_void,
    _: u32,
    _: *mut c_void,
    _: *mut c_void,
    _: PCWSTR,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_post_move_copy(
    _: *mut c_void,
    _: u32,
    _: *mut c_void,
    _: *mut c_void,
    _: PCWSTR,
    _: HRESULT,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn ok_post_new(
    _: *mut c_void,
    _: u32,
    _: *mut c_void,
    _: PCWSTR,
    _: PCWSTR,
    _: u32,
    _: HRESULT,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}

pub(super) fn check_pre_delete(state: &mut SinkState, dw_flags: u32) -> HRESULT {
    if (dw_flags & TSF_DELETE_RECYCLE_IF_POSSIBLE as u32) == 0 {
        state.refused_permanent = true;
        E_ABORT
    } else {
        S_OK
    }
}

pub(super) fn record_post_delete(state: &mut SinkState, hr_delete: HRESULT, has_new_item: bool) {
    if hr_delete < 0 {
        state.item_error.get_or_insert(hr_delete);
    } else if !has_new_item {
        state.missing_bin_item = true;
    } else {
        state.recycled = true;
    }
}

unsafe extern "system" fn sink_pre_delete(this: *mut c_void, dw_flags: u32, _psi_item: *mut c_void) -> HRESULT {
    // SAFETY: `this` points to a live `RecycleSink`.
    let sink = unsafe { &*(this as *const RecycleSink) };
    let mut state = sink.state.lock().unwrap_or_else(|e| e.into_inner());
    check_pre_delete(&mut state, dw_flags)
}

unsafe extern "system" fn sink_post_delete(
    this: *mut c_void,
    _dw_flags: u32,
    _psi_item: *mut c_void,
    hr_delete: HRESULT,
    psi_newly_created: *mut c_void,
) -> HRESULT {
    // SAFETY: `this` points to a live `RecycleSink`.
    let sink = unsafe { &*(this as *const RecycleSink) };
    let mut state = sink.state.lock().unwrap_or_else(|e| e.into_inner());
    record_post_delete(&mut state, hr_delete, !psi_newly_created.is_null());
    S_OK
}

static SINK_VTBL: IFileOperationProgressSinkVtbl = IFileOperationProgressSinkVtbl {
    base: IUnknown_Vtbl { QueryInterface: sink_query_interface, AddRef: sink_add_ref, Release: sink_release },
    StartOperations: ok0,
    FinishOperations: ok_hr,
    PreRenameItem: ok_pre_rename,
    PostRenameItem: ok_post_rename,
    PreMoveItem: ok_pre_move_copy,
    PostMoveItem: ok_post_move_copy,
    PreCopyItem: ok_pre_move_copy,
    PostCopyItem: ok_post_move_copy,
    PreDeleteItem: sink_pre_delete,
    PostDeleteItem: sink_post_delete,
    PreNewItem: ok_pre_rename,
    PostNewItem: ok_post_new,
    UpdateProgress: ok_u32_u32,
    ResetTimer: ok0,
    PauseTimer: ok0,
    ResumeTimer: ok0,
};

struct ComInit(bool);

impl ComInit {
    fn sta() -> io::Result<Self> {
        // SAFETY: standard COM apartment initialization on the current thread.
        let hr = unsafe { CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Err(io::Error::other("COM is already initialized in another apartment mode on this thread"))
        } else {
            Err(io::Error::other(format!("could not initialize COM for Recycle Bin move (0x{:08x})", hr as u32)))
        }
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with a successful `CoInitializeEx` on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct ComPtr(*mut c_void);

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: every `ComPtr` owns one COM reference whose first field is an `IUnknown_Vtbl` pointer.
            unsafe {
                let vtbl = *(self.0 as *const *const IUnknown_Vtbl);
                ((*vtbl).Release)(self.0);
            }
        }
    }
}

pub(super) fn describe_hresult(hr: HRESULT) -> String {
    match hr {
        COPYENGINE_E_RECYCLE_FORCE_NUKE => {
            "the drive is set to delete permanently instead of using the Recycle Bin".into()
        }
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG => "the item is too large for the Recycle Bin".into(),
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG => super::TOO_LONG_KEPT.into(),
        COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => "the Recycle Bin is unavailable on this drive".into(),
        COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => "the Recycle Bin refused the item".into(),
        COPYENGINE_E_USER_CANCELLED | E_ABORT => "the Recycle Bin move was aborted".into(),
        _ => format!("the shell refused to recycle it (0x{:08x})", hr as u32),
    }
}

pub(super) fn interpret_result(
    state: &SinkState,
    hr_perform: HRESULT,
    hr_aborted: HRESULT,
    aborted: bool,
) -> io::Result<()> {
    if state.refused_permanent {
        return Err(io::Error::other("the shell attempted a permanent delete instead of using the Recycle Bin"));
    }
    if let Some(hr) = state.item_error {
        return Err(io::Error::other(describe_hresult(hr)));
    }
    if state.missing_bin_item {
        return Err(io::Error::other("the shell did not confirm a Recycle Bin item was created"));
    }
    if hr_perform < 0 {
        return Err(io::Error::other(describe_hresult(hr_perform)));
    }
    if hr_aborted < 0 {
        return Err(io::Error::other(format!(
            "could not verify whether the Recycle Bin move was aborted (0x{:08x})",
            hr_aborted as u32
        )));
    }
    if aborted {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "it was not moved to the Recycle Bin (aborted)"));
    }
    if !state.recycled {
        return Err(io::Error::other("the shell did not confirm it entered the Recycle Bin"));
    }
    Ok(())
}

/// Moves `plain` (an absolute path without a `\\?\` prefix or NUL) into the Windows Recycle Bin
/// via `IFileOperation`, failing closed if recycling is not possible at move time.
pub(super) fn move_to_recycle_bin(plain: &Path, verify: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
    let wide: Vec<u16> = plain.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL"));
    }
    let wide: Vec<u16> = wide.into_iter().chain([0]).collect();

    let _com = ComInit::sta()?;

    let mut op_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `CLSID_FILE_OPERATION` and `IID_IFILE_OPERATION` are valid COM identifiers.
    let hr = unsafe {
        CoCreateInstance(&CLSID_FILE_OPERATION, ptr::null_mut(), CLSCTX_ALL, &IID_IFILE_OPERATION, &mut op_raw)
    };
    if hr < 0 || op_raw.is_null() {
        return Err(io::Error::other(format!("could not create IFileOperation (0x{:08x})", hr as u32)));
    }
    let op = ComPtr(op_raw);
    // SAFETY: `op.0` is a valid `IFileOperation` pointer.
    let vtbl = unsafe { &**(op.0 as *const *const IFileOperationVtbl) };

    // SAFETY: valid vtable call with documented `FOF_*`/`FOFX_*` flags.
    let hr = unsafe { (vtbl.SetOperationFlags)(op.0, RECYCLE_ONLY_FLAGS) };
    if hr < 0 {
        return Err(io::Error::other(format!("could not configure Recycle Bin flags (0x{:08x})", hr as u32)));
    }

    let mut item_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `IID_ISHELL_ITEM` matches `IShellItem`.
    let hr = unsafe { SHCreateItemFromParsingName(wide.as_ptr(), ptr::null_mut(), &IID_ISHELL_ITEM, &mut item_raw) };
    if hr < 0 || item_raw.is_null() {
        return Err(io::Error::other(format!("could not open shell item (0x{:08x})", hr as u32)));
    }
    let item = ComPtr(item_raw);

    let state = Arc::new(Mutex::new(SinkState::default()));
    let sink_raw =
        Box::into_raw(Box::new(RecycleSink { vtbl: &SINK_VTBL, refs: AtomicU32::new(1), state: Arc::clone(&state) }))
            as *mut c_void;
    let sink = ComPtr(sink_raw);

    let mut cookie = 0u32;
    // SAFETY: `sink.0` implements `IFileOperationProgressSink`.
    let hr = unsafe { (vtbl.Advise)(op.0, sink.0, &mut cookie) };
    if hr < 0 {
        return Err(io::Error::other(format!("could not register Recycle Bin progress check (0x{:08x})", hr as u32)));
    }

    // SAFETY: `item.0` is a valid `IShellItem`; null per-item sink uses the advised sink.
    let hr_queue = unsafe { (vtbl.DeleteItem)(op.0, item.0, ptr::null_mut()) };
    // Sibling folders get their final snapshot check here. A transcript has already been
    // verified and renamed by handle into staging before it reaches the shell.
    let checked = if hr_queue >= 0 { verify() } else { Ok(()) };
    let (hr_perform, hr_aborted, aborted) = if hr_queue >= 0 && checked.is_ok() {
        // SAFETY: runs the single queued delete operation.
        let hr_perform = unsafe { (vtbl.PerformOperations)(op.0) };
        let mut any_aborted: BOOL = 1;
        // SAFETY: reads abort status of the completed operation and checks its HRESULT.
        let hr_aborted = unsafe { (vtbl.GetAnyOperationsAborted)(op.0, &mut any_aborted) };
        (hr_perform, hr_aborted, any_aborted != 0)
    } else {
        (hr_queue, S_OK, false)
    };

    // Always detach the sink before checking errors or dropping `op`.
    // SAFETY: `cookie` was returned by `Advise` on `op.0`.
    let _ = unsafe { (vtbl.Unadvise)(op.0, cookie) };

    checked?;
    let state = state.lock().unwrap_or_else(|e| e.into_inner());
    interpret_result(&state, hr_perform, hr_aborted, aborted)
}
