//! Window classes and the message loop.
//!
//! The UI thread owns every window. Each `wndproc` recovers a raw pointer to
//! its owner from `GWLP_USERDATA`; the owner outlives the window because it is
//! boxed for exactly as long as the loop runs (see `app::run`). Messages are
//! caught with `catch_unwind`, so one broken gesture cannot take the tray icon
//! down with it.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_QUIT, WNDCLASSW, WNDPROC, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::PCWSTR;

pub mod flight;
pub mod ghost;
pub mod overlay;
pub mod preview;
pub mod shortcuts;

/// HWND is a raw pointer; the window outlives its render thread because the
/// owner joins that thread before destroying the window.
pub(crate) struct SendHwnd(pub(crate) HWND);

// SAFETY: render threads only place, show, hide and draw into these windows;
// they never destroy or re-parent them, and the owner joins before teardown.
unsafe impl Send for SendHwnd {}

use crate::logging;
use crate::types::RectI;

/// Tray icon callback: `lParam` is the mouse message, `wParam` the icon id.
pub const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
/// Forces a tick even if the 33 ms timer is not due yet (captures, clipboard).
pub const WM_APP_WAKE: u32 = WM_APP + 3;
/// Asks the hidden message window to re-read the monitor layout; posted by
/// windows that receive `WM_DPICHANGED` for a secondary monitor.
pub const WM_APP_DISPLAY_CHANGE: u32 = WM_APP + 4;

/// COM initialisation for one thread, undone on drop.
pub struct ComGuard {
    kind: ComKind,
}

enum ComKind {
    Co,
    Ole,
}

impl ComGuard {
    /// Enters the apartment this thread asked for.
    pub fn init(mode: COINIT) -> Result<Self, String> {
        // SAFETY: CoInitializeEx is per-thread and may be called more than once;
        // the matching CoUninitialize runs in Drop.
        let result = unsafe { CoInitializeEx(None, mode) };
        if result.is_err() {
            return Err(format!("CoInitializeEx: {result:?}"));
        }
        Ok(Self { kind: ComKind::Co })
    }

    /// STA for the UI thread (clipboard, OLE menus, shell).
    pub fn apartment() -> Result<Self, String> {
        Self::init(COINIT_APARTMENTTHREADED)
    }

    /// OLE apartment for the UI thread. `OleInitialize` also initialises COM as
    /// STA and is required before `DoDragDrop`.
    pub fn ole() -> Result<Self, String> {
        // SAFETY: per-thread OLE initialisation; the matching OleUninitialize
        // runs in Drop.
        unsafe { windows::Win32::System::Ole::OleInitialize(None) }
            .map_err(|e| format!("OleInitialize: {e}"))?;
        Ok(Self { kind: ComKind::Ole })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        match self.kind {
            // SAFETY: balances the successful CoInitializeEx above.
            ComKind::Co => unsafe { CoUninitialize() },
            // SAFETY: balances the successful OleInitialize above.
            ComKind::Ole => unsafe { windows::Win32::System::Ole::OleUninitialize() },
        }
    }
}

/// Registers a window class once. Re-registering returns the existing atom.
pub fn register_class(
    name: PCWSTR,
    wndproc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
) -> Result<(), String> {
    // SAFETY: the class name is a static wide string and the procedure lives for
    // the process lifetime.
    let instance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let class = WNDCLASSW {
        style: windows::Win32::UI::WindowsAndMessaging::CS_HREDRAW
            | windows::Win32::UI::WindowsAndMessaging::CS_VREDRAW,
        lpfnWndProc: wndproc,
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: HINSTANCE(instance.0),
        hIcon: Default::default(),
        hCursor: Default::default(),
        hbrBackground: Default::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: name,
    };
    // SAFETY: RegisterClassW copies the class description.
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        let error = windows::core::Error::from_thread();
        // ERROR_CLASS_ALREADY_EXISTS (1410), already normalised by the API:
        // re-registering is expected because every helper window is created on
        // demand and lives in the same process.
        if error.code().0 as u32 != 0x8007_0582 {
            // Not fatal: the window may still be created if the class exists.
            logging::error(format!("RegisterClassW failed: {error}"));
        }
    }
    Ok(())
}

