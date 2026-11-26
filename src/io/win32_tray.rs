use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, GWLP_USERDATA, HICON,
    HWND_MESSAGE, IDI_APPLICATION, LoadIconW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, SetWindowLongPtrW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::io::win32_window::SleepInhibitor;

const TRAY_ICON_ID: u32 = 1;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_UPDATE: u32 = WM_APP + 2;
const WM_TRAY_SHUTDOWN: u32 = WM_APP + 3;
const WM_TRAY_BALLOON: u32 = WM_APP + 4;

const MENU_OPEN_MAIN: usize = 1001;
const MENU_OPEN_MINI: usize = 1002;
const MENU_TOGGLE_PAUSE: usize = 1003;
const MENU_TOGGLE_FOCUS: usize = 1005;
const MENU_QUIT: usize = 1004;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    LeftClick,
    OpenMain,
    OpenMini,
    TogglePauseAll,
    ToggleFocusMode,
    Quit,
}

#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    #[error("failed to spawn tray thread: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("failed to initialize Win32 tray window")]
    InitFailed,
}

struct TrayShared {
    tooltip: Mutex<String>,
    pending_balloon: Mutex<Option<(String, String)>>,
    all_paused: AtomicBool,
    inhibit_sleep: AtomicBool,
    focus_mode: AtomicBool,
    on_event: Box<dyn Fn(TrayEvent) + Send + Sync>,
}

pub struct TrayController {
    hwnd_raw: AtomicIsize,
    shared: Arc<TrayShared>,
    thread: Option<JoinHandle<()>>,
}

impl TrayController {
    pub fn start<F>(initial_tooltip: &str, on_event: F) -> Result<Self, TrayError>
    where
        F: Fn(TrayEvent) + Send + Sync + 'static,
    {
        let shared = Arc::new(TrayShared {
            tooltip: Mutex::new(initial_tooltip.to_string()),
            pending_balloon: Mutex::new(None),
            all_paused: AtomicBool::new(false),
            inhibit_sleep: AtomicBool::new(false),
            focus_mode: AtomicBool::new(false),
            on_event: Box::new(on_event),
        });

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<isize, ()>>(1);
        let thread_shared = Arc::clone(&shared);

        let thread = thread::Builder::new()
            .name("leanget-tray".to_string())
            .spawn(move || run_tray_loop(thread_shared, ready_tx))?;

        let hwnd_raw = ready_rx
            .recv()
            .map_err(|_| TrayError::InitFailed)?
            .map_err(|()| TrayError::InitFailed)?;

        Ok(Self {
            hwnd_raw: AtomicIsize::new(hwnd_raw),
            shared,
            thread: Some(thread),
        })
    }

    pub fn update_status(&self, tooltip: &str, all_paused: bool, inhibit_sleep: bool, focus_mode: bool) {
        self.shared.all_paused.store(all_paused, Ordering::Release);
        self.shared.focus_mode.store(focus_mode, Ordering::Release);
        let prev_inhibit = self.shared.inhibit_sleep.swap(inhibit_sleep, Ordering::AcqRel);
        let tip_changed = if let Ok(mut guard) = self.shared.tooltip.lock() {
            if *guard == tooltip {
                false
            } else {
                *guard = tooltip.to_string();
                true
            }
        } else {
            false
        };
        if !tip_changed && prev_inhibit == inhibit_sleep {
            return;
        }
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            // SAFETY: `hwnd` is the tray thread's live message-only window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_UPDATE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn show_balloon(&self, title: &str, body: &str) {
        if let Ok(mut guard) = self.shared.pending_balloon.lock() {
            *guard = Some((title.to_string(), body.to_string()));
        }
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            // SAFETY: `hwnd` is the tray thread's live message-only window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_BALLOON, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        let raw = self.hwnd_raw.swap(0, Ordering::AcqRel);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            // SAFETY: Posts `WM_TRAY_SHUTDOWN` to tear down the tray window on its owning thread.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_TRAY_SHUTDOWN, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_tray_loop(shared: Arc<TrayShared>, ready_tx: std::sync::mpsc::SyncSender<Result<isize, ()>>) {
    // SAFETY: Registers a message-only Win32 window class and runs a standard `GetMessageW` loop.
    unsafe {
        let hmodule = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("LeanGetTrayMessageWindow");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hmodule.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("LeanGetTray"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hmodule.into()),
            None,
        ) else {
            let _ = ready_tx.send(Err(()));
            return;
        };

        let shared_ptr = Arc::into_raw(Arc::clone(&shared));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared_ptr as isize);

