//! Single-line text input: editing, selection, clipboard, undo, and IME
//! composition through GPUI's [`EntityInputHandler`].

use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId,
    InspectorElementId, IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, RenderOnce, Role, ShapedLine,
    SharedString, Style, Subscription, Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle,
    Window, actions, div, fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::UnicodeSegmentation as _;

use super::icon::{Icon, IconName};
use crate::theme::ActiveTheme as _;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        Left,
        Right,
        WordLeft,
        WordRight,
        Home,
        End,
        SelectLeft,
        SelectRight,
        SelectWordLeft,
        SelectWordRight,
        SelectHome,
        SelectEnd,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Submit,
    ]
);

const CONTEXT: Option<&str> = Some("TextInput");
/// Edits closer together than this undo as one.
const UNDO_GROUP: Duration = Duration::from_millis(500);
const BLINK: Duration = Duration::from_millis(530);
const CURSOR_WIDTH: Pixels = px(1.5);

/// The modifier for moving by word, which differs on macOS.
#[cfg(target_os = "macos")]
macro_rules! word {
    ($key:literal) => {
        concat!("alt-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! word {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, CONTEXT),
        KeyBinding::new("shift-backspace", Backspace, CONTEXT),
        KeyBinding::new("delete", Delete, CONTEXT),
        KeyBinding::new("left", Left, CONTEXT),
        KeyBinding::new("right", Right, CONTEXT),
        KeyBinding::new("home", Home, CONTEXT),
        KeyBinding::new("end", End, CONTEXT),
        KeyBinding::new("up", Home, CONTEXT),
        KeyBinding::new("down", End, CONTEXT),
        KeyBinding::new("shift-left", SelectLeft, CONTEXT),
        KeyBinding::new("shift-right", SelectRight, CONTEXT),
        KeyBinding::new("shift-home", SelectHome, CONTEXT),
        KeyBinding::new("shift-end", SelectEnd, CONTEXT),
        KeyBinding::new(shortcut!("a"), SelectAll, CONTEXT),
        KeyBinding::new(shortcut!("c"), Copy, CONTEXT),
        KeyBinding::new(shortcut!("x"), Cut, CONTEXT),
        KeyBinding::new(shortcut!("v"), Paste, CONTEXT),
        KeyBinding::new("ctrl-insert", Copy, CONTEXT),
        KeyBinding::new("shift-insert", Paste, CONTEXT),
        KeyBinding::new(shortcut!("z"), Undo, CONTEXT),
        KeyBinding::new(shortcut!("shift-z"), Redo, CONTEXT),
        KeyBinding::new("enter", Submit, CONTEXT),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-left", Home, CONTEXT),
            KeyBinding::new("cmd-right", End, CONTEXT),
            KeyBinding::new("cmd-shift-left", SelectHome, CONTEXT),
            KeyBinding::new("cmd-shift-right", SelectEnd, CONTEXT),
        ]);
    } else {
        cx.bind_keys([KeyBinding::new("ctrl-y", Redo, CONTEXT)]);
    }
    cx.bind_keys([
        KeyBinding::new(word!("left"), WordLeft, CONTEXT),
        KeyBinding::new(word!("right"), WordRight, CONTEXT),
        KeyBinding::new(word!("shift-left"), SelectWordLeft, CONTEXT),
        KeyBinding::new(word!("shift-right"), SelectWordRight, CONTEXT),
        KeyBinding::new(word!("backspace"), DeleteWordLeft, CONTEXT),
        KeyBinding::new(word!("delete"), DeleteWordRight, CONTEXT),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Change,
    /// Enter was pressed. The [`Submit`] action also bubbles on, which is how
    /// a dialog confirms from any of its inputs.
    Submit,
    Blur,
}

/// The text and the selection in it; everything that doesn't need a window.
#[derive(Clone, Default)]
struct Editor {
    text: String,
    selection: Range<usize>,
    /// The cursor is at the start of the selection rather than its end.
    reversed: bool,
    /// The part an IME is still composing.
    marked: Option<Range<usize>>,
}

impl Editor {
    fn new(text: String) -> Self {
        let end = text.len();
        Self {
            text,
            selection: end..end,
            ..Self::default()
        }
    }

    fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    fn move_to(&mut self, offset: usize) {
        self.selection = offset..offset;
        self.reversed = false;
    }

    /// Move the cursor to `offset`, keeping the other end of the selection.
    fn select_to(&mut self, offset: usize) {
        let anchor = if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        };
        self.reversed = offset < anchor;
        self.selection = offset.min(anchor)..offset.max(anchor);
    }

    fn prev_char(&self) -> usize {
        self.text[..self.cursor()]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(ix, _)| ix)
    }

    fn next_char(&self) -> usize {
        let cursor = self.cursor();
        self.text[cursor..]
            .graphemes(true)
            .next()
            .map_or(cursor, |g| cursor + g.len())
    }

    fn prev_word(&self) -> usize {
        self.text[..self.cursor()]
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(ix, _)| ix)
    }

    fn next_word(&self) -> usize {
        let cursor = self.cursor();
        self.text[cursor..]
            .unicode_word_indices()
            .next()
            .map_or(self.text.len(), |(ix, word)| cursor + ix + word.len())
    }

    /// Select the word (or run of spaces, or symbol) around `offset`.
    fn select_word(&mut self, offset: usize) {
        if let Some((start, word)) = self
            .text
            .split_word_bound_indices()
            .take_while(|(start, _)| *start <= offset)
            .last()
        {
            self.selection = start..start + word.len();
            self.reversed = false;
        }
    }

    /// Replace `range`, or else the text being composed, or else the
    /// selection. Returns the range the new text landed in.
    fn replace(&mut self, range: Option<Range<usize>>, new: &str) -> Range<usize> {
        let range = range
            .or(self.marked.take())
            .unwrap_or(self.selection.clone());
        self.marked = None;
        self.text.replace_range(range.clone(), new);
        let inserted = range.start..range.start + new.len();
        self.move_to(inserted.end);
        inserted
    }

    fn to_utf16(&self, offset: usize) -> usize {
        self.text[..offset].encode_utf16().count()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut units = 0;
        self.text
            .char_indices()
            .find(|(_, c)| {
                let here = units;
                units += c.len_utf16();
                here >= offset
            })
            .map_or(self.text.len(), |(ix, _)| ix)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }
}

