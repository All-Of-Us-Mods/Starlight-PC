use std::rc::Rc;

use gpui::{
    App, ClickEvent, ElementId, FocusHandle, FontWeight, IntoElement, RenderOnce, Role,
    SharedString, Window, div, prelude::*, px, transparent_black,
};

use super::icon::{Icon, IconName, Spinner};
use super::tooltip;
use crate::theme::{ActiveTheme as _, mix};

#[derive(Clone, Copy, PartialEq)]
enum Variant {
    Secondary,
    Primary,
    Ghost,
    Danger,
}

#[derive(Clone, Copy, PartialEq)]
enum Size {
    Small,
    Medium,
    Large,
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Secondary and medium unless told otherwise. Without a label it is a round
/// icon button; give those a tooltip, which also names them to screen readers.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    variant: Variant,
    size: Size,
    icon: Option<IconName>,
    label: Option<SharedString>,
    tooltip: Option<SharedString>,
    disabled: bool,
    loading: bool,
    focus: Option<FocusHandle>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            variant: Variant::Secondary,
            size: Size::Medium,
            icon: None,
            label: None,
            tooltip: None,
            disabled: false,
            loading: false,
            focus: None,
            on_click: None,
        }
    }

    pub fn primary(mut self) -> Self {
        self.variant = Variant::Primary;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.variant = Variant::Ghost;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = Variant::Danger;
        self
    }

    pub fn small(mut self) -> Self {
        self.size = Size::Small;
        self
    }

    pub fn large(mut self) -> Self {
        self.size = Size::Large;
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Shows a spinner in place of the icon and ignores clicks.
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    pub fn track_focus(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let clear = transparent_black();
        let (bg, hover_bg, color, hover_color) = match self.variant {
            Variant::Secondary => (
                theme.secondary,
                theme.secondary_hover,
                theme.foreground,
                theme.foreground,
            ),
            Variant::Primary => (
                theme.primary,
                theme.primary_hover,
                theme.primary_foreground,
                theme.primary_foreground,
            ),
            Variant::Ghost => (
                clear,
                theme.foreground.opacity(0.08),
                theme.muted_foreground,
                theme.foreground,
            ),
            Variant::Danger => (
                theme.danger.opacity(0.18),
                theme.danger.opacity(0.28),
                mix(theme.danger, theme.foreground, 0.2),
                mix(theme.danger, theme.foreground, 0.4),
            ),
        };
        let ring = theme.ring;
        let (height, padding, text, icon) = match self.size {
            Size::Small => (30.0, 12.0, 13.0, 14.0),
            Size::Medium => (36.0, 15.0, 14.0, 16.0),
            Size::Large => (42.0, 20.0, 15.0, 17.0),
        };
        let inert = self.disabled || self.loading;
        let name = self.label.clone().or(self.tooltip.clone());

        div()
            .id(self.id)
            .role(Role::Button)
            .when_some(name, |el, name| el.aria_label(name))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap_2()
            .h(px(height))
            .map(|el| match self.label {
                Some(_) => el.px(px(padding)),
                None => el.w(px(height)),
            })
            .rounded_full()
            .border_1()
            .border_color(clear)
            .bg(bg)
            .text_color(color)
            .text_size(px(text))
            .font_weight(FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .map(|el| {
                if self.loading {
                    el.child(Spinner::new(icon))
                } else {
                    el.children(self.icon.map(|name| Icon::new(name).size(icon)))
                }
            })
            .children(
                self.label
                    .map(|label| div().min_w_0().truncate().child(label)),
            )
            .when_some(self.tooltip, |el, text| el.tooltip(tooltip::text(text)))
            .map(|el| {
                if inert {
                    return el.opacity(0.5);
                }
                let el = match &self.focus {
                    Some(focus) => el.track_focus(focus),
                    None => el,
                };
                el.tab_index(0)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(hover_color))
                    .active(|s| s.opacity(0.8))
                    .focus_visible(move |s| s.border_color(ring))
                    .when_some(self.on_click, |el, handler| {
                        el.on_click(move |event, window, cx| {
                            // A button inside a clickable card is its own target.
                            cx.stop_propagation();
                            handler(event, window, cx)
                        })
                    })
            })
    }
}
