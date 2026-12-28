//! Small stateless controls. Each takes its current value and reports the new
//! one; the view owns the state.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Hsla,
    IntoElement, ParentElement, RenderOnce, Role, SharedString, Stateful, StyleRefinement, Toggled,
    Window, div, ease_in_out, prelude::*, px, relative,
};

use super::button::Button;
use super::icon::{Icon, IconName};
use crate::theme::{ActiveTheme as _, Theme, mix};

/// The part every toggle-like control shares: focusable, clickable, announced.
fn toggle(id: impl Into<ElementId>, role: Role, on: bool, disabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(role)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .when(disabled, |el| el.opacity(0.5))
        .when(!disabled, |el| el.tab_index(0).cursor_pointer())
}

pub fn switch(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    disabled: bool,
    cx: &App,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let ring = theme.ring;
    toggle(id, Role::Switch, on, disabled)
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .w(px(40.0))
        .h(px(24.0))
        .p(px(3.0))
        .rounded_full()
        .border_1()
        .border_color(gpui::transparent_black())
        .bg(if on {
            theme.primary
        } else {
            mix(theme.background, theme.foreground, 0.18)
        })
        .when(on, |el| el.justify_end())
        .focus_visible(move |s| s.border_color(ring))
        .child(div().size(px(16.0)).rounded_full().bg(if on {
            theme.primary_foreground
        } else {
            mix(theme.muted_foreground, theme.foreground, 0.5)
        }))
        .when(!disabled, |el| {
            el.on_click(move |_: &ClickEvent, window, cx| on_change(!on, window, cx))
        })
}

pub fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    disabled: bool,
    cx: &App,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let ring = theme.ring;
    let label = label.into();
    toggle(id, Role::CheckBox, on, disabled)
        .aria_label(label.clone())
        .flex()
        .items_center()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(move |s| s.border_color(ring))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(18.0))
                .rounded(px(5.0))
                .border_1()
                .map(|el| {
                    if on {
                        el.bg(theme.primary).border_color(theme.primary).child(
                            Icon::new(IconName::Check)
                                .size(13.0)
                                .color(theme.primary_foreground),
                        )
                    } else {
                        el.bg(theme.input)
                            .border_color(mix(theme.border, theme.foreground, 0.2))
                    }
                }),
        )
        .child(label)
        .when(!disabled, |el| {
            el.on_click(move |_: &ClickEvent, window, cx| on_change(!on, window, cx))
        })
}

/// A pill that is either on or off: filters, and picking one of a few options.
pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let (ring, hover) = (theme.ring, theme.hover);
    let label = label.into();
    toggle(id, Role::Button, on, false)
        .aria_label(label.clone())
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.0))
        .px_3()
        .rounded_full()
        .border_1()
        .text_size(px(13.0))
        .map(|el| {
            if on {
                el.bg(mix(theme.background, theme.primary, 0.15))
                    .border_color(theme.primary.opacity(0.6))
            } else {
                el.bg(theme.card)
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
            }
        })
        .hover(move |s| if on { s } else { s.bg(hover) })
        .focus_visible(move |s| s.border_color(ring))
        .child(label)
        .on_click(on_click)
}

/// Joined tabs, exactly one of them selected.
pub fn segmented(
    id: &'static str,
    labels: impl IntoIterator<Item = SharedString>,
    selected: usize,
    cx: &App,
    on_change: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    let (ring, fg) = (theme.ring, theme.foreground);
    div()
        .id(id)
        .role(Role::TabList)
        .flex()
        .flex_none()
        .p(px(3.0))
        .gap(px(2.0))
        .rounded_full()
        .bg(theme.input)
        .children(labels.into_iter().enumerate().map(|(ix, label)| {
            let on_change = on_change.clone();
            div()
                .id(ix)
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(ix == selected)
                .tab_index(0)
                .cursor_pointer()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .h(px(30.0))
                .px(px(14.0))
                .rounded_full()
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .map(|el| {
                    if ix == selected {
                        el.bg(theme.secondary_hover)
                    } else {
                        el.text_color(theme.muted_foreground)
                    }
                })
                .hover(move |s| s.text_color(fg))
                .focus_visible(move |s| s.border_color(ring))
                .child(label)
                .on_click(move |_: &ClickEvent, window, cx| on_change(ix, window, cx))
        }))
}

/// One choice of a radio group, drawn as a full-width row with a radio mark.
/// Add the choice's content as children.
pub fn radio_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
    on_select: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = cx.theme();
    let (ring, hover) = (theme.ring, theme.hover);
    toggle(id, Role::RadioButton, selected, false)
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .px_3()
        .py(px(10.0))
        .rounded(px(14.0))
        .border_1()
        .map(|el| {
            if selected {
                el.bg(theme.primary.opacity(0.08))
                    .border_color(theme.primary.opacity(0.6))
            } else {
                el.border_color(theme.border)
            }
        })
        .hover(move |s| if selected { s } else { s.bg(hover) })
        .focus_visible(move |s| s.border_color(ring))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(16.0))
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    theme.primary
                } else {
                    theme.muted_foreground
                })
                .when(selected, |el| {
                    el.child(div().size(px(8.0)).rounded_full().bg(theme.primary))
                }),
        )
        .on_click(on_select)
}

