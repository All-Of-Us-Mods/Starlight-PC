use gpui::{
    AnyElement, ClickEvent, Context, Entity, EventEmitter, FontWeight, Render, Role, SharedString,
    Task, Window, div, prelude::*, px,
};
use std::borrow::Cow;

use log::warn;
use rust_i18n::t;

use crate::backend::api::{self, ExternalLink, ModResponse, ModVersion};
use crate::backend::events::{self, BackendEvent};
use crate::backend::services::{
    bepinex_service::BepInExTargetType,
    mod_install_service::{self, InstallModInput, ResolvedDependency},
    profile_service::{self, ProfileEntry, ProfileIconSelection},
};
use crate::theme::{ActiveTheme as _, Theme};
use crate::ui::button::Button;
use crate::ui::controls::{
    Alert, CARD_RADIUS, Severity, card, checkbox, chip, progress, pulsing, skeleton,
};
use crate::ui::format;
use crate::ui::icon::{Icon, IconName, Spinner};
use crate::ui::input::{Input, TextInput};
use crate::ui::markdown::{Document, Markdown};
use crate::ui::mod_card;
use crate::ui::overlay::toast;
use crate::ui::profile_icon::mod_thumbnail;
use crate::ui::select::Select;
use crate::views::{muted, page, section_header};

const HEADER_THUMBNAIL: f32 = 112.0;
const SIDEBAR_WIDTH: f32 = 280.0;

pub struct ModDetailView {
    state: LoadState,
    profiles: Vec<ProfileEntry>,
    /// The latest `profiles` reload; replacing it drops (cancels) the one
    /// before, so a burst of profile changes can't land out of order.
    profiles_reload: Task<()>,
    install: Option<InstallPanel>,
}

pub enum ModDetailEvent {
    /// An install finished into a profile it created — open that profile.
    OpenProfile(String),
}

impl EventEmitter<ModDetailEvent> for ModDetailView {}

enum LoadState {
    Loading,
    Loaded(Box<ModDetailData>),
    Failed(String),
}

struct ModDetailData {
    mod_info: ModResponse,
    versions: Vec<ModVersion>,
    about: Option<Document>,
    changelog: Option<Document>,
}

struct InstallPanel {
    /// Set once an existing profile is picked. `None` while the panel is in
    /// new-profile mode (the default), where the profile is created on install.
    selected_profile_id: Option<String>,
    selected_version: String,
    deps: Vec<DepRow>,
    unresolved: Vec<String>,
    status: InstallStatus,
    /// The name for the profile to create, in new-profile mode.
    new_profile: Option<Entity<TextInput>>,
}

struct DepRow {
    mod_id: String,
    mod_name: String,
    resolved_version: String,
    constraint: String,
    dependency_type: String,
    /// Whether this dep is selected for install.
    checked: bool,
    /// Whether the currently-selected profile already has this mod at this version.
    already_installed: bool,
}

enum InstallStatus {
    Resolving,
    Ready,
    Installing { message: String, progress: f32 },
    Done,
    Failed(String),
}

