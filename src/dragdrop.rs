//! OLE drag and drop for a pegged file.
//!
//! Dragging offers `CF_HDROP` (Explorer, chat apps) and `PNG`; the returned
//! drop effect tells the app whether the file was moved or copied.
//!
//! [`drag_file`] calls `DoDragDrop`, which runs a modal loop on the calling
//! (UI) thread and pumps messages, so the app must call it from a message
//! handler after OLE was initialised on that thread.

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, GlobalFree,
    HGLOBAL, HWND, LPARAM, OLE_E_ADVISENOTSUPPORTED, S_OK, WPARAM,
};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC,
    IEnumFORMATETC_Impl, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{
    GLOBAL_ALLOC_FLAGS, GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DoDragDrop, IDropSource,
    IDropSource_Impl,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetClassNameW, GetGUIThreadInfo, GetSystemMetrics, PostMessageW, SM_SWAPBUTTON,
    WM_KEYDOWN, WM_KEYUP,
};
use windows::core::{BOOL, Error, HRESULT, Ref, implement, w};

/// `IDataObject::GetCanonicalFormatEtc` returns this success code when it
/// copied the format. The Windows headers name the value
/// `DATA_S_SAMEFORMATETC`; the OLE documentation calls it `DATA_S_FMTETC`.
const DATA_S_FMTETC: HRESULT = DATA_S_SAMEFORMATETC;

/// `GMEM_MOVEABLE | GMEM_ZEROINIT` (0x42): OLE takes ownership of the block and
/// `GlobalLock` hands us a writable pointer.
const HGLOBAL_FLAGS: GLOBAL_ALLOC_FLAGS = GLOBAL_ALLOC_FLAGS(GMEM_MOVEABLE.0 | GMEM_ZEROINIT.0);

/// How often the OLE drag watchdog samples the physical button and capture.
const WATCH_TICK: Duration = Duration::from_millis(100);
/// How long the button may stay physically up before a drag still holding
/// OLE's capture is treated as stuck. A drop target's `Drop` can legitimately
/// hold the capture for a moment, so the watchdog waits before cancelling.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
/// Minimum spacing between Escape posts when the first one did not end the drag.
const CANCEL_RETRY: Duration = Duration::from_secs(1);
/// The class OLE registers for the hidden window that holds drag capture.
const OLE_CAPTURE_CLASS: &str = "CLIPBRDWNDCLASS";

/// Starts `DoDragDrop` and returns the resulting `DROPEFFECT` bits
/// (`DROPEFFECT_COPY`, `DROPEFFECT_MOVE`, or 0 when nothing accepted).
///
/// Blocks until the drag ends; only call from the UI thread, and only from a
/// message handler (OLE pumps messages internally).
pub fn drag_file(path: &Path, png: Vec<u8>) -> Result<u32, String> {
    // The drag must name the file, not a path relative to our working
    // directory: Explorer resolves the drop in the target's context.
    let path =
        std::path::absolute(path).map_err(|error| format!("std::path::absolute: {error}"))?;

    // SAFETY: the name is a static, NUL-terminated UTF-16 string.
    let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if png_format == 0 {
        return Err("RegisterClipboardFormatW(\"PNG\") returned 0".to_string());
    }
    let png_format = u16::try_from(png_format)
        .map_err(|_| format!("RegisterClipboardFormatW(\"PNG\") returned {png_format}, which does not fit a clipboard format"))?;

    // Owned copies: the object outlives every caller-side buffer during the
    // modal drag loop, and OLE may ask for the data more than once. `png` is
    // moved in, not copied: a screenshot payload is megabytes.
    let object: IDataObject = FileDataObject {
        path,
        png,
        png_format,
    }
    .into();
    let source: IDropSource = FileDropSource.into();
    let mut effect = DROPEFFECT(0);

    // Another program taking focus or capture can leave OLE's drag loop
    // spinning on an empty message queue without ever calling
    // `QueryContinueDrag` again. The physical button is already up by then,
    // but the loop still owns `CLIPBRDWNDCLASS` capture, so the UI thread
    // never returns from `DoDragDrop` and the drag ghost follows the pointer
    // forever. A background watchdog cancels that stuck drag by posting
    // Escape to OLE's capture window.
    // SAFETY: `GetCurrentThreadId` only reads the calling thread's id.
    let ui_thread = unsafe { GetCurrentThreadId() };
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let watchdog = match std::thread::Builder::new()
        .name("pegline-drag-watch".to_string())
        .spawn(move || watch_drag(ui_thread, done_rx))
    {
        Ok(handle) => Some(handle),
        Err(error) => {
            crate::logging::error(format!("drag watchdog: {error}"));
            None
        }
    };

    // SAFETY: OLE/COM was initialised as an STA on this thread by the caller,
    // both objects are alive for the whole call, and `effect` is a live local.
    // DoDragDrop only calls back into this thread while it pumps messages.
    let result = unsafe {
        DoDragDrop(
            &object,
            &source,
            DROPEFFECT_COPY | DROPEFFECT_MOVE,
            &mut effect,
        )
    };
    // Disconnect the watchdog's wait so it wakes immediately, then join it:
    // a drag must not leave a background thread behind.
    drop(done_tx);
    if let Some(handle) = watchdog {
        let _ = handle.join();
    }
    result
        .ok()
        .map_err(|error| format!("DoDragDrop: {error}"))?;
    Ok(effect.0)
}

