//! Colors and fonts, resolved from JSON theme files.
//!
//! Themes live in `{app_data}/themes` as `ThemeSet` JSON: the format
//! gpui-component themes use, so any of those can be dropped in. Only the keys
//! this app paints with are read (see [`Theme::resolve`]). The bundled
//! Starlight palettes are compiled in and also written there as examples; the
//! folder is re-read whenever the window comes back into focus, so an edited
//! file applies on switching back to the app.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use gpui::{App, Global, Hsla, Rgba, SharedString, black, rgb, white};
use log::warn;
use serde::Deserialize;

/// Starlight's own themes, written into the themes directory on startup.
const BUNDLED_THEMES: &str = include_str!("../assets/themes/starlight.json");
const BUNDLED_FILE_NAME: &str = "starlight.json";

/// Theme applied when settings name a theme that isn't installed.
pub const DEFAULT_THEME_NAME: &str = "Starlight Zinc";

/// Starlight's brand amber: the starfield, whatever the
/// theme.
pub const BRAND_AMBER: u32 = 0xffc107;

// Bundled with the app (see [`init`]) so it looks the same on every platform.
const FONT: &str = "Raleway";
const MONO_FONT: &str = "JetBrains Mono";

#[derive(Clone)]
pub struct Theme {
    pub background: Hsla,
    pub foreground: Hsla,
    pub muted_foreground: Hsla,
    /// Cards and grouped rows.
    pub card: Hsla,
    /// Hovered cards and rows; also placeholders and switch tracks.
    pub hover: Hsla,
    pub popover: Hsla,
    pub border: Hsla,
    /// Inputs and dropdowns.
    pub input: Hsla,
    /// Buttons.
    pub secondary: Hsla,
    pub secondary_hover: Hsla,
    pub ring: Hsla,
    pub selection: Hsla,
    pub primary: Hsla,
    pub primary_hover: Hsla,
    pub primary_foreground: Hsla,
    pub danger: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub info: Hsla,
    pub scrollbar: Hsla,
    pub font: SharedString,
    pub mono_font: SharedString,
}

impl Global for Theme {}

pub trait ActiveTheme {
    fn theme(&self) -> &Theme;
}

impl ActiveTheme for App {
    fn theme(&self) -> &Theme {
        self.global::<Theme>()
    }
}

#[derive(Deserialize)]
struct ThemeSet {
    themes: Vec<ThemeConfig>,
}

/// Unknown fields (syntax highlighting, shadows, …) are ignored.
#[derive(Clone, Deserialize)]
struct ThemeConfig {
    name: String,
    #[serde(default)]
    mode: Mode,
    #[serde(rename = "font.family")]
    font: Option<SharedString>,
    #[serde(rename = "mono_font.family")]
    mono_font: Option<SharedString>,
    #[serde(default)]
    colors: HashMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Light,
    #[default]
    Dark,
}

/// Every installed theme by name.
struct Registry(BTreeMap<String, ThemeConfig>);

impl Global for Registry {}

/// `a` with `amount` (0–1) of `b` mixed in.
pub fn mix(a: Hsla, b: Hsla, amount: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let lerp = |x: f32, y: f32| x + (y - x) * amount;
    Rgba {
        r: lerp(a.r, b.r),
        g: lerp(a.g, b.g),
        b: lerp(a.b, b.b),
        a: lerp(a.a, b.a),
    }
    .into()
}

/// A theme color: hex, `black`/`white`/`transparent`, or a gradient, of which
/// the first hex stop is used.
fn parse_color(value: &str) -> Option<Hsla> {
    let value = value.trim();
    match value {
        "black" => return Some(black()),
        "white" => return Some(white()),
        "transparent" => return Some(gpui::transparent_black()),
        _ => {}
    }
    let hex = &value[value.find('#')?..];
    let end = hex[1..]
        .find(|c: char| !c.is_ascii_hexdigit())
        .map_or(hex.len(), |ix| ix + 1);
    Rgba::try_from(&hex[..end]).ok().map(Into::into)
}

impl Theme {
    fn resolve(config: &ThemeConfig) -> Self {
        let dark = config.mode == Mode::Dark;
        let pick = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| config.colors.get(*key)?.as_str().and_then(parse_color))
        };
        // Fully transparent means "whatever is behind", i.e. not set.
        let opaque = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| pick(&[key]).filter(|c| c.a > 0.5))
        };

        let background = opaque(&["background"])
            .unwrap_or_else(|| if dark { rgb(0x101116).into() } else { white() });
        let foreground =
            pick(&["foreground"]).unwrap_or_else(|| if dark { white() } else { black() });
        let raised = |amount| mix(background, foreground, amount);

        let card = opaque(&["group_box.background", "secondary.background"])
            .unwrap_or_else(|| raised(0.04));
        let primary = pick(&["primary.background"]).unwrap_or_else(|| rgb(BRAND_AMBER).into());
        let border = pick(&["border"]).unwrap_or_else(|| raised(0.12));
        let muted_foreground = pick(&["muted.foreground"]).unwrap_or_else(|| raised(0.6));

        Self {
            background,
            foreground,
            muted_foreground,
            card,
            hover: opaque(&["accent.background", "secondary.hover.background"])
                .unwrap_or_else(|| raised(0.09)),
            popover: opaque(&["popover.background"]).unwrap_or(card),
            border,
            input: raised(0.1),
            secondary: raised(0.13),
            secondary_hover: raised(0.19),
            ring: pick(&["ring"]).unwrap_or(primary),
            selection: pick(&["selection.background"]).unwrap_or(primary.opacity(0.3)),
            primary,
            primary_hover: pick(&["primary.hover.background"])
                .unwrap_or_else(|| mix(primary, foreground, 0.15)),
            primary_foreground: pick(&["primary.foreground"]).unwrap_or(background),
            danger: pick(&["danger.background", "base.red"])
                .unwrap_or_else(|| rgb(0xe5484d).into()),
            success: pick(&["success.background", "base.green"])
                .unwrap_or_else(|| rgb(0x30a46c).into()),
            warning: pick(&["warning.background", "base.yellow"])
                .unwrap_or_else(|| rgb(0xf5a04a).into()),
            info: pick(&["info.background", "base.blue"]).unwrap_or_else(|| rgb(0x6ea8fe).into()),
            scrollbar: opaque(&["scrollbar.thumb.background"]).unwrap_or_else(|| raised(0.25)),
            font: config.font.clone().unwrap_or(FONT.into()),
            mono_font: config.mono_font.clone().unwrap_or(MONO_FONT.into()),
        }
    }
}