        let icon = load_tray_icon(hmodule.into());
        let tip = shared
            .tooltip
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "LeanGet".to_string());
        let mut nid = build_notify_icon_data(hwnd, icon, &tip);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        let mut sleep_inhibitor = SleepInhibitor::new();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_TRAY_UPDATE {
                sleep_inhibitor.set_active(shared.inhibit_sleep.load(Ordering::Acquire));
            }
            DispatchMessageW(&msg);
        }
        drop(sleep_inhibitor);

        nid.uFlags = NIF_MESSAGE;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);

        // Reclaim the `Arc` stored in `GWLP_USERDATA` directly (HWND may already be destroyed).
        drop(Arc::from_raw(shared_ptr));
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds a valid `Arc::into_raw` pointer for the window's lifetime.
    let shared_opt = unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayShared;
        (!ptr.is_null()).then(|| &*ptr)
    };

    match msg {
        WM_TRAY_CALLBACK => {
            if let Some(shared) = shared_opt {
                let mouse_msg = (lparam.0 as u32) & 0xFFFF;
                if mouse_msg == WM_LBUTTONUP {
                    (shared.on_event)(TrayEvent::LeftClick);
                } else if mouse_msg == WM_RBUTTONUP {
                    show_context_menu(hwnd, shared);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_UPDATE => {
            if let Some(shared) = shared_opt
                && let Ok(tip) = shared.tooltip.lock()
            {
                let mut nid = build_notify_icon_data(hwnd, HICON::default(), &tip);
                nid.uFlags = NIF_TIP;
                // SAFETY: `nid` is initialized on the stack with `cbSize`.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_BALLOON => {
            if let Some(shared) = shared_opt
                && let Ok(mut guard) = shared.pending_balloon.lock()
                && let Some((title, body)) = guard.take()
            {
                let mut nid = build_notify_icon_data(hwnd, HICON::default(), "");
                nid.uFlags = NIF_INFO;
                nid.dwInfoFlags = NIIF_INFO;
                copy_utf16_into(&title, &mut nid.szInfoTitle);
                copy_utf16_into(&body, &mut nid.szInfo);
                // SAFETY: `nid` is initialized on the stack with `cbSize`.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_SHUTDOWN => {
            // SAFETY: `hwnd` is owned by this thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: Ends the tray thread's `GetMessageW` loop cleanly.
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_context_menu(hwnd: HWND, shared: &TrayShared) {
    // SAFETY: Creates a transient popup menu, tracks selection synchronously, and destroys it.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        let pause_label = if shared.all_paused.load(Ordering::Acquire) {
            w!("Resume All")
        } else {
            w!("Pause All")
        };
        let focus_label = if shared.focus_mode.load(Ordering::Acquire) {
            w!("✓ Focus Mode (2 MB/s)")
        } else {
            w!("Focus Mode (2 MB/s)")
        };

        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_MAIN, w!("Open LeanGet"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_MINI, w!("Mini View"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_PAUSE, pause_label);
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_FOCUS, focus_label);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        // WHY: Standard Win32 requirement so clicking outside the tray popup menu dismisses it.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            MENU_OPEN_MAIN => (shared.on_event)(TrayEvent::OpenMain),
            MENU_OPEN_MINI => (shared.on_event)(TrayEvent::OpenMini),
            MENU_TOGGLE_PAUSE => (shared.on_event)(TrayEvent::TogglePauseAll),
            MENU_TOGGLE_FOCUS => (shared.on_event)(TrayEvent::ToggleFocusMode),
            MENU_QUIT => (shared.on_event)(TrayEvent::Quit),
            _ => {}
        }
    }
}

fn load_tray_icon(hinstance: windows::Win32::Foundation::HINSTANCE) -> HICON {
    // SAFETY: Loads embedded resource icon #1 (`leanget.ico`), falling back to `IDI_APPLICATION`.
    // WHY: `without_provenance(1)` encodes Win32 `MAKEINTRESOURCEW(1)` without triggering clippy's dangling-ptr lint.
    unsafe {
        LoadIconW(Some(hinstance), PCWSTR(std::ptr::without_provenance::<u16>(1)))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    }
}

fn copy_utf16_into(src: &str, dst: &mut [u16]) {
    if dst.is_empty() {
        return;
    }
    let mut idx = 0usize;
    for unit in src.encode_utf16() {
        if idx + 1 >= dst.len() {
            break;
        }
        dst[idx] = unit;
        idx += 1;
    }
    dst[idx] = 0;
}

fn build_notify_icon_data(hwnd: HWND, icon: HICON, tooltip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };

    copy_utf16_into(tooltip, &mut nid.szTip);
    nid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_create_update_and_drop_cleanly() {
        let tray = TrayController::start("LeanGet · Idle", |_| {}).expect("start tray");
        tray.update_status("LeanGet · 2 active · 14.2 MB/s · 64%", false, true, false);
        tray.update_status("LeanGet · Paused", true, false, true);
        drop(tray);
    }
}
