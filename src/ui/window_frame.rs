//! The parts of a window the app draws itself: the caption buttons and, where
//! Linux leaves decorations to the client, the shadow and resize edges.

use gpui::{
    App, BoxShadow, CursorStyle, Decorations, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, ResizeEdge, Role, SharedString, Stateful, Window, WindowControlArea,
    black, div, prelude::*, px, rgb, white,
};

use super::icon::{Icon, IconName};
use crate::theme::{ActiveTheme as _, mix};

/// Room around the window for its shadow, which doubles as the resize grip.
const SHADOW: Pixels = px(10.0);
const RADIUS: Pixels = px(12.0);
pub const TITLE_BAR_HEIGHT: Pixels = px(44.0);

/// Wraps the whole window. Only adds anything under client decorations.
pub fn window_frame(content: Div, window: &mut Window, cx: &App) -> Div {
    let Decorations::Client { tiling } = window.window_decorations() else {
        return div().size_full().child(content.size_full());
    };
    window.set_client_inset(SHADOW);
    let theme = cx.theme();
    let border = mix(theme.background, theme.foreground, 0.14);
    // The content paints its own background, so it needs the same corners.
    let content = content
        .size_full()
        .border_color(border)
        .when(!tiling.top, |el| el.border_t_1())
        .when(!tiling.bottom, |el| el.border_b_1())
        .when(!tiling.left, |el| el.border_l_1())
        .when(!tiling.right, |el| el.border_r_1())
        .when(!(tiling.top || tiling.left), |el| el.rounded_tl(RADIUS))
        .when(!(tiling.top || tiling.right), |el| el.rounded_tr(RADIUS))
        .when(!(tiling.bottom || tiling.left), |el| el.rounded_bl(RADIUS))
        .when(!(tiling.bottom || tiling.right), |el| el.rounded_br(RADIUS))
        .when(!tiling.is_tiled(), |el| {
            el.shadow(vec![
                BoxShadow::new(px(0.0), px(1.0), black().opacity(0.45)).blur_radius(SHADOW * 0.5),
            ])
        });
    let grip = |edge: ResizeEdge, cursor: CursorStyle, shown: bool| {
        shown.then(|| {
            // Corners reach a little further so they are easy to hit.
            let corner = SHADOW * 2.0;
            div()
                .absolute()
                .cursor(cursor)
                .map(|el| match edge {
                    ResizeEdge::Top => el.top_0().left_0().right_0().h(SHADOW),
                    ResizeEdge::Bottom => el.bottom_0().left_0().right_0().h(SHADOW),
                    ResizeEdge::Left => el.left_0().top_0().bottom_0().w(SHADOW),
                    ResizeEdge::Right => el.right_0().top_0().bottom_0().w(SHADOW),
                    ResizeEdge::TopLeft => el.top_0().left_0().size(corner),
                    ResizeEdge::TopRight => el.top_0().right_0().size(corner),
                    ResizeEdge::BottomLeft => el.bottom_0().left_0().size(corner),
                    ResizeEdge::BottomRight => el.bottom_0().right_0().size(corner),
                })
                .on_mouse_down(MouseButton::Left, move |_, window, _| {
                    window.start_window_resize(edge)
                })
        })
    };
    let (top, bottom) = (!tiling.top, !tiling.bottom);
    let (left, right) = (!tiling.left, !tiling.right);
    use CursorStyle::*;
    div()
        .relative()
        .size_full()
        .when(top, |el| el.pt(SHADOW))
        .when(bottom, |el| el.pb(SHADOW))
        .when(left, |el| el.pl(SHADOW))
        .when(right, |el| el.pr(SHADOW))
        // Under the content, which covers all but the shadow around it.
        .children(grip(ResizeEdge::Top, ResizeUpDown, top))
        .children(grip(ResizeEdge::Bottom, ResizeUpDown, bottom))
        .children(grip(ResizeEdge::Left, ResizeLeftRight, left))
        .children(grip(ResizeEdge::Right, ResizeLeftRight, right))
        .children(grip(
            ResizeEdge::TopLeft,
            ResizeUpLeftDownRight,
            top && left,
        ))
        .children(grip(
            ResizeEdge::TopRight,
            ResizeUpRightDownLeft,
            top && right,
        ))
        .children(grip(
            ResizeEdge::BottomLeft,
            ResizeUpRightDownLeft,
            bottom && left,
        ))
        .children(grip(
            ResizeEdge::BottomRight,
            ResizeUpLeftDownRight,
            bottom && right,
        ))
        .child(content.occlude())
}

