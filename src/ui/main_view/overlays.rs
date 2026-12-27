use std::sync::Arc;

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, SharedString, Window, div, prelude::*, px,
    uniform_list,
};

use crate::core::model::{DownloadItem, DownloadStatus};
use crate::ui::shell;
use crate::ui::theme::{ThemeTokens, metrics};
use crate::ui::zip_preview::{
    ZIP_IDENTITY_UNVERIFIED_WARNING, ZipPreviewRowProjection, archive_identity_unverified,
    unselectable_reason_suffix,
};
use crate::ui::{format_bytes, text_tooltip};

use super::helpers::{HashVerifyState, ToggleAction, looks_like_zip_url, toggle_action};
use super::widgets::{context_menu_item, ctx_focused, ctx_handle, focus_button, row_button};
use super::{MainView, RowContextMenu, SPEED_PILLS};

impl MainView {
    pub(super) fn render_speed_menu(
        &self,
        theme: ThemeTokens,
        focus_active: bool,
        focus_handle: &FocusHandle,
        pill_handles: &[FocusHandle],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focus_label = if focus_active {
            crate::io::win32_tray::focus_menu_label(true, self.shared.focus_restore_limit_bps())
        } else {
            "Focus mode".to_string()
        };
        let current_bps = self.snapshot.speed_limit_bps;
        div()
                        .flex()
                        .flex_wrap()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .bg(theme.surface_alt)
                        .border_t_1()
                        .border_color(theme.hairline)
                        .child(
                            row_button(theme, "focus-mode-btn", focus_label)
                                .when(focus_active, |el| {
                                    el.bg(theme.selection_bg)
                                        .border_color(theme.accent)
                                        .text_color(theme.accent_text)
                                })
                                .when(focus_handle.is_focused(window), |el| {
                                    el.border_color(theme.text_primary)
                                })
                                .track_focus(focus_handle)
                                .tab_stop(true)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_focus_mode(cx)))
                                .tooltip(text_tooltip(
                                    theme,
                                    "Cap speed at 2 MB/s while you work. Click again to restore your previous limit",
                                )),
                        )
                        .children(SPEED_PILLS.into_iter().enumerate().map(
                            |(ix, (pill_id, label, bps))| {
                            let pill_handle = pill_handles[ix].clone();
                            let pill_focused = pill_handle.is_focused(window);
                            let is_current = bps == current_bps;
                            let pill_label =
                                if is_current && !focus_active && bps == crate::ui::FOCUS_MODE_BPS {
                                    format!("{label} \u{00B7} manual")
                                } else {
                                    label.to_string()
                                };
                            row_button(theme, SharedString::from(pill_id), pill_label)
                                .when(is_current, |el| {
                                    el.bg(theme.selection_bg)
                                        .border_color(theme.accent)
                                        .text_color(theme.accent_text)
                                })
                                .when(pill_focused, |el| el.border_color(theme.text_primary))
                                .track_focus(&pill_handle)
                                .tab_stop(true)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_speed_limit(bps, cx);
                                }))
                        }))
                        .child(div().w(px(120.0)).child(self.custom_speed_input.clone()))
                        .when_some(self.speed_input_error.as_ref(), |el, err| {
                            el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err.clone()))
                        })
    }

    pub(super) fn render_context_menu_overlay(
        &self,
        menu: RowContextMenu,
        item: Arc<DownloadItem>,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let vp = window.viewport_size();
        let menu_w = px(196.0);
        let menu_h = px(252.0);
        let max_x = (vp.width - menu_w - px(8.0)).max(px(8.0));
        let max_y = (vp.height - menu_h - px(8.0)).max(px(8.0));
        let left = menu.position.x.max(px(8.0)).min(max_x);
        let top = menu.position.y.max(px(8.0)).min(max_y);
        let id = item.id;
        let is_completed = item.status.is_terminal();
        let is_running = item.status.is_active();
        let is_queued = matches!(item.status, DownloadStatus::Queued);
        let is_finalizing = matches!(item.status, DownloadStatus::Finalizing);
        // No upfront path/url clones: the menu re-renders every frame while
        // open, and the click closures below capture `Arc` clones of the
        // already-shared row (`item`) and clone the field only at click time.
        let has_computed_hash = matches!(
            self.hash_states.get(&id),
            Some(HashVerifyState::Computed(_))
        );
        // LG-016: the context-menu Remove shares the row delete's two-click armed
        // state (`helpers::delete_click_action`): the first activation only arms,
        // the second confirms. Dismissing the menu via the backdrop disarms again.
        let remove_armed = self
            .armed_delete
            .is_some_and(|(armed_id, _)| armed_id == id);
        div()
            .id("row-context-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.context_menu = None;
                    if this
                        .armed_delete
                        .is_some_and(|(armed_id, _)| armed_id == id)
                    {
                        this.armed_delete = None;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    this.context_menu = None;
                    if this
                        .armed_delete
                        .is_some_and(|(armed_id, _)| armed_id == id)
                    {
                        this.armed_delete = None;
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id("row-context-menu")
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(menu_w)
                    .p_1()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .rounded_md()
                    .bg(theme.surface_alt)
                    .border_1()
                    .border_color(theme.hairline)
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .when(is_completed, |m| {
                        let open_row = Arc::clone(&item);
                        let rev_row = Arc::clone(&item);
                        let sha_row = Arc::clone(&item);
                        m.child(context_menu_item(
                            theme,
                            "ctx-open",
                            "Open file",
                            theme.text_primary,
                            ctx_handle(&menu, "ctx-open"),
                            ctx_focused(&menu, "ctx-open", window),
                            cx,
                            move |this, _, cx| {
                                shell::open_file(open_row.target_path.clone());
                                this.context_menu = None;
                                cx.notify();
                            },
                        ))
                        .child(context_menu_item(
                            theme,
                            "ctx-reveal",
                            "Reveal in Explorer",
                            theme.text_primary,
                            ctx_handle(&menu, "ctx-reveal"),
                            ctx_focused(&menu, "ctx-reveal", window),
                            cx,
                            move |this, _, cx| {
                                shell::reveal(rev_row.target_path.clone());
                                this.context_menu = None;
                                cx.notify();
                            },
                        ))
                        .when(has_computed_hash, |m| {
                            m.child(context_menu_item(
                                theme,
                                "ctx-copy-hash",
                                "Copy SHA-256",
                                theme.accent_text,
                                ctx_handle(&menu, "ctx-copy-hash"),
                                ctx_focused(&menu, "ctx-copy-hash", window),
                                cx,
                                move |this, _, cx| {
                                    this.copy_hash(id, cx);
                                    this.context_menu = None;
                                    cx.notify();
                                },
                            ))
                        })
                        .when(!has_computed_hash, |m| {
                            m.child(context_menu_item(
                                theme,
                                "ctx-sha",
                                "Verify SHA-256",
                                theme.text_primary,
                                ctx_handle(&menu, "ctx-sha"),
                                ctx_focused(&menu, "ctx-sha", window),
                                cx,
                                move |this, _, cx| {
                                    this.verify_sha256(id, sha_row.target_path.clone(), cx);
                                    this.context_menu = None;
                                    cx.notify();
                                },
                            ))
                        })
                    })
                    .when(!is_completed && !is_finalizing, |m| {
                        let toggle = toggle_action(is_running, is_queued);
                        m.child(context_menu_item(
                            theme,
                            "ctx-toggle",
                            match toggle {
                                ToggleAction::Pause => "Pause",
                                ToggleAction::Resume => "Resume",
                            },
                            theme.text_primary,
                            ctx_handle(&menu, "ctx-toggle"),
                            ctx_focused(&menu, "ctx-toggle", window),
                            cx,
                            move |this, _, cx| {
                                match toggle {
                                    ToggleAction::Pause => this.shared.engine.pause(id),
                                    ToggleAction::Resume => this.shared.engine.resume(id),
                                }
                                this.context_menu = None;
                                cx.notify();
                            },
                        ))
                        .when(is_queued, |m| {
                            m.child(context_menu_item(
                                theme,
                                "ctx-start-now",
                                "Start now",
                                theme.text_primary,
                                ctx_handle(&menu, "ctx-start-now"),
                                ctx_focused(&menu, "ctx-start-now", window),
                                cx,
                                move |this, _, cx| {
                                    this.shared.engine.start_now(id);
                                    this.context_menu = None;
                                    cx.notify();
                                },
                            ))
                        })
                        // Like the row buttons: only a stopped download can be relinked.
                        .when(!is_running && !is_queued, |m| {
                            m.child(context_menu_item(
                                theme,
                                "ctx-update-url",
                                "Update URL",
                                theme.text_primary,
                                ctx_handle(&menu, "ctx-update-url"),
                                ctx_focused(&menu, "ctx-update-url", window),
                                cx,
                                move |this, _, cx| {
                                    this.update_row_url(id, cx);
                                    this.context_menu = None;
                                    cx.notify();
                                },
                            ))
                        })
                    })
                    .when(is_finalizing, |m| {
                        m.child(context_menu_item(
                            theme,
                            "ctx-cancel-post",
                            "Cancel post-processing",
                            theme.text_primary,
                            ctx_handle(&menu, "ctx-cancel-post"),
                            ctx_focused(&menu, "ctx-cancel-post", window),
                            cx,
                            move |this, _, cx| {
                                this.shared.engine.cancel_post_processing(id);
                                this.context_menu = None;
                                cx.notify();
                            },
                        ))
                    })
                    .when(!is_completed, |m| {
                        // The partial file exists while the download runs; if it
                        // does not, the async reveal falls back to the parent folder.
                        let rev_row = Arc::clone(&item);
                        m.child(context_menu_item(
                            theme,
                            "ctx-reveal-part",
                            "Reveal in Explorer",
                            theme.text_primary,
                            ctx_handle(&menu, "ctx-reveal-part"),
                            ctx_focused(&menu, "ctx-reveal-part", window),
                            cx,
                            move |this, _, cx| {
                                shell::reveal(rev_row.part_path.clone());
                                this.context_menu = None;
                                cx.notify();
                            },
                        ))
                    })
                    .when(looks_like_zip_url(&item.url), |m| {
                        let zip_item = Arc::clone(&item);
                        m.child(context_menu_item(
                            theme,
                            "ctx-inspect-zip",
                            "Inspect ZIP…",
                            theme.accent_text,
                            ctx_handle(&menu, "ctx-inspect-zip"),
                            ctx_focused(&menu, "ctx-inspect-zip", window),
                            cx,
                            move |this, window, cx| {
                                this.open_zip_preview(zip_item.clone(), window, cx);
                            },
                        ))
                    })
                    .child(context_menu_item(
                        theme,
                        "ctx-copy-url",
                        "Copy URL",
                        theme.text_primary,
                        ctx_handle(&menu, "ctx-copy-url"),
                        ctx_focused(&menu, "ctx-copy-url", window),
                        cx,
                        move |this, _, cx| {
                            #[cfg(feature = "chaos-hook")]
                            if crate::chaos_hook::block_tabu("clipboard-write") {
                                this.context_menu = None;
                                cx.notify();
                                return;
                            }
                            cx.write_to_clipboard(ClipboardItem::new_string(item.url.clone()));
                            this.context_menu = None;
                            cx.notify();
                        },
                    ))
                    .when(!is_finalizing, |m| {
                        m.child(div().h(px(1.0)).my_0p5().bg(theme.border)).child(
                            context_menu_item(
                                theme,
                                "ctx-remove",
                                if remove_armed {
                                    "Confirm remove"
                                } else if is_completed {
                                    "Remove"
                                } else {
                                    "Cancel & delete partial"
                                },
                                theme.danger,
                                ctx_handle(&menu, "ctx-remove"),
                                ctx_focused(&menu, "ctx-remove", window),
                                cx,
                                move |this, _, cx| {
                                    // LG-016: route through the same two-click gate as
                                    // the row button — a single activation only arms
                                    // (menu stays open showing "Confirm remove"); the
                                    // second activation removes and closes the menu.
                                    // Never delete the file from disk here (`false`),
                                    // exactly like the previous menu behaviour.
                                    let was_armed = this
                                        .armed_delete
                                        .is_some_and(|(armed_id, _)| armed_id == id);
                                    if was_armed {
                                        // Confirm click: clear the arm and remove without
                                        // touching the file on disk — the menu never
                                        // deletes files, even if the row was shift-armed.
                                        this.armed_delete = None;
                                        this.shared.engine.cancel_remove(id, false);
                                        this.context_menu = None;
                                    } else {
                                        // First activation only arms (with disarm timeout).
                                        this.on_delete_click(id, is_completed, false, cx);
                                    }
                                    cx.notify();
                                },
                            ),
                        )
                    }),
            )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_zip_preview_overlay(
        &self,
        theme: ThemeTokens,
        zip_close_handle: FocusHandle,
        zip_all_handle: FocusHandle,
        zip_none_handle: FocusHandle,
        zip_extract_handle: FocusHandle,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.zip_preview.current()?;
        let entry_count = state.entries().len();
        let loading = state.loading;
        let extracting = state.extracting;
        let is_error = state.error.is_some();
        // PREVCACHE-003: only once inspection settled (not while both identity
        // fields are still at their loading-time `None` defaults).
        let identity_unverified = !loading
            && !is_error
            && archive_identity_unverified(state.validator(), state.total_bytes());
        // One owned copy each, borrowed from the preview state: the
        // old String clones added a second copy when converting to
        // SharedString, and the tooltip clones below are refcounts.
        // Error still wins over result, with identical content.
        let status_line = state
            .error
            .as_deref()
            .or(state.result.as_deref())
            .map(SharedString::new);
        let display_name = SharedString::new(state.display_name.as_str());
        // Only the count is read here; the row processor below
        // re-borrows `selected` via `current()`, so no clone is
        // borrow-load-bearing (R18).
        let selected_count = state.selected.len();
        let viewport = window.viewport_size();
        let card_w = px(660.0).min((viewport.width - px(48.0)).max(px(320.0)));
        let card_h = px(520.0).min((viewport.height - px(48.0)).max(px(240.0)));

        let scroll = state.scroll.clone();
        // Same underlying handle for the row processor (LG-R15-004b keyboard
        // scroll-follow); `scroll` itself is consumed by `track_scroll` below.
        let processor_scroll = scroll.clone();
        let zip_rows = uniform_list(
            "zip-preview-rows",
            entry_count,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                let Some(state) = this.zip_preview.current() else {
                    return Vec::new();
                };
                let mut zip_row_elements = Vec::new();
                // Project the visible range up front: `state` borrows `this`,
                // and `control_handle` below needs `&mut this`, so the borrow
                // must end before the render loop. The projection carries only
                // Copy scalars plus an `Arc<str>` display-name refcount per row
                // (LG-R16-010) -- never a cloned `RemoteZipEntry`.
                // LG-R13-007/008: rows show the sanitized, deduped final relative path
                // and follow the preview fate (unsafe/over-budget entries unselectable),
                // not the raw archive name or the inherent check alone.
                let range_entries = state.row_projections(range);
                for ZipPreviewRowProjection {
                    index,
                    uncompressed_size,
                    checked,
                    selectable,
                    display_name,
                    unselectable_reason,
                } in range_entries
                {
                    let size = format_bytes(uncompressed_size);
                    let name = SharedString::new(display_name.clone());
                    let handle = this.control_handle(format!("zip-entry-{index}"), cx);
                    let focused = handle.is_focused(window);
                    // LG-R15-004b: keep a tab-focused selectable row scrolled into
                    // view. Non-strict `scroll_to_item` is a no-op when the row is
                    // already visible, so this never jumps for visible rows.
                    if focused && selectable && index < entry_count {
                        processor_scroll.scroll_to_item(index, gpui::ScrollStrategy::Center);
                    }
                    zip_row_elements.push(
                        div()
                            .id(("zip-row", index))
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded(metrics::RADIUS_MD)
                            .when(selectable, |d| {
                                d.cursor_pointer().hover(|s| s.bg(theme.surface_hover))
                            })
                            .when(!selectable, |d| d.opacity(0.4))
                            .when(checked, |d| d.bg(theme.surface))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_zip_entry(index, cx);
                            }))
                            .when(selectable, |d| {
                                d.border_1()
                                    .track_focus(&handle)
                                    .tab_stop(true)
                                    .border_color(gpui::transparent_black())
                                    .when(focused, |d| d.border_color(theme.text_primary))
                            })
                            .child(
                                div()
                                    .w(px(14.0))
                                    .text_size(px(12.0))
                                    .text_color(if checked {
                                        theme.accent_text
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(if checked { "✓" } else { "·" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.0))
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .id(("zip-entry-name", index))
                                    .tooltip(text_tooltip(
                                        theme,
                                        match unselectable_reason {
                                            Some(reason) => SharedString::from(format!(
                                                "{display_name} ({reason})"
                                            )),
                                            None => name.clone(),
                                        },
                                    ))
                                    .child(name),
                            )
                            // LG-R15-004a: show the unselectable reason inline, not
                            // only in the (hover-only) tooltip above.
                            .when(unselectable_reason.is_some(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_size(metrics::TEXT_CAPTION)
                                        .text_color(theme.text_muted)
                                        .child(unselectable_reason_suffix(unselectable_reason)),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(metrics::TEXT_CAPTION)
                                    .text_color(theme.text_muted)
                                    .child(size),
                            )
                            .into_any_element(),
                    );
                }
                zip_row_elements
            }),
        )
        .flex_1()
        .min_h_0()
        .track_scroll(scroll);

        Some(
            div()
                .id("zip-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.bg.opacity(0.9))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.close_zip_preview(cx)),
                )
                .child(
                    div()
                        .id("zip-card")
                        .w(card_w)
                        .h(card_h)
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .bg(theme.surface_alt)
                        .border_1()
                        .border_color(theme.hairline)
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .border_b_1()
                                .border_color(theme.hairline)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(px(14.0))
                                                .line_clamp(1)
                                                .text_ellipsis()
                                                .id("zip-name")
                                                .tooltip(text_tooltip(theme, display_name.clone()))
                                                .child(display_name),
                                        )
                                        .child(
                                            div()
                                                .text_size(metrics::TEXT_CAPTION)
                                                .text_color(theme.text_muted)
                                                .child(format!(
                                                    "{entry_count} entries · remote ZIP preview"
                                                )),
                                        )
                                        .when(identity_unverified, |d| {
                                            d.child(
                                                div()
                                                    .text_size(metrics::TEXT_CAPTION)
                                                    .text_color(theme.warning)
                                                    .line_clamp(1)
                                                    .text_ellipsis()
                                                    .id("zip-identity-warning")
                                                    .tooltip(text_tooltip(
                                                        theme,
                                                        SharedString::new(
                                                            ZIP_IDENTITY_UNVERIFIED_WARNING,
                                                        ),
                                                    ))
                                                    .child(ZIP_IDENTITY_UNVERIFIED_WARNING),
                                            )
                                        }),
                                )
                                .child(
                                    focus_button(
                                        row_button(theme, "zip-close", "Close").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.close_zip_preview(cx);
                                            }),
                                        ),
                                        &zip_close_handle,
                                        zip_close_handle.is_focused(window),
                                        theme,
                                    )
                                    .flex_none(),
                                ),
                        )
                        .child(if entry_count == 0 {
                            div()
                                .flex_1()
                                .min_h_0()
                                .p_4()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(if loading {
                                    "Inspecting archive…"
                                } else if is_error {
                                    "Archive inspection failed."
                                } else {
                                    "No extractable entries."
                                })
                                .into_any_element()
                        } else {
                            zip_rows.into_any_element()
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .border_t_1()
                                .border_color(theme.hairline)
                                .child(focus_button(
                                    row_button(theme, "zip-select-all", "Select all").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.select_all_zip_entries(cx);
                                        }),
                                    ),
                                    &zip_all_handle,
                                    zip_all_handle.is_focused(window),
                                    theme,
                                ))
                                .child(focus_button(
                                    row_button(theme, "zip-select-none", "None").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.select_no_zip_entries(cx);
                                        }),
                                    ),
                                    &zip_none_handle,
                                    zip_none_handle.is_focused(window),
                                    theme,
                                ))
                                .child(div().flex_1())
                                .when_some(status_line, |d, line| {
                                    d.child(
                                        div()
                                            .max_w(px(260.0))
                                            .text_size(metrics::TEXT_CAPTION)
                                            .text_color(if is_error {
                                                theme.danger
                                            } else {
                                                theme.text_muted
                                            })
                                            .line_clamp(1)
                                            .text_ellipsis()
                                            .id("zip-status-line")
                                            .tooltip(text_tooltip(theme, line.clone()))
                                            .child(line),
                                    )
                                })
                                .child(focus_button(
                                    row_button(
                                        theme,
                                        "zip-extract",
                                        if extracting {
                                            "Extracting…".to_string()
                                        } else {
                                            format!("Extract {selected_count}")
                                        },
                                    )
                                    .when(!extracting, |el| {
                                        el.bg(theme.accent).text_color(theme.on_accent)
                                    })
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.extract_selected_zip_entries(cx);
                                        },
                                    )),
                                    &zip_extract_handle,
                                    zip_extract_handle.is_focused(window),
                                    theme,
                                )),
                        ),
                )
                .into_any_element(),
        )
    }
}
