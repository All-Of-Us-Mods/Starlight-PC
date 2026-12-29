//! What floats above the page: one modal dialog and a stack of toasts. The
//! app has a single window, so both live in one global entity that the
//! workspace draws last (see [`layer`]), and opening one needs no window.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    FontWeight, Global, IntoElement, KeyBinding, MouseButton, ParentElement, Pixels, Render, Role,
    SharedString, Task, Window, actions, black, div, ease_out_quint, prelude::*, px,
};
use rust_i18n::t;

use super::button::Button;
use super::controls::Severity;
use super::icon::{Icon, IconName};
use super::input::Submit;
use super::scroll::ScrollArea;
use crate::theme::ActiveTheme as _;

actions!(overlay, [Cancel, FocusNext, FocusPrevious]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", Cancel, Some("Dialog")),
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrevious, None),
    ]);
    let layer = cx.new(|_| Overlays::default());
    cx.set_global(OverlaysGlobal(layer));
}

/// The element that draws every overlay; the last child of the window.
pub fn layer(cx: &App) -> Entity<Overlays> {
    cx.global::<OverlaysGlobal>().0.clone()
}

struct OverlaysGlobal(Entity<Overlays>);

impl Global for OverlaysGlobal {}

#[derive(Default)]
pub struct Overlays {
    dialog: Option<OpenDialog>,
    toasts: Vec<OpenToast>,
    /// Focus to give back once the dialog that took it has closed.
    restore: Option<FocusHandle>,
    next_id: usize,
}

type Build = Rc<dyn Fn(Dialog, &mut Window, &mut App) -> Dialog>;
type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

struct OpenDialog {
    id: usize,
    build: Build,
    /// The dialog itself, for keeping Tab inside it.
    scope: FocusHandle,
    confirm: FocusHandle,
    /// Focused when the dialog first draws, then `None`.
    initial: Option<FocusHandle>,
}

/// The contents of a dialog. Built anew on every frame, so it can read the
/// view that opened it.
pub struct Dialog {
    title: SharedString,
    icon: Option<(IconName, Severity)>,
    width: Pixels,
    body: Vec<AnyElement>,
    confirm: Option<Confirm>,
    on_cancel: Option<Handler>,
}

struct Confirm {
    label: SharedString,
    danger: bool,
    disabled: bool,
    busy: bool,
    handler: Handler,
}

impl Dialog {
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = px(width);
        self
    }

    /// The button that goes ahead, also pressed by Enter in any of the
    /// dialog's inputs. It doesn't close the dialog; `handler` decides that.
    pub fn confirm(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.confirm = Some(Confirm {
            label: label.into(),
            danger: false,
            disabled: false,
            busy: false,
            handler: Rc::new(handler),
        });
        self
    }

    /// Whether the confirm button can't be used yet.
    pub fn disabled(mut self, disabled: bool) -> Self {
        if let Some(confirm) = &mut self.confirm {
            confirm.disabled = disabled;
        }
        self
    }

    /// Whether the confirmed work is running. The dialog can't be dismissed
    /// until it is done.
    pub fn busy(mut self, busy: bool) -> Self {
        if let Some(confirm) = &mut self.confirm {
            confirm.busy = busy;
        }
        self
    }

    /// Runs when the user dismisses the dialog instead of confirming.
    pub fn on_cancel(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(handler));
        self
    }
}

impl ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

/// Show a dialog in place of any other. `focus` is what to focus first, or
/// else the confirm button.
pub fn open_dialog(
    focus: Option<FocusHandle>,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) {
    layer(cx).update(cx, |this, cx| {
        let confirm = cx.focus_handle().tab_stop(true);
        this.next_id += 1;
        this.dialog = Some(OpenDialog {
            id: this.next_id,
            build: Rc::new(build),
            scope: cx.focus_handle(),
            initial: Some(focus.unwrap_or_else(|| confirm.clone())),
            confirm,
        });
        cx.notify();
    });
}

pub fn close_dialog(cx: &mut App) {
    layer(cx).update(cx, |this, cx| {
        this.dialog = None;
        cx.notify();
    });
}

