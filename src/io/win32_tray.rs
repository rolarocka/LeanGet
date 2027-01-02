use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, SetLastError,
    WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};

// SAFETY: `kernel32!GetTickCount64` takes no parameters, returns monotonic milliseconds since
// boot, and has no failure mode on Windows Vista+.
#[allow(non_snake_case)]
unsafe extern "system" {
    fn GetTickCount64() -> u64;
}
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, HICON, IDI_APPLICATION,
    IsWindow, KillTimer, LoadIconW, MF_SEPARATOR, MF_STRING, MSG, MWMO_NONE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
    QS_ALLINPUT, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, WINDOW_STYLE,
    WM_APP, WM_CANCELMODE, WM_CLOSE, WM_DESTROY, WM_ENDSESSION, WM_LBUTTONUP, WM_NULL, WM_QUIT,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW,
};
use windows::core::{PCWSTR, w};

use crate::io::win32_window::SleepInhibitor;

const TRAY_ICON_ID: u32 = 1;
// Accepted residuals: any local process that finds this hidden HWND can post
// these `WM_APP` messages, but none carries a payload we trust:
// - `WM_TRAY_CALLBACK` / `WM_TRAY_UPDATE` act only on shared state and are
//   coalesced (left-click debounce + `menu_open` guard; `update_pending` swap).
// - `WM_TRAY_BALLOON` is state-checked: it only drains balloons we queued and
//   only while the icon is visible.
// - `WM_DESTROY` is gated on a destroy we initiated ourselves
//   (`destroy_initiated` / `stop_requested`); posted copies are swallowed.
// `WM_ENDSESSION` is accepted as indistinguishable: a graceful quit and an OS
// logoff arrive the same way, so both simply request quit.
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_UPDATE: u32 = WM_APP + 2;
const WM_TRAY_SHUTDOWN: u32 = WM_APP + 3;
const WM_TRAY_BALLOON: u32 = WM_APP + 4;

/// Timer id used to retry adding the notification icon until the shell accepts it.
const TIMER_ICON_RETRY: usize = 1;
const ICON_RETRY_INTERVAL_MS: u32 = 3_000;

/// Minimum gap between two accepted tray left-clicks (LG-R13-001): repeated
/// `WM_LBUTTONUP` callbacks inside this window are dropped as duplicates/spam.
const LEFT_CLICK_DEBOUNCE_MS: u64 = 300;

/// Balloons queued while the tray thread is busy (e.g. in the popup menu loop); oldest dropped first.
const MAX_PENDING_BALLOONS: usize = 4;
/// Bounds for tray-thread startup/shutdown waits (LG-026): a hung Explorer RPC must fail the
/// start or detach the thread instead of blocking the main thread forever.
const TRAY_READY_TIMEOUT: Duration = Duration::from_secs(5);
const TRAY_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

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
    pending_balloons: Mutex<VecDeque<(String, String)>>,
    all_paused: AtomicBool,
    inhibit_sleep: AtomicBool,
    focus_mode: AtomicBool,
    /// Limit restored when leaving Focus mode (0 = Unlimited); only meaningful while
    /// `focus_mode` is set. Read when the popup menu is built.
    focus_restore_bps: AtomicU64,
    /// Raw `HICON` loaded once on the tray thread, reused to re-add the icon.
    icon: AtomicIsize,
    /// Message id from `RegisterWindowMessageW("TaskbarCreated")`; `0` until registered.
    taskbar_created_msg: AtomicU32,
    /// Whether the shell last accepted our notification icon.
    icon_visible: AtomicBool,
    /// Set by `start` when the ready timeout fires: the detached loop checks
    /// this before entering its message loop and exits instead of running a
    /// tray nobody can stop.
    stop_requested: AtomicBool,
    /// Manual-reset event signalled whenever `stop_requested` is set (P-12): wakes the tray
    /// message loop immediately instead of a 250 ms poll. `None` when creation failed; the
    /// loop then falls back to a 250 ms timed wait.
    stop_event: Option<Arc<StopEvent>>,
    /// Set in `WM_DESTROY`: the loop-exit cleanup must not destroy the same
    /// HWND value a second time — it may already be recycled by another
    /// thread's window creation.
    destroyed: AtomicBool,
    /// Coalescing flag for `WM_TRAY_UPDATE` (LG-R13-001): `update_status` sets
    /// it before posting and the handler swaps it back out, so a burst of
    /// posted updates collapses into a single state application.
    update_pending: AtomicBool,
    /// `GetTickCount64` time of the last accepted tray left-click; `0` until
    /// the first one. Only ever touched on the tray thread.
    last_left_click_ms: AtomicU64,
    /// Re-entrancy guard for the popup menu (LG-R13-001): claimed with a CAS
    /// before `TrackPopupMenu` and released after `DestroyMenu`, so a
    /// re-entrant right-click from the menu's modal loop cannot stack menus.
    menu_open: AtomicBool,
    /// Set synchronously by our own `DestroyWindow` callers before they
    /// destroy the tray window (LG-R13-001): gates the `WM_DESTROY` tail so a
    /// posted `WM_DESTROY` cannot delete the icon or quit the tray loop.
    destroy_initiated: AtomicBool,
    /// Owned by the tray thread: `SetThreadExecutionState` is per-thread, so it is only ever
    /// driven from `tray_wnd_proc` (also reached from `TrackPopupMenu`'s modal loop) and cleared
    /// on that thread before it exits.
    inhibitor: Mutex<SleepInhibitor>,
    on_event: Box<dyn Fn(TrayEvent) + Send + Sync>,
}

