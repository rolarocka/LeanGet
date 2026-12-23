use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill,
    point, prelude::*, px, relative, size,
};

use crate::ui::theme::ThemeTokens;

actions!(
    leanget_input,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        Left,
        Right,
        WordLeft,
        WordRight,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectAll,
        Home,
        End,
        SelectHome,
        SelectEnd,
        Paste,
        Copy,
        Cut,
        Submit,
    ]
);

pub fn bind_text_input_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("LeanGetInput")),
        KeyBinding::new("delete", Delete, Some("LeanGetInput")),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, Some("LeanGetInput")),
        KeyBinding::new("ctrl-delete", DeleteWordRight, Some("LeanGetInput")),
        KeyBinding::new("left", Left, Some("LeanGetInput")),
        KeyBinding::new("right", Right, Some("LeanGetInput")),
        KeyBinding::new("ctrl-left", WordLeft, Some("LeanGetInput")),
        KeyBinding::new("ctrl-right", WordRight, Some("LeanGetInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("LeanGetInput")),
        KeyBinding::new("shift-right", SelectRight, Some("LeanGetInput")),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some("LeanGetInput")),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, Some("LeanGetInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("LeanGetInput")),
        KeyBinding::new("home", Home, Some("LeanGetInput")),
        KeyBinding::new("end", End, Some("LeanGetInput")),
        KeyBinding::new("shift-home", SelectHome, Some("LeanGetInput")),
        KeyBinding::new("shift-end", SelectEnd, Some("LeanGetInput")),
        KeyBinding::new("ctrl-v", Paste, Some("LeanGetInput")),
        KeyBinding::new("ctrl-c", Copy, Some("LeanGetInput")),
        KeyBinding::new("ctrl-x", Cut, Some("LeanGetInput")),
        KeyBinding::new("enter", Submit, Some("LeanGetInput")),
    ]);
}

type SubmitCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Horizontal scroll in pixels so the caret stays visible in a single-line field.
    scroll_x: Pixels,
    is_selecting: bool,
    theme: ThemeTokens,
    on_submit: Option<SubmitCallback>,
    /// LG-017: mask the password segment of `scheme://user:password@host` in the
    /// rendered line only (see `masked_url_display`); the stored text is unchanged.
    mask_url_password: bool,
}

impl TextInput {
    pub fn new(
        cx: &mut Context<Self>,
        placeholder: impl Into<SharedString>,
        theme: ThemeTokens,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            content: "".into(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
            theme,
            on_submit: None,
            mask_url_password: false,
        }
    }

    pub fn set_theme(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) {
        // Safe to call from a parent's render: an unchanged theme must not re-notify, otherwise the
        // window would redraw forever.
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        cx.notify();
    }

    pub fn on_submit(&mut self, callback: impl Fn(String, &mut Window, &mut App) + 'static) {
        self.on_submit = Some(Rc::new(callback));
    }

    /// LG-017: render the password part of a URL userinfo as `*`s (proxy credentials
    /// in Settings). Display-only: `text()` and submit keep returning the real value.
    pub fn set_mask_url_password(&mut self, cx: &mut Context<Self>) {
        if !self.mask_url_password {
            self.mask_url_password = true;
            cx.notify();
        }
    }

    fn masked_password_span(&self) -> Option<Range<usize>> {
        self.mask_url_password
            .then(|| url_password_span(&self.content))
            .flatten()
    }

    /// Copy/cut must not put a masked password on the clipboard (LG-017).
    fn selection_includes_masked_password(&self) -> bool {
        self.masked_password_span().is_some_and(|span| {
            self.selected_range.start < span.end && span.start < self.selected_range.end
        })
    }