pub struct TextInput {
    focus: FocusHandle,
    editor: Editor,
    /// Looked up on every paint, so it follows the language.
    placeholder: Box<dyn Fn() -> SharedString>,
    disabled: bool,
    undo: Vec<Editor>,
    redo: Vec<Editor>,
    last_edit: Option<Instant>,
    /// How far the text is scrolled left to keep the cursor in view.
    scroll: Pixels,
    /// The last painted line and where it was, for mouse hits and the IME.
    painted: Option<(ShapedLine, Bounds<Pixels>)>,
    selecting: bool,
    cursor_visible: bool,
    blink: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<InputEvent> for TextInput {}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextInput {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let _subscriptions = [
            cx.on_focus(&focus, window, |this, _, cx| this.restart_blink(cx)),
            cx.on_blur(&focus, window, |this, _, cx| {
                this.blink = None;
                this.selecting = false;
                cx.emit(InputEvent::Blur);
                cx.notify();
            }),
        ];
        Self {
            focus,
            editor: Editor::default(),
            placeholder: Box::new(SharedString::default),
            disabled: false,
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: None,
            scroll: px(0.0),
            painted: None,
            selecting: false,
            cursor_visible: true,
            blink: None,
            _subscriptions,
        }
    }

    pub fn placeholder<T: Into<SharedString>>(mut self, text: impl Fn() -> T + 'static) -> Self {
        self.placeholder = Box::new(move || text().into());
        self
    }

    pub fn with_value(mut self, text: impl Into<String>) -> Self {
        self.editor = Editor::new(single_line(&text.into()));
        self
    }

    pub fn value(&self) -> &str {
        &self.editor.text
    }

    /// Replace the text from code: no [`InputEvent::Change`], no undo step.
    pub fn set_value(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.editor = Editor::new(single_line(&text.into()));
        self.undo.clear();
        self.redo.clear();
        self.last_edit = None;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Show the cursor and start its blink over, as after any keystroke.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        self.blink = (!cx.reduce_motion()).then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(BLINK).await;
                    let step = this.update(cx, |this, cx| {
                        this.cursor_visible = !this.cursor_visible;
                        cx.notify();
                    });
                    if step.is_err() {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.editor.move_to(offset);
        self.selection_changed(window, cx);
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.editor.select_to(offset);
        self.selection_changed(window, cx);
    }

    fn selection_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Typing after moving the cursor is a new undo step.
        self.last_edit = None;
        window.notify_text_selection_changed(&self.focus);
        self.restart_blink(cx);
    }

