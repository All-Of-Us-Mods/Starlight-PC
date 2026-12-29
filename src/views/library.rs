use gpui::{
    AnyElement, ClickEvent, Context, EventEmitter, ExternalPaths, Focusable as _, FontWeight,
    PathPromptOptions, Render, Role, Window, div, prelude::*, px,
};
use log::warn;
use rust_i18n::t;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::{GRID_GAP, columns, gutter, muted, page, page_header, with_width};
use crate::backend::events::{self, BackendEvent};
use crate::backend::services::launch_service;
use crate::backend::services::profile_service::{self, BepInExStatus, ProfileEntry, ZipOp};
use crate::backend::state::game_runtime;
use crate::backend::state::mod_catalog_cache;
use crate::settings as app_settings;
use crate::theme::{ActiveTheme as _, Theme};
use crate::ui::button::Button;
use crate::ui::controls::{
    Alert, Severity, card, card_hover, empty_state, progress, pulsing, skeleton, tag,
};
use crate::ui::file_drop::DroppedFiles;
use crate::ui::format;
use crate::ui::icon::IconName;
use crate::ui::input::{Input, TextInput};
use crate::ui::overlay::{close_dialog, open_dialog};
use crate::ui::profile_icon::profile_icon;

const PROFILE_CARD_MIN_WIDTH: f32 = 320.0;
const PROFILE_ICON: f32 = 80.0;

#[derive(Clone, Debug)]
pub enum LibraryEvent {
    Open(String),
    /// The "game path not configured" banner asks to open the Settings tab.
    OpenSettings,
}

impl EventEmitter<LibraryEvent> for LibraryView {}

pub struct LibraryView {
    state: LoadState,
    error: Option<String>,
    running_count: usize,
    /// 0–100 while a profile import is running; `None` otherwise.
    import_progress: Option<f64>,
    /// Bumped per profile-list load. Concurrent work (a mixed drop installs a
    /// plugin and imports an archive at once) refreshes more than once, and the
    /// reads can finish out of order — a load only applies if it's still the
    /// newest one, so an older snapshot can't hide a just-imported profile.
    load_generation: u64,
    /// Latest catalog release per mod id, shared with profile detail views.
    latest_mod_versions: HashMap<String, String>,
}

enum LoadState {
    Loading,
    Loaded(Vec<ProfileEntry>),
    Failed(String),
}

