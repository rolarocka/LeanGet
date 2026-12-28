use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, CursorStyle, ExternalPaths, FocusHandle, KeyBinding, MouseButton, Pixels, Point,
    ScrollDelta, ScrollHandle, SharedString, Subscription, Window, canvas, div, prelude::*, px,
    size,
};

use crate::ui::main_view::{FocusNext, FocusPrev};

use crate::config::{Config, MiniBackdrop, MiniWindowPos};
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot, PostPhase,
};
use crate::io::win32_window::{
    PhysicalPoint, PhysicalRect, apply_window_backdrop, clamp_rect_to_monitor_at_point,
    clamp_to_nearest_monitor, configure_mini_window, extend_frame_into_client_area, get_cursor_pos,
    get_window_frame_inset, get_window_rect, release_capture, set_capture, set_immersive_dark_mode,
    set_window_bounds, set_window_position, snap_to_nearest_monitor_edges,
};
use crate::ui::icon;
use crate::ui::theme::{ThemeCache, ThemeTokens, metrics};
use crate::ui::{
    AppMode, SharedAppContext, SpeedDisplay, batch_counts_label, completed_issue,
    display_bytes_key, extract_urls_from_external_paths, finalizing_label, hwnd_from_window,
    push_format_bytes, push_format_eta, push_format_speed, text_tooltip, tnum, unix_now_secs,
};

pub const MINI_WIDTH_PX: f32 = 300.0;
/// Height of the compact bar. Two 13 px text lines with a 4 px gap, 8 px root padding,
/// the aggregate progress bar and the resize grip need ~81 logical px; at the old 76 px
/// (and the original 64 px) the bottom row was clipped, so the compact bar showed
/// neither its progress track nor the grip.
pub const MINI_HEIGHT_PX: f32 = 88.0;
const MINI_MIN_WIDTH: f32 = 280.0;
const MINI_MAX_WIDTH: f32 = 760.0;
const MINI_MIN_HEIGHT: f32 = 88.0;
// Two 13 px text lines plus gaps, the 4 px progress track and the grip need ~81 logical
// px; a lower minimum clips the bottom row, which is how the compact bar lost its
// progress bar and grip.
const _: () = assert!(MINI_MIN_HEIGHT >= 84.0);
const MINI_MAX_HEIGHT: f32 = 520.0;
const MINI_PILL_WIDTH_PX: f32 = 168.0;
const MINI_PILL_HEIGHT_PX: f32 = 34.0;
const SNAP_EDGE_THRESHOLD_PX: i32 = 18;
const AUTO_COLLAPSE_IDLE_SECS: u64 = 5;
/// Above this height, MiniView switches from the 1-line compact bar to the per-download detail list.
const MINI_DETAIL_THRESHOLD_PX: f32 = 120.0;
const DETAIL_NOTIFY_MIN_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Copy)]
struct ResizeEdges {
    right: bool,
    bottom: bool,
}

/// Opacity wheel/keyboard step: clamps to 35..=100 and disables transparency at 100
/// (fully opaque), mirroring the scroll-wheel behaviour.
fn adjusted_opacity(current: u8, step: i32) -> (u8, bool) {
    let next = (i32::from(current) + step).clamp(35, 100) as u8;
    (next, next < 100)
}

fn compute_resized_dimensions(
    start_w: f32,
    start_h: f32,
    dx: f32,
    dy: f32,
    edges: ResizeEdges,
) -> (f32, f32) {
    let new_w = if edges.right {
        (start_w + dx).clamp(MINI_MIN_WIDTH, MINI_MAX_WIDTH).round()
    } else {
        start_w
    };
    let new_h = if edges.bottom {
        (start_h + dy)
            .clamp(MINI_MIN_HEIGHT, MINI_MAX_HEIGHT)
            .round()
    } else {
        start_h
    };
    (new_w, new_h)
}

/// LG-R18-009: keyboard resize steps for the focusable grip — coarse 8 px per arrow
/// press, fine 1 px with Shift held. (No pre-existing mini resize step constant; the
/// mouse path clamps at 1 px granularity in `compute_resized_dimensions`.)
const MINI_KEYBOARD_RESIZE_STEP_PX: f32 = 8.0;
const MINI_KEYBOARD_RESIZE_FINE_STEP_PX: f32 = 1.0;

/// LG-R18-009: pure arrow-key -> (dx, dy) map for keyboard resizing. Left/Right change
/// width, Up/Down change height; Shift selects the fine step. `None` for any other key.
fn keyboard_resize_delta(key: &str, shift: bool) -> Option<(f32, f32)> {
    let step = if shift {
        MINI_KEYBOARD_RESIZE_FINE_STEP_PX
    } else {
        MINI_KEYBOARD_RESIZE_STEP_PX
    };
    match key {
        "left" => Some((-step, 0.0)),
        "right" => Some((step, 0.0)),
        "up" => Some((0.0, -step)),
        "down" => Some((0.0, step)),
        _ => None,
    }
}

/// LG-R18-009: dimensions after one keyboard resize step from (`cur_w`, `cur_h`),
/// reusing the mouse path's clamp/round so both inputs land on identical bounds.
fn keyboard_resized_dimensions(
    cur_w: f32,
    cur_h: f32,
    key: &str,
    shift: bool,
) -> Option<(f32, f32)> {
    let (dx, dy) = keyboard_resize_delta(key, shift)?;
    Some(compute_resized_dimensions(
        cur_w,
        cur_h,
        dx,
        dy,
        ResizeEdges {
            right: true,
            bottom: true,
        },
    ))
}

/// LG-R18-010: pure scroll-key -> target child index map for the detail list.
/// Up/Down move one row from the first/last visible row; PageUp/PageDown move one
/// page (the visible-row span). `None` for keys that are not scroll keys.
fn mini_detail_scroll_target_index(key: &str, top: usize, bottom: usize) -> Option<usize> {
    let page = bottom.saturating_sub(top).saturating_add(1).max(1);
    match key {
        "up" => Some(top.saturating_sub(1)),
        "down" => Some(bottom.saturating_add(1)),
        "pageup" => Some(top.saturating_sub(page)),
        "pagedown" => Some(bottom.saturating_add(page)),
        _ => None,
    }
}

/// LG-R18-010 guard: detail scrolling from the root key handler applies only when the
/// detail list is actually visible AND focus sits on the root or the list itself —
/// never while a button owns focus (e.g. the opacity button's Up/Down adjusts opacity).
fn mini_detail_scroll_applies(
    key: &str,
    detail_visible: bool,
    focus_on_root_or_list: bool,
) -> bool {
    detail_visible && focus_on_root_or_list && mini_detail_scroll_target_index(key, 0, 0).is_some()
}

pub struct MiniView {
    shared: Arc<SharedAppContext>,
    snapshot: EngineSnapshot,
    /// Smoothed total and per-item speeds (the raw engine snapshot jumps at 20 Hz).
    speed_display: SpeedDisplay,
    configured: bool,
    /// Last window scale factor bits whose native clamp was applied (RB-37: re-clamp on DPI change).
    applied_scale_bits: Option<u32>,
    /// Last DWM frame style applied `(backdrop, is_dark)` so theme toggles re-sync dark mode
    /// even when the backdrop material is unchanged.
    applied_frame: Option<(MiniBackdrop, bool)>,
    /// Cached resolved theme (P-10): recomputed only when config, dark mode or accent change.
    theme_cache: ThemeCache,
    last_detail_notify: Instant,
    last_active_at: Instant,
    pill_collapsed: bool,
    hovered: bool,
    drag_origin: Option<(PhysicalPoint, PhysicalPoint)>,
    resize_origin: Option<(Point<Pixels>, (f32, f32), ResizeEdges)>,
    last_requested_size: Option<(f32, f32)>,
    /// Stable tab-stop handles for the compact/pill buttons (LG-010 keyboard operation).
    focus_handles: HashMap<SharedString, FocusHandle>,
    /// LG-R18-009: keeps the grip's blur subscription alive so losing grip focus
    /// persists a keyboard resize exactly like a mouse resize release does.
    _resize_grip_blur_subscription: Subscription,
    /// LG-R18-010: programmatic scroll state for the `overflow_y_scroll` detail list
    /// (GPUI `ScrollHandle::scroll_to_item` on a div; the uniform-list handle does
    /// not apply to a plain scrolling div).
    detail_scroll: ScrollHandle,
    /// Per-row detail list caches (P-19): prebuilt element IDs, filename, percent and status
    /// strings, refreshed only when their inputs change and pruned when rows disappear.
    mini_row_caches: HashMap<DownloadId, MiniRowCache>,
    /// `EngineSnapshot::ids_revision` of the last `mini_row_caches` membership prune.
    pruned_ids_revision: u64,
}

