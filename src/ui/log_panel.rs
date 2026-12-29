//! Log viewer: colored lines with level chips and a text filter.
//!
//! The host view creates one `Entity<LogPanel>`, pushes content via
//! [`LogPanel::set_content`] whenever the on-disk log changes, and renders the
//! panel by adding the entity as a child element.

use std::ops::Range;

use gpui::{
    App, Axis, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, FontWeight, Hsla,
    KeyBinding, ListHorizontalSizingBehavior, Render, SharedString, UniformListScrollHandle,
    Window, actions, div, prelude::*, px, uniform_list,
};
use rust_i18n::t;

use super::button::Button;
use super::controls::{card, chip};
use super::icon::IconName;
use super::input::{Input, InputEvent, TextInput};
use super::scroll::Scrollbar;
use crate::theme::{ActiveTheme as _, Theme, mix};

actions!(log_panel, [CopyLines, SelectAllLines]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(shortcut!("c"), CopyLines, Some("Log")),
        KeyBinding::new(shortcut!("a"), SelectAllLines, Some("Log")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogLevel {
    Error,
    Warning,
    Message,
    Info,
    Debug,
    Other,
}

impl LogLevel {
    const ALL: [Self; 6] = [
        Self::Error,
        Self::Warning,
        Self::Message,
        Self::Info,
        Self::Debug,
        Self::Other,
    ];

    fn detect(line: &str) -> Self {
        // BepInEx log format: `[<Level>  : <Source>] message`.
        let s = line.trim_start();
        if s.starts_with("[Error") || s.starts_with("[Fatal") {
            Self::Error
        } else if s.starts_with("[Warning") {
            Self::Warning
        } else if s.starts_with("[Info") {
            Self::Info
        } else if s.starts_with("[Message") {
            Self::Message
        } else if s.starts_with("[Debug") {
            Self::Debug
        } else {
            Self::Other
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Error => t!("log.level.error"),
            Self::Warning => t!("log.level.warning"),
            Self::Info => t!("log.level.info"),
            Self::Message => t!("log.level.message"),
            Self::Debug => t!("log.level.debug"),
            Self::Other => t!("log.level.other"),
        }
        .into()
    }

    fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Error => theme.danger,
            Self::Warning => theme.warning,
            Self::Message => theme.info,
            Self::Info => theme.success,
            Self::Debug | Self::Other => theme.muted_foreground,
        }
    }
}

struct Line {
    text: SharedString,
    level: LogLevel,
}

/// Cap retained lines so the filter pass stays cheap on huge logs.
const MAX_LINES: usize = 2000;

pub struct LogPanel {
    filter_input: Entity<TextInput>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Levels switched off, by [`LogLevel::ALL`] position.
    hidden: [bool; LogLevel::ALL.len()],
    content: String,
    total: usize,
    /// The lines of `content` that pass the filters, recomputed in
    /// [`Self::refilter`] whenever either changes, never in `render`.
    lines: Vec<Line>,
    /// First and last picked line, in the order they were clicked.
    selected: Option<(usize, usize)>,
}