/// Where user theme files live.
pub fn themes_dir() -> PathBuf {
    crate::backend::directories::app_data_dir()
        .unwrap_or_default()
        .join("themes")
}

/// Write the bundled themes into `dir`, overwriting the previous copy so app
/// updates ship palette fixes.
fn install_bundled_themes(dir: &Path) {
    if let Err(e) = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(dir.join(BUNDLED_FILE_NAME), BUNDLED_THEMES))
    {
        warn!("failed to install themes into {}: {e}", dir.display());
    }
}

/// The bundled themes plus everything in `dir`; a file that doesn't parse is
/// skipped with a warning.
fn load_themes(dir: &Path) -> BTreeMap<String, ThemeConfig> {
    let mut themes = BTreeMap::new();
    let mut add = |source: &str, json: &str| match serde_json::from_str::<ThemeSet>(json) {
        Ok(set) => themes.extend(set.themes.into_iter().map(|t| (t.name.clone(), t))),
        Err(e) => warn!("skipping theme file {source}: {e}"),
    };
    add(BUNDLED_FILE_NAME, BUNDLED_THEMES);
    for path in std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
    {
        match std::fs::read_to_string(&path) {
            Ok(json) => add(&path.display().to_string(), &json),
            Err(e) => warn!("failed to read {}: {e}", path.display()),
        }
    }
    themes
}

pub fn init(cx: &mut App) {
    let fonts = [
        &include_bytes!("../assets/fonts/Raleway-Regular.ttf")[..],
        include_bytes!("../assets/fonts/Raleway-Medium.ttf"),
        include_bytes!("../assets/fonts/Raleway-SemiBold.ttf"),
        include_bytes!("../assets/fonts/Raleway-Bold.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    ];
    if let Err(e) = cx
        .text_system()
        .add_fonts(fonts.into_iter().map(Into::into).collect())
    {
        warn!("failed to load the bundled fonts: {e}");
    }
    install_bundled_themes(&themes_dir());
    reload(cx);
}

/// Re-read the themes directory and re-apply the selected theme.
pub fn reload(cx: &mut App) {
    cx.set_global(Registry(load_themes(&themes_dir())));
    let name = crate::settings::get(cx).theme_name.clone();
    apply(cx, &name);
}

/// Names of every installed theme, sorted.
pub fn theme_names(cx: &App) -> Vec<String> {
    let themes = &cx.global::<Registry>().0;
    themes.keys().cloned().collect()
}

/// Make `name` the active theme, or the default when it isn't installed.
pub fn apply(cx: &mut App, name: &str) {
    let themes = &cx.global::<Registry>().0;
    if let Some(config) = themes
        .get(name.trim())
        .or_else(|| themes.get(DEFAULT_THEME_NAME))
    {
        let theme = Theme::resolve(config);
        cx.set_global(theme);
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_themes_parse_and_include_the_default() {
        let set: ThemeSet = serde_json::from_str(BUNDLED_THEMES).expect("bundled themes parse");
        assert!(set.themes.iter().any(|t| t.name == DEFAULT_THEME_NAME));
        for theme in &set.themes {
            assert!(theme.mode == Mode::Dark, "{}", theme.name);
            for key in ["background", "foreground", "primary.background"] {
                let color = theme.colors.get(key).and_then(|v| v.as_str());
                assert!(
                    color.and_then(parse_color).is_some(),
                    "{} is missing {key}",
                    theme.name
                );
            }
        }
    }

    #[test]
    fn colors_parse_in_every_supported_form() {
        assert_eq!(parse_color("#ffffff"), Some(white()));
        assert_eq!(parse_color("#00000080").map(|c| c.a > 0.4), Some(true));
        assert_eq!(
            parse_color("linear-gradient(180deg, #FFFFFF, #F8FAFC)"),
            Some(white())
        );
        assert_eq!(parse_color("red-600"), None);
        assert_eq!(parse_color("#zz"), None);
    }

    /// A gpui-component theme sets few of the keys, and some transparent.
    #[test]
    fn sparse_themes_fall_back_to_readable_colors() {
        let config: ThemeConfig = serde_json::from_str(
            r##"{"name": "Sparse", "mode": "light",
                 "colors": {"background": "#ffffff", "sidebar.background": "#00000000"}}"##,
        )
        .unwrap();
        let theme = Theme::resolve(&config);
        assert_eq!(theme.foreground, black());
        for surface in [theme.card, theme.input, theme.secondary] {
            assert_eq!(surface.a, 1.0);
            assert!(surface.l < theme.background.l);
        }
    }
}