/// Tab / Shift+Tab bindings for the Mini-View's own key context (LG-006). The main
/// window binds the same actions for 'LeanGetMain'; the Mini window shares the single
/// long-lived Application but has its own key context, so it needs its own registration.
pub fn bind_mini_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, Some("LeanGetMini")),
        KeyBinding::new("shift-tab", FocusPrev, Some("LeanGetMini")),
    ]);
}

impl MiniView {
    pub fn new(shared: Arc<SharedAppContext>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snapshot = shared.engine.snapshot();
        let mut speed_display = SpeedDisplay::default();
        speed_display.ingest(Instant::now(), &snapshot);

        let shared_close = Arc::clone(&shared);
        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let collapsed = weak_close
                .update(cx, |this, _| this.pill_collapsed)
                .unwrap_or(false);
            if !collapsed {
                save_mini_position(&shared_close, window);
            }
            if shared_close.current_mode() == AppMode::Mini {
                // Same fallback as the main window: if the mode request was
                // dropped (Quit already absorbing or the engine is shutting
                // down), remove the window directly instead of stranding it
                // as a no-op zombie (see MainView's handler for the leak this
                // trades against the mode-watcher path).
                if !shared_close.request_mode(AppMode::Tray) {
                    window.remove_window();
                }
            }
            // Let the mode watcher close the window via remove_window() instead of the
            // default WM_CLOSE destruction; see MainView's handler for the leak this avoids
            // (the drop-path RevokeDragDrop must run while the HWND is still valid).
            false
        });

        let mut rx = shared.engine.subscribe();
        let weak_self = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while rx.changed().await.is_ok() {
                let next_snap = rx.borrow().clone();
                let updated = weak_self.update(cx, |this, cx| {
                    let now = Instant::now();
                    let speed_changed = this.speed_display.ingest(now, &next_snap);
                    let visible_changed = speed_changed
                        || mini_visible_changed(&this.snapshot, &next_snap)
                        || (now.duration_since(this.last_detail_notify)
                            >= DETAIL_NOTIFY_MIN_INTERVAL
                            && this.snapshot.active_count > 0);
                    this.snapshot = next_snap;
                    if this.snapshot.ids_revision != this.pruned_ids_revision {
                        let live: HashSet<DownloadId> =
                            this.snapshot.items.iter().map(|item| item.id).collect();
                        this.mini_row_caches.retain(|id, _| live.contains(id));
                        this.pruned_ids_revision = this.snapshot.ids_revision;
                    }
                    if this.snapshot.active_count > 0 {
                        this.last_active_at = now;
                    }
                    if visible_changed {
                        this.last_detail_notify = now;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Low-frequency idle check for optional Dynamic Pill auto-collapse.
        cx.spawn(async move |weak_self, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_going = weak_self.update(cx, |this, cx| {
                    // RB-27: read the shared Arc instead of deep-cloning the whole config every
                    // tick, and skip the browser-intake probe while auto-collapse is off.
                    let cfg = this.shared.config_arc();
                    let should_collapse = if cfg.mini_auto_collapse {
                        let intake_pulse = this.shared.active_browser_intake().is_some();
                        this.wants_pill(&cfg, intake_pulse)
                    } else {
                        false
                    };
                    if should_collapse != this.pill_collapsed {
                        cx.notify();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut mode_rx = shared.subscribe_mode();
        cx.spawn_in(window, async move |_, window_cx| {
            loop {
                if *mode_rx.borrow() != AppMode::Mini {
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

        // LG-006: seed keyboard focus on the bar root so Tab/Escape work without a prior
        // mouse click. The pill branch re-seeds its own handle when it takes over.
        let root_handle = cx.focus_handle().tab_stop(true);
        window.focus(&root_handle);
        let mut focus_handles: HashMap<SharedString, FocusHandle> = HashMap::new();
        focus_handles.insert(SharedString::from("mini-root"), root_handle);
        // LG-R18-009: the resize grip is a real tab stop; blur persists its keyboard
        // resize through the same save path a mouse-resize release uses.
        let resize_grip_handle = cx.focus_handle().tab_stop(true);
        focus_handles.insert(
            SharedString::from("mini-resize-grip"),
            resize_grip_handle.clone(),
        );
        let resize_grip_blur_subscription =
            cx.on_blur(&resize_grip_handle, window, |this, window, _cx| {
                if !this.pill_collapsed {
                    save_mini_position(&this.shared, window);
                }
            });
        let mini_row_caches: HashMap<DownloadId, MiniRowCache> = snapshot
            .items
            .iter()
            .map(|item| (item.id, MiniRowCache::new(item, speed_display.row(item.id))))
            .collect();
        let pruned_ids_revision = snapshot.ids_revision;
        Self {
            shared,
            snapshot,
            speed_display,
            configured: false,
            applied_scale_bits: None,
            applied_frame: None,
            theme_cache: ThemeCache::default(),
            last_detail_notify: Instant::now(),
            last_active_at: Instant::now(),
            pill_collapsed: false,
            hovered: false,
            drag_origin: None,
            resize_origin: None,
            last_requested_size: None,
            focus_handles,
            _resize_grip_blur_subscription: resize_grip_blur_subscription,
            detail_scroll: ScrollHandle::new(),
            mini_row_caches,
            pruned_ids_revision,
        }
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        let paths = paths.paths().to_vec();
        if paths.is_empty() {
            return;
        }
        let engine = Arc::clone(&self.shared.engine);
        // RB-26 + LG-002: parse dropped `.url` files (each up to 64 KiB) and run
        // batch intake (filesystem collision probes) off the UI thread. Per-URL
        // failures are returned to the UI thread and logged instead of vanishing
        // in a detached task.
        cx.spawn(async move |weak, cx| {
            let errors = cx
                .background_executor()
                .spawn(async move {
                    let urls = extract_urls_from_external_paths(&paths);
                    let requests: Vec<AddDownloadRequest> = urls
                        .into_iter()
                        .map(|url| AddDownloadRequest {
                            url,
                            ..Default::default()
                        })
                        .collect();
                    let (mut created, mut already, mut errors) = (0usize, 0usize, Vec::new());
                    for (url, result) in engine.add_downloads_batch_detailed(requests) {
                        match result {
                            Ok(outcome) if outcome.is_already_queued() => already += 1,
                            Ok(_) => created += 1,
                            Err(err) => errors.push(format!("{url}: {err}")),
                        }
                    }
                    if already > 0 || !errors.is_empty() {
                        let counts =
                            batch_counts_label(created, already, errors.len()).unwrap_or_default();
                        errors.insert(0, format!("dropped .url intake: {counts}"));
                    }
                    errors
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if !errors.is_empty() {
                    crate::io::diag::note(&format!(
                        "dropped .url intake failed: {}",
                        crate::core::log_redact::redact_log_text(&errors.join("; "))
                    ));
                }
                this.last_active_at = Instant::now();
                cx.notify();
            });
        })
        .detach();
    }

    /// Single source of truth for the Dynamic Pill decision. The 1 s idle check and `render`
    /// both used to carry their own copy of this predicate and could drift apart.
    fn wants_pill(&self, cfg: &Config, intake_pulse: bool) -> bool {
        cfg.mini_auto_collapse
            && self.snapshot.active_count == 0
            && !self.snapshot.has_error
            && !self.snapshot.has_queued
            && !self.hovered
            && self.drag_origin.is_none()
            && self.resize_origin.is_none()
            && !intake_pulse
            && self.last_active_at.elapsed() >= Duration::from_secs(AUTO_COLLAPSE_IDLE_SECS)
    }

    fn restored_mini_size(&self) -> (f32, f32) {
        let cfg = self.shared.config_snapshot();
        if let Some(pos) = cfg.mini_window_pos {
            let w = pos
                .width
                .map(|v| (v as f32).clamp(MINI_MIN_WIDTH, MINI_MAX_WIDTH))
                .unwrap_or(MINI_WIDTH_PX);
            let h = pos
                .height
                .map(|v| (v as f32).clamp(MINI_MIN_HEIGHT, MINI_MAX_HEIGHT))
                .unwrap_or(MINI_HEIGHT_PX);
            (w, h)
        } else {
            (MINI_WIDTH_PX, MINI_HEIGHT_PX)
        }
    }

    fn apply_frame_style(&mut self, hwnd: isize, backdrop: MiniBackdrop, is_dark: bool) {
        let frame = (backdrop, is_dark);
        if self.applied_frame == Some(frame) {
            return;
        }
        set_immersive_dark_mode(hwnd, is_dark);
        extend_frame_into_client_area(hwnd, backdrop == MiniBackdrop::Mica);
        apply_window_backdrop(hwnd, backdrop);
        self.applied_frame = Some(frame);
    }

    fn ensure_native_topmost_and_clamped(&mut self, window: &mut Window) {
        let scale = window.scale_factor();
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        if self.configured && self.applied_scale_bits == Some(scale.to_bits()) {
            return;
        }
        let Some(hwnd) = hwnd_from_window(window) else {
            return;
        };
        let cfg = self.shared.config_arc();
        let theme = self.theme_cache.get(&cfg);
        let initial_restore = !self.configured;
        if initial_restore {
            self.configured = true;
            let _ = configure_mini_window(hwnd);
            self.apply_frame_style(hwnd, cfg.mini_backdrop, theme.is_dark);
        }
        // RB-37: use the real per-monitor scale factor (do not clamp sub-100 % displays up to
        // 1.0) and re-clamp whenever the scale changes, so a monitor switch with another DPI
        // scales and clamps the saved logical size against the new work area instead of keeping
        // stale physical bounds from the previous monitor.
        self.applied_scale_bits = Some(scale.to_bits());
        if let Some(current_rect) = get_window_rect(hwnd) {
            // Measure the invisible DWM frame inset in physical pixels at the window's current
            // DPI so a mid-flight monitor switch never mixes old and new scale factors.
            let (inset_w, inset_h) = get_window_frame_inset(hwnd).unwrap_or((0, 0));
            let desired_rect = desired_rect_for_clamp(
                current_rect,
                cfg.mini_window_pos,
                initial_restore,
                self.pill_collapsed,
                scale,
                inset_w,
                inset_h,
            );
            let clamped = clamp_to_nearest_monitor(desired_rect);
            set_window_bounds(hwnd, clamped);
        }
    }

    fn mini_handle(&mut self, key: &'static str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus_handles
            .entry(SharedString::from(key))
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    fn on_focus_next(&mut self, _: &FocusNext, window: &mut Window, _: &mut Context<Self>) {
        window.focus_next();
    }

    fn on_focus_prev(&mut self, _: &FocusPrev, window: &mut Window, _: &mut Context<Self>) {
        window.focus_prev();
    }

    fn mini_toggle_opacity(&mut self, cx: &mut Context<Self>) {
        self.shared.update_config(|c| {
            let next_enabled = !c.mini_opacity_enabled;
            c.mini_opacity_enabled = next_enabled;
            // Avoid an "active 100%" opaque state when toggling on from 100%.
            if next_enabled && c.mini_opacity_pct >= 100 {
                c.mini_opacity_pct = 90;
            }
        });
        cx.notify();
    }

    fn mini_adjust_opacity(&mut self, step: i32, cx: &mut Context<Self>) {
        self.shared.update_config(|c| {
            let (next, enabled) = adjusted_opacity(c.mini_opacity_pct, step);
            c.mini_opacity_pct = next;
            c.mini_opacity_enabled = enabled;
        });
        cx.notify();
    }

    fn mini_toggle_pause_all(&mut self) {
        if self.snapshot.all_paused {
            self.shared.engine.resume_all();
        } else if self.snapshot.active_count > 0 || self.snapshot.has_queued {
            self.shared.engine.pause_all();
        }
    }

    fn mini_expand(&mut self, window: &mut Window) {
        if !self.pill_collapsed {
            save_mini_position(&self.shared, window);
        }
        self.shared.request_mode(AppMode::Full);
    }

    /// Hide to tray (the compact bar's Escape key and hide button, LG-010).
    fn mini_hide_to_tray(&mut self, window: &mut Window) {
        if !self.pill_collapsed {
            save_mini_position(&self.shared, window);
        }
        self.shared.request_mode(AppMode::Tray);
    }

    fn start_resize(&mut self, edges: ResizeEdges, start_pos: Point<Pixels>, window: &Window) {
        if let Some(hwnd) = hwnd_from_window(window) {
            let bounds_size = window.bounds().size;
            let w = f32::from(bounds_size.width);
            let h = f32::from(bounds_size.height);
            set_capture(hwnd);
            self.drag_origin = None;
            self.resize_origin = Some((start_pos, (w, h), edges));
            self.last_requested_size = Some((w, h));
        }
    }

    /// LG-R18-009: persist the current window size/position through the exact path a
    /// mouse-resize release uses (`save_mini_position` on mouse-up, above).
    fn persist_mini_size(&self, window: &Window) {
        if !self.pill_collapsed {
            save_mini_position(&self.shared, window);
        }
    }

    /// LG-R18-009: one keyboard resize step from the focusable grip. Returns true when
    /// the key was a resize arrow (already resized); Enter/Escape are handled by the
    /// caller. The mouse grip/edge behavior is untouched.
    fn mini_keyboard_resize(
        &mut self,
        key: &str,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let bounds_size = window.bounds().size;
        let Some((new_w, new_h)) = keyboard_resized_dimensions(
            f32::from(bounds_size.width),
            f32::from(bounds_size.height),
            key,
            shift,
        ) else {
            return false;
        };
        self.last_requested_size = Some((new_w, new_h));
        window.resize(size(px(new_w), px(new_h)));
        cx.notify();
        true
    }

    /// LG-R18-010: scroll the detail list by one row/page via the div `ScrollHandle`.
    /// Rows stay informational (no per-row tab stops — the list container is the single
    /// tab stop); this only moves the viewport. Returns true for scroll keys.
    fn mini_scroll_detail(&mut self, key: &str) -> bool {
        let top = self.detail_scroll.top_item();
        let bottom = self.detail_scroll.bottom_item();
        let Some(index) = mini_detail_scroll_target_index(key, top, bottom) else {
            return false;
        };
        self.detail_scroll.scroll_to_item(index);
        true
    }
}

impl Render for MiniView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_native_topmost_and_clamped(window);

        let weak_move = cx.entity().downgrade();
        let weak_up = cx.entity().downgrade();

        let cfg = self.shared.config_arc();
        let theme = self.theme_cache.get(&cfg);
        if self.applied_frame != Some((cfg.mini_backdrop, theme.is_dark))
            && let Some(hwnd) = hwnd_from_window(window)
        {
            self.apply_frame_style(hwnd, cfg.mini_backdrop, theme.is_dark);
        }
        let bg_alpha = if cfg.mini_opacity_enabled {
            f32::from(cfg.mini_opacity_pct.clamp(35, 100)) / 100.0
        } else if cfg.mini_backdrop != MiniBackdrop::None {
            // Mostly opaque: at ~0.78 the text of the window behind showed through and competed
            // with the 13 px speed/ETA line.
            0.92
        } else {
            1.0
        };
        let surface_alpha = if cfg.mini_opacity_enabled || cfg.mini_backdrop != MiniBackdrop::None {
            (bg_alpha + 0.14).min(1.0)
        } else {
            1.0
        };

        // GPUI dispatches `on_hover` only while a mouse move is processed in this window. When
        // the pointer leaves, the platform clears its window-hover flag (WM_MOUSELEAVE) but no
        // further element event arrives, so a stale `hovered` kept the Dynamic Pill expanded
        // forever. Sync from the platform flag on every frame instead.
        self.hovered = window.is_window_hovered();
        let has_intake_pulse = self.shared.active_browser_intake().is_some();
        if self.snapshot.active_count > 0 || has_intake_pulse {
            self.last_active_at = Instant::now();
        }
        let want_pill = self.wants_pill(&cfg, has_intake_pulse);
        if want_pill && !self.pill_collapsed {
            save_mini_position(&self.shared, window);
            self.pill_collapsed = true;
            window.resize(size(px(MINI_PILL_WIDTH_PX), px(MINI_PILL_HEIGHT_PX)));
        } else if !want_pill && self.pill_collapsed {
            self.pill_collapsed = false;
            let (rw, rh) = self.restored_mini_size();
            keep_expansion_on_screen(window, rw, rh);
            window.resize(size(px(rw), px(rh)));
        }

        // LG-006: a handle from the hidden shape stays marked focused after the resize,
        // although its element is no longer rendered. Re-seed the visible shape's tab stop
        // explicitly so Tab/Escape/Enter work without a mouse click after every collapse.
        let pill_focused = self.mini_handle("mini-pill", cx).is_focused(window);
        let bar_focused = self
            .focus_handles
            .iter()
            .any(|(key, handle)| key.as_str() != "mini-pill" && handle.is_focused(window));
        if let Some(target) = focus_target_for_mode(self.pill_collapsed, pill_focused, bar_focused)
        {
            window.focus(&self.mini_handle(target, cx));
        }

        #[cfg(feature = "chaos-hook")]
        if crate::chaos_hook::is_active() {
            let input = crate::chaos_hook::ChaosViewInput {
                mode: "Mini",
                window_active: window.is_window_active(),
                window_bounds: crate::chaos_hook::window_bounds_rect(window),
                mini_pill_collapsed: Some(self.pill_collapsed),
                mini_hovered: Some(self.hovered),
                config_error: SharedAppContext::last_config_error(),
                ..Default::default()
            };
            crate::chaos_hook::publish(&input, &self.snapshot);
        }

        if self.pill_collapsed {
            let pill_handle = self.mini_handle("mini-pill", cx);
            let pill_focused = pill_handle.is_focused(window);
            return div()
                .id("mini-pill-root")
                .flex()
                .items_center()
                .justify_between()
                .size_full()
                .rounded_full()
                .bg(theme.bg.opacity(bg_alpha))
                .border_1()
                .border_color(theme.hairline)
                .px_3()
                .text_size(metrics::TEXT_BODY)
                .text_color(theme.text_primary)
                .cursor(CursorStyle::PointingHand)
                // LG-010: the pill is tabbable; Enter/Space expands, Escape hides to tray.
                .track_focus(&pill_handle)
                .tab_stop(true)
                .key_context("LeanGetMini")
                .on_action(cx.listener(Self::on_focus_next))
                .on_action(cx.listener(Self::on_focus_prev))
                .when(pill_focused, |el| el.border_color(theme.accent))
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, _cx| {
                    if ev.keystroke.key.as_str() == "escape" {
                        this.mini_hide_to_tray(window);
                    }
                }))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.hovered = *hovered;
                    if *hovered {
                        this.last_active_at = Instant::now();
                        cx.notify();
                    }
                }))
                .on_drop::<ExternalPaths>(cx.listener(Self::on_drop_paths))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.last_active_at = Instant::now();
                    this.hovered = true;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(theme.accent))
                        .child("LeanGet"),
                )
                .child(div().text_color(theme.text_muted).child("Drop / Open"))
                .into_any_element();
        }

        let detail_mode = f32::from(window.bounds().size.height) >= MINI_DETAIL_THRESHOLD_PX;

        let title = if self.snapshot.active_count == 1 {
            self.snapshot
                .items
                .iter()
                .find(|i| i.status.is_active())
                .map(|i| i.filename.clone())
                .unwrap_or_else(|| "1 active".to_string())
        } else if self.snapshot.active_count > 1 {
            format!("{} active downloads", self.snapshot.active_count)
        } else if self.snapshot.all_paused {
            "Paused".to_string()
        } else {
            "LeanGet · Idle".to_string()
        };

        let subtitle = compact_subtitle(&self.snapshot, self.speed_display.total());

        let progress = self
            .snapshot
            .aggregate_progress
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        let opacity_handle = self.mini_handle("mini-opacity", cx);
        let opacity_focused = opacity_handle.is_focused(window);
        let pause_handle = self.mini_handle("mini-pause", cx);
        let pause_focused = pause_handle.is_focused(window);
        let expand_handle = self.mini_handle("mini-expand", cx);
        let expand_focused = expand_handle.is_focused(window);
        let hide_handle = self.mini_handle("mini-hide", cx);
        let hide_focused = hide_handle.is_focused(window);
        let resize_grip_handle = self.mini_handle("mini-resize-grip", cx);
        let resize_grip_focused = resize_grip_handle.is_focused(window);
        let detail_handle = self.mini_handle("mini-detail-list", cx);
        let detail_list_focused = detail_handle.is_focused(window);

        let can_toggle_pause =
            self.snapshot.all_paused || self.snapshot.active_count > 0 || self.snapshot.has_queued;
        let pause_icon = if self.snapshot.all_paused {
            icon(
                "icons/play.svg",
                if can_toggle_pause {
                    theme.text_primary
                } else {
                    theme.text_muted
                },
            )
        } else {
            icon(
                "icons/pause.svg",
                if can_toggle_pause {
                    theme.text_primary
                } else {
                    theme.text_muted
                },
            )
        };

        let opacity_label = if cfg.mini_opacity_enabled {
            format!("{}%", cfg.mini_opacity_pct)
        } else {
            "◐".to_string()
        };

        // P-19: borrow the shared row allocation (one Arc bump per frame), count matching active
        // rows once for the overflow count, and render the visible rows straight from the
        // snapshot iterator instead of cloning up to 64 `Arc<DownloadItem>` through an
        // intermediate Vec. Visible order, the 64-row cap, the first-5 fallback when nothing is
        // active and the overflow count stay identical.
        let detail_snapshot_items = Arc::clone(&self.snapshot.items);
        let mut detail_overflow = 0usize;
        let mut detail_fallback = false;
        if detail_mode {
            let active_rows = detail_snapshot_items
                .iter()
                .filter(|i| is_mini_detail_active(i))
                .count();
            detail_overflow = active_rows.saturating_sub(64);
            detail_fallback = active_rows == 0;
        }

        let root_handle = self.mini_handle("mini-root", cx);
        let root_focused = root_handle.is_focused(window);
        let detail_show_segments = cfg.show_segment_progress;
        div()
            .id("mini-root")
            .relative()
            .flex()
            .flex_col()
            .justify_between()
            .size_full()
            .rounded(metrics::RADIUS_LG)
            .overflow_hidden()
            .bg(theme.bg.opacity(bg_alpha))
            .when(has_intake_pulse, |el| {
                el.border_2().border_color(theme.accent)
            })
            .when(!has_intake_pulse, |el| {
                el.border_1().border_color(theme.hairline)
            })
            .when(root_focused && !has_intake_pulse, |el| {
                el.border_color(theme.text_primary)
            })
            // LG-010: Escape on the bar itself hides it to the tray.
            .track_focus(&root_handle)
            .tab_stop(true)
            .key_context("LeanGetMini")
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_key_down(cx.listener({
                let root_handle_for_key = root_handle.clone();
                let detail_handle_for_key = detail_handle.clone();
                move |this, ev: &gpui::KeyDownEvent, window, cx| {
                    let key = ev.keystroke.key.as_str();
                    if key == "escape" {
                        this.mini_hide_to_tray(window);
                    } else if mini_detail_scroll_applies(
                        key,
                        detail_mode,
                        root_handle_for_key.is_focused(window)
                            || detail_handle_for_key.is_focused(window),
                    ) && this.mini_scroll_detail(key)
                    {
                        // LG-R18-010: root/list-focused PageUp/PageDown/arrow scrolling.
                        // Guarded above so button-owned arrows (opacity ↑/↓) never scroll.
                        cx.stop_propagation();
                    }
                }
            }))
            .px_3()
            .py_2()
            .gap_2()
            .cursor(CursorStyle::OpenHand)
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hovered = *hovered;
                if *hovered {
                    this.last_active_at = Instant::now();
                }
            }))
            .on_drop::<ExternalPaths>(cx.listener(Self::on_drop_paths))
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, (), window, _| {
                        window.on_mouse_event(
                            move |ev: &gpui::MouseMoveEvent, phase, window, cx| {
                                if phase != gpui::DispatchPhase::Capture {
                                    return;
                                }
                                let _ = weak_move.update(cx, |this, cx| {
                                    if (this.drag_origin.is_some() || this.resize_origin.is_some())
                                        && ev.pressed_button != Some(MouseButton::Left)
                                    {
                                        this.drag_origin = None;
                                        this.resize_origin = None;
                                        this.last_requested_size = None;
                                        release_capture();
                                        save_mini_position(&this.shared, window);
                                        return;
                                    }
                                    if let Some((start_pos, (start_w, start_h), edges)) =
                                        this.resize_origin
                                    {
                                        let dx = f32::from(ev.position.x - start_pos.x);
                                        let dy = f32::from(ev.position.y - start_pos.y);
                                        let (new_w, new_h) = compute_resized_dimensions(
                                            start_w, start_h, dx, dy, edges,
                                        );
                                        let changed =
                                            this.last_requested_size.is_none_or(|(lw, lh)| {
                                                (lw - new_w).abs() >= 1.0
                                                    || (lh - new_h).abs() >= 1.0
                                            });
                                        if changed {
                                            this.last_requested_size = Some((new_w, new_h));
                                            window.resize(size(px(new_w), px(new_h)));
                                            cx.notify();
                                        }
                                    } else if let Some((start_cursor, start_win)) = this.drag_origin
                                        && let Some(hwnd) = hwnd_from_window(window)
                                        && let Some(cur) = get_cursor_pos()
                                    {
                                        let Some(current) = get_window_rect(hwnd) else {
                                            return;
                                        };
                                        // Keep the whole window on the monitor under the cursor.
                                        // The cursor cannot leave the desktop, so the window can
                                        // never be dragged out of sight, while moving the cursor
                                        // onto another monitor still takes the window with it.
                                        let desired =
                                            dragged_rect(start_cursor, start_win, cur, current);
                                        let clamped = clamp_rect_to_monitor_at_point(desired, cur);
                                        set_window_position(
                                            hwnd,
                                            PhysicalPoint {
                                                x: clamped.left,
                                                y: clamped.top,
                                            },
                                        );
                                    }
                                });
                            },
                        );

                        window.on_mouse_event(move |ev: &gpui::MouseUpEvent, phase, window, cx| {
                            if phase != gpui::DispatchPhase::Capture
                                || ev.button != MouseButton::Left
                            {
                                return;
                            }
                            let _ = weak_up.update(cx, |this, _| {
                                let was_dragging = this.drag_origin.take().is_some();
                                let was_resizing = this.resize_origin.take().is_some();
                                if was_dragging || was_resizing {
                                    this.last_requested_size = None;
                                    release_capture();
                                    if was_dragging
                                        && let Some(hwnd) = hwnd_from_window(window)
                                        && let Some(rect) = get_window_rect(hwnd)
                                    {
                                        let snapped = snap_to_nearest_monitor_edges(
                                            rect,
                                            SNAP_EDGE_THRESHOLD_PX,
                                        );
                                        if snapped != rect {
                                            set_window_position(
                                                hwnd,
                                                PhysicalPoint {
                                                    x: snapped.left,
                                                    y: snapped.top,
                                                },
                                            );
                                        }
                                    }
                                    if !this.pill_collapsed {
                                        save_mini_position(&this.shared, window);
                                    }
                                }
                            });
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &gpui::MouseDownEvent, window, _| {
                    if this.resize_origin.is_some() {
                        return;
                    }
                    // Fallback edge/corner hit check in case the pointer sits right on the outer border.
                    let win_size = window.bounds().size;
                    let near_right = f32::from(ev.position.x) >= f32::from(win_size.width) - 8.0;
                    let near_bottom = f32::from(ev.position.y) >= f32::from(win_size.height) - 8.0;
                    if near_right || near_bottom {
                        this.start_resize(
                            ResizeEdges {
                                right: near_right,
                                bottom: near_bottom,
                            },
                            ev.position,
                            window,
                        );
                        return;
                    }
                    if let Some(hwnd) = hwnd_from_window(window)
                        && let (Some(cursor), Some(rect)) =
                            (get_cursor_pos(), get_window_rect(hwnd))
                    {
                        set_capture(hwnd);
                        this.drag_origin = Some((
                            cursor,
                            PhysicalPoint {
                                x: rect.left,
                                y: rect.top,
                            },
                        ));
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(metrics::TEXT_BODY)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .id("mini-pill-title")
                                    .tooltip(text_tooltip(theme, title.clone()))
                                    .child(title),
                            )
                            .child(tnum(
                                div()
                                    .text_size(metrics::TEXT_BODY)
                                    .text_color(theme.text_muted)
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .id("mini-pill-subtitle")
                                    .tooltip(text_tooltip(theme, subtitle.clone()))
                                    .child(subtitle),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                (if cfg.mini_opacity_enabled {
                                    mini_btn(theme, surface_alpha, "mini-opacity", opacity_label)
                                } else {
                                    mini_btn_el(
                                        theme,
                                        surface_alpha,
                                        "mini-opacity",
                                        icon("icons/opacity.svg", theme.text_primary),
                                    )
                                })
                                .when(cfg.mini_opacity_enabled, |el| {
                                    el.border_color(theme.accent).text_color(theme.accent_text)
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .tooltip(text_tooltip(
                                    theme,
                                    "Transparency on/off. Scroll or press ↑/↓ to adjust",
                                ))
                                .track_focus(&opacity_handle)
                                .tab_stop(true)
                                .when(opacity_focused, |el| el.border_color(theme.text_primary))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mini_toggle_opacity(cx);
                                }))
                                .on_key_down(cx.listener(
                                    |this, ev: &gpui::KeyDownEvent, window, cx| {
                                        match ev.keystroke.key.as_str() {
                                            "escape" => this.mini_hide_to_tray(window),
                                            "up" | "+" => this.mini_adjust_opacity(5, cx),
                                            "down" | "-" => this.mini_adjust_opacity(-5, cx),
                                            _ => {}
                                        }
                                    },
                                ))
                                .on_scroll_wheel(cx.listener(
                                    |this, ev: &gpui::ScrollWheelEvent, _, cx| {
                                        let dy = match ev.delta {
                                            ScrollDelta::Lines(pt) => pt.y,
                                            ScrollDelta::Pixels(pt) => f32::from(pt.y) / 20.0,
                                        };
                                        if dy.abs() < 0.01 {
                                            return;
                                        }
                                        let step: i32 = if dy > 0.0 { 5 } else { -5 };
                                        this.mini_adjust_opacity(step, cx);
                                    },
                                )),
                            )
                            .child(
                                mini_btn_el(theme, surface_alpha, "mini-pause", pause_icon)
                                    .tooltip(text_tooltip(
                                        theme,
                                        if self.snapshot.all_paused {
                                            "Resume all"
                                        } else if can_toggle_pause {
                                            "Pause all"
                                        } else {
                                            "Nothing active to pause"
                                        },
                                    ))
                                    .track_focus(&pause_handle)
                                    .tab_stop(true)
                                    .when(pause_focused, |el| el.border_color(theme.text_primary))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.mini_toggle_pause_all();
                                    }))
                                    .on_key_down(cx.listener(
                                        |this, ev: &gpui::KeyDownEvent, window, _cx| {
                                            if ev.keystroke.key.as_str() == "escape" {
                                                this.mini_hide_to_tray(window);
                                            }
                                        },
                                    )),
                            )
                            .child(
                                mini_btn_el(
                                    theme,
                                    surface_alpha,
                                    "mini-expand",
                                    icon("icons/expand.svg", theme.text_primary),
                                )
                                .tooltip(text_tooltip(theme, "Open the full window"))
                                .track_focus(&expand_handle)
                                .tab_stop(true)
                                .when(expand_focused, |el| el.border_color(theme.text_primary))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|this, _, window, _| {
                                    this.mini_expand(window);
                                }))
                                .on_key_down(cx.listener(
                                    |this, ev: &gpui::KeyDownEvent, window, _cx| {
                                        if ev.keystroke.key.as_str() == "escape" {
                                            this.mini_hide_to_tray(window);
                                        }
                                    },
                                )),
                            )
                            .child(
                                mini_btn_el(
                                    theme,
                                    surface_alpha,
                                    "mini-hide",
                                    icon("icons/close.svg", theme.text_primary),
                                )
                                .tooltip(text_tooltip(
                                    theme,
                                    "Hide to tray (downloads keep running)",
                                ))
                                .track_focus(&hide_handle)
                                .tab_stop(true)
                                .when(hide_focused, |el| el.border_color(theme.text_primary))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|this, _, window, _| {
                                    this.mini_hide_to_tray(window);
                                }))
                                .on_key_down(cx.listener(
                                    |this, ev: &gpui::KeyDownEvent, window, _cx| {
                                        if ev.keystroke.key.as_str() == "escape" {
                                            this.mini_hide_to_tray(window);
                                        }
                                    },
                                )),
                            ),
                    ),
            )
            .when(detail_mode, |el| {
                let detail_scroll_handle = self.detail_scroll.clone();
                let row_caches = &mut self.mini_row_caches;
                let speed_display = &self.speed_display;
                el.child(
                    // LG-R18-010: the list container is the single tab stop for the
                    // detail rows. Rows remain informational only (no per-row tab
                    // stops); PageUp/PageDown/↑/↓ scroll the viewport while focused.
                    div()
                        .id("mini-detail-list")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&detail_scroll_handle)
                        .gap_2()
                        .track_focus(&detail_handle)
                        .tab_stop(true)
                        .when(detail_list_focused, |el| {
                            el.border_1().border_color(theme.accent)
                        })
                        .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                            let key = ev.keystroke.key.as_str();
                            if key == "escape" {
                                this.mini_hide_to_tray(window);
                            } else if this.mini_scroll_detail(key) {
                                cx.stop_propagation();
                            }
                        }))
                        .when(
                            detail_fallback && detail_snapshot_items.is_empty(),
                            |list| {
                                list.child(
                                    div()
                                        .text_size(metrics::TEXT_BODY)
                                        .text_color(theme.text_muted)
                                        .child("No active downloads"),
                                )
                            },
                        )
                        .children(
                            detail_snapshot_items
                                .iter()
                                .filter(|item| detail_fallback || is_mini_detail_active(item))
                                .take(if detail_fallback { 5 } else { 64 })
                                .map(|item| {
                                    let shown_speed = speed_display.row(item.id);
                                    let cache = row_caches
                                        .entry(item.id)
                                        .or_insert_with(|| MiniRowCache::new(item, shown_speed));
                                    render_mini_detail_row(
                                        theme,
                                        surface_alpha,
                                        item,
                                        cache,
                                        shown_speed,
                                        detail_show_segments,
                                    )
                                }),
                        ),
                )
                // Fixed footer below the scrollable list (not scrolled away with it);
                // the first-5 fallback renders no overflow, so it stays footer-free.
                .when_some(
                    mini_overflow_footer_text(detail_overflow),
                    |d, text| {
                        d.child(
                            div()
                                .text_size(metrics::TEXT_CAPTION)
                                .text_color(theme.text_muted)
                                .child(text),
                        )
                    },
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .h(px(4.0))
                            .rounded_sm()
                            .bg(theme.progress_track)
                            .overflow_hidden()
                            .child(div().h_full().w(gpui::relative(progress)).bg(theme.accent)),
                    )
                    .child(
                        div()
                            .id("mini-resize-grip")
                            .px_1()
                            .text_size(metrics::TEXT_BODY)
                            .text_color(theme.text_muted)
                            .when(resize_grip_focused, |el| el.text_color(theme.text_primary))
                            .cursor(CursorStyle::ResizeUpLeftDownRight)
                            // LG-R18-009: the grip is also a keyboard control —
                            // arrows resize (Shift = fine 1 px step, else 8 px),
                            // Enter persists (blur persists too, via the subscription
                            // registered in `new`), Escape hides to tray. Mouse drag
                            // below is unchanged.
                            .tooltip(text_tooltip(
                                theme,
                                "Resize — arrow keys (Shift = fine step), Enter saves size",
                            ))
                            .track_focus(&resize_grip_handle)
                            .tab_stop(true)
                            .on_key_down(cx.listener(
                                |this, ev: &gpui::KeyDownEvent, window, cx| {
                                    let key = ev.keystroke.key.as_str();
                                    if key == "escape" {
                                        this.persist_mini_size(window);
                                        this.mini_hide_to_tray(window);
                                    } else if this.mini_keyboard_resize(
                                        key,
                                        ev.keystroke.modifiers.shift,
                                        window,
                                        cx,
                                    ) {
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.start_resize(
                                        ResizeEdges {
                                            right: true,
                                            bottom: true,
                                        },
                                        ev.position,
                                        window,
                                    );
                                }),
                            )
                            .child("◢"),
                    ),
            )
            // Flush edge & corner resize zones so grabbing any right/bottom edge resizes reliably.
            .child(
                div()
                    .id("mini-resize-right")
                    .absolute()
                    .top_0()
                    .bottom_6()
                    .right_0()
                    .w(px(8.0))
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.start_resize(
                                ResizeEdges {
                                    right: true,
                                    bottom: false,
                                },
                                ev.position,
                                window,
                            );
                        }),
                    ),
            )
            .child(
                div()
                    .id("mini-resize-bottom")
                    .absolute()
                    .left_0()
                    .right_6()
                    .bottom_0()
                    .h(px(8.0))
                    .cursor(CursorStyle::ResizeUpDown)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.start_resize(
                                ResizeEdges {
                                    right: false,
                                    bottom: true,
                                },
                                ev.position,
                                window,
                            );
                        }),
                    ),
            )
            .child(
                div()
                    .id("mini-resize-corner")
                    .absolute()
                    .right_0()
                    .bottom_0()
                    .w(px(24.0))
                    .h(px(24.0))
                    .cursor(CursorStyle::ResizeUpLeftDownRight)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.start_resize(
                                ResizeEdges {
                                    right: true,
                                    bottom: true,
                                },
                                ev.position,
                                window,
                            );
                        }),
                    ),
            )
            .into_any_element()
    }
}

