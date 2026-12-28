use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable, KeyBinding,
    ScrollStrategy, SharedString, UniformListScrollHandle, Window, actions, div, prelude::*, px,
    uniform_list,
};

use crate::config::{AfterCompletionAction, CloseBehavior, MainWindowSize};
use crate::core::engine::remote_zip_headers;
use crate::core::filename::sanitize_windows_filename;
use crate::core::hash::{compute_sha256_hex, extract_sha256_from_text};
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot,
};
use crate::core::remote_zip::{
    RemoteZipIndex, extraction_success_notice_with_motw, preview_entry_infos,
};
use crate::io::win32_window::{
    TaskbarProgress, TaskbarProgressState, apply_window_backdrop, extend_frame_into_client_area,
    flash_taskbar_icon, is_window_minimized, set_immersive_dark_mode,
};
use crate::ui::settings_view::{SettingsBack, SettingsView};
use crate::ui::shell;
use crate::ui::text_input::TextInput;
use crate::ui::theme::{ThemeCache, ThemeTokens, metrics};
use crate::ui::zip_preview::{ZipPreviewController, zip_preview_headers_hash};
use crate::ui::{
    AppMode, SharedAppContext, SpeedDisplay, batch_counts_label, detect_direct_download_url,
    extract_http_urls, extract_urls_from_external_paths, format_speed, hwnd_from_window,
    push_format_speed, text_tooltip, tnum, unix_now_secs,
};

actions!(
    leanget_main,
    [MainPaste, FocusSearch, CloseOverlay, FocusNext, FocusPrev]
);

const SPARKLINE_SAMPLES: usize = 24;
/// Clipboard is polled on a timer instead of on every render (~20 Hz).
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Slower clipboard poll while another window is active; activating LeanGet polls at once.
const CLIPBOARD_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often the native Minimize button is looked for while LeanGet is the active window, and
/// while it is not (minimizing then happens through the taskbar or Win+D).
const MINIMIZE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MINIMIZE_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How many dismissed/added clipboard URLs are remembered before the oldest is forgotten.
const DISMISSED_CLIPBOARD_CAP: usize = 64;
/// An armed shift-click delete disarms itself after this long.
const DELETE_ARM_TIMEOUT: Duration = Duration::from_secs(3);
/// Lowest non-zero custom speed limit; smaller values would effectively stall every download.
const MIN_CUSTOM_LIMIT_BPS: u64 = 10 * 1024;
/// Largest custom limit accepted (MB/s); anything above is certainly a typo.
const MAX_CUSTOM_LIMIT_MB_S: f64 = 1_000_000.0;

/// Stable element/focus IDs reused every frame for the segmented filter row.
const FILTER_CHIP_IDS: [&str; 5] = [
    "flt-All",
    "flt-Active",
    "flt-Paused",
    "flt-Done",
    "flt-Failed",
];

/// Cache for the clipboard duplicate-URL check: key `(clipboard fingerprint, ids_revision)`
/// plus the cached "already listed" answer (P-10).
type ClipboardListedCache = Option<((Option<(usize, u64)>, u64), bool)>;
/// Stable element/focus IDs for the speed-menu pills, so the 20 Hz render allocates none.
const SPEED_PILLS: [(&str, &str, u64); 4] = [
    ("pill-0", "Unlimited", 0),
    ("pill-2097152", "2 MB/s", 2 * 1024 * 1024),
    ("pill-5242880", "5 MB/s", 5 * 1024 * 1024),
    ("pill-10485760", "10 MB/s", 10 * 1024 * 1024),
];

mod helpers;
mod overlays;
mod row;
#[cfg(test)]
mod tests;
mod widgets;

use helpers::*;
use widgets::*;

pub fn bind_main_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-v", MainPaste, Some("LeanGetMain")),
        KeyBinding::new("ctrl-f", FocusSearch, Some("LeanGetMain")),
        KeyBinding::new("escape", CloseOverlay, Some("LeanGetMain")),
        KeyBinding::new("escape", SettingsBack, Some("LeanGetSettings")),
        KeyBinding::new("tab", FocusNext, Some("LeanGetMain")),
        KeyBinding::new("shift-tab", FocusPrev, Some("LeanGetMain")),
        KeyBinding::new("tab", FocusNext, Some("LeanGetSettings")),
        KeyBinding::new("shift-tab", FocusPrev, Some("LeanGetSettings")),
    ]);
}

/// Per-row display inputs that are not part of the engine's `DownloadItem`.
struct RowView<'a> {
    /// Smoothed speed shown instead of the raw 20 Hz value.
    shown_speed_bps: u64,
    /// Draw one bar per segment (otherwise a single overall bar).
    show_segments: bool,
    hash_state: Option<&'a HashVerifyState>,
    delete_armed: bool,
    /// `unix_now_secs()` sampled once per render frame for finalizing elapsed labels (P-21).
    now_unix: u64,
}

pub struct MainView {
    shared: Arc<SharedAppContext>,
    focus_handle: FocusHandle,
    url_input: Entity<TextInput>,
    search_input: Entity<TextInput>,
    custom_speed_input: Entity<TextInput>,
    settings_view: Entity<SettingsView>,
    snapshot: EngineSnapshot,
    status_filter: StatusFilter,
    show_settings: bool,
    /// Last snapshot-spawn `cx.notify()` (LG-R19-101): while Settings is open the
    /// snapshot spawn is throttled to ≤1 Hz against this instant (see
    /// `settings_notify_allowed` in helpers). Settings interactions notify via
    /// `cx.observe(settings_view)` and do not touch this field.
    last_snapshot_notify: Option<Instant>,
    show_speed_menu: bool,
    speed_menu_was_open: bool,
    status_error: Option<String>,
    taskbar: Option<TaskbarProgress>,
    /// Last `(state, permille)` sent to `ITaskbarList3`: avoids 20 Hz COM calls when the
    /// target is unchanged (P-10).
    last_taskbar_progress: Option<(TaskbarProgressState, Option<u64>)>,
    /// A new row arrived since the last frame; the next render flashes the taskbar icon.
    pending_taskbar_flash: bool,
    /// `EngineSnapshot::ids_revision` of the last `prune_removed_rows` pass.
    pruned_ids_revision: u64,
    /// Tokens used for the previous frame; child inputs are re-themed when they change.
    last_theme: ThemeTokens,
    /// Cached resolved theme (P-10): recomputed only when config, dark mode or accent change.
    theme_cache: ThemeCache,
    /// `ids_revision` of the last membership scan of `seen_ids`/`seen_completed` (LG-008):
    /// progress-only snapshots skip the O(N) scans entirely.
    scanned_ids_revision: Option<u64>,
    /// Completion counter of the last processed snapshot; an increase marks newly
    /// completed rows without scanning (LG-008).
    last_completed_count: u64,
    /// Backdrop material and dark-frame flag last pushed to DWM for this window.
    applied_frame: Option<(crate::config::MiniBackdrop, bool)>,
    /// Download list row spacing, refreshed from config each render.
    density: crate::config::Density,
    seen_ids: HashSet<DownloadId>,
    hash_states: HashMap<DownloadId, HashVerifyState>,
    /// Per-row element IDs, filename tooltip text and lazily created focus handles (P-15).
    row_caches: HashMap<DownloadId, RowIdCache>,
    speed_history: VecDeque<u64>,
    /// Smoothed header/row speeds (the raw engine snapshot jumps at 20 Hz).
    speed_display: SpeedDisplay,
    /// URLs the user dismissed or already added from the clipboard chip (bounded).
    dismissed_clipboard: RecentSet,
    /// Whether this window is the active one; slows the clipboard poll while it is not.
    window_active: bool,
    /// True while one clipboard read runs on the background executor (RB-25).
    clipboard_busy: bool,
    /// Last clipboard sequence number handled by the poller (P-11): an unchanged sequence skips
    /// the executor spawn and `OpenClipboard` entirely.
    last_clipboard_seq: Option<u32>,
    /// Fingerprint (length + head/tail hash) of the last clipboard text:
    /// the full text -- possibly large or sensitive -- is never retained.
    last_clipboard_fingerprint: Option<(usize, u64)>,
    /// SHA-256 digest from the same clipboard snapshot as
    /// `clipboard_candidate`, if that snapshot carried one unambiguous
    /// digest next to the candidate URL. Never an ambient clipboard digest:
    /// it is only ever applied to that candidate (and shown on its chip).
    clipboard_bound_hash: Option<String>,
    /// Direct-download URL (url, file name) detected in the clipboard.
    clipboard_candidate: Option<(String, String)>,
    /// Cached `clipboard_url_is_listed` result keyed by `(fingerprint, ids_revision)` (P-10).
    clipboard_listed_cache: ClipboardListedCache,
    /// Cached `RowIndexMap` keyed by `(query, filter, content_revision)`: the revision
    /// bumps on every status/filename/membership change, so a hit is never stale and
    /// the O(N) scan runs only when one of those inputs actually changed.
    row_index_cache: Option<(RowIndexCacheKey, RowIndexMap)>,
    /// LG-R20-002: cached footer speed-limit label keyed by
    /// `(speed_limit_bps, focus_active)`; both change rarely, so the
    /// `format_speed` allocation runs only on an actual change.
    speed_label_cache: Option<((u64, bool), SharedString)>,
    /// LG-R20-002: cached filter hit-count text keyed by `(visible, total)`;
    /// avoids a `format!` + clone + convert on every frame.
    hit_count_cache: Option<((usize, usize), SharedString)>,
    /// Digest LeanGet last put on the clipboard via the explicit Copy action.
    last_copied_hash: Option<String>,
    speed_input_error: Option<String>,
    /// Row whose delete button is armed ("Confirm delete") and the arming generation.
    armed_delete: Option<(DownloadId, bool)>,
    armed_epoch: u64,
    /// "Clear completed" is armed by its first click and only clears on the second, like
    /// row delete; `clear_epoch` invalidates the disarm timer of an earlier arming.
    armed_clear_completed: bool,
    clear_epoch: u64,
    /// Bumped on every window resize; only the last resize of a drag is persisted.
    size_save_epoch: u64,
    /// Bumped on every URL-bar submit; a slower earlier duplicate probe must not add or prompt.
    url_submit_epoch: u64,
    duplicate_prompt: Option<(Arc<DownloadItem>, String)>,
    seen_completed: HashSet<DownloadId>,
    power_countdown: Option<(AfterCompletionAction, u8)>,
    /// Stable focus handles for toolbar/footer/global controls (tab navigation). Per-row
    /// handles live in `row_caches`; the prune still filters row-style keys defensively.
    focus_handles: HashMap<SharedString, FocusHandle>,
    /// Invoker handle to refocus when the ZIP preview closes.
    zip_return_focus: Option<FocusHandle>,
    /// Row that opened the ZIP preview, revealed in the list when it closes.
    zip_return_id: Option<DownloadId>,
    /// Scroll handle for the download `uniform_list` (mirrors the ZIP preview's).
    list_scroll: UniformListScrollHandle,
    /// Reveal this row at the next render that can see it (own add / overlay-close
    /// focus restore). Kept while the row is absent from this view's snapshot (the
    /// watcher may lag the engine snapshot the id came from); ids are never reused
    /// in-session, so a removed row's pending reveal can never fire on a wrong row.
    pending_scroll_id: Option<DownloadId>,
    /// Whether the filename query was non-empty at the previous render.
    query_was_nonempty: bool,
    /// Settings invoker handle to refocus when the panel closes.
    settings_return_focus: Option<FocusHandle>,
    /// Handle to focus at the next render (consumed once).
    pending_focus_restore: Option<FocusHandle>,
    /// Anchored right-click context menu for a download row.
    context_menu: Option<RowContextMenu>,
    /// Whether the context menu was open last render (close transitions
    /// restore focus to the row toggle, mirroring the Escape path).
    context_menu_was_open: bool,
    /// Row of the most recently opened context menu, for focus restore.
    last_context_menu_id: Option<DownloadId>,
    /// Remote-ZIP picker overlay (inspect a `.zip` URL and extract selected entries).
    zip_preview: ZipPreviewController,
    #[cfg(feature = "chaos-hook")]
    chaos_scroll_handle: gpui::UniformListScrollHandle,
}

