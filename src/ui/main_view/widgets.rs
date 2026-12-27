use gpui::{Context, FocusHandle, SharedString, Window, div, prelude::*, px};

use crate::ui::theme::{ThemeTokens, metrics};
use crate::ui::{icon, is_activation_key};

use super::{MainView, RowContextMenu};

/// Focus handle for a context-menu item, built when the menu opened.
/// Returns `None` if the item was not built for this menu state; rendering
/// then skips focus tracking for that item instead of panicking (LG-004).
pub(super) fn ctx_handle<'a>(
    menu: &'a RowContextMenu,
    id: &'static str,
) -> Option<&'a FocusHandle> {
    menu.handles.get(id)
}

pub(super) fn ctx_focused(menu: &RowContextMenu, id: &'static str, window: &Window) -> bool {
    menu.handles.get(id).is_some_and(|h| h.is_focused(window))
}

/// One activation action shared by click and keyboard (Enter/Space).
pub(super) type ContextMenuActivate = dyn Fn(&mut MainView, &mut Window, &mut Context<MainView>);

#[allow(clippy::too_many_arguments)] // theme+label+color+focus+action; 12 call sites share this shape
pub(super) fn context_menu_item(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    text_color: gpui::Hsla,
    handle: Option<&FocusHandle>,
    focused: bool,
    cx: &Context<MainView>,
    on_activate: impl Fn(&mut MainView, &mut Window, &mut Context<MainView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let activate: std::rc::Rc<ContextMenuActivate> = std::rc::Rc::new(on_activate);
    let click_activate = activate.clone();
    div()
        .id(id)
        .w_full()
        .px_2()
        .py_1p5()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .text_xs()
        .text_color(text_color)
        .cursor_pointer()
        .when_some(handle, |el, h| el.track_focus(h).tab_stop(true))
        .when(focused, |el| el.border_color(theme.text_primary))
        .hover(move |s| s.bg(theme.surface_hover))
        .on_click(cx.listener(move |this, _, window, cx| {
            click_activate(this, window, cx);
        }))
        .on_key_down(
            cx.listener(move |this, ev: &gpui::KeyDownEvent, window, cx| {
                if is_activation_key(ev) {
                    activate(this, window, cx);
                }
            }),
        )
        .child(label.into())
}

/// Ghost button with a leading icon for the status bar; the transparent border carries the
/// keyboard focus ring.
pub(super) fn status_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1p5()
        .h(px(28.0))
        .px_2p5()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .text_size(metrics::TEXT_CAPTION)
        .text_color(theme.text_muted)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover).text_color(theme.text_primary))
        .active(|s| s.bg(theme.surface_hover))
        .child(icon(path, theme.text_muted))
        .child(label.into())
}

pub(super) fn row_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(28.0))
        .px_2()
        .rounded(metrics::RADIUS_MD)
        // Ghost style: no resting fill or edge; the transparent border carries the focus ring.
        .border_1()
        .border_color(gpui::transparent_black())
        .text_size(px(13.0))
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .active(|s| s.bg(theme.surface_hover))
        .child(label.into())
}

/// Icon-only variant of [`row_button`] for destructive/dismiss controls.
/// GPUI 0.2.2 has no accessible-name API, so this carries no screen-reader label; the
/// caller's hover tooltip is the only name (see RUNBOOK section 9).
pub(super) fn row_icon_button(
    theme: ThemeTokens,
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    color: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(28.0))
        .px_2()
        .rounded(metrics::RADIUS_MD)
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .hover(|s| s.bg(theme.surface_hover))
        .active(|s| s.bg(theme.surface_hover))
        .child(icon(path, color))
}

/// Adds a stable focus handle, a visible ring and Enter/Space activation to a row button.
pub(super) fn focus_button(
    el: gpui::Stateful<gpui::Div>,
    handle: &FocusHandle,
    focused: bool,
    theme: ThemeTokens,
    cx: &Context<MainView>,
    activate: impl Fn(&mut MainView, &mut Context<MainView>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    el.track_focus(handle)
        .tab_stop(true)
        .when(focused, |el| el.border_color(theme.text_primary))
        .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, _, cx| {
            if is_activation_key(ev) {
                activate(this, cx);
            }
        }))
}