/// Watches one OLE drag for a stuck drag loop.
///
/// `QueryContinueDrag` handles a normal release. When focus or capture is
/// stolen by another program, OLE can stop seeing the button-up and keep
/// spinning while it still owns its capture window. Once the physical primary
/// button has been up for [`CANCEL_GRACE`], post Escape to that capture
/// window; OLE then calls `QueryContinueDrag` with `fEscapePressed` set and
/// cancels the drag.
fn watch_drag(ui_thread: u32, done: Receiver<()>) {
    let class = crate::win32::wide(OLE_CAPTURE_CLASS);
    let class = &class[..class.len().saturating_sub(1)];
    let mut released_at: Option<Instant> = None;
    let mut last_cancel: Option<Instant> = None;
    loop {
        match done.recv_timeout(WATCH_TICK) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if released_at.is_none() {
            if primary_button_down() {
                continue;
            }
            released_at = Some(Instant::now());
        }
        let Some(released) = released_at else {
            continue;
        };
        if released.elapsed() < CANCEL_GRACE {
            continue;
        }
        if last_cancel.is_some_and(|at| at.elapsed() < CANCEL_RETRY) {
            continue;
        }
        let Some(capture) = ole_capture_window(ui_thread, class) else {
            continue;
        };
        cancel_capture_drag(capture);
        last_cancel = Some(Instant::now());
        crate::logging::error("drag: cancelled a stuck OLE drag after the button was released");
    }
}

/// Whether the physical primary mouse button is down right now. This reads the
/// device state, not the thread's message state, so it stays correct when
/// another process has focus or capture.
fn primary_button_down() -> bool {
    // SAFETY: both calls are plain queries with no pointers or owned handles.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let button = if swapped { VK_RBUTTON } else { VK_LBUTTON };
    // SAFETY: a plain query of the physical button's state.
    unsafe { GetAsyncKeyState(button.0 as i32) < 0 }
}

/// The capture window of `ui_thread` when it is OLE's `CLIPBRDWNDCLASS` drag
/// window. Checking the class keeps the watchdog from posting Escape to an
/// unrelated capture window.
fn ole_capture_window(ui_thread: u32, class: &[u16]) -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live writable struct with `cbSize` set; the call only
    // writes into it and fails cleanly when the thread no longer exists.
    unsafe { GetGUIThreadInfo(ui_thread, &mut info) }.ok()?;
    let capture = info.hwndCapture;
    if capture.0.is_null() {
        return None;
    }
    let mut buffer = [0u16; 32];
    // SAFETY: `capture` is a live window handle from GetGUIThreadInfo; the
    // buffer is writable for its length and lives for the call.
    let length = unsafe { GetClassNameW(capture, &mut buffer) };
    if length <= 0 {
        return None;
    }
    // GetClassNameW returns the copied character count, excluding the NUL.
    let name = buffer.get(..usize::try_from(length).ok()?)?;
    (name == class).then_some(capture)
}

