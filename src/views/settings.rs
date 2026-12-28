//! The settings page: every page of settings is described as data (see
//! [`Page`]), so the search box can filter across all of them.

mod installations;

use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, Entity, FontWeight, PathPromptOptions, Render,
    RenderOnce, Role, SharedString, Subscription, Window, div, prelude::*, px,
};
use log::warn;
use rust_i18n::t;

use super::{PAGE_PADDING, centered, muted, page_header};
use crate::backend::binary::BinaryArch;
use crate::backend::events::{self, BackendEvent};
use crate::backend::services::{
    bepinex_service::{self, BepInExTargetType},
    core_service::{self, AppSettings, GamePlatform, ReleaseChannel, ScrollbarVisibility},
};
#[cfg(unix)]
use crate::backend::services::{core_service::LinuxRunnerKind, finder_service};
use crate::settings as app_settings;
use crate::theme::{self, ActiveTheme as _};
use crate::ui::button::Button;
use crate::ui::controls::{Severity, card, empty_state, progress, switch, tag};
use crate::ui::icon::{Icon, IconName};
use crate::ui::input::{Input, InputEvent, TextInput};
use crate::ui::overlay::toast;
use crate::ui::scroll::ScrollArea;
use crate::ui::select::Select;
use crate::updater::{self, UpdateState};

const NAV_WIDTH: f32 = 170.0;

/// (locale code, native display name) pairs for the Settings → Appearance
/// language dropdown. Codes come from the locale files under `locales/`; a
/// code without an entry in `NAMES` is shown as-is.
fn language_options() -> Vec<(String, SharedString)> {
    const NAMES: &[(&str, &str)] = &[
        ("ar", "العربية"),
        ("en", "English"),
        ("nl", "Nederlands"),
        ("de", "Deutsch"),
        ("fr", "Français"),
        ("es", "Español"),
        ("pt-BR", "Português (Brasil)"),
        ("ru", "Русский"),
        ("ja", "日本語"),
        ("zh-CN", "简体中文"),
        ("zh-TW", "繁體中文"),
    ];
    rust_i18n::available_locales!()
        .into_iter()
        .map(|code| {
            let name = NAMES
                .iter()
                .find(|(known, _)| *known == code.as_ref())
                .map(|(_, name)| *name)
                .unwrap_or(code.as_ref())
                .to_string();
            (code.into_owned(), name.into())
        })
        .collect()
}

pub struct SettingsView {
    page: usize,
    search: Entity<TextInput>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<app_settings::SettingsGlobal>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<updater::UpdateGlobal>(|_, cx| cx.notify())
            .detach();

        // Refresh on cache state changes (download / clear).
        events::listen(cx, |_, event, cx| {
            if let BackendEvent::BepInExProgress(p) = event
                && matches!(p.target_type, BepInExTargetType::Cache)
            {
                cx.notify();
            }
        });

        let search = cx.new(|cx| TextInput::new(window, cx).placeholder(|| t!("settings.search")));
        cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if *event == InputEvent::Change {
                cx.notify();
            }
        })
        .detach();
        Self { page: 0, search }
    }
}

// ---------- the settings as data ----------

struct Page {
    title: SharedString,
    icon: IconName,
    groups: Vec<Group>,
}

#[derive(Default)]
struct Group {
    title: SharedString,
    description: SharedString,
    items: Vec<Item>,
}

struct Item {
    title: SharedString,
    description: SharedString,
    control: AnyElement,
    /// The control goes under the text instead of beside it: for anything as
    /// wide as a path.
    stacked: bool,
}

impl Page {
    fn new(title: impl Into<SharedString>, icon: IconName, groups: Vec<Group>) -> Self {
        Self {
            title: title.into(),
            icon,
            groups,
        }
    }
}

impl Group {
    fn new(title: impl Into<SharedString>, items: Vec<Item>) -> Self {
        Self {
            title: title.into(),
            items,
            ..Self::default()
        }
    }

    fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = text.into();
        self
    }

    /// The items matching a lowercase `query`: all of them if the group does.
    fn matching(mut self, query: &str) -> Option<Self> {
        if !self.title.to_lowercase().contains(query) {
            self.items.retain(|item| {
                item.title.to_lowercase().contains(query)
                    || item.description.to_lowercase().contains(query)
            });
        }
        (!self.items.is_empty()).then_some(self)
    }
}

impl Item {
    fn new(title: impl Into<SharedString>, control: impl IntoElement) -> Self {
        Self {
            title: title.into(),
            description: SharedString::default(),
            control: control.into_any_element(),
            stacked: false,
        }
    }

    fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = text.into();
        self
    }

    fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }
}

/// How to read and write one value of the settings.
struct Field<T: 'static> {
    get: fn(&AppSettings) -> &T,
    get_mut: fn(&mut AppSettings) -> &mut T,
}

impl<T> Clone for Field<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Field<T> {}

macro_rules! field {
    ($($path:tt)+) => {
        Field {
            get: |settings| &settings.$($path)+,
            get_mut: |settings| &mut settings.$($path)+,
        }
    };
}

fn toggle(
    id: &'static str,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    field: Field<bool>,
    cx: &App,
) -> Item {
    let title = title.into();
    let on = *(field.get)(app_settings::get(cx));
    let control = switch(id, title.clone(), on, false, cx, move |on, _, cx| {
        app_settings::update(cx, |s| *(field.get_mut)(s) = on)
    });
    Item::new(title, control).description(description)
}

/// Pick one of `options`. `after` runs once the choice is saved.
fn choice<T: Clone + PartialEq + 'static>(
    id: &'static str,
    title: impl Into<SharedString>,
    options: Vec<(T, SharedString)>,
    field: Field<T>,
    after: fn(&T, &mut App),
    cx: &App,
) -> Item {
    let title = title.into();
    let current = (field.get)(app_settings::get(cx));
    let selected = options.iter().position(|(value, _)| value == current);
    let (values, labels): (Vec<T>, Vec<SharedString>) = options.into_iter().unzip();
    let control = Select::new(id, title.clone(), labels, selected, move |ix, _, cx| {
        app_settings::update(cx, |s| *(field.get_mut)(s) = values[ix].clone());
        after(&values[ix], cx);
    });
    Item::new(title, control)
}

/// What a [`TextSetting`] holds, and so what its Browse button picks.
#[derive(Clone, Copy, PartialEq)]
enum TextKind {
    Folder,
    #[cfg_attr(not(unix), allow(dead_code))]
    File,
    Url,
}

fn text(
    id: &'static str,
    title: impl Into<SharedString>,
    kind: TextKind,
    field: Field<String>,
) -> Item {
    Item::new(title, TextSetting { id, kind, field }).stacked()
}

/// A text setting, saved on Enter or when the input loses focus.
#[derive(IntoElement)]
struct TextSetting {
    id: &'static str,
    kind: TextKind,
    field: Field<String>,
}

struct TextSettingState {
    input: Entity<TextInput>,
    /// The setting's value as last mirrored into `input`. Only a change to
    /// the setting itself (Browse, Auto-detect) overwrites the input, so a
    /// re-render mid-edit leaves the user's unsaved text alone.
    synced: String,
    _save: Subscription,
}

