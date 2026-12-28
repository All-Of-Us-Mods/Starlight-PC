use std::sync::Arc;

use gpui::{
    AnyElement, AnyWindowHandle, App, AsyncApp, Context, Entity, FocusHandle, FontFeatures,
    FontWeight, MouseButton, NavigationDirection, Role, SharedString, StyleRefinement, WeakEntity,
    Window, div, img, prelude::*, px,
};
use log::warn;
use rust_i18n::t;

use crate::backend::deeplink::{self, DeepLink};
use crate::backend::events::{self, BackendEvent};
use crate::backend::services::launch_service;
use crate::backend::services::profile_service::{self, ProfileEntry};
use crate::backend::state::game_runtime;
use crate::settings as app_settings;
use crate::theme::{self, ActiveTheme as _};
use crate::ui::button::Button;
use crate::ui::controls::Severity;
use crate::ui::icon::{Icon, IconName, LOGO};
use crate::ui::overlay::{self, Toast, toast};
use crate::ui::stars_background::StarsBackground;
use crate::ui::window_frame::{
    TITLE_BAR_HEIGHT, bottom_right_radius, caption_buttons, no_drag, title_bar, window_frame,
};
use crate::updater;
use crate::views::explore::{ExploreEvent, ExploreView};
use crate::views::library::{LibraryEvent, LibraryView};
use crate::views::library_detail::{LibraryDetailEvent, LibraryDetailView};
use crate::views::lobbies::LobbiesView;
use crate::views::mod_detail::{ModDetailEvent, ModDetailView};
use crate::views::news::{NewsEvent, NewsView};
use crate::views::news_detail::NewsDetailView;
use crate::views::servers::ServersView;
use crate::views::settings::SettingsView;

const SIDEBAR_WIDTH: f32 = 200.0;
/// What the traffic lights take up at the left of the title bar.
const MACOS_CAPTION_WIDTH: f32 = 78.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Library,
    Explore,
    Servers,
    Lobbies,
    News,
    Settings,
}

impl Tab {
    fn label(self) -> SharedString {
        match self {
            Tab::News => t!("nav.news").into(),
            Tab::Explore => t!("nav.explore").into(),
            Tab::Library => t!("nav.library").into(),
            Tab::Servers => t!("nav.servers").into(),
            Tab::Lobbies => t!("nav.lobbies").into(),
            Tab::Settings => t!("nav.settings").into(),
        }
    }

    fn icon(self) -> IconName {
        match self {
            Tab::News => IconName::Newspaper,
            Tab::Explore => IconName::Compass,
            Tab::Library => IconName::Library,
            Tab::Servers => IconName::Globe,
            Tab::Lobbies => IconName::Gamepad,
            Tab::Settings => IconName::Settings,
        }
    }
}

/// One entry in the navigation history. Top-level tabs reuse the persistent
/// view entities held by [`Workspace`]; detail pages carry their own (fresh,
/// state-preserving) entity so back/forward can revisit them.
#[derive(Clone)]
enum Page {
    Library,
    Explore,
    Servers,
    Lobbies,
    News,
    Settings,
    ModDetail(Entity<ModDetailView>),
    LibraryDetail(Entity<LibraryDetailView>),
    NewsDetail(Entity<NewsDetailView>),
}

pub struct Workspace {
    /// Browser-style navigation history; `cursor` is the entry currently shown.
    history: Vec<Page>,
    cursor: usize,
    library: Entity<LibraryView>,
    news: Entity<NewsView>,
    explore: Entity<ExploreView>,
    servers: Entity<ServersView>,
    lobbies: Entity<LobbiesView>,
    settings: Entity<SettingsView>,
    /// Holds focus while no control does, so key bindings reach the window.
    focus: FocusHandle,
    /// Most recently launched profile, offered for a quick launch in the
    /// sidebar. `None` until some profile has been launched at least once.
    last_launched: Option<ProfileEntry>,
    /// Live game-instance counts (from `GameStateChanged`); when `running_count`
    /// is non-zero the quick launch becomes "Stop".
    running_count: usize,
    /// Drift ticks notify this entity, and GPUI re-renders a notified view's
    /// ancestors too — so every tick re-renders the sidebar. Pages
    /// are embedded cached (see `render_content`), which keeps them out of it.
    stars: Entity<StarsBackground>,
}