impl ModDetailView {
    pub fn new(mod_id: String, cx: &mut Context<Self>) -> Self {
        let view = Self {
            state: LoadState::Loading,
            profiles: Vec::new(),
            profiles_reload: Task::ready(()),
            install: None,
        };
        cx.spawn(async move |this, cx| {
            let id = mod_id.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let parse = |source: Option<&str>| {
                        source
                            .filter(|source| !source.trim().is_empty())
                            .map(Document::parse)
                    };
                    let mod_info = api::fetch_mod(&id)?;
                    let versions = api::fetch_mod_versions(&id).unwrap_or_default();
                    let version_info = versions.first().and_then(|version| {
                        api::fetch_mod_version_info(&id, &version.version).ok()
                    });
                    let profiles = profile_service::get_profiles().unwrap_or_default();
                    Ok::<(ModDetailData, Vec<ProfileEntry>), crate::backend::error::AppError>((
                        ModDetailData {
                            about: parse(mod_info.long_description.as_deref()),
                            // Written as release notes, where every line
                            // break counts.
                            changelog: parse(
                                version_info
                                    .and_then(|info| info.changelog)
                                    .map(|text| text.replace('\n', "  \n"))
                                    .as_deref(),
                            ),
                            mod_info,
                            versions,
                        },
                        profiles,
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((data, profiles)) => {
                        this.state = LoadState::Loaded(Box::new(data));
                        this.profiles = profiles;
                    }
                    Err(e) => this.state = LoadState::Failed(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();

        // Feed BepInEx + mod download progress into the install panel while
        // an install is in flight, and keep the profile chips current (an
        // install here creates and modifies profiles too).
        events::listen(cx, |this, event, cx| {
            if let BackendEvent::ProfileChanged(_) = event {
                this.reload_profiles(cx);
            } else if apply_progress_event(this, event) {
                cx.notify();
            }
        });

        view
    }

    fn reload_profiles(&mut self, cx: &mut Context<Self>) {
        self.profiles_reload = cx.spawn(async move |this, cx| {
            let profiles = cx
                .background_executor()
                .spawn(async { profile_service::get_profiles().unwrap_or_default() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.profiles = profiles;
                cx.notify();
            });
        });
    }

    fn open_install_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let LoadState::Loaded(data) = &self.state else {
            return;
        };
        let Some(latest) = data.versions.first() else {
            return;
        };
        let mod_id = data.mod_info.id.clone();
        let latest_version = latest.version.clone();
        // Default to a fresh profile named after the mod, so mods stay isolated
        // from each other unless the user deliberately picks an existing profile.
        let default_name = unique_profile_name(&data.mod_info.name, &self.profiles);
        self.install = Some(InstallPanel {
            selected_profile_id: None,
            selected_version: latest_version.clone(),
            deps: Vec::new(),
            unresolved: Vec::new(),
            status: InstallStatus::Resolving,
            new_profile: Some(new_profile_input(default_name, window, cx)),
        });
        cx.notify();
        self.resolve_for_selected_version(mod_id, latest_version, cx);
    }

    /// Restart dependency resolution after a failed install, clearing the
    /// half-updated panel state the failure may have left behind.
    fn retry_install_resolve(&mut self, cx: &mut Context<Self>) {
        let LoadState::Loaded(data) = &self.state else {
            return;
        };
        let mod_id = data.mod_info.id.clone();
        let Some(panel) = self.install.as_mut() else {
            return;
        };
        let version = panel.selected_version.clone();
        panel.status = InstallStatus::Resolving;
        panel.deps.clear();
        panel.unresolved.clear();
        cx.notify();
        self.resolve_for_selected_version(mod_id, version, cx);
    }

    fn resolve_for_selected_version(
        &mut self,
        mod_id: String,
        version: String,
        cx: &mut Context<Self>,
    ) {
        let version_for_task = version.clone();
        cx.spawn(async move |this, cx| {
            let (resolved, unresolved) = cx
                .background_executor()
                .spawn(async move {
                    let info = api::fetch_mod_version_info(&mod_id, &version_for_task).ok();
                    let deps = info.map(|i| i.dependencies).unwrap_or_default();
                    mod_install_service::resolve_dependencies(&deps).ok()
                })
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                // Stale-callback guards: only apply if the panel still exists and
                // is still showing the same version we resolved for.
                let still_relevant = this
                    .install
                    .as_ref()
                    .is_some_and(|p| p.selected_version == version);
                if !still_relevant {
                    return;
                }
                let selected = this
                    .install
                    .as_ref()
                    .and_then(|p| p.selected_profile_id.clone());
                let profile = selected
                    .as_ref()
                    .and_then(|id| this.profiles.iter().find(|p| &p.id == id));
                let rows = resolved
                    .into_iter()
                    .map(|r| dep_row_for(r, profile))
                    .collect::<Vec<_>>();
                if let Some(panel) = this.install.as_mut() {
                    panel.deps = rows;
                    panel.unresolved = unresolved;
                    panel.status = InstallStatus::Ready;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_install_panel(&mut self, cx: &mut Context<Self>) {
        self.install = None;
        cx.notify();
    }

    fn select_profile(&mut self, profile_id: String, cx: &mut Context<Self>) {
        let Some(panel) = self.install.as_mut() else {
            return;
        };
        panel.selected_profile_id = Some(profile_id.clone());
        // Picking an existing profile leaves new-profile mode.
        panel.new_profile = None;
        let profile = self.profiles.iter().find(|p| p.id == profile_id);
        refresh_dep_rows(&mut panel.deps, profile);
        cx.notify();
    }

    /// Switch the panel back to "install into a brand new profile" — the default.
    fn select_new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_name = match &self.state {
            LoadState::Loaded(data) => unique_profile_name(&data.mod_info.name, &self.profiles),
            _ => return,
        };
        let Some(panel) = self.install.as_mut() else {
            return;
        };
        panel.selected_profile_id = None;
        if panel.new_profile.is_none() {
            panel.new_profile = Some(new_profile_input(default_name, window, cx));
        }
        // A new profile starts empty, so nothing is already installed.
        refresh_dep_rows(&mut panel.deps, None);
        cx.notify();
    }

    fn select_version(&mut self, version: String, cx: &mut Context<Self>) {
        let mod_id = match &self.state {
            LoadState::Loaded(data) => data.mod_info.id.clone(),
            _ => return,
        };
        let Some(panel) = self.install.as_mut() else {
            return;
        };
        if panel.selected_version == version {
            return;
        }
        panel.selected_version = version.clone();
        panel.deps.clear();
        panel.unresolved.clear();
        panel.status = InstallStatus::Resolving;
        cx.notify();
        self.resolve_for_selected_version(mod_id, version, cx);
    }

    fn toggle_dep(&mut self, mod_id: &str, checked: bool, cx: &mut Context<Self>) {
        if let Some(panel) = self.install.as_mut()
            && let Some(row) = panel.deps.iter_mut().find(|row| row.mod_id == mod_id)
        {
            row.checked = checked;
        }
        cx.notify();
    }

    fn run_install(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.install.as_ref() else {
            return;
        };
        // Either install into the picked profile, or create a new one first.
        let new_profile_name = match (&panel.selected_profile_id, &panel.new_profile) {
            (Some(_), _) => None,
            (None, Some(np)) => {
                let name = np.read(cx).value().trim().to_string();
                if name.is_empty() {
                    toast(Severity::Warning, t!("mod.empty_profile_name"), cx);
                    return;
                }
                Some(name)
            }
            (None, None) => {
                toast(Severity::Warning, t!("mod.pick_profile"), cx);
                return;
            }
        };
        let existing_profile_id = panel.selected_profile_id.clone();
        let mod_id = match &self.state {
            LoadState::Loaded(data) => data.mod_info.id.clone(),
            _ => return,
        };
        let version = panel.selected_version.clone();

        // Install transitive deps first (already ordered deepest-first by the
        // resolver), then the root mod the user picked.
        let mut items: Vec<InstallModInput> = panel
            .deps
            .iter()
            .filter(|d| d.checked)
            .map(|d| InstallModInput {
                mod_id: d.mod_id.clone(),
                version: d.resolved_version.clone(),
            })
            .collect();
        items.push(InstallModInput {
            mod_id: mod_id.clone(),
            version,
        });

        // A freshly created profile never has BepInEx yet.
        let needs_bepinex = existing_profile_id.as_ref().is_none_or(|profile_id| {
            self.profiles
                .iter()
                .find(|p| &p.id == profile_id)
                .is_none_or(|p| p.needs_bepinex(crate::settings::get(cx)))
        });
        if let Some(panel) = self.install.as_mut() {
            panel.status = InstallStatus::Installing {
                message: if needs_bepinex {
                    t!("mod.installing_bepinex_mods")
                } else {
                    t!("mod.installing_mods")
                }
                .to_string(),
                progress: 0.0,
            };
        }
        cx.notify();

        let creates_profile = new_profile_name.is_some();
        cx.spawn(async move |this, cx| {
            // Create the profile up front (and publish its id to the panel) so
            // BepInEx progress events can be matched against it while installing.
            let profile_id = match new_profile_name {
                None => existing_profile_id.unwrap_or_default(),
                Some(name) => {
                    let created = cx
                        .background_executor()
                        .spawn(async move { profile_service::create_profile(&name) })
                        .await;
                    match created {
                        Ok(profile) => {
                            let id = profile.id.clone();
                            let id_for_panel = id.clone();
                            // `profiles` catches up via `ProfileChanged`.
                            let _ = this.update(cx, |this, cx| {
                                if let Some(panel) = this.install.as_mut() {
                                    panel.selected_profile_id = Some(id_for_panel);
                                    panel.new_profile = None;
                                }
                                cx.notify();
                            });
                            id
                        }
                        Err(e) => {
                            warn!("create_profile failed: {e}");
                            let _ = this.update(cx, |this, cx| {
                                if let Some(panel) = this.install.as_mut() {
                                    panel.status = InstallStatus::Failed(e.to_string());
                                }
                                cx.notify();
                            });
                            return;
                        }
                    }
                }
            };

            let profile_id_for_task = profile_id.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    profile_service::install_bepinex_for_profile(&profile_id_for_task)?;
                    mod_install_service::install_mods_for_profile(&profile_id_for_task, &items)?;
                    // A profile created for this install takes the mod's icon.
                    // Cosmetic only, so a failure here doesn't fail the install.
                    if creates_profile
                        && let Err(e) = profile_service::update_profile_icon(
                            &profile_id_for_task,
                            ProfileIconSelection::Mod { mod_id },
                        )
                    {
                        warn!("update_profile_icon failed: {e}");
                    }
                    Ok::<(), crate::backend::error::AppError>(())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        if let Some(panel) = this.install.as_mut() {
                            panel.status = InstallStatus::Done;
                        }
                        // Installing into a fresh profile lands the user on it.
                        if creates_profile {
                            cx.emit(ModDetailEvent::OpenProfile(profile_id));
                        }
                    }
                    Err(e) => {
                        warn!("install_mods_for_profile failed: {e}");
                        if let Some(panel) = this.install.as_mut() {
                            panel.status = InstallStatus::Failed(e.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Feed `event` into the install panel's progress row; whether it applied.
fn apply_progress_event(this: &mut ModDetailView, event: BackendEvent) -> bool {
    let LoadState::Loaded(data) = &this.state else {
        return false;
    };
    let Some(panel) = this.install.as_mut() else {
        return false;
    };
    let InstallStatus::Installing { message, progress } = &mut panel.status else {
        return false;
    };
    match event {
        BackendEvent::BepInExProgress(p)
            if matches!(p.target_type, BepInExTargetType::Profile)
                && Some(p.target_id.as_str()) == panel.selected_profile_id.as_deref() =>
        {
            *message = t!("mod.bepinex_progress", message = p.message).to_string();
            *progress = p.progress as f32;
            true
        }
        // Download progress names only the mod, so match it against this
        // install's batch (the mod plus the dependencies picked for it).
        BackendEvent::ModDownloadProgress(p)
            if p.mod_id == data.mod_info.id
                || panel.deps.iter().any(|d| d.checked && d.mod_id == p.mod_id) =>
        {
            *message = format!("{} ({})", p.mod_id, p.stage);
            *progress = p.progress as f32;
            true
        }
        _ => false,
    }
}

fn profile_has_mod_at(profile: &ProfileEntry, mod_id: &str, version: &str) -> bool {
    profile
        .mods
        .iter()
        .any(|m| m.mod_id == mod_id && m.version == version)
}

/// `base`, or `base 2`, `base 3`… when profiles with that name already exist —
/// `create_profile` rejects duplicate names.
fn unique_profile_name(base: &str, profiles: &[ProfileEntry]) -> String {
    let base = base.trim();
    let taken = |name: &str| profiles.iter().any(|p| p.name.eq_ignore_ascii_case(name));
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| base.to_string())
}

/// Re-evaluate dependency checkboxes against the profile now selected
/// (`None` for a not-yet-created profile, which holds no mods).
fn refresh_dep_rows(deps: &mut [DepRow], profile: Option<&ProfileEntry>) {
    for row in deps {
        let installed =
            profile.is_some_and(|p| profile_has_mod_at(p, &row.mod_id, &row.resolved_version));
        row.already_installed = installed;
        row.checked = !installed && !row.dependency_type.eq_ignore_ascii_case("optional");
    }
}

fn dep_row_for(r: ResolvedDependency, profile: Option<&ProfileEntry>) -> DepRow {
    let installed = profile.is_some_and(|p| profile_has_mod_at(p, &r.mod_id, &r.resolved_version));
    let optional = r.dependency_type.eq_ignore_ascii_case("optional");
    DepRow {
        mod_id: r.mod_id,
        mod_name: r.mod_name,
        resolved_version: r.resolved_version,
        constraint: r.version_constraint,
        dependency_type: r.dependency_type,
        already_installed: installed,
        // Required deps default ON unless already installed; optional deps default OFF.
        checked: !installed && !optional,
    }
}

fn new_profile_input(
    name: String,
    window: &mut Window,
    cx: &mut Context<ModDetailView>,
) -> Entity<TextInput> {
    cx.new(|cx| {
        TextInput::new(window, cx)
            .placeholder(|| t!("mod.new_profile_name"))
            .with_value(name)
    })
}

fn link_icon(link_type: &str) -> IconName {
    match link_type.to_ascii_lowercase().as_str() {
        "source" | "github" => IconName::Github,
        "wiki" | "docs" | "documentation" => IconName::BookOpen,
        "donate" | "sponsor" | "funding" => IconName::Heart,
        _ => IconName::Globe,
    }
}

/// A mod's external link: icon by link kind, the kind as the label
/// (capitalized), opening the URL in the browser.
fn link_row(ix: usize, link: &ExternalLink, theme: &Theme) -> impl IntoElement + use<> {
    let mut label = link.link_type.clone();
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let url = link.url.clone();
    let (ring, fg) = (theme.ring, theme.foreground);
    div()
        .id(("mod-link", ix))
        .role(Role::Link)
        .aria_label(label.clone())
        .tab_index(0)
        .flex()
        .items_center()
        .gap_2()
        .h(px(30.0))
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .text_color(theme.muted_foreground)
        .hover(move |s| s.text_color(fg))
        .focus_visible(move |s| s.border_color(ring))
        .child(Icon::new(link_icon(&link.link_type)))
        .child(div().flex_1().child(label))
        .child(Icon::new(IconName::ExternalLink).size(13.0))
        .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&url))
}

/// The panel beside the description: links and the small print.
fn render_sidebar(m: &ModResponse, theme: &Theme) -> impl IntoElement + use<> {
    let section = |title: Cow<'static, str>| {
        div().flex().flex_col().gap_2().p_5().child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::BOLD)
                .child(title.into_owned()),
        )
    };
    let row = |label: Cow<'static, str>, value: String| {
        div()
            .flex()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child(label.into_owned()),
            )
            .child(div().min_w_0().truncate().child(value))
    };
    let links = m.links.as_deref().unwrap_or_default();
    card(theme)
        .flex_none()
        .w(px(SIDEBAR_WIDTH))
        .children((!links.is_empty()).then(|| {
            section(t!("mod.links"))
                .gap_0()
                .border_b_1()
                .border_color(theme.border)
                .children(
                    links
                        .iter()
                        .enumerate()
                        .map(|(ix, link)| link_row(ix, link, theme)),
                )
        }))
        .child(
            section(t!("mod.details"))
                .child(row(t!("mod.creator"), m.author.clone()))
                .children(
                    m.license
                        .clone()
                        .map(|license| row(t!("mod.license"), license)),
                )
                .child(row(t!("mod.last_updated"), format::date_ms(m.updated_at)))
                .child(row(t!("mod.created"), format::date_ms(m.created_at))),
        )
}

impl ModDetailView {
    fn render_header(
        &self,
        data: &ModDetailData,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let m = &data.mod_info;
        let install = data.versions.first().map(|latest| {
            Button::new("install-mod")
                .primary()
                .large()
                .icon(IconName::Download)
                .label(t!("mod.install_version", version = latest.version))
                .disabled(self.install.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.open_install_panel(window, cx)))
        });
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_start()
            .gap_5()
            .child(mod_thumbnail(&m.id, HEADER_THUMBNAIL, cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(280.0))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(30.0))
                            .line_height(px(38.0))
                            .font_weight(FontWeight::BOLD)
                            .child(m.name.clone()),
                    )
                    .child(
                        div()
                            .text_color(theme.foreground.opacity(0.8))
                            .child(m.description.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_4()
                            .gap_y_1()
                            .pt_2()
                            .child(mod_card::stats(m, theme).gap_x_4())
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(mod_card::tags(m, theme)),
                            ),
                    ),
            )
            .children(install)
    }
}

impl Render for ModDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let content = div().flex().flex_col().w_full().gap(px(28.0));

        let data = match &self.state {
            LoadState::Loading => {
                return page("mod-detail-page").child(pulsing(
                    content
                        .child(
                            div()
                                .flex()
                                .gap_6()
                                .child(
                                    skeleton(&theme)
                                        .size(px(HEADER_THUMBNAIL))
                                        .rounded(px(CARD_RADIUS)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_3()
                                        .child(skeleton(&theme).w_1_2().h(px(28.0)))
                                        .child(skeleton(&theme).w_1_4().h(px(12.0)))
                                        .child(skeleton(&theme).w_5_6().h(px(12.0)))
                                        .child(skeleton(&theme).mt_4().w(px(170.0)).h(px(16.0))),
                                ),
                        )
                        .child(
                            skeleton(&theme)
                                .w_full()
                                .h(px(240.0))
                                .rounded(px(CARD_RADIUS)),
                        ),
                ));
            }
            LoadState::Failed(e) => {
                return page("mod-detail-page")
                    .child(content.child(Alert::error(t!("common.failed", error = e))));
            }
            LoadState::Loaded(data) => data,
        };

        let header = self.render_header(data, &theme, cx);
        let versions = data.versions.iter().map(|v| v.version.clone()).collect();
        let install_panel = self
            .install
            .as_ref()
            .map(|panel| render_install_panel(panel, versions, &self.profiles, &theme, cx));
        page("mod-detail-page").child(
            content.child(header).children(install_panel).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_6()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(420.0))
                            .flex()
                            .flex_col()
                            .gap_6()
                            .children(data.about.as_ref().map(|about| {
                                prose(t!("mod.about"), Markdown::new("mod-about", about), &theme)
                            }))
                            .children(data.changelog.as_ref().map(|changelog| {
                                prose(
                                    t!("mod.changelog"),
                                    Markdown::new("mod-changelog", changelog),
                                    &theme,
                                )
                            })),
                    )
                    .child(render_sidebar(&data.mod_info, &theme)),
            ),
        )
    }
}

