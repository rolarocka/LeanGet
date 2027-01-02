use std::mem::size_of;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOT_ALL_ASSIGNED, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LUID, POINT,
    RECT, S_FALSE, S_OK, SetLastError,
};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromRect,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetSuspendState, SetThreadExecutionState,
};
use windows::Win32::System::Shutdown::{
    EWX_POWEROFF, EWX_SHUTDOWN, ExitWindowsEx, SHTDN_REASON_MAJOR_APPLICATION,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{
    ITaskbarList3, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY, QUNS_NOT_PRESENT,
    QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState, TBPF_ERROR,
    TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GWL_EXSTYLE, GetClientRect, GetCursorPos,
    GetWindowLongW, GetWindowRect, HWND_TOPMOST, IsIconic, IsWindow, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowLongW, SetWindowPos,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

use crate::config::MiniBackdrop;

/// Strong newtype for physical device pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalPoint {
    pub x: i32,
    pub y: i32,
}

/// Strong newtype for DPI-independent logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalPoint {
    pub x: f32,
    pub y: f32,
}

/// Strong newtype for physical Win32 screen rectangles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PhysicalRect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Win32WindowError {
    #[error("Win32 error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("invalid HWND")]
    InvalidHwnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarProgressState {
    NoProgress,
    Normal,
    Paused,
    Error,
}

/// Pure work-area clamping helper so mini-views never open off-screen after monitor unplug/DPI change.
pub fn clamp_rect_to_work_area(rect: PhysicalRect, work: PhysicalRect) -> PhysicalRect {
    let w = rect.width().min(work.width());
    let h = rect.height().min(work.height());

    let max_left = (work.right - w).max(work.left);
    let max_top = (work.bottom - h).max(work.top);

    let left = rect.left.clamp(work.left, max_left);
    let top = rect.top.clamp(work.top, max_top);

    PhysicalRect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Snaps `rect` to nearby work-area edges within `threshold_px`, then clamps to work area.
pub fn snap_rect_to_work_area_edges(
    rect: PhysicalRect,
    work: PhysicalRect,
    threshold_px: i32,
) -> PhysicalRect {
    let mut clamped = clamp_rect_to_work_area(rect, work);
    let w = clamped.width();
    let h = clamped.height();
    let t = threshold_px.max(0);

    if (clamped.left - work.left).abs() <= t {
        clamped.left = work.left;
        clamped.right = clamped.left + w;
    } else if (work.right - clamped.right).abs() <= t {
        clamped.right = work.right;
        clamped.left = (clamped.right - w).max(work.left);
    }

    if (clamped.top - work.top).abs() <= t {
        clamped.top = work.top;
        clamped.bottom = clamped.top + h;
    } else if (work.bottom - clamped.bottom).abs() <= t {
        clamped.bottom = work.bottom;
        clamped.top = (clamped.bottom - h).max(work.top);
    }

    clamped
}

/// Clamps and magnetically snaps `rect` to the nearest monitor work area edges.
pub fn snap_to_nearest_monitor_edges(rect: PhysicalRect, threshold_px: i32) -> PhysicalRect {
    let win_rect = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };

    // SAFETY: `win_rect` is a valid stack `RECT` and `MONITORINFO` has `cbSize` initialized.
    unsafe {
        let monitor = MonitorFromRect(&win_rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let work = PhysicalRect {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            };
            return snap_rect_to_work_area_edges(rect, work, threshold_px);
        }
    }
    rect
}

/// Clamps `rect` to the work area of the nearest active monitor (`MONITOR_DEFAULTTONEAREST`).
pub fn clamp_to_nearest_monitor(rect: PhysicalRect) -> PhysicalRect {
    let win_rect = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };

    // SAFETY: `win_rect` is a valid stack `RECT` and `MONITORINFO` has `cbSize` initialized.
    unsafe {
        let monitor = MonitorFromRect(&win_rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let work = PhysicalRect {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            };
            return clamp_rect_to_work_area(rect, work);
        }
    }
    rect
}