    /// Every edit by the user goes through here.
    fn edit(
        &mut self,
        range: Option<Range<usize>>,
        new: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Range<usize> {
        let now = Instant::now();
        if self
            .last_edit
            .is_none_or(|at| now.duration_since(at) > UNDO_GROUP)
        {
            self.undo.push(Editor {
                marked: None,
                ..self.editor.clone()
            });
        }
        self.redo.clear();
        self.last_edit = Some(now);
        let inserted = self.editor.replace(range, new);
        self.text_changed(window, cx);
        inserted
    }

    fn text_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus);
        cx.emit(InputEvent::Change);
        self.restart_blink(cx);
    }

    /// Delete the selection, or up to `to` when nothing is selected.
    fn delete_to(&mut self, to: usize, window: &Window, cx: &mut Context<Self>) {
        if self.editor.selection.is_empty() {
            let cursor = self.editor.cursor();
            let range = to.min(cursor)..to.max(cursor);
            if !range.is_empty() {
                self.edit(Some(range), "", window, cx);
            }
        } else {
            self.edit(None, "", window, cx);
        }
    }

    fn step(&mut self, back: bool, window: &Window, cx: &mut Context<Self>) {
        // With a selection, an arrow only collapses it to that side.
        let selection = self.editor.selection.clone();
        let to = match (selection.is_empty(), back) {
            (true, true) => self.editor.prev_char(),
            (true, false) => self.editor.next_char(),
            (false, true) => selection.start,
            (false, false) => selection.end,
        };
        self.move_to(to, window, cx);
    }

    fn copy(&self, cx: &mut App) {
        let selected = &self.editor.text[self.editor.selection.clone()];
        if !selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected.to_string()));
        }
    }

    fn time_travel(&mut self, back: bool, window: &Window, cx: &mut Context<Self>) {
        let (from, to) = if back {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        if let Some(editor) = from.pop() {
            to.push(std::mem::replace(&mut self.editor, editor));
            self.last_edit = None;
            self.text_changed(window, cx);
        }
    }

    fn index_at(&self, position: Point<Pixels>) -> usize {
        match &self.painted {
            // Empty text paints the placeholder, which has other offsets.
            Some((line, bounds)) if !self.editor.text.is_empty() => line
                .closest_index_for_x(position.x - bounds.left() + self.scroll)
                .min(self.editor.text.len()),
            _ => 0,
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        self.focus(window, cx);
        let index = self.index_at(event.position);
        match event.click_count {
            2 => self.editor.select_word(index),
            3.. => self.editor.selection = 0..self.editor.text.len(),
            _ => {
                self.selecting = true;
                if event.modifiers.shift {
                    self.editor.select_to(index);
                } else {
                    self.editor.move_to(index);
                }
            }
        }
        self.selection_changed(window, cx);
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            self.select_to(self.index_at(event.position), window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selecting = false;
    }
}

/// Pasted or programmatic text on one line.
fn single_line(text: &str) -> String {
    text.trim_end_matches(['\r', '\n'])
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
}

impl EntityInputHandler for TextInput {
    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        !self.disabled
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.editor.range_from_utf16(&range);
        adjusted.replace(self.editor.range_to_utf16(&range));
        Some(self.editor.text[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.editor.range_to_utf16(&self.editor.selection),
            reversed: self.editor.reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.selection = self.editor.range_from_utf16(&range);
        self.editor.reversed = false;
        self.selection_changed(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.editor.to_utf16(self.editor.text.len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let marked = self.editor.marked.as_ref()?;
        Some(self.editor.range_to_utf16(marked))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.editor.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let range = range.map(|range| self.editor.range_from_utf16(&range));
        self.edit(range, &single_line(text), window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let range = range.map(|range| self.editor.range_from_utf16(&range));
        let inserted = self.edit(range, &single_line(text), window, cx);
        // The IME's selection counts from the start of the composed text.
        if let Some(selected) = selected {
            let start = self.editor.to_utf16(inserted.start);
            self.editor.selection = self
                .editor
                .range_from_utf16(&(start + selected.start..start + selected.end));
        }
        self.editor.marked = (!inserted.is_empty()).then_some(inserted);
    }

    /// Where the IME should put its candidate window.
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, _) = self.painted.as_ref()?;
        let range = self.editor.range_from_utf16(&range);
        let x = |ix| bounds.left() + line.x_for_index(ix) - self.scroll;
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.editor.to_utf16(self.index_at(position)))
    }
}

/// Lays out, scrolls and paints the text of a [`TextInput`].
struct TextLine(Entity<TextInput>);

struct LinePaint {
    line: ShapedLine,
    scroll: Pixels,
    selection: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
}

impl Element for TextLine {
    type RequestLayoutState = ();
    type PrepaintState = Option<LinePaint>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<LinePaint> {
        let theme = cx.theme();
        let (muted, caret, highlight) = (theme.muted_foreground, theme.primary, theme.selection);
        let input = self.0.read(cx);
        let editor = &input.editor;
        let style = window.text_style();

        let (text, color) = if editor.text.is_empty() {
            ((input.placeholder)(), muted.opacity(0.75))
        } else {
            (editor.text.clone().into(), style.color)
        };
        let run = |len, underline| TextRun {
            len,
            font: style.font(),
            color,
            background_color: None,
            underline,
            strikethrough: None,
        };
        let composing = UnderlineStyle {
            color: Some(color),
            thickness: px(1.0),
            wavy: false,
        };
        let marked = editor.marked.clone().unwrap_or(0..0);
        let runs: Vec<TextRun> = [
            run(marked.start, None),
            run(marked.len(), Some(composing)),
            run(text.len() - marked.end, None),
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text, font_size, &runs, None);

        // Scroll just enough to keep the cursor in view, and never past the
        // end. Without focus, show the start.
        let cursor_x = line.x_for_index(editor.cursor());
        let view = bounds.size.width - CURSOR_WIDTH;
        let end = line.x_for_index(editor.text.len());
        let scroll = if input.focus.is_focused(window) {
            input
                .scroll
                .min(cursor_x)
                .max(cursor_x - view)
                .min((end - view).max(px(0.0)))
        } else {
            px(0.0)
        };

        let left = bounds.left() - scroll;
        let selection = (!editor.selection.is_empty()).then(|| {
            fill(
                Bounds::from_corners(
                    point(
                        left + line.x_for_index(editor.selection.start),
                        bounds.top(),
                    ),
                    point(
                        left + line.x_for_index(editor.selection.end),
                        bounds.bottom(),
                    ),
                ),
                highlight,
            )
        });
        let show_cursor = input.focus.is_focused(window)
            && window.is_window_active()
            && input.cursor_visible
            && editor.selection.is_empty();
        let cursor = show_cursor.then(|| {
            fill(
                Bounds::new(
                    point(left + cursor_x, bounds.top() + px(1.0)),
                    size(CURSOR_WIDTH, bounds.size.height - px(2.0)),
                ),
                caret,
            )
        });
        Some(LinePaint {
            line,
            scroll,
            selection,
            cursor,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        paint: &mut Option<LinePaint>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(paint) = paint.take() else { return };
        let focus = self.0.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = paint.selection {
                window.paint_quad(selection);
            }
            let origin = bounds.origin - point(paint.scroll, px(0.0));
            let _ = paint.line.paint(
                origin,
                bounds.size.height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
            if let Some(cursor) = paint.cursor {
                window.paint_quad(cursor);
            }
        });
        self.0.update(cx, |input, _| {
            input.scroll = paint.scroll;
            input.painted = Some((paint.line, bounds));
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let el = div()
            .id("text")
            .role(Role::TextInput)
            .aria_label((self.placeholder)())
            .aria_value(self.editor.text.clone())
            .size_full()
            .flex()
            .items_center()
            .overflow_hidden();
        if self.disabled {
            return el.child(TextLine(cx.entity()));
        }
        el.key_context("TextInput")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(|this, _: &Backspace, window, cx| {
                this.delete_to(this.editor.prev_char(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Delete, window, cx| {
                this.delete_to(this.editor.next_char(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteWordLeft, window, cx| {
                this.delete_to(this.editor.prev_word(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &DeleteWordRight, window, cx| {
                this.delete_to(this.editor.next_word(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Left, window, cx| this.step(true, window, cx)))
            .on_action(cx.listener(|this, _: &Right, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|this, _: &WordLeft, window, cx| {
                this.move_to(this.editor.prev_word(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &WordRight, window, cx| {
                this.move_to(this.editor.next_word(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Home, window, cx| this.move_to(0, window, cx)))
            .on_action(cx.listener(|this, _: &End, window, cx| {
                this.move_to(this.editor.text.len(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| {
                this.select_to(this.editor.prev_char(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| {
                this.select_to(this.editor.next_char(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectWordLeft, window, cx| {
                this.select_to(this.editor.prev_word(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectWordRight, window, cx| {
                this.select_to(this.editor.next_word(), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectHome, window, cx| this.select_to(0, window, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectEnd, window, cx| {
                this.select_to(this.editor.text.len(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectAll, window, cx| {
                this.editor.move_to(0);
                this.select_to(this.editor.text.len(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Cut, window, cx| {
                this.copy(cx);
                this.delete_to(this.editor.cursor(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    this.last_edit = None;
                    this.edit(None, &single_line(&text), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.time_travel(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &Redo, window, cx| this.time_travel(false, window, cx)),
            )
            .on_action(cx.listener(|_, _: &Submit, _, cx| {
                cx.emit(InputEvent::Submit);
                cx.propagate();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(TextLine(cx.entity()))
    }
}

/// A [`TextInput`] in its frame, as wide as its parent.
#[derive(IntoElement)]
pub struct Input {
    state: Entity<TextInput>,
    icon: Option<IconName>,
    disabled: bool,
}

impl Input {
    pub fn new(state: &Entity<TextInput>) -> Self {
        Self {
            state: state.clone(),
            icon: None,
            disabled: false,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Input {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.state
            .update(cx, |state, _| state.disabled = self.disabled);
        let focused = self.state.read(cx).focus.is_focused(window);
        let theme = cx.theme();
        div()
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(px(36.0))
            .px(px(14.0))
            .rounded_full()
            .border_1()
            .border_color(if focused {
                theme.ring
            } else {
                gpui::transparent_black()
            })
            .bg(theme.input)
            .text_size(px(14.0))
            .line_height(px(20.0))
            .when(self.disabled, |el| el.opacity(0.5))
            .children(
                self.icon
                    .map(|icon| Icon::new(icon).color(theme.muted_foreground)),
            )
            .child(div().flex_1().min_w_0().h_full().child(self.state))
    }
}

#[cfg(test)]
mod tests {
    use super::{Editor, single_line};

    #[test]
    fn moves_by_grapheme_and_word() {
        let mut editor = Editor::new("añ 👩‍🚀 mod.dll".into());
        assert_eq!(editor.prev_word(), editor.text.find("mod").unwrap());
        editor.move_to(editor.text.find(" mod").unwrap());
        // The astronaut is several code points but one step.
        assert_eq!(editor.prev_char(), editor.text.find('👩').unwrap());
        editor.move_to(0);
        assert_eq!(editor.next_char(), 1);
        assert_eq!(editor.next_word(), "añ".len());
    }

    #[test]
    fn selecting_back_over_the_anchor_flips_the_cursor() {
        let mut editor = Editor::new("hello".into());
        editor.move_to(2);
        editor.select_to(4);
        assert_eq!((editor.selection.clone(), editor.cursor()), (2..4, 4));
        editor.select_to(1);
        assert_eq!((editor.selection.clone(), editor.cursor()), (1..2, 1));
    }

    #[test]
    fn replacing_prefers_composed_text_over_the_selection() {
        let mut editor = Editor::new("ab".into());
        let inserted = editor.replace(None, "に");
        editor.marked = Some(inserted);
        editor.replace(None, "日本");
        assert_eq!(editor.text, "ab日本");
        assert_eq!(editor.marked, None);
        assert_eq!(editor.cursor(), editor.text.len());
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let editor = Editor::new("a👍b".into());
        assert_eq!(editor.to_utf16(5), 3);
        assert_eq!(editor.offset_from_utf16(3), 5);
        assert_eq!(editor.offset_from_utf16(99), editor.text.len());
    }

    #[test]
    fn double_click_selects_the_word_under_the_pointer() {
        let mut editor = Editor::new("one two".into());
        editor.select_word(5);
        assert_eq!(&editor.text[editor.selection.clone()], "two");
        editor.select_word(7);
        assert_eq!(&editor.text[editor.selection], "two");
    }

    #[test]
    fn pasted_lines_are_joined() {
        assert_eq!(single_line("a\r\nb\nc\n"), "a b c");
    }
}
