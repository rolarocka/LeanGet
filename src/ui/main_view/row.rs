use std::collections::HashMap;
use std::sync::Arc;

use gpui::{Context, FocusHandle, SharedString, Window, div, prelude::*, px};

use crate::core::model::{DownloadItem, DownloadStatus};
use crate::ui::shell;
use crate::ui::theme::ThemeTokens;
use crate::ui::{text_tooltip, tnum};

use super::helpers::{
    HashVerifyState, RowIdCache, RowStatusCache, ToggleAction, row_controls, row_focus_handle,
    row_status_text, toggle_action,
};
use super::widgets::{focus_button, row_button, row_icon_button};
use super::{MainView, RowContextMenu, RowView};

impl MainView {
    pub(super) fn render_download_row(
        &mut self,
        // Snapshot rows are already `Arc`-shared (LG-005), so the caller threads the
        // row `Arc` in and the completed-row click closures below clone the `Arc`
        // (refcount only) instead of cloning the target `PathBuf` per render.
        item: &Arc<DownloadItem>,
        view: RowView<'_>,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let shared = Arc::clone(&self.shared);
        let RowView {
            shown_speed_bps,
            show_segments,
            hash_state,
            delete_armed,
            now_unix,
        } = view;
        let id = item.id;
        let is_completed = item.status.is_terminal();
        let is_running = item.status.is_active();
        let is_queued = matches!(item.status, DownloadStatus::Queued);
        // Post-processing cannot be relinked or deleted, but its toggle explicitly cancels
        // the remaining hash/extract steps (LG-001/LG-005).
        let is_finalizing = matches!(item.status, DownloadStatus::Finalizing);
        let show_copy_hash = matches!(hash_state, Some(HashVerifyState::Computed(_)));

        // WHY: Only create the per-row focus handles for buttons this row actually shows; the
        // list repaints at 20 Hz and eagerly formatting all ten IDs dominated the frame. P-15:
        // the IDs, tooltip filename and handles are cached per row, so the steady repaint only
        // looks the entry up by DownloadId instead of formatting/looking up those IDs. P-21:
        // status text is cached by its inputs too; the SHA chip label when shown still formats
        // per visible row.
        let controls = row_controls(&item.status, item.had_cookies, show_copy_hash);
        // Copy the schedule summary into locals before mutably borrowing `row_caches`.
        let schedule_waiting = self.snapshot.schedule_waiting;
        let schedule_start_hour = self.snapshot.schedule_start_hour;
        let cache = self
            .row_caches
            .entry(id)
            .or_insert_with(|| RowIdCache::new(id, &item.filename));
        if cache.filename.as_str() != item.filename.as_str() {
            cache.filename = SharedString::new(item.filename.as_str());
        }
        let open_handle = controls
            .open
            .then(|| row_focus_handle(&mut cache.open_handle, cx));
        let sha_handle = controls
            .sha
            .then(|| row_focus_handle(&mut cache.sha_handle, cx));
        let copy_handle = controls
            .copy
            .then(|| row_focus_handle(&mut cache.copy_handle, cx));
        let reveal_handle = controls
            .reveal
            .then(|| row_focus_handle(&mut cache.reveal_handle, cx));
        let next_handle = controls
            .next
            .then(|| row_focus_handle(&mut cache.next_handle, cx));
        let now_handle = controls
            .start_now
            .then(|| row_focus_handle(&mut cache.now_handle, cx));
        let reauth_handle = controls
            .reauth
            .then(|| row_focus_handle(&mut cache.reauth_handle, cx));
        let url_handle = controls
            .update_url
            .then(|| row_focus_handle(&mut cache.url_handle, cx));
        let toggle_handle = controls
            .toggle
            .then(|| row_focus_handle(&mut cache.toggle_handle, cx));
        let delete_handle = controls
            .delete
            .then(|| row_focus_handle(&mut cache.delete_handle, cx));
        // Clone the cached IDs out before the rest of the render uses `self` again; SharedString
        // clones are refcount bumps and allocate nothing.
        let row_id = cache.row_id.clone();
        let row_filename_id = cache.row_filename_id.clone();
        let row_status_id = cache.row_status_id.clone();
        let open_id = cache.open_id.clone();
        let sha_id = cache.sha_id.clone();
        let copy_id = cache.copy_id.clone();
        let reveal_id = cache.reveal_id.clone();
        let next_id = cache.next_id.clone();
        let now_id = cache.now_id.clone();
        let reauth_id = cache.reauth_id.clone();
        let url_id = cache.url_id.clone();
        let toggle_id = cache.toggle_id.clone();
        let delete_id = cache.delete_id.clone();
        // P-21: reuse the cached status text when its inputs are unchanged; only a cache miss
        // builds the string (and clones error strings into the captured key).
        let status_matches = cache.status_key.as_ref().is_some_and(|key| {
            key.matches(
                item,
                shown_speed_bps,
                schedule_waiting,
                schedule_start_hour,
                now_unix,
            )
        });
        if !status_matches {
            cache.status_text = SharedString::from(row_status_text(
                item,
                shown_speed_bps,
                schedule_waiting,
                schedule_start_hour,
                now_unix,
            ));
            cache.status_key = Some(RowStatusCache::capture(
                item,
                shown_speed_bps,
                schedule_waiting,
                schedule_start_hour,
                now_unix,
            ));
        }
        let status_text = cache.status_text.clone();
        let filename = cache.filename.clone();
        let progress = item.progress_fraction().unwrap_or(0.0);
        let pct_width = (progress * 100.0).clamp(0.0, 100.0);
        // LG-R15-009: warn inline when the final target exceeds 260 UTF-16
        // units while Windows long paths are off. `long_paths_enabled` is
        // process-cached (OnceLock in the helper), so this never re-reads
        // the registry per row per frame. Display only — no outcome change.
        let show_long_path_warning = crate::io::long_path::overlong_row_warning(
            &item.target_path,
            crate::io::long_path::long_paths_enabled(),
        );

        // The accent only depends on the status (and a present extract error), never on text.
        let accent_color = match &item.status {
            DownloadStatus::Queued => theme.text_muted,
            DownloadStatus::Probing => theme.accent,
            DownloadStatus::Downloading => theme.accent,
            DownloadStatus::Paused => theme.warning,
            DownloadStatus::Finalizing => theme.accent,
            DownloadStatus::Completed => {
                if item.extract_error.is_some() {
                    theme.warning
                } else {
                    theme.success
                }
            }
            DownloadStatus::Failed { .. } => theme.danger,
        };

        let progress_bar = if is_completed {
            // The status line already says "Completed"; a full green bar is just noise.
            div().w_full().h(px(4.0)).into_any_element()
        } else if show_segments && item.segment_progress.len() > 1 {
            div()
                .flex()
                .w_full()
                .h(px(4.0))
                .gap(px(2.0))
                .children(item.segment_progress.iter().map(|frac| {
                    let seg_pct = (frac * 100.0).clamp(0.0, 100.0);
                    div()
                        .flex_1()
                        .h_full()
                        .rounded_sm()
                        .bg(theme.progress_track)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(seg_pct / 100.0))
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
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(pct_width / 100.0))
                        .bg(accent_color),
                )
                .into_any_element()
        };

        let compact = self.density == crate::config::Density::Compact;
        // A hairline list on the window surface instead of a card per row: same-tone rows are
        // separated by a line and lit on hover. `uniform_list` needs every row to be equally
        // tall, so a completed row keeps its (invisible) 4 px progress slot.
        div()
            .id(row_id)
            .flex()
            .flex_col()
            .gap(px(if compact { 2.0 } else { 3.0 }))
            .px_3()
            .py(px(if compact { 4.0 } else { 8.0 }))
            .border_b_1()
            .border_color(theme.hairline)
            .hover(|s| s.bg(theme.surface))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    // Build every item's focus handle up front (render only
                    // borrows the menu, so it cannot create them there) and
                    // focus the first item: Tab/Enter then operate the menu
                    // like the row buttons, Escape restores (AR-043).
                    let mut handles: HashMap<&'static str, FocusHandle> = HashMap::new();
                    for key in [
                        "ctx-open",
                        "ctx-reveal",
                        "ctx-copy-hash",
                        "ctx-sha",
                        "ctx-toggle",
                        "ctx-start-now",
                        "ctx-update-url",
                        "ctx-cancel-post",
                        "ctx-reveal-part",
                        "ctx-inspect-zip",
                        "ctx-copy-url",
                        "ctx-remove",
                    ] {
                        handles.insert(key, this.control_handle(key, cx));
                    }
                    let first = this
                        .snapshot
                        .items
                        .iter()
                        .find(|i| i.id == id)
                        .map(|i| {
                            if matches!(i.status, DownloadStatus::Completed) {
                                "ctx-open"
                            } else if matches!(i.status, DownloadStatus::Finalizing) {
                                "ctx-cancel-post"
                            } else {
                                "ctx-toggle"
                            }
                        })
                        .unwrap_or("ctx-toggle");
                    if let Some(handle) = handles.get(first).cloned() {
                        this.pending_focus_restore = Some(handle);
                    }
                    this.last_context_menu_id = Some(id);
                    this.context_menu = Some(RowContextMenu {
                        id,
                        position: ev.position,
                        handles,
                    });
                    this.show_speed_menu = false;
                    cx.notify();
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
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text_primary)
                            .line_clamp(1).text_ellipsis()
                            .id(row_filename_id).tooltip(text_tooltip(theme, filename.clone()))
                            .child(filename),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(is_completed, |el| {
                                let (Some(open_handle), Some(sha_handle), Some(reveal_handle)) = (
                                    open_handle.as_ref(),
                                    sha_handle.as_ref(),
                                    reveal_handle.as_ref(),
                                ) else {
                                    return el;
                                };
                                // P-17: compute the SHA chip label/color only when a completed
                                // row actually renders the chip; active/queued rows no longer
                                // allocate a label string per repaint.
                                // Static arms are `new_static` (no allocation per repaint);
                                // only the dynamic `Computed` arm formats a fresh label.
                                let (sha_label, sha_color) = match hash_state {
                                    Some(HashVerifyState::Computing) => {
                                        (SharedString::new_static("Hashing…"), theme.text_muted)
                                    }
                                    Some(HashVerifyState::Verified) => {
                                        (SharedString::new_static("✓ Verified"), theme.success)
                                    }
                                    Some(HashVerifyState::Mismatch) => {
                                        (SharedString::new_static("✗ Mismatch"), theme.danger)
                                    }
                                    Some(HashVerifyState::Computed(h)) => {
                                        let short: String = h.chars().take(8).collect();
                                        (
                                            SharedString::from(format!("SHA: {short}…")),
                                            theme.accent_text,
                                        )
                                    }
                                    Some(HashVerifyState::Error) => {
                                        (SharedString::new_static("Hash Err"), theme.danger)
                                    }
                                    None => match (item.sha256_error.as_deref(), item.sha256_verified)
                                    {
                                        // The check was requested but could not run (deleted/locked
                                        // file, worker failure): show the failure instead of the
                                        // neutral "SHA256" chip (P3-6).
                                        (Some(_), _) => {
                                            (SharedString::new_static("Hash failed"), theme.danger)
                                        }
                                        (None, Some(true)) => {
                                            (SharedString::new_static("✓ Verified"), theme.success)
                                        }
                                        (None, Some(false)) => {
                                            (SharedString::new_static("✗ Mismatch"), theme.danger)
                                        }
                                        (None, None) => {
                                            (SharedString::new_static("SHA256"), theme.text_primary)
                                        }
                                    },
                                };
                                let open_row = Arc::clone(item);
                                let open_row_key = Arc::clone(item);
                                let reveal_row = Arc::clone(item);
                                let reveal_row_key = Arc::clone(item);
                                let hash_row = Arc::clone(item);
                                let hash_row_key = Arc::clone(item);
                                el.child(focus_button(
                                    row_button(
                                        theme,
                                        open_id.clone(),
                                        "Open",
                                    )
                                    .text_color(theme.accent_text)
                                    .on_click(move |_, _, _| {
                                        shell::open_file(open_row.target_path.clone());
                                    }),
                                    open_handle,
                                    open_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| {
                                        shell::open_file(open_row_key.target_path.clone());
                                    },
                                ))
                                .child(focus_button(
                                    row_button(
                                        theme,
                                        sha_id.clone(),
                                        sha_label,
                                    )
                                    .text_color(sha_color)
                                    .when_some(item.sha256_error.clone(), |el, error| {
                                        el.tooltip(text_tooltip(theme, error))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.verify_sha256(id, hash_row.target_path.clone(), cx);
                                    })),
                                    sha_handle,
                                    sha_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |this, cx| {
                                        this.verify_sha256(id, hash_row_key.target_path.clone(), cx)
                                    },
                                ))
                                .when(show_copy_hash, |el| {
                                    let Some(copy_handle) = copy_handle.as_ref() else {
                                        return el;
                                    };
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            copy_id.clone(),
                                            "Copy hash",
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_hash(id, cx);
                                        })),
                                        copy_handle,
                                        copy_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |this, cx| this.copy_hash(id, cx),
                                    ))
                                })
                                .child(focus_button(
                                    row_button(
                                        theme,
                                        reveal_id.clone(),
                                        "Reveal",
                                    )
                                    .on_click(move |_, _, _| {
                                        shell::reveal(reveal_row.target_path.clone());
                                    }),
                                    reveal_handle,
                                    reveal_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| {
                                        shell::reveal(reveal_row_key.target_path.clone());
                                    },
                                ))
                            })
                            .when(!is_completed && !is_finalizing, |el| {
                                let Some(toggle_handle) = toggle_handle.as_ref() else {
                                    return el;
                                };
                                let shared_start = Arc::clone(&shared);
                                let shared_pause = Arc::clone(&shared);
                                let shared_pause_key = Arc::clone(&shared);
                                el.when(is_queued, |el| {
                                    let (Some(next_handle), Some(now_handle)) =
                                        (next_handle.as_ref(), now_handle.as_ref())
                                    else {
                                        return el;
                                    };
                                    let shared_next = Arc::clone(&shared_start);
                                    let shared_next_key = Arc::clone(&shared_start);
                                    let shared_now = Arc::clone(&shared_start);
                                    let shared_now_key = Arc::clone(&shared_start);
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            next_id.clone(),
                                            "Next",
                                        )
                                        .on_click(move |_, _, _| {
                                            shared_next.engine.download_next(id);
                                        }),
                                        next_handle,
                                        next_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |_, _| {
                                            shared_next_key.engine.download_next(id);
                                        },
                                    ))
                                    .child(focus_button(
                                        row_button(
                                            theme,
                                            now_id.clone(),
                                            "Start now",
                                        )
                                        .text_color(theme.accent_text)
                                        .on_click(move |_, _, _| {
                                            shared_now.engine.start_now(id);
                                        }),
                                        now_handle,
                                        now_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |_, _| {
                                            shared_now_key.engine.start_now(id);
                                        },
                                    ))
                                })
                                .when(controls.reauth, |el| {
                                    let Some(reauth_handle) = reauth_handle.as_ref() else {
                                        return el;
                                    };
                                    // P-16: only auth-failed rows need the reauth URL; the
                                    // common render path no longer clones referrer/url per row.
                                    let browser_url = item
                                        .referrer
                                        .clone()
                                        .unwrap_or_else(|| item.url.clone());
                                    let browser_url_key = browser_url.clone();
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            reauth_id.clone(),
                                            "Re-auth",
                                        )
                                        .text_color(theme.warning)
                                        .on_click(move |_, _, _| {
                                            shell::open_url(
                                                browser_url.clone(),
                                            );
                                        }),
                                        reauth_handle,
                                        reauth_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |_, _| {
                                            shell::open_url(
                                                browser_url_key.clone(),
                                            );
                                        },
                                    ))
                                })
                                .when(!is_running && !is_queued, |el| {
                                    let Some(url_handle) = url_handle.as_ref() else {
                                        return el;
                                    };
                                    el.child(focus_button(
                                        row_button(
                                            theme,
                                            url_id.clone(),
                                            "Update URL",
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_row_url(id, cx);
                                        })),
                                        url_handle,
                                        url_handle.is_focused(window),
                                        theme,
                                        cx,
                                        move |this, cx| this.update_row_url(id, cx),
                                    ))
                                })
                                .child(focus_button(
                                    {
                                        let toggle = toggle_action(is_running, is_queued);
                                        let label = match toggle {
                                            ToggleAction::Pause => "Pause",
                                            ToggleAction::Resume => "Resume",
                                        };
                                        row_button(
                                            theme,
                                            toggle_id.clone(),
                                            label,
                                        )
                                        .on_click(move |_, _, _| match toggle {
                                            ToggleAction::Pause => shared_pause.engine.pause(id),
                                            ToggleAction::Resume => shared_pause.engine.resume(id),
                                        })
                                    },
                                    toggle_handle,
                                    toggle_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| match toggle_action(is_running, is_queued) {
                                        ToggleAction::Pause => shared_pause_key.engine.pause(id),
                                        ToggleAction::Resume => shared_pause_key.engine.resume(id),
                                    },
                                ))
                            })
                            .when(is_finalizing, |el| {
                                let Some(toggle_handle) = toggle_handle.as_ref() else {
                                    return el;
                                };
                                let shared_cancel = Arc::clone(&shared);
                                let shared_cancel_key = Arc::clone(&shared);
                                el.child(focus_button(
                                    row_button(
                                        theme,
                                        toggle_id.clone(),
                                        "Cancel",
                                    )
                                    .tooltip(text_tooltip(
                                        theme,
                                        "Cancel SHA-256 check / extraction, keep the file",
                                    ))
                                    .on_click(move |_, _, _| {
                                        shared_cancel.engine.cancel_post_processing(id)
                                    }),
                                    toggle_handle,
                                    toggle_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |_, _| {
                                        shared_cancel_key.engine.cancel_post_processing(id)
                                    },
                                ))
                            })
                            .when(!is_finalizing, |el| {
                                let Some(delete_handle) = delete_handle.as_ref() else {
                                    return el;
                                };
                                el.child(focus_button(
                                    {
                                        if delete_armed {
                                            row_button(theme, delete_id.clone(), "Confirm delete")
                                                .text_color(theme.danger)
                                                .border_color(theme.danger)
                                        } else {
                                            row_icon_button(
                                                theme,
                                                delete_id.clone(),
                                                "icons/close.svg",
                                                theme.text_muted,
                                            )
                                        }
                                        .on_click(cx.listener(
                                            move |this, event: &gpui::ClickEvent, _, cx| {
                                                let shift = event.modifiers().shift;
                                                this.on_delete_click(id, is_completed, shift, cx);
                                            },
                                        ))
                                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                            // Leaving the armed button disarms it.
                                            if !*hovered && this.armed_delete.is_some_and(|(armed_id, _)| armed_id == id) {
                                                this.armed_delete = None;
                                                cx.notify();
                                            }
                                        }))
                                        .tooltip(text_tooltip(
                                            theme,
                                            if delete_armed {
                                                "Click again to confirm"
                                            } else if is_completed {
                                                "Remove from list (Shift+click also deletes the file)"
                                            } else {
                                                "Cancel and remove this download"
                                            },
                                        ))
                                    },
                                    delete_handle,
                                    delete_handle.is_focused(window),
                                    theme,
                                    cx,
                                    move |this, cx| this.on_delete_click(id, is_completed, false, cx),
                                ))
                            }),
                    ),
            )
            .child(progress_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(tnum(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.0))
                            .text_color(if matches!(item.status, DownloadStatus::Failed { .. }) {
                                theme.danger
                            } else {
                                theme.text_muted
                            })
                            .line_clamp(1).text_ellipsis()
                            .id(row_status_id).tooltip(text_tooltip(theme, status_text.clone()))
                            .child(status_text),
                    ))
                    // LG-R15-009 warning chip in the status line (inline, so
                    // the row keeps its uniform-list height).
                    .when(show_long_path_warning, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .px_2()
                                .rounded_sm()
                                .bg(theme.surface_alt)
                                .border_1()
                                .border_color(theme.warning)
                                .text_size(px(12.0))
                                .text_color(theme.warning)
                                .child("Path >260 chars \u{2014} long paths off"),
                        )
                    }),
            )
    }
}