/// Work area of the monitor under `point` (`MONITOR_DEFAULTTONEAREST`).
pub fn work_area_for_point(point: PhysicalPoint) -> Option<PhysicalRect> {
    let win_point = POINT {
        x: point.x,
        y: point.y,
    };
    // SAFETY: `win_point` is a valid stack `POINT` and `info` has `cbSize` initialized.
    unsafe {
        let monitor = MonitorFromPoint(win_point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(PhysicalRect {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            })
    }
}

/// Clamps `rect` to the work area of the monitor under `point`. Dragging anchors the clamp to
/// the cursor: the cursor cannot leave the desktop, so the window stays reachable even while
/// crossing between monitors.
pub fn clamp_rect_to_monitor_at_point(rect: PhysicalRect, point: PhysicalPoint) -> PhysicalRect {
    work_area_for_point(point).map_or(rect, |work| clamp_rect_to_work_area(rect, work))
}

/// Configures the floating Mini-View window as `HWND_TOPMOST` + `WS_EX_TOOLWINDOW`
/// so it stays cleanly above other apps without cluttering Alt+Tab.
/// Validates a caller-supplied raw HWND: nonzero and still a real window.
/// `IsWindow`-validated at check time only — callers must supply a
/// just-obtained own-process HWND, never a stored or foreign one. A recycled
/// handle value must never receive style/capture/flash calls.
pub(crate) fn checked_hwnd(hwnd_raw: isize) -> Option<HWND> {
    if hwnd_raw == 0 {
        return None;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    // SAFETY: IsWindow only queries validity; nothing is dereferenced.
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        Some(hwnd)
    } else {
        None
    }
}

pub fn configure_mini_window(hwnd_raw: isize) -> Result<(), Win32WindowError> {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return Err(Win32WindowError::InvalidHwnd);
    };

    // SAFETY: `hwnd` is IsWindow-validated at check time; callers must supply a
    // just-obtained own-process HWND.
    unsafe {
        // A 0 result is ambiguous (valid 0 value vs failure): clear last-error
        // first and treat 0-with-error as the failure it is.
        SetLastError(ERROR_SUCCESS);
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if ex_style == 0 && GetLastError() != ERROR_SUCCESS {
            return Err(Win32WindowError::Win32(windows::core::Error::from_win32()));
        }
        let next_style = (ex_style | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32);
        SetLastError(ERROR_SUCCESS);
        if SetWindowLongW(hwnd, GWL_EXSTYLE, next_style) == 0 && GetLastError() != ERROR_SUCCESS {
            return Err(Win32WindowError::Win32(windows::core::Error::from_win32()));
        }
        // Match Windows 11 rounded corners (`DWMWCP_ROUND`) with MiniView's `.rounded(px(8.0))`.
        let corner_pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner_pref).cast(),
            size_of::<u32>() as u32,
        );
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )?;
    }
    Ok(())
}

/// Applies Windows 11 DWM backdrop material (`None`, `Acrylic`, `Mica`) on supported builds.
pub fn apply_window_backdrop(hwnd_raw: isize, backdrop: MiniBackdrop) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    let material = match backdrop {
        MiniBackdrop::None => DWMSBT_NONE,
        MiniBackdrop::Mica => DWMSBT_MAINWINDOW,
        MiniBackdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
    };
    // SAFETY: `hwnd` is a valid top-level window handle and `material` is a stack `DWM_SYSTEMBACKDROP_TYPE`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const material).cast(),
            size_of::<u32>() as u32,
        );
    }
}

/// Tells DWM whether the window frame (title bar, Mica tint) should render dark.
pub fn set_immersive_dark_mode(hwnd_raw: isize, dark: bool) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    let value = windows::core::BOOL::from(dark);
    // SAFETY: `hwnd` is a valid top-level window handle and `value` is a stack `BOOL`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const value).cast(),
            size_of::<windows::core::BOOL>() as u32,
        );
    }
}

/// Extends the DWM frame over the whole client area (`true`) so a system backdrop can render
/// behind transparent client pixels, or restores the default frame (`false`).
pub fn extend_frame_into_client_area(hwnd_raw: isize, extend: bool) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    let m = if extend { -1 } else { 0 };
    let margins = windows::Win32::UI::Controls::MARGINS {
        cxLeftWidth: m,
        cxRightWidth: m,
        cyTopHeight: m,
        cyBottomHeight: m,
    };
    // SAFETY: `hwnd` is a valid top-level window handle and `margins` is a stack `MARGINS`.
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