/// Owned manual-reset Win32 event that wakes the tray loop on shutdown (P-12).
struct StopEvent(HANDLE);

// SAFETY: a Win32 event object is a kernel object that may be signalled and waited on from any
// thread; the raw handle is only ever passed to the thread-safe Win32 calls below and closed
// in `Drop` once the last `Arc` owner is gone.
unsafe impl Send for StopEvent {}
// SAFETY: same as above; the handle value is immutable after creation.
unsafe impl Sync for StopEvent {}

impl StopEvent {
    fn new() -> Result<Self, windows::core::Error> {
        // SAFETY: null attributes/name create an unnamed manual-reset event; the returned
        // handle is owned by this wrapper and closed in `Drop`.
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
        Ok(Self(handle))
    }

    fn signal(&self) {
        // SAFETY: `self.0` is a live event handle owned by this value while `&self` is alive.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the owned event handle; no other owner of the raw value exists.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl TrayShared {
    /// Requests the tray loop to stop and wakes it if the event is available (P-12).
    fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::Release);
        if let Some(event) = &self.stop_event {
            event.signal();
        }
    }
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
        let stop_event = match StopEvent::new() {
            Ok(event) => Some(Arc::new(event)),
            Err(err) => {
                crate::io::diag::note(&format!(
                    "tray stop event could not be created ({err}); falling back to the 250 ms stop poll"
                ));
                None
            }
        };
        let shared = Arc::new(TrayShared {
            tooltip: Mutex::new(initial_tooltip.to_string()),
            pending_balloons: Mutex::new(VecDeque::new()),
            all_paused: AtomicBool::new(false),
            inhibit_sleep: AtomicBool::new(false),
            focus_mode: AtomicBool::new(false),
            focus_restore_bps: AtomicU64::new(0),
            icon: AtomicIsize::new(0),
            taskbar_created_msg: AtomicU32::new(0),
            icon_visible: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            stop_event,
            destroyed: AtomicBool::new(false),
            update_pending: AtomicBool::new(false),
            last_left_click_ms: AtomicU64::new(0),
            menu_open: AtomicBool::new(false),
            destroy_initiated: AtomicBool::new(false),
            inhibitor: Mutex::new(SleepInhibitor::new()),
            on_event: Box::new(on_event),
        });

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<isize, ()>>(1);
        let thread_shared = Arc::clone(&shared);

        let thread = thread::Builder::new()
            .name("leanget-tray".to_string())
            .spawn(move || run_tray_loop(thread_shared, ready_tx))?;

        // Bounded wait (LG-026): on timeout the `thread` handle drops here and detaches.
        // Flag the shared state first so the detached loop exits instead of
        // running a tray nobody can stop (it checks before entering its loop).
        let hwnd_raw = match ready_rx.recv_timeout(TRAY_READY_TIMEOUT) {
            Ok(Ok(hwnd)) => hwnd,
            _ => {
                shared.request_stop();
                return Err(TrayError::InitFailed);
            }
        };

        Ok(Self {
            hwnd_raw: AtomicIsize::new(hwnd_raw),
            shared,
            thread: Some(thread),
        })
    }

    /// Whether the shell currently shows our notification icon. `start` succeeds even when the
    /// shell is not ready yet (Explorer still starting at logon); the icon is then added by the
    /// retry timer or the `TaskbarCreated` broadcast, and this reports `false` until it is.
    pub fn icon_visible(&self) -> bool {
        self.shared.icon_visible.load(Ordering::Acquire)
    }

    /// The tray HWND if it still exists. Cross-thread posts go through here:
    /// after the tray thread exits its HWND value can be recycled by another
    /// window, and a stale post must not land in a stranger's queue.
    fn live_hwnd(&self) -> Option<HWND> {
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw == 0 {
            return None;
        }
        let hwnd = HWND(raw as *mut _);
        // SAFETY: IsWindow only queries the handle; nothing is dereferenced.
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            Some(hwnd)
        } else {
            None
        }
    }

    pub fn update_status(
        &self,
        tooltip: &str,
        all_paused: bool,
        inhibit_sleep: bool,
        focus_mode: bool,
        focus_restore_bps: u64,
    ) {
        self.shared.all_paused.store(all_paused, Ordering::Release);
        self.shared.focus_mode.store(focus_mode, Ordering::Release);
        self.shared
            .focus_restore_bps
            .store(focus_restore_bps, Ordering::Release);
        let prev_inhibit = self
            .shared
            .inhibit_sleep
            .swap(inhibit_sleep, Ordering::AcqRel);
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
            let inhibitor_matches = self
                .shared
                .inhibitor
                .lock()
                .map(|g| g.is_active() == inhibit_sleep)
                .unwrap_or(true);
            if inhibitor_matches {
                return;
            }
        }
        if let Some(hwnd) = self.live_hwnd() {
            // LG-R13-001: flag the pending update immediately before posting so the handler
            // can coalesce duplicate posts queued by a burst of status changes.
            self.shared.update_pending.store(true, Ordering::Release);
            // SAFETY: `hwnd` is the tray thread's live hidden tray window (just verified).
            unsafe {
                if PostMessageW(Some(hwnd), WM_TRAY_UPDATE, WPARAM(0), LPARAM(0)).is_err() {
                    crate::io::diag::note("tray update post failed; next tick retries");
                }
            }
        }
    }

    pub fn show_balloon(&self, title: &str, body: &str) {
        if let Ok(mut guard) = self.shared.pending_balloons.lock() {
            enqueue_balloon(&mut guard, (title.to_string(), body.to_string()));
        }
        if let Some(hwnd) = self.live_hwnd() {
            // SAFETY: `hwnd` is the tray thread's live hidden tray window (just verified).
            unsafe {
                if PostMessageW(Some(hwnd), WM_TRAY_BALLOON, WPARAM(0), LPARAM(0)).is_err() {
                    crate::io::diag::note("tray balloon post failed; notification dropped");
                }
            }
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        // FC2: ask the loop to stop via the shared flag and event first, so even a failed
        // PostMessageW below cannot leave a ghost tray (with its sleep inhibitor) running
        // until process exit.
        let raw = self.hwnd_raw.swap(0, Ordering::AcqRel);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            // SAFETY: Posts `WM_CANCELMODE` first so a dropdown/tracking mode is cancelled, then
            // `WM_TRAY_SHUTDOWN` to tear down the tray window on its owning thread.
            // IsWindow first so a recycled HWND value never receives the posts.
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                    // LG-044: stop requested only after the cancel-mode post
                    // on the still-validated HWND.
                    self.shared.request_stop();
                    let _ = PostMessageW(Some(hwnd), WM_TRAY_SHUTDOWN, WPARAM(0), LPARAM(0));
                }
            }
        }
        self.shared.request_stop();
        if let Some(handle) = self.thread.take() {
            join_thread_bounded(handle, TRAY_SHUTDOWN_TIMEOUT);
        }
    }
}

