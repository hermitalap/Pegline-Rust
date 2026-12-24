//! Thin, allocation-light wrappers around the Win32 calls the shell needs.
//!
//! Everything here is called from the UI thread except where noted. Each
//! function converts a Win32 error into `Err(String)` with the call name, so the
//! caller can log it and degrade instead of unwrapping.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW,
    HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
    ScreenToClient,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_CANDIDATEPOS, CFS_POINT, COMPOSITIONFORM, HIMC, IME_COMPOSITION_STRING,
    ImmAssociateContext, ImmCreateContext, ImmDestroyContext, ImmGetCompositionStringW,
    ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
    ImmSetOpenStatus,
};
use windows::Win32::UI::Shell::{
    DROPFILES, FO_DELETE, FOLDERID_Desktop, FOLDERID_Screenshots, KF_FLAG_DEFAULT, SHFILEOPSTRUCTW,
    SHFileOperationW, SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetClassNameW, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IsIconic, IsWindowVisible, SM_CXSMICON,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, HSTRING, PCWSTR};

/// `MONITORINFOF_PRIMARY`; the constant lives in a feature we do not enable.
const MONITORINFOF_PRIMARY: u32 = 1;

use crate::types::RectI;

const RUN_KEY: PCWSTR = windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = windows::core::w!("Pegline");

/// Outcome of a Win32 call, with the function name prefixed for the log.
pub type WinResult<T> = Result<T, String>;

/// Turns a `windows` crate error into something worth logging.
pub fn werr(call: &str, error: windows::core::Error) -> String {
    format!("{call}: {error}")
}

/// One monitor, with both the desktop bounds and the work area in device pixels.
#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub handle: HMONITOR,
    pub bounds: RectI,
    pub work: RectI,
    /// Effective DPI, never below 96, so consumers need no clamp.
    pub dpi: u32,
    pub primary: bool,
}

impl Monitor {
    pub fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    /// Whether two snapshots describe the same monitor at the same geometry,
    /// work area and scale. Used to tell a real display change from a refresh
    /// of unchanged monitor data.
    pub fn same_layout(&self, other: &Self) -> bool {
        self.handle == other.handle
            && self.bounds == other.bounds
            && self.work == other.work
            && self.dpi == other.dpi
    }
}

fn rect_from_win32(rect: &RECT) -> RectI {
    RectI {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

/// Enumerates the active monitors. The callback only pushes into a local Vec,
/// which is why it can be a plain `extern "system"` function.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the pointer to the Vec passed to EnumDisplayMonitors
        // below; it outlives every callback for the duration of that call.
        let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            // SAFETY: shcore fills the two out-params; failure leaves the 96
            // fallback in place.
            unsafe {
                let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            }
            list.push(Monitor {
                handle: monitor,
                bounds: rect_from_win32(&info.rcMonitor),
                work: rect_from_win32(&info.rcWork),
                dpi: dpi_x.max(96),
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        BOOL::from(true)
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only touches `list`, which is alive for the call.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut list as *mut Vec<Monitor> as isize),
        )
    };
    list.sort_by_key(|m| (m.bounds.left, m.bounds.top));
    list
}

/// The monitor containing a point, falling back to the nearest one.
pub fn monitor_at(x: i32, y: i32) -> Option<Monitor> {
    // SAFETY: MonitorFromPoint takes a point by value and returns a handle.
    let handle = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    monitors().into_iter().find(|m| m.handle == handle)
}

/// Current refresh rate of a monitor in Hz, as Windows reports it.
///
/// The frame cap compares against this: a cap at or above the refresh rate is
/// the same as `auto`, because sleeping toward such a cap only drifts off the
/// vblank (see `DECISIONS.md` D19).
pub fn monitor_refresh_hz(monitor: HMONITOR) -> Option<u32> {
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `info` is a MONITORINFOEXW whose first field is a sized
    // MONITORINFO, and the handle comes from the window's current monitor.
    if !unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
        return None;
    }
    let mut devmode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `szDevice` is NUL-terminated by Windows and `devmode` is a
    // correctly sized DEVMODEW for ENUM_CURRENT_SETTINGS to fill.
    let ok = unsafe {
        EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut devmode,
        )
    };
    if ok.as_bool() && devmode.dmDisplayFrequency > 1 {
        Some(devmode.dmDisplayFrequency)
    } else {
        None
    }
}