/// Converts the DWM `AccentColor` registry DWORD (`0xAABBGGRR`) to `0xRRGGBB`.
pub fn dwm_accent_abgr_to_rgb(abgr: u32) -> u32 {
    let r = abgr & 0xff;
    let g = (abgr >> 8) & 0xff;
    let b = (abgr >> 16) & 0xff;
    (r << 16) | (g << 8) | b
}

/// Registry keys behind `read_windows_accent_rgb` and `read_system_dark_mode`. A change watcher
/// per key bumps these revisions, so the UI can refresh on the OS event instead of polling the
/// registry from render frames.
static THEME_REGISTRY_WATCHERS: Once = Once::new();
static DARK_MODE_REVISION: AtomicU64 = AtomicU64::new(0);
static ACCENT_REVISION: AtomicU64 = AtomicU64::new(0);

/// Monotonic counter bumped whenever `AppsUseLightTheme` changes.
pub fn system_dark_mode_revision() -> u64 {
    THEME_REGISTRY_WATCHERS.call_once(spawn_theme_registry_watchers);
    DARK_MODE_REVISION.load(Ordering::Acquire)
}

/// Monotonic counter bumped whenever the DWM `AccentColor` changes.
pub fn windows_accent_revision() -> u64 {
    THEME_REGISTRY_WATCHERS.call_once(spawn_theme_registry_watchers);
    ACCENT_REVISION.load(Ordering::Acquire)
}

fn spawn_theme_registry_watchers() {
    spawn_registry_watcher(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        &DARK_MODE_REVISION,
        "leanget-theme-dark-mode",
    );
    spawn_registry_watcher(
        r"Software\Microsoft\Windows\DWM",
        &ACCENT_REVISION,
        "leanget-theme-accent",
    );
}

fn spawn_registry_watcher(
    subkey: &'static str,
    revision: &'static AtomicU64,
    thread_name: &'static str,
) {
    let _ = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || watch_registry_key(subkey, revision));
}

/// Blocks on `RegNotifyChangeKeyValue` for one key and bumps `revision` on every change. The
/// thread owns its key/event handles for the process lifetime; a setup failure simply leaves the
/// cache on its fallback TTL.
fn watch_registry_key(subkey: &'static str, revision: &'static AtomicU64) {
    use windows::Win32::Foundation::{ERROR_SUCCESS, WAIT_OBJECT_0};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RegNotifyChangeKeyValue,
        RegOpenKeyExW,
    };
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::PCWSTR;

    let wide_subkey = windows::core::HSTRING::from(subkey);
    let mut hkey = Default::default();
    // SAFETY: `wide_subkey` is a NUL-terminated UTF-16 key path and `hkey` is a valid out pointer.
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &wide_subkey, None, KEY_NOTIFY, &mut hkey) };
    if status != ERROR_SUCCESS {
        return;
    }
    // SAFETY: creates an unnamed auto-reset event; the returned handle is owned here.
    let event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(handle) => handle,
        Err(_) => {
            // SAFETY: `hkey` was opened by `RegOpenKeyExW` above and is owned by this thread.
            unsafe {
                let _ = windows::Win32::System::Registry::RegCloseKey(hkey);
            }
            return;
        }
    };
    loop {
        // SAFETY: `hkey` is an open key and `event` is a valid auto-reset event owned here.
        let notify = unsafe {
            RegNotifyChangeKeyValue(hkey, false, REG_NOTIFY_CHANGE_LAST_SET, Some(event), true)
        };
        if notify != ERROR_SUCCESS {
            break;
        }
        // SAFETY: `event` is a valid event handle; INFINITE waits until the key changes.
        let waited = unsafe { WaitForSingleObject(event, INFINITE) };
        if waited != WAIT_OBJECT_0 {
            break;
        }
        revision.fetch_add(1, Ordering::Release);
    }
    // SAFETY: both handles were created/opened above and are owned by this thread.
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(event);
        let _ = windows::Win32::System::Registry::RegCloseKey(hkey);
    }
}

/// Reads the user's Windows accent colour as `0xRRGGBB`; `None` if the value is missing.
pub fn read_windows_accent_rgb() -> Option<u32> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;

    let mut value: u32 = 0;
    let mut size_bytes: u32 = size_of::<u32>() as u32;
    // SAFETY: `value` and `size_bytes` are valid stack locals sized for `REG_DWORD`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\DWM"),
            w!("AccentColor"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size_bytes),
        )
    };
    (status == ERROR_SUCCESS).then(|| dwm_accent_abgr_to_rgb(value))
}

