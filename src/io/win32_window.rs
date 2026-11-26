use std::mem::size_of;

use windows::Win32::Foundation::{HWND, POINT, RECT, S_FALSE, S_OK};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_ERROR, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GWL_EXSTYLE, GetCursorPos, GetWindowLongW,
    GetWindowRect, HWND_TOPMOST, IsIconic, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowLongW, SetWindowPos, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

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

/// Configures the floating Mini-View window as `HWND_TOPMOST` + `WS_EX_TOOLWINDOW`
/// so it stays cleanly above other apps without cluttering Alt+Tab.
pub fn configure_mini_window(hwnd_raw: isize) -> Result<(), Win32WindowError> {
    if hwnd_raw == 0 {
        return Err(Win32WindowError::InvalidHwnd);
    }
    let hwnd = HWND(hwnd_raw as *mut _);

    // SAFETY: `hwnd` is a valid window handle owned by this process.
    unsafe {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let next_style = (ex_style | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32);
        SetWindowLongW(hwnd, GWL_EXSTYLE, next_style);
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

/// Moves and resizes `hwnd_raw` to `rect` in physical pixels without changing Z-order or focus.
pub fn set_window_bounds(hwnd_raw: isize, rect: PhysicalRect) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    // SAFETY: `hwnd` is a valid window handle owned by this process.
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
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    // SAFETY: `hwnd` is a valid window handle owned by this thread.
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
    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    // SAFETY: `hwnd` is checked non-null and owned by this process.
    unsafe { IsIconic(hwnd).as_bool() }
}

pub fn flash_taskbar_icon(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let info = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: HWND(hwnd_raw as *mut _),
        dwFlags: FLASHW_TRAY,
        uCount: 3,
        dwTimeout: 0,
    };
    // SAFETY: `info` is initialized on the stack with `cbSize`.
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

pub fn get_window_rect(hwnd_raw: isize) -> Option<PhysicalRect> {
    if hwnd_raw == 0 {
        return None;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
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
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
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
}

impl ComStaGuard {
    pub fn init() -> Self {
        // SAFETY: `CoInitializeEx` initializes COM STA for the calling thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            should_uninit: hr == S_OK || hr == S_FALSE,
        }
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
pub struct TaskbarProgress {
    list: ITaskbarList3,
    _com: ComStaGuard,
}

impl TaskbarProgress {
    pub fn new() -> Result<Self, Win32WindowError> {
        let com = ComStaGuard::init();
        // SAFETY: Instantiates the standard shell `TaskbarList` COM object on an initialized STA thread.
        unsafe {
            let list: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            list.HrInit()?;
            Ok(Self { list, _com: com })
        }
    }

    pub fn set_state(&self, hwnd_raw: isize, state: TaskbarProgressState) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut _);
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
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut _);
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
}

impl SleepInhibitor {
    pub fn new() -> Self {
        Self { active: false }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn set_active(&mut self, should_inhibit: bool) {
        if self.active == should_inhibit {
            return;
        }
        let flags = if should_inhibit {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: `SetThreadExecutionState` updates only the calling thread's power-request flags.
        let previous = unsafe { SetThreadExecutionState(flags) };
        // WHY: A zero return means the call failed; keep `active` unchanged so `is_active` stays
        // truthful and the next `set_active` call retries instead of early-returning.
        if previous.0 != 0 {
            self.active = should_inhibit;
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.set_active(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