impl RenderOnce for TextSetting {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, kind, field } = self;
        let value = (field.get)(app_settings::get(cx)).clone();
        let initial = value.clone();
        let state = window.use_keyed_state(id, cx, move |window, cx| {
            let input = cx.new(|cx| TextInput::new(window, cx).with_value(initial.clone()));
            let _save = cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
                if *event == InputEvent::Change {
                    return;
                }
                let edited = input.read(cx).value().trim().to_string();
                if edited != *(field.get)(app_settings::get(cx)) {
                    app_settings::update(cx, |s| *(field.get_mut)(s) = edited);
                }
            });
            TextSettingState {
                input,
                synced: initial,
                _save,
            }
        });
        let input = state.read(cx).input.clone();
        if state.read(cx).synced != value {
            if input.read(cx).value() != value {
                input.update(cx, |input, cx| input.set_value(value.clone(), cx));
            }
            state.update(cx, |state, _| state.synced = value);
        }

        div()
            .flex()
            .gap_2()
            .w_full()
            .child(div().flex_1().min_w_0().child(Input::new(&input)))
            .children((kind != TextKind::Url).then(|| {
                Button::new((ElementId::from(id), "browse"))
                    .icon(IconName::FolderOpen)
                    .label(t!("settings.path.browse"))
                    .on_click(move |_, _, cx| browse(kind, field, cx))
            }))
    }
}

fn browse(kind: TextKind, field: Field<String>, cx: &mut App) {
    let folder = kind == TextKind::Folder;
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: !folder,
        directories: folder,
        multiple: false,
        prompt: Some(if folder {
            t!("settings.path.select_folder").into()
        } else {
            t!("settings.path.select_file").into()
        }),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        if let Some(path) = paths.into_iter().next() {
            let path = path.to_string_lossy().into_owned();
            cx.update(|cx| app_settings::update(cx, |s| *(field.get_mut)(s) = path));
        }
    })
    .detach();
}

// ---------- the pages ----------

fn game_page(cx: &App) -> Page {
    let platforms = GamePlatform::ALL
        .into_iter()
        .map(|p| (p, p.display_name().into()))
        .collect();
    let mut groups = vec![
        Group::new(
            t!("settings.group.installation"),
            vec![
                text(
                    "among-us",
                    t!("settings.among_us_path"),
                    TextKind::Folder,
                    field!(game.among_us_path),
                )
                .description(t!("settings.among_us_path_desc")),
                Item::new(
                    t!("settings.auto_detect"),
                    Button::new("detect-among-us")
                        .icon(IconName::Search)
                        .label(t!("settings.auto_detect_among_us"))
                        .on_click(|_, _, cx| detect_among_us(cx)),
                )
                .description(t!("settings.auto_detect_desc")),
            ],
        ),
        Group::new(
            t!("settings.group.platform"),
            vec![
                choice(
                    "platform",
                    t!("settings.game_platform"),
                    platforms,
                    field!(game.game_platform),
                    |_, _| {},
                    cx,
                )
                .description(t!("settings.game_platform_desc")),
                toggle(
                    "multiple-installations",
                    t!("settings.multiple_installations"),
                    t!("settings.multiple_installations_desc"),
                    field!(show_installation_controls),
                    cx,
                ),
            ],
        ),
    ];
    if app_settings::get(cx).show_installation_controls {
        groups.push(installations::group(cx));
    }
    Page::new(t!("settings.page.game"), IconName::Gamepad, groups)
}

fn launch_page(cx: &App) -> Page {
    let items = vec![
        toggle(
            "close-on-launch",
            t!("settings.close_on_launch"),
            t!("settings.close_on_launch_desc"),
            field!(close_on_launch),
            cx,
        ),
        toggle(
            "multi-instance",
            t!("settings.multi_instance"),
            t!("settings.multi_instance_desc"),
            field!(allow_multi_instance_launch),
            cx,
        ),
        toggle(
            "gc-fix",
            t!("settings.il2cpp_gc_fix"),
            t!("settings.il2cpp_gc_fix_desc"),
            field!(il2cpp_gc_fix),
            cx,
        ),
    ];
    Page::new(
        t!("settings.page.launch"),
        IconName::Rocket,
        vec![Group::new(t!("settings.group.behavior"), items)],
    )
}