/// Reads Windows `AppsUseLightTheme` from `HKCU` and returns `true` when Dark Mode is active.
/// `true` is also returned when the value cannot be read, matching the previous UI default.
pub fn read_system_dark_mode() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;

    let mut value: u32 = 0;
    let mut size_bytes: u32 = size_of::<u32>() as u32;
    // SAFETY: `value` and `size_bytes` are valid stack locals sized for `REG_DWORD`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size_bytes),
        )
    };

    if status == ERROR_SUCCESS {
        value == 0
    } else {
        true
    }
}

/// Returns current local wall-clock hour (`0..=23`) using Windows `GetLocalTime`.
pub fn current_local_hour() -> u8 {
    // SAFETY: `GetLocalTime` returns a populated `SYSTEMTIME` value.
    let st = unsafe { GetLocalTime() };
    (st.wHour % 24) as u8
}

struct OwnedTokenHandle(HANDLE);

impl Drop for OwnedTokenHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened by `OpenProcessToken`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Tells GPUI to build its next platform without DirectComposition (it reads this variable in
/// `WindowsPlatform::new`).
pub fn disable_direct_composition() {
    // SAFETY: `set_var` is only unsound where another thread can read the environment without
    // synchronization. LeanGet builds for Windows only, where the standard library documents it
    // as safe in multithreaded programs: reads and writes go through the Win32 environment API.
    // The sole caller is the composition-retry path in `main`, after the first GPUI session
    // failed to open its window; the Tokio runtime and tray thread may already be running,
    // which the Windows environment API tolerates.
    unsafe {
        std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1");
    }
}

/// Enables `SeShutdownPrivilege` on the current process token. Windows requires it for
/// `ExitWindowsEx`, and some configurations also require it for `SetSuspendState`.
fn enable_shutdown_privilege() -> Result<(), Win32WindowError> {
    // SAFETY: Opens the current process token, looks up `SeShutdownPrivilege`, and enables it.
    // The owned token handle closes on drop.
    unsafe {
        let mut raw_token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut raw_token,
        )?;
        let token = OwnedTokenHandle(raw_token);

        let mut luid = LUID::default();
        LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid)?;
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // Clear first: a stale ERROR_NOT_ALL_ASSIGNED from an earlier call on
        // this thread must not decide the check below.
        SetLastError(ERROR_SUCCESS);
        AdjustTokenPrivileges(token.0, false, Some(&tp), 0, None, None)?;
        // The call also succeeds when the token does not hold the privilege at all.
        if GetLastError() == ERROR_NOT_ALL_ASSIGNED {
            return Err(Win32WindowError::Win32(windows::core::Error::from_win32()));
        }
        Ok(())
    }
}

/// Requests Windows system sleep (`SetSuspendState`). Enables `SeShutdownPrivilege` first so
/// sleep/hibernate follows the same token rules as shutdown.
pub fn sleep_system() -> Result<(), Win32WindowError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("sleep-system") {
        return Ok(());
    }
    enable_shutdown_privilege()?;
    // SAFETY: Suspends the system to sleep when user-triggered power action fires.
    let ok = unsafe { SetSuspendState(false, false, false) };
    if ok {
        Ok(())
    } else {
        Err(Win32WindowError::Win32(windows::core::Error::from_win32()))
    }
}

/// Enables `SeShutdownPrivilege` and requests system power-off.
pub fn shutdown_system() -> Result<(), Win32WindowError> {
    #[cfg(feature = "chaos-hook")]
    if crate::chaos_hook::block_tabu("shutdown-system") {
        return Ok(());
    }
    enable_shutdown_privilege()?;
    // SAFETY: The privilege required by `ExitWindowsEx` is enabled above.
    unsafe {
        ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF, SHTDN_REASON_MAJOR_APPLICATION)?;
    }
    Ok(())
}

