use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Context, CursorStyle, ExternalPaths, MouseButton, Pixels, Point, ScrollDelta, SharedString,
    Window, canvas, div, prelude::*, px, size,
};

use crate::config::{MiniBackdrop, MiniWindowPos};
use crate::core::model::{AddDownloadRequest, DownloadItem, DownloadStatus, EngineSnapshot};
use crate::io::win32_window::{
    PhysicalPoint, PhysicalRect, apply_mini_backdrop, clamp_to_nearest_monitor,
    configure_mini_window, get_cursor_pos, get_window_rect, release_capture, set_capture,
    set_window_bounds, set_window_position, snap_to_nearest_monitor_edges,
};
use crate::ui::theme::{ThemeTokens, metrics};
use crate::ui::icon;
use crate::ui::{
    AppMode, SharedAppContext, SpeedDisplay, extract_urls_from_external_paths, format_bytes,
    format_eta, format_speed, hwnd_from_window, text_tooltip, tnum,
};

pub const MINI_WIDTH_PX: f32 = 300.0;
pub const MINI_HEIGHT_PX: f32 = 64.0;
const MINI_MIN_WIDTH: f32 = 280.0;
const MINI_MAX_WIDTH: f32 = 760.0;
const MINI_MIN_HEIGHT: f32 = 64.0;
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
        (start_h + dy).clamp(MINI_MIN_HEIGHT, MINI_MAX_HEIGHT).round()
    } else {
        start_h
    };
    (new_w, new_h)
}

pub struct MiniView {
    shared: Arc<SharedAppContext>,
    snapshot: EngineSnapshot,
    /// Smoothed total and per-item speeds (the raw engine snapshot jumps at 20 Hz).
    speed_display: SpeedDisplay,
    configured: bool,
    last_backdrop: MiniBackdrop,
    last_detail_notify: Instant,
    last_active_at: Instant,
    pill_collapsed: bool,
    hovered: bool,
    drag_origin: Option<(PhysicalPoint, PhysicalPoint)>,
    resize_origin: Option<(Point<Pixels>, (f32, f32), ResizeEdges)>,
    last_requested_size: Option<(f32, f32)>,
}

impl MiniView {
    pub fn new(
        shared: Arc<SharedAppContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
                shared_close.request_mode(AppMode::Tray);
            }
            true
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
                        || (now.duration_since(this.last_detail_notify) >= DETAIL_NOTIFY_MIN_INTERVAL
                            && this.snapshot.active_count > 0);
                    this.snapshot = next_snap;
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
                    let cfg = this.shared.config_snapshot();
                    let should_collapse = cfg.mini_auto_collapse
                        && this.snapshot.active_count == 0
                        && !this.hovered
                        && this.drag_origin.is_none()
                        && this.resize_origin.is_none()
                        && this.shared.active_browser_intake().is_none()
                        && this.last_active_at.elapsed() >= Duration::from_secs(AUTO_COLLAPSE_IDLE_SECS);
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

        let initial_backdrop = shared.config_snapshot().mini_backdrop;
        Self {
            shared,
            snapshot,
            speed_display,
            configured: false,
            last_backdrop: initial_backdrop,
            last_detail_notify: Instant::now(),
            last_active_at: Instant::now(),
            pill_collapsed: false,
            hovered: false,
            drag_origin: None,
            resize_origin: None,
            last_requested_size: None,
        }
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        let urls = extract_urls_from_external_paths(paths.paths());
        for url in urls {
            let _ = self.shared.engine.add_download(AddDownloadRequest {
                url,
                ..Default::default()
            });
        }
        self.last_active_at = Instant::now();
        cx.notify();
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