/// Overflow label for the fixed detail footer; `None` when every active row fits
/// under the 64-row cap (including the first-5 fallback, where nothing is active).
fn mini_overflow_footer_text(overflow: usize) -> Option<String> {
    (overflow > 0).then(|| format!("+{overflow} more — open the full view"))
}

/// Whether the detail list shows this row as an "active" entry (the 64-row filtered list);
/// everything else only appears through the first-5 fallback when no such row exists.
fn is_mini_detail_active(item: &DownloadItem) -> bool {
    matches!(
        item.status,
        DownloadStatus::Downloading
            | DownloadStatus::Probing
            | DownloadStatus::Finalizing
            | DownloadStatus::Queued
            | DownloadStatus::Paused
    )
}

/// Inputs that determine a detail row's status text. Keeping the failed error as an owned
/// `String` here is what lets a cache hit compare it with `&str`/`String` without allocating;
/// it is cloned only when the key is (re)built on a miss.
enum MiniRowStatusKey {
    // Byte inputs key on `display_bytes_key` (mirrors the percent text's
    // display-precision keying): sub-display byte ticks hit the cached text.
    Downloading {
        downloaded: (u8, u64),
        total: Option<(u8, u64)>,
        shown_speed_bps: u64,
        eta_secs: Option<u64>,
    },
    Probing,
    Queued,
    Paused {
        downloaded: (u8, u64),
        total: Option<(u8, u64)>,
    },
    Finalizing {
        post_phase: Option<PostPhase>,
        post_started_unix: Option<u64>,
        now_unix: u64,
    },
    Completed {
        downloaded: u64,
        total: Option<u64>,
        extract_error: Option<String>,
        sha256_verified: Option<bool>,
        sha256_error: Option<String>,
        recycle_error: Option<String>,
        expected_sha256: bool,
    },
    Failed {
        error: String,
    },
}