    pub fn text(&self) -> &str {
        self.content.as_ref()
    }

    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text: SharedString = text.into();
        // LG-022: programmatic insertion obeys the same per-field cap as paste.
        let owned = single_line(&text);
        let s: SharedString = capped_paste(0, 0, &owned, MAX_PASTE_BYTES)
            .to_string()
            .into();
        let len = s.len();
        self.content = s;
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        self.scroll_x = px(0.);
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.content = "".into();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        self.scroll_x = px(0.);
        cx.notify();
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let base = if self.selected_range.is_empty() {
            self.cursor_offset()
        } else {
            self.selected_range.start
        };
        self.move_to(previous_word_boundary(&self.content, base), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        let base = if self.selected_range.is_empty() {
            self.cursor_offset()
        } else {
            self.selected_range.end
        };
        self.move_to(next_word_boundary(&self.content, base), cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(
            previous_word_boundary(&self.content, self.cursor_offset()),
            cx,
        );
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(next_word_boundary(&self.content, self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            self.select_to(
                previous_word_boundary(&self.content, self.cursor_offset()),
                cx,
            );
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            self.select_to(next_word_boundary(&self.content, self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = single_line(&text);
            // LG-022: cap the field at 64 KiB so a multi-MB clipboard paste cannot
            // stall the UI thread in the O(n) UTF-16/cluster/shape walks.
            let removed = self
                .selected_range
                .end
                .saturating_sub(self.selected_range.start);
            let text = capped_paste(self.content.len(), removed, &text, MAX_PASTE_BYTES);
            self.replace_text_in_range(None, text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.selection_includes_masked_password() {
            return;
        }
        if !self.selected_range.is_empty()
            && let Some(slice) = self.content.get(self.selected_range.clone())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(slice.to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        // LG-017: like copy, never route a masked password through the clipboard.
        if self.selection_includes_masked_password() {
            return;
        }
        if !self.selected_range.is_empty()
            && let Some(slice) = self.content.get(self.selected_range.clone())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(slice.to_string()));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        // Run the callback after this input update has been returned to the app: applying a hex
        // colour re-themes and re-writes the same input, which would otherwise re-enter its
        // entity update and abort. `Window::defer` runs at the end of the app effect cycle.
        if let Some(cb) = self.on_submit.clone() {
            let value = self.content.to_string();
            window.defer(cx, move |window, cx| cb(value, window, cx));
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        self.is_selecting = true;
        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let clamped = clamp_to_char_boundary(&self.content, offset);
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        line.closest_index_for_x(position.x - bounds.left() + self.scroll_x)
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let clamped = clamp_to_char_boundary(&self.content, offset);
        if self.selection_reversed {
            self.selected_range.start = clamped;
        } else {
            self.selected_range.end = clamped;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.marked_range = None;
        self.last_layout = None;
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        let range = normalized_utf16_range(range_utf16);
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        previous_cluster_boundary(&self.content, offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        next_cluster_boundary(&self.content, offset)
    }
}

/// Characters that attach to the preceding character instead of starting a new cluster:
/// common combining-mark blocks, variation selectors, ZWNJ/ZWJ, emoji skin-tone modifiers and tags.
fn is_cluster_extender(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0300..=0x036F      // combining diacritical marks
        | 0x0483..=0x0489    // Cyrillic combining marks
        | 0x0591..=0x05BD    // Hebrew points
        | 0x064B..=0x065F    // Arabic marks
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E // Thai marks
        | 0x1AB0..=0x1AFF    // combining diacritical marks extended
        | 0x1DC0..=0x1DFF    // combining diacritical marks supplement
        | 0x200C             // ZWNJ
        | 0x200D             // ZWJ
        | 0x20D0..=0x20FF    // combining marks for symbols (incl. keycap)
        | 0x3099..=0x309A    // kana voiced marks
        | 0xFE00..=0xFE0F    // variation selectors
        | 0xFE20..=0xFE2F    // combining half marks
        | 0x1F3FB..=0x1F3FF  // emoji modifiers
        | 0xE0020..=0xE007F  // tag characters
        | 0xE0100..=0xE01EF  // variation selectors supplement
    )
}

fn is_regional_indicator(c: char) -> bool {
    matches!(u32::from(c), 0x1F1E6..=0x1F1FF)
}

/// Byte offset just past the extended cluster that starts at byte `start` of `s`.
///
/// Approximation of Unicode grapheme clusters using only `std`: CRLF, base + combining marks,
/// ZWJ sequences (emoji families) and regional-indicator flag pairs. It does not implement the full
/// UAX #29 tables (Hangul jamo, Indic conjuncts).
fn cluster_end(s: &str, start: usize) -> usize {
    let mut chars = s[start..].char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return start;
    };
    let mut end = start + first.len_utf8();
    if first == '\r' {
        if let Some(&(i, '\n')) = chars.peek() {
            end = start + i + 1;
        }
        return end;
    }
    let mut regional_pair_open = is_regional_indicator(first);
    let mut after_zwj = false;
    while let Some(&(i, c)) = chars.peek() {
        let joins = if after_zwj {
            // A ZWJ glues the next character on, whatever it is (except line breaks).
            !matches!(c, '\r' | '\n')
        } else if is_cluster_extender(c) {
            true
        } else if regional_pair_open && is_regional_indicator(c) {
            regional_pair_open = false;
            true
        } else {
            false
        };
        if !joins {
            break;
        }
        after_zwj = c == '\u{200D}';
        end = start + i + c.len_utf8();
        chars.next();
    }
    end
}

/// Smallest cluster boundary strictly greater than `offset` (or `s.len()`).
fn next_cluster_boundary(s: &str, offset: usize) -> usize {
    let mut start = 0;
    while start < s.len() {
        let end = cluster_end(s, start);
        if end > offset {
            return end;
        }
        start = end;
    }
    s.len()
}

/// Largest cluster boundary strictly smaller than `offset` (or `0`).
fn previous_cluster_boundary(s: &str, offset: usize) -> usize {
    let mut start = 0;
    let mut previous = 0;
    while start < s.len() && start < offset {
        previous = start;
        start = cluster_end(s, start);
    }
    previous
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Largest word boundary strictly smaller than `offset` (or `0`), matching standard Windows
/// `Ctrl+Left` / `Ctrl+Backspace` navigation without slicing inside a UTF-8 code point.
fn previous_word_boundary(s: &str, offset: usize) -> usize {
    let end = clamp_to_char_boundary(s, offset);
    if end == 0 {
        return 0;
    }
    let mut iter = s[..end].char_indices().rev().peekable();
    while let Some(&(_, c)) = iter.peek() {
        if c.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }
    let Some((start, first)) = iter.next() else {
        return 0;
    };
    let word = is_word_char(first);
    let mut boundary = start;
    for (idx, c) in iter {
        if c.is_whitespace() || is_word_char(c) != word {
            break;
        }
        boundary = idx;
    }
    boundary
}

/// Smallest word boundary strictly greater than `offset` (or `s.len()`), matching standard Windows
/// `Ctrl+Right` / `Ctrl+Delete` navigation without slicing inside a UTF-8 code point.
fn next_word_boundary(s: &str, offset: usize) -> usize {
    let start = clamp_to_char_boundary(s, offset);
    if start >= s.len() {
        return s.len();
    }
    let mut iter = s[start..].char_indices().peekable();
    let Some(&(_, first)) = iter.peek() else {
        return s.len();
    };
    if !first.is_whitespace() {
        let word = is_word_char(first);
        iter.next();
        while let Some(&(_, c)) = iter.peek() {
            if c.is_whitespace() || is_word_char(c) != word {
                break;
            }
            iter.next();
        }
    }
    while let Some(&(_, c)) = iter.peek() {
        if c.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }
    iter.peek().map_or(s.len(), |&(rel, _)| start + rel)
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        self.content.get(range).map(str::to_string)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let start = clamp_to_char_boundary(&self.content, range.start);
        let end = clamp_to_char_boundary(&self.content, range.end.max(start));
        // LG-022: IME/programmatic inserts obey the same per-field cap as paste.
        let owned = single_line(new_text);
        let new_text = capped_paste(self.content.len(), end - start, &owned, MAX_PASTE_BYTES);

        let mut next = String::with_capacity(self.content.len() + new_text.len());
        next.push_str(&self.content[..start]);
        next.push_str(new_text);
        next.push_str(&self.content[end..]);

        self.content = next.into();
        let cursor = start + new_text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.last_layout = None;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let start = clamp_to_char_boundary(&self.content, range.start);
        let end = clamp_to_char_boundary(&self.content, range.end.max(start));
        // LG-022: IME composition inserts obey the same per-field cap as paste.
        let owned = single_line(new_text);
        let new_text = capped_paste(self.content.len(), end - start, &owned, MAX_PASTE_BYTES);

        let mut next = String::with_capacity(self.content.len() + new_text.len());
        next.push_str(&self.content[..start]);
        next.push_str(new_text);
        next.push_str(&self.content[end..]);

        self.content = next.into();
        if !new_text.is_empty() {
            self.marked_range = Some(start..start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| {
                let s = utf16_offset_to_utf8_in_str(new_text, r.start.min(r.end));
                let e = utf16_offset_to_utf8_in_str(new_text, r.start.max(r.end));
                let (s, e) = (s.min(e), s.max(e));
                (start + s).min(self.content.len())..(start + e).min(self.content.len())
            })
            .unwrap_or_else(|| {
                let cursor = start + new_text.len();
                cursor..cursor
            });
        self.selection_reversed = false;
        self.last_layout = None;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() - self.scroll_x + last_layout.x_for_index(range.start),
                bounds.top(),
            ),
            point(
                bounds.left() - self.scroll_x + last_layout.x_for_index(range.end),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;
        let utf8_index = last_layout.index_for_x(line_point.x + self.scroll_x)?;
        Some(self.offset_to_utf16(utf8_index))
    }
}

fn utf16_offset_to_utf8_in_str(s: &str, utf16_offset: usize) -> usize {
    let mut utf8_count = 0;
    let mut utf16_count = 0;
    for ch in s.chars() {
        if utf16_count >= utf16_offset {
            break;
        }
        utf16_count += ch.len_utf16();
        utf8_count += ch.len_utf8();
    }
    utf8_count
}

/// LG-017: byte range of the password in `scheme://user:password@host`, if any.
/// The authority runs to the first `/`, `?` or `#`; userinfo ends at the last `@`
/// in it (a literal `@` cannot appear in a host), and the password starts after
/// the first `:` in that userinfo — so a host port (`proxy:8080`, `[::1]:8080`)
/// is never mistaken for a password. A valid scheme prefix is required, so a
/// plain `user:pass@host` string without `://` is left alone.
fn url_password_span(text: &str) -> Option<Range<usize>> {
    let scheme_end = text.find("://")?;
    let scheme = &text[..scheme_end];
    let mut scheme_chars = scheme.chars();
    if !scheme_chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let authority_start = scheme_end + 3;
    let authority_end = text[authority_start..]
        .find(['/', '?', '#'])
        .map(|rel| authority_start + rel)
        .unwrap_or(text.len());
    let authority = &text[authority_start..authority_end];
    let at = authority.rfind('@')?;
    let colon = authority[..at].find(':')?;
    let span = authority_start + colon + 1..authority_start + at;
    (!span.is_empty()).then_some(span)
}

/// LG-017: `text` with its URL password replaced by `*`s, one per password *byte*.
/// Keeping the byte length identical is load-bearing: every cursor, selection,
/// mouse-position and marked-range index in this widget is a byte offset into the
/// real content, and the shaped line indexes the display text — with equal lengths
/// all of those mappings stay 1:1 and no caller needs to know masking happened.
/// Non-ASCII passwords simply render a few extra `*`s (one per UTF-8 byte).
fn masked_url_display(text: &str) -> SharedString {
    let Some(span) = url_password_span(text) else {
        return text.to_owned().into();
    };
    let mut bytes = text.as_bytes().to_vec();
    bytes[span].fill(b'*');
    // The span starts after an ASCII `:` and ends before an ASCII `@`, so the
    // untouched prefix/suffix keep their char boundaries and the result is valid
    // UTF-8; fall back to all-`*` rather than the plaintext if that ever breaks.
    match String::from_utf8(bytes) {
        Ok(masked) => masked.into(),
        Err(_) => "*".repeat(text.len()).into(),
    }
}

/// Per-field content cap enforced on paste (LG-022): every TextInput here holds a URL,
/// search term, hex colour or short setting, so 64 KiB is far above any legitimate value.
const MAX_PASTE_BYTES: usize = 64 * 1024;

/// The part of `text` that fits the paste cap given the current field length and the
/// selection about to be replaced, truncated down to a char boundary.
fn capped_paste(field_len: usize, selected_len: usize, text: &str, cap: usize) -> &str {
    let kept = field_len.saturating_sub(selected_len);
    let room = cap.saturating_sub(kept);
    let end = clamp_to_char_boundary(text, room);
    &text[..end]
}

/// Collapses every line break and tab to a space so a single-line input never accepts them.
fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect()
}

/// Snaps `offset` down to the nearest UTF-8 character boundary of `text` (clamped to its length).
fn clamp_to_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Order-insensitive UTF-16 range: platforms may hand over `end..start` for a backwards selection.
fn normalized_utf16_range(range: &Range<usize>) -> Range<usize> {
    range.start.min(range.end)..range.start.max(range.end)
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let theme = input.theme;
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), theme.text_muted)
        } else if input.mask_url_password {
            // LG-017: same byte length as `content`, so the marked-range runs,
            // cursor and selection indices below stay valid for the shaped line.
            (masked_url_display(&content), theme.text_primary)
        } else {
            (content, theme.text_primary)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs = if let Some(marked_range) = input.marked_range.as_ref()
            && marked_range.end <= display_text.len()
        {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end.saturating_sub(marked_range.start),
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len().saturating_sub(marked_range.end),
                    ..run
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = line.x_for_index(cursor);
        // Keep the caret visible: scroll only as far as needed, with a 2 px right margin, and
        // never past the end of the shaped line.
        let visible_width = bounds.size.width;
        let mut scroll_x = input.scroll_x;
        if cursor_pos - scroll_x > visible_width - px(2.) {
            scroll_x = cursor_pos - visible_width + px(2.);
        } else if cursor_pos < scroll_x {
            scroll_x = cursor_pos;
        }
        let max_scroll = (line.width - visible_width + px(2.)).max(px(0.));
        let scroll_x = scroll_x.max(px(0.)).min(max_scroll);

        let (selection, cursor_quad) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() - scroll_x + cursor_pos, bounds.top()),
                        size(px(1.5), bounds.bottom() - bounds.top()),
                    ),
                    theme.accent,
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left() - scroll_x + line.x_for_index(selected_range.start),
                            bounds.top(),
                        ),
                        point(
                            bounds.left() - scroll_x + line.x_for_index(selected_range.end),
                            bounds.bottom(),
                        ),
                    ),
                    theme.selection_bg,
                )),
                None,
            )
        };

        PrepaintState {
            line: Some(line),
            cursor: cursor_quad,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let Some(line) = prepaint.line.take() else {
            return;
        };
        let scroll_x = prepaint.scroll_x;
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            let _ = line.paint(
                point(bounds.origin.x - scroll_x, bounds.origin.y),
                window.line_height(),
                window,
                cx,
            );
            if focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });

        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let border = if focused {
            self.theme.accent
        } else {
            self.theme.control_border
        };

        div()
            .flex()
            .items_center()
            .w_full()
            .h(px(32.0))
            .px_2p5()
            .rounded_sm()
            .bg(self.theme.surface)
            .border_1()
            .border_color(border)
            .text_sm()
            .line_height(px(20.0))
            .key_context("LeanGetInput")
            .track_focus(&self.focus_handle)
            .tab_stop(true)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::submit))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .child(TextElement { input: cx.entity() }),
            )
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_to_utf8_respects_multibyte_boundaries() {
        let s = "Übung €";
        // 'Ü' = 1 UTF-16, 2 UTF-8; '€' = 1 UTF-16, 3 UTF-8
        assert_eq!(utf16_offset_to_utf8_in_str(s, 0), 0);
        assert_eq!(utf16_offset_to_utf8_in_str(s, 1), 2);
        assert_eq!(utf16_offset_to_utf8_in_str(s, 7), s.len());
        assert!(s.is_char_boundary(utf16_offset_to_utf8_in_str(s, 6)));
    }

    /// Splits `s` into clusters by walking `next_cluster_boundary` from 0.
    fn clusters(s: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < s.len() {
            let next = next_cluster_boundary(s, at);
            assert!(next > at, "boundary must advance");
            out.push(&s[at..next]);
            at = next;
        }
        out
    }

    #[test]
    fn cursor_moves_over_whole_clusters_not_code_points() {
        // Literals use escapes so the expected clusters are visible and encoding-independent.
        assert_eq!(clusters("ab"), vec!["a", "b"]);
        // 'e' + COMBINING ACUTE stays one cluster.
        assert_eq!(clusters("e\u{301}x"), vec!["e\u{301}", "x"]);
        // Family emoji: man ZWJ woman ZWJ girl is one cluster.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        assert_eq!(clusters(&format!("a{family}b")), vec!["a", family, "b"]);
        // Emoji + skin tone modifier; heart + VS16.
        assert_eq!(clusters("\u{1F44D}\u{1F3FD}"), vec!["\u{1F44D}\u{1F3FD}"]);
        assert_eq!(clusters("\u{2764}\u{FE0F}!"), vec!["\u{2764}\u{FE0F}", "!"]);
        // Two flags = two clusters of two regional indicators each (not one, not four).
        assert_eq!(
            clusters("\u{1F1FA}\u{1F1F8}\u{1F1E9}\u{1F1EA}"),
            vec!["\u{1F1FA}\u{1F1F8}", "\u{1F1E9}\u{1F1EA}"]
        );
        // CRLF is a single cluster; a lone CR is not glued to the next char.
        assert_eq!(clusters("a\r\nb"), vec!["a", "\r\n", "b"]);
        assert_eq!(clusters("\rb"), vec!["\r", "b"]);
        // Combining mark at the very start has nothing to attach to but must not loop or panic.
        assert_eq!(clusters("\u{301}a"), vec!["\u{301}", "a"]);
    }

    #[test]
    fn backspace_boundary_removes_whole_cluster() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let s = format!("x{family}");
        assert_eq!(previous_cluster_boundary(&s, s.len()), 1);
        assert_eq!(previous_cluster_boundary(&s, 1), 0);
        assert_eq!(previous_cluster_boundary(&s, 0), 0);
        let accent = "ae\u{301}";
        assert_eq!(previous_cluster_boundary(accent, accent.len()), 1);
        // An offset in the middle of a cluster snaps to that cluster's start / end.
        assert_eq!(previous_cluster_boundary(accent, 2), 1);
        assert_eq!(next_cluster_boundary(accent, 1), accent.len());
        // Plain ASCII behaves exactly like the old per-char logic.
        assert_eq!(next_cluster_boundary("abc", 0), 1);
        assert_eq!(next_cluster_boundary("abc", 3), 3);
        assert_eq!(previous_cluster_boundary("abc", 3), 2);
    }

    #[test]
    fn single_line_replaces_line_breaks_and_tabs() {
        assert_eq!(single_line("a\r\nb\tc"), "a  b c");
        assert_eq!(single_line("no breaks"), "no breaks");
        assert_eq!(single_line("\r\n\t"), "   ");
        // Non-ASCII characters are preserved unchanged.
        assert_eq!(single_line("Grüße\n€"), "Grüße €");
    }

    #[test]
    fn capped_paste_truncates_to_cap_on_char_boundary() {
        // Under the cap: unchanged.
        assert_eq!(capped_paste(0, 0, "abc", 64), "abc");
        // Existing content consumes the budget.
        assert_eq!(capped_paste(60, 0, "abcdefgh", 64), "abcd");
        // The replaced selection frees its bytes again.
        assert_eq!(capped_paste(60, 10, "abcdefgh", 64), "abcdefgh");
        // Truncation snaps down to a char boundary ('Ü' is 2 bytes; cap 3 keeps one).
        assert_eq!(capped_paste(0, 0, "ÜÜÜ", 3), "Ü");
        // A field already at the cap accepts nothing more.
        assert_eq!(capped_paste(64, 0, "abc", 64), "");
    }

    #[test]
    fn clamp_to_char_boundary_snaps_inside_multibyte_chars() {
        let s = "Übung €";
        // 'Ü' occupies bytes 0..2, so offset 1 is not a boundary.
        assert_eq!(clamp_to_char_boundary(s, 1), 0);
        assert_eq!(clamp_to_char_boundary(s, 2), 2);
        // Past the end clamps to the length; a valid boundary is returned unchanged.
        assert_eq!(clamp_to_char_boundary(s, 999), s.len());
        assert_eq!(clamp_to_char_boundary(s, s.len()), s.len());
        assert_eq!(clamp_to_char_boundary("", 5), 0);
    }

    #[test]
    fn inverted_utf16_ranges_are_normalized() {
        // A backwards selection arrives as an inverted range; use a struct literal so clippy's
        // `reversed_empty_ranges` lint does not treat the test input as a typo.
        let inverted = std::ops::Range { start: 5, end: 2 };
        assert_eq!(normalized_utf16_range(&inverted), 2..5);
        assert_eq!(normalized_utf16_range(&(2..5)), 2..5);
        assert_eq!(normalized_utf16_range(&(3..3)), 3..3);
        assert_eq!(normalized_utf16_range(&(0..4)), 0..4);
    }

    #[test]
    fn word_boundaries_handle_spaces_punctuation_and_multibyte_utf8() {
        assert_eq!(previous_word_boundary("", 0), 0);
        assert_eq!(next_word_boundary("", 0), 0);
        assert_eq!(previous_word_boundary("   ", 3), 0);
        assert_eq!(next_word_boundary("   ", 0), 3);

        let spaced = "foo  bar baz";
        assert_eq!(next_word_boundary(spaced, 0), 5);
        assert_eq!(next_word_boundary(spaced, 3), 5);
        assert_eq!(next_word_boundary(spaced, 5), 9);
        assert_eq!(next_word_boundary(spaced, 9), spaced.len());
        assert_eq!(previous_word_boundary(spaced, spaced.len()), 9);
        assert_eq!(previous_word_boundary(spaced, 9), 5);
        assert_eq!(previous_word_boundary(spaced, 5), 0);
        assert_eq!(previous_word_boundary(spaced, 0), 0);

        let url = "https://a.b";
        assert_eq!(next_word_boundary(url, 0), 5);
        assert_eq!(next_word_boundary(url, 5), 8);
        assert_eq!(previous_word_boundary(url, url.len()), 10);
        assert_eq!(previous_word_boundary(url, 8), 5);

        // Multibyte UTF-8 ('Ü' = 2 bytes, '€' = 3 bytes) and mid-char offsets never panic.
        let unicode = "Übung €100";
        assert_eq!(next_word_boundary(unicode, 1), 7);
        assert_eq!(next_word_boundary(unicode, 7), 10);
        assert_eq!(next_word_boundary(unicode, 10), unicode.len());
        assert_eq!(previous_word_boundary(unicode, unicode.len()), 10);
        assert_eq!(previous_word_boundary(unicode, 10), 7);
        // Offset 8 is inside '€' (bytes 7..10), so clamping floors to 7 before walking back to 0.
        assert_eq!(previous_word_boundary(unicode, 8), 0);
        assert_eq!(previous_word_boundary(unicode, 7), 0);
        assert_eq!(next_word_boundary(unicode, 999), unicode.len());
        assert_eq!(previous_word_boundary(unicode, 999), 10);
    }

    #[test]
    fn masked_url_display_hides_only_the_password_segment() {
        // LG-017: scheme, user, host, port and path stay visible; the password
        // becomes one `*` per byte so every byte index keeps its meaning.
        let url = "http://alice:s3cret@proxy.local:8080/path?x=1";
        let masked = masked_url_display(url);
        assert_eq!(masked, "http://alice:******@proxy.local:8080/path?x=1");
        assert_eq!(masked.len(), url.len());
        assert!(!masked.contains("s3cret"));

        // Encoded `@`/`:` inside the password stay masked (span runs to the last `@`).
        assert_eq!(
            masked_url_display("http://u:p%40ss@h:81"),
            "http://u:******@h:81"
        );
        assert_eq!(masked_url_display("http://u:p@ss@h"), "http://u:****@h");

        // Non-ASCII password: one `*` per UTF-8 byte ('ä' = 2 bytes), length preserved.
        let unicode = "http://u:päss@h";
        let masked_unicode = masked_url_display(unicode);
        assert_eq!(masked_unicode, "http://u:*****@h");
        assert_eq!(masked_unicode.len(), unicode.len());
        assert!(masked_unicode.is_char_boundary(0));
    }

    #[test]
    fn masked_url_display_leaves_passwordless_values_unchanged() {
        // LG-017: no userinfo password -> nothing to mask (a port colon is not a
        // password, and without `scheme://` there is no authority to parse).
        for unchanged in [
            "http://proxy.local:8080",
            "http://[::1]:8080/path",
            "http://alice@proxy.local:8080",
            "http://alice:@proxy.local",
            "alice:s3cret@proxy.local",
            "Proxy URL (optional)",
            "",
        ] {
            assert_eq!(masked_url_display(unchanged), unchanged);
            assert_eq!(url_password_span(unchanged), None);
        }
        assert_eq!(
            url_password_span("http://alice:s3cret@proxy.local:8080"),
            Some(13..19)
        );
    }
}