/// The cursor position in device pixels. Returns `None` if the call fails,
/// which only happens in exotic desktop states.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes one POINT.
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return None;
    }
    Some((point.x, point.y))
}

/// The cursor position in the window's client area, in device pixels. The
/// render thread uses this to sample the drag pointer once per frame without
/// routing coordinates through the UI queue.
pub fn client_cursor(hwnd: HWND) -> Option<(i32, i32)> {
    let (x, y) = cursor_pos()?;
    let mut point = POINT { x, y };
    // SAFETY: ScreenToClient writes one POINT; the window is owned by us.
    if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
        return None;
    }
    Some((point.x, point.y))
}

/// Foreground window rectangle in device pixels.
pub fn foreground_rect() -> Option<(HWND, RectI)> {
    // SAFETY: both calls are queries on the current desktop.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return None;
    }
    Some((hwnd, rect_from_win32(&rect)))
}

pub fn window_class(hwnd: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: the buffer is ours and GetClassNameW clamps to its length.
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..len as usize])
}

/// True when a foreground window covers the whole monitor: maximised games,
/// video players and full-screen browsers. Shell windows are excluded because
/// the desktop and the taskbar are "full screen" by geometry but are not apps.
pub fn foreground_is_fullscreen_on(bounds: RectI) -> bool {
    let Some((hwnd, rect)) = foreground_rect() else {
        return false;
    };
    // SAFETY: IsIconic/IsWindowVisible are pure queries.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return false;
    }
    if rect != bounds {
        return false;
    }
    let class = window_class(hwnd);
    !matches!(
        class.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
    ) && class != "PeglineOverlay"
}

/// Converts a `Path`-ish string into a NUL-terminated UTF-16 buffer.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The application directory: `%APPDATA%\Pegline`.
pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Pegline")
}

/// The local directory: `%LOCALAPPDATA%\Pegline`.
pub fn local_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Pegline")
}

/// `%LOCALAPPDATA%\Pegline\Screenshots`: the inbox for captures we take over.
pub fn inbox_dir() -> PathBuf {
    local_dir().join("Screenshots")
}

/// The real Windows screenshot folder (Win+PrtScn target), resolved through the
/// known-folder API so a moved folder is still found.
pub fn screenshots_folder() -> Option<PathBuf> {
    known_folder(&FOLDERID_Screenshots)
}

/// The user's actual Desktop, following OneDrive/known-folder redirection.
pub fn desktop_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop)
}

/// Resolves one shell known folder to a path.
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: SHGetKnownFolderPath allocates the string with CoTaskMemAlloc; we
    // copy it out and free it with the matching allocator immediately.
    let raw = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: non-null and NUL-terminated by contract of the API.
    let text = unsafe { raw.to_string() }.ok();
    // SAFETY: the pointer came from SHGetKnownFolderPath's allocator.
    unsafe { CoTaskMemFree(Some(raw.0 as *const c_void)) };
    text.map(PathBuf::from)
}

/// Runs `ShellExecuteW`'s fill for `file`, mapping its `<= 32` result to an error.
fn shell_execute(verb: PCWSTR, label: &str, file: PCWSTR, params: PCWSTR) -> WinResult<()> {
    // SAFETY: ShellExecuteW only reads the NUL-terminated strings; no out-params.
    let result = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            verb,
            file,
            params,
            PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if result.0 as usize <= 32 {
        return Err(format!(
            "ShellExecuteW({label}) returned {}",
            result.0 as usize
        ));
    }
    Ok(())
}