impl LogPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter_input = cx.new(|cx| TextInput::new(window, cx).placeholder(|| t!("log.filter")));
        cx.subscribe(&filter_input, |this, _, event: &InputEvent, cx| {
            if *event == InputEvent::Change {
                this.refilter(cx);
            }
        })
        .detach();
        Self {
            filter_input,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            hidden: Default::default(),
            content: String::new(),
            total: 0,
            lines: Vec::new(),
            selected: None,
        }
    }

    pub fn set_content(&mut self, content: String, cx: &mut Context<Self>) {
        if self.content != content {
            self.content = content;
            self.refilter(cx);
        }
    }

    pub fn has_content(&self) -> bool {
        !self.content.is_empty()
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_input.read(cx).value().trim().to_lowercase();
        self.total = self.content.lines().count();
        self.lines = self
            .content
            .lines()
            .skip(self.total.saturating_sub(MAX_LINES))
            .map(|line| (line, LogLevel::detect(line)))
            .filter(|(line, level)| {
                !self.hidden[*level as usize]
                    && (query.is_empty() || line.to_lowercase().contains(&query))
            })
            .map(|(line, level)| Line {
                text: line.to_string().into(),
                level,
            })
            .collect();
        self.selected = None;
        cx.notify();
    }

    fn selection(&self) -> Option<Range<usize>> {
        let (a, b) = self.selected?;
        Some(a.min(b)..a.max(b) + 1)
    }

    fn copy(&self, range: Range<usize>, cx: &mut App) {
        let lines: Vec<&str> = self.lines[range].iter().map(|l| l.text.as_ref()).collect();
        cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
    }

    fn render_lines(
        &self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<impl IntoElement + use<>> {
        let theme = cx.theme().clone();
        let selection = self.selection().unwrap_or(0..0);
        range
            .map(|ix| {
                let line = &self.lines[ix];
                let color = line.level.color(&theme);
                // The `[Level: Source]` prefix in full color, the rest softer.
                let prefix = match line.level {
                    LogLevel::Other => 0,
                    _ => line.text.find(']').map_or(0, |end| end + 1),
                };
                let (prefix, message) = line.text.split_at(prefix);
                div()
                    .id(ix)
                    .flex()
                    .w_full()
                    .h(px(20.0))
                    .px_3()
                    .whitespace_nowrap()
                    .when(selection.contains(&ix), |el| el.bg(theme.selection))
                    .child(
                        div()
                            .flex_none()
                            .text_color(color)
                            .child(prefix.to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(match line.level {
                                LogLevel::Error | LogLevel::Warning => {
                                    mix(color, theme.foreground, 0.5)
                                }
                                LogLevel::Debug | LogLevel::Other => theme.muted_foreground,
                                _ => theme.foreground,
                            })
                            .child(message.to_string()),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.selected = match this.selected {
                            Some((anchor, _)) if event.modifiers().shift => Some((anchor, ix)),
                            Some((a, b)) if (a, b) == (ix, ix) => None,
                            _ => Some((ix, ix)),
                        };
                        cx.notify();
                    }))
            })
            .collect()
    }
}

impl Render for LogPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let chips: Vec<_> = LogLevel::ALL
            .into_iter()
            .enumerate()
            .map(|(ix, level)| {
                chip(
                    ("log-level", ix),
                    level.label(),
                    !self.hidden[ix],
                    cx,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.hidden[ix] = !this.hidden[ix];
                        this.refilter(cx);
                    }),
                )
            })
            .collect();
        let bars = self.scroll.0.borrow().base_handle.clone();

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("log.latest").to_string()),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        t!("log.lines", kept = self.lines.len(), total = self.total).to_string(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(220.0))
                            .child(Input::new(&self.filter_input).icon(IconName::Search)),
                    )
                    .children(chips)
                    .child(
                        Button::new("copy-log")
                            .ghost()
                            .icon(IconName::Copy)
                            .tooltip(t!("log.copy"))
                            .on_click(
                                cx.listener(|this, _, _, cx| this.copy(0..this.lines.len(), cx)),
                            ),
                    ),
            )
            .child(
                card(&theme)
                    .key_context("Log")
                    .track_focus(&self.focus)
                    .relative()
                    .h(px(340.0))
                    .py_2()
                    .font_family(theme.mono_font.clone())
                    .text_size(px(12.5))
                    .line_height(px(20.0))
                    .on_action(cx.listener(|this, _: &CopyLines, _, cx| {
                        if let Some(range) = this.selection() {
                            this.copy(range, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &SelectAllLines, _, cx| {
                        this.selected = this.lines.len().checked_sub(1).map(|last| (0, last));
                        cx.notify();
                    }))
                    .child(
                        uniform_list(
                            "log-lines",
                            self.lines.len(),
                            cx.processor(|this, range, _, cx| this.render_lines(range, cx)),
                        )
                        .size_full()
                        .with_horizontal_sizing_behavior(
                            ListHorizontalSizingBehavior::Unconstrained,
                        )
                        .with_width_from_item(
                            (0..self.lines.len()).max_by_key(|&ix| self.lines[ix].text.len()),
                        )
                        .track_scroll(&self.scroll),
                    )
                    .child(Scrollbar::new("log-y".into(), bars.clone(), Axis::Vertical))
                    .child(Scrollbar::new("log-x".into(), bars, Axis::Horizontal)),
            )
    }
}