    fn ensure_native_topmost_and_clamped(&mut self, window: &mut Window) {
        if self.configured {
            return;
        }
        self.configured = true;

        let Some(hwnd) = hwnd_from_window(window) else {
            return;
        };
        let cfg = self.shared.config_snapshot();
        let _ = configure_mini_window(hwnd);
        apply_mini_backdrop(hwnd, cfg.mini_backdrop);
        self.last_backdrop = cfg.mini_backdrop;
        let scale = window.scale_factor().max(1.0);
        if let Some(current_rect) = get_window_rect(hwnd) {
            let desired_rect = match cfg.mini_window_pos {
                Some(pos) => {
                    let w = pos
                        .width
                        .map(|v| {
                            ((v as f32).clamp(MINI_MIN_WIDTH, MINI_MAX_WIDTH) * scale).round()
                                as i32
                        })
                        .unwrap_or_else(|| current_rect.width());
                    let h = pos
                        .height
                        .map(|v| {
                            ((v as f32).clamp(MINI_MIN_HEIGHT, MINI_MAX_HEIGHT) * scale).round()
                                as i32
                        })
                        .unwrap_or_else(|| current_rect.height());
                    PhysicalRect {
                        left: pos.x,
                        top: pos.y,
                        right: pos.x + w,
                        bottom: pos.y + h,
                    }
                }
                None => current_rect,
            };
            let clamped = clamp_to_nearest_monitor(desired_rect);
            set_window_bounds(hwnd, clamped);
        }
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
}

impl Render for MiniView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_native_topmost_and_clamped(window);

        let weak_move = cx.entity().downgrade();
        let weak_up = cx.entity().downgrade();

