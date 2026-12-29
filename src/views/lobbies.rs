//! Public lobby browser. Polls the optional `/x-api/games` endpoint (see
//! `hpllp013.yaml`) on every region the user has enabled in Among Us'
//! `regionInfo.json`, aggregates the active games, and lets the user copy a
//! join code or launch straight into a lobby — picking an existing profile or
//! a temporary one, with the lobby's required mods installed automatically.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, FontWeight, Hsla, Render, SharedString, Task,
    Window, div, prelude::*, px,
};
use log::warn;
use rust_i18n::t;

use crate::backend::api::{self, Game, LobbyMod};
use crate::backend::services::launch_service::{self, LobbyLaunchTarget};
use crate::backend::services::profile_service::{self, ProfileEntry, ProfileModEntry};
use crate::backend::services::region_service;
use crate::backend::state::mod_catalog_cache;
use crate::theme::{ActiveTheme as _, Theme};
use crate::ui::button::Button;
use crate::ui::controls::{
    Alert, CARD_RADIUS, Severity, card, empty_state, pulsing, radio_row, skeleton, tag,
};
use crate::ui::icon::{Icon, IconName, Spinner};
use crate::ui::overlay::{close_dialog, open_dialog};
use crate::ui::profile_icon::{mod_thumbnail, profile_icon, thumbnail};
use crate::views::{muted, page, page_header, section_header};

/// How often the lobby list re-polls every enabled region.
const REFRESH_INTERVAL_SECS: u64 = 12;
/// A server that 404s the lobby endpoint this many polls in a row doesn't
/// implement it; it's skipped for the rest of the session.
const MAX_NOT_FOUND: u8 = 3;

pub struct LobbiesView {
    state: LoadState,
    /// Profiles offered in the launch dialog; refreshed alongside the lobbies.
    profiles: Vec<ProfileEntry>,
    launch_dialog: Option<LaunchDialog>,
    notice: Option<String>,
    /// True while a poll is in flight (drives the header spinner without
    /// flashing the list back to skeletons).
    refreshing: bool,
    /// Mod ids with a catalog lookup currently in flight from this view, so a
    /// later refresh doesn't kick off a duplicate fetch. Resolved info itself
    /// lives in the shared `mod_catalog_cache`, not here.
    mod_lookup_pending: HashSet<String>,
    /// The auto-refresh loop while the page is on screen (see
    /// [`Self::set_polling`]); dropping it cancels it.
    poll: Option<Task<()>>,
    /// Consecutive 404s from each lobby server (host, port); see
    /// [`MAX_NOT_FOUND`].
    not_found: HashMap<(String, u16), u8>,
}

enum LoadState {
    Loading,
    Loaded(Vec<LobbyRow>),
    /// `regionInfo.json` could not be read; holds the reason, which is usually
    /// actionable (on Linux, an unset Wine prefix or Proton compat data path).
    RegionsUnavailable(String),
}

#[derive(Clone)]
struct LobbyRow {
    game: Game,
    /// Display name for the lobby's region (from the server's own region list,
    /// falling back to the enabled region's name).
    region_label: String,
    /// Host + port of the enabled region this lobby was found on, used to
    /// point Among Us at the right region before launching. Scheme-agnostic —
    /// see `region_service::region_server_host_port`.
    server_host: String,
    server_port: u16,
}

struct LaunchDialog {
    lobby: LobbyRow,
    target: LobbyLaunchTarget,
    busy: bool,
    error: Option<String>,
}

impl LobbiesView {
    pub fn new() -> Self {
        Self {
            state: LoadState::Loading,
            profiles: Vec::new(),
            launch_dialog: None,
            notice: None,
            refreshing: false,
            mod_lookup_pending: HashSet::new(),
            poll: None,
            not_found: HashMap::new(),
        }
    }

    /// Poll only while Lobbies is the current page: the workspace turns this
    /// on when the page is shown and off when it's left.
    pub fn set_polling(&mut self, polling: bool, cx: &mut Context<Self>) {
        if !polling {
            self.poll = None;
            self.refreshing = false;
        } else if self.poll.is_none() {
            // Each visit gives every server a fresh set of tries.
            self.not_found.clear();
            self.poll = Some(Self::poll(cx));
        }
    }