/// Moves and resizes `hwnd_raw` to `rect` in physical pixels without changing Z-order or focus.
pub fn set_window_bounds(hwnd_raw: isize, rect: PhysicalRect) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    // SAFETY: `hwnd` is IsWindow-validated at check time; callers must supply a
    // just-obtained own-process HWND.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            rect.width().max(1),
            rect.height().max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Returns the current physical screen cursor position.
pub fn get_cursor_pos() -> Option<PhysicalPoint> {
    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid stack `POINT`.
    let ok = unsafe { GetCursorPos(&mut pt).is_ok() };
    ok.then_some(PhysicalPoint { x: pt.x, y: pt.y })
}

pub fn set_capture(hwnd_raw: isize) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    // SAFETY: `hwnd` is IsWindow-validated at check time; callers must supply a
    // just-obtained own-process HWND (SetCapture only captures for the calling thread).
    unsafe {
        let _ = SetCapture(hwnd);
    }
}

pub fn release_capture() {
    // SAFETY: Releases mouse capture held by the current thread.
    unsafe {
        let _ = ReleaseCapture();
    }
}

pub fn is_window_minimized(hwnd_raw: isize) -> bool {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return false;
    };
    // SAFETY: `hwnd` is IsWindow-validated at check time; callers must supply a
    // just-obtained own-process HWND.
    unsafe { IsIconic(hwnd).as_bool() }
}

pub fn flash_taskbar_icon(hwnd_raw: isize) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    let info = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd,
        dwFlags: FLASHW_TRAY,
        uCount: 3,
        dwTimeout: 0,
    };
    // SAFETY: `info` is initialized on the stack with `cbSize`.
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

/// Non-client (invisible DWM border + frame) size in physical pixels, computed from a
/// `GetWindowRect` / `GetClientRect` pair measured at the same DPI.
pub fn window_frame_inset(window_rect: PhysicalRect, client_rect: PhysicalRect) -> (i32, i32) {
    (
        (window_rect.width() - client_rect.width()).max(0),
        (window_rect.height() - client_rect.height()).max(0),
    )
}

/// Measures the physical non-client frame inset (`GetWindowRect` minus `GetClientRect`) for
/// `hwnd_raw` so both rects share the window's current DPI instead of mixing scales.
pub fn get_window_frame_inset(hwnd_raw: isize) -> Option<(i32, i32)> {
    let hwnd = checked_hwnd(hwnd_raw)?;
    let mut wr = RECT::default();
    let mut cr = RECT::default();
    // SAFETY: `hwnd` is validated above and `wr`/`cr` are valid stack `RECT` values.
    let ok =
        unsafe { GetWindowRect(hwnd, &mut wr).is_ok() && GetClientRect(hwnd, &mut cr).is_ok() };
    ok.then(|| {
        window_frame_inset(
            PhysicalRect {
                left: wr.left,
                top: wr.top,
                right: wr.right,
                bottom: wr.bottom,
            },
            PhysicalRect {
                left: cr.left,
                top: cr.top,
                right: cr.right,
                bottom: cr.bottom,
            },
        )
    })
}

pub fn get_window_rect(hwnd_raw: isize) -> Option<PhysicalRect> {
    let hwnd = checked_hwnd(hwnd_raw)?;
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is checked non-null and `rect` is a valid stack `RECT`.
    let ok = unsafe { GetWindowRect(hwnd, &mut rect).is_ok() };
    ok.then_some(PhysicalRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

pub fn set_window_position(hwnd_raw: isize, pos: PhysicalPoint) {
    let Some(hwnd) = checked_hwnd(hwnd_raw) else {
        return;
    };
    // SAFETY: `hwnd` is checked non-null; `SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE` moves only.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            pos.x,
            pos.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );
    }
}