/// Joins `handle` waiting at most `timeout`; returns `false` (and detaches with a log line)
/// when the thread is still wedged at the deadline (LG-026, same pattern as `IpcServer`).
fn join_thread_bounded(handle: JoinHandle<()>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    if handle.is_finished() {
        let _ = handle.join();
        true
    } else {
        crate::io::diag::note("tray thread did not stop in time; detaching it");
        false
    }
}

/// Appends `item`, dropping the oldest entries beyond `MAX_PENDING_BALLOONS`.
fn enqueue_balloon(queue: &mut VecDeque<(String, String)>, item: (String, String)) {
    queue.push_back(item);
    while queue.len() > MAX_PENDING_BALLOONS {
        queue.pop_front();
    }
}

fn current_tooltip(shared: &TrayShared) -> String {
    shared
        .tooltip
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "LeanGet".to_string())
}

/// Applies the requested sleep-inhibit state on the calling (tray) thread.
fn apply_sleep_inhibit(shared: &TrayShared) {
    let want = shared.inhibit_sleep.load(Ordering::Acquire);
    shared
        .inhibitor
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .set_active(want);
}

/// Makes the shell show our icon: refreshes it if it exists, otherwise adds it. Returns whether
/// the shell accepted the call and records the result in `icon_visible`.
fn ensure_tray_icon(hwnd: HWND, shared: &TrayShared) -> bool {
    let icon = HICON(shared.icon.load(Ordering::Acquire) as *mut _);
    let nid = build_notify_icon_data(hwnd, icon, &current_tooltip(shared));
    // SAFETY: `nid` is fully initialized on the stack with `cbSize` and a live `hwnd`.
    let ok = unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() || Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
    };
    shared.icon_visible.store(ok, Ordering::Release);
    ok
}

/// Posts `WM_TRAY_BALLOON` if any balloons were queued before the icon was accepted.
fn flush_pending_balloons(hwnd: HWND, shared: &TrayShared) {
    let has_pending = shared.pending_balloons.lock().is_ok_and(|q| !q.is_empty());
    if has_pending {
        // SAFETY: `hwnd` is the tray thread's own live window.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_TRAY_BALLOON, WPARAM(0), LPARAM(0));
        }
    }
}

