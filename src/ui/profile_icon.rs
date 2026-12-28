use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::PathBuf;

use crate::backend::api;
use crate::backend::services::profile_service::ProfileEntry;
use gpui_kit::component::avatar::Avatar;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};

/// Fallback glyph for an [`Avatar`] without an image. The avatar's own color
/// for it is the page background, which is unreadable on dark themes.
pub fn icon_placeholder(icon: IconName, cx: &App) -> Icon {
    Icon::new(icon).text_color(cx.theme().muted_foreground)
}

/// The profile's icon at `size` px: its custom image, the thumbnail of the mod
/// it borrows its icon from, or the default placeholder. Square rather than
/// round, and the placeholder also covers an image that fails to load.
pub fn profile_icon(profile: &ProfileEntry, size: f32, cx: &App) -> AnyElement {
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

    Avatar::new()
        .with_size(px(size))
        .rounded_md()
        .placeholder(icon_placeholder(IconName::Inbox, cx))
        .when_some(source, |this, source| this.src(source))
        .into_any_element()
}