fn prose(title: Cow<'static, str>, text: Markdown, theme: &Theme) -> impl IntoElement + use<> {
    card(theme)
        .flex()
        .flex_col()
        .gap_4()
        .p_6()
        .child(section_header(title))
        .child(text)
}

fn render_install_status(
    status: &InstallStatus,
    theme: &Theme,
    cx: &mut Context<ModDetailView>,
) -> Option<AnyElement> {
    Some(match status {
        InstallStatus::Ready => return None,
        InstallStatus::Resolving => div()
            .flex()
            .items_center()
            .gap_2()
            .text_color(theme.muted_foreground)
            .child(Spinner::new(14.0))
            .child(muted(t!("mod.resolving"), theme))
            .into_any_element(),
        InstallStatus::Installing {
            message,
            progress: percent,
        } => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(muted(message.clone(), theme))
            .child(progress("install-progress", Some(*percent), theme))
            .into_any_element(),
        InstallStatus::Done => {
            Alert::new(Severity::Success, t!("mod.installed")).into_any_element()
        }
        InstallStatus::Failed(e) => Alert::error(t!("common.failed", error = e))
            .child(
                // Re-resolve from scratch: a failed install can leave the
                // panel's dependency state half-updated.
                Button::new("install-retry")
                    .small()
                    .label(t!("common.retry"))
                    .on_click(cx.listener(|this, _, _window, cx| this.retry_install_resolve(cx))),
            )
            .into_any_element(),
    })
}