    fn poll(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                // Bail out if the view is gone (also covered by Task drop).
                if this
                    .update(cx, |this, cx| {
                        this.refreshing = true;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }

                let servers = cx
                    .background_executor()
                    .spawn(async { region_service::lobby_servers() })
                    .await;

                match servers {
                    Err(e) => {
                        let _ = this.update(cx, |this, cx| {
                            this.state = LoadState::RegionsUnavailable(e.to_string());
                            this.refreshing = false;
                            cx.notify();
                        });
                    }
                    Ok(servers) => {
                        // Poll every enabled region concurrently; a server that
                        // errors or doesn't implement the endpoint is skipped,
                        // and one that keeps 404ing isn't asked again.
                        let not_found = this
                            .read_with(cx, |this, _| this.not_found.clone())
                            .unwrap_or_default();
                        let tasks: Vec<_> = servers
                            .into_iter()
                            .filter(|srv| {
                                let key = (srv.host.clone(), srv.port);
                                not_found.get(&key).copied().unwrap_or(0) < MAX_NOT_FOUND
                            })
                            .map(|srv| {
                                let host = srv.host.clone();
                                let port = srv.port;
                                let task = cx
                                    .background_executor()
                                    .spawn(async move { api::fetch_lobbies(&host, port) });
                                (srv, task)
                            })
                            .collect();

                        let mut rows: Vec<LobbyRow> = Vec::new();
                        let mut not_found_now = Vec::new();
                        for (srv, task) in tasks {
                            let key = (srv.host.clone(), srv.port);
                            let result = match task.await {
                                Ok(Some(result)) => result,
                                Ok(None) => {
                                    not_found_now.push((key, true));
                                    continue;
                                }
                                Err(_) => continue,
                            };
                            not_found_now.push((key, false));
                            for game in result.games {
                                // Skip finished games — they can't be joined.
                                if game.status.as_deref() == Some("Ended") {
                                    continue;
                                }
                                let region_label = game
                                    .region_id
                                    .as_ref()
                                    .and_then(|id| {
                                        result
                                            .regions
                                            .iter()
                                            .find(|r| r.id.as_deref() == Some(id.as_str()))
                                    })
                                    .and_then(|r| r.name.clone())
                                    .unwrap_or_else(|| srv.region_name.clone());
                                rows.push(LobbyRow {
                                    game,
                                    region_label,
                                    server_host: srv.host.clone(),
                                    server_port: srv.port,
                                });
                            }
                        }
                        // Open lobbies first, then fuller rooms first.
                        rows.sort_by(|a, b| {
                            let open = |g: &Game| u8::from(g.status.as_deref() == Some("Lobby"));
                            open(&b.game)
                                .cmp(&open(&a.game))
                                .then(b.game.player_count.cmp(&a.game.player_count))
                        });

                        let mod_ids: Vec<String> = rows
                            .iter()
                            .flat_map(|row| row.game.mods.iter())
                            .filter_map(|m| m.id.clone())
                            .collect();

                        let _ = this.update(cx, |this, cx| {
                            for (key, missing) in not_found_now {
                                if missing {
                                    *this.not_found.entry(key).or_insert(0) += 1;
                                } else {
                                    this.not_found.remove(&key);
                                }
                            }
                            this.state = LoadState::Loaded(rows);
                            this.refreshing = false;
                            this.ensure_mod_info(mod_ids, cx);
                            cx.notify();
                        });
                    }
                }

                // Keep the launch dialog's profile list current.
                let profiles = cx
                    .background_executor()
                    .spawn(async { profile_service::get_profiles().unwrap_or_default() })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        this.profiles = profiles;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_secs(REFRESH_INTERVAL_SECS))
                    .await;
            }
        })
    }

    fn copy_code(&self, code: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(code));
    }

    /// Kick off background catalog lookups (via the shared `mod_catalog_cache`,
    /// also used by the Library's profile detail page) for any of `mod_ids`
    /// not already cached or in flight, so `render_row` can correlate a
    /// lobby's required mods to the Starlight catalog (name + thumbnail),
    /// falling back to the bare id when a mod isn't in the catalog.
    fn ensure_mod_info(&mut self, mod_ids: Vec<String>, cx: &mut Context<Self>) {
        let missing: Vec<String> = mod_ids
            .into_iter()
            .filter(|id| mod_catalog_cache::get(id).is_none())
            .filter(|id| self.mod_lookup_pending.insert(id.clone()))
            .collect();
        if missing.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let tasks: Vec<_> = missing
                .iter()
                .cloned()
                .map(|id| {
                    cx.background_executor()
                        .spawn(async move { mod_catalog_cache::fetch(&id) })
                })
                .collect();
            for task in tasks {
                task.await;
            }
            let _ = this.update(cx, |this, cx| {
                for id in &missing {
                    this.mod_lookup_pending.remove(id);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_launch_dialog(&mut self, lobby: LobbyRow, cx: &mut Context<Self>) {
        // Preselect the most-recently-launched profile that already has every
        // required mod installed (`self.profiles` is sorted last-launched
        // first); otherwise fall back to the most-recently-launched profile,
        // or a temporary one if there are no profiles at all.
        let required_mods = &lobby.game.mods;
        let target = self
            .profiles
            .iter()
            .find(|p| preview_mod_installs(required_mods, &p.mods).fully_satisfied())
            .or_else(|| self.profiles.first())
            .map(|p| LobbyLaunchTarget::Existing(p.id.clone()))
            .unwrap_or(LobbyLaunchTarget::Temporary);
        self.launch_dialog = Some(LaunchDialog {
            lobby,
            target,
            busy: false,
            error: None,
        });
        self.notice = None;
        let view = cx.entity();
        open_dialog(None, cx, move |dialog, _, cx| {
            // Rebuilt every frame, so its state is read back out of the view
            // instead of being captured when it opened.
            let Some(state) = view.read(cx).launch_dialog.as_ref() else {
                return dialog;
            };
            let busy = state.busy;
            let code = state.lobby.game.code.as_deref().unwrap_or("------");
            let title = t!("lobbies.dialog_title", code = code);
            let (on_launch, on_cancel) = (view.clone(), view.clone());
            dialog
                .title(title)
                .width(480.0)
                .child(launch_dialog_body(&view, cx))
                // The launch is asynchronous and can't be cancelled: the
                // dialog stays up until `submit_launch` closes it, or shows
                // why it failed.
                .confirm(
                    if busy {
                        t!("lobbies.launching")
                    } else {
                        t!("lobbies.launch")
                    },
                    move |_, cx| on_launch.update(cx, |this, cx| this.submit_launch(cx)),
                )
                .busy(busy)
                .on_cancel(move |_, cx| {
                    on_cancel.update(cx, |this, _| this.launch_dialog = None);
                })
        });
        cx.notify();
    }

    fn submit_launch(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.launch_dialog.as_mut() else {
            return;
        };
        if dialog.busy {
            return;
        }
        dialog.busy = true;
        dialog.error = None;
        let lobby = dialog.lobby.clone();
        let target = dialog.target.clone();
        cx.notify();

        let code = lobby.game.code.clone().unwrap_or_default();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    launch_service::launch_into_lobby(
                        target,
                        &lobby.game.mods,
                        &lobby.server_host,
                        lobby.server_port,
                    )
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(summary) => {
                        this.launch_dialog = None;
                        close_dialog(cx);
                        let mut message = String::new();
                        if !code.is_empty() {
                            this.copy_code(code.clone(), cx);
                            message = t!("lobbies.code_copied", code = code).to_string();
                        }
                        message.push_str(&summary);
                        this.notice = Some(message);
                    }
                    Err(e) => {
                        warn!("launch into lobby failed: {e}");
                        if let Some(d) = this.launch_dialog.as_mut() {
                            d.busy = false;
                            d.error = Some(e.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_lobbies(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        match &self.state {
            LoadState::Loading => {
                pulsing(div().flex().flex_col().gap_2().children((0..4).map(|_| {
                    skeleton(theme)
                        .w_full()
                        .h(px(72.0))
                        .rounded(px(CARD_RADIUS))
                })))
                .into_any_element()
            }
            LoadState::RegionsUnavailable(reason) => Alert::new(
                Severity::Warning,
                t!("lobbies.regions_unavailable", reason = reason),
            )
            .title(t!("lobbies.regions_unavailable_title"))
            .into_any_element(),
            LoadState::Loaded(rows) if rows.is_empty() => card(theme)
                .child(empty_state(IconName::Gamepad, t!("lobbies.empty"), theme))
                .into_any_element(),
            LoadState::Loaded(rows) => div()
                .flex()
                .flex_col()
                .gap_2()
                .children(
                    rows.iter()
                        .enumerate()
                        .map(|(ix, row)| self.render_row(ix, row, theme, cx)),
                )
                .into_any_element(),
        }
    }

    fn render_row(
        &self,
        ix: usize,
        row: &LobbyRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let game = &row.game;
        let code = game.code.clone().unwrap_or_default();
        let host = game
            .host_name
            .clone()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| t!("lobbies.unknown_host").to_string());
        let players = format!(
            "{}/{}",
            game.player_count.unwrap_or(0),
            game.max_players.unwrap_or(0)
        );
        let meta_line = [players, map_name(game.map_id), row.region_label.clone()].join(" · ");
        let status = game
            .status
            .clone()
            .unwrap_or_else(|| t!("common.unknown").to_string());
        let status_color = if game.status.as_deref() == Some("Lobby") {
            theme.success
        } else {
            theme.warning
        };
        let row_for_launch = row.clone();

        card(theme)
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .font_family(theme.mono_font.clone())
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(if code.is_empty() {
                                        "------".to_string()
                                    } else {
                                        code.clone()
                                    }),
                            )
                            .child(tag(status, status_color, theme))
                            .child(div().min_w_0().truncate().child(host)),
                    )
                    .child(muted(meta_line, theme).truncate())
                    .when(!game.mods.is_empty(), |el| {
                        el.child(mod_chip_row(&game.mods, theme, cx).pt_1())
                    }),
            )
            // Nothing to copy for a lobby the server didn't give a code.
            .children((!code.is_empty()).then(|| {
                Button::new(("copy-code", ix))
                    .ghost()
                    .icon(IconName::Copy)
                    .tooltip(t!("lobbies.copy_code"))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.copy_code(code.clone(), cx);
                        this.notice = Some(t!("lobbies.code_copied_notice").to_string());
                        cx.notify();
                    }))
            }))
            .child(
                Button::new(("launch-lobby", ix))
                    .icon(IconName::Play)
                    .label(t!("lobbies.launch"))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.open_launch_dialog(row_for_launch.clone(), cx)
                    })),
            )
            .into_any_element()
    }
}