/// Run a deep link against the workspace from the event-bus task, which holds
/// only a weak handle and no window.
fn deliver_deep_link(
    window_handle: AnyWindowHandle,
    workspace: &WeakEntity<Workspace>,
    cx: &mut AsyncApp,
    link: DeepLink,
) {
    let _ = window_handle.update(cx, |_, window, cx| {
        if let Some(workspace) = workspace.upgrade() {
            workspace.update(cx, |this, cx| this.handle_deep_link(link, window, cx));
        }
    });
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library = cx.new(|cx| LibraryView::new(window, cx));
        let news = cx.new(NewsView::new);
        let explore = cx.new(|cx| ExploreView::new(window, cx));
        let servers = cx.new(ServersView::new);
        let lobbies = cx.new(|_| LobbiesView::new());
        let settings = cx.new(|cx| SettingsView::new(window, cx));
        let initial = game_runtime::current_state();

        cx.subscribe(&news, |this, _, event: &NewsEvent, cx| match event {
            NewsEvent::Open(post) => this.open_news(post.clone(), cx),
        })
        .detach();
        cx.subscribe_in(
            &explore,
            window,
            |this, _, event: &ExploreEvent, window, cx| match event {
                ExploreEvent::OpenMod(id) => this.open_mod(id.clone(), window, cx),
            },
        )
        .detach();

        cx.subscribe_in(
            &library,
            window,
            |this, _, event: &LibraryEvent, window, cx| match event {
                LibraryEvent::Open(profile_id) => this.open_profile(profile_id.clone(), window, cx),
                LibraryEvent::OpenSettings => this.switch_tab(Tab::Settings, cx),
            },
        )
        .detach();

        // Not `events::listen`: activation and deep links need the window,
        // which a view update doesn't get.
        let window_handle = window.window_handle();
        let mut rx = events::subscribe();
        cx.spawn(async move |this, cx| {
            // Deep links forwarded during startup, before this subscription
            // existed — the bus can't have delivered those.
            for link in deeplink::take_pending_ui_links() {
                deliver_deep_link(window_handle, &this, cx, link);
            }
            while let Ok(event) = rx.recv().await {
                if this.upgrade().is_none() {
                    break;
                }
                match event {
                    // Any profile change (a launch, a rename, a delete) can
                    // change the quick-launch target.
                    BackendEvent::ProfileChanged(_) => {
                        let _ = this.update(cx, |_, cx| Self::reload_last_launched(cx));
                    }
                    BackendEvent::GameStateChanged(payload) => {
                        let _ = this.update(cx, |this, cx| {
                            this.running_count = payload.running_count;
                            cx.notify();
                        });
                    }
                    // A second instance was started (e.g. via a desktop
                    // shortcut) and forwarded here — raise our window.
                    BackendEvent::ActivateWindow => {
                        let _ = window_handle.update(cx, |_, window, _| window.activate_window());
                    }
                    // A deep link that needs the UI (see `backend::deeplink`).
                    BackendEvent::DeepLink(link) => {
                        deliver_deep_link(window_handle, &this, cx, link);
                    }
                    _ => {}
                }
            }
        })
        .detach();
        Self::reload_last_launched(cx);

        // Only Windows can install an update in place (see `update_service`).
        if cfg!(windows) {
            Self::check_for_update_on_startup(cx);
        }
        // Redraw the "update available" toast's button as the update moves
        // through its phases, and the starfield as it is switched on and off.
        cx.observe_global::<updater::UpdateGlobal>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<app_settings::SettingsGlobal>(|_, cx| cx.notify())
            .detach();
        // Theme files may have been edited while another app had the focus.
        cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                theme::reload(cx);
            }
        })
        .detach();

        Self::first_run_detect_game(cx);
        Self::offer_legacy_migration(library.clone(), cx);

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        Self {
            focus,
            history: vec![Page::Library],
            cursor: 0,
            library,
            news,
            explore,
            servers,
            lobbies,
            settings,
            last_launched: None,
            running_count: initial.running_count,
            stars: cx.new(StarsBackground::new),
        }
    }

    /// First-run helper: when no Among Us path is configured yet, try to
    /// auto-detect the installation in the background so launching works out
    /// of the box, and tell the user either way.
    fn first_run_detect_game(cx: &mut Context<Self>) {
        if !app_settings::get(cx).game.among_us_path.trim().is_empty() {
            return;
        }
        let detection = app_settings::detect_among_us(cx);
        cx.spawn(async move |_, cx| {
            let detection = detection.await.ok().flatten();
            cx.update(|cx| match detection {
                Some((path, _)) => toast(
                    Severity::Success,
                    t!("notify.among_us_detected", path = path),
                    cx,
                ),
                None => toast(Severity::Warning, t!("notify.among_us_not_found"), cx),
            });
        })
        .detach();
    }

    /// If this install has no profiles yet but the previous (Tauri) Starlight
    /// left some under `dev.allofus.starlight`, offer to migrate them. The
    /// offer repeats on later launches until the user migrates or creates a
    /// profile of their own — it disappears on its own either way.
    fn offer_legacy_migration(library: Entity<LibraryView>, cx: &mut Context<Self>) {
        use crate::backend::services::migration_service;

        cx.spawn(async move |_, cx| {
            let pending = cx
                .background_executor()
                .spawn(async {
                    let has_own_profiles = profile_service::get_profiles()
                        .map(|profiles| !profiles.is_empty())
                        .unwrap_or(false);
                    if has_own_profiles {
                        0
                    } else {
                        migration_service::detect_legacy_profiles().len()
                    }
                })
                .await;
            if pending == 0 {
                return;
            }
            cx.update(|cx| {
                Toast::new(Severity::Info, t!("migrate.offer", count = pending))
                    .title(t!("migrate.title"))
                    .key("migrate")
                    .sticky()
                    .action(move |_| {
                        let library = library.clone();
                        Button::new("migrate-profiles")
                            .primary()
                            .label(t!("migrate.action"))
                            .on_click(move |_, _, cx| {
                                overlay::dismiss_toast("migrate", cx);
                                Self::run_legacy_migration(library.clone(), cx);
                            })
                    })
                    .show(cx);
            });
        })
        .detach();
    }

    /// Run the migration on the background executor, then report the result
    /// and refresh the library list.
    fn run_legacy_migration(library: Entity<LibraryView>, cx: &mut App) {
        use crate::backend::services::migration_service;

        cx.spawn(async move |cx| {
            let result = cx
                .background_executor()
                .spawn(async { migration_service::migrate_legacy_profiles() })
                .await;
            cx.update(|cx| match result {
                Ok(count) => {
                    toast(Severity::Success, t!("migrate.done", count = count), cx);
                    library.update(cx, |library, cx| library.refresh(cx));
                }
                Err(e) => {
                    warn!("legacy profile migration failed: {e}");
                    toast(Severity::Error, t!("migrate.failed", error = e), cx);
                }
            });
        })
        .detach();
    }

    /// Reload the most-recently-launched profile (for the quick
    /// launch). `get_profiles` returns profiles sorted by last-launched first,
    /// so the first one that has actually been launched is the target.
    fn reload_last_launched(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let profiles = cx
                .background_executor()
                .spawn(async { profile_service::get_profiles().unwrap_or_default() })
                .await;
            let last = profiles.into_iter().find(|p| p.last_launched_at.is_some());
            let _ = this.update(cx, |this, cx| {
                this.last_launched = last;
                cx.notify();
            });
        })
        .detach();
    }

    /// Run the update check a few seconds after startup, so it doesn't
    /// compete with the initial UI render.
    fn check_for_update_on_startup(cx: &mut Context<Self>) {
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            cx.update(updater::check);
        })
        .detach();
    }

    fn current(&self) -> &Page {
        &self.history[self.cursor]
    }

    fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    /// Push a new page, dropping any forward history (browser semantics).
    fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        self.history.truncate(self.cursor + 1);
        self.history.push(page);
        self.cursor = self.history.len() - 1;
        self.after_navigate(cx);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.can_go_back() {
            self.cursor -= 1;
            self.after_navigate(cx);
        }
    }

    fn go_forward(&mut self, cx: &mut Context<Self>) {
        if self.can_go_forward() {
            self.cursor += 1;
            self.after_navigate(cx);
        }
    }

    /// Drop the current page (and any forward history) and step back to the
    /// previous one. Used when a page closes itself, e.g. after a profile is
    /// deleted — it shouldn't linger in forward history.
    fn close_current(&mut self, cx: &mut Context<Self>) {
        if self.cursor > 0 {
            self.history.truncate(self.cursor);
            self.cursor -= 1;
        }
        self.after_navigate(cx);
    }

    /// Side effects whenever the current page changes. A profile's files can
    /// change without its metadata (BepInEx installs, plugins added on disk),
    /// which `ProfileChanged` doesn't cover — so pull a fresh list whenever
    /// the Library list becomes visible. Lobbies polls only while shown.
    fn after_navigate(&mut self, cx: &mut Context<Self>) {
        if matches!(self.current(), Page::Library) {
            self.library.update(cx, |lib, cx| lib.refresh(cx));
        }
        let on_lobbies = matches!(self.current(), Page::Lobbies);
        self.lobbies
            .update(cx, |lobbies, cx| lobbies.set_polling(on_lobbies, cx));
        cx.notify();
    }

    /// The navigation tab to highlight: the nearest top-level section at or behind
    /// the current page (so a mod detail opened from Explore keeps Explore lit).
    fn active_tab(&self) -> Option<Tab> {
        self.history[..=self.cursor]
            .iter()
            .rev()
            .find_map(|p| match p {
                Page::News => Some(Tab::News),
                Page::Explore => Some(Tab::Explore),
                Page::Library | Page::LibraryDetail(_) => Some(Tab::Library),
                Page::Servers => Some(Tab::Servers),
                Page::Lobbies => Some(Tab::Lobbies),
                Page::Settings => Some(Tab::Settings),
                Page::ModDetail(_) | Page::NewsDetail(_) => None,
            })
    }

    fn switch_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let already_here = matches!(
            (self.current(), tab),
            (Page::News, Tab::News)
                | (Page::Explore, Tab::Explore)
                | (Page::Library, Tab::Library)
                | (Page::Servers, Tab::Servers)
                | (Page::Lobbies, Tab::Lobbies)
                | (Page::Settings, Tab::Settings)
        );
        if already_here {
            return;
        }
        let page = match tab {
            Tab::News => Page::News,
            Tab::Explore => Page::Explore,
            Tab::Library => Page::Library,
            Tab::Servers => Page::Servers,
            Tab::Lobbies => Page::Lobbies,
            Tab::Settings => Page::Settings,
        };
        self.navigate(page, cx);
    }

    fn nav_item(&self, tab: Tab, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let active = self.active_tab() == Some(tab);
        let (fg, ring) = (theme.foreground, theme.ring);
        let hover = theme.secondary;
        div()
            .id(tab.icon().path())
            .role(Role::Tab)
            .aria_label(tab.label())
            .aria_selected(active)
            .tab_index(0)
            .cursor_pointer()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .h(px(36.0))
            .px_3()
            .rounded(px(10.0))
            .border_1()
            .border_color(gpui::transparent_black())
            .font_weight(FontWeight::MEDIUM)
            .map(|el| {
                if active {
                    el.bg(theme.secondary).text_color(fg)
                } else {
                    el.text_color(theme.muted_foreground)
                }
            })
            // Kept on the active item as well: gpui only tracks the pointer
            // leaving an element while it has a hover style.
            .hover(move |s| s.bg(hover).text_color(fg))
            .focus_visible(move |s| s.border_color(ring))
            .child(Icon::new(tab.icon()))
            .child(tab.label())
            .on_click(cx.listener(move |this, _, _window, cx| this.switch_tab(tab, cx)))
    }

    /// The strip along the top: the brand, back and forward, and the window's
    /// own buttons. All around those it moves the window.
    fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [left, right] = caption_buttons(window, cx);
        title_bar(div().id("title-bar"))
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(TITLE_BAR_HEIGHT)
            .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |el| {
                el.pl(px(MACOS_CAPTION_WIDTH))
            })
            .children(left.map(no_drag))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .child(img(LOGO).size(px(24.0)))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::BOLD)
                            .child("Starlight"),
                    ),
            )
            .child(
                no_drag(div())
                    .flex()
                    .flex_none()
                    .child(
                        Button::new("nav-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .tooltip(t!("titlebar.back"))
                            .disabled(!self.can_go_back())
                            .on_click(cx.listener(|this, _, _window, cx| this.go_back(cx))),
                    )
                    .child(
                        Button::new("nav-forward")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowRight)
                            .tooltip(t!("titlebar.forward"))
                            .disabled(!self.can_go_forward())
                            .on_click(cx.listener(|this, _, _window, cx| this.go_forward(cx))),
                    ),
            )
            .child(div().flex_1())
            .children(right.map(no_drag))
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .p_2()
            .gap_1()
            .children(
                [
                    Tab::Library,
                    Tab::Explore,
                    Tab::Servers,
                    Tab::Lobbies,
                    Tab::News,
                ]
                .map(|tab| self.nav_item(tab, cx)),
            )
            .child(div().flex_1())
            .child(self.nav_item(Tab::Settings, cx))
            .children(
                self.render_quick_launch(cx)
                    .map(|button| div().flex().flex_col().pt_1().child(button)),
            )
    }

    /// Launches the last played profile again, or stops whatever is running.
    /// Hidden until something has been launched.
    fn render_quick_launch(&self, cx: &mut Context<Self>) -> Option<Button> {
        let button = Button::new("quick-launch");
        if self.running_count > 0 {
            return Some(
                button
                    .danger()
                    .icon(IconName::Stop)
                    .label(t!("titlebar.stop_count", count = self.running_count))
                    .on_click(cx.listener(|this, _, _window, cx| this.stop_all(cx))),
            );
        }
        let name = &self.last_launched.as_ref()?.name;
        Some(
            button
                .primary()
                .icon(IconName::Play)
                .label(t!("titlebar.launch", name = name))
                .on_click(cx.listener(|this, _, _window, cx| this.launch_last(cx))),
        )
    }

    /// Launch the most recently launched profile (modded) in the background,
    /// surfacing failures as a toast.
    fn launch_last(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.last_launched.clone() else {
            return;
        };
        cx.spawn(async move |_this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { launch_service::launch_modded_for_profile(profile) })
                .await;
            if let Err(e) = result {
                warn!("quick launch failed: {e}");
                cx.update(|cx| toast(Severity::Error, t!("titlebar.launch_failed", error = e), cx));
            }
        })
        .detach();
    }

    /// Stop all running game instances.
    fn stop_all(&mut self, cx: &mut Context<Self>) {
        cx.background_executor()
            .spawn(async { game_runtime::stop_all_tracked_instances() })
            .detach();
    }

    /// The current page, embedded as a cached view: it only re-renders when
    /// it (or a view inside it) is notified, not whenever the workspace does —
    /// which is every starfield tick. So a page must notify on every change
    /// it renders, including the settings global (observed) and the theme and
    /// locale (both refresh every window).
    fn render_content(&self) -> AnyElement {
        let style = StyleRefinement::default().size_full();
        match self.current() {
            Page::News => self.news.clone().cached(style).into_any_element(),
            Page::Explore => self.explore.clone().cached(style).into_any_element(),
            Page::Library => self.library.clone().cached(style).into_any_element(),
            Page::Servers => self.servers.clone().cached(style).into_any_element(),
            Page::Lobbies => self.lobbies.clone().cached(style).into_any_element(),
            Page::Settings => self.settings.clone().cached(style).into_any_element(),
            Page::ModDetail(v) => v.clone().cached(style).into_any_element(),
            Page::LibraryDetail(v) => v.clone().cached(style).into_any_element(),
            Page::NewsDetail(v) => v.clone().cached(style).into_any_element(),
        }
    }

    /// UI half of deep-link handling — the backend half lives in `main`.
    /// Every link that shows something goes through here.
    fn handle_deep_link(&mut self, link: DeepLink, window: &mut Window, cx: &mut Context<Self>) {
        match link {
            DeepLink::OpenProfile(profile_id) => self.open_profile(profile_id, window, cx),
            DeepLink::OpenMod(mod_id) => self.open_mod(mod_id, window, cx),
            DeepLink::AddServer(server) => {
                self.switch_tab(Tab::Servers, cx);
                self.servers
                    .update(cx, |view, cx| view.add_from_deep_link(*server, cx));
            }
            // Launching a profile never reaches the UI.
            DeepLink::LaunchProfile(profile_id) => {
                warn!("unexpected launch deep link in the workspace: {profile_id}");
            }
        }
    }

    fn open_mod(&mut self, mod_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let detail = cx.new(|cx| ModDetailView::new(mod_id, cx));
        cx.subscribe_in(
            &detail,
            window,
            |this, _, ev: &ModDetailEvent, window, cx| match ev {
                ModDetailEvent::OpenProfile(profile_id) => {
                    this.open_profile(profile_id.clone(), window, cx)
                }
            },
        )
        .detach();
        self.navigate(Page::ModDetail(detail), cx);
    }

    fn open_news(&mut self, post: crate::backend::api::Post, cx: &mut Context<Self>) {
        let detail = cx.new(|_| NewsDetailView::new(post));
        self.navigate(Page::NewsDetail(detail), cx);
    }

    fn open_profile(&mut self, profile_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let detail = cx.new(|cx| LibraryDetailView::new(profile_id, window, cx));
        cx.subscribe(&detail, |this, _, ev: &LibraryDetailEvent, cx| match ev {
            // The detail view closes itself after deleting its profile; drop it
            // from history rather than leaving a dangling "not found" page.
            // (The deletion's `ProfileChanged` refreshes the quick-launch
            // target.)
            LibraryDetailEvent::Close => this.close_current(cx),
            LibraryDetailEvent::OpenExplore => this.switch_tab(Tab::Explore, cx),
        })
        .detach();
        self.navigate(Page::LibraryDetail(detail), cx);
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let show_stars = app_settings::get(cx).show_stars_background;

        let content = div()
            .flex()
            .flex_col()
            .relative()
            .track_focus(&self.focus)
            .font_family(theme.font.clone())
            .text_color(theme.foreground)
            .text_size(px(14.0))
            .line_height(gpui::relative(1.45))
            // Raleway's own figures dance around the baseline.
            .font_features(FontFeatures(Arc::new(vec![("lnum".into(), 1)])))
            // The title bar and the sidebar; the page has its own background.
            .bg(theme.card)
            .on_action(|_: &overlay::FocusNext, window, cx| overlay::move_focus(false, window, cx))
            .on_action(|_: &overlay::FocusPrevious, window, cx| {
                overlay::move_focus(true, window, cx)
            })
            // Mouse "back"/"forward" side buttons navigate like a browser.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _window, cx| this.go_back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _window, cx| this.go_forward(cx)),
            )
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .border_t_1()
                            .border_l_1()
                            .border_color(theme.border)
                            // The stars drift past the edges.
                            .overflow_hidden()
                            .rounded_tl(px(14.0))
                            .rounded_br(bottom_right_radius(window))
                            .bg(theme.background)
                            // Behind the page.
                            .when(show_stars, |el| {
                                el.child(div().absolute().inset_0().child(self.stars.clone()))
                            })
                            .child(self.render_content()),
                    ),
            )
            .child(overlay::layer(cx));
        window_frame(content, window, cx)
    }
}