fn render_dependency(
    row: &DepRow,
    busy: bool,
    theme: &Theme,
    cx: &Context<ModDetailView>,
) -> impl IntoElement + use<> {
    let optional = if row.dependency_type.eq_ignore_ascii_case("optional") {
        t!("mod.optional")
    } else {
        Cow::Borrowed("")
    };
    let label = t!(
        "mod.dep_label",
        name = row.mod_name,
        version = row.resolved_version,
        optional = optional,
    );
    let constraint = if row.constraint.is_empty() {
        "*"
    } else {
        &row.constraint
    };
    let mut detail = t!("mod.dep_detail", id = row.mod_id, constraint = constraint);
    if row.already_installed {
        detail = t!("mod.dep_already_installed", detail = detail);
    }
    let (mod_id, view) = (row.mod_id.clone(), cx.entity());
    div()
        .flex()
        .flex_col()
        .child(div().flex().child(checkbox(
            SharedString::from(format!("dep-{mod_id}")),
            label,
            row.checked,
            row.already_installed || busy,
            cx,
            move |checked, _, cx| view.update(cx, |this, cx| this.toggle_dep(&mod_id, checked, cx)),
        )))
        .child(muted(detail, theme).pl(px(27.0)))
}

fn render_install_panel(
    panel: &InstallPanel,
    versions: Vec<String>,
    profiles: &[ProfileEntry],
    theme: &Theme,
    cx: &mut Context<ModDetailView>,
) -> AnyElement {
    let busy = matches!(
        panel.status,
        InstallStatus::Installing { .. } | InstallStatus::Resolving
    );
    let field = |label: SharedString| {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().font_weight(FontWeight::MEDIUM).child(label))
    };

    // New profile first: it's the default.
    let new_profile_chip = chip(
        "install-profile-new",
        t!("mod.new_profile_chip"),
        panel.selected_profile_id.is_none(),
        cx,
        cx.listener(|this, _, window, cx| this.select_new_profile(window, cx)),
    );
    let profile_chips: Vec<_> = profiles
        .iter()
        .enumerate()
        .map(|(ix, p)| {
            let id = p.id.clone();
            chip(
                ("install-profile", ix),
                p.name.clone(),
                panel.selected_profile_id.as_ref() == Some(&p.id),
                cx,
                cx.listener(move |this, _, _window, cx| this.select_profile(id.clone(), cx)),
            )
        })
        .collect();
    // The profile is created when Install runs, so this is just its name.
    let new_profile = panel.new_profile.as_ref().map(|name| {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .max_w(px(320.0))
                    .child(Input::new(name).disabled(busy)),
            )
            .child(muted(t!("mod.created_on_install"), theme))
    });

    let selected = versions.iter().position(|v| *v == panel.selected_version);
    let labels = versions.iter().map(|v| format!("v{v}").into()).collect();
    let view = cx.entity();
    let version = Select::new(
        "install-version",
        t!("mod.version"),
        labels,
        selected,
        move |ix, _, cx| view.update(cx, |this, cx| this.select_version(versions[ix].clone(), cx)),
    )
    .disabled(matches!(panel.status, InstallStatus::Installing { .. }));

    let dependencies: Vec<_> = panel
        .deps
        .iter()
        .map(|row| render_dependency(row, busy, theme, cx))
        .collect();
    let unresolved = (!panel.unresolved.is_empty()).then(|| {
        Alert::new(
            Severity::Warning,
            t!(
                "mod.unresolved",
                count = panel.unresolved.len(),
                list = panel.unresolved.join(", "),
            ),
        )
    });

    card(theme)
        .flex()
        .flex_col()
        .gap_5()
        .p_5()
        .child(
            field(t!("mod.install_into").into())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(new_profile_chip)
                        .children(profile_chips),
                )
                .children(new_profile),
        )
        .child(field(t!("mod.version").into()).child(version))
        .when(!dependencies.is_empty(), |el| {
            el.child(field(t!("mod.dependencies").into()).children(dependencies))
        })
        .children(unresolved)
        .children(render_install_status(&panel.status, theme, cx))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("install-close")
                        .ghost()
                        .label(t!("common.close"))
                        .on_click(cx.listener(|this, _, _window, cx| this.close_install_panel(cx))),
                )
                .child(
                    Button::new("install-confirm")
                        .primary()
                        .icon(IconName::Download)
                        .label(t!("mod.install"))
                        .disabled(
                            busy || (panel.selected_profile_id.is_none()
                                && panel.new_profile.is_none()),
                        )
                        .on_click(cx.listener(|this, _, _window, cx| this.run_install(cx))),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{ProfileEntry, unique_profile_name};

    fn named(name: &str) -> ProfileEntry {
        ProfileEntry {
            id: name.into(),
            name: name.into(),
            path: String::new(),
            created_at: 0,
            last_launched_at: None,
            total_play_time: None,
            icon_mode: None,
            custom_icon_extension: None,
            icon_mod_id: None,
            mods: vec![],
            custom_mods: vec![],
            installation_id: None,
            temporary: false,
        }
    }

    #[test]
    fn unique_profile_name_keeps_the_mod_name_when_free() {
        assert_eq!(
            unique_profile_name("Town of Us", &[named("Other")]),
            "Town of Us"
        );
    }

    #[test]
    fn unique_profile_name_suffixes_past_case_insensitive_collisions() {
        let existing = vec![named("Town of Us"), named("town of us 2")];
        assert_eq!(unique_profile_name("Town of Us", &existing), "Town of Us 3");
    }
}