/// Body of the launch dialog: the region line, the profile picker and the
/// lobby's required mods.
fn launch_dialog_body(view: &Entity<LobbiesView>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let this = view.read(cx);
    let Some(dialog) = this.launch_dialog.as_ref() else {
        return div().into_any_element();
    };
    let required_mods = &dialog.lobby.game.mods;

    let profiles = this.profiles.iter().map(|p| {
        let subtitle = if p.needs_bepinex(crate::settings::get(cx)) {
            t!("lobbies.bepinex_will_install")
        } else {
            t!("lobbies.modded_profile")
        };
        target_option(
            LobbyLaunchTarget::Existing(p.id.clone()),
            p.name.clone().into(),
            subtitle.into(),
            preview_mod_installs(required_mods, &p.mods),
            profile_icon(p, 38.0, cx).into_any_element(),
            view,
            cx,
        )
    });
    let temporary = target_option(
        LobbyLaunchTarget::Temporary,
        t!("lobbies.temporary_profile").into(),
        t!("lobbies.temporary_profile_subtitle").into(),
        preview_mod_installs(required_mods, &[]),
        thumbnail(None, IconName::Rocket, 38.0, cx).into_any_element(),
        view,
        cx,
    );
    let options = div()
        .flex()
        .flex_col()
        .gap_2()
        .children(profiles)
        .child(temporary);

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(muted(
            t!("lobbies.region", region = dialog.lobby.region_label),
            theme,
        ))
        .map(|el| {
            if required_mods.is_empty() {
                el.child(muted(t!("lobbies.no_mods_required"), theme))
            } else {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(label(t!("lobbies.required_mods")))
                        .child(mod_chip_row(required_mods, theme, cx)),
                )
            }
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(label(t!("lobbies.profile")))
                .child(options),
        )
        .children(dialog.error.clone().map(Alert::error))
        .into_any_element()
}