/// Opens a file or folder with its default handler.
pub fn shell_open(path: &std::path::Path) -> WinResult<()> {
    let target = HSTRING::from(path.as_os_str());
    shell_execute(
        windows::core::w!("open"),
        "open",
        PCWSTR(target.as_ptr()),
        PCWSTR::null(),
    )
}

/// Opens a file with its registered editor (`ShellExecuteW` verb `edit`).
pub fn shell_edit(path: &std::path::Path) -> WinResult<()> {
    let target = HSTRING::from(path.as_os_str());
    shell_execute(
        windows::core::w!("edit"),
        "edit",
        PCWSTR(target.as_ptr()),
        PCWSTR::null(),
    )
}

/// Starts a program with one file argument, detached.
pub fn launch(program: &str, path: &std::path::Path) -> WinResult<()> {
    let mut command = std::process::Command::new(program);
    command.arg(path);
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("start {program}: {error}"))
}

/// Opens Explorer with the file selected.
pub fn reveal_in_explorer(path: &std::path::Path) -> WinResult<()> {
    let arg = format!("/select,\"{}\"", path.display());
    let file = HSTRING::from("explorer.exe");
    let params = HSTRING::from(arg);
    shell_execute(
        PCWSTR::null(),
        "explorer",
        PCWSTR(file.as_ptr()),
        PCWSTR(params.as_ptr()),
    )
}

/// Moves files to the recycle bin. Explorer does the work, so the call must not
/// run on the UI thread for large sets; the caller uses a worker.
pub fn recycle_files(paths: &[PathBuf]) -> WinResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut from = String::new();
    for path in paths {
        from.push_str(&path.to_string_lossy());
        from.push('\0');
    }
    from.push('\0');
    let from_wide = wide(&from);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from_wide.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (windows::Win32::UI::Shell::FOF_ALLOWUNDO.0
            | windows::Win32::UI::Shell::FOF_NOCONFIRMATION.0
            | windows::Win32::UI::Shell::FOF_SILENT.0
            | windows::Win32::UI::Shell::FOF_NOERRORUI.0) as u16,
        fAnyOperationsAborted: BOOL::from(false),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    // SAFETY: `op` and the double-NUL-terminated `from_wide` stay alive for the
    // synchronous call; no pointers are retained.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(format!("SHFileOperationW returned {code}"));
    }
    Ok(())
}

fn run_key(access: u32) -> WinResult<HKEY> {
    let mut key = HKEY::default();
    // SAFETY: the pre-defined root and a NUL-terminated subkey; `key` is written
    // on success and closed by the caller.
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            Some(0),
            windows::Win32::System::Registry::REG_SAM_FLAGS(access),
            &mut key,
        )
    };
    if result.is_err() {
        return Err(format!("RegOpenKeyExW: {result:?}"));
    }
    Ok(key)
}

/// Whether Pegline is registered to start with Windows.
pub fn autostart_enabled() -> bool {
    let mut buffer = [0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    let mut kind = REG_VALUE_TYPE::default();
    // SAFETY: the out-buffer is stack-allocated with its byte size passed in.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            windows::Win32::System::Registry::RRF_RT_REG_SZ,
            Some(&mut kind),
            Some(buffer.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        )
    };
    result == windows::Win32::Foundation::ERROR_SUCCESS && size > 2
}

/// Adds or removes the `HKCU\...\Run` entry. Uses the running executable's path.
pub fn set_autostart(enabled: bool) -> WinResult<()> {
    let key = run_key(KEY_SET_VALUE.0)?;
    let result = if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let quoted = format!("\"{}\"", exe.display());
        let data = wide(&quoted);
        // SAFETY: `key` is open for writing; the value data is a live UTF-16
        // buffer and the byte length counts the terminating NUL.
        unsafe {
            RegSetValueExW(
                key,
                RUN_VALUE,
                Some(0),
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    data.as_ptr() as *const u8,
                    data.len() * 2,
                )),
            )
        }
    } else {
        // SAFETY: `key` is open for writing; deleting a missing value is fine.
        unsafe { RegDeleteValueW(key, RUN_VALUE) }
    };
    // SAFETY: the key came from RegOpenKeyExW/RegCreateKeyExW.
    unsafe {
        let _ = RegCloseKey(key);
    }
    if result.is_err() {
        return Err(format!("autostart write: {result:?}"));
    }
    Ok(())
}

