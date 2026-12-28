use gpui::{
    AnyElement, ClickEvent, Context, EventEmitter, FontWeight, Render, Role, SharedString, Task,
    Window, div, prelude::*, px,
};
use rust_i18n::t;

use super::{GRID_GAP, columns, gutter, muted, page, page_header, with_width};
use crate::backend::api::{self, Post};
use crate::theme::{ActiveTheme as _, Theme};
use crate::ui::button::Button;
use crate::ui::controls::{Alert, card, card_hover, pulsing, skeleton};
use crate::ui::format;
use crate::ui::markdown::Document;

const CARD_MIN_WIDTH: f32 = 380.0;

#[derive(Clone, Debug)]
pub enum NewsEvent {
    Open(Post),
}

impl EventEmitter<NewsEvent> for NewsView {}

struct NewsItem {
    post: Post,
    excerpt: SharedString,
}

pub struct NewsView {
    /// `None` while loading.
    items: Option<Result<Vec<NewsItem>, String>>,
    fetch: Task<()>,
}

impl NewsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            items: None,
            fetch: Task::ready(()),
        };
        view.fetch(cx);
        view
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        self.items = None;
        cx.notify();
        let news = cx.background_executor().spawn(async {
            let posts = api::fetch_news().map_err(|e| e.to_string())?;
            Ok(posts
                .into_iter()
                .map(|post| NewsItem {
                    excerpt: Document::parse(&post.content).excerpt(240).into(),
                    post,
                })
                .collect())
        });
        self.fetch = cx.spawn(async move |this, cx| {
            let items = news.await;
            let _ = this.update(cx, |this, cx| {
                this.items = Some(items);
                cx.notify();
            });
        });
    }

    fn render_items(&self, width: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let grid = div()
            .grid()
            .grid_cols(columns(width, CARD_MIN_WIDTH) as u16)
            .gap(px(GRID_GAP));
        match &self.items {
            None => pulsing(grid.children((0..6).map(|_| {
                card(theme)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_5()
                    .child(skeleton(theme).w_1_4().h(px(11.0)))
                    .child(skeleton(theme).w_3_4().h(px(16.0)))
                    .child(skeleton(theme).mt_1().w_full().h(px(11.0)))
                    .child(skeleton(theme).w_5_6().h(px(11.0)))
            })))
            .into_any_element(),
            Some(Err(e)) => Alert::error(e.clone())
                .child(
                    Button::new("news-retry")
                        .small()
                        .label(t!("common.retry"))
                        .on_click(cx.listener(|this, _, _window, cx| this.fetch(cx))),
                )
                .into_any_element(),
            Some(Ok(items)) => grid
                .children(items.iter().map(|item| news_card(item, theme, cx)))
                .into_any_element(),
        }
    }
}

fn news_card(
    item: &NewsItem,
    theme: &Theme,
    cx: &mut Context<NewsView>,
) -> impl IntoElement + use<> {
    let post = item.post.clone();
    let ring = theme.ring;
    card(theme)
        .id(("news", post.id as usize))
        .role(Role::Button)
        .aria_label(post.title.clone())
        .tab_index(0)
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .p_5()
        .cursor_pointer()
        .hover(card_hover(theme))
        .focus_visible(move |s| s.border_color(ring))
        .child(muted(format::date_ms(post.updated_at), theme))
        .child(
            div()
                .line_clamp(2)
                .text_ellipsis()
                .text_size(px(16.0))
                .font_weight(FontWeight::BOLD)
                .child(post.title.clone()),
        )
        .child(
            muted(item.excerpt.clone(), theme)
                .line_clamp(3)
                .text_ellipsis()
                .pt_1(),
        )
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            cx.emit(NewsEvent::Open(post.clone()));
        }))
}

impl Render for NewsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        with_width(cx, |this, width, _, cx| {
            let theme = cx.theme().clone();
            let width = width - 2.0 * gutter(width);
            page("news-page")
                .child(page_header(t!("nav.news")))
                .child(this.render_items(width, &theme, cx))
        })
    }
}