fn label(text: impl Into<SharedString>) -> impl IntoElement {
    div().font_weight(FontWeight::MEDIUM).child(text.into())
}

/// One option of the launch dialog's profile picker: its name, BepInEx state
/// and mod-install preview, framed as a selectable row.
fn target_option(
    target: LobbyLaunchTarget,
    title: SharedString,
    subtitle: SharedString,
    preview: ModInstallPreview,
    icon: AnyElement,
    view: &Entity<LobbiesView>,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let selected = view
        .read(cx)
        .launch_dialog
        .as_ref()
        .is_some_and(|dialog| dialog.target == target);
    let (detail, detail_color) = install_summary(&preview, theme);
    let id: SharedString = match &target {
        LobbyLaunchTarget::Existing(id) => format!("target-{id}").into(),
        LobbyLaunchTarget::Temporary => "temporary".into(),
    };
    let view = view.clone();
    radio_row(id, title.clone(), selected, cx, move |_, _, cx| {
        view.update(cx, |this, cx| {
            if let Some(dialog) = this.launch_dialog.as_mut().filter(|dialog| !dialog.busy) {
                dialog.target = target.clone();
            }
            cx.notify();
        })
    })
    .child(icon)
    .child(
        div()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(muted(subtitle, theme))
            .when(!detail.is_empty(), |el| {
                el.child(muted(detail, theme).text_color(detail_color))
            }),
    )
}