/// Makes the window topmost without activating it.
pub fn set_topmost(hwnd: HWND) {
    // SAFETY: the handle belongs to this process; no size/move flags.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub fn show_no_activate(hwnd: HWND) {
    // SAFETY: showing a window we own.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

pub fn hide_window(hwnd: HWND) {
    // SAFETY: hiding a window we own.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Enables or disables cross-process click-through.
///
/// Both `WS_EX_TRANSPARENT` and `WS_EX_LAYERED` are required on Windows 11 (M0
/// finding); `WS_EX_LAYERED` is only an input flag here, there is no redirection
/// bitmap and no `UpdateLayeredWindow`. `SWP_FRAMECHANGED` makes the hit test
/// pick the change up immediately.
pub fn set_click_through(hwnd: HWND, enabled: bool) {
    // SAFETY: reading and writing the extended style of our own window.
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let flags = WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
        let updated = if enabled {
            current | flags
        } else {
            current & !flags
        };
        if updated != current {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated as isize);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// Places a window in device pixels without activating it.
pub fn place_window(hwnd: HWND, rect: RectI, topmost: bool) {
    // SAFETY: moving a window we own; the handle is valid for the process life.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            if topmost { Some(HWND_TOPMOST) } else { None },
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOACTIVATE,
        );
    }
}

/// Window size in device pixels as the OS sees it.
pub fn window_rect(hwnd: HWND) -> Option<RectI> {
    let mut rect = RECT::default();
    // SAFETY: GetWindowRect writes one RECT.
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return None;
    }
    Some(rect_from_win32(&rect))
}

/// The window's effective DPI, clamped to at least 96, so consumers need no
/// further clamp.
pub fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: pure query; 0 is not possible for a valid window, but clamp anyway.
    (unsafe { GetDpiForWindow(hwnd) }).max(96)
}

/// Standard icon sizes, in device pixels, for the current DPI.
pub fn small_icon_size() -> i32 {
    // SAFETY: metric query.
    unsafe { GetSystemMetrics(SM_CXSMICON).max(16) }
}

/// Loads icon resource 1 (see `assets/pegline.rc`) at the requested size.
#[allow(clippy::manual_dangling_ptr)]
pub fn load_app_icon(size: i32) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    // SAFETY: the module handle is this process; resource 1 is embedded by
    // build.rs and `LoadImageW` returns null on failure.
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let icon = unsafe {
        windows::Win32::UI::WindowsAndMessaging::LoadImageW(
            Some(windows::Win32::Foundation::HINSTANCE(instance.0)),
            // SAFETY: MAKEINTRESOURCE(1): the integer is the resource id.
            #[allow(clippy::manual_dangling_ptr)]
            PCWSTR(1 as *const u16),
            windows::Win32::UI::WindowsAndMessaging::IMAGE_ICON,
            size,
            size,
            windows::Win32::UI::WindowsAndMessaging::LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    Some(windows::Win32::UI::WindowsAndMessaging::HICON(icon.0))
}

/// `GetSystemMetrics` convenience for the virtual desktop.
pub fn virtual_screen() -> RectI {
    // SAFETY: metric queries.
    unsafe {
        RectI::new(
            GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_XVIRTUALSCREEN),
            GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_YVIRTUALSCREEN),
            GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_XVIRTUALSCREEN)
                + GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXVIRTUALSCREEN),
            GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_YVIRTUALSCREEN)
                + GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYVIRTUALSCREEN),
        )
    }
}

