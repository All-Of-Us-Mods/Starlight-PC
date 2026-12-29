use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Axis, ClickEvent, ElementId, IntoElement, KeyBinding, MouseButton, Pixels, RenderOnce,
    Role, ScrollHandle, SharedString, Window, actions, anchored, deferred, div, point, prelude::*,
    px,
};

use super::icon::{Icon, IconName};
use super::scroll::Scrollbar;
use crate::theme::ActiveTheme as _;

actions!(select, [Previous, Next, Pick, Dismiss]);

/// Only active while a menu is open.
const CONTEXT: Option<&str> = Some("SelectMenu");

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", Previous, CONTEXT),
        KeyBinding::new("down", Next, CONTEXT),
        KeyBinding::new("enter", Pick, CONTEXT),
        KeyBinding::new("space", Pick, CONTEXT),
        KeyBinding::new("escape", Dismiss, CONTEXT),
        KeyBinding::new("tab", Dismiss, CONTEXT),
    ]);
}

type ChangeHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// A button that opens a menu to pick one of `options`.
#[derive(IntoElement)]
pub struct Select {
    id: ElementId,
    label: SharedString,
    options: Vec<SharedString>,
    selected: Option<usize>,
    /// Shown instead of the selected option's text.
    text: Option<SharedString>,
    width: Pixels,
    disabled: bool,
    on_change: ChangeHandler,
}

impl Select {
    /// `label` names the control to screen readers.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        options: Vec<SharedString>,
        selected: Option<usize>,
        on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            options,
            selected,
            text: None,
            width: px(210.0),
            disabled: false,
            on_change: Rc::new(on_change),
        }
    }

    pub fn text(mut self, text: impl Into<SharedString>) -> Self {
        self.text = Some(text.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Select {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The option the keyboard is on while the menu is open.
        let open = window.use_keyed_state(self.id.clone(), cx, |_, _| None::<usize>);
        let scroll = window
            .use_keyed_state(
                ElementId::NamedChild(Arc::new(self.id.clone()), "scroll".into()),
                cx,
                |_, _| ScrollHandle::new(),
            )
            .read(cx)
            .clone();
        let cursor = (*open.read(cx)).filter(|_| !self.disabled);
        let count = self.options.len();
        let close = {
            let open = open.clone();
            move |cx: &mut App| {
                open.update(cx, |open, cx| {
                    *open = None;
                    cx.notify();
                })
            }
        };
        let step = |delta: usize| {
            let (open, scroll) = (open.clone(), scroll.clone());
            move |cx: &mut App| {
                open.update(cx, |open, cx| {
                    *open = open.map(|ix| (ix + delta) % count.max(1));
                    if let Some(ix) = *open {
                        scroll.scroll_to_item(ix);
                    }
                    cx.notify();
                })
            }
        };
        let (previous, next) = (step(count.saturating_sub(1)), step(1));

        let theme = cx.theme();
        let (ring, hover) = (theme.ring, theme.secondary);
        let text = self
            .text
            .or_else(|| self.options.get(self.selected?).cloned())
            .unwrap_or_default();

        let menu = cursor.map(|cursor| {
            let viewport = window.viewport_size();
            let rows = self.options.iter().enumerate().map(|(ix, option)| {
                let (open, close, pick) = (open.clone(), close.clone(), self.on_change.clone());
                div()
                    .id(ix)
                    .role(Role::ListBoxOption)
                    .aria_label(option.clone())
                    .aria_selected(self.selected == Some(ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(11.0))
                    .cursor_pointer()
                    .when(ix == cursor, |el| el.bg(hover))
                    .child(option.clone())
                    .children(
                        (self.selected == Some(ix))
                            .then(|| Icon::new(IconName::Check).size(14.0).color(theme.primary)),
                    )
                    .on_mouse_move(move |_, _, cx| {
                        if *open.read(cx) != Some(ix) {
                            open.update(cx, |open, cx| {
                                *open = Some(ix);
                                cx.notify();
                            });
                        }
                    })
                    .on_click(move |_: &ClickEvent, window, cx| {
                        close(cx);
                        pick(ix, window, cx);
                    })
            });
            let panel = div()
                .mt_1()
                .min_w(self.width)
                .p_1()
                .rounded(px(16.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .occlude()
                .child(
                    div()
                        .relative()
                        .child(
                            div()
                                .id("options")
                                .flex()
                                .flex_col()
                                .max_h(px(280.0))
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .children(rows),
                        )
                        .child(Scrollbar::new(
                            "options-bar".into(),
                            scroll.clone(),
                            Axis::Vertical,
                        )),
                );
            let dismiss = close.clone();
            // Everything outside the menu only closes it, so a click there
            // can't also press what's underneath (such as this very button).
            let backdrop = div()
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, _, cx| dismiss(cx));
            [
                deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
                    .with_priority(1),
                deferred(anchored().snap_to_window_with_margin(px(8.0)).child(panel))
                    .with_priority(2),
            ]
        });

        let is_open = cursor.is_some();
        let start = self.selected.unwrap_or(0);
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .flex_col()
            .when(is_open, |el| {
                let (dismiss, close, pick) = (close.clone(), close.clone(), self.on_change);
                el.key_context("SelectMenu")
                    .on_action(move |_: &Previous, _, cx| previous(cx))
                    .on_action(move |_: &Next, _, cx| next(cx))
                    .on_action(move |_: &Dismiss, _, cx| dismiss(cx))
                    .on_action(move |_: &Pick, window, cx| {
                        close(cx);
                        if let Some(ix) = cursor {
                            pick(ix, window, cx);
                        }
                    })
            })
            .child(
                div()
                    .id("trigger")
                    .role(Role::ComboBox)
                    .aria_label(self.label)
                    .aria_value(text.clone())
                    .aria_expanded(is_open)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .w(self.width)
                    .h(px(36.0))
                    .px_3()
                    .rounded_full()
                    .border_1()
                    .border_color(if is_open {
                        ring
                    } else {
                        gpui::transparent_black()
                    })
                    .bg(theme.input)
                    .child(div().min_w_0().truncate().child(text))
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(14.0)
                            .color(theme.muted_foreground),
                    )
                    .map(|el| {
                        if self.disabled {
                            return el.opacity(0.5);
                        }
                        el.tab_index(0)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .focus_visible(move |s| s.border_color(ring))
                            .on_click(move |_: &ClickEvent, _, cx| {
                                open.update(cx, |open, cx| {
                                    *open = Some(start);
                                    scroll.scroll_to_item(start);
                                    cx.notify();
                                })
                            })
                    }),
            )
            // Its own box, so the menu opens below the trigger.
            .child(div().children(menu.into_iter().flatten()))
    }
}