impl Render for LobbiesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        page("lobbies-page").child(
            div()
                .flex()
                .flex_col()
                .gap(px(26.0))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(page_header(t!("nav.lobbies")))
                        .child(muted(t!("lobbies.description"), &theme)),
                )
                .children(self.notice.clone().map(|message| {
                    Alert::new(Severity::Success, message).on_close(
                        "lobbies-notice-close",
                        cx.listener(|this, _, _window, cx| {
                            this.notice = None;
                            cx.notify();
                        }),
                    )
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            section_header(t!("lobbies.active")).children(self.refreshing.then(
                                || {
                                    muted(t!("lobbies.refreshing"), &theme)
                                        .flex()
                                        .flex_row_reverse()
                                        .items_center()
                                        .gap_2()
                                        .child(Spinner::new(13.0))
                                },
                            )),
                        )
                        .child(self.render_lobbies(&theme, cx)),
                ),
        )
    }
}

/// A wrapped row of [`mod_chip`]s for a lobby's required mods.
fn mod_chip_row(mods: &[LobbyMod], theme: &Theme, cx: &App) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(6.0))
        .children(mods.iter().map(|m| mod_chip(m, theme, cx)))
}

/// A small icon + label for one of a lobby's required mods, correlated
/// against the shared Starlight catalog cache by id when possible. Falls
/// back to the bare mod id with a default icon when the catalog has no match
/// (or the lookup hasn't resolved yet), or to a generic "Unknown mod" label
/// when the server didn't even send an id for this entry.
fn mod_chip(lobby_mod: &LobbyMod, theme: &Theme, cx: &App) -> impl IntoElement + use<> {
    let resolved = lobby_mod
        .id
        .as_deref()
        .and_then(mod_catalog_cache::get)
        .flatten();

    let label = match (lobby_mod.id.as_deref(), &resolved, &lobby_mod.version) {
        (_, Some(info), Some(version)) => format!("{} {version}", info.name),
        (_, Some(info), None) => info.name.clone(),
        (Some(id), None, Some(version)) => format!("{id} {version}"),
        (Some(id), None, None) => id.to_string(),
        (None, _, Some(version)) => {
            t!("lobbies.unknown_mod_version", version = version).to_string()
        }
        (None, _, None) => t!("lobbies.unknown_mod").to_string(),
    };
    let icon = match (&resolved, lobby_mod.id.as_deref()) {
        (Some(_), Some(id)) => mod_thumbnail(id, 16.0, cx).into_any_element(),
        _ => Icon::new(IconName::Puzzle).size(13.0).into_any_element(),
    };

    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .h(px(24.0))
        .px_2()
        .rounded(px(7.0))
        .bg(theme.hover)
        .text_size(px(12.0))
        .text_color(theme.muted_foreground)
        .child(icon)
        .child(div().max_w(px(180.0)).truncate().child(label))
}