        let cfg = self.shared.config_snapshot();
        if cfg.mini_backdrop != self.last_backdrop
            && let Some(hwnd) = hwnd_from_window(window)
        {
            self.last_backdrop = cfg.mini_backdrop;
            apply_mini_backdrop(hwnd, cfg.mini_backdrop);
        }
        let theme = ThemeTokens::from_config(&cfg);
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
            (bg_alpha + 0.14).min(0.95)
        } else {
            1.0
        };

        let has_intake_pulse = self.shared.active_browser_intake().is_some();
        if self.snapshot.active_count > 0 || has_intake_pulse {
            self.last_active_at = Instant::now();
        }
        let want_pill = cfg.mini_auto_collapse
            && self.snapshot.active_count == 0
            && !self.hovered
            && self.drag_origin.is_none()
            && self.resize_origin.is_none()
            && !has_intake_pulse
            && self.last_active_at.elapsed() >= Duration::from_secs(AUTO_COLLAPSE_IDLE_SECS);
        if want_pill && !self.pill_collapsed {
            save_mini_position(&self.shared, window);
            self.pill_collapsed = true;
            window.resize(size(px(MINI_PILL_WIDTH_PX), px(MINI_PILL_HEIGHT_PX)));
        } else if !want_pill && self.pill_collapsed {
            self.pill_collapsed = false;
            let (rw, rh) = self.restored_mini_size();
            window.resize(size(px(rw), px(rh)));
        }

        if self.pill_collapsed {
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
                .text_size(px(13.0))
                .text_color(theme.text_primary)
                .cursor(CursorStyle::PointingHand)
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
                        .gap_1p5()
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

        let active_eta = self
            .snapshot
            .items
            .iter()
            .filter(|i| i.status.is_active())
            .filter_map(|i| i.eta_secs)
            .max();

        let only_finalizing = self.snapshot.active_count > 0
            && self
                .snapshot
                .items
                .iter()
                .filter(|i| i.status.is_active())
                .all(|i| matches!(i.status, DownloadStatus::Finalizing));
        let subtitle = if only_finalizing {
            "Finalizing…".to_string()
        } else if self.snapshot.active_count > 0 {
            format!(
                "{} · ETA {}",
                format_speed(self.speed_display.total()),
                format_eta(active_eta)
            )
        } else {
            "Ready".to_string()
        };

        let progress = self.snapshot.aggregate_progress.unwrap_or(0.0).clamp(0.0, 1.0);
        let pause_icon = if self.snapshot.all_paused {
            icon("icons/play.svg", theme.text_primary)
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(2.5))
                .child(div().w(px(2.0)).h(px(10.0)).rounded_sm().bg(theme.text_primary))
                .child(div().w(px(2.0)).h(px(10.0)).rounded_sm().bg(theme.text_primary))
                .into_any_element()
        };

        let opacity_label = if cfg.mini_opacity_enabled {
            format!("{}%", cfg.mini_opacity_pct)
        } else {
            "◐".to_string()
        };

        let has_intake_pulse = self.shared.active_browser_intake().is_some();

        let detail_items: Vec<DownloadItem> = if detail_mode {
            let mut list: Vec<DownloadItem> = self
                .snapshot
                .items
                .iter()
                .filter(|i| {
                    matches!(
                        i.status,
                        DownloadStatus::Downloading
                            | DownloadStatus::Probing
                            | DownloadStatus::Finalizing
                            | DownloadStatus::Queued
                            | DownloadStatus::Paused
                    )
                })
                .take(10)
                .cloned()
                .collect();
            if list.is_empty() {
                list = self.snapshot.items.iter().take(5).cloned().collect();
            }
            list
        } else {
            Vec::new()
        };

        div()
            .id("mini-root")
            .relative()
            .flex()
            .flex_col()
            .justify_between()
            .size_full()
            .rounded(px(8.0))
            .overflow_hidden()
            .bg(theme.bg.opacity(bg_alpha))
            .when(has_intake_pulse, |el| el.border_2().border_color(theme.accent))
            .when(!has_intake_pulse, |el| el.border_1().border_color(theme.hairline))
            .px_2p5()
            .py_1p5()
            .gap_1()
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
                                        set_window_position(
                                            hwnd,
                                            PhysicalPoint {
                                                x: start_win.x + (cur.x - start_cursor.x),
                                                y: start_win.y + (cur.y - start_cursor.y),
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
                                        let snapped =
                                            snap_to_nearest_monitor_edges(rect, SNAP_EDGE_THRESHOLD_PX);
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
                        && let (Some(cursor), Some(rect)) = (get_cursor_pos(), get_window_rect(hwnd))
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
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .line_clamp(1).text_ellipsis()
                                    .child(title),
                            )
                            .child(
                                tnum(div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .line_clamp(1).text_ellipsis()
                                    .child(subtitle)),
                            ),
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
                                        "Transparency on/off. Scroll over it to adjust",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.shared.update_config(|c| {
                                            c.mini_opacity_enabled = !c.mini_opacity_enabled;
                                        });
                                        cx.notify();
                                    }))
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
                                            this.shared.update_config(|c| {
                                                let next = (i32::from(c.mini_opacity_pct) + step)
                                                    .clamp(35, 100)
                                                    as u8;
                                                c.mini_opacity_pct = next;
                                                c.mini_opacity_enabled = next < 100;
                                            });
                                            cx.notify();
                                        },
                                    )),
                            )
                            .child(
                                mini_btn_el(theme, surface_alpha, "mini-pause", pause_icon)
                                    .tooltip(text_tooltip(
                                        theme,
                                        if self.snapshot.all_paused { "Resume all" } else { "Pause all" },
                                    ))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, _, _| {
                                        if this.snapshot.all_paused {
                                            this.shared.engine.resume_all();
                                        } else {
                                            this.shared.engine.pause_all();
                                        }
                                    })),
                            )
                            .child(
                                mini_btn_el(
                                    theme,
                                    surface_alpha,
                                    "mini-expand",
                                    icon("icons/expand.svg", theme.text_primary),
                                )
                                    .tooltip(text_tooltip(theme, "Open the full window"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, window, _| {
                                        save_mini_position(&this.shared, window);
                                        this.shared.request_mode(AppMode::Full);
                                    })),
                            )
                            .child(
                                mini_btn_el(
                                    theme,
                                    surface_alpha,
                                    "mini-hide",
                                    icon("icons/close.svg", theme.text_primary),
                                )
                                    .tooltip(text_tooltip(theme, "Hide to tray (downloads keep running)"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, window, _| {
                                        save_mini_position(&this.shared, window);
                                        this.shared.request_mode(AppMode::Tray);
                                    })),
                            ),
                    ),
            )
            .when(detail_mode, |el| {
                el.child(
                    div()
                        .id("mini-detail-list")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .gap_1()
                        .py_1()
                        .when(detail_items.is_empty(), |list| {
                            list.child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(theme.text_muted)
                                    .child("No active downloads"),
                            )
                        })
                        .children(detail_items.into_iter().map(|item| {
                            let shown_speed = self.speed_display.row(item.id);
                            render_mini_detail_row(
                                theme,
                                surface_alpha,
                                &item,
                                shown_speed,
                                cfg.show_segment_progress,
                            )
                        })),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .h(px(4.0))
                            .rounded_sm()
                            .bg(theme.progress_track)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(progress))
                                    .bg(theme.accent),
                            ),
                    )
                    .child(
                        div()
                            .id("mini-resize-grip")
                            .px_0p5()
                            .text_size(px(13.0))
                            .text_color(theme.text_muted)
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

fn render_mini_detail_row(
    theme: ThemeTokens,
    surface_alpha: f32,
    item: &DownloadItem,
    shown_speed_bps: u64,
    show_segments: bool,
) -> impl IntoElement + use<> {
    let frac = item.progress_fraction().unwrap_or(0.0).clamp(0.0, 1.0);
    let size_text = match item.total_bytes {
        Some(total) => format!(
            "{} / {}",
            format_bytes(item.downloaded_bytes),
            format_bytes(total)
        ),
        None => format_bytes(item.downloaded_bytes),
    };
    let status_text = match &item.status {
        DownloadStatus::Downloading => format!(
            "{size_text} · {} · {}",
            format_speed(shown_speed_bps),
            format_eta(item.eta_secs)
        ),
        DownloadStatus::Probing => "Probing…".to_string(),
        DownloadStatus::Queued => "Queued".to_string(),
        DownloadStatus::Paused => format!("Paused · {size_text}"),
        DownloadStatus::Finalizing => format!("Finalizing… · {size_text}"),
        DownloadStatus::Completed => format!("Done · {size_text}"),
        DownloadStatus::Failed { error } => format!("Failed: {error}"),
    };

    let bar = if show_segments && !item.segment_progress.is_empty() {
        div()
            .flex()
            .w_full()
            .h(px(3.0))
            .gap(px(1.5))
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
                            .bg(theme.accent),
                    )
            }))
            .into_any_element()
    } else {
        div()
            .w_full()
            .h(px(3.0))
            .rounded_sm()
            .bg(theme.progress_track)
            .overflow_hidden()
            .child(div().h_full().w(gpui::relative(frac)).bg(theme.accent))
            .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .px_1p5()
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
                        .text_size(px(13.0))
                        .text_color(theme.text_primary)
                        .line_clamp(1).text_ellipsis()
                        .child(item.filename.clone()),
                )
                .child(
                    tnum(div()
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(format!("{:.0}%", frac * 100.0))),
                ),
        )
        .child(
            tnum(div()
                .text_size(px(13.0))
                .text_color(theme.text_muted)
                .line_clamp(1).text_ellipsis()
                .child(status_text)),
        )
        .child(bar)
}