impl MiniRowStatusKey {
    fn capture(item: &DownloadItem, shown_speed_bps: u64, now_unix: u64) -> Self {
        match &item.status {
            DownloadStatus::Downloading => Self::Downloading {
                downloaded: display_bytes_key(item.downloaded_bytes),
                total: item.total_bytes.map(display_bytes_key),
                shown_speed_bps,
                eta_secs: item.eta_secs,
            },
            DownloadStatus::Probing => Self::Probing,
            DownloadStatus::Queued => Self::Queued,
            DownloadStatus::Paused => Self::Paused {
                downloaded: display_bytes_key(item.downloaded_bytes),
                total: item.total_bytes.map(display_bytes_key),
            },
            DownloadStatus::Finalizing => Self::Finalizing {
                post_phase: item.post_phase,
                post_started_unix: item.post_started_unix,
                now_unix,
            },
            DownloadStatus::Completed => Self::Completed {
                downloaded: item.downloaded_bytes,
                total: item.total_bytes,
                extract_error: item.extract_error.clone(),
                sha256_verified: item.sha256_verified,
                sha256_error: item.sha256_error.clone(),
                recycle_error: item.recycle_error.clone(),
                expected_sha256: item.expected_sha256.is_some(),
            },
            DownloadStatus::Failed { error } => Self::Failed {
                error: error.clone(),
            },
        }
    }

