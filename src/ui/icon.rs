//! The app's icons and the asset source that embeds them. All but the star
//! are from Lucide (see `assets/icons/LICENSE-LUCIDE`).

use std::borrow::Cow;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, App, AssetSource, Hsla, IntoElement, Pixels, RenderOnce, Result,
    SharedString, Styled as _, Transformation, Window, percentage, px, svg,
};

macro_rules! icons {
    ($($(#[$attr:meta])* $name:ident => $file:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum IconName { $($(#[$attr])* $name,)* }

        impl IconName {
            pub fn path(self) -> SharedString {
                match self {
                    $(Self::$name => concat!("icons/", $file, ".svg"),)*
                }
                .into()
            }
        }

        const ASSETS: &[(&str, &[u8])] = &[(LOGO, include_bytes!("../../assets/logo.png")), $((
            concat!("icons/", $file, ".svg"),
            include_bytes!(concat!("../../assets/icons/", $file, ".svg")),
        ),)*];
    };
}

/// The app's logo, for an `img`.
pub const LOGO: &str = "logo.png";

icons! {
    Archive => "archive",
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    BookOpen => "book-open",
    Check => "check",
    ChevronDown => "chevron-down",
    CircleCheck => "circle-check",
    CircleX => "circle-x",
    Clock => "clock",
    Close => "x",
    Compass => "compass",
    Copy => "copy",
    Download => "download",
    ExternalLink => "external-link",
    FolderOpen => "folder-open",
    Gamepad => "gamepad-2",
    Github => "github",
    Globe => "globe",
    Heart => "heart",
    Info => "info",
    Library => "library",
    Link => "link",
    Loader => "loader-circle",
    Newspaper => "newspaper",
    Package => "package",
    Palette => "palette",
    Pencil => "pencil",
    Play => "play",
    Plus => "plus",
    Puzzle => "puzzle",
    Rocket => "rocket",
    Search => "search",
    Settings => "settings",
    Starlight => "starlight",
    Stop => "square",
    #[cfg_attr(not(unix), allow(dead_code))] // The Linux settings' icon.
    Terminal => "terminal",
    Trash => "trash",
    TriangleAlert => "triangle-alert",
    WindowClose => "window-close",
    WindowMaximize => "window-maximize",
    WindowMinimize => "window-minimize",
    WindowRestore => "window-restore",
}

/// An icon in the surrounding text color unless given its own.
#[derive(IntoElement)]
pub struct Icon {
    name: IconName,
    size: Pixels,
    color: Option<Hsla>,
}

impl Icon {
    pub fn new(name: IconName) -> Self {
        Self {
            name,
            size: px(16.0),
            color: None,
        }
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = px(size);
        self
    }

    pub fn color(mut self, color: impl Into<Hsla>) -> Self {
        self.color = Some(color.into());
        self
    }
}

impl RenderOnce for Icon {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        svg()
            .path(self.name.path())
            .flex_none()
            .size(self.size)
            .text_color(self.color.unwrap_or(window.text_style().color))
    }
}

/// A spinning loader in the surrounding text color.
#[derive(IntoElement)]
pub struct Spinner {
    size: Pixels,
}

impl Spinner {
    pub fn new(size: f32) -> Self {
        Self { size: px(size) }
    }
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        svg()
            .path(IconName::Loader.path())
            .flex_none()
            .size(self.size)
            .text_color(window.text_style().color)
            .with_animation(
                "spinner",
                Animation::new(Duration::from_millis(900)).repeat(),
                |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
            )
    }
}

#[derive(Clone)]
pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}