/// QueryPerformanceCounter frequency, cached after the first call.
pub fn qpc_frequency() -> f64 {
    use std::sync::OnceLock;
    static FREQUENCY: OnceLock<f64> = OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut frequency = 0i64;
        // SAFETY: writes one LARGE_INTEGER.
        unsafe {
            let _ = QueryPerformanceFrequency(&mut frequency);
        }
        if frequency <= 0 {
            1.0
        } else {
            frequency as f64
        }
    })
}

/// Monotonic seconds since boot, from the high-resolution counter.
pub fn now_seconds() -> f64 {
    let mut ticks = 0i64;
    // SAFETY: writes one LARGE_INTEGER.
    unsafe {
        let _ = QueryPerformanceCounter(&mut ticks);
    }
    ticks as f64 / qpc_frequency()
}

/// The local wall clock as `(year, month, day, hour, minute, second)`.
/// File names use local time, exactly like the WPF version, so a screenshot
/// taken at 18:04 in Shanghai reads `18:04` in Explorer rather than UTC.
pub fn local_time_parts() -> (i32, u32, u32, u32, u32, u32) {
    // SAFETY: GetLocalTime takes no parameters and returns the local clock.
    let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (
        time.wYear as i32,
        time.wMonth as u32,
        time.wDay as u32,
        time.wHour as u32,
        time.wMinute as u32,
        time.wSecond as u32,
    )
}

/// Builds the `CF_HDROP` payload for one file: a `DROPFILES` header with
/// `fWide = TRUE`, the path in UTF-16, and the list's double NUL terminator.
///
/// The bytes are written by field offset instead of casting the struct, so no
/// padding byte is copied out of uninitialised memory.
pub(crate) fn dropfiles_payload(file: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    let units: Vec<u16> = file.as_os_str().encode_wide().collect();
    let header_len = std::mem::size_of::<DROPFILES>();
    let mut bytes = vec![0u8; header_len + (units.len() + 2) * 2];

    let files_offset = header_len as u32;
    let offset = std::mem::offset_of!(DROPFILES, pFiles);
    bytes[offset..offset + 4].copy_from_slice(&files_offset.to_le_bytes());
    let offset = std::mem::offset_of!(DROPFILES, fWide);
    bytes[offset..offset + 4].copy_from_slice(&1i32.to_le_bytes());
    for (index, unit) in units.iter().enumerate() {
        let offset = header_len + index * 2;
        bytes[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
    }
    // The tail (the path's NUL plus the list's second NUL) is already zero.
    bytes
}

// ---- input method ----------------------------------------------------------

/// Reads one composition string from the window's input context.
pub fn ime_string(hwnd: HWND, flag: IME_COMPOSITION_STRING) -> Option<String> {
    // SAFETY: the context belongs to our window and is released below.
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.0.is_null() {
            return None;
        }
        let length = ImmGetCompositionStringW(context, flag, None, 0);
        if length <= 0 {
            let _ = ImmReleaseContext(hwnd, context);
            return Some(String::new());
        }
        let mut buffer = vec![0u16; length as usize / 2];
        let read = ImmGetCompositionStringW(
            context,
            flag,
            Some(buffer.as_mut_ptr() as *mut c_void),
            length as u32,
        );
        let _ = ImmReleaseContext(hwnd, context);
        if read <= 0 {
            return Some(String::new());
        }
        buffer.truncate(read as usize / 2);
        Some(String::from_utf16_lossy(&buffer))
    }
}

/// Creates and associates an IME context for `hwnd`, opening it so the active
/// input method composes instead of passing Latin keys. Returns the raw `HIMC`.
pub fn ime_attach(hwnd: HWND) -> Option<isize> {
    // SAFETY: our window and a fresh context owned by this thread.
    let ime = unsafe { ImmCreateContext() };
    if ime.0.is_null() {
        return None;
    }
    // SAFETY: the HWND is ours; the returned previous context is not owned by
    // us and is ignored.
    unsafe {
        let _ = ImmAssociateContext(hwnd, ime);
        let _ = ImmSetOpenStatus(ime, true);
    }
    Some(ime.0 as isize)
}