/// What launching `required` mods into a profile already holding `installed`
/// would do: the catalog names of mods that would be newly installed, how many
/// required mods aren't in the Starlight catalog (and so would be skipped —
/// see `mod_install_service::plan_lobby_mods`), and how many still-missing
/// mods haven't had their catalog lookup resolve yet (so we genuinely don't
/// know if they're installable). Only covers the lobby's directly-required
/// mods, not their transitive dependencies (which need a network round-trip
/// to resolve and so aren't known until launch).
struct ModInstallPreview {
    to_install: Vec<String>,
    unavailable: usize,
    pending: usize,
}

impl ModInstallPreview {
    /// Whether this profile is confirmed to already have every resolvable
    /// required mod — `false` while any mod's catalog status is still unknown,
    /// rather than optimistically assuming it'll turn out installed.
    fn fully_satisfied(&self) -> bool {
        self.to_install.is_empty() && self.pending == 0
    }
}

fn preview_mod_installs(required: &[LobbyMod], installed: &[ProfileModEntry]) -> ModInstallPreview {
    let mut to_install = Vec::new();
    let mut unavailable = 0;
    let mut pending = 0;
    for m in required {
        let Some(id) = &m.id else { continue };
        let already_installed = installed.iter().any(|p| {
            p.mod_id == *id
                && match &m.version {
                    Some(v) => &p.version == v,
                    None => true,
                }
        });
        if already_installed {
            continue;
        }
        match mod_catalog_cache::get(id) {
            Some(Some(info)) => to_install.push(info.name),
            Some(None) => unavailable += 1,
            // Not resolved yet — unknown, not "will install"; the chip list
            // and this preview both update once the lookup completes.
            None => pending += 1,
        }
    }
    ModInstallPreview {
        to_install,
        unavailable,
        pending,
    }
}

/// Human-readable label for a [`ModInstallPreview`], plus the color to show
/// it in (the theme's success color when nothing needs to change).
fn install_summary(preview: &ModInstallPreview, theme: &Theme) -> (String, Hsla) {
    if preview.fully_satisfied() && preview.unavailable == 0 {
        return (t!("lobbies.all_installed").to_string(), theme.success);
    }
    let mut parts = Vec::new();
    if !preview.to_install.is_empty() {
        const MAX_NAMES: usize = 3;
        let mut names = preview.to_install.clone();
        let extra = names.len().saturating_sub(MAX_NAMES);
        names.truncate(MAX_NAMES);
        let mut text = t!("lobbies.will_install", names = names.join(", ")).to_string();
        if extra > 0 {
            text.push_str(t!("lobbies.more", count = extra).as_ref());
        }
        parts.push(text);
    }
    if preview.pending > 0 {
        parts.push(t!("lobbies.checking", count = preview.pending).to_string());
    }
    if preview.unavailable > 0 {
        parts.push(t!("lobbies.not_in_catalog", count = preview.unavailable).to_string());
    }
    (parts.join(" · "), theme.muted_foreground)
}

/// Map id → Among Us map name (see `MapNames.cs`). Map names are game
/// content and stay untranslated; only the fallback is localized.
fn map_name(map_id: Option<u32>) -> String {
    match map_id {
        Some(0) => "The Skeld".into(),
        Some(1) => "MIRA HQ".into(),
        Some(2) => "Polus".into(),
        Some(3) => "Dleks".into(),
        Some(4) => "The Airship".into(),
        Some(5) => "The Fungle".into(),
        _ => t!("lobbies.unknown_map").to_string(),
    }
}
