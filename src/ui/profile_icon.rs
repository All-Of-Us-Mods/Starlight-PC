use std::path::PathBuf;

use gpui::{
    App, ImageSource, IntoElement, ObjectFit, Pixels, SharedString, div, hsla, img, prelude::*, px,
    white,
};

use super::icon::{Icon, IconName};
use crate::backend::api;
use crate::backend::services::profile_service::ProfileEntry;
use crate::theme::ActiveTheme as _;

/// A rounded square image, or `placeholder` without one or while it can't be
/// shown.
pub fn thumbnail(
    source: Option<ImageSource>,
    placeholder: IconName,
    size: f32,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (muted, bg) = (theme.muted_foreground, theme.hover);
    let radius = radius(size);
    let fallback = move || {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(placeholder).size(size * 0.46).color(muted))
            .into_any_element()
    };
    div()
        .flex_none()
        .size(px(size))
        .rounded(radius)
        .bg(bg)
        .child(match source {
            Some(source) => img(source)
                .size_full()
                .rounded(radius)
                .object_fit(ObjectFit::Cover)
                .with_fallback(fallback)
                .into_any_element(),
            None => fallback(),
        })
}

pub fn mod_thumbnail(mod_id: &str, size: f32, cx: &App) -> impl IntoElement + use<> {
    let url = SharedString::from(api::mod_thumbnail_url(mod_id));
    thumbnail(Some(url.into()), IconName::Puzzle, size, cx)
}

/// The profile's icon at `size` px: its custom image, the thumbnail of the mod
/// it borrows its icon from, or the default placeholder.
pub fn profile_icon(profile: &ProfileEntry, size: f32, cx: &App) -> impl IntoElement + use<> {
    let source: Option<ImageSource> = match profile.icon_mode.as_deref() {
        Some("custom") => profile
            .custom_icon_extension
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|ext| {
                PathBuf::from(&profile.path)
                    .join(format!("icon{ext}"))
                    .into()
            }),
        Some("mod") => profile
            .icon_mod_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|mod_id| api::mod_thumbnail_url(mod_id).into()),
        _ => None,
    };
    match source {
        Some(source) => thumbnail(Some(source), IconName::Package, size, cx).into_any_element(),
        None => default_icon(&profile.id, size).into_any_element(),
    }
}

/// A tile in a color of the profile's own, so profiles without an image can
/// be told apart at a glance.
fn default_icon(profile_id: &str, size: f32) -> impl IntoElement + use<> {
    let sum = profile_id.bytes().fold(0u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(byte.into())
    });
    let hue = (sum % 12) as f32 / 12.0;
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(radius(size))
        .bg(hsla(hue, 0.4, 0.42, 1.0))
        .child(
            Icon::new(IconName::Package)
                .size(size * 0.46)
                .color(white().opacity(0.92)),
        )
}

fn radius(size: f32) -> Pixels {
    px((size * 0.18).clamp(5.0, 14.0))
}