/// How round the window's bottom right corner is, for what is painted there.
pub fn bottom_right_radius(window: &Window) -> Pixels {
    match window.window_decorations() {
        Decorations::Client { tiling } if !(tiling.bottom || tiling.right) => RADIUS,
        _ => px(0.0),
    }
}

/// Makes `bar` move the window like a native title bar. Controls inside it
/// must stop mouse-down from reaching it (see [`no_drag`]).
pub fn title_bar(bar: Stateful<Div>) -> Stateful<Div> {
    bar.window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            // Windows moves the window itself, by the area above.
            if cfg!(windows) {
                return;
            }
            if event.click_count == 2 {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else {
                    window.zoom_window();
                }
            } else {
                window.start_window_move();
            }
        })
        .on_mouse_down(MouseButton::Right, |event, window, _| {
            if cfg!(target_os = "linux") {
                window.show_window_menu(event.position);
            }
        })
}

/// Keeps presses on a title bar's controls from dragging the window.
pub fn no_drag(controls: Div) -> Div {
    controls
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

#[derive(Clone, Copy, PartialEq)]
enum Caption {
    Minimize,
    Maximize,
    Close,
}

/// Which caption buttons go on the left and on the right.
#[cfg(target_os = "linux")]
fn caption_layout(window: &Window, cx: &App) -> [Vec<Caption>; 2] {
    use gpui::{WindowButton, WindowButtonLayout};
    // Under server decorations the window manager draws them.
    if window.window_decorations() == Decorations::Server {
        return Default::default();
    }
    let supported = window.window_controls();
    let layout = cx
        .button_layout()
        .unwrap_or_else(WindowButtonLayout::linux_default);
    [layout.left, layout.right].map(|side| {
        side.into_iter()
            .flatten()
            .filter_map(|button| match button {
                WindowButton::Minimize => supported.minimize.then_some(Caption::Minimize),
                WindowButton::Maximize => supported.maximize.then_some(Caption::Maximize),
                WindowButton::Close => Some(Caption::Close),
            })
            .collect()
    })
}

#[cfg(not(target_os = "linux"))]
fn caption_layout(_: &Window, _: &App) -> [Vec<Caption>; 2] {
    let right = if cfg!(windows) {
        vec![Caption::Minimize, Caption::Maximize, Caption::Close]
    } else {
        Vec::new()
    };
    [Vec::new(), right]
}

/// The caption buttons for the left and right end of the title bar, if any
/// belong there.
pub fn caption_buttons(window: &Window, cx: &App) -> [Option<Div>; 2] {
    caption_layout(window, cx).map(|side| {
        (!side.is_empty()).then(|| {
            div()
                .flex()
                // Elsewhere they are round and float in the bar.
                .when(!cfg!(windows), |el| el.gap_1().px(px(6.0)))
                .children(
                    side.into_iter()
                        .map(|kind| caption_button(kind, window, cx)),
                )
        })
    })
}

fn caption_button(kind: Caption, window: &Window, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (icon, area, name) = match kind {
        Caption::Minimize => (IconName::WindowMinimize, WindowControlArea::Min, "minimize"),
        Caption::Maximize if window.is_maximized() => {
            (IconName::WindowRestore, WindowControlArea::Max, "maximize")
        }
        Caption::Maximize => (IconName::WindowMaximize, WindowControlArea::Max, "maximize"),
        Caption::Close => (IconName::WindowClose, WindowControlArea::Close, "close"),
    };
    let (hover_bg, hover_color) = if kind == Caption::Close {
        (rgb(0xe5484d).into(), white())
    } else {
        (theme.foreground.opacity(0.08), theme.foreground)
    };
    div()
        .id(name)
        .role(Role::Button)
        .aria_label(SharedString::from(name))
        .occlude()
        .window_control_area(area)
        .flex()
        .items_center()
        .justify_center()
        .map(|el| {
            if cfg!(windows) {
                // Up to the edges, so the corner of a maximized window closes it.
                el.w(px(46.0)).h(TITLE_BAR_HEIGHT)
            } else {
                el.size(px(30.0)).rounded_full()
            }
        })
        .text_color(theme.muted_foreground)
        .group(name)
        .hover(move |s| s.bg(hover_bg).text_color(hover_color))
        // Windows presses these itself, by the area above, but only if nothing
        // stops the mouse-down. `occlude` already keeps it from the title bar.
        .when(!cfg!(windows), |el| {
            el.on_click(move |_, window, _| match kind {
                Caption::Minimize => window.minimize_window(),
                Caption::Maximize => window.zoom_window(),
                Caption::Close => window.remove_window(),
            })
        })
        .child(Icon::new(icon).size(16.0))
}
