use gpui::{Context, FontWeight, Render, Window, div, prelude::*, px};
use rust_i18n::t;

use super::{READABLE_WIDTH, muted, page};
use crate::backend::api::Post;
use crate::theme::ActiveTheme as _;
use crate::ui::controls::card;
use crate::ui::format;
use crate::ui::markdown::{Document, Markdown};

pub struct NewsDetailView {
    post: Post,
    content: Document,
}

impl NewsDetailView {
    pub fn new(post: Post) -> Self {
        Self {
            content: Document::parse(&post.content),
            post,
        }
    }
}

impl Render for NewsDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        page("news-detail-page").child(
            div()
                .w_full()
                .max_w(px(READABLE_WIDTH))
                .mx_auto()
                .flex()
                .flex_col()
                .gap_2()
                .child(muted(format::date_ms(self.post.updated_at), theme))
                .child(
                    div()
                        .text_size(px(30.0))
                        .line_height(px(38.0))
                        .font_weight(FontWeight::BOLD)
                        .child(self.post.title.clone()),
                )
                .child(muted(
                    t!("news.posted_by", author = self.post.author),
                    theme,
                ))
                .child(
                    card(theme)
                        .mt_4()
                        .p_6()
                        .child(Markdown::new("news-content", &self.content)),
                ),
        )
    }
}
