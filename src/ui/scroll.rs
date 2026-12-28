//! Scrolling containers with overlay scrollbars.

use std::time::{Duration, Instant};

use gpui::{
    Along as _, AnyElement, App, Axis, Bounds, CursorStyle, Div, ElementId, Entity, HitboxBehavior,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, RenderOnce, ScrollHandle, StyleRefinement, Task, Window, canvas, div, fill, point,
    prelude::*, px, size,
};

use crate::backend::services::core_service::ScrollbarVisibility;
use crate::theme::{ActiveTheme as _, mix};

/// How long the scrollbar stays after the last scroll.
const LINGER: Duration = Duration::from_millis(900);
/// Width of the strip along the edge that reacts to the pointer.
const TRACK: Pixels = px(12.0);
const MIN_THUMB: f32 = 32.0;

/// A vertically scrolling column. Style it and add children like a `div`: both
/// go to the content, which keeps its natural height.
#[derive(IntoElement)]
pub struct ScrollArea {
    id: ElementId,
    /// `None` fills the parent.
    max_h: Option<Pixels>,
    content: Div,
}

impl ScrollArea {
    /// Fills its parent.
    pub fn fill(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            max_h: None,
            content: div().flex().flex_col().w_full(),
        }
    }

    /// As tall as its content, scrolling past `max_h`.
    pub fn up_to(id: impl Into<ElementId>, max_h: impl Into<Pixels>) -> Self {
        Self {
            max_h: Some(max_h.into()),
            ..Self::fill(id)
        }
    }
}

impl Styled for ScrollArea {
    fn style(&mut self) -> &mut StyleRefinement {
        self.content.style()
    }
}

impl ParentElement for ScrollArea {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.content.extend(elements);
    }
}

impl RenderOnce for ScrollArea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        div()
            .relative()
            .min_h_0()
            .when(self.max_h.is_none(), |el| el.size_full())
            .child(
                div()
                    .id(self.id.clone())
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .map(|el| match self.max_h {
                        Some(max_h) => el.max_h(max_h),
                        None => el.size_full(),
                    })
                    .child(self.content),
            )
            .child(Scrollbar::new(self.id, handle, Axis::Vertical))
    }
}

/// Overlay scrollbar for whatever `handle` tracks; place it as the last child
/// of a `relative` parent the size of the viewport.
#[derive(IntoElement)]
pub struct Scrollbar {
    id: ElementId,
    handle: ScrollHandle,
    axis: Axis,
}

#[derive(Default)]
struct ScrollbarState {
    /// Where on the thumb it was grabbed, while dragging.
    grab: Option<Pixels>,
    offset: Pixels,
    last_scroll: Option<Instant>,
    hide: Option<Task<()>>,
}

impl Scrollbar {
    pub fn new(id: ElementId, handle: ScrollHandle, axis: Axis) -> Self {
        Self { id, handle, axis }
    }
}

/// Offset and length of the thumb in a track of `viewport` pixels, for content
/// scrolled by `scrolled` out of `max`. `None` when everything fits.
fn thumb(viewport: f32, max: f32, scrolled: f32) -> Option<(f32, f32)> {
    if max < 1.0 || viewport <= MIN_THUMB {
        return None;
    }
    let length = (viewport * viewport / (viewport + max)).max(MIN_THUMB);
    Some((
        (viewport - length) * (scrolled / max).clamp(0.0, 1.0),
        length,
    ))
}