/// Posts the key messages OLE reads as "Escape pressed" for an active drag.
fn cancel_capture_drag(capture: HWND) {
    let escape = VK_ESCAPE.0 as usize;
    // SAFETY: `capture` is this process's UI thread's CLIPBRDWNDCLASS window;
    // PostMessageW only queues the two messages and touches no foreign memory.
    // The lParam values are the standard Escape key-down and key-up words.
    unsafe {
        let _ = PostMessageW(Some(capture), WM_KEYDOWN, WPARAM(escape), LPARAM(1));
        let _ = PostMessageW(Some(capture), WM_KEYUP, WPARAM(escape), LPARAM(0xE001_0001));
    }
}

/// The `IDataObject` offered by one drag: the file and its encoded PNG.
#[implement(IDataObject)]
struct FileDataObject {
    /// Absolute path of the file, served as `CF_HDROP`.
    path: PathBuf,
    /// PNG bytes, served under the registered `PNG` clipboard format.
    png: Vec<u8>,
    /// Id returned by `RegisterClipboardFormatW("PNG")`.
    png_format: u16,
}

/// The formats this data object serves.
#[derive(Clone, Copy)]
enum OfferedFormat {
    FileDrop,
    Png,
}

impl FileDataObject {
    /// Validates a caller's `FORMATETC` and says which format it selects.
    ///
    /// `GetData` and `QueryGetData` both call this, so they accept and reject
    /// exactly the same requests.
    fn offered(&self, format: &FORMATETC) -> Result<OfferedFormat, HRESULT> {
        if format.cfFormat != CF_HDROP.0 && format.cfFormat != self.png_format {
            return Err(DV_E_FORMATETC);
        }
        if format.lindex != -1 {
            return Err(DV_E_LINDEX);
        }
        if format.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
            return Err(DV_E_TYMED);
        }
        Ok(if format.cfFormat == CF_HDROP.0 {
            OfferedFormat::FileDrop
        } else {
            OfferedFormat::Png
        })
    }
}

