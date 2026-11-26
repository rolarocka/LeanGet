use std::sync::Arc;
use std::time::Instant;

use gpui::{Context, CursorStyle, MouseButton, Window, div, prelude::*, px};

use crate::config::MiniWindowPos;
use crate::core::model::EngineSnapshot;
use crate::io::win32_window::{
    PhysicalPoint, PhysicalRect, clamp_to_nearest_monitor, configure_mini_window, get_cursor_pos,
    get_window_rect, release_capture, set_capture, set_window_position,
};
use crate::ui::theme::ThemeTokens;
use crate::ui::{
    AppMode, SharedAppContext, SpeedDisplay, format_eta, format_speed, hwnd_from_window,
};

pub const MINI_WIDTH_PX: f32 = 300.0;
pub const MINI_HEIGHT_PX: f32 = 64.0;

pub struct MiniView {
    shared: Arc<SharedAppContext>,
    snapshot: EngineSnapshot,
    /// Smoothed total speed (the raw engine snapshot jumps at 20 Hz).
    speed_display: SpeedDisplay,
    configured: bool,
    drag_origin: Option<(PhysicalPoint, PhysicalPoint)>,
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
        window.on_window_should_close(cx, move |window, _| {
            save_mini_position(&shared_close, window);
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
                    this.speed_display.ingest(Instant::now(), &next_snap);
                    this.snapshot = next_snap;
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut mode_rx = shared.subscribe_mode();
        let shared_cmd = Arc::clone(&shared);
        cx.spawn_in(window, async move |_, window_cx| {
            loop {
                if *mode_rx.borrow() != AppMode::Mini {
                    let _ = window_cx.update(|window, _| {
                        save_mini_position(&shared_cmd, window);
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

        Self {
            shared,
            snapshot,
            speed_display,
            configured: false,
            drag_origin: None,
        }
    }

    fn ensure_native_topmost_and_clamped(&mut self, window: &Window) {
        if self.configured {
            return;
        }
        self.configured = true;

        let Some(hwnd) = hwnd_from_window(window) else {
            return;
        };
        let _ = configure_mini_window(hwnd);

        if let Some(current_rect) = get_window_rect(hwnd) {
            let desired_rect = match self.shared.config_snapshot().mini_window_pos {
                Some(pos) => PhysicalRect {
                    left: pos.x,
                    top: pos.y,
                    right: pos.x + current_rect.width(),
                    bottom: pos.y + current_rect.height(),
                },
                None => current_rect,
            };
            let clamped = clamp_to_nearest_monitor(desired_rect);
            set_window_position(
                hwnd,
                PhysicalPoint {
                    x: clamped.left,
                    y: clamped.top,
                },
            );
        }
    }
}

impl Render for MiniView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_native_topmost_and_clamped(window);

        let cfg = self.shared.config_snapshot();
        let theme = ThemeTokens::resolve(cfg.theme, cfg.accent, cfg.contrast);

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

        let subtitle = if self.snapshot.active_count > 0 {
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
            div()
                .text_xs()
                .text_color(theme.text_primary)
                .child("▶\u{FE0E}")
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(2.5))
                .child(div().w(px(2.0)).h(px(10.0)).rounded_sm().bg(theme.text_primary))
                .child(div().w(px(2.0)).h(px(10.0)).rounded_sm().bg(theme.text_primary))
                .into_any_element()
        };

        let has_intake_pulse = self.shared.active_browser_intake().is_some();

        div()
            .flex()
            .flex_col()
            .justify_between()
            .size_full()
            .bg(theme.bg)
            .when(has_intake_pulse, |el| el.border_1().border_color(theme.accent))
            .px_2p5()
            .py_1p5()
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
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
            .on_mouse_move(cx.listener(|this, _, window, _| {
                if let Some((start_cursor, start_win)) = this.drag_origin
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
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    if this.drag_origin.take().is_some() {
                        release_capture();
                        save_mini_position(&this.shared, window);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    if this.drag_origin.take().is_some() {
                        release_capture();
                        save_mini_position(&this.shared, window);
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
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                mini_btn_el(theme, "mini-pause", pause_icon)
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
                                mini_btn(theme, "mini-expand", "↗")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, window, _| {
                                        save_mini_position(&this.shared, window);
                                        this.shared.request_mode(AppMode::Full);
                                    })),
                            )
                            .child(
                                mini_btn(theme, "mini-hide", "×")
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
            .child(
                div()
                    .w_full()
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
    }
}

fn mini_btn(
    theme: ThemeTokens,
    id: &'static str,
    label: &'static str,
) -> gpui::Stateful<gpui::Div> {
    mini_btn_el(theme, id, label.into_any_element())
}

fn mini_btn_el(
    theme: ThemeTokens,
    id: &'static str,
    child: gpui::AnyElement,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w(px(24.0))
        .h(px(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(theme.surface_alt)
        .border_1()
        .border_color(theme.border)
        .text_xs()
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .child(child)
}

fn save_mini_position(shared: &SharedAppContext, window: &Window) {
    if let Some(hwnd) = hwnd_from_window(window)
        && let Some(rect) = get_window_rect(hwnd)
    {
        shared.update_config(|cfg| {
            cfg.mini_window_pos = Some(MiniWindowPos {
                x: rect.left,
                y: rect.top,
            });
        });
    }
}