fn appearance_page(cx: &App) -> Page {
    let themes = theme::theme_names(cx)
        .into_iter()
        .map(|name| (name.clone(), name.into()))
        .collect();
    let theme_buttons = div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(
            Button::new("open-themes-folder")
                .icon(IconName::FolderOpen)
                .label(t!("settings.open_themes_folder"))
                .on_click(|_, _, cx| open_folder(&theme::themes_dir(), cx)),
        )
        .child(
            Button::new("browse-themes")
                .icon(IconName::ExternalLink)
                .label(t!("settings.browse_themes"))
                .on_click(|_, _, cx| {
                    cx.open_url("https://github.com/longbridge/gpui-component/tree/main/themes")
                }),
        );
    let items = vec![
        choice(
            "language",
            t!("settings.language"),
            language_options(),
            field!(language),
            |language, cx| {
                rust_i18n::set_locale(language);
                cx.refresh_windows();
            },
            cx,
        )
        .description(t!("settings.language_desc")),
        choice(
            "theme",
            t!("settings.theme"),
            themes,
            field!(theme_name),
            |name, cx| theme::apply(cx, name),
            cx,
        ),
        Item::new(t!("settings.custom_themes"), theme_buttons)
            .description(t!("settings.theme_desc"))
            .stacked(),
        toggle(
            "stars",
            t!("settings.stars_background"),
            t!("settings.stars_background_desc"),
            field!(show_stars_background),
            cx,
        ),
        choice(
            "scrollbars",
            t!("settings.scrollbars"),
            vec![
                (
                    ScrollbarVisibility::Scrolling,
                    t!("settings.scrollbars_scrolling").into(),
                ),
                (
                    ScrollbarVisibility::Hover,
                    t!("settings.scrollbars_hover").into(),
                ),
                (
                    ScrollbarVisibility::Always,
                    t!("settings.scrollbars_always").into(),
                ),
            ],
            field!(scrollbar_visibility),
            |_, cx| cx.refresh_windows(),
            cx,
        )
        .description(t!("settings.scrollbars_desc")),
    ];
    Page::new(
        t!("settings.page.appearance"),
        IconName::Palette,
        vec![Group::new(t!("settings.group.theme"), items)],
    )
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Download and clear buttons for one BepInEx cache architecture.
fn cache_item(arch: BinaryArch, title: impl Into<SharedString>) -> Item {
    let size =
        core_service::get_bepinex_cache_path(arch).map(|path| bepinex_service::cache_size(&path));
    let status = match &size {
        Ok(Some(size)) => t!("settings.cache.cached", size = format_bytes(*size)),
        Ok(None) => t!("settings.cache.not_cached"),
        Err(_) => t!("settings.cache.path_unavailable"),
    };
    let present = matches!(size, Ok(Some(_)));
    let buttons = div()
        .flex()
        .gap_2()
        .children(present.then(|| {
            Button::new(("clear-cache", arch as usize))
                .danger()
                .icon(IconName::Trash)
                .label(t!("common.clear"))
                .on_click(move |_, _, cx| clear_bepinex_cache(arch, cx))
        }))
        .child(
            Button::new(("download-cache", arch as usize))
                .icon(IconName::Download)
                .label(t!("settings.cache.download"))
                .on_click(move |_, _, cx| download_bepinex_cache(arch, cx)),
        );
    Item::new(title, buttons).description(status)
}

fn bepinex_page(cx: &App) -> Page {
    let cache = Group::new(
        t!("settings.group.cache"),
        vec![
            toggle(
                "cache-bepinex",
                t!("settings.cache_downloads"),
                t!("settings.cache_downloads_desc"),
                field!(cache_bepinex),
                cx,
            ),
            cache_item(BinaryArch::X64, t!("settings.cache.x64")),
            cache_item(BinaryArch::X86, t!("settings.cache.x86")),
        ],
    );
    let urls = Group::new(
        t!("settings.group.download_urls"),
        vec![
            text(
                "bepinex-x64",
                t!("settings.bepinex_x64_url"),
                TextKind::Url,
                field!(bepinex_url_x64),
            ),
            text(
                "bepinex-x86",
                t!("settings.bepinex_x86_url"),
                TextKind::Url,
                field!(bepinex_url_x86),
            ),
        ],
    )
    .description(t!("settings.download_urls_desc"));
    Page::new(
        t!("settings.page.bepinex"),
        IconName::Puzzle,
        vec![cache, urls],
    )
}

#[cfg(unix)]
fn linux_page(cx: &App) -> Page {
    let auto_detect = Item::new(
        t!("settings.auto_detect"),
        Button::new("detect-linux-runtime")
            .icon(IconName::Search)
            .label(t!("settings.linux.auto_detect"))
            .on_click(|_, _, cx| detect_linux_runtime(cx)),
    )
    .description(t!("settings.linux.auto_detect_desc"));
    let runner = choice(
        "linux-runner",
        t!("settings.linux.runner"),
        vec![
            (LinuxRunnerKind::Steam, "Steam".into()),
            (LinuxRunnerKind::Proton, "Proton".into()),
            (LinuxRunnerKind::Wine, "Wine".into()),
        ],
        field!(game.linux_runner_kind),
        |_, _| {},
        cx,
    )
    .description(t!("settings.linux.runner_desc"));
    let runner_binary = || {
        text(
            "linux-runner-binary",
            t!("settings.linux.runner_binary"),
            TextKind::File,
            field!(game.linux_runner_binary),
        )
    };
    let proton_compat = || {
        text(
            "linux-proton-compat",
            t!("settings.linux.proton_compat"),
            TextKind::Folder,
            field!(game.linux_proton_compat_data_path),
        )
        .description(t!("settings.linux.proton_compat_desc"))
    };

    // Only show the fields the selected runner actually uses.
    let mut items = vec![auto_detect, runner];
    match app_settings::get(cx).game.linux_runner_kind {
        LinuxRunnerKind::Steam => items.push(proton_compat()),
        LinuxRunnerKind::Wine => items.extend([
            runner_binary(),
            text(
                "linux-wine-prefix",
                t!("settings.linux.wine_prefix"),
                TextKind::Folder,
                field!(game.linux_wine_prefix),
            ),
            text(
                "linux-wine-region-info",
                t!("settings.linux.region_info_path"),
                TextKind::File,
                field!(linux_wine_region_info_path),
            )
            .description(t!("settings.linux.region_info_desc")),
        ]),
        LinuxRunnerKind::Proton => items.extend([
            runner_binary(),
            proton_compat(),
            toggle(
                "steam-run",
                t!("settings.linux.steam_run"),
                t!("settings.linux.steam_run_desc"),
                field!(game.linux_proton_use_steam_run),
                cx,
            ),
        ]),
    }
    Page::new(
        t!("settings.page.linux"),
        IconName::Terminal,
        vec![Group::new(t!("settings.group.runner"), items)],
    )
}

fn about_page(cx: &App) -> Page {
    let version = concat!("v", env!("CARGO_PKG_VERSION"));
    let links = div()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(
            Button::new("about-view-source")
                .icon(IconName::Github)
                .label(t!("settings.view_source"))
                .on_click(|_, _, cx| cx.open_url("https://github.com/All-Of-Us-Mods/Starlight-PC")),
        )
        .child(
            Button::new("about-license")
                .icon(IconName::BookOpen)
                .label(t!("settings.license"))
                .on_click(|_, _, cx| cx.open_url("https://www.gnu.org/licenses/gpl-3.0.html")),
        )
        .child(
            Button::new("about-open-data")
                .icon(IconName::FolderOpen)
                .label(t!("settings.open_data_folder"))
                .on_click(|_, _, cx| open_data_folder(cx)),
        );
    let mut groups = vec![Group::new(
        "",
        vec![
            Item::new("Starlight PC", tag(version, cx.theme().primary, cx.theme()))
                .description("© 2026 All Of Us Mods"),
            Item::new("", links).stacked(),
        ],
    )];
    // Only Windows can install an update in place (see `update_service`).
    if cfg!(windows) {
        groups.push(Group::new(
            t!("settings.group.updates"),
            vec![
                choice(
                    "release-channel",
                    t!("settings.release_channel"),
                    vec![
                        (ReleaseChannel::Stable, t!("settings.channel_stable").into()),
                        (
                            ReleaseChannel::Nightly,
                            t!("settings.channel_nightly").into(),
                        ),
                    ],
                    field!(release_channel),
                    |_, _| {},
                    cx,
                )
                .description(t!("settings.release_channel_desc")),
                Item::new(t!("settings.check_for_updates"), update_controls(cx))
                    .description(update_status(updater::state(cx))),
            ],
        ));
    }
    Page::new(t!("settings.page.about"), IconName::Info, groups)
}

/// The updater's current phase, as the description under "Check for updates".
fn update_status(state: &UpdateState) -> String {
    match state {
        UpdateState::Idle => t!("settings.check_for_updates_desc").to_string(),
        UpdateState::Checking => t!("update.checking").to_string(),
        UpdateState::UpToDate => t!("update.up_to_date").to_string(),
        UpdateState::Available(info) => t!("update.available", version = info.version).to_string(),
        UpdateState::Downloading { info, percent } => {
            let status = t!("update.downloading", version = info.version);
            match percent {
                Some(percent) => format!("{status} · {percent}%"),
                None => status.to_string(),
            }
        }
        UpdateState::Failed {
            error,
            update: Some(_),
        } => t!("update.failed", error = error).to_string(),
        UpdateState::Failed {
            error,
            update: None,
        } => t!("update.check_failed", error = error).to_string(),
    }
}

/// The action for the updater's current phase: check (or retry the check),
/// install (or retry the install), or the download in progress.
fn update_controls(cx: &App) -> AnyElement {
    match updater::state(cx) {
        UpdateState::Available(info)
        | UpdateState::Failed {
            update: Some(info), ..
        } => updater::install_button(info.clone(), cx).into_any_element(),
        UpdateState::Downloading { info, percent } => div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(120.0)).child(progress(
                "update-progress",
                percent.map(f32::from),
                cx.theme(),
            )))
            .child(updater::install_button(info.clone(), cx))
            .into_any_element(),
        state => Button::new("check-for-updates")
            .icon(IconName::Download)
            .label(t!("settings.check_now"))
            .loading(matches!(state, UpdateState::Checking))
            .on_click(|_, _, cx| updater::check(cx))
            .into_any_element(),
    }
}