/// Ask before doing something that can't be undone.
pub fn confirm_danger(
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    action: impl Into<SharedString>,
    cx: &mut App,
    on_confirm: impl Fn(&mut App) + 'static,
) {
    let (title, message, action) = (title.into(), message.into(), action.into());
    let on_confirm = Rc::new(on_confirm);
    open_dialog(None, cx, move |dialog, _, cx| {
        let on_confirm = on_confirm.clone();
        let muted = cx.theme().muted_foreground;
        let mut dialog = dialog
            .title(title.clone())
            .confirm(action.clone(), move |_, cx| {
                close_dialog(cx);
                on_confirm(cx);
            })
            .child(div().text_color(muted).child(message.clone()));
        dialog.icon = Some((IconName::TriangleAlert, Severity::Error));
        if let Some(confirm) = &mut dialog.confirm {
            confirm.danger = true;
        }
        dialog
    });
}

/// Move focus along the tab order, staying inside an open dialog.
pub fn move_focus(back: bool, window: &mut Window, cx: &mut App) {
    let scope = layer(cx).read(cx).dialog.as_ref().map(|d| d.scope.clone());
    // Bounded: a dialog could have nothing to focus.
    for _ in 0..1000 {
        if back {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if scope
            .as_ref()
            .is_none_or(|scope| scope.contains_focused(window, cx))
        {
            break;
        }
    }
}

type ToastAction = Rc<dyn Fn(&App) -> Button>;

/// A message in the corner that leaves on its own.
#[derive(Clone)]
pub struct Toast {
    severity: Severity,
    title: Option<SharedString>,
    message: SharedString,
    action: Option<ToastAction>,
    sticky: bool,
    key: Option<&'static str>,
}

struct OpenToast {
    id: usize,
    toast: Toast,
    _hide: Option<Task<()>>,
}

impl Toast {
    pub fn new(severity: Severity, message: impl Into<SharedString>) -> Self {
        Self {
            severity,
            title: None,
            message: message.into(),
            action: None,
            sticky: false,
            key: None,
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// A button under the message, rebuilt on every frame.
    pub fn action(mut self, button: impl Fn(&App) -> Button + 'static) -> Self {
        self.action = Some(Rc::new(button));
        self
    }

    /// Stays until dismissed.
    pub fn sticky(mut self) -> Self {
        self.sticky = true;
        self
    }

    /// Replaces the toast already showing under `key`, and lets
    /// [`dismiss_toast`] find it.
    pub fn key(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }

    pub fn show(self, cx: &mut App) {
        layer(cx).update(cx, |this, cx| {
            if self.key.is_some() {
                this.toasts.retain(|open| open.toast.key != self.key);
            }
            this.next_id += 1;
            let id = this.next_id;
            // Failures take longer to read, and matter more.
            let seconds = if self.severity == Severity::Error {
                10
            } else {
                6
            };
            let hide = (!self.sticky).then(|| {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(seconds))
                        .await;
                    let _ = this.update(cx, |this: &mut Overlays, cx| this.remove_toast(id, cx));
                })
            });
            this.toasts.push(OpenToast {
                id,
                toast: self,
                _hide: hide,
            });
            cx.notify();
        });
    }
}

pub fn toast(severity: Severity, message: impl Into<SharedString>, cx: &mut App) {
    Toast::new(severity, message).show(cx);
}

pub fn dismiss_toast(key: &'static str, cx: &mut App) {
    layer(cx).update(cx, |this, cx| {
        this.toasts.retain(|open| open.toast.key != Some(key));
        cx.notify();
    });
}

impl Overlays {
    fn remove_toast(&mut self, id: usize, cx: &mut Context<Self>) {
        self.toasts.retain(|open| open.id != id);
        cx.notify();
    }

    fn render_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let open = self.dialog.as_mut()?;
        if let Some(initial) = open.initial.take() {
            // Kept from the first of several dialogs in a row.
            if self.restore.is_none() {
                self.restore = window.focused(cx);
            }
            initial.focus(window, cx);
        }
        let (id, build) = (open.id, open.build.clone());
        let (scope, confirm_focus) = (open.scope.clone(), open.confirm.clone());

        let dialog = Dialog {
            title: SharedString::default(),
            icon: None,
            width: px(440.0),
            body: Vec::new(),
            confirm: None,
            on_cancel: None,
        };
        let dialog = build(dialog, window, cx);
        let theme = cx.theme();

        let on_cancel = dialog.on_cancel;
        let busy = dialog.confirm.as_ref().is_some_and(|confirm| confirm.busy);
        let cancel: Handler = Rc::new(move |window, cx| {
            if busy {
                return;
            }
            close_dialog(cx);
            if let Some(on_cancel) = &on_cancel {
                on_cancel(window, cx);
            }
        });
        let (cancel_x, cancel_button, cancel_backdrop) =
            (cancel.clone(), cancel.clone(), cancel.clone());