/// Starts (or restarts) the retry timer that re-attempts `ensure_tray_icon`.
fn schedule_icon_retry(hwnd: HWND) {
    // SAFETY: `hwnd` is the tray thread's own window; a null `TIMERPROC` posts `WM_TIMER` to it.
    unsafe {
        if SetTimer(Some(hwnd), TIMER_ICON_RETRY, ICON_RETRY_INTERVAL_MS, None) == 0 {
            crate::io::diag::note("tray icon retry timer could not be set; icon retry disabled");
        }
    }
}

fn cancel_icon_retry(hwnd: HWND) {
    // SAFETY: Kills a timer owned by `hwnd` on this thread; failure (no such timer) is harmless.
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_ICON_RETRY);
    }
}

/// Decides whether a failed `NIM_MODIFY` should arm the retry timer.
///
/// WHY: While the icon is known to be missing, a 1 Hz tooltip update must not reset the
/// already-armed retry timer. Only a visible-to-failed transition may schedule a retry.
fn update_needs_icon_retry(icon_visible: &AtomicBool, modify_ok: bool) -> bool {
    if !icon_visible.load(Ordering::Acquire) {
        return false;
    }
    if modify_ok {
        return false;
    }
    icon_visible.swap(false, Ordering::AcqRel)
}

/// Decides whether a tray left-click at `now_ms` is fresh enough to act on.
///
/// WHY: `0` means no click has been accepted yet, so the first click is always
/// fresh. A repeat inside `LEFT_CLICK_DEBOUNCE_MS` of the last *accepted* click
/// is dropped without moving the window; a backwards clock reading counts as
/// fresh rather than wedging the debounce shut.
fn click_is_fresh(last: &AtomicU64, now_ms: u64) -> bool {
    let prev = last.load(Ordering::Acquire);
    if prev != 0 && now_ms >= prev && now_ms - prev < LEFT_CLICK_DEBOUNCE_MS {
        return false;
    }
    last.store(now_ms, Ordering::Release);
    true
}

fn clear_tray_window_userdata(hwnd: HWND) -> bool {
    // SAFETY: callers pass this thread's still-live tray window; both APIs access only
    // its GWLP_USERDATA slot, and no other thread dispatches its window procedure.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let previous = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let write_succeeded = previous != 0 || GetLastError() == ERROR_SUCCESS;

        // A zero return from GetWindowLongPtrW is ambiguous unless last error is cleared
        // first: zero is also the expected value after clearing the slot.
        SetLastError(ERROR_SUCCESS);
        let current = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        write_succeeded && current == 0 && GetLastError() == ERROR_SUCCESS
    }
}