/// LG-019: first/last rendered item of the row context menu for the trap wrap,
/// mirroring the conditional item order in `render_context_menu_overlay`:
/// completed starts at Open, finalizing at Cancel post-processing, everything
/// else at Pause/Resume; the last item is Remove unless finalizing (which
/// drops Remove), where a ZIP row ends at Inspect ZIP and others at Copy URL.
fn context_menu_trap_bounds(
    is_completed: bool,
    is_finalizing: bool,
    is_zip_url: bool,
) -> (&'static str, &'static str) {
    let first = if is_completed {
        "ctx-open"
    } else if is_finalizing {
        "ctx-cancel-post"
    } else {
        "ctx-toggle"
    };
    let last = if is_finalizing {
        if is_zip_url {
            "ctx-inspect-zip"
        } else {
            "ctx-copy-url"
        }
    } else {
        "ctx-remove"
    };
    (first, last)
}

#[derive(Clone)]
struct RowContextMenu {
    id: DownloadId,
    position: gpui::Point<gpui::Pixels>,
    /// Per-item focus handles, built at open time (render only borrows the menu).
    handles: HashMap<&'static str, FocusHandle>,
}

impl MainView {
    pub fn new(shared: Arc<SharedAppContext>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = shared.config_snapshot();
        let theme = ThemeTokens::from_config(&cfg);
        let snapshot = shared.engine.snapshot();
        let mut speed_display = SpeedDisplay::default();
        speed_display.ingest(Instant::now(), &snapshot);

        let weak_for_url = cx.entity().downgrade();
        let url_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "Paste or enter HTTP/HTTPS URL…", theme);
            let weak_submit = weak_for_url.clone();
            input.on_submit(move |_val, _window, app| {
                let _ = weak_submit.update(app, |main, cx| {
                    main.submit_url_bar(cx);
                });
            });
            input
        });

        let search_input = cx.new(|cx| TextInput::new(cx, "Filter by filename…", theme));
        cx.observe(&search_input, |_, _, cx| cx.notify()).detach();

        let weak_for_speed = cx.entity().downgrade();
        let custom_speed_input = cx.new(|cx| {
            let mut input = TextInput::new(cx, "MB/s (0 = ∞)", theme);
            let weak_submit = weak_for_speed.clone();
            input.on_submit(move |val, _window, app| {
                let _ = weak_submit.update(app, |main, cx| {
                    main.submit_custom_speed(&val, cx);
                });
            });
            input
        });

        let settings_view = cx.new(|cx| SettingsView::new(Arc::clone(&shared), theme, cx));
        // P2 #4: Re-render MainView whenever SettingsView calls `cx.notify()` (even while idle).
        cx.observe(&settings_view, |_, _, cx| cx.notify()).detach();

        cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_window_size(window, cx)
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if this.window_active {
                this.poll_clipboard(cx);
                // LG-008: snapshots arriving while inactive are stored but not painted;
                // repaint once on activation so nothing stale is shown.
                cx.notify();
            }
        })
        .detach();

        let shared_close = Arc::clone(&shared);
        window.on_window_should_close(cx, move |window, _cx| {
            // Block the default WM_CLOSE destruction (return false): DefWindowProc would
            // destroy the HWND re-entrantly inside GPUI's window procedure, after which the
            // drop-path RevokeDragDrop(hwnd) fails and the OLE drop target keeps the
            // window's Rc<WindowsWindowInner> (and DirectX renderer) alive - measured as
            // ~16 MB and ~10 handles leaked per reopen. The mode watcher removes the window
            // through Window::remove_window(), which drops GPUI's Window and runs
            // RevokeDragDrop/DestroyWindow on the still-valid HWND (the minimize path).
            if shared_close.current_mode() == AppMode::Full {
                let behavior = shared_close.config_snapshot().close_behavior;
                let next = match behavior {
                    CloseBehavior::MinimizeToTray => AppMode::Tray,
                    CloseBehavior::Quit => AppMode::Quit,
                };
                if !shared_close.request_mode(next) {
                    // The mode request was dropped (Quit already absorbing or
                    // the engine is shutting down): remove the window directly
                    // instead of stranding it as a no-op zombie. This trades the
                    // mode-watcher path above for the same remove_window() call,
                    // accepting the already-mitigated leak path over a dead X.
                    window.remove_window();
                }
            }
            false
        });

        // Subscribe to 20 Hz engine snapshots.
        let mut rx = shared.engine.subscribe();
        let weak_self = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while rx.changed().await.is_ok() {
                let next_snap = rx.borrow().clone();
                let updated = weak_self.update(cx, |this, cx| {
                    let now = Instant::now();
                    let speed_changed = this.speed_display.ingest(now, &next_snap);
                    if speed_changed {
                        let shown = this.speed_display.total();
                        this.push_speed_sample(shown);
                    }
                    // LG-008: membership scans run only when the id set changed, and
                    // completions are detected from the stats counter — a progress-only
                    // snapshot no longer walks every row twice at 20 Hz.
                    let membership_changed =
                        this.scanned_ids_revision != Some(next_snap.ids_revision);
                    if membership_changed {
                        for item in next_snap.items.iter() {
                            if this.seen_ids.insert(item.id) {
                                this.pending_taskbar_flash = true;
                            }
                            if matches!(item.status, DownloadStatus::Completed) {
                                this.seen_completed.insert(item.id);
                            }
                        }
                        this.scanned_ids_revision = Some(next_snap.ids_revision);
                    }
                    let newly_completed =
                        next_snap.stats.total_completed_count > this.last_completed_count;
                    if newly_completed {
                        this.last_completed_count = next_snap.stats.total_completed_count;
                    }
                    if newly_completed && next_snap.running_tasks == 0 && !next_snap.has_queued {
                        let act = this.shared.after_completion_action();
                        if matches!(
                            act,
                            AfterCompletionAction::Sleep | AfterCompletionAction::Shutdown
                        ) {
                            // Single-flight: the tray monitor may have armed it first.
                            this.shared.arm_power_countdown(act);
                        }
                        if this.power_countdown.is_none() && this.shared.power_countdown().is_some()
                        {
                            this.start_power_display(cx);
                        }
                    }
                    if let Some(countdown) = this.shared.power_countdown() {
                        this.power_countdown = Some((countdown.action, countdown.remaining_secs()));
                    }
                    let structural =
                        membership_changed || newly_completed || this.power_countdown.is_some();
                    // LG-R19-101: while Settings is open every notify re-renders the
                    // whole panel (all cards) at up to 20 Hz under download; throttle
                    // snapshot-driven notifies to ≤1 Hz. Tradeoff: the updates hint
                    // and taskbar progress then refresh at ≤1 Hz while Settings is
                    // open. Settings' own interactions still notify promptly via
                    // `cx.observe(settings_view)`, and with Settings closed
                    // `settings_notify_allowed` always passes (no behavior change).
                    let should_notify = main_snapshot_should_notify(
                        &this.snapshot,
                        &next_snap,
                        speed_changed,
                        structural,
                        this.window_active,
                    ) && settings_notify_allowed(
                        this.show_settings,
                        this.last_snapshot_notify,
                        now,
                    );
                    this.snapshot = next_snap;
                    if this.snapshot.ids_revision != this.pruned_ids_revision {
                        this.prune_removed_rows();
                        this.pruned_ids_revision = this.snapshot.ids_revision;
                    }
                    if should_notify {
                        this.last_snapshot_notify = Some(now);
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Watch atomic AppMode transitions from Tray / IPC.
        let mut mode_rx = shared.subscribe_mode();
        cx.spawn_in(window, async move |_, window_cx| {
            loop {
                if *mode_rx.borrow() != AppMode::Full {
                    let _ = window_cx.update(|window, _| {
                        window.remove_window();
                    });
                    break;
                }
                if mode_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Watch for native titlebar Minimize (`_`) -> Tray, but only when
        // `close_behavior` is MinimizeToTray (LG-052); with Quit it stays a
        // normal taskbar minimize. (Tray keeps the single Application resident.)
        let shared_min = Arc::clone(&shared);
        cx.spawn_in(window, async move |_, window_cx| {
            let mut wait = MINIMIZE_POLL_INTERVAL;
            loop {
                window_cx.background_executor().timer(wait).await;
                let minimized = window_cx.update(|window, _| {
                    wait = if window.is_window_active() {
                        MINIMIZE_POLL_INTERVAL
                    } else {
                        MINIMIZE_IDLE_POLL_INTERVAL
                    };
                    hwnd_from_window(window).is_some_and(is_window_minimized)
                });
                match minimized {
                    Ok(true) => {
                        // LG-052: `_` follows the close setting instead of always
                        // hiding to the Tray; with Quit the window simply stays
                        // minimized on the taskbar and polling continues.
                        if shared_min.config_snapshot().close_behavior
                            == CloseBehavior::MinimizeToTray
                        {
                            shared_min.request_mode(AppMode::Tray);
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();

        // Clipboard sniffer: poll on a timer instead of reading the clipboard on every
        // render. The loop ends when the view is dropped (window closed / Tray mode).
        cx.spawn(async move |weak_self, cx| {
            loop {
                let Ok(wait) = weak_self.update(cx, |this, cx| {
                    this.poll_clipboard(cx);
                    if this.window_active {
                        CLIPBOARD_POLL_INTERVAL
                    } else {
                        CLIPBOARD_IDLE_POLL_INTERVAL
                    }
                }) else {
                    break;
                };
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();

        let taskbar = TaskbarProgress::new().ok();
        let seen_ids = snapshot.items.iter().map(|i| i.id).collect();
        let seen_completed = snapshot
            .items
            .iter()
            .filter(|i| matches!(i.status, DownloadStatus::Completed))
            .map(|i| i.id)
            .collect();
        let pruned_ids_revision = snapshot.ids_revision;
        let initial_completed_count = snapshot.stats.total_completed_count;

        let mut this = Self {
            shared,
            focus_handle: cx.focus_handle(),
            url_input,
            search_input,
            custom_speed_input,
            settings_view,
            snapshot,
            status_filter: StatusFilter::All,
            show_settings: false,
            last_snapshot_notify: None,
            show_speed_menu: false,
            speed_menu_was_open: false,
            status_error: None,
            taskbar,
            last_taskbar_progress: None,
            pending_taskbar_flash: false,
            pruned_ids_revision,
            scanned_ids_revision: Some(pruned_ids_revision),
            last_completed_count: initial_completed_count,
            last_theme: theme,
            theme_cache: ThemeCache::default(),
            applied_frame: None,
            density: crate::config::Density::default(),
            seen_ids,
            hash_states: HashMap::new(),
            row_caches: HashMap::new(),
            speed_history: VecDeque::from(vec![0; SPARKLINE_SAMPLES]),
            speed_display,
            dismissed_clipboard: RecentSet::new(DISMISSED_CLIPBOARD_CAP),
            window_active: true,
            clipboard_busy: false,
            last_clipboard_seq: None,
            last_clipboard_fingerprint: None,
            clipboard_bound_hash: None,
            clipboard_candidate: None,
            clipboard_listed_cache: None,
            row_index_cache: None,
            speed_label_cache: None,
            hit_count_cache: None,
            last_copied_hash: None,
            speed_input_error: None,
            armed_delete: None,
            armed_epoch: 0,
            armed_clear_completed: false,
            clear_epoch: 0,
            size_save_epoch: 0,
            url_submit_epoch: 0,
            duplicate_prompt: None,
            seen_completed,
            power_countdown: None,
            focus_handles: HashMap::new(),
            zip_return_focus: None,
            zip_return_id: None,
            list_scroll: UniformListScrollHandle::new(),
            pending_scroll_id: None,
            query_was_nonempty: false,
            settings_return_focus: None,
            pending_focus_restore: None,
            context_menu: None,
            context_menu_was_open: false,
            last_context_menu_id: None,
            zip_preview: ZipPreviewController::new(),
            #[cfg(feature = "chaos-hook")]
            chaos_scroll_handle: gpui::UniformListScrollHandle::new(),
        };
        if this.shared.power_countdown().is_some() {
            this.start_power_display(cx);
        }
        // Put the caret in the intake field so Ctrl+V/Ctrl+F work without a first click.
        window.focus(&this.url_input.read(cx).focus_handle(cx));
        this
    }

    /// Mirrors the shared power countdown into the banner once per half second. Execution is
    /// owned by the tray monitor, so closing to Tray keeps the countdown alive.
    fn start_power_display(&mut self, cx: &mut Context<Self>) {
        self.power_countdown = self
            .shared
            .power_countdown()
            .map(|countdown| (countdown.action, countdown.remaining_secs()));
        cx.notify();
        cx.spawn(async move |weak_self, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let still_armed =
                    weak_self.update(cx, |this, cx| match this.shared.power_countdown() {
                        Some(countdown) => {
                            this.power_countdown =
                                Some((countdown.action, countdown.remaining_secs()));
                            cx.notify();
                            true
                        }
                        None => {
                            this.power_countdown = None;
                            cx.notify();
                            false
                        }
                    });
                if !matches!(still_armed, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn push_speed_sample(&mut self, bps: u64) {
        if self.speed_history.len() >= SPARKLINE_SAMPLES {
            self.speed_history.pop_front();
        }
        self.speed_history.push_back(bps);
    }

    fn verify_sha256(&mut self, id: DownloadId, path: PathBuf, cx: &mut Context<Self>) {
        self.hash_states.insert(id, HashVerifyState::Computing);
        cx.notify();

        // The clipboard is only ever read here (as the user-supplied expected digest); the computed
        // digest is shown in the row and copied only through the explicit Copy button. Both the
        // hash and the clipboard read run off the UI thread (RB-25).
        let last_copied = self.last_copied_hash.clone();
        cx.spawn(async move |weak_self, cx| {
            let (result, clip_text) = cx
                .background_executor()
                .spawn(async move {
                    let result = compute_sha256_hex(&path);
                    let clip_text = crate::io::win32_clipboard::read_text();
                    (result, clip_text)
                })
                .await;
            let clip_hash = usable_clipboard_hash(clip_text.as_deref(), last_copied.as_deref());

            let _ = weak_self.update(cx, |this, cx| {
                let computed = result.ok();
                let state = decide_hash_state(computed.as_deref(), clip_hash.as_deref());
                this.hash_states.insert(id, state);
                cx.notify();
            });
        })
        .detach();
    }

    /// Explicit user action: copy the full computed digest of row `id` to the clipboard.
    fn copy_hash(&mut self, id: DownloadId, cx: &mut Context<Self>) {
        #[cfg(feature = "chaos-hook")]
        if crate::chaos_hook::block_tabu("clipboard-write") {
            let _ = (id, cx);
            return;
        }
        if let Some(HashVerifyState::Computed(hex)) = self.hash_states.get(&id) {
            let hex = hex.as_str().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(hex.clone()));
            self.last_copied_hash = Some(hex);
            cx.notify();
        }
    }

    /// Starts one background clipboard read if none is in flight (RB-25).
    fn poll_clipboard(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "chaos-hook")]
        if crate::chaos_hook::is_active() {
            let _ = cx;
            return;
        }
        // LG-023: the sniffer is opt-out via `clipboard_monitor` (default on).
        // Explicit paste (Ctrl+V / paste button) is unaffected. When disabled,
        // drop any pending suggestion so its chip disappears too.
        if !self.shared.config_arc().clipboard_monitor {
            self.clipboard_candidate = None;
            self.clipboard_bound_hash = None;
            return;
        }
        if self.clipboard_busy {
            return;
        }
        // P-11: `GetClipboardSequenceNumber` is a lock-free query; an unchanged clipboard skips
        // the executor spawn and `OpenClipboard` entirely. Sequence 0 (no access) always polls.
        let seq = crate::io::win32_clipboard::sequence_number();
        if seq != 0 && self.last_clipboard_seq == Some(seq) {
            return;
        }
        self.clipboard_busy = true;
        cx.spawn(async move |weak_self, cx| {
            let (attempt, seq_before) = cx
                .background_executor()
                .spawn(async {
                    let seq_before = crate::io::win32_clipboard::sequence_number();
                    let attempt = crate::io::win32_clipboard::read_clipboard();
                    (attempt, seq_before)
                })
                .await;
            let _ = weak_self.update(cx, |this, cx| {
                this.clipboard_busy = false;
                match attempt {
                    crate::io::win32_clipboard::ClipboardRead::Text(text) => {
                        this.last_clipboard_seq = Some(seq_before);
                        this.apply_clipboard_text(Some(text), cx);
                    }
                    crate::io::win32_clipboard::ClipboardRead::NoText => {
                        this.last_clipboard_seq = Some(seq_before);
                        this.apply_clipboard_text(None, cx);
                    }
                    crate::io::win32_clipboard::ClipboardRead::Unavailable => {
                        // Keep the previous sequence so the next poll retries a locked clipboard.
                    }
                }
            });
        })
        .detach();
    }

    fn apply_clipboard_text(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        // LG-023: a read that was in flight when the toggle turned off must not
        // resurrect a suggestion.
        if !self.shared.config_arc().clipboard_monitor {
            self.clipboard_candidate = None;
            self.clipboard_bound_hash = None;
            return;
        }
        let fingerprint = text.as_deref().map(clipboard_fingerprint);
        if fingerprint == self.last_clipboard_fingerprint {
            return;
        }
        // Only a bounded head is scanned for a candidate URL / digest, and
        // only those two results (plus the fingerprint) are retained.
        let scan = text.as_deref().map(clipboard_scan_prefix);
        self.clipboard_candidate = scan.and_then(detect_direct_download_url);
        // Bind only a digest from this same snapshot, and only when it has a
        // candidate URL to belong to; a digest-only clipboard binds nothing.
        self.clipboard_bound_hash = if self.clipboard_candidate.is_some() {
            scan.and_then(extract_sha256_from_text).filter(|hash| {
                !self
                    .last_copied_hash
                    .as_deref()
                    .is_some_and(|own| own.eq_ignore_ascii_case(hash))
            })
        } else {
            None
        };
        self.last_clipboard_fingerprint = fingerprint;
        cx.notify();
    }

    /// Reads the clipboard off the UI thread and adds any URL it contains.
    fn paste_clipboard_urls(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak_self, cx| {
            let text = cx
                .background_executor()
                .spawn(async { crate::io::win32_clipboard::read_text() })
                .await;
            if let Some(text) = text {
                let _ = weak_self.update(cx, |this, cx| {
                    this.add_urls_from_text_async(&text, false, cx);
                });
            }
        })
        .detach();
    }

    fn dismiss_clipboard_url(&mut self, url: String, cx: &mut Context<Self>) {
        self.dismissed_clipboard.insert(url);
        cx.notify();
    }

    fn submit_custom_speed(&mut self, raw: &str, cx: &mut Context<Self>) {
        if raw.trim().is_empty() {
            self.speed_input_error = None;
            cx.notify();
            return;
        }
        match parse_speed_limit_mb(raw) {
            Ok(bps) => {
                // LG-R18-007: a tiny positive value is silently raised to
                // MIN_CUSTOM_LIMIT_BPS by the parser; surface that on the
                // speed error/notice line instead. That line only renders
                // inside the open speed menu, which `apply_speed_limit`
                // closes — so for the raised case keep the menu open with
                // the notice (the floored limit is already applied) and
                // leave focus on the input rather than restoring the pill.
                let raised = raw
                    .trim()
                    .replace(',', ".")
                    .parse::<f64>()
                    .is_ok_and(|mb_s| {
                        mb_s > 0.0
                            && ((mb_s * 1024.0 * 1024.0).round() as u64) < MIN_CUSTOM_LIMIT_BPS
                    });
                self.apply_speed_limit(bps, cx);
                if raised {
                    self.show_speed_menu = true;
                    self.speed_input_error = Some("Minimum speed limit is 10 KiB/s".to_string());
                    self.pending_focus_restore = None;
                    cx.notify();
                }
            }
            Err(msg) => {
                self.speed_input_error = Some(msg);
                cx.notify();
            }
        }
    }

    fn on_delete_click(
        &mut self,
        id: DownloadId,
        is_completed: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let armed = self
            .armed_delete
            .and_then(|(armed_id, disk)| (armed_id == id).then_some(disk));
        match delete_click_action(is_completed, shift, armed) {
            DeleteClick::Arm { delete_disk } => {
                self.armed_epoch = self.armed_epoch.wrapping_add(1);
                let epoch = self.armed_epoch;
                self.armed_delete = Some((id, delete_disk));
                cx.notify();
                cx.spawn(async move |weak_self, cx| {
                    cx.background_executor().timer(DELETE_ARM_TIMEOUT).await;
                    let _ = weak_self.update(cx, |this, cx| {
                        if this.armed_epoch == epoch && this.armed_delete.take().is_some() {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            DeleteClick::Remove { delete_disk } => {
                self.armed_delete = None;
                self.shared.engine.cancel_remove(id, delete_disk);
                cx.notify();
            }
        }
    }

    fn on_clear_completed_click(&mut self, cx: &mut Context<Self>) {
        match clear_click_action(self.armed_clear_completed) {
            ClearClick::Arm => {
                self.clear_epoch = self.clear_epoch.wrapping_add(1);
                let epoch = self.clear_epoch;
                self.armed_clear_completed = true;
                cx.notify();
                cx.spawn(async move |weak_self, cx| {
                    cx.background_executor().timer(DELETE_ARM_TIMEOUT).await;
                    let _ = weak_self.update(cx, |this, cx| {
                        if this.clear_epoch == epoch && this.armed_clear_completed {
                            this.armed_clear_completed = false;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            ClearClick::Clear => {
                self.armed_clear_completed = false;
                self.shared.engine.clear_completed();
                cx.notify();
            }
        }
    }

    fn control_handle(
        &mut self,
        id: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        let key = id.into();
        if let Some(handle) = self.focus_handles.get(&key) {
            return handle.clone();
        }
        let handle = cx.focus_handle().tab_stop(true);
        self.focus_handles.insert(key, handle.clone());
        handle
    }

    /// Drops per-row state for downloads removed since the previous snapshot. Without this the
    /// hash cache, seen sets and focus handles grow for the whole session.
    fn prune_removed_rows(&mut self) {
        let live: HashSet<DownloadId> = self.snapshot.items.iter().map(|item| item.id).collect();
        self.seen_ids.retain(|id| live.contains(id));
        self.seen_completed.retain(|id| live.contains(id));
        self.hash_states.retain(|id, _| live.contains(id));
        self.row_caches.retain(|id, _| live.contains(id));
        self.focus_handles
            .retain(|key, _| row_control_id(key).is_none_or(|id| live.contains(&id)));
        if self.armed_delete.is_some_and(|(id, _)| !live.contains(&id)) {
            self.armed_delete = None;
        }
        // With nothing completed left, a leftover armed state must not greet the next
        // completed row as already confirmed.
        if !self.snapshot.has_completed {
            self.armed_clear_completed = false;
        }
    }

    fn sync_taskbar_progress(&mut self, window: &Window) {
        let Some(hwnd) = hwnd_from_window(window) else {
            return;
        };

        if std::mem::take(&mut self.pending_taskbar_flash) {
            flash_taskbar_icon(hwnd);
        }

        let Some(ref taskbar) = self.taskbar else {
            return;
        };

        // P-10: compute the desired (state, permille) first and only issue the explorer COM
        // calls when it changed since the previous frame.
        let desired = if self.snapshot.active_count > 0 {
            (
                TaskbarProgressState::Normal,
                self.snapshot
                    .aggregate_progress
                    .map(|frac| (frac * 1000.0).round() as u64),
            )
        } else if self.snapshot.all_paused {
            (TaskbarProgressState::Paused, None)
        } else if self.snapshot.has_error {
            (TaskbarProgressState::Error, None)
        } else {
            (TaskbarProgressState::NoProgress, None)
        };
        let previous = self.last_taskbar_progress;
        if previous == Some(desired) {
            return;
        }
        let state_changed = previous.map(|(state, _)| state) != Some(desired.0);
        if state_changed {
            taskbar.set_state(hwnd, desired.0);
        }
        if let Some(value) = desired.1
            && (state_changed || previous.and_then(|(_, old)| old) != Some(value))
        {
            taskbar.set_value(hwnd, value, 1000);
        }
        self.last_taskbar_progress = Some(desired);
    }

    /// Adds URLs from user input. Both the single-URL duplicate probe
    /// (`find_existing_completed` runs `is_file()` disk I/O) and the batch intake
    /// itself (filename-collision probes in `add_downloads_batch_detailed`) run on
    /// the background executor (UI-A4 + LG-002); failures come back to the UI thread
    /// through the existing `status_error` / submit-outcome path. `update_input` is
    /// true only for the URL bar submit, which also applies the outcome to the field.
    fn add_urls_from_text_async(&mut self, text: &str, update_input: bool, cx: &mut Context<Self>) {
        let text = text.to_string();
        if update_input {
            self.url_submit_epoch = self.url_submit_epoch.wrapping_add(1);
        }
        let epoch = self.url_submit_epoch;
        let urls = extract_http_urls(&text);
        if urls.is_empty() {
            if !text.trim().is_empty() {
                self.status_error = Some("Enter a valid http:// or https:// URL.".to_string());
                cx.notify();
            }
            return;
        }
        if urls.len() != 1 {
            self.spawn_add_urls_from_text(text, false, update_input, epoch, cx);
            return;
        }
        let url = urls[0].clone();
        let probe_url = url.clone();
        let engine = Arc::clone(&self.shared.engine);
        cx.spawn(async move |weak, cx| {
            let existing = cx
                .background_executor()
                .spawn(async move { engine.find_existing_completed(&probe_url) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if update_input && this.url_submit_epoch != epoch {
                    return;
                }
                if let Some(existing) = existing {
                    this.duplicate_prompt = Some((existing, text.clone()));
                    this.status_error = None;
                    if update_input {
                        this.clear_submitted_url_if_unchanged(&text, cx);
                    }
                    cx.notify();
                    return;
                }
                this.spawn_add_urls_from_text(text, false, update_input, epoch, cx);
            });
        })
        .detach();
    }

    /// Forced add from the duplicate prompt's "Download again" action: skips the
    /// duplicate lookup by design, but still runs filename-collision probes and
    /// intake off the UI thread like every other add path (LG-002).
    fn add_urls_forced_async(&mut self, text: &str, cx: &mut Context<Self>) {
        let epoch = self.url_submit_epoch;
        self.spawn_add_urls_from_text(text.to_string(), true, false, epoch, cx);
    }

    /// Spawns the batch intake (one reserved-name set, one publish) on the
    /// background executor and applies the per-URL failures on the UI thread.
    fn spawn_add_urls_from_text(
        &mut self,
        text: String,
        force_duplicate: bool,
        update_input: bool,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        let urls = extract_http_urls(&text);
        if urls.is_empty() {
            if !text.trim().is_empty() {
                self.status_error = Some("Enter a valid http:// or https:// URL.".to_string());
                cx.notify();
            }
            return;
        }
        self.duplicate_prompt = None;
        // The digest must come from the submitted text itself (paste of
        // "URL + SHA-256", URL bar with both, chip snapshot): an ambient
        // clipboard digest would silently bind to an unrelated typed URL.
        let expected_sha =
            expected_hash_for_urls(urls.len(), Some(&text), self.last_copied_hash.as_deref());
        let engine = Arc::clone(&self.shared.engine);
        // Batch intake (one reserved-name set, one publish) instead of a
        // singular add per URL, which rebuilt the reserved set O(n) each.
        let requests: Vec<AddDownloadRequest> = urls
            .iter()
            .map(|url| AddDownloadRequest {
                url: url.to_string(),
                expected_sha256: expected_sha.clone(),
                force_duplicate,
                ..Default::default()
            })
            .collect();
        let submitted = update_input.then_some(text);
        // Reveal-on-add baseline: a changed engine `ids_revision` after the batch
        // proves a row was inserted (an absorbed duplicate add changes nothing and
        // deliberately does not scroll). One snapshot here is O(N) per submit.
        let baseline_ids_revision = self.shared.engine.snapshot().ids_revision;
        let engine_for_reveal = Arc::clone(&self.shared.engine);
        cx.spawn(async move |weak, cx| {
            let results = cx
                .background_executor()
                .spawn(async move { engine.add_downloads_batch_detailed(requests) })
                .await;
            // `any_success` (reveal-on-add baseline) tracks any Ok outcome;
            // the ids_revision gate below still prevents a scroll when an
            // absorbed duplicate inserted nothing. `created`/`deduped_ids`
            // carry the LG-R15-006 split for the status text.
            let mut any_success = false;
            let mut failed: Vec<(String, String)> = Vec::new();
            let mut deduped_ids: Vec<crate::core::model::DownloadId> = Vec::new();
            let mut created = 0usize;
            for (url, result) in results {
                match result {
                    Ok(outcome) if outcome.is_already_queued() => {
                        any_success = true;
                        deduped_ids.push(outcome.id());
                    }
                    Ok(_) => {
                        any_success = true;
                        created += 1;
                    }
                    Err(err) => failed.push((url, err.to_string())),
                }
            }
            let _ = weak.update(cx, |this, cx| {
                if update_input && this.url_submit_epoch != epoch {
                    return;
                }
                // LG-R15-006: name the already-queued row(s) instead of
                // clearing the URL bar silently; a paused row gets a resume
                // hint (text only — resume stays the row's own action).
                let deduped_status: Option<String> = if deduped_ids.is_empty() {
                    None
                } else {
                    let snapshot = this.shared.engine.snapshot();
                    let describe = |id: crate::core::model::DownloadId| {
                        snapshot
                            .items
                            .iter()
                            .find(|item| item.id == id)
                            .map(|item| {
                                if matches!(item.status, crate::core::model::DownloadStatus::Paused)
                                {
                                    format!(
                                        "Already queued (paused): {} — resume it from the list to continue.",
                                        item.filename
                                    )
                                } else {
                                    format!("Already downloading: {}", item.filename)
                                }
                            })
                    };
                    let first = deduped_ids.first().and_then(|id| describe(*id));
                    match (first, deduped_ids.len()) {
                        (Some(text), 1) => Some(text),
                        (Some(text), n) => {
                            Some(format!("{text} (+{} more already queued)", n - 1))
                        }
                        _ => Some(format!("{} already queued", deduped_ids.len())),
                    }
                };
                // Exact counts for every mixed outcome; the single-dedup
                // name/hint and the first failure text ride along instead of
                // replacing the counts.
                this.status_error = match (created, deduped_ids.len(), failed.as_slice()) {
                    (0, 0, []) => None,
                    (_, _, []) if created > 0 && deduped_ids.is_empty() => None,
                    (0, _, []) => deduped_status.clone(),
                    _ => {
                        let counts =
                            batch_counts_label(created, deduped_ids.len(), failed.len())
                                .unwrap_or_default();
                        let mut text = counts;
                        if created == 0
                            && let Some(named) = &deduped_status
                        {
                            text = format!("{text} \u{00B7} {named}");
                        }
                        if let Some((_, err)) = failed.first() {
                            text = format!("{text}: {err}");
                        }
                        Some(text)
                    }
                };
                if let Some(submitted) = submitted.as_deref() {
                    let failed_urls = failed.iter().map(|(url, _)| url.clone()).collect();
                    this.apply_submit_outcome(submitted, failed_urls, cx);
                }
                // Own-add reveal: the fresh engine snapshot's front row is the last
                // inserted one (`push_front` per batch item). Arm only when the
                // membership revision actually moved.
                if any_success {
                    let fresh = engine_for_reveal.snapshot();
                    if fresh.ids_revision != baseline_ids_revision
                        && let Some(front) = fresh.items.front()
                    {
                        this.pending_scroll_id = Some(front.id);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_submitted_url_if_unchanged(&mut self, submitted: &str, cx: &mut Context<Self>) {
        if self.url_input.read(cx).text().trim() == submitted.trim() {
            self.url_input.update(cx, |input, cx| input.clear(cx));
        }
    }

    /// Applies the per-URL batch outcome to the URL bar: clear it when every URL
    /// was queued, or keep only the failed URLs so a resubmit cannot re-add the rest.
    fn apply_submit_outcome(
        &mut self,
        submitted: &str,
        failed: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        // Keep whatever the user typed while the duplicate probe/add ran.
        if self.url_input.read(cx).text().trim() != submitted.trim() {
            return;
        }
        if failed.is_empty() {
            self.url_input.update(cx, |input, cx| input.clear(cx));
        } else {
            let remaining = failed.join(" ");
            self.url_input
                .update(cx, |input, cx| input.set_text(remaining, cx));
        }
    }

    fn submit_url_bar(&mut self, cx: &mut Context<Self>) {
        let text = self.url_input.read(cx).text().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.add_urls_from_text_async(&text, true, cx);
    }

    fn on_main_paste(&mut self, _: &MainPaste, _: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            return;
        }
        self.paste_clipboard_urls(cx);
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_settings {
            self.show_settings = false;
            cx.notify();
        }
        cx.focus_view(&self.search_input, window);
    }

    fn on_close_overlay(&mut self, _: &CloseOverlay, _: &mut Window, cx: &mut Context<Self>) {
        if self.zip_preview.current().is_some() {
            self.close_zip_preview(cx);
        } else if let Some(menu) = self.context_menu.take() {
            self.context_menu_was_open = false;
            self.last_context_menu_id = None;
            self.pending_scroll_id = Some(menu.id);
            if let Some(handle) = self.row_caches.get(&menu.id).and_then(|cache| {
                cache
                    .open_handle
                    .clone()
                    .or_else(|| cache.toggle_handle.clone())
            }) {
                self.pending_focus_restore = Some(handle);
            }
        } else if self.show_speed_menu {
            self.show_speed_menu = false;
            self.speed_input_error = None;
            let handle = self.control_handle("speed-pill", cx);
            self.pending_focus_restore = Some(handle);
        } else if self.duplicate_prompt.is_some() {
            let handle = self.url_input.read(cx).focus_handle(cx);
            self.pending_focus_restore = Some(handle);
            self.duplicate_prompt = None;
        } else if self.power_countdown.is_some() {
            let handle = self.url_input.read(cx).focus_handle(cx);
            self.pending_focus_restore = Some(handle);
            self.shared.cancel_power_countdown();
            self.shared
                .set_after_completion_action(AfterCompletionAction::None);
            self.power_countdown = None;
        } else if let Some((url, _)) = self.clipboard_candidate.clone() {
            let handle = self.url_input.read(cx).focus_handle(cx);
            self.pending_focus_restore = Some(handle);
            self.dismiss_clipboard_url(url, cx);
        } else {
            return;
        }
        cx.notify();
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
        self.trap_focus_in_modal(window, true);
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
        self.trap_focus_in_modal(window, false);
    }

    /// LG-019: while a modal overlay is open, Tab/Shift+Tab must stay inside it.
    /// GPUI has no focus-trap primitive here, so step normally first and only
    /// redirect when the step escaped the overlay (focus landed on a background
    /// control behind the backdrop, or had not entered the overlay at all):
    /// forward wraps to the overlay's first item, backward to its last. Zip
    /// preview takes precedence — opening it clears the context menu.
    fn trap_focus_in_modal(&mut self, window: &mut Window, forward: bool) {
        if let Some(state) = self.zip_preview.current() {
            let entry_count = state.entries().len();
            let focused_in_zip = [
                "zip-close-btn",
                "zip-all-btn",
                "zip-none-btn",
                "zip-extract-btn",
            ]
            .iter()
            .any(|key| {
                self.focus_handles
                    .get(&SharedString::from(*key))
                    .is_some_and(|handle| handle.is_focused(window))
            }) || (0..entry_count).any(|index| {
                self.focus_handles
                    .get(&SharedString::from(format!("zip-entry-{index}")))
                    .is_some_and(|handle| handle.is_focused(window))
            });
            if !focused_in_zip {
                let key = if forward {
                    "zip-close-btn"
                } else {
                    "zip-extract-btn"
                };
                if let Some(handle) = self.focus_handles.get(&SharedString::from(key)).cloned() {
                    window.focus(&handle);
                }
            }
            return;
        }
        let Some(menu) = self.context_menu.clone() else {
            return;
        };
        if menu
            .handles
            .values()
            .any(|handle| handle.is_focused(window))
        {
            return;
        }
        let Some(item) = self
            .snapshot
            .items
            .iter()
            .find(|item| item.id == menu.id)
            .cloned()
        else {
            return;
        };
        let is_completed = item.status.is_terminal();
        let is_finalizing = matches!(item.status, DownloadStatus::Finalizing);
        let (first, last) =
            context_menu_trap_bounds(is_completed, is_finalizing, looks_like_zip_url(&item.url));
        if let Some(handle) = menu.handles.get(if forward { first } else { last }) {
            window.focus(handle);
        }
    }

    fn toggle_after_hook(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "chaos-hook")]
        if crate::chaos_hook::block_tabu("after-hook") {
            let _ = cx;
            return;
        }
        let next = match self.shared.after_completion_action() {
            AfterCompletionAction::None => AfterCompletionAction::OpenFolder,
            AfterCompletionAction::OpenFolder => AfterCompletionAction::Sleep,
            AfterCompletionAction::Sleep => AfterCompletionAction::Shutdown,
            AfterCompletionAction::Shutdown => AfterCompletionAction::None,
        };
        // Changing the hook cancels any countdown armed for the old one.
        self.shared.cancel_power_countdown();
        self.power_countdown = None;
        self.shared.set_after_completion_action(next);
        cx.notify();
    }

    fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        self.shared.toggle_focus_mode();
        self.show_speed_menu = false;
        self.speed_input_error = None;
        // Closing via the pill's mode toggle restores focus like every
        // other speed-menu close path.
        let handle = self.control_handle("speed-pill", cx);
        self.pending_focus_restore = Some(handle);
        cx.notify();
    }

    fn toggle_speed_menu(&mut self, cx: &mut Context<Self>) {
        self.show_speed_menu = !self.show_speed_menu;
        self.speed_input_error = None;
        if !self.show_speed_menu {
            let handle = self.control_handle("speed-pill", cx);
            self.pending_focus_restore = Some(handle);
        }
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_return_focus = self
            .focus_handles
            .get(&gpui::SharedString::from("settings-btn"))
            .cloned();
        self.show_settings = true;
        let handle = self.settings_view.read(cx).panel_focus();
        window.focus(&handle);
        cx.notify();
    }

    /// Destination root for remote-ZIP extraction of `display_name`: the trusted
    /// download folder plus the sanitized archive stem (LG-R20-001/003). The one
    /// composition both the preview length accounting and extraction use.
    fn remote_zip_dest_root(download_dir: &std::path::Path, display_name: &str) -> PathBuf {
        let zip_name = if display_name.trim().is_empty() {
            "archive.zip"
        } else {
            display_name
        };
        let stem = std::path::Path::new(zip_name)
            .file_stem()
            .map(|stem| sanitize_windows_filename(&stem.to_string_lossy()))
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "archive".to_string());
        download_dir.join(stem)
    }

    /// LG-R21-001: full extraction destination root — `remote_zip_dest_root`
    /// plus the matching site rule's subfolder when one applies. The single
    /// pure composition `open_zip_preview` snapshots into the preview (and
    /// derives the prefix length from); extraction reuses that snapshot
    /// verbatim, so a later config/rule change cannot move the target.
    fn remote_zip_dest_root_for(
        download_dir: &std::path::Path,
        display_name: &str,
        subfolder: Option<&std::path::Path>,
    ) -> PathBuf {
        let base = Self::remote_zip_dest_root(download_dir, display_name);
        match subfolder {
            Some(subfolder) => base.join(subfolder),
            None => base,
        }
    }

    /// Opens the Remote-ZIP picker and inspects `item` on the engine runtime.
    fn open_zip_preview(
        &mut self,
        item: Arc<DownloadItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = item.url.clone();
        let display_name = item.filename.clone();
        let headers = remote_zip_headers(&item, &url);
        // LG-R20-003: real destination-root prefix length (mirrors the extraction
        // composition in `extract_selected_zip_entries`) so preview length caps
        // match the extraction caps.
        // LG-R21-001: the composed root (and its download-dir base) are
        // snapshotted into the preview below, before the spawn; extraction
        // uses the snapshot verbatim instead of recomputing from live config.
        let download_dir_snapshot = self.shared.config_snapshot().download_dir.clone();
        let rule_subfolder = self.shared.engine.matching_rule_subfolder(&url);
        let preview_dest_root = Self::remote_zip_dest_root_for(
            &download_dir_snapshot,
            &display_name,
            rule_subfolder.as_deref(),
        );
        let dest_root_prefix_len = crate::core::archive::path_utf16_len(&preview_dest_root);
        // Prune before open() replaces the preview (afterwards the old
        // entry count is gone and the prune would remove nothing).
        self.prune_zip_handles();
        // PREVCACHE-001: a matching, fresh, verifiable cached index is revalidated
        // with one tail fetch in the spawn below instead of a full re-inspection.
        let headers_hash = zip_preview_headers_hash(&url, &headers);
        let cached_index = self.zip_preview.cached_index(&url, headers_hash);
        let cache_url = url.clone();
        let (request_id, cancel_rx) =
            self.zip_preview
                .open(url.clone(), display_name, headers.clone());
        // LG-R21-001: stamp the open-time destination snapshot (incl. the
        // cache-reuse path — this runs before the spawn either way).
        if let Some(state) = self.zip_preview.current_mut() {
            state.dest_root = preview_dest_root.clone();
            state.download_dir = download_dir_snapshot.clone();
        }
        self.context_menu = None;
        self.context_menu_was_open = false;
        self.last_context_menu_id = None;
        self.pending_focus_restore = None;
        self.zip_return_id = Some(item.id);
        self.zip_return_focus = self.row_caches.get(&item.id).and_then(|cache| {
            cache
                .open_handle
                .clone()
                .or_else(|| cache.toggle_handle.clone())
        });
        // Land keyboard focus inside the picker so Tab reaches entries and
        // actions immediately instead of cycling the controls behind it.
        let close_handle = self.control_handle("zip-close-btn", cx);
        window.focus(&close_handle);
        let engine = Arc::clone(&self.shared.engine);
        let rt = engine.runtime_handle();
        let task = cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let inspected = rt.block_on(async move {
                        // PREVCACHE-001: reuse the cached index only after one tail
                        // range fetch confirms the archive is unchanged; any probe
                        // failure (changed, unreachable, cancelled) falls through to
                        // the full inspection below — a cancelled preview's closed
                        // watch aborts that inspection at once, so nothing leaks.
                        let mut reused = None;
                        if let Some(cached) = cached_index
                            && let Ok((validator, total_bytes)) = engine
                                .revalidate_remote_zip(
                                    &url,
                                    &headers,
                                    &cancel_rx,
                                    cached.validator.as_deref(),
                                    cached.total_bytes,
                                )
                                .await
                        {
                            // LG-R20-005: `cached` is the cache's shared Arc.
                            // Reuse it as-is when revalidation confirms the
                            // same identity; only a changed identity pays for
                            // a fresh Arc (the cached entry keeps its own).
                            reused = Some(
                                if validator == cached.validator
                                    && total_bytes == cached.total_bytes
                                {
                                    cached
                                } else {
                                    Arc::new(RemoteZipIndex {
                                        entries: cached.entries.clone(),
                                        validator,
                                        total_bytes,
                                    })
                                },
                            );
                        }
                        match reused {
                            Some(index) => Ok(index),
                            None => engine
                                .inspect_remote_zip(&url, &headers, &cancel_rx)
                                .await
                                .map(Arc::new),
                        }
                    });
                    // LG-R15-003: compute the preview fates here, on the background
                    // executor, so the UI-thread callback below only assigns them.
                    // The inspected index arrives as a shared `Arc` (LG-R20-005);
                    // borrowing its entries for the fates costs no entry clone.
                    inspected.map(|index| {
                        let preview_infos =
                            preview_entry_infos(&index.entries, dest_root_prefix_len);
                        (index, preview_infos)
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !this.zip_preview.is_current(request_id) {
                    return;
                }
                match result {
                    Ok((index, preview_infos)) => {
                        // PREVCACHE-001: remember this index for the next open of the
                        // same URL+headers (stored before `current_mut()` below, which
                        // would borrow the controller).
                        // LG-R20-005: both the cache and the preview hold the same
                        // `Arc<RemoteZipIndex>` — refcount clones, no deep copy.
                        this.zip_preview.store_cache(
                            cache_url.clone(),
                            headers_hash,
                            Arc::clone(&index),
                        );
                        if let Some(state) = this.zip_preview.current_mut() {
                            state.loading = false;
                            // LG-R13-007/008 + LG-R15-003: the preview fates (unsafe
                            // target, sanitized deduped names; the budget is dynamic
                            // selection state, LG-R20-001) were computed in the
                            // background spawn above; assigning them here keeps this
                            // UI-thread callback free of that work. Validator/total
                            // ride along inside the shared index. Then preselect
                            // everything selectable.
                            state.set_entries_precomputed(index, preview_infos);
                            state.select_all();
                        }
                    }
                    Err(err) => {
                        if let Some(state) = this.zip_preview.current_mut() {
                            state.loading = false;
                            state.error = Some(err);
                        }
                    }
                }
                cx.notify();
            });
        });
        // PREVCACHE-002: the outer task handle lives in the preview state, so
        // close/replace (dropping the preview) drops — and thereby cancels — it;
        // the inner background spawn observes the same cancel watch.
        if let Some(state) = self.zip_preview.current_mut() {
            state.inspect_task = Some(task);
        }
        cx.notify();
    }

    fn toggle_zip_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(state) = self.zip_preview.current_mut() {
            state.toggle(index);
        }
        cx.notify();
    }

    fn select_all_zip_entries(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.zip_preview.current_mut() {
            state.select_all();
        }
        cx.notify();
    }

    fn select_no_zip_entries(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.zip_preview.current_mut() {
            state.clear_selection();
        }
        cx.notify();
    }

    fn extract_selected_zip_entries(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.zip_preview.current_mut() else {
            return;
        };
        if state.loading || state.extracting {
            return;
        }
        let entries = state.selected_entries();
        if entries.is_empty() {
            state.error = Some("Select at least one file to extract.".to_string());
            cx.notify();
            return;
        }
        // LG-R20-002: the selected total travels with the outcome so a partial
        // extraction can name "X of Y" on the main status line after close.
        let selected_count = entries.len();

        let url = state.url.clone();
        let headers = state.headers.clone();
        let validator = state.validator().map(str::to_string);
        let total_bytes = state.total_bytes();
        let request_id = state.request_id;
        let cancel_rx = state.cancel_receiver();
        state.extracting = true;
        state.error = None;
        state.result = None;

        // LG-R20-001: thread the trusted download folder (never itself checked)
        // alongside the destination root built below it; the stem+subfolder
        // components below it are reparse-checked before anything is written.
        // LG-R21-001: both come from the open-time snapshot in the preview —
        // the same composition the preview prefix length was derived from —
        // never recomputed from live config (which may have changed, incl.
        // its site-rule subfolders, while the preview was open). The empty
        // fallback only fires for previews never opened via
        // `open_zip_preview`; the production path always stamps a snapshot.
        let (download_dir, dest_root) = if state.dest_root.as_os_str().is_empty() {
            let live_dir = self.shared.config_snapshot().download_dir.clone();
            let live_root = Self::remote_zip_dest_root_for(
                &live_dir,
                &state.display_name,
                self.shared.engine.matching_rule_subfolder(&url).as_deref(),
            );
            (live_dir, live_root)
        } else {
            (state.download_dir.clone(), state.dest_root.clone())
        };

        let engine = Arc::clone(&self.shared.engine);
        let rt = engine.runtime_handle();
        // LG-R20-002: detached on purpose — unlike the inspect task, this
        // task's handle must NOT live in the preview state. Dropping the
        // preview (close/replace) would cancel the GPUI task before its
        // completion callback could surface a partial extraction; detached,
        // the callback still runs and the inner work observes the preview's
        // cancel watch instead.
        cx.spawn(async move |weak, cx| {
            let dest_for_result = dest_root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async move {
                        engine
                            .extract_remote_zip_entries(
                                &url,
                                &headers,
                                &cancel_rx,
                                &entries,
                                validator.as_deref(),
                                total_bytes,
                                dest_root,
                                download_dir,
                            )
                            .await
                    })
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                // LG-R20-002: capture the main-view notice BEFORE the currency
                // check — closing/replacing the preview mid-extraction drops
                // its error/result state, but the outcome itself must survive
                // on the main status line (`status_error`, rendered in the
                // main layout and kept until the next action replaces it).
                let main_notice = match &result {
                    Ok(outcome) if !outcome.written.is_empty() || outcome.skipped_existing > 0 => {
                        Some(extraction_success_notice_with_motw(
                            outcome.written.len(),
                            outcome.skipped_existing,
                            outcome.motw_failures,
                            &dest_for_result,
                        ))
                    }
                    Err(err) => err.main_notice(selected_count),
                    Ok(_) => None,
                };
                if this.zip_preview.is_current(request_id) {
                    if let Some(state) = this.zip_preview.current_mut() {
                        state.extracting = false;
                        match result {
                            Ok(outcome) => {
                                state.result = Some(extraction_success_notice_with_motw(
                                    outcome.written.len(),
                                    outcome.skipped_existing,
                                    outcome.motw_failures,
                                    &dest_for_result,
                                ));
                            }
                            Err(err) => {
                                state.error = Some(err.preview_text(selected_count));
                            }
                        }
                    }
                } else if let Some(notice) = main_notice {
                    this.status_error = Some(notice);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn close_zip_preview(&mut self, cx: &mut Context<Self>) {
        self.prune_zip_handles();
        self.zip_preview.close();
        if let Some(id) = self.zip_return_id.take() {
            self.pending_scroll_id = Some(id);
        }
        let handle = self
            .zip_return_focus
            .take()
            .unwrap_or_else(|| self.url_input.read(cx).focus_handle(cx));
        self.pending_focus_restore = Some(handle);
        cx.notify();
    }

    fn prune_zip_handles(&mut self) {
        // Prefix-based: handles beyond the current entry count (open-over-
        // open) must go too, not just indices below the old count.
        self.focus_handles
            .retain(|key, _| !key.starts_with("zip-entry-"));
    }

    fn run_empty_action(&mut self, cx: &mut Context<Self>) {
        if self.snapshot.items.is_empty() {
            self.paste_clipboard_urls(cx);
        } else {
            self.status_filter = StatusFilter::All;
            self.search_input
                .update(cx, |input, cx| input.set_text(String::new(), cx));
            cx.notify();
        }
    }

    /// Persists the restored (non-maximized) window size shortly after the user stops resizing.
    fn remember_window_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_maximized()
            || window.is_fullscreen()
            || hwnd_from_window(window).is_some_and(is_window_minimized)
        {
            return;
        }
        let logical = window.window_bounds().get_bounds().size;
        let (w, h) = (
            f32::from(logical.width).round(),
            f32::from(logical.height).round(),
        );
        if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 {
            return;
        }
        let wanted = MainWindowSize {
            width: w as u32,
            height: h as u32,
        }
        .clamped();
        if self.shared.config_snapshot().main_window_size == Some(wanted) {
            return;
        }
        self.size_save_epoch += 1;
        let epoch = self.size_save_epoch;
        let shared = Arc::clone(&self.shared);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            let still_latest = this
                .update(cx, |this, _| this.size_save_epoch == epoch)
                .unwrap_or(false);
            if still_latest {
                shared.update_config(|cfg| cfg.main_window_size = Some(wanted));
            }
        })
        .detach();
    }

    fn update_row_url(&mut self, id: DownloadId, cx: &mut Context<Self>) {
        let raw = self.url_input.read(cx).text().trim().to_string();
        if raw.is_empty() {
            self.status_error =
                Some("Paste the new URL in the bar above, then click Update URL.".to_string());
            cx.notify();
            return;
        }
        // Relinking rewrites the resume metadata (with fsync), so it stays off the UI thread.
        let engine = Arc::clone(&self.shared.engine);
        let submitted = raw.clone();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { engine.update_url(id, raw) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        // Keep whatever the user typed in the meantime.
                        if this.url_input.read(cx).text().trim() == submitted {
                            this.url_input
                                .update(cx, |input, cx| input.set_text(String::new(), cx));
                        }
                        this.status_error = None;
                    }
                    Err(err) => this.status_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        let paths = paths.paths().to_vec();
        if paths.is_empty() {
            return;
        }
        // RB-26: a dropped `.url` file is opened and read (up to 64 KiB each); parse it on the
        // background executor so a drop from a slow or network folder cannot freeze the window.
        cx.spawn(async move |weak, cx| {
            let urls = cx
                .background_executor()
                .spawn(async move { extract_urls_from_external_paths(&paths) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                for url in urls {
                    this.add_urls_from_text_async(&url, false, cx);
                }
            });
        })
        .detach();
    }

    fn apply_speed_limit(&mut self, bps: u64, cx: &mut Context<Self>) {
        self.shared.set_manual_speed_limit(bps);
        self.show_speed_menu = false;
        self.speed_input_error = None;
        let handle = self.control_handle("speed-pill", cx);
        self.pending_focus_restore = Some(handle);
        cx.notify();
    }

    #[cfg(feature = "chaos-hook")]
    fn chaos_focus_inside_modal(&self, window: &Window) -> Option<bool> {
        if let Some(state) = self.zip_preview.current() {
            let entry_count = state.entries().len();
            let inside = [
                "zip-close-btn",
                "zip-all-btn",
                "zip-none-btn",
                "zip-extract-btn",
            ]
            .iter()
            .any(|key| {
                self.focus_handles
                    .get(&SharedString::from(*key))
                    .is_some_and(|handle| handle.is_focused(window))
            }) || (0..entry_count).any(|index| {
                self.focus_handles
                    .get(&SharedString::from(format!("zip-entry-{index}")))
                    .is_some_and(|handle| handle.is_focused(window))
            });
            return Some(inside);
        }
        if let Some(menu) = self.context_menu.as_ref() {
            let inside = menu
                .handles
                .values()
                .any(|handle| handle.is_focused(window));
            return Some(inside);
        }
        None
    }

    #[cfg(feature = "chaos-hook")]
    fn chaos_focused_control_id(&self, window: &Window, cx: &Context<Self>) -> Option<String> {
        if self.url_input.read(cx).focus_handle(cx).is_focused(window) {
            return Some("url-input".to_string());
        }
        if self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            return Some("search-input".to_string());
        }
        if self
            .custom_speed_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            return Some("custom-speed-input".to_string());
        }
        if let Some(menu) = self.context_menu.as_ref()
            && let Some((key, _)) = menu.handles.iter().find(|(_, h)| h.is_focused(window))
        {
            return Some(key.to_string());
        }
        self.focus_handles
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map(|(key, _)| key.to_string())
    }

    #[cfg(feature = "chaos-hook")]
    fn publish_chaos_state(&self, window: &Window, cx: &Context<Self>) {
        if !crate::chaos_hook::is_active() {
            return;
        }
        let zip_state = self.zip_preview.current();
        let (settings_nav, settings_scroll_y) = if self.show_settings {
            let (nav, scroll_y) = self.settings_view.read(cx).chaos_state();
            (Some(nav), Some(scroll_y))
        } else {
            (None, None)
        };
        let overlays = crate::chaos_hook::ChaosOverlayState {
            show_settings: self.show_settings,
            context_menu_id: self.context_menu.as_ref().map(|m| m.id.0),
            zip_preview_open: zip_state.is_some(),
            zip_preview_loading: zip_state.is_some_and(|s| s.loading),
            zip_preview_extracting: zip_state.is_some_and(|s| s.extracting),
            zip_preview_entry_count: zip_state.map_or(0, |s| s.entries().len()),
            zip_preview_selected_count: zip_state.map_or(0, |s| s.selected.len()),
            show_speed_menu: self.show_speed_menu,
            duplicate_prompt_open: self.duplicate_prompt.is_some(),
            power_countdown_active: self.power_countdown.is_some(),
            clipboard_candidate_open: self.clipboard_candidate.is_some(),
            armed_delete_id: self.armed_delete.map(|(id, _)| id.0),
            armed_clear_completed: self.armed_clear_completed,
        };
        let status_filter = match self.status_filter {
            StatusFilter::All => "All",
            StatusFilter::Active => "Active",
            StatusFilter::Paused => "Paused",
            StatusFilter::Completed => "Completed",
            StatusFilter::Failed => "Failed",
        };
        let input = crate::chaos_hook::ChaosViewInput {
            mode: "Full",
            window_active: window.is_window_active(),
            window_bounds: crate::chaos_hook::window_bounds_rect(window),
            overlays,
            status_filter: status_filter.to_string(),
            search_text: self.search_input.read(cx).text().to_string(),
            url_input_len: self.url_input.read(cx).text().len(),
            focus_inside_modal: self.chaos_focus_inside_modal(window),
            focused_control_id: self.chaos_focused_control_id(window, cx),
            download_scroll_y: crate::chaos_hook::uniform_scroll_y(&self.chaos_scroll_handle),
            zip_scroll_y: zip_state.and_then(|s| crate::chaos_hook::uniform_scroll_y(&s.scroll)),
            settings_nav,
            settings_scroll_y,
            mini_pill_collapsed: None,
            mini_hovered: None,
            status_error: self.status_error.clone(),
            config_error: SharedAppContext::last_config_error(),
        };
        crate::chaos_hook::publish(&input, &self.snapshot);
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Context-menu close by activation (Escape sets its own restore):
        // return focus to the row toggle, mirroring the Escape path.
        if self.context_menu_was_open && self.context_menu.is_none() {
            self.context_menu_was_open = false;
            if self.pending_focus_restore.is_none()
                && let Some(id) = self.last_context_menu_id.take()
                && let Some(handle) = self.row_caches.get(&id).and_then(|cache| {
                    cache
                        .open_handle
                        .clone()
                        .or_else(|| cache.toggle_handle.clone())
                })
            {
                self.pending_focus_restore = Some(handle);
                self.pending_scroll_id = Some(id);
            }
        } else if self.context_menu.is_some() {
            self.context_menu_was_open = true;
        }
        if let Some(handle) = self.pending_focus_restore.take() {
            window.focus(&handle);
        }
        self.sync_taskbar_progress(window);

        let cfg = self.shared.config_arc();
        let theme = self.theme_cache.get(&cfg);
        self.density = cfg.density;
        let frame = (cfg.main_backdrop, theme.is_dark);
        if self.applied_frame != Some(frame)
            && let Some(hwnd) = hwnd_from_window(window)
        {
            set_immersive_dark_mode(hwnd, theme.is_dark);
            // A transparent GPUI surface is only requested while a material is active: with the
            // default opaque surface DWM has nothing to show through.
            use crate::config::MiniBackdrop;
            use gpui::WindowBackgroundAppearance as Bg;
            // Acrylic uses GPUI's blur-behind accent. Mica is a DWM system backdrop, which only
            // shows through client pixels once the frame is extended over the client area.
            window.set_background_appearance(match cfg.main_backdrop {
                MiniBackdrop::None | MiniBackdrop::Mica => Bg::Opaque,
                MiniBackdrop::Acrylic => Bg::Blurred,
            });
            extend_frame_into_client_area(hwnd, cfg.main_backdrop == MiniBackdrop::Mica);
            apply_window_backdrop(
                hwnd,
                if cfg.main_backdrop == MiniBackdrop::Mica {
                    MiniBackdrop::Mica
                } else {
                    MiniBackdrop::None
                },
            );
            self.applied_frame = Some(frame);
        }
        if self.last_theme != theme {
            self.last_theme = theme;
            self.url_input.update(cx, |i, cx| i.set_theme(theme, cx));
            self.search_input.update(cx, |i, cx| i.set_theme(theme, cx));
            self.custom_speed_input
                .update(cx, |i, cx| i.set_theme(theme, cx));
        }

        if self.show_settings {
            #[cfg(feature = "chaos-hook")]
            self.publish_chaos_state(window, cx);
            let weak_main = cx.entity().downgrade();
            return self
                .settings_view
                .update(cx, |settings, cx| {
                    settings
                        .render_panel(
                            theme,
                            move |_, app| {
                                let _ = weak_main.update(app, |main, cx| {
                                    main.show_settings = false;
                                    let handle =
                                        main.settings_return_focus.take().unwrap_or_else(|| {
                                            main.url_input.read(cx).focus_handle(cx)
                                        });
                                    main.pending_focus_restore = Some(handle);
                                    cx.notify();
                                });
                            },
                            window,
                            cx,
                        )
                        .into_any_element()
                })
                .into_any_element();
        }

        let add_handle = self.control_handle("add-url-btn", cx);
        let filter_handles: [FocusHandle; FILTER_CHIP_IDS.len()] =
            std::array::from_fn(|ix| self.control_handle(FILTER_CHIP_IDS[ix], cx));
        let retry_handle = self.control_handle("retry-failed", cx);
        let clear_handle = self.control_handle("clear-completed", cx);
        let after_handle = self.control_handle("after-hook-btn", cx);
        let focus_handle = self.control_handle("focus-mode-btn", cx);
        let speed_handle = self.control_handle("speed-pill", cx);
        let mini_handle = self.control_handle("mini-btn", cx);
        let settings_handle = self.control_handle("settings-btn", cx);
        let paste_handle = self.control_handle("empty-paste", cx);
        let clear_filter_handle = self.control_handle("empty-clear", cx);
        // Only build the hidden menu's focus handles when it is actually open.
        let pill_handles: Vec<FocusHandle> = if self.show_speed_menu {
            SPEED_PILLS
                .iter()
                .map(|(id, _, _)| self.control_handle(*id, cx))
                .collect()
        } else {
            Vec::new()
        };
        if self.show_speed_menu
            && !self.speed_menu_was_open
            && let Some(first) = pill_handles.first()
        {
            window.focus(first);
        }
        self.speed_menu_was_open = self.show_speed_menu;

        // Borrow the trimmed query instead of allocating a lowercase copy per render;
        // the case-insensitive matcher folds both sides itself.
        let search_query = self.search_input.read(cx).text().trim();
        let has_failed = self.snapshot.has_error;
        // Map visible positions to row indices instead of cloning every item: the row data
        // stays behind the snapshot `Arc` and only the visible rows are borrowed in the
        // list processor below. The unfiltered case needs no Vec at all (see RowIndexMap).
        let mut list_indices = self
            .row_index_cache
            .as_ref()
            .filter(|(key, _)| {
                row_index_cache_hit(
                    key,
                    search_query,
                    self.status_filter,
                    self.snapshot.content_revision,
                )
            })
            .map(|(_, map)| map.clone());
        if list_indices.is_none() {
            let map = RowIndexMap::build(&self.snapshot.items, self.status_filter, search_query);
            self.row_index_cache = Some((
                (
                    search_query.to_string(),
                    self.status_filter,
                    self.snapshot.content_revision,
                ),
                map.clone(),
            ));
            list_indices = Some(map);
        }
        let list_indices = list_indices.unwrap_or_else(|| panic!("cache hit or just built"));
        let has_rows = !list_indices.is_empty();
        // LG-R20-002: cached by (visible, total) — hit ~every frame.
        let hit_count_key = (list_indices.len(), self.snapshot.items.len());
        let hit_count_hit =
            matches!(&self.hit_count_cache, Some((key, _)) if *key == hit_count_key);
        let hit_count_text: SharedString = if hit_count_hit {
            self.hit_count_cache
                .as_ref()
                .unwrap_or_else(|| panic!("cache hit"))
                .1
                .clone()
        } else {
            let label = SharedString::from(filter_hit_count_text(hit_count_key.0, hit_count_key.1));
            self.hit_count_cache = Some((hit_count_key, label.clone()));
            label
        };
        // R15 P3: only count status-hidden filename matches when the empty state can
        // actually show the message (non-empty query, no visible rows).
        let hidden_by_status = if !search_query.is_empty() && !has_rows {
            filename_matches_hidden_by_status_filter(
                &self.snapshot.items,
                self.status_filter,
                search_query,
            )
        } else {
            0
        };
        let no_match_text =
            (!search_query.is_empty()).then(|| no_match_message(search_query, hidden_by_status));
        // `list_indices` above is cached by `(query, filter, content_revision)`: the
        // engine bumps `content_revision` at every status/filename/membership
        // mutation, so unlike an `ids_revision` key this can never serve a stale
        // filtered list after a status-only change (pause/resume/complete, relink
        // rename). The clipboard cache below stays on `ids_revision` because its
        // predicate is URL membership alone.
        if let Some(id) = self.pending_scroll_id {
            match visible_index_of_id(&list_indices, &self.snapshot.items, id) {
                Some(ix) => {
                    self.list_scroll.scroll_to_item(ix, ScrollStrategy::Top);
                    self.pending_scroll_id = None;
                }
                // Present but filtered out: nothing to reveal without changing the filter.
                None if self.snapshot.items.iter().any(|item| item.id == id) => {
                    self.pending_scroll_id = None;
                }
                // Absent: this view's snapshot may lag the engine's; stay armed.
                None => {}
            }
        }
        let query_nonempty = !search_query.is_empty();
        if query_became_nonempty(self.query_was_nonempty, query_nonempty, list_indices.len()) {
            self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.query_was_nonempty = query_nonempty;
        // Reuse the theme and config already resolved for this frame instead of rebuilding them
        // inside the list processor on every paint.
        let row_theme = theme;
        let show_segment_progress = cfg.show_segment_progress;
        // P-21: sample the clock once per render frame instead of once per finalizing row.
        let now_unix = unix_now_secs();
        let download_list = uniform_list(
            "download-rows",
            list_indices.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                // Clone the snapshot Arc once per processor invocation and borrow
                // rows from it, instead of one Arc clone per visible row per frame.
                let items = Arc::clone(&this.snapshot.items);
                range
                    .filter_map(|ix| {
                        let row_ix = list_indices.get(ix)?;
                        let item = items.get(row_ix)?;
                        let id = item.id;
                        let hash_state = this.hash_states.get(&id).cloned();
                        let delete_armed = this
                            .armed_delete
                            .is_some_and(|(armed_id, _)| armed_id == id);
                        Some(
                            div()
                                .w_full()
                                .child(this.render_download_row(
                                    item,
                                    RowView {
                                        shown_speed_bps: this.speed_display.row(id),
                                        show_segments: show_segment_progress,
                                        hash_state: hash_state.as_ref(),
                                        delete_armed,
                                        now_unix,
                                    },
                                    row_theme,
                                    window,
                                    cx,
                                ))
                                .into_any_element(),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.list_scroll.clone())
        .size_full();
        #[cfg(feature = "chaos-hook")]
        let download_list = download_list.track_scroll(self.chaos_scroll_handle.clone());

        // Detection result is cached by the poller; render only applies the cheap filters.
        // The O(N) duplicate-URL scan is cached by `(clipboard fingerprint, ids_revision)` so a
        // visible clipboard candidate no longer walks all rows on every 20 Hz frame (P-10).
        let clipboard_suggestion = match self.clipboard_candidate.clone() {
            Some(candidate) if !self.dismissed_clipboard.contains(&candidate.0) => {
                let key = (self.last_clipboard_fingerprint, self.snapshot.ids_revision);
                let listed = match self.clipboard_listed_cache {
                    Some((cached_key, listed)) if cached_key == key => listed,
                    _ => {
                        let listed = clipboard_url_is_listed(
                            &candidate.0,
                            self.snapshot.items.iter().map(|item| item.url.as_str()),
                        );
                        self.clipboard_listed_cache = Some((key, listed));
                        listed
                    }
                };
                (!listed).then(|| (candidate, self.clipboard_bound_hash.clone()))
            }
            _ => None,
        };
        // Focus handles for the banner/ZIP actions below, created up front so
        // the builder closures only borrow them.
        let dup_open_handle = self.control_handle("dup-open-btn", cx);
        let dup_again_handle = self.control_handle("dup-again-btn", cx);
        let dup_dismiss_handle = self.control_handle("dup-dismiss-btn", cx);
        let power_cancel_handle = self.control_handle("power-cancel-btn", cx);
        let clip_add_handle = self.control_handle("clip-add-btn", cx);
        let clip_dismiss_handle = self.control_handle("clip-dismiss-btn", cx);
        let zip_close_handle = self.control_handle("zip-close-btn", cx);
        let zip_all_handle = self.control_handle("zip-all-btn", cx);
        let zip_none_handle = self.control_handle("zip-none-btn", cx);
        let zip_extract_handle = self.control_handle("zip-extract-btn", cx);

        let max_speed = self
            .speed_history
            .iter()
            .copied()
            .max()
            .unwrap_or(1)
            .max(1024);
        let sparkline_bars: Vec<_> = self
            .speed_history
            .iter()
            .map(|&bps| {
                let h_px = if bps == 0 {
                    2.0
                } else {
                    ((bps as f32 / max_speed as f32) * 14.0).clamp(2.0, 14.0)
                };
                div().w(px(2.0)).h(px(h_px)).rounded_sm().bg(if bps > 0 {
                    theme.accent
                } else {
                    theme.border
                })
            })
            .collect();

        let focus_active = self.shared.focus_active();
        let has_completed = self.snapshot.has_completed;
        let clear_completed_label = if self.armed_clear_completed {
            "Confirm clear"
        } else {
            "Clear completed"
        };
        // LG-R20-002: cached by (speed_limit_bps, focus_active) — hit
        // ~always; the miss path builds one buffer via `push_format_speed`.
        let speed_label_key = (self.snapshot.speed_limit_bps, focus_active);
        let speed_label_hit =
            matches!(&self.speed_label_cache, Some((key, _)) if *key == speed_label_key);
        let speed_label: SharedString = if speed_label_hit {
            self.speed_label_cache
                .as_ref()
                .unwrap_or_else(|| panic!("cache hit"))
                .1
                .clone()
        } else {
            let mut buf = String::new();
            if self.snapshot.speed_limit_bps == 0 {
                buf.push_str("Unlimited");
            } else {
                if focus_active {
                    buf.push_str("Focus · ");
                }
                push_format_speed(&mut buf, self.snapshot.speed_limit_bps);
            }
            let label = SharedString::from(buf);
            self.speed_label_cache = Some((speed_label_key, label.clone()));
            label
        };

        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.window_bg)
            .text_color(theme.text_primary)
            .key_context("LeanGetMain")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_main_paste))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_close_overlay))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_drop::<ExternalPaths>(cx.listener(Self::on_drop_paths))
            .child(
                // Top intake bar
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_3()
                    .border_b_1()
                    .border_color(theme.hairline)
                    .bg(theme.surface_alt)
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.url_input.clone()))
                            .child(
                                div()
                                    .id("add-url-btn")
                                    .px_3p5()
                                    .h(px(32.0))
                                    .flex()
                                    .items_center()
                                    .rounded(metrics::RADIUS_MD)
                                    .bg(theme.primary_bg)
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_fg)
                                    .border_1()
                                    .border_color(if add_handle.is_focused(window) {
                                        theme.primary_fg
                                    } else {
                                        theme.primary_bg
                                    })
                                    .cursor_pointer()
                                    .track_focus(&add_handle)
                                    .tab_stop(true)
                                    .hover(|s| s.bg(theme.primary_hover))
                                    .active(|s| s.bg(theme.primary_hover))
                                    .on_click(cx.listener(|this, _, _, cx| this.submit_url_bar(cx)))
                                    .child("Download"),
                            ),
                    )
                    .when(!self.snapshot.items.is_empty(), |el| {
                        let seg_active_bg =
                            if theme.is_dark { theme.surface_hover } else { theme.bg };
                        let filter_chips = [
                            ("flt-All", "All", StatusFilter::All),
                            ("flt-Active", "Active", StatusFilter::Active),
                            ("flt-Paused", "Paused", StatusFilter::Paused),
                            ("flt-Done", "Done", StatusFilter::Completed),
                            ("flt-Failed", "Failed", StatusFilter::Failed),
                        ];
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    // Segmented control: one track, the active filter is a raised segment.
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.0))
                                        .p(px(3.0))
                                        .rounded(metrics::RADIUS_LG)
                                        .bg(if theme.is_dark { theme.bg } else { theme.surface_hover })
                                        .children(
                                        filter_chips.into_iter().enumerate().map(
                                            |(ix, (chip_id, label, filter))| {
                                            let active = self.status_filter == filter;
                                            let chip_handle = &filter_handles[ix];
                                            let chip_focused = chip_handle.is_focused(window);
                                            let chip_handle = chip_handle.clone();
                                            div()
                                                .id(SharedString::from(chip_id))
                                                .px_2()
                                                .py_1()
                                                .rounded(metrics::RADIUS_MD)
                                                .text_size(px(13.0))
                                                .cursor_pointer()
                                                .track_focus(&chip_handle)
                                                .tab_stop(true)
                                                .bg(if active {
                                                    seg_active_bg
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .text_color(if active {
                                                    theme.text_primary
                                                } else {
                                                    theme.text_muted
                                                })
                                                .when(active, |el| {
                                                    el.font_weight(gpui::FontWeight::SEMIBOLD)
                                                })
                                                .border_1()
                                                .border_color(if chip_focused {
                                                    theme.text_primary
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .hover(move |s| {
                                                    s.bg(seg_active_bg).text_color(theme.text_primary)
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.status_filter = filter;
                                                    cx.notify();
                                                }))
                                                .child(label)
                                        }),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .when(has_failed, |el| {
                                                    el.child(
                                                        row_button(
                                                            theme,
                                                            "retry-failed",
                                                            "Retry failed",
                                                        )
                                                        .bg(theme.surface)
                                                        .border_color(if retry_handle.is_focused(window) {
                                                            theme.text_primary
                                                        } else {
                                                            theme.control_border
                                                        })
                                                        .text_color(theme.warning)
                                                        .track_focus(&retry_handle)
                                                        .tab_stop(true)
                                                        .on_click(cx.listener(|this, _, _, _| {
                                                            this.shared.engine.retry_failed();
                                                        })),
                                                    )
                                                })
                                                .when(has_completed, |el| {
                                                    el.child(
                                                        row_button(
                                                            theme,
                                                            "clear-completed",
                                                            clear_completed_label,
                                                        )
                                                        .bg(theme.surface)
                                                        .border_color(if clear_handle.is_focused(window) {
                                                            theme.text_primary
                                                        } else {
                                                            theme.control_border
                                                        })
                                                        .track_focus(&clear_handle)
                                                        .tab_stop(true)
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.on_clear_completed_click(cx);
                                                        })),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(metrics::TEXT_CAPTION)
                                                .text_color(theme.text_muted)
                                                .child(hit_count_text.clone()),
                                        )
                                        .child(
                                            div().w(px(180.0)).child(self.search_input.clone()),
                                        ),
                                )
                        )
                    })
                    .when_some(self.status_error.as_ref(), |el, err| {
                        el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err.clone()))
                    })
                    .when_some(self.shared.active_browser_intake(), |el, name| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.accent)
                                .text_size(px(13.0))
                                .text_color(theme.accent_text)
                                .child(format!("↓ Caught from browser · {name}")),
                        )
                    })
                    .when_some(self.duplicate_prompt.clone(), |el, (existing, pending_url)| {
                        let open_existing = existing.target_path.clone();
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.warning)
                                .text_size(px(13.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .line_clamp(1).text_ellipsis()
                                        .text_color(theme.warning)
                                        .id("dup-filename").tooltip(text_tooltip(theme, existing.filename.clone()))
                                        .child(format!("Already downloaded: {}", existing.filename)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            focus_button(
                                                row_button(theme, "dup-open", "Open existing")
                                                    .text_color(theme.accent_text)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.pending_focus_restore =
                                                            Some(this.url_input.read(cx).focus_handle(cx));
                                                        shell::open_file(
                                                            open_existing.clone(),
                                                        );
                                                        this.duplicate_prompt = None;
                                                        cx.notify();
                                                    })),
                                                &dup_open_handle,
                                                dup_open_handle.is_focused(window),
                                                theme,
                                            ),
                                        )
                                        .child(
                                            focus_button(
                                                row_button(theme, "dup-again", "Download again").on_click(
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.pending_focus_restore =
                                                            Some(this.url_input.read(cx).focus_handle(cx));
                                                        this.add_urls_forced_async(
                                                            &pending_url,
                                                            cx,
                                                        );
                                                    }),
                                                ),
                                                &dup_again_handle,
                                                dup_again_handle.is_focused(window),
                                                theme,
                                            ),
                                        )
                                        .child(
                                            focus_button(
                                                row_icon_button(
                                                    theme,
                                                    "dup-dismiss",
                                                    "icons/close.svg",
                                                    theme.text_primary,
                                                )
                                                .tooltip(text_tooltip(theme, "Dismiss"))
                                                .on_click(
                                                    cx.listener(|this, _, _, cx| {
                                                        this.pending_focus_restore =
                                                            Some(this.url_input.read(cx).focus_handle(cx));
                                                        this.duplicate_prompt = None;
                                                        cx.notify();
                                                    }),
                                                ),
                                                &dup_dismiss_handle,
                                                dup_dismiss_handle.is_focused(window),
                                                theme,
                                            ),
                                        ),
                                ),
                        )
                    })
                    .when_some(self.power_countdown, |el, (act, secs)| {
                        let label = match act {
                            AfterCompletionAction::Sleep => format!("Queue finished · Sleeping PC in {secs}s"),
                            AfterCompletionAction::Shutdown => {
                                format!("Queue finished · Shutting down PC in {secs}s")
                            }
                            _ => format!("Action in {secs}s"),
                        };
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.danger)
                                .text_size(px(13.0))
                                .child(div().text_color(theme.danger).child(label))
                                .child(focus_button(
                                    row_button(theme, "cancel-power-countdown", "Cancel")
                                        .text_color(theme.danger)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_focus_restore =
                                                Some(this.url_input.read(cx).focus_handle(cx));
                                            this.shared.cancel_power_countdown();
                                            this.shared.set_after_completion_action(
                                                AfterCompletionAction::None,
                                            );
                                            this.power_countdown = None;
                                            cx.notify();
                                        })),
                                    &power_cancel_handle,
                                    power_cancel_handle.is_focused(window),
                                    theme,
                                )),
                        )
                    })
                    .when_some(clipboard_suggestion, |el, ((clip_url, clip_name), bound_hash)| {
                        // Submit the snapshot pair as one text so the digest
                        // binding is the visible one the chip announces.
                        let url_add = match &bound_hash {
                            Some(hash) => format!("{clip_url}\nSHA-256: {hash}"),
                            None => clip_url.clone(),
                        };
                        let clip_label = if bound_hash.is_some() {
                            format!("\u{2193} Download {clip_name} \u{00B7} SHA-256 check")
                        } else {
                            format!("\u{2193} Download {clip_name}")
                        };
                        let url_dismiss = clip_url.clone();
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1()
                                .rounded(metrics::RADIUS_MD)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.hairline)
                                .text_size(px(13.0))
                                .child(focus_button(
                                    div()
                                        .id("clip-sniffer-add")
                                        .flex_1()
                                        .min_w_0()
                                        .line_clamp(1).text_ellipsis()
                                        .text_color(theme.accent_text)
                                        .cursor_pointer()
                                        .tooltip(text_tooltip(
                                            theme,
                                            crate::core::log_redact::redact_log_text(&clip_url),
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pending_focus_restore =
                                                Some(this.url_input.read(cx).focus_handle(cx));
                                            this.add_urls_from_text_async(&url_add, false, cx);
                                            this.dismiss_clipboard_url(clip_url.clone(), cx);
                                        }))
                                        .child(clip_label),
                                    &clip_add_handle,
                                    clip_add_handle.is_focused(window),
                                    theme,
                                ))
                                .child(focus_button(
                                    div()
                                        .id("clip-sniffer-dismiss")
                                        .w(px(24.0))
                                        .h(px(24.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(metrics::RADIUS_MD)
                                        .border_1()
                                        .border_color(gpui::transparent_black())
                                        .text_color(theme.text_muted)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.surface_hover))
                                        .tooltip(text_tooltip(theme, "Dismiss"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pending_focus_restore =
                                                Some(this.url_input.read(cx).focus_handle(cx));
                                            this.dismiss_clipboard_url(url_dismiss.clone(), cx);
                                        }))
                                        .child("×"),
                                    &clip_dismiss_handle,
                                    clip_dismiss_handle.is_focused(window),
                                    theme,
                                )),
                        )
                    }),
            )
            .child(
                // Scrollable download list
                div()
                    .id("download-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .when(!has_rows, |el| {
                        let list_empty = self.snapshot.items.is_empty();
                        let empty_msg = if list_empty {
                            "Paste a URL (Ctrl+V), drop a link, or start a download in Chrome."
                                .to_string()
                        } else if let Some(msg) = &no_match_text {
                            msg.clone()
                        } else {
                            "No downloads match the current filter.".to_string()
                        };
                        let (action_label, action_id) = if list_empty {
                            ("Paste from clipboard", "empty-paste")
                        } else {
                            ("Clear filters", "empty-clear")
                        };
                        el.justify_center()
                            .items_center()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_3()
                                    .px_6()
                                    .py_5()
                                    .rounded_lg()
                                    .bg(theme.surface)
                                    .border_1()
                                    .border_color(theme.hairline)
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(theme.text_muted)
                                            .child(empty_msg),
                                    )
                                    .child({
                                        let empty_handle = if list_empty {
                                            paste_handle.clone()
                                        } else {
                                            clear_filter_handle.clone()
                                        };
                                        row_button(theme, action_id, action_label)
                                            .when(empty_handle.is_focused(window), |el| {
                                                el.border_color(theme.text_primary)
                                            })
                                            .track_focus(&empty_handle)
                                            .tab_stop(true)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.run_empty_action(cx);
                                            }))
                                    }),
                            )
                    })
                    .when(has_rows, |el| el.child(download_list)),
            )
            .when(self.show_speed_menu, |el| {
                el.child(self.render_speed_menu(
                    theme,
                    focus_active,
                    &focus_handle,
                    &pill_handles,
                    window,
                    cx,
                ))
            })
            .child(
                // Bottom status bar
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.hairline)
                    .bg(theme.surface_alt)
                    .text_size(px(13.0))
                    .child(tnum(
                        div()
                            .flex()
                            .items_center()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_2()
                            .text_color(theme.text_muted)
                            .child(format!(
                                "{} active · {}",
                                self.snapshot.active_count,
                                format_speed(self.speed_display.total())
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_end()
                                    .h(px(14.0))
                                    .gap(px(1.0))
                                    .children(sparkline_bars),
                            ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .child({
                                let after = self.shared.after_completion_action();
                                let after_label = match after {
                                    AfterCompletionAction::None => "After: Off",
                                    AfterCompletionAction::OpenFolder => "After: Folder",
                                    AfterCompletionAction::Sleep => "After: Sleep",
                                    AfterCompletionAction::Shutdown => "After: Shutdown",
                                };
                                status_button(theme, "after-hook-btn", "icons/power.svg", after_label)
                                    .when(after != AfterCompletionAction::None, |el| {
                                        el.text_color(theme.accent_text).border_color(theme.accent)
                                    })
                                    .when(after_handle.is_focused(window), |el| {
                                        el.border_color(theme.text_primary)
                                    })
                                    .track_focus(&after_handle)
                                    .tab_stop(true)
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_after_hook(cx)))
                                    .tooltip(text_tooltip(
                                        theme,
                                        "When the queue finishes. Click to cycle: Off, open folder, sleep, shut down",
                                    ))
                            })
                            .child(
                                tnum(
                                    status_button(theme, "speed-pill", "icons/gauge.svg", speed_label)
                                        .tooltip(text_tooltip(theme, "Speed limit"))
                                        .when(speed_handle.is_focused(window), |el| {
                                            el.border_color(theme.text_primary)
                                        })
                                        .track_focus(&speed_handle)
                                        .tab_stop(true)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_speed_menu(cx);
                                        })),
                                ),
                            )
                            .child(
                                status_button(theme, "mini-btn", "icons/pip.svg", "Mini View")
                                    .when(mini_handle.is_focused(window), |el| {
                                        el.border_color(theme.text_primary)
                                    })
                                    .track_focus(&mini_handle)
                                    .tab_stop(true)
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.shared.request_mode(AppMode::Mini);
                                    })),
                            )
                            .child(
                                status_button(theme, "settings-btn", "icons/sliders.svg", "Settings")
                                    .when(settings_handle.is_focused(window), |el| {
                                        el.border_color(theme.text_primary)
                                    })
                                    .track_focus(&settings_handle)
                                    .tab_stop(true)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(window, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(
                self.context_menu.as_ref().and_then(|menu| {
                    self.snapshot
                        .items
                        .iter()
                        .find(|i| i.id == menu.id)
                        .map(|item| (menu.clone(), item.clone()))
                }),
                |el, (menu, item)| {
                    el.child(self.render_context_menu_overlay(menu, item, theme, window, cx))
                },
            )
            .when_some(
                self.render_zip_preview_overlay(
                    theme,
                    zip_close_handle,
                    zip_all_handle,
                    zip_none_handle,
                    zip_extract_handle,
                    window,
                    cx,
                ),
                |el, overlay| el.child(overlay),
            );
        #[cfg(feature = "chaos-hook")]
        self.publish_chaos_state(window, cx);
        root.into_any_element()
    }
}