    /// Compares the cached inputs against the current row without allocating.
    fn matches_item(&self, item: &DownloadItem, shown_speed_bps: u64, now_unix: u64) -> bool {
        match (self, &item.status) {
            (
                Self::Downloading {
                    downloaded,
                    total,
                    shown_speed_bps: speed,
                    eta_secs,
                },
                DownloadStatus::Downloading,
            ) => {
                *downloaded == display_bytes_key(item.downloaded_bytes)
                    && *total == item.total_bytes.map(display_bytes_key)
                    && *speed == shown_speed_bps
                    && *eta_secs == item.eta_secs
            }
            (Self::Probing, DownloadStatus::Probing) => true,
            (Self::Queued, DownloadStatus::Queued) => true,
            (Self::Paused { downloaded, total }, DownloadStatus::Paused) => {
                *downloaded == display_bytes_key(item.downloaded_bytes)
                    && *total == item.total_bytes.map(display_bytes_key)
            }
            (
                Self::Finalizing {
                    post_phase,
                    post_started_unix,
                    now_unix: cached_now,
                },
                DownloadStatus::Finalizing,
            ) => {
                *post_phase == item.post_phase
                    && *post_started_unix == item.post_started_unix
                    && *cached_now == now_unix
            }
            (
                Self::Completed {
                    downloaded,
                    total,
                    extract_error,
                    sha256_verified,
                    sha256_error,
                    recycle_error,
                    expected_sha256,
                },
                DownloadStatus::Completed,
            ) => {
                *downloaded == item.downloaded_bytes
                    && *total == item.total_bytes
                    && extract_error.as_deref() == item.extract_error.as_deref()
                    && *sha256_verified == item.sha256_verified
                    && sha256_error.as_deref() == item.sha256_error.as_deref()
                    && recycle_error.as_deref() == item.recycle_error.as_deref()
                    && *expected_sha256 == item.expected_sha256.is_some()
            }
            (Self::Failed { error }, DownloadStatus::Failed { error: current }) => error == current,
            _ => false,
        }
    }
}