// ---------- action handlers (Detect / Cache / Clear) ----------

#[cfg(unix)]
fn detect_linux_runtime(cx: &mut App) {
    let among_us_path = app_settings::get(cx).game.among_us_path.clone();
    let path_arg = (!among_us_path.trim().is_empty()).then_some(among_us_path);
    let detection = cx
        .background_executor()
        .spawn(async move { finder_service::detect_linux_runner(path_arg) });
    cx.spawn(async move |cx| {
        let detection = detection.await;
        cx.update(|cx| match detection {
            Ok(detection) => {
                app_settings::update(cx, |s| {
                    s.game.linux_runner_kind = detection.runner_kind;
                    s.game.linux_runner_binary = detection.runner_binary.unwrap_or_default();
                    s.game.linux_wine_prefix = detection.wine_prefix.unwrap_or_default();
                    s.game.linux_proton_compat_data_path =
                        detection.proton_compat_data_path.unwrap_or_default();
                    s.game.linux_proton_steam_client_path =
                        detection.proton_steam_client_path.unwrap_or_default();
                    s.game.linux_proton_use_steam_run = detection.proton_use_steam_run;
                });
                toast(Severity::Success, t!("settings.linux.detected"), cx);
            }
            Err(e) => {
                warn!("detect_linux_runner failed: {e}");
                toast(
                    Severity::Error,
                    t!("settings.detection_failed", error = e),
                    cx,
                );
            }
        });
    })
    .detach();
}