/// Creates a window of `class`, registered here with `wndproc`, with the given
/// style, extended style and bounds. `label` names the window in error messages.
///
/// The caller owns `GWLP_USERDATA`; this only brings the window into existence.
pub fn create_window(
    class: PCWSTR,
    title: PCWSTR,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    bounds: RectI,
    wndproc: WNDPROC,
    label: &'static str,
) -> Result<HWND, String> {
    register_class(class, wndproc)?;
    let instance =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    // SAFETY: the class is registered; `title` is NUL-terminated and alive for
    // the call, and no parent or menu is requested.
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            title,
            style,
            bounds.left,
            bounds.top,
            bounds.width(),
            bounds.height(),
            None,
            None,
            Some(HINSTANCE(instance.0)),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW({label}): {e}"))
}

/// Creates a hidden message-only window owned by `owner`.
///
/// `owner` is stored in `GWLP_USERDATA` and must stay alive until the window is
/// destroyed.
pub fn create_message_window(
    class: PCWSTR,
    title: PCWSTR,
    wndproc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
    owner: *mut (),
) -> Result<HWND, String> {
    // No parent: a message-only window (HWND_MESSAGE) would suppress the
    // broadcasts TaskbarCreated needs, so a hidden tool window is used instead.
    let hwnd = create_window(
        class,
        title,
        WS_POPUP,
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        RectI::new(0, 0, 0, 0),
        wndproc,
        "message",
    )?;
    // SAFETY: the window was just created and belongs to this thread.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            owner as isize,
        );
    }
    Ok(hwnd)
}

/// Runs a window procedure body under `catch_unwind`.
///
/// A panic may not unwind out of an `extern "system"` function: it aborts the
/// process. The panic is logged with `name` and answered with 0 instead.
pub fn guard(name: &'static str, body: impl FnOnce() -> LRESULT) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(result) => result,
        Err(_) => {
            logging::error(format!("panic in {name}"));
            LRESULT(0)
        }
    }
}

/// Runs the message loop until `WM_QUIT`. Returns the quit code.
///
/// Panics are caught inside every window procedure, not here: a panic crossing
/// `extern "system"` aborts the process, so this loop only dispatches.
pub fn message_loop() -> i32 {
    let mut message = MSG::default();
    loop {
        // SAFETY: a standard message loop; `message` is a live stack value.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == -1 {
            logging::error("GetMessageW failed");
            break;
        }
        if !result.as_bool() {
            break;
        }
        if message.message == WM_QUIT {
            return message.wParam.0 as i32;
        }
        // SAFETY: messages are dispatched to this thread's windows.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    0
}

thread_local! {
    /// Depth of nested modal loops (menus, message boxes, OLE drags, the
    /// shortcut recorder) entered on this thread.
    static MODAL_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Messages swallowed by those loops, re-posted when the outermost one exits.
    static MODAL_DEFERRED: RefCell<Vec<(HWND, u32, WPARAM, LPARAM)>> =
        const { RefCell::new(Vec::new()) };
}

/// Marks the scope of a nested modal message loop.
///
/// While one is on the stack, a message delivered to the hidden window must not
/// run `App::on_message`: the caller that entered the loop already holds
/// `&mut App`, and running the handler would create a second one — two live
/// mutable references to the same object, which is undefined behaviour. Timers
/// re-arm themselves; everything else is queued and re-posted on exit.
pub struct ModalGuard;

impl ModalGuard {
    /// Enters a modal scope; the loop is considered over when the guard drops.
    pub fn enter() -> Self {
        MODAL_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for ModalGuard {
    fn drop(&mut self) {
        MODAL_DEPTH.with(|depth| {
            let remaining = depth.get().saturating_sub(1);
            depth.set(remaining);
            if remaining != 0 {
                return;
            }
            // The outermost loop is gone, so no borrow of the app state is on
            // the stack: deliver what the nested loops swallowed.
            let queued: Vec<(HWND, u32, WPARAM, LPARAM)> =
                MODAL_DEFERRED.with(|queue| queue.borrow_mut().drain(..).collect());
            for (hwnd, message, wparam, lparam) in queued {
                // SAFETY: the handle belongs to this process and is alive; the
                // values are exactly the ones the window procedure received.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), message, wparam, lparam);
                }
            }
        });
    }
}

/// True while a modal loop is nested on this thread.
pub fn in_modal_loop() -> bool {
    MODAL_DEPTH.with(Cell::get) > 0
}

/// Queues a message that must not be handled while a modal loop is nested.
pub fn defer_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) {
    // Bounded: the messages that need this are rare, and a flood must not grow
    // the queue without limit.
    const LIMIT: usize = 32;
    MODAL_DEFERRED.with(|queue| {
        let mut queue = queue.borrow_mut();
        if queue.len() < LIMIT {
            queue.push((hwnd, message, wparam, lparam));
        }
    });
}

