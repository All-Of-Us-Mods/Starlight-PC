pub mod explore;
pub mod library;
pub mod library_detail;
pub mod lobbies;
pub mod mod_detail;
pub mod news;
pub mod news_detail;
pub mod servers;
pub mod settings;

use gpui::{
    ContainerQuery, Context, Div, FontWeight, Render, SharedString, Window, container_query, div,
    prelude::*, px,
};

use crate::theme::Theme;
use crate::ui::scroll::ScrollArea;

/// Least space between the content and the sides of the page.
const PAGE_PADDING: f32 = 20.0;
/// Widest a page of text or forms gets before lines are tiring to read.
const READABLE_WIDTH: f32 = 860.0;
/// Widest anything gets; wider windows center the page.
const PAGE_WIDTH: f32 = 1280.0;
/// Between the cards of a grid.
const GRID_GAP: f32 = 16.0;

/// Shared outer container of a page that scrolls as a whole.
fn page(id: &'static str) -> ScrollArea {
    centered(ScrollArea::fill(id))
        .pt(px(28.0))
        .pb(px(PAGE_PADDING))
        .gap(px(28.0))
}

/// Lays `content` out as wide as a page gets.
fn centered<E: Styled>(content: E) -> E {
    content
        .w_full()
        .max_w(px(PAGE_WIDTH + 2.0 * PAGE_PADDING))
        .mx_auto()
        .px(px(PAGE_PADDING))
}

/// The space on either side of a [`page`]'s content in a view `width` wide.
fn gutter(width: f32) -> f32 {
    ((width - PAGE_WIDTH) / 2.0).max(PAGE_PADDING)
}

/// A page's title with its actions on the right; add those as children.
fn page_header(title: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap_2()
        .min_h(px(36.0))
        .child(
            div()
                .flex_1()
                .text_size(px(30.0))
                .line_height(px(38.0))
                .font_weight(FontWeight::BOLD)
                .child(title.into()),
        )
}

/// Heading of a section within a page, with its actions as children.
fn section_header(title: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .text_size(px(17.0))
                .font_weight(FontWeight::BOLD)
                .child(title.into()),
        )
}

/// A line of supporting text.
fn muted(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(13.0))
        .text_color(theme.muted_foreground)
        .child(text.into())
}

/// Equally wide columns of at least `min_width` in `width`.
fn columns(width: f32, min_width: f32) -> usize {
    (((width + GRID_GAP) / (min_width + GRID_GAP)) as usize).max(1)
}

/// Fills the page and renders `view` again knowing how wide that came out, for
/// layouts that depend on it.
fn with_width<V: Render, E: IntoElement>(
    cx: &Context<V>,
    render: impl FnOnce(&mut V, f32, &mut Window, &mut Context<V>) -> E + 'static,
) -> ContainerQuery {
    let view = cx.entity();
    container_query(move |size, window, cx| {
        view.update(cx, |view, cx| {
            render(view, size.width.into(), window, cx).into_any_element()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::columns;

    #[test]
    fn as_many_columns_as_fit() {
        assert_eq!(columns(100.0, 330.0), 1);
        assert_eq!(columns(675.0, 330.0), 1);
        assert_eq!(columns(676.0, 330.0), 2);
        assert_eq!(columns(1100.0, 330.0), 3);
    }
}