fn detect_among_us(cx: &mut App) {
    let detection = app_settings::detect_among_us(cx);
    cx.spawn(async move |cx| {
        let detection = detection.await;
        cx.update(|cx| match detection {
            Ok(Some((path, store))) => {
                let message = match store {
                    Some(p) => t!(
                        "settings.detected_store",
                        store = p.display_name(),
                        path = path
                    ),
                    None => t!("settings.detected", path = path),
                };
                toast(Severity::Success, message, cx);
            }
            Ok(None) => toast(Severity::Warning, t!("settings.not_detected"), cx),
            Err(e) => {
                warn!("detect_among_us failed: {e}");
                toast(
                    Severity::Error,
                    t!("settings.detection_failed", error = e),
                    cx,
                );
            }
        });
    })
    .detach();
}

fn download_bepinex_cache(arch: BinaryArch, cx: &mut App) {
    let url = app_settings::get(cx).bepinex_url(arch).to_string();
    let cache_path = match core_service::get_bepinex_cache_path(arch) {
        Ok(path) => path,
        Err(e) => {
            return toast(
                Severity::Error,
                t!("settings.cache.path_error", error = e),
                cx,
            );
        }
    };
    let download = cx.background_executor().spawn(async move {
        bepinex_service::download_bepinex_to_cache(url, cache_path, arch.as_str().to_string())
    });
    cx.spawn(async move |cx| {
        let result = download.await;
        cx.update(|cx| match result {
            Ok(()) => toast(
                Severity::Success,
                t!("settings.cache.downloaded", arch = arch.as_str()),
                cx,
            ),
            Err(e) => {
                warn!("BepInEx cache download ({}) failed: {e}", arch.as_str());
                toast(
                    Severity::Error,
                    t!(
                        "settings.cache.download_failed",
                        arch = arch.as_str(),
                        error = e
                    ),
                    cx,
                );
            }
        });
    })
    .detach();
}