fn mini_btn(
    theme: ThemeTokens,
    surface_alpha: f32,
    id: &'static str,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    mini_btn_el(theme, surface_alpha, id, label.into().into_any_element())
}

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
        .text_size(px(13.0))
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .active(|s| s.bg(theme.surface_hover).border_color(theme.accent))
        .child(child)
}

fn mini_visible_changed(prev: &EngineSnapshot, next: &EngineSnapshot) -> bool {
    if prev.active_count != next.active_count || prev.all_paused != next.all_paused {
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
    let prev_eta = prev
        .items
        .iter()
        .filter(|i| i.status.is_active())
        .filter_map(|i| i.eta_secs)
        .max();
    let next_eta = next
        .items
        .iter()
        .filter(|i| i.status.is_active())
        .filter_map(|i| i.eta_secs)
        .max();
    if prev_eta != next_eta {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_resized_dimensions_respects_active_edges_and_bounds() {
        assert_eq!(
            compute_resized_dimensions(
                300.0,
                64.0,
                140.4,
                95.6,
                ResizeEdges {
                    right: true,
                    bottom: false,
                },
            ),
            (440.0, 64.0)
        );
        assert_eq!(
            compute_resized_dimensions(
                300.0,
                64.0,
                140.4,
                95.6,
                ResizeEdges {
                    right: false,
                    bottom: true,
                },
            ),
            (300.0, 160.0)
        );
        assert_eq!(
            compute_resized_dimensions(
                300.0,
                64.0,
                900.0,
                900.0,
                ResizeEdges {
                    right: true,
                    bottom: true,
                },
            ),
            (MINI_MAX_WIDTH, MINI_MAX_HEIGHT)
        );
        assert_eq!(
            compute_resized_dimensions(
                300.0,
                64.0,
                -500.0,
                -200.0,
                ResizeEdges {
                    right: true,
                    bottom: true,
                },
            ),
            (MINI_MIN_WIDTH, MINI_MIN_HEIGHT)
        );
    }
}