/// A progress bar for `percent` (0–100), or a sliding one while it's unknown.
pub fn progress(id: &'static str, percent: Option<f32>, theme: &Theme) -> impl IntoElement {
    let bar = div()
        .absolute()
        .top_0()
        .h_full()
        .rounded_full()
        .bg(theme.primary);
    div()
        .id(id)
        .role(Role::ProgressIndicator)
        .when_some(percent, |el, percent| el.aria_numeric_value(percent as f64))
        .relative()
        .w_full()
        .h(px(6.0))
        .rounded_full()
        .overflow_hidden()
        .bg(mix(theme.background, theme.foreground, 0.12))
        .child(match percent {
            Some(percent) => bar
                .left_0()
                .w(relative(percent.clamp(0.0, 100.0) / 100.0))
                .into_any_element(),
            None => bar
                .w(relative(0.3))
                .with_animation(
                    "slide",
                    Animation::new(Duration::from_millis(1400)).repeat(),
                    |bar, delta| bar.left(relative(delta * 1.3 - 0.3)),
                )
                .into_any_element(),
        })
}

/// A pulsing placeholder; size and round it like the content it stands in for.
pub fn skeleton(theme: &Theme) -> Div {
    div().flex_none().rounded_md().bg(theme.hover)
}

/// Wraps a group of [`skeleton`]s so they pulse together.
pub fn pulsing(content: Div) -> impl IntoElement {
    content.with_animation(
        "pulse",
        Animation::new(Duration::from_millis(1600))
            .repeat()
            .with_easing(ease_in_out),
        |el, delta| el.opacity(1.0 - 0.45 * (1.0 - (delta * 2.0 - 1.0).abs())),
    )
}

/// A small status label tinted with `color`.
pub fn tag(text: impl Into<SharedString>, color: Hsla, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(20.0))
        .px_2()
        .rounded_full()
        .bg(color.opacity(0.14))
        .text_color(mix(color, theme.foreground, 0.25))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

#[derive(Clone, Copy, PartialEq)]
pub enum Severity {
    Info,
    Success,
    Warning,
    Error,
}

impl Severity {
    pub fn icon(self) -> IconName {
        match self {
            Self::Info => IconName::Info,
            Self::Success => IconName::CircleCheck,
            Self::Warning => IconName::TriangleAlert,
            Self::Error => IconName::CircleX,
        }
    }

    pub fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Info => theme.info,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Error => theme.danger,
        }
    }
}

/// An inline message. Children go after the text, on the right.
#[derive(IntoElement)]
pub struct Alert {
    severity: Severity,
    title: Option<SharedString>,
    message: SharedString,
    on_close: Option<Button>,
    children: Vec<AnyElement>,
}

impl Alert {
    pub fn new(severity: Severity, message: impl Into<SharedString>) -> Self {
        Self {
            severity,
            title: None,
            message: message.into(),
            on_close: None,
            children: Vec::new(),
        }
    }

    pub fn error(message: impl Into<SharedString>) -> Self {
        Self::new(Severity::Error, message)
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn on_close(
        mut self,
        id: &'static str,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(
            Button::new(id)
                .ghost()
                .small()
                .icon(IconName::Close)
                .tooltip(rust_i18n::t!("common.close"))
                .on_click(handler),
        );
        self
    }
}

impl ParentElement for Alert {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Alert {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = self.severity.color(theme);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .pl_4()
            .pr_3()
            .py(px(10.0))
            .rounded(px(14.0))
            .bg(mix(theme.background, color, 0.12))
            .text_size(px(13.5))
            .child(Icon::new(self.severity.icon()).size(18.0).color(color))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .children(
                        self.title
                            .map(|title| div().font_weight(FontWeight::SEMIBOLD).child(title)),
                    )
                    .child(self.message),
            )
            .children(self.children)
            .children(self.on_close)
    }
}

/// What a list shows when there is nothing in it.
pub fn empty_state(
    icon: IconName,
    text: impl Into<SharedString>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .w_full()
        .gap_3()
        .px_6()
        .py_10()
        .text_center()
        .text_color(theme.muted_foreground)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(48.0))
                .rounded_full()
                .bg(theme.hover)
                .child(Icon::new(icon).size(22.0)),
        )
        .child(div().max_w(px(420.0)).child(text.into()))
}

pub const CARD_RADIUS: f32 = 18.0;

/// The framed surface cards and grouped rows sit on.
pub fn card(theme: &Theme) -> Div {
    div()
        .rounded(px(CARD_RADIUS))
        .bg(theme.card)
        .border_1()
        .border_color(theme.border)
}

/// Hover styling for a clickable [`card`].
pub fn card_hover(theme: &Theme) -> impl FnOnce(StyleRefinement) -> StyleRefinement + use<> {
    let (bg, border) = (theme.hover, mix(theme.border, theme.foreground, 0.12));
    move |s| s.bg(bg).border_color(border)
}