/// The hidden message window, stored as an integer because `HWND` is not
/// `Send` and the workers that call [`wake`] only need the value.
static WAKE_TARGET: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Records the window workers should wake. Called once, from `App::start`.
pub fn set_wake_target(hwnd: HWND) {
    WAKE_TARGET.store(hwnd.0 as isize, std::sync::atomic::Ordering::Release);
}

/// Wakes the UI thread so it can drain worker results immediately.
///
/// The message must be addressed to the hidden window: `PostMessageW` with a
/// null `HWND` posts to the *calling* thread's queue, and `DispatchMessageW`
/// drops hwnd-less messages, so the wake-up would never reach `on_message`.
pub fn wake() {
    post_to_message_window(WM_APP_WAKE);
}

/// Asks the UI thread to re-read the monitor layout and re-place the line.
/// Used by the overlay's `WM_DPICHANGED` handler, which can be delivered for
/// a monitor whose scaling changed without a `WM_DISPLAYCHANGE` broadcast.
pub fn notify_display_change() {
    post_to_message_window(WM_APP_DISPLAY_CHANGE);
}

fn post_to_message_window(message: u32) {
    let raw = WAKE_TARGET.load(std::sync::atomic::Ordering::Acquire);
    if raw == 0 {
        return;
    }
    // SAFETY: the handle was stored by `set_wake_target` and stays valid for the
    // life of the process; the message carries no pointer payload.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(raw as *mut core::ffi::c_void)),
            message,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Ends the message loop.
pub fn quit() {
    // SAFETY: thread-local message queue operation.
    unsafe { PostQuitMessage(0) };
}

/// A live render thread: its join handle and the channel it reports through.
pub(crate) type RenderThread = (JoinHandle<()>, Receiver<Result<(), String>>);

/// Spawns a window's render thread.
///
/// `body` runs on the new thread and reports through the sender it receives:
/// `Ok(())` once the render objects are up, `Err` when setup failed. A panic is
/// caught here so the thread ends like any other setup failure.
pub(crate) fn spawn_render_thread(
    thread_name: &'static str,
    label: &'static str,
    body: impl FnOnce(Sender<Result<(), String>>) + Send + 'static,
) -> Result<RenderThread, String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let join = thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(ready_tx))).is_err() {
                logging::error(format!("panic in the {label} render thread"));
            }
        })
        .map_err(|error| format!("spawn {label} thread: {error}"))?;
    Ok((join, ready_rx))
}

/// Waits for the render thread to report readiness.
///
/// On failure the thread is joined and `hwnd` destroyed, so a caller that gets
/// an error can return without further cleanup. `before_join` lets an editor
/// raise its stopping flag before the join, and `label` names the window in
/// error messages.
pub(crate) fn await_render_ready(
    ready_rx: &Receiver<Result<(), String>>,
    join: JoinHandle<()>,
    before_join: impl FnOnce(),
    hwnd: HWND,
    label: &'static str,
) -> Result<JoinHandle<()>, String> {
    let error = match ready_rx.recv() {
        Ok(Ok(())) => return Ok(join),
        Ok(Err(error)) => error,
        Err(_) => format!("{label} render thread died during setup"),
    };
    before_join();
    let _ = join.join();
    // SAFETY: the render thread has been joined, so nothing else uses the window.
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    Err(error)
}

/// Sends the render thread's stop command and joins it.
///
/// Returns false when the thread ended by panicking, so the owner can log it.
pub(crate) fn stop_render_thread(join: Option<JoinHandle<()>>, send_stop: impl FnOnce()) -> bool {
    match join {
        Some(join) => {
            send_stop();
            join.join().is_ok()
        }
        None => true,
    }
}