/// Disassociates and destroys a context created by `ime_attach`.
pub fn ime_detach(hwnd: HWND, raw: isize) {
    if raw == 0 {
        return;
    }
    let context = HIMC(raw as *mut c_void);
    // SAFETY: the HWND is still valid during WM_DESTROY and the context was
    // created by us in `open`.
    unsafe {
        let _ = ImmAssociateContext(hwnd, HIMC(std::ptr::null_mut()));
        let _ = ImmDestroyContext(context);
    }
}

/// Points the input method at `caret` (client pixels) and, when given, at the
/// candidate anchor.
///
/// `COMPOSITIONFORM` gets the insertion point, so input methods that still draw
/// their own composition window put it at the caret instead of at a box corner.
/// `CANDIDATEFORM` gets the bottom of the text box, so the candidate list opens
/// under the line instead of on top of the glyphs. A negative coordinate means
/// "no anchor" and falls back to the caret.
pub fn ime_position(hwnd: HWND, caret: (i32, i32), candidate: Option<(i32, i32)>) {
    let (x, y) = caret;
    if x < 0 || y < 0 {
        return;
    }
    // SAFETY: our own window; the returned HIMC is released below.
    let context = unsafe { ImmGetContext(hwnd) };
    if context.0.is_null() {
        return;
    }
    let (candidate_x, candidate_y) = candidate.unwrap_or(caret);
    let composition = COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: POINT { x, y },
        rcArea: RECT::default(),
    };
    let candidate = CANDIDATEFORM {
        dwIndex: 0,
        dwStyle: CFS_CANDIDATEPOS,
        ptCurrentPos: POINT {
            x: if candidate_x < 0 { x } else { candidate_x },
            y: if candidate_y < 0 { y } else { candidate_y },
        },
        rcArea: RECT::default(),
    };
    // SAFETY: both forms are live for the calls; the HIMC came from
    // ImmGetContext and is released with the matching HWND.
    unsafe {
        let _ = ImmSetCompositionWindow(context, &composition);
        let _ = ImmSetCandidateWindow(context, &candidate);
        let _ = ImmReleaseContext(hwnd, context);
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    /// Manual integration check: touches `HKCU\...\Run`, so it is ignored in
    /// the default test run.
    #[test]
    #[ignore = "writes the user's Run key; run with --ignored"]
    fn autostart_round_trip() {
        let before = autostart_enabled();
        assert!(set_autostart(true).is_ok());
        assert!(autostart_enabled());
        assert!(set_autostart(false).is_ok());
        assert!(!autostart_enabled());
        if before {
            assert!(set_autostart(true).is_ok());
        }
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    fn monitor(handle: usize, width: i32, dpi: u32) -> Monitor {
        let bounds = RectI::new(0, 0, width, 1080);
        Monitor {
            handle: HMONITOR(std::ptr::without_provenance_mut::<core::ffi::c_void>(
                handle,
            )),
            bounds,
            work: RectI::new(0, 0, width, 1040),
            dpi,
            primary: handle == 1,
        }
    }

    #[test]
    fn same_layout_detects_resolution_work_area_and_dpi_changes() {
        let base = monitor(1, 1920, 96);
        assert!(base.same_layout(&monitor(1, 1920, 96)));
        assert!(!base.same_layout(&monitor(2, 1920, 96)));
        assert!(!base.same_layout(&monitor(1, 2560, 96)));
        assert!(!base.same_layout(&monitor(1, 1920, 144)));
        let mut work = base;
        work.work = RectI::new(0, 0, 1920, 1000);
        assert!(!base.same_layout(&work));
    }
}