fn clear_bepinex_cache(arch: BinaryArch, cx: &mut App) {
    let path = match core_service::get_bepinex_cache_path(arch) {
        Ok(path) => path,
        Err(e) => {
            return toast(
                Severity::Error,
                t!("settings.cache.path_error", error = e),
                cx,
            );
        }
    };
    let cleared = cx
        .background_executor()
        .spawn(async move { bepinex_service::clear_cache(path, arch.as_str().to_string()) });
    cx.spawn(async move |cx| {
        let cleared = cleared.await;
        cx.update(|cx| match cleared {
            Ok(()) => toast(
                Severity::Success,
                t!("settings.cache.cleared", arch = arch.as_str()),
                cx,
            ),
            Err(e) => {
                warn!("clear_bepinex_cache failed: {e}");
                toast(
                    Severity::Error,
                    t!("settings.cache.clear_failed", error = e),
                    cx,
                );
            }
        });
    })
    .detach();
}

/// Open the app's data directory (settings, profiles, logs) in the platform
/// file manager — the folder support asks users to look in.
fn open_data_folder(cx: &App) {
    let Ok(dir) = crate::backend::directories::app_data_dir() else {
        return;
    };
    open_folder(&dir, cx);
}

/// Open `dir` in the platform file manager, creating it first if needed.
fn open_folder(dir: &std::path::Path, cx: &App) {
    let _ = std::fs::create_dir_all(dir);
    cx.open_with_system(dir);
}

// ---------- view ----------