        let ready = dialog
            .confirm
            .as_ref()
            .filter(|confirm| !confirm.disabled && !confirm.busy)
            .map(|confirm| confirm.handler.clone());
        let footer = dialog.confirm.map(|confirm| {
            let handler = confirm.handler;
            let button = Button::new("dialog-confirm")
                .label(confirm.label)
                .disabled(confirm.disabled)
                .loading(confirm.busy)
                .track_focus(&confirm_focus)
                .on_click(move |_, window, cx| handler(window, cx));
            div()
                .flex()
                .justify_end()
                .gap_2()
                .px_5()
                .pb_5()
                .pt_1()
                .child(
                    Button::new("dialog-cancel")
                        .label(t!("common.cancel"))
                        .disabled(busy)
                        .on_click(move |_, window, cx| cancel_button(window, cx)),
                )
                .child(if confirm.danger {
                    button.danger()
                } else {
                    button.primary()
                })
        });

        let viewport = window.viewport_size();
        // The title, footer and margins around the scrolling body.
        let body_max = (viewport.height - px(200.0)).max(px(120.0));
        let panel = div()
            .id("dialog")
            .role(Role::Dialog)
            .aria_label(dialog.title.clone())
            .key_context("Dialog")
            .track_focus(&scope)
            .on_action(move |_: &Cancel, window, cx| cancel(window, cx))
            .on_action(move |_: &Submit, window, cx| {
                if let Some(handler) = &ready {
                    handler(window, cx);
                }
            })
            .occlude()
            .flex()
            .flex_col()
            .w(dialog.width.min(viewport.width - px(48.0)))
            .rounded(px(18.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_2xl()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .pl_5()
                    .pr_3()
                    .pt_4()
                    .children(dialog.icon.map(|(icon, severity)| {
                        Icon::new(icon).size(20.0).color(severity.color(theme))
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(dialog.title),
                    )
                    .child(
                        Button::new("dialog-close")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip(t!("common.close"))
                            .disabled(busy)
                            .on_click(move |_, window, cx| cancel_x(window, cx)),
                    ),
            )
            .child(
                ScrollArea::up_to("dialog-body", body_max)
                    .px_5()
                    .pt_3()
                    .pb_5()
                    .gap_4()
                    .children(dialog.body),
            )
            .children(footer);

        Some(
            div()
                .id(("dialog-backdrop", id))
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .bg(black().opacity(0.55))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cancel_backdrop(window, cx)
                })
                // The panel is a child: a press on it isn't on the backdrop.
                .child(
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(panel),
                )
                .with_animation("fade", entrance(), |el, delta| el.opacity(delta)),
        )
    }

    fn render_toast(&self, open: &OpenToast, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (id, toast) = (open.id, &open.toast);
        div()
            .id(("toast", id))
            .role(Role::Alert)
            .occlude()
            .flex()
            .gap_3()
            .w_full()
            .p_3()
            .pl_4()
            .rounded(px(16.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_lg()
            .child(
                div().pt(px(2.0)).child(
                    Icon::new(toast.severity.icon())
                        .size(18.0)
                        .color(toast.severity.color(theme)),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .pt(px(1.0))
                    .children(
                        toast
                            .title
                            .clone()
                            .map(|title| div().font_weight(FontWeight::SEMIBOLD).child(title)),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .when(toast.title.is_some(), |el| {
                                el.text_color(theme.muted_foreground)
                            })
                            .child(toast.message.clone()),
                    )
                    .children(
                        toast
                            .action
                            .as_ref()
                            .map(|button| div().flex().pt_2().child(button(cx).small())),
                    ),
            )
            .child(
                Button::new("dismiss")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .tooltip(t!("common.close"))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_toast(id, cx))),
            )
            .with_animation("slide", entrance(), |el, delta| {
                el.opacity(delta).left(px(24.0 * (1.0 - delta)))
            })
    }
}

fn entrance() -> Animation {
    Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint())
}

impl Render for Overlays {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self.render_dialog(window, cx);
        if dialog.is_none()
            && let Some(focus) = self.restore.take()
        {
            focus.focus(window, cx);
        }
        let toasts: Vec<_> = self
            .toasts
            .iter()
            .map(|open| self.render_toast(open, cx))
            .collect();
        div().absolute().inset_0().children(dialog).child(
            div()
                .absolute()
                .bottom(px(20.0))
                .right(px(20.0))
                .w(px(360.0))
                .flex()
                .flex_col()
                .gap_2()
                .children(toasts),
        )
    }
}