/// RAII guard for apartment-threaded COM initialization (`CoInitializeEx` / `CoUninitialize`).
pub struct ComStaGuard {
    should_uninit: bool,
    // COINIT_APARTMENTTHREADED is per-thread: dropping on another thread would
    // call CoUninitialize there. PhantomData over Rc makes the guard (and
    // TaskbarProgress, which holds one) !Send + !Sync at compile time.
    _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl ComStaGuard {
    /// Initializes COM STA on the calling thread. `Err` (e.g. `RPC_E_CHANGED_MODE` when the
    /// thread already has a different apartment model) propagates so callers never proceed
    /// to `CoCreateInstance` believing the thread is an STA thread (LG-024).
    pub fn init() -> Result<Self, windows::core::Error> {
        // SAFETY: `CoInitializeEx` initializes COM STA for the calling thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        hr.ok()?;
        Ok(Self {
            should_uninit: hr == S_OK || hr == S_FALSE,
            _not_send: std::marker::PhantomData,
        })
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a prior `S_OK` / `S_FALSE` `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Safe wrapper around Windows `ITaskbarList3` for mirroring aggregate progress on the taskbar icon.
///
/// Field declaration order is load-bearing: `list` must drop before `_com` calls
/// `CoUninitialize()` on the owning STA thread.
pub struct TaskbarProgress {
    list: ITaskbarList3,
    _com: ComStaGuard,
}

impl TaskbarProgress {
    pub fn new() -> Result<Self, Win32WindowError> {
        let com = ComStaGuard::init()?;
        // SAFETY: Instantiates the standard shell `TaskbarList` COM object on an initialized STA thread.
        unsafe {
            let list: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            list.HrInit()?;
            Ok(Self { list, _com: com })
        }
    }

    pub fn set_state(&self, hwnd_raw: isize, state: TaskbarProgressState) {
        let Some(hwnd) = checked_hwnd(hwnd_raw) else {
            return;
        };
        let flags = match state {
            TaskbarProgressState::NoProgress => TBPF_NOPROGRESS,
            TaskbarProgressState::Normal => TBPF_NORMAL,
            TaskbarProgressState::Paused => TBPF_PAUSED,
            TaskbarProgressState::Error => TBPF_ERROR,
        };
        // SAFETY: `self.list` is an initialized `ITaskbarList3` on this thread.
        unsafe {
            let _ = self.list.SetProgressState(hwnd, flags);
        }
    }

    pub fn set_value(&self, hwnd_raw: isize, completed: u64, total: u64) {
        let Some(hwnd) = checked_hwnd(hwnd_raw) else {
            return;
        };
        // SAFETY: `self.list` is an initialized `ITaskbarList3` on this thread.
        unsafe {
            let _ = self.list.SetProgressValue(hwnd, completed, total);
        }
    }
}

/// Prevents Windows system sleep while downloads are actively transferring, and deterministically
/// clears the execution-state request when idle or dropped.
#[derive(Default)]
pub struct SleepInhibitor {
    active: bool,
    /// Thread that activated the inhibition. SetThreadExecutionState is
    /// per-thread: a foreign-thread Drop must not "clear" another thread's
    /// flags (the OS clears them when the owner thread exits anyway).
    owner: Option<std::thread::ThreadId>,
}

impl SleepInhibitor {
    pub fn new() -> Self {
        Self {
            active: false,
            owner: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn set_active(&mut self, should_inhibit: bool) {
        if self.active == should_inhibit {
            return;
        }
        if self
            .owner
            .is_some_and(|owner| owner != std::thread::current().id())
        {
            return;
        }
        let flags = if should_inhibit {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: `SetThreadExecutionState` updates only the calling thread's power-request flags.
        // WHY: per MSDN the return value is 0 strictly on failure and the
        // call does not guarantee `SetLastError`, so a zero return is the
        // failure signal by itself (LG-012).
        let previous = unsafe { SetThreadExecutionState(flags) };
        let failed = previous.0 == 0;
        // WHY: on failure keep `active` unchanged so `is_active` stays
        // truthful and the next `set_active` call retries instead of
        // early-returning.
        if !failed {
            self.active = should_inhibit;
            if should_inhibit && self.owner.is_none() {
                self.owner = Some(std::thread::current().id());
            }
            if !should_inhibit {
                self.owner = None;
            }
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        if self
            .owner
            .is_some_and(|owner| owner != std::thread::current().id())
        {
            return;
        }
        self.set_active(false);
    }
}

fn is_dnd_notification_state(state: QUERY_USER_NOTIFICATION_STATE) -> bool {
    matches!(
        state,
        QUNS_BUSY | QUNS_NOT_PRESENT | QUNS_PRESENTATION_MODE | QUNS_RUNNING_D3D_FULL_SCREEN
    )
}

/// Returns `true` when the user is in a fullscreen game, presentation, busy, or absent/locked
/// (`SHQueryUserNotificationState`), so popups and auto-shown overlays do not interrupt.
pub fn is_user_do_not_disturb() -> bool {
    // SAFETY: `SHQueryUserNotificationState` writes a single enum value on the stack.
    let Ok(state) = (unsafe { SHQueryUserNotificationState() }) else {
        return false;
    };
    is_dnd_notification_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamping_to_the_monitor_at_a_point_keeps_the_rect_inside_its_work_area() {
        let point = PhysicalPoint { x: 10, y: 10 };
        let Some(work) = work_area_for_point(point) else {
            return; // Headless CI has no monitor; the pure clamp is covered below.
        };
        let rect = PhysicalRect {
            left: -4000,
            top: -4000,
            right: -3525,
            bottom: -3600,
        };
        let clamped = clamp_rect_to_monitor_at_point(rect, point);
        assert!(clamped.left >= work.left && clamped.top >= work.top);
        assert!(clamped.right <= work.right && clamped.bottom <= work.bottom);
    }

    #[test]
    fn com_sta_guard_init_reports_success_as_result() {
        // LG-024: init failure (e.g. RPC_E_CHANGED_MODE) must surface as Err so callers
        // never proceed to CoCreateInstance on a thread without a COM apartment.
        let guard = ComStaGuard::init();
        assert!(
            guard.is_ok(),
            "STA init on a fresh test thread must succeed"
        );
    }

    #[test]
    fn clamps_offscreen_rect_to_work_area() {
        let work = PhysicalRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let offscreen = PhysicalRect {
            left: 2500,
            top: -120,
            right: 2800,
            bottom: -56,
        };
        let clamped = clamp_rect_to_work_area(offscreen, work);
        assert_eq!(clamped.left, 1620);
        assert_eq!(clamped.right, 1920);
        assert_eq!(clamped.top, 0);
        assert_eq!(clamped.bottom, 64);

        let near_edge = PhysicalRect {
            left: 11,
            top: 966,
            right: 311,
            bottom: 1030,
        };
        let snapped = snap_rect_to_work_area_edges(near_edge, work, 18);
        assert_eq!(snapped.left, 0);
        assert_eq!(snapped.right, 300);
        assert_eq!(snapped.bottom, 1040);
        assert_eq!(snapped.top, 976);
    }

    #[test]
    fn shutdown_privilege_can_be_enabled() {
        // Only enables the privilege (no sleep/shutdown is requested); proves the power hook
        // can acquire `SeShutdownPrivilege` under the current token.
        enable_shutdown_privilege().expect("enable SeShutdownPrivilege");
    }

    #[test]
    fn sleep_inhibitor_toggles_and_clears_on_drop() {
        let mut inhibitor = SleepInhibitor::new();
        assert!(!inhibitor.is_active());
        inhibitor.set_active(true);
        assert!(inhibitor.is_active());
        inhibitor.set_active(false);
        assert!(!inhibitor.is_active());
        inhibitor.set_active(true);
        drop(inhibitor);
    }

    #[test]
    fn window_frame_inset_subtracts_client_size_and_clamps_negative_deltas() {
        let window_rect = PhysicalRect {
            left: 100,
            top: 200,
            right: 416,
            bottom: 300,
        };
        let client_rect = PhysicalRect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 88,
        };
        assert_eq!(window_frame_inset(window_rect, client_rect), (16, 12));

        let smaller_window = PhysicalRect {
            left: 0,
            top: 0,
            right: 280,
            bottom: 80,
        };
        assert_eq!(window_frame_inset(smaller_window, client_rect), (0, 0));
    }

    #[test]
    fn dnd_notification_state_flags_fullscreen_and_busy_only() {
        use windows::Win32::UI::Shell::{QUNS_ACCEPTS_NOTIFICATIONS, QUNS_QUIET_TIME};
        assert!(is_dnd_notification_state(QUNS_BUSY));
        assert!(is_dnd_notification_state(QUNS_RUNNING_D3D_FULL_SCREEN));
        assert!(is_dnd_notification_state(QUNS_PRESENTATION_MODE));
        assert!(is_dnd_notification_state(QUNS_NOT_PRESENT));
        assert!(!is_dnd_notification_state(QUNS_ACCEPTS_NOTIFICATIONS));
        assert!(!is_dnd_notification_state(QUNS_QUIET_TIME));
    }
}