fn render_group(group: Group, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let rows = group.items.into_iter().enumerate().map(|(ix, item)| {
        let text = div()
            .min_w_0()
            .when(!item.title.is_empty(), |el| {
                el.child(div().font_weight(FontWeight::MEDIUM).child(item.title))
            })
            .when(!item.description.is_empty(), |el| {
                el.child(muted(item.description, theme))
            });
        div()
            .flex()
            .px_4()
            .py(px(14.0))
            .when(ix > 0, |el| el.border_t_1().border_color(theme.border))
            .map(|el| {
                if item.stacked {
                    el.flex_col().gap(px(10.0)).child(text)
                } else {
                    el.items_center().gap_6().child(text.flex_1())
                }
            })
            .child(item.control)
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .when(!group.title.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(17.0))
                    .font_weight(FontWeight::BOLD)
                    .child(group.title),
            )
        })
        .when(!group.description.is_empty(), |el| {
            el.child(muted(group.description, theme))
        })
        .child(card(theme).mt_1().children(rows))
        .into_any_element()
}

impl SettingsView {
    fn render_nav(&self, pages: &[Page], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let items = pages.iter().enumerate().map(|(ix, page)| {
            let active = ix == self.page && self.search.read(cx).value().trim().is_empty();
            let (fg, ring, hover) = (theme.foreground, theme.ring, theme.hover.opacity(0.6));
            div()
                .id(("settings-page", ix))
                .role(Role::Tab)
                .aria_label(page.title.clone())
                .aria_selected(active)
                .tab_index(0)
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(10.0))
                .h(px(36.0))
                .px_3()
                .rounded_full()
                .border_1()
                .border_color(gpui::transparent_black())
                .map(|el| {
                    if active {
                        el.bg(theme.secondary).font_weight(FontWeight::MEDIUM)
                    } else {
                        el.text_color(theme.muted_foreground)
                    }
                })
                .hover(move |s| {
                    if active {
                        s
                    } else {
                        s.bg(hover).text_color(fg)
                    }
                })
                .focus_visible(move |s| s.border_color(ring))
                .child(Icon::new(page.icon).color(if active {
                    theme.primary
                } else {
                    theme.muted_foreground
                }))
                .child(div().min_w_0().truncate().child(page.title.clone()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.page = ix;
                    this.search
                        .update(cx, |search, cx| search.set_value("", cx));
                    cx.notify();
                }))
        });
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_1()
            .w(px(NAV_WIDTH))
            .child(
                div()
                    .pb_2()
                    .child(Input::new(&self.search).icon(IconName::Search)),
            )
            .children(items)
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = vec![
            game_page(cx),
            launch_page(cx),
            appearance_page(cx),
            bepinex_page(cx),
            #[cfg(unix)]
            linux_page(cx),
            about_page(cx),
        ];
        let nav = self.render_nav(&pages, cx);

        let query = self.search.read(cx).value().trim().to_lowercase();
        let (scroll_id, groups): (_, Vec<Group>) = if query.is_empty() {
            let page = pages.into_iter().nth(self.page);
            (self.page, page.map(|page| page.groups).unwrap_or_default())
        } else {
            let groups = pages.into_iter().flat_map(|page| page.groups);
            (
                usize::MAX,
                groups.filter_map(|group| group.matching(&query)).collect(),
            )
        };
        let content = if groups.is_empty() {
            vec![
                empty_state(IconName::Search, t!("settings.no_results"), cx.theme())
                    .into_any_element(),
            ]
        } else {
            groups
                .into_iter()
                .map(|group| render_group(group, cx))
                .collect()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                centered(page_header(t!("nav.settings")))
                    .pt(px(28.0))
                    .pb(px(18.0)),
            )
            .child(
                centered(div()).flex().flex_1().min_h_0().child(nav).child(
                    div().flex_1().min_w_0().h_full().child(
                        // Its own scroll position per page.
                        ScrollArea::fill(("settings-content", scroll_id))
                            .pl_6()
                            .pb(px(PAGE_PADDING))
                            .gap(px(26.0))
                            .children(content),
                    ),
                ),
            )
    }
}