fn push_mini_size_text(out: &mut String, item: &DownloadItem) {
    match item.total_bytes {
        Some(total) => {
            push_format_bytes(out, item.downloaded_bytes);
            out.push_str(" / ");
            push_format_bytes(out, total);
        }
        None => push_format_bytes(out, item.downloaded_bytes),
    }
}

/// Exact status string for one detail row (kept free of GPUI types so it is unit-testable).
/// Uses the single-buffer formatters (P-21) to avoid intermediate string allocations.
fn mini_status_text(item: &DownloadItem, shown_speed_bps: u64, now_unix: u64) -> String {
    let mut out = String::new();
    match &item.status {
        DownloadStatus::Downloading => {
            push_format_speed(&mut out, shown_speed_bps);
            out.push_str(" · ");
            push_mini_size_text(&mut out, item);
            out.push_str(" · ETA ");
            push_format_eta(&mut out, item.eta_secs);
        }
        DownloadStatus::Probing => out.push_str("Connecting…"),
        DownloadStatus::Queued => out.push_str("Queued"),
        DownloadStatus::Paused => {
            out.push_str("Paused · ");
            push_mini_size_text(&mut out, item);
        }
        DownloadStatus::Finalizing => {
            out.push_str(&finalizing_label(item, now_unix));
        }
        DownloadStatus::Completed => {
            out.push_str("Completed · ");
            push_mini_size_text(&mut out, item);
            if let Some(issue) = completed_issue(item) {
                out.push_str(" · ");
                out.push_str(&issue);
            }
        }
        DownloadStatus::Failed { error } => {
            out.push_str("Failed · ");
            out.push_str(error);
        }
    }
    out
}