fn run_tray_loop(
    shared: Arc<TrayShared>,
    ready_tx: std::sync::mpsc::SyncSender<Result<isize, ()>>,
) {
    // SAFETY: Registers a hidden window class and runs a standard `GetMessageW` loop.
    // The `Arc` cloned into `GWLP_USERDATA` via `Arc::into_raw` below is reclaimed
    // exactly once with `Arc::from_raw` after the loop exits (the wndproc only ever
    // borrows it), and storing it is verified by read-back before the loop starts.
    unsafe {
        let hmodule = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("LeanGetTrayMessageWindow");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hmodule.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        // Ignored on purpose: an already-registered class (thread restart within
        // one process) is benign, and CreateWindowExW below is the real gate.
        let _ = RegisterClassW(&wc);

        // WHY: A hidden top-level tool window (not `HWND_MESSAGE`): message-only windows never
        // receive the `TaskbarCreated` broadcast, which is how we learn Explorer restarted.
        // `WS_EX_TOOLWINDOW` + no `WS_VISIBLE` keeps it out of the taskbar and Alt+Tab.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            w!("LeanGetTray"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hmodule.into()),
            None,
        ) else {
            let _ = ready_tx.send(Err(()));
            return;
        };

        let shared_ptr = Arc::into_raw(Arc::clone(&shared));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, shared_ptr as isize);
        if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != shared_ptr as isize {
            // The wndproc would dereference a missing/garbage userdata pointer:
            // fail the start instead of running a tray loop with a dead proc.
            shared.destroy_initiated.store(true, Ordering::Release);
            // Reclaim the raw Arc only after the window can no longer dispatch
            // through it. If destruction fails, clear and verify userdata first;
            // otherwise leak the clone rather than risk a dangling WndProc pointer.
            let userdata_cleared = DestroyWindow(hwnd).is_ok() || clear_tray_window_userdata(hwnd);
            if userdata_cleared {
                drop(Arc::from_raw(shared_ptr));
            } else {
                let _ = shared_ptr;
            }
            let _ = ready_tx.send(Err(()));
            return;
        }

        let icon = load_tray_icon(hmodule.into());
        shared.icon.store(icon.0 as isize, Ordering::Release);
        shared.taskbar_created_msg.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Release,
        );

        if !ensure_tray_icon(hwnd, &shared) {
            // WHY: The shell may not be ready yet (Explorer starting at logon); keep trying.
            eprintln!("[leanget] tray icon not accepted by the shell yet; retrying");
            schedule_icon_retry(hwnd);
        }

        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        if shared.stop_requested.load(Ordering::Acquire) {
            crate::io::diag::note("tray start timed out earlier; exiting the detached tray loop");
            // Destroy explicitly instead of relying on thread-exit cleanup:
            // the cleanup below (icon delete, Arc reclaim) expects the same
            // end state as after a normal loop exit.
            shared.destroy_initiated.store(true, Ordering::Release);
            let _ = DestroyWindow(hwnd);
        } else {
            // P-12: wait on the manual-reset stop event plus this thread's message queue. An
            // idle tray wakes only on real messages or the stop signal (zero idle wakeups); if
            // the event could not be created, fall back to the previous 250 ms timed wait.
            let stop_handle = shared.stop_event.as_ref().map(|event| event.0);
            let wait_ms = if stop_handle.is_some() { INFINITE } else { 250 };
            let mut msg = MSG::default();
            'msgloop: loop {
                if shared.stop_requested.load(Ordering::Acquire) {
                    break 'msgloop;
                }
                let handles: Option<&[HANDLE]> = stop_handle.as_ref().map(std::slice::from_ref);
                // `stop_handle` references a live event owned by `shared`; `msg` outlives the
                // calls below.
                let wait = MsgWaitForMultipleObjectsEx(handles, wait_ms, QS_ALLINPUT, MWMO_NONE);
                if wait.0 == WAIT_FAILED.0 {
                    break 'msgloop;
                }
                if stop_handle.is_some() && wait.0 == WAIT_OBJECT_0.0 {
                    break 'msgloop;
                }
                loop {
                    // `msg` is a valid out-parameter; PM_REMOVE dequeues.
                    if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        break;
                    }
                    if msg.message == WM_QUIT {
                        break 'msgloop;
                    }
                    // `msg` was filled by PeekMessageW on this thread.
                    DispatchMessageW(&msg);
                }
            }
        }

        // WHY: `SetThreadExecutionState` is per-thread; clear it here on the tray thread rather
        // than relying on `TrayShared` being dropped on whichever thread holds the last `Arc`.
        shared
            .inhibitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_active(false);

        // Fallback only: the icon is normally deleted in `WM_DESTROY` while the window is alive.
        let mut nid = build_notify_icon_data(hwnd, HICON::default(), "");
        nid.uFlags = NIF_MESSAGE;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);

        // Destroy while the userdata pointer is still valid: thread-exit
        // teardown would otherwise dispatch WM_DESTROY after the reclaim. If
        // the destroy itself fails, zero the userdata first so the wndproc's
        // null check makes any late dispatch harmless. Skipped entirely when
        // WM_DESTROY already ran — a second DestroyWindow on a recycled HWND
        // value could hit a stranger's window.
        // Only reclaim the `Arc` once nothing can dereference the userdata pointer
        // any more: either the window is destroyed, or the userdata was verifiably
        // zeroed (its wndproc null-checks before borrowing). If zeroing fails, the
        // window may still hold the raw pointer — leak the clone via `forget`
        // instead of leaving a dangling pointer behind (mirrors the read-back
        // verification at startup above).
        // LG-R13-001: this fallback destroy is one of ours; flag it before the
        // call so the resulting `WM_DESTROY` may run its icon-delete/quit tail.
        // Harmless when `destroyed` already short-circuits the call below.
        shared.destroy_initiated.store(true, Ordering::Release);
        let userdata_cleared = shared.destroyed.load(Ordering::Acquire)
            || DestroyWindow(hwnd).is_ok()
            || clear_tray_window_userdata(hwnd);
        if userdata_cleared {
            // Reclaim the `Arc` stored in `GWLP_USERDATA` directly (HWND may already be destroyed).
            drop(Arc::from_raw(shared_ptr));
        } else {
            let _ = shared_ptr;
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: When non-null, `GWLP_USERDATA` holds the aligned `Arc::into_raw` pointer
    // stored by `run_tray_loop` and only reclaimed after `DestroyWindow` succeeds or
    // `clear_tray_window_userdata` verifies the slot is zero. Borrowing it as `&TrayShared`
    // (never `&mut`) is sound even across re-entrant modal dispatch from `TrackPopupMenu`.
    let shared_opt = unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayShared;
        (!ptr.is_null()).then(|| &*ptr)
    };

    // Explorer restarted (or the taskbar was recreated): all notification icons are gone.
    if let Some(shared) = shared_opt {
        let taskbar_created = shared.taskbar_created_msg.load(Ordering::Acquire);
        if taskbar_created != 0 && msg == taskbar_created {
            if ensure_tray_icon(hwnd, shared) {
                cancel_icon_retry(hwnd);
                flush_pending_balloons(hwnd, shared);
            } else {
                schedule_icon_retry(hwnd);
            }
            return LRESULT(0);
        }
    }

    match msg {
        WM_TRAY_CALLBACK => {
            if let Some(shared) = shared_opt {
                let mouse_msg = (lparam.0 as u32) & 0xFFFF;
                if mouse_msg == WM_LBUTTONUP {
                    // LG-R13-001: debounce synthetic/duplicated left-click
                    // callbacks inside the 300 ms window.
                    // SAFETY: `GetTickCount64` takes no arguments and cannot fail.
                    let now_ms = unsafe { GetTickCount64() };
                    if click_is_fresh(&shared.last_left_click_ms, now_ms) {
                        (shared.on_event)(TrayEvent::LeftClick);
                    }
                } else if mouse_msg == WM_RBUTTONUP {
                    show_context_menu(hwnd, shared);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_UPDATE => {
            if let Some(shared) = shared_opt {
                // LG-R13-001: coalesce bursts — only the first queued update for a
                // pending state applies it; duplicates (incl. spoofed posts with no
                // preceding `update_status`) return before any shell call.
                if !shared.update_pending.swap(false, Ordering::AcqRel) {
                    return LRESULT(0);
                }
                // WHY: Handled here, not in the outer `GetMessageW` loop: while the popup menu's
                // modal loop runs, this message is dispatched straight to this procedure and
                // would otherwise never reach the inhibitor.
                apply_sleep_inhibit(shared);

                // WHY: While the icon is missing the retry timer is already armed. Touching the
                // shell here would fail again and reset the 3 s countdown on every 1 Hz update,
                // so a tray icon that appears late (Explorer at logon) would never come back.
                if !shared.icon_visible.load(Ordering::Acquire) {
                    return LRESULT(0);
                }

                // Snapshot the tooltip first so the mutex is not held across the shell call.
                let tip = current_tooltip(shared);
                let mut nid = build_notify_icon_data(hwnd, HICON::default(), &tip);
                nid.uFlags = NIF_TIP;
                // SAFETY: `nid` is initialized on the stack with `cbSize`.
                let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
                if update_needs_icon_retry(&shared.icon_visible, ok) {
                    // The icon vanished or the shell is busy: fall back to the add/retry path.
                    schedule_icon_retry(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_ICON_RETRY => {
            if let Some(shared) = shared_opt
                && ensure_tray_icon(hwnd, shared)
            {
                cancel_icon_retry(hwnd);
                flush_pending_balloons(hwnd, shared);
            }
            LRESULT(0)
        }
        WM_TRAY_BALLOON => {
            if let Some(shared) = shared_opt
                && shared.icon_visible.load(Ordering::Acquire)
            {
                let drained: Vec<(String, String)> = shared
                    .pending_balloons
                    .lock()
                    .map(|mut q| q.drain(..).collect())
                    .unwrap_or_default();
                for (title, body) in drained {
                    let mut nid = build_notify_icon_data(hwnd, HICON::default(), "");
                    nid.uFlags = NIF_INFO;
                    nid.dwInfoFlags = NIIF_INFO;
                    copy_utf16_into(&title, &mut nid.szInfoTitle);
                    copy_utf16_into(&body, &mut nid.szInfo);
                    // SAFETY: `nid` is initialized on the stack with `cbSize`.
                    unsafe {
                        if !Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
                            crate::io::diag::note(
                                "tray balloon notification was rejected by the shell",
                            );
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // RB-03: any same-desktop process can post WM_CLOSE to this window. Only our own
            // teardown sets stop_requested (TrayController::drop does so before posting
            // WM_TRAY_SHUTDOWN); an unsolicited close must not quit the app or destroy the
            // tray window.
            if shared_opt.is_some_and(|shared| shared.stop_requested.load(Ordering::Acquire)) {
                if let Some(shared) = shared_opt {
                    shared.destroy_initiated.store(true, Ordering::Release);
                }
                // SAFETY: `hwnd` is this thread's own tray window.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0
                && let Some(shared) = shared_opt
            {
                (shared.on_event)(TrayEvent::Quit);
            }
            LRESULT(0)
        }
        WM_TRAY_SHUTDOWN => {
            // RB-03: only honour our own shutdown request, not a posted WM_APP+3.
            if shared_opt.is_some_and(|shared| shared.stop_requested.load(Ordering::Acquire)) {
                if let Some(shared) = shared_opt {
                    shared.destroy_initiated.store(true, Ordering::Release);
                }
                // SAFETY: `hwnd` is owned by this thread.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // LG-R13-001: only a destroy we initiated ourselves may delete the icon and
            // quit the loop. Every legit `DestroyWindow` caller sets
            // `destroy_initiated` first, and the `stop_requested` shutdown path (which
            // already gates WM_CLOSE / WM_TRAY_SHUTDOWN above) is accepted as the same
            // signal so legit shutdown is never double-gated. A posted `WM_DESTROY`
            // sets neither flag and is swallowed — crucially without touching
            // `destroyed`, which the loop-exit cleanup trusts to skip its own destroy.
            let legit_destroy = shared_opt.is_some_and(|shared| {
                shared.destroy_initiated.load(Ordering::Acquire)
                    || shared.stop_requested.load(Ordering::Acquire)
            });
            if !legit_destroy {
                crate::io::diag::note("tray WM_DESTROY without an initiated destroy swallowed");
                return LRESULT(0);
            }
            if let Some(shared) = shared_opt {
                shared.destroyed.store(true, Ordering::Release);
            }
            cancel_icon_retry(hwnd);
            // WHY: Delete the icon while `hwnd` is still valid so no ghost icon is left behind.
            let mut nid = build_notify_icon_data(hwnd, HICON::default(), "");
            nid.uFlags = NIF_MESSAGE;
            // SAFETY: `nid` is initialized on the stack with `cbSize`; `hwnd` is still alive.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            if let Some(shared) = shared_opt {
                shared.icon_visible.store(false, Ordering::Release);
            }
            // SAFETY: Ends the tray thread's `GetMessageW` loop cleanly.
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => {
            // SAFETY: DefWindowProcW provides the default handling for any
            // message on a valid HWND; no ownership is transferred.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

/// Tray Focus menu label: names the limit Focus restores on exit, so toggling from the tray
/// never silently drops the user's previous limit. `restore_bps == 0` means Unlimited.
pub(crate) fn focus_menu_label(focus_active: bool, restore_bps: u64) -> String {
    if !focus_active {
        "Focus Mode (2 MB/s)".to_string()
    } else if restore_bps == 0 {
        "Focus on \u{2014} restore Unlimited".to_string()
    } else {
        format!(
            "Focus on \u{2014} restore {}",
            crate::ui::format_speed(restore_bps)
        )
    }
}

fn show_context_menu(hwnd: HWND, shared: &TrayShared) {
    // LG-R13-001: claim the menu slot before tracking; a re-entrant right-click
    // dispatched from `TrackPopupMenu`'s modal loop (or a spoofed callback while
    // a menu is open) must not stack a second menu.
    if shared
        .menu_open
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    // SAFETY: Creates a transient popup menu, tracks selection synchronously, and destroys it.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            shared.menu_open.store(false, Ordering::Release);
            return;
        };

        let pause_label = if shared.all_paused.load(Ordering::Acquire) {
            w!("Resume All")
        } else {
            w!("Pause All")
        };
        // Dynamic label: owned NUL-terminated UTF-16 kept alive in this scope until after
        // TrackPopupMenu/DestroyMenu below (the `w!` literal macro cannot build it).
        let focus_text = focus_menu_label(
            shared.focus_mode.load(Ordering::Acquire),
            shared.focus_restore_bps.load(Ordering::Acquire),
        );
        let focus_label_wide: Vec<u16> = focus_text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let focus_label = PCWSTR(focus_label_wide.as_ptr());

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
        shared.menu_open.store(false, Ordering::Release);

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
        LoadIconW(
            Some(hinstance),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
        )
        .or_else(|_| LoadIconW(None, IDI_APPLICATION))
        .unwrap_or_default()
    }
}

/// Copies `src` into the fixed UTF-16 buffer `dst` as a NUL-terminated string. Truncates on a
/// `char` boundary, so a surrogate pair is never split at the cut.
fn copy_utf16_into(src: &str, dst: &mut [u16]) {
    let Some(capacity) = dst.len().checked_sub(1) else {
        return;
    };
    let mut idx = 0usize;
    for ch in src.chars() {
        let mut buf = [0u16; 2];
        let units = ch.encode_utf16(&mut buf);
        if idx + units.len() > capacity {
            break;
        }
        dst[idx..idx + units.len()].copy_from_slice(units);
        idx += units.len();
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
    fn join_thread_bounded_detaches_a_wedged_thread_and_joins_a_fast_one() {
        // LG-026: a hung tray thread must not block shutdown forever.
        let wedged = thread::spawn(|| thread::sleep(std::time::Duration::from_millis(300)));
        assert!(!join_thread_bounded(
            wedged,
            std::time::Duration::from_millis(20)
        ));
        let fast = thread::spawn(|| {});
        assert!(join_thread_bounded(fast, std::time::Duration::from_secs(2)));
    }

    #[test]
    fn focus_menu_label_names_off_unlimited_and_restore() {
        assert_eq!(focus_menu_label(false, 0), "Focus Mode (2 MB/s)");
        assert_eq!(
            focus_menu_label(false, 5 * 1024 * 1024),
            "Focus Mode (2 MB/s)"
        );
        assert_eq!(
            focus_menu_label(true, 0),
            "Focus on \u{2014} restore Unlimited"
        );
        assert_eq!(
            focus_menu_label(true, 5 * 1024 * 1024),
            "Focus on \u{2014} restore 5.0 MB/s"
        );
    }

    #[test]
    fn tray_create_update_and_drop_cleanly() {
        let tray = TrayController::start("LeanGet · Idle", |_| {}).expect("start tray");
        tray.update_status(
            "LeanGet · 2 active · 14.2 MB/s · 64%",
            false,
            true,
            false,
            0,
        );
        tray.update_status("LeanGet · Paused", true, false, true, 5 * 1024 * 1024);
        drop(tray);
    }

    fn decode(buf: &[u16]) -> String {
        let end = buf.iter().position(|&u| u == 0).expect("NUL terminator");
        String::from_utf16(&buf[..end]).expect("no lone surrogates")
    }

    #[test]
    fn copy_utf16_never_splits_surrogate_pair_at_the_cut() {
        // Capacity is 127 units: 126 ASCII + one astral char (2 units) would need 128.
        let src = format!("{}\u{1F600}", "a".repeat(126));
        let mut dst = [0xFFFFu16; 128];
        copy_utf16_into(&src, &mut dst);
        assert_eq!(decode(&dst), "a".repeat(126));

        // Valid use: exactly-fitting astral char is kept whole.
        let src = format!("{}\u{1F600}", "a".repeat(125));
        let mut dst = [0xFFFFu16; 128];
        copy_utf16_into(&src, &mut dst);
        assert_eq!(decode(&dst), src);
    }

    #[test]
    fn copy_utf16_handles_short_empty_and_zero_length_buffers() {
        let mut dst = [0xFFFFu16; 8];
        copy_utf16_into("héllo", &mut dst);
        assert_eq!(decode(&dst), "héllo");

        let mut dst = [0xFFFFu16; 8];
        copy_utf16_into("", &mut dst);
        assert_eq!(dst[0], 0);

        let mut empty: [u16; 0] = [];
        copy_utf16_into("abc", &mut empty);

        let mut one = [0xFFFFu16; 1];
        copy_utf16_into("abc", &mut one);
        assert_eq!(one[0], 0);
    }

    #[test]
    fn balloon_queue_keeps_recent_entries_in_order() {
        let mut q = VecDeque::new();
        for i in 0..(MAX_PENDING_BALLOONS + 2) {
            enqueue_balloon(&mut q, (format!("t{i}"), format!("b{i}")));
        }
        assert_eq!(q.len(), MAX_PENDING_BALLOONS);
        assert_eq!(q.front().map(|(t, _)| t.as_str()), Some("t2"));
        assert_eq!(q.back().map(|(t, _)| t.as_str()), Some("t5"));

        // Valid use: below the cap nothing is dropped.
        let mut q = VecDeque::new();
        enqueue_balloon(&mut q, ("a".into(), "b".into()));
        enqueue_balloon(&mut q, ("c".into(), "d".into()));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn invisible_icon_updates_do_not_reset_the_retry_timer() {
        let visible = AtomicBool::new(false);
        for _ in 0..10 {
            assert!(!update_needs_icon_retry(&visible, false));
        }
        assert!(!visible.load(Ordering::Acquire));
    }

    #[test]
    fn a_visible_icon_that_fails_to_modify_arms_one_retry() {
        let visible = AtomicBool::new(true);
        assert!(update_needs_icon_retry(&visible, false));
        assert!(!visible.load(Ordering::Acquire));
        // The timer is armed now; further failed updates must leave it alone.
        assert!(!update_needs_icon_retry(&visible, false));
    }

    #[test]
    fn a_successful_modify_never_arms_a_retry() {
        let visible = AtomicBool::new(true);
        assert!(!update_needs_icon_retry(&visible, true));
        assert!(visible.load(Ordering::Acquire));
    }

    #[test]
    fn first_left_click_is_always_fresh() {
        let last = AtomicU64::new(0);
        assert!(click_is_fresh(&last, 50));
        assert_eq!(last.load(Ordering::Acquire), 50);
    }

    #[test]
    fn left_click_within_300ms_of_the_last_accepted_one_is_not_fresh() {
        let last = AtomicU64::new(0);
        assert!(click_is_fresh(&last, 1_000));
        // Repeats inside the window are dropped and must not move the window.
        assert!(!click_is_fresh(&last, 1_100));
        assert!(!click_is_fresh(&last, 1_299));
        assert_eq!(last.load(Ordering::Acquire), 1_000);
    }

    #[test]
    fn left_click_at_or_after_300ms_is_fresh_again() {
        let last = AtomicU64::new(0);
        assert!(click_is_fresh(&last, 1_000));
        assert!(click_is_fresh(&last, 1_300));
        assert_eq!(last.load(Ordering::Acquire), 1_300);
        // The window restarts from the newly accepted click.
        assert!(!click_is_fresh(&last, 1_599));
        assert!(click_is_fresh(&last, 1_600));
    }

    #[test]
    fn update_pending_swap_coalesces_duplicate_updates() {
        // Flag-only mirror of the `WM_TRAY_UPDATE` handler guard: `update_status`
        // stores `true` before posting, the handler swaps it back out, and any
        // duplicate queued post then sees `false` and is dropped.
        let pending = AtomicBool::new(false);
        assert!(!pending.swap(false, Ordering::AcqRel));
        pending.store(true, Ordering::Release);
        pending.store(true, Ordering::Release);
        assert!(pending.swap(false, Ordering::AcqRel));
        assert!(!pending.swap(false, Ordering::AcqRel));
    }
}