impl RenderOnce for Scrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, handle, axis } = self;
        let state = window.use_keyed_state(
            ElementId::NamedChild(std::sync::Arc::new(id), format!("bar-{axis:?}").into()),
            cx,
            |_, _| ScrollbarState::default(),
        );
        let visibility = crate::settings::get(cx).scrollbar_visibility;
        let theme = cx.theme();
        let color = theme.scrollbar;
        let hover_color = mix(color, theme.foreground, 0.3);

        let paint_handle = handle.clone();
        let paint_state = state.clone();
        canvas(
            move |bounds, window, cx| {
                let along = |p: Point<Pixels>| p.along(axis);
                let scrolled = -along(handle.offset());
                let (start, length) = thumb(
                    bounds.size.along(axis).into(),
                    along(handle.max_offset()).into(),
                    scrolled.into(),
                )?;
                note_scroll(&state, scrolled, cx);
                let strip = match axis {
                    Axis::Vertical => Bounds::new(
                        point(bounds.right() - TRACK, bounds.top() + px(start)),
                        size(TRACK, px(length)),
                    ),
                    Axis::Horizontal => Bounds::new(
                        point(bounds.left() + px(start), bounds.bottom() - TRACK),
                        size(px(length), TRACK),
                    ),
                };
                let hitbox = window.insert_hitbox(strip, HitboxBehavior::BlockMouseExceptScroll);
                Some((strip, length, hitbox))
            },
            move |bounds, thumb, window, cx| {
                let Some((strip, length, hitbox)) = thumb else {
                    return;
                };
                let (handle, state) = (paint_handle, paint_state);
                let current = state.read(cx);
                let dragging = current.grab.is_some();
                let hot = dragging || hitbox.is_hovered(window);
                let shown = hot
                    || match visibility {
                        ScrollbarVisibility::Always => true,
                        ScrollbarVisibility::Hover => bounds.contains(&window.mouse_position()),
                        ScrollbarVisibility::Scrolling => {
                            current.last_scroll.is_some_and(|at| at.elapsed() < LINGER)
                        }
                    };
                window.set_cursor_style(CursorStyle::Arrow, &hitbox);
                if shown {
                    // A slim bar centered in the strip.
                    let inset = if hot { px(3.0) } else { px(4.0) };
                    let bar = match axis {
                        Axis::Vertical => Bounds::new(
                            strip.origin + point(inset, px(2.0)),
                            size(TRACK - inset * 2.0, strip.size.height - px(4.0)),
                        ),
                        Axis::Horizontal => Bounds::new(
                            strip.origin + point(px(2.0), inset),
                            size(strip.size.width - px(4.0), TRACK - inset * 2.0),
                        ),
                    };
                    window.paint_quad(
                        fill(bar, if hot { hover_color } else { color }).corner_radii(px(4.0)),
                    );
                }

                let view = window.current_view();
                window.on_mouse_event({
                    let state = state.clone();
                    let hitbox = hitbox.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase.bubble()
                            && event.button == MouseButton::Left
                            && hitbox.is_hovered(window)
                        {
                            let grab = event.position.along(axis) - strip.origin.along(axis);
                            state.update(cx, |state, cx| {
                                state.grab = Some(grab);
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }
                    }
                });
                window.on_mouse_event({
                    let state = state.clone();
                    let was_over = bounds.contains(&window.mouse_position());
                    let was_hot = hot;
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if !phase.bubble() {
                            return;
                        }
                        if let Some(grab) = state.read(cx).grab {
                            let track = bounds.size.along(axis) - px(length);
                            let at = event.position.along(axis) - bounds.origin.along(axis) - grab;
                            let ratio = (at / track).clamp(0.0, 1.0);
                            let max = handle.max_offset().along(axis);
                            handle
                                .set_offset(handle.offset().apply_along(axis, |_| -(max * ratio)));
                            cx.notify(view);
                        } else if hitbox.is_hovered(window) != was_hot
                            || (visibility == ScrollbarVisibility::Hover
                                && bounds.contains(&event.position) != was_over)
                        {
                            cx.notify(view);
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.capture() && state.read(cx).grab.is_some() {
                        state.update(cx, |state, cx| {
                            state.grab = None;
                            cx.notify();
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }
}

/// Remember that the content moved, and repaint once the bar should be gone.
fn note_scroll(state: &Entity<ScrollbarState>, offset: Pixels, cx: &mut App) {
    if state.read(cx).offset == offset {
        return;
    }
    state.update(cx, |state, cx| {
        state.offset = offset;
        state.last_scroll = Some(Instant::now());
        state.hide = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINGER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::{MIN_THUMB, thumb};

    #[test]
    fn thumb_spans_the_track_in_proportion() {
        assert_eq!(thumb(400.0, 0.0, 0.0), None, "nothing to scroll");
        assert_eq!(thumb(400.0, 400.0, 0.0), Some((0.0, 200.0)));
        assert_eq!(thumb(400.0, 400.0, 400.0), Some((200.0, 200.0)));
        // Overscroll and very long content stay inside the track.
        assert_eq!(thumb(400.0, 400.0, 900.0), Some((200.0, 200.0)));
        assert_eq!(thumb(400.0, 1e6, 1e6), Some((400.0 - MIN_THUMB, MIN_THUMB)));
    }
}