/// Per-row cache for the Mini-View detail list (P-19): prebuilt element IDs, filename and the
/// last percent/status strings, so the 20 Hz repaint skips ID formatting and leaves unchanged
/// rows without fresh string allocations.
struct MiniRowCache {
    filename_id: SharedString,
    status_id: SharedString,
    filename: SharedString,
    percent_key: Option<u32>,
    percent_text: SharedString,
    status_key: Option<MiniRowStatusKey>,
    status_text: SharedString,
}

impl MiniRowCache {
    fn new(item: &DownloadItem, shown_speed_bps: u64) -> Self {
        let n = item.id.0;
        let mut cache = Self {
            filename_id: SharedString::from(format!("mini-filename-{n}")),
            status_id: SharedString::from(format!("mini-status-{n}")),
            filename: SharedString::new(item.filename.as_str()),
            percent_key: None,
            percent_text: SharedString::from(""),
            status_key: None,
            status_text: SharedString::from(""),
        };
        cache.update(item, shown_speed_bps);
        cache
    }

    fn update(&mut self, item: &DownloadItem, shown_speed_bps: u64) {
        let now_unix = if matches!(item.status, DownloadStatus::Finalizing) {
            unix_now_secs()
        } else {
            0
        };
        self.update_at(item, shown_speed_bps, now_unix);
    }

    fn update_at(&mut self, item: &DownloadItem, shown_speed_bps: u64, now_unix: u64) {
        if self.filename.as_str() != item.filename.as_str() {
            self.filename = SharedString::new(item.filename.as_str());
        }
        let frac = item
            .progress_fraction()
            .unwrap_or(if matches!(item.status, DownloadStatus::Completed) {
                1.0
            } else {
                0.0
            })
            .clamp(0.0, 1.0);
        // Key at the displayed precision (`{:.0}%` of `frac * 100`): the raw `frac` bit
        // pattern would rebuild the percent text on every sub-percent progress tick.
        let percent = (frac * 100.0).round() as u32;
        if self.percent_key != Some(percent) {
            self.percent_key = Some(percent);
            self.percent_text = SharedString::from(format!("{percent}%"));
        }
        let status_matches = self
            .status_key
            .as_ref()
            .is_some_and(|key| key.matches_item(item, shown_speed_bps, now_unix));
        if !status_matches {
            self.status_text =
                SharedString::from(mini_status_text(item, shown_speed_bps, now_unix));
            self.status_key = Some(MiniRowStatusKey::capture(item, shown_speed_bps, now_unix));
        }
    }
}

fn render_mini_detail_row(
    theme: ThemeTokens,
    surface_alpha: f32,
    item: &DownloadItem,
    cache: &mut MiniRowCache,
    shown_speed_bps: u64,
    show_segments: bool,
) -> impl IntoElement + use<> {
    cache.update(item, shown_speed_bps);
    let frac = item
        .progress_fraction()
        .unwrap_or(if matches!(item.status, DownloadStatus::Completed) {
            1.0
        } else {
            0.0
        })
        .clamp(0.0, 1.0);
    let accent_color = match &item.status {
        DownloadStatus::Queued => theme.text_muted,
        DownloadStatus::Probing | DownloadStatus::Downloading | DownloadStatus::Finalizing => {
            theme.accent
        }
        DownloadStatus::Paused => theme.warning,
        DownloadStatus::Completed => {
            if item.sha256_verified == Some(false) || item.sha256_error.is_some() {
                theme.danger
            } else if completed_issue(item).is_some() {
                theme.warning
            } else {
                theme.success
            }
        }
        DownloadStatus::Failed { .. } => theme.danger,
    };
    let status_color = match &item.status {
        DownloadStatus::Failed { .. } => theme.danger,
        DownloadStatus::Completed
            if item.sha256_verified == Some(false) || item.sha256_error.is_some() =>
        {
            theme.danger
        }
        DownloadStatus::Completed if completed_issue(item).is_some() => theme.warning,
        _ => theme.text_muted,
    };
    let filename_id = cache.filename_id.clone();
    let status_id = cache.status_id.clone();
    let filename = cache.filename.clone();
    let percent_text = cache.percent_text.clone();
    let status_text = cache.status_text.clone();

    let bar = if show_segments && item.segment_progress.len() > 1 {
        div()
            .flex()
            .w_full()
            .h(px(4.0))
            .gap(px(2.0))
            .children(item.segment_progress.iter().map(|&p| {
                div()
                    .flex_1()
                    .h_full()
                    .rounded_sm()
                    .bg(theme.progress_track)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(p.clamp(0.0, 1.0)))
                            .bg(accent_color),
                    )
            }))
            .into_any_element()
    } else {
        div()
            .w_full()
            .h(px(4.0))
            .rounded_sm()
            .bg(theme.progress_track)
            .overflow_hidden()
            .child(div().h_full().w(gpui::relative(frac)).bg(accent_color))
            .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1()
        .rounded(metrics::RADIUS_MD)
        .bg(theme.surface.opacity(surface_alpha))
        .border_1()
        .border_color(theme.hairline)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(metrics::TEXT_BODY)
                        .text_color(theme.text_primary)
                        .line_clamp(1)
                        .text_ellipsis()
                        .id(filename_id)
                        .tooltip(text_tooltip(theme, filename.clone()))
                        .child(filename),
                )
                .child(tnum(
                    div()
                        .text_size(metrics::TEXT_BODY)
                        .text_color(theme.text_muted)
                        .child(percent_text),
                )),
        )
        .child(tnum(
            div()
                .text_size(metrics::TEXT_BODY)
                .text_color(status_color)
                .line_clamp(1)
                .text_ellipsis()
                .id(status_id)
                .tooltip(text_tooltip(theme, status_text.clone()))
                .child(status_text),
        ))
        .child(bar)
}

/// Shifts the window so the upcoming expansion stays inside the monitor work area. The pill sits
/// in a corner more often than not; resizing keeps the origin, so a plain resize could push half
/// of the expanded bar off-screen.
fn keep_expansion_on_screen(window: &Window, width: f32, height: f32) {
    let Some(hwnd) = hwnd_from_window(window) else {
        return;
    };
    let Some(rect) = get_window_rect(hwnd) else {
        return;
    };
    let scale = window.scale_factor();
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    // `GetWindowRect` includes the invisible DWM border, so clamping the content size as if it
    // were the window rect left the right/bottom border hanging over the taskbar. Measure the
    // non-client inset in physical pixels at the window's current DPI.
    let (inset_w, inset_h) = get_window_frame_inset(hwnd).unwrap_or((0, 0));
    let desired = expansion_rect(rect, width, height, scale, inset_w, inset_h);
    let clamped = clamp_to_nearest_monitor(desired);
    if (clamped.left, clamped.top) != (desired.left, desired.top) {
        set_window_position(
            hwnd,
            PhysicalPoint {
                x: clamped.left,
                y: clamped.top,
            },
        );
    }
}

