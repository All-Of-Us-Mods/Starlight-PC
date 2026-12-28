use gpui::{AnyElement, Div, FontWeight, IntoElement, SharedString, Stateful, div, prelude::*, px};
use rust_i18n::t;

use super::controls::{card, card_hover, skeleton, tag};
use super::format;
use super::icon::{Icon, IconName};
use super::profile_icon::mod_thumbnail;
use crate::backend::api::ModResponse;
use crate::theme::{ActiveTheme as _, Theme};

const MOD_CARD_HEIGHT: f32 = 156.0;
/// Narrower than this a card can't show much of its description.
pub const MOD_CARD_MIN_WIDTH: f32 = 420.0;
const THUMBNAIL: f32 = 122.0;

fn format_count(count: u64) -> String {
    let digits = count.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            formatted.push(',');
        }
        formatted.push(ch);
    }
    formatted.chars().rev().collect()
}

/// An icon and a value, such as the download count.
pub fn stat(icon: IconName, value: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.0))
        .text_size(px(13.0))
        .text_color(theme.muted_foreground)
        .child(Icon::new(icon).size(14.0).color(theme.muted_foreground))
        .child(value.into())
}

/// How often a mod was downloaded, and when it last changed.
pub fn stats(m: &ModResponse, theme: &Theme) -> Div {
    let updated = t!("mod.updated", date = format::date_ms(m.updated_at)).to_string();
    div()
        .flex()
        .flex_wrap()
        .gap_x_3()
        .child(stat(IconName::Download, format_count(m.downloads), theme))
        .child(stat(IconName::Clock, updated, theme))
}

/// Its type and tags.
pub fn tags(m: &ModResponse, theme: &Theme) -> impl Iterator<Item = AnyElement> + use<> {
    let theme = theme.clone();
    let labels: Vec<String> = (m.mod_type.iter())
        .chain(m.tags.iter().flatten())
        .cloned()
        .collect();
    labels
        .into_iter()
        .map(move |label| tag(label, theme.foreground, &theme).into_any_element())
}

pub fn mod_card(id: SharedString, m: &ModResponse, cx: &gpui::App) -> Stateful<Div> {
    let theme = cx.theme();
    let ring = theme.ring;
    card(theme)
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(m.name.clone())
        .tab_index(0)
        .flex()
        .items_center()
        .gap_4()
        .h(px(MOD_CARD_HEIGHT))
        .min_w_0()
        .p_4()
        .cursor_pointer()
        .hover(card_hover(theme))
        .focus_visible(move |s| s.border_color(ring))
        .child(mod_thumbnail(&m.id, THUMBNAIL, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(17.0))
                                .font_weight(FontWeight::BOLD)
                                .child(m.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(60.0))
                                .truncate()
                                .text_size(px(13.0))
                                .text_color(theme.muted_foreground)
                                .child(t!("common.by_author", author = m.author).to_string()),
                        ),
                )
                .child(stats(m, theme).h(px(20.0)).overflow_hidden())
                .child(
                    div()
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_size(px(13.5))
                        .line_height(px(20.0))
                        .text_color(theme.foreground.opacity(0.8))
                        .child(m.description.clone()),
                )
                .child(
                    div()
                        .flex()
                        .mt_auto()
                        .gap(px(6.0))
                        .overflow_hidden()
                        .children(tags(m, theme)),
                ),
        )
}

/// Placeholder with the layout of [`mod_card`].
pub fn mod_card_skeleton(theme: &Theme) -> Div {
    card(theme)
        .flex()
        .items_center()
        .gap_4()
        .h(px(MOD_CARD_HEIGHT))
        .min_w_0()
        .p_4()
        .child(skeleton(theme).size(px(THUMBNAIL)).rounded(px(18.0)))
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_2()
                .child(skeleton(theme).w_1_2().h(px(15.0)))
                .child(skeleton(theme).w_1_4().h(px(11.0)))
                .child(skeleton(theme).mt_2().w_full().h(px(11.0)))
                .child(skeleton(theme).w_3_4().h(px(11.0))),
        )
}