impl FileDataObject {
    /// One `FORMATETC` describing a format this object serves.
    fn format(cf_format: u16) -> FORMATETC {
        FORMATETC {
            cfFormat: cf_format,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }
}

/// `IEnumFORMATETC` over the two offered formats. OLE calls it on the UI
/// thread, so a `Cell` is enough to track the position.
#[implement(IEnumFORMATETC)]
struct FormatEnumerator {
    formats: [FORMATETC; 2],
    position: Cell<usize>,
}

impl IEnumFORMATETC_Impl for FormatEnumerator_Impl {
    fn Next(
        &self,
        celt: u32,
        rgelt: *mut FORMATETC,
        pceltfetched: *mut u32,
    ) -> windows::core::HRESULT {
        if rgelt.is_null() {
            return E_INVALIDARG;
        }
        let mut copied = 0u32;
        for index in 0..celt as usize {
            let source = self.position.get() + index;
            if source >= self.formats.len() {
                break;
            }
            // SAFETY: OLE guarantees room for `celt` FORMATETC entries.
            unsafe {
                *rgelt.add(index) = self.formats[source];
            }
            copied += 1;
        }
        self.position.set(self.position.get() + copied as usize);
        if !pceltfetched.is_null() {
            // SAFETY: OLE passes a writable out-parameter when it wants the count.
            unsafe {
                *pceltfetched = copied;
            }
        }
        if copied == celt {
            S_OK
        } else {
            windows::Win32::Foundation::S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> windows::core::Result<()> {
        let next = (self.position.get() + celt as usize).min(self.formats.len());
        self.position.set(next);
        if next >= self.formats.len() {
            Err(Error::from_hresult(windows::Win32::Foundation::S_FALSE))
        } else {
            Ok(())
        }
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.position.set(0);
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumFORMATETC> {
        let copy = FormatEnumerator {
            formats: self.formats,
            position: Cell::new(self.position.get()),
        };
        Ok(copy.into())
    }
}
impl IDataObject_Impl for FileDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        // SAFETY: OLE passes a FORMATETC that stays valid for the call; the
        // reference is only read and never escapes.
        let format = match unsafe { pformatetcin.as_ref() } {
            Some(format) => format,
            None => return Err(Error::from_hresult(E_INVALIDARG)),
        };

        // A fresh block per request: the target owns it from now on and frees
        // it with ReleaseStgMedium.
        let handle = match self.offered(format) {
            Ok(OfferedFormat::FileDrop) => {
                alloc_hglobal(&crate::win32::dropfiles_payload(&self.path))?
            }
            Ok(OfferedFormat::Png) => alloc_hglobal(&self.png)?,
            Err(code) => return Err(Error::from_hresult(code)),
        };

        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: handle },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        // We only support TYMED_HGLOBAL, where GetData hands over the block.
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        // SAFETY: as in GetData; the pointer is borrowed for this call only.
        let format = match unsafe { pformatetc.as_ref() } {
            Some(format) => format,
            None => return E_INVALIDARG,
        };
        match self.offered(format) {
            Ok(_) => S_OK,
            Err(code) => code,
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if pformatectin.is_null() || pformatetcout.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: both pointers were checked non-null and OLE keeps the
        // FORMATETC values alive for the duration of the call.
        unsafe {
            let input = *pformatectin;
            // The canonical form of a format has no target device.
            pformatetcout.write(FORMATETC {
                ptd: std::ptr::null_mut(),
                ..input
            });
        }
        DATA_S_FMTETC
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> windows::core::Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        // DATADIR_SET (2) is not offered: this object is a source only.
        if dwdirection != 1 {
            return Err(Error::from_hresult(E_NOTIMPL));
        }
        let enumerator = FormatEnumerator {
            formats: [
                FileDataObject::format(self.png_format),
                FileDataObject::format(CF_HDROP.0),
            ],
            position: Cell::new(0),
        };
        Ok(enumerator.into())
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<'_, IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(Error::from_hresult(OLE_E_ADVISENOTSUPPORTED))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(Error::from_hresult(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(Error::from_hresult(OLE_E_ADVISENOTSUPPORTED))
    }
}

/// Tells OLE whether a drag is still running, ended with a drop, or was
/// cancelled.
#[implement(IDropSource)]
struct FileDropSource;

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() || (grfkeystate.0 & MK_RBUTTON.0) != 0 {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate.0 & MK_LBUTTON.0) == 0 || !primary_button_down() {
            // The physical check catches a stale `grfkeystate`: after another
            // program takes focus, OLE's message stream can keep reporting the
            // left button down after the user has released it.
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Copies `bytes` into a moveable `HGLOBAL` for a `STGMEDIUM`.
///
/// On success OLE (or the drop target) owns the block; on failure it is freed
/// here. The block is unlocked before it is handed over.
fn alloc_hglobal(bytes: &[u8]) -> windows::core::Result<HGLOBAL> {
    // OLE requires a non-empty medium; an empty payload still gets one byte.
    let size = bytes.len().max(1);

    // SAFETY: GlobalAlloc only takes a size and flags and returns an owned
    // handle (or an error); no pointer is retained.
    let handle = unsafe { GlobalAlloc(HGLOBAL_FLAGS, size) }?;

    // SAFETY: the block is ours and not shared yet; locking it once makes the
    // bytes writable until the matching GlobalUnlock below.
    let destination = unsafe { GlobalLock(handle) };
    if destination.is_null() {
        // SAFETY: the allocation is ours and has not been handed to OLE.
        unsafe {
            let _ = GlobalFree(Some(handle));
        }
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }

    // SAFETY: `destination` is the base of a block of at least `bytes.len()`
    // bytes, and the source is a live slice, so the regions are disjoint.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast::<u8>(), bytes.len());
    }

    // SAFETY: balances the GlobalLock above. A FALSE return only means the
    // lock count reached zero, not that the copy failed.
    unsafe {
        let _ = GlobalUnlock(handle);
    }
    Ok(handle)
}