/// Computes the unclamped target window rectangle for initial restore or a DPI change.
///
/// - When `pill_collapsed` is true, keeps the current origin and sizes to the pill's logical
///   dimensions at `scale` plus the physical non-client inset so a DPI change never teleports
///   or expands the pill back to the saved full-bar bounds.
/// - When expanded and `initial_restore` is true, restores both origin and logical size from
///   `saved_pos` (falling back to `current_rect` when absent).
/// - When expanded and `initial_restore` is false (live DPI change), keeps `current_rect`'s
///   origin so dragging across a monitor boundary does not snap back to a stale saved position,
///   while rescaling the saved logical size to the new DPI.
fn desired_rect_for_clamp(
    current_rect: PhysicalRect,
    saved_pos: Option<MiniWindowPos>,
    initial_restore: bool,
    pill_collapsed: bool,
    scale: f32,
    inset_w: i32,
    inset_h: i32,
) -> PhysicalRect {
    if pill_collapsed {
        let w = (MINI_PILL_WIDTH_PX * scale).round() as i32 + inset_w;
        let h = (MINI_PILL_HEIGHT_PX * scale).round() as i32 + inset_h;
        return PhysicalRect {
            left: current_rect.left,
            top: current_rect.top,
            right: current_rect.left + w,
            bottom: current_rect.top + h,
        };
    }
    match saved_pos {
        Some(pos) => {
            let left = if initial_restore {
                pos.x
            } else {
                current_rect.left
            };
            let top = if initial_restore {
                pos.y
            } else {
                current_rect.top
            };
            let w = pos
                .width
                .map(|v| {
                    ((v as f32).clamp(MINI_MIN_WIDTH, MINI_MAX_WIDTH) * scale).round() as i32
                        + inset_w
                })
                .unwrap_or_else(|| current_rect.width());
            let h = pos
                .height
                .map(|v| {
                    ((v as f32).clamp(MINI_MIN_HEIGHT, MINI_MAX_HEIGHT) * scale).round() as i32
                        + inset_h
                })
                .unwrap_or_else(|| current_rect.height());
            PhysicalRect {
                left,
                top,
                right: left + w,
                bottom: top + h,
            }
        }
        None => current_rect,
    }
}

/// Screen rect the window would occupy at `cursor` during a drag, keeping the grab offset and
/// the current window size.
fn dragged_rect(
    start_cursor: PhysicalPoint,
    start_window: PhysicalPoint,
    cursor: PhysicalPoint,
    current: PhysicalRect,
) -> PhysicalRect {
    let left = start_window.x + (cursor.x - start_cursor.x);
    let top = start_window.y + (cursor.y - start_cursor.y);
    PhysicalRect {
        left,
        top,
        right: left + current.width(),
        bottom: top + current.height(),
    }
}

/// Window rect an expansion would occupy, including the invisible DWM border: content size at
/// the current origin plus the border inset measured on the collapsed pill.
fn expansion_rect(
    current: PhysicalRect,
    width: f32,
    height: f32,
    scale: f32,
    inset_w: i32,
    inset_h: i32,
) -> PhysicalRect {
    let content_w = (width * scale).round() as i32;
    let content_h = (height * scale).round() as i32;
    PhysicalRect {
        left: current.left,
        top: current.top,
        right: current.left + content_w + inset_w,
        bottom: current.top + content_h + inset_h,
    }
}

/// Second line of the compact bar. Kept out of `render` so the idle, finalizing and paused
/// wording is unit-testable without a window; a paused queue used to claim "Ready".
fn compact_subtitle(snapshot: &EngineSnapshot, speed_bps: u64) -> String {
    let failed = snapshot
        .items
        .iter()
        .filter(|i| matches!(i.status, DownloadStatus::Failed { .. }))
        .count();
    let queued = snapshot
        .items
        .iter()
        .filter(|i| matches!(i.status, DownloadStatus::Queued))
        .count();
    let paused = snapshot
        .items
        .iter()
        .filter(|i| matches!(i.status, DownloadStatus::Paused))
        .count();
    // Failed/queued counts ride along in every state: hiding them behind
    // the speed line (or behind "Ready") left the row that needs action
    // invisible on the compact bar.
    let mut suffix = String::new();
    if queued > 0 {
        suffix.push_str(&format!(" \u{00B7} {queued} queued"));
    }
    if failed > 0 {
        suffix.push_str(&format!(" \u{00B7} {failed} failed"));
    }
    let only_finalizing = snapshot.active_count > 0
        && snapshot
            .items
            .iter()
            .filter(|i| i.status.is_active())
            .all(|i| matches!(i.status, DownloadStatus::Finalizing));
    if only_finalizing {
        let label = match snapshot
            .items
            .iter()
            .find(|i| matches!(i.status, DownloadStatus::Finalizing))
        {
            Some(item) => finalizing_label(item, unix_now_secs()),
            None => "Finalizing\u{2026}".to_string(),
        };
        format!("{label}{suffix}")
    } else if snapshot.active_count > 0 {
        // Single-buffer formatters instead of two intermediate strings.
        let mut out = String::new();
        push_format_speed(&mut out, speed_bps);
        out.push_str(" \u{00B7} ETA ");
        push_format_eta(&mut out, snapshot.active_eta_max);
        out.push_str(&suffix);
        out
    } else if snapshot.schedule_waiting && queued > 0 {
        format!("Scheduled{suffix}")
    } else if paused > 0 {
        format!("{paused} paused{suffix}")
    } else if !suffix.is_empty() {
        suffix.trim_start_matches(" \u{00B7} ").to_string()
    } else {
        "Ready".to_string()
    }
}

fn mini_btn(
    theme: ThemeTokens,
    surface_alpha: f32,
    id: &'static str,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    mini_btn_el(theme, surface_alpha, id, label.into().into_any_element())
}

// No accessible name: GPUI 0.2.2 exposes no a11y role/name API (RUNBOOK section 9);
// icon-only mini controls rely on their hover tooltip.
fn mini_btn_el(
    theme: ThemeTokens,
    surface_alpha: f32,
    id: &'static str,
    child: gpui::AnyElement,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .min_w(px(28.0))
        .h(px(28.0))
        .px_1()
        .flex()
        .items_center()
        .justify_center()
        .rounded(metrics::RADIUS_MD)
        .bg(theme.surface_alt.opacity(surface_alpha))
        .border_1()
        .border_color(theme.hairline)
        .text_size(metrics::TEXT_BODY)
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .active(|s| s.bg(theme.surface_hover).border_color(theme.accent))
        .child(child)
}

fn mini_visible_changed(prev: &EngineSnapshot, next: &EngineSnapshot) -> bool {
    if prev.active_count != next.active_count
        || prev.all_paused != next.all_paused
        || prev.ids_revision != next.ids_revision
        || prev.has_error != next.has_error
        || prev.has_queued != next.has_queued
        || prev.schedule_waiting != next.schedule_waiting
    {
        return true;
    }
    // The subtitle prints exact failed/queued counts: a second failure
    // while one is already shown changes the text without flipping either
    // boolean or the membership revision.
    let count = |snap: &EngineSnapshot, failed: bool| {
        snap.items
            .iter()
            .filter(|i| {
                if failed {
                    matches!(i.status, DownloadStatus::Failed { .. })
                } else {
                    matches!(i.status, DownloadStatus::Queued)
                }
            })
            .count()
    };
    if (next.has_error && count(prev, true) != count(next, true))
        || (next.has_queued && count(prev, false) != count(next, false))
    {
        return true;
    }
    let prev_p = prev.aggregate_progress.unwrap_or(0.0).clamp(0.0, 1.0);
    let next_p = next.aggregate_progress.unwrap_or(0.0).clamp(0.0, 1.0);
    // 300 px bar: ignore sub-pixel (< 1 px) progress changes between 500 ms speed ticks.
    if (next_p - prev_p).abs() >= (1.0 / MINI_WIDTH_PX)
        || (prev.aggregate_progress.is_some() != next.aggregate_progress.is_some())
    {
        return true;
    }
    if prev.active_eta_max != next.active_eta_max {
        return true;
    }
    if next.active_count == 1 {
        let prev_name = prev
            .items
            .iter()
            .find(|i| i.status.is_active())
            .map(|i| i.filename.as_str());
        let next_name = next
            .items
            .iter()
            .find(|i| i.status.is_active())
            .map(|i| i.filename.as_str());
        if prev_name != next_name {
            return true;
        }
    }
    false
}

fn save_mini_position(shared: &SharedAppContext, window: &Window) {
    if let Some(hwnd) = hwnd_from_window(window)
        && let Some(rect) = get_window_rect(hwnd)
    {
        let logical_size = window.bounds().size;
        shared.update_config(|cfg| {
            cfg.mini_window_pos = Some(MiniWindowPos {
                x: rect.left,
                y: rect.top,
                width: Some(
                    f32::from(logical_size.width)
                        .round()
                        .clamp(MINI_MIN_WIDTH, MINI_MAX_WIDTH) as u32,
                ),
                height: Some(
                    f32::from(logical_size.height)
                        .round()
                        .clamp(MINI_MIN_HEIGHT, MINI_MAX_HEIGHT) as u32,
                ),
            });
        });
    }
}

/// Which tab stop should own keyboard focus in the current Mini-View shape (LG-006).
/// A handle from the other shape is stale because its element is no longer rendered, so it
/// must not block re-seeding after a collapse or an expansion.
fn focus_target_for_mode(
    pill_collapsed: bool,
    pill_focused: bool,
    bar_focused: bool,
) -> Option<&'static str> {
    if pill_collapsed {
        (!pill_focused).then_some("mini-pill")
    } else if pill_focused || !bar_focused {
        Some("mini-root")
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