impl LibraryView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = game_runtime::current_state();
        let mut view = Self {
            state: LoadState::Loading,
            error: None,
            running_count: initial.running_count,
            import_progress: None,
            load_generation: 0,
            latest_mod_versions: mod_catalog_cache::cached_latest_versions(),
        };
        view.load_profiles(cx);

        // The setup banner reads the settings global — re-render when the
        // path gets configured (auto-detect or manually in Settings).
        cx.observe_global::<crate::settings::SettingsGlobal>(|_, cx| cx.notify())
            .detach();

        events::listen(cx, |this, event, cx| match event {
            BackendEvent::GameStateChanged(payload) => {
                this.running_count = payload.running_count;
                cx.notify();
            }
            BackendEvent::ZipProgress(p) if matches!(p.op, ZipOp::Import) => {
                this.import_progress = Some(p.progress);
                cx.notify();
            }
            // Reload in place: a launch or a game exit shouldn't flash the
            // list back to skeletons.
            BackendEvent::ProfileChanged(_) => this.load_profiles(cx),
            _ => {}
        });

        view
    }

    /// Fetch profiles on the background executor and replace `state`. They
    /// arrive already sorted (last launched first) from `get_profiles`.
    fn load_profiles(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { profile_service::get_profiles() })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A load started after this one has a fresher snapshot; drop
                // ours rather than overwriting it.
                if generation != this.load_generation {
                    return;
                }
                this.state = match result {
                    Ok(profiles) => LoadState::Loaded(profiles),
                    Err(e) => {
                        warn!("Failed to load profiles: {e}");
                        LoadState::Failed(e.to_string())
                    }
                };
                cx.notify();
                this.fetch_latest_mod_versions(cx);
            });
        })
        .detach();
    }

    /// Populate the profile-card update summaries without blocking the initial
    /// Library render. The process cache makes duplicate mods across profiles a
    /// single lookup for the app session.
    fn fetch_latest_mod_versions(&self, cx: &mut Context<Self>) {
        let LoadState::Loaded(profiles) = &self.state else {
            return;
        };
        let mod_ids: HashSet<String> = profiles
            .iter()
            .flat_map(|profile| &profile.mods)
            .filter(|installed| installed.enabled)
            .map(|installed| installed.mod_id.clone())
            .collect();
        if mod_ids.is_empty() {
            return;
        }

        cx.spawn(async move |this, cx| {
            let tasks: Vec<_> = mod_ids
                .into_iter()
                .map(|mod_id| {
                    let id_for_fetch = mod_id.clone();
                    let task = cx.background_executor().spawn(async move {
                        mod_catalog_cache::fetch_latest_version(&id_for_fetch)
                    });
                    (mod_id, task)
                })
                .collect();
            for (mod_id, task) in tasks {
                if let Some(latest) = task.await {
                    let _ = this.update(cx, |this, cx| {
                        this.latest_mod_versions.insert(mod_id, latest);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.state = LoadState::Loading;
        cx.notify();
        self.load_profiles(cx);
    }

    fn open_create_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input =
            cx.new(|cx| TextInput::new(window, cx).placeholder(|| t!("library.profile_name")));
        let view = cx.entity();
        open_dialog(Some(input.focus_handle(cx)), cx, move |dialog, _, cx| {
            let (view, name) = (view.clone(), input.clone());
            dialog
                .title(t!("library.new_profile"))
                .width(400.0)
                .child(Input::new(&input))
                .confirm(t!("library.create"), move |_, cx| {
                    let name = name.read(cx).value().trim().to_string();
                    close_dialog(cx);
                    view.update(cx, |this, cx| this.create_profile(name, cx));
                })
                .disabled(input.read(cx).value().trim().is_empty())
        });
    }

    /// Open the native file picker and import the chosen profile .zip.
    fn import_profile(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("library.import").to_string().into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let paths = paths
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            let _ = this.update(cx, |this, cx| {
                this.error = None;
                this.import_archives(paths, cx);
            });
        })
        .detach();
    }

    /// Import profile .zips, one after another so their progress bars don't
    /// fight over the shared indicator.
    fn import_archives(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        // Deliberately not clearing `error`: a mixed drop sets a warning about
        // the files this import ignores, and it has to survive.
        self.import_progress = Some(0.0);
        cx.notify();
        cx.spawn(async move |this, cx| {
            for path in paths {
                let result = cx
                    .background_executor()
                    .spawn(async move { profile_service::import_profile_zip(&path) })
                    .await;
                if let Err(e) = result {
                    warn!("import profile zip failed: {e}");
                    let _ = this.update(cx, |this, cx| {
                        this.error = Some(t!("library.import_failed", error = e).to_string());
                        cx.notify();
                    });
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.import_progress = None;
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Copy dropped plugin .dlls into `profile_id`'s `BepInEx/plugins`.
    fn add_plugins_to_profile(
        &mut self,
        profile_id: String,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut added = Vec::new();
                    for path in paths {
                        added.push(profile_service::import_mod_to_profile(&profile_id, &path)?);
                    }
                    Ok::<_, crate::backend::error::AppError>(added)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("add dropped mod failed: {e}");
                    this.error = Some(t!("library.add_mod_failed", error = e).to_string());
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Files dropped on the page background: archives import as new profiles,
    /// but a plugin has no profile to go into from here.
    fn on_drop_on_page(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let dropped = DroppedFiles::classify(paths);
        // Whatever the last drop said no longer applies.
        self.error = None;
        if dropped.is_empty() {
            self.error = Some(t!("library.unsupported_drop").to_string());
            cx.notify();
            return;
        }
        if !dropped.plugins.is_empty() {
            self.error = Some(t!("library.drop_dll_on_profile").to_string());
        }
        cx.notify();
        self.import_archives(dropped.archives, cx);
    }

    /// Files dropped on one profile's card: plugins go into that profile,
    /// archives still import as new profiles.
    fn on_drop_on_profile(
        &mut self,
        profile_id: String,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        let dropped = DroppedFiles::classify(paths);
        self.error = None;
        if dropped.is_empty() {
            self.error = Some(t!("library.unsupported_drop").to_string());
            cx.notify();
            return;
        }
        self.add_plugins_to_profile(profile_id, dropped.plugins, cx);
        self.import_archives(dropped.archives, cx);
    }

    fn create_profile(&mut self, name: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::create_profile(&name) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("Create profile failed: {e}");
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn launch_vanilla(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { launch_service::launch_vanilla_from_settings() })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("vanilla launch failed: {e}");
                    this.error = Some(t!("library.vanilla_failed", error = e).to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn stop_all(&mut self, cx: &mut Context<Self>) {
        cx.background_executor()
            .spawn(async { game_runtime::stop_all_tracked_instances() })
            .detach();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let running = self.running_count;
        let launch_or_stop = if running == 0 {
            Button::new("launch-vanilla")
                .icon(IconName::Play)
                .label(t!("library.launch_vanilla"))
                .on_click(cx.listener(|this, _, _window, cx| this.launch_vanilla(cx)))
        } else {
            Button::new("stop-all")
                .danger()
                .icon(IconName::Stop)
                .label(if running > 1 {
                    t!("library.stop_all", count = running)
                } else {
                    t!("common.stop")
                })
                .on_click(cx.listener(|this, _, _window, cx| this.stop_all(cx)))
        };
        page_header(t!("nav.library"))
            .child(launch_or_stop)
            .child(
                Button::new("import-profile")
                    .icon(IconName::Archive)
                    .label(t!("library.import_profile"))
                    .on_click(cx.listener(|this, _, _window, cx| this.import_profile(cx))),
            )
            .child(
                Button::new("create-profile")
                    .primary()
                    .icon(IconName::Plus)
                    .label(t!("library.create_profile"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_create_dialog(window, cx);
                    })),
            )
    }

    fn render_profile_card(
        &self,
        profile: &ProfileEntry,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let emit_id = profile.id.clone();
        let drop_id = profile.id.clone();
        let (accent, ring) = (theme.primary, theme.ring);
        let settings = app_settings::get(cx);
        let warning = match profile.bepinex_status(settings) {
            BepInExStatus::Ready => None,
            BepInExStatus::NotInstalled => Some(t!("profile.bepinex_not_installed").to_string()),
            BepInExStatus::MissingInstallation => Some(t!("profile.missing_install").to_string()),
            BepInExStatus::Incompatible => profile.installation(settings).ok().map(|game| {
                t!(
                    "profile.bepinex_incompatible",
                    platform = game.game_platform.display_name()
                )
                .to_string()
            }),
        };
        let outdated_count = profile
            .mods
            .iter()
            .filter(|installed| installed.enabled)
            .filter(|installed| {
                self.latest_mod_versions
                    .get(&installed.mod_id)
                    .is_some_and(|latest| {
                        mod_catalog_cache::is_version_outdated(&installed.version, latest)
                    })
            })
            .count();
        let updates = (outdated_count > 0).then(|| {
            if outdated_count == 1 {
                t!("profile.one_update_available")
            } else {
                t!("profile.updates_available", count = outdated_count)
            }
        });
        card(theme)
            .id(gpui::SharedString::from(&profile.id))
            .role(Role::Button)
            .aria_label(profile.name.clone())
            .tab_index(0)
            .flex()
            .items_center()
            .gap_4()
            .min_w_0()
            .p(px(14.0))
            .cursor_pointer()
            .hover(card_hover(theme))
            .focus_visible(move |s| s.border_color(ring))
            // Dropping a .dll here installs it into this profile.
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent))
            .on_drop(
                cx.listener(move |this, dropped: &ExternalPaths, _window, cx| {
                    this.on_drop_on_profile(drop_id.clone(), dropped.paths(), cx);
                }),
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(LibraryEvent::Open(emit_id.clone()));
            }))
            .child(profile_icon(profile, PROFILE_ICON, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(profile.name.clone()),
                    )
                    .child(
                        muted(
                            t!(
                                "library.card_stats",
                                mods = profile.mods.len() + profile.custom_mods.len(),
                                played = format::play_time(profile.total_play_time),
                            ),
                            theme,
                        )
                        .truncate(),
                    )
                    .children(profile.last_launched_at.map(|at| {
                        muted(
                            t!(
                                "library.last_launched",
                                when = format::last_launched(Some(at)),
                            ),
                            theme,
                        )
                        .truncate()
                    }))
                    .when(updates.is_some() || warning.is_some(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .pt_1()
                                .children(updates.map(|text| tag(text, theme.info, theme)))
                                .children(warning.map(|text| tag(text, theme.warning, theme))),
                        )
                    }),
            )
    }

    fn render_profiles(&self, width: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let grid = div()
            .grid()
            .grid_cols(columns(width, PROFILE_CARD_MIN_WIDTH) as u16)
            .gap(px(GRID_GAP));
        match &self.state {
            LoadState::Loading => pulsing(grid.children((0..4).map(|_| {
                card(theme)
                    .flex()
                    .items_center()
                    .gap_4()
                    .p(px(14.0))
                    .child(skeleton(theme).size(px(PROFILE_ICON)).rounded(px(14.0)))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(skeleton(theme).w_1_2().h(px(16.0)))
                            .child(skeleton(theme).w_3_4().h(px(11.0)))
                            .child(skeleton(theme).w_2_3().h(px(11.0))),
                    )
            })))
            .into_any_element(),
            LoadState::Failed(message) => {
                Alert::error(t!("library.load_failed", error = message)).into_any_element()
            }
            LoadState::Loaded(profiles) if profiles.is_empty() => {
                empty_state(IconName::Library, t!("library.empty"), theme).into_any_element()
            }
            LoadState::Loaded(profiles) => grid
                .children(
                    profiles
                        .iter()
                        .map(|profile| self.render_profile_card(profile, theme, cx)),
                )
                .into_any_element(),
        }
    }

    fn render_page(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        // First-run nudge: launching can't work until the game path is set
        // (startup auto-detect may have already filled it in).
        let needs_setup = app_settings::get(cx).game.among_us_path.trim().is_empty();

        page("library-page")
            .child(self.render_header(cx))
            .children(needs_setup.then(|| {
                Alert::new(Severity::Warning, t!("library.setup_banner")).child(
                    Button::new("open-settings-banner")
                        .small()
                        .label(t!("library.open_settings"))
                        .on_click(cx.listener(|_, _, _window, cx| {
                            cx.emit(LibraryEvent::OpenSettings);
                        })),
                )
            }))
            .children(self.error.clone().map(|message| {
                Alert::error(message).on_close(
                    "library-error-close",
                    cx.listener(|this, _, _window, cx| {
                        this.error = None;
                        cx.notify();
                    }),
                )
            }))
            .children(self.import_progress.map(|p| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(muted(
                        t!("library.importing", percent = format!("{p:.0}")),
                        &theme,
                    ))
                    .child(progress("import-progress", Some(p as f32), &theme))
            }))
            .child(self.render_profiles(width - 2.0 * gutter(width), &theme, cx))
    }
}

impl Render for LibraryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = cx.theme().primary.opacity(0.05);
        div()
            .id("library-drop")
            .size_full()
            // Dropping an exported profile .zip anywhere on the page imports
            // it. Cards handle their own drops first.
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(hover))
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, _window, cx| {
                this.on_drop_on_page(dropped.paths(), cx);
            }))
            .child(with_width(cx, |this, width, _, cx| {
                this.render_page(width, cx)
            }))
    }
}
