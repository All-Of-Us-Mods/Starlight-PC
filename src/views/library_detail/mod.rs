//! Profile detail page. Composes the launch / metadata controls with the
//! reusable [`LogPanel`] (in `ui/log_panel`) and the icon picker dialog (in
//! `icon_dialog`). Long-running work — disk reads, API lookups, launch —
//! always happens on the background executor; this module only orchestrates.

mod icon_dialog;
mod installation_picker;

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, ExternalPaths, Focusable as _, FontWeight,
    PathPromptOptions, Render, Task, Window, black, div, prelude::*, px, white,
};
use log::warn;
use rust_i18n::t;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::backend::events::{self, BackendEvent};
use crate::backend::services::bepinex_service::{BepInExProgress, BepInExTargetType};
use crate::backend::services::launch_service;
use crate::backend::services::mod_install_service;
use crate::backend::services::profile_service::{
    self, BepInExStatus, ProfileEntry, ProfileModEntry, ZipOp,
};
#[cfg(windows)]
use crate::backend::services::profile_shortcut_service;
use crate::backend::state::game_runtime;
use crate::backend::state::mod_catalog_cache;
use crate::settings as app_settings;
use crate::theme::{ActiveTheme as _, Theme};
use crate::ui::button::Button;
use crate::ui::controls::{
    Alert, CARD_RADIUS, Severity, card, empty_state, progress, pulsing, skeleton, switch,
};
use crate::ui::file_drop;
use crate::ui::format;
use crate::ui::icon::{Icon, IconName};
use crate::ui::input::{Input, TextInput};
use crate::ui::log_panel::LogPanel;
use crate::ui::overlay::{close_dialog, confirm_danger, open_dialog};
use crate::ui::profile_icon::{mod_thumbnail, profile_icon, thumbnail};
use crate::views::{muted, page, section_header};

use icon_dialog::IconDialogState;

#[derive(Clone, Debug)]
pub enum LibraryDetailEvent {
    Close,
    /// The user clicked "Install Mods" — navigate to the Explore page.
    OpenExplore,
}

impl EventEmitter<LibraryDetailEvent> for LibraryDetailView {}

pub struct LibraryDetailView {
    pub(super) profile_id: String,
    pub(super) state: LoadState,
    bep_progress: Option<BepInExProgress>,
    launch_error: Option<String>,
    /// Success/info message (e.g. "Exported profile to …"); rendered non-red.
    notice: Option<String>,
    /// 0–100 while an export is running; `None` otherwise.
    export_progress: Option<f64>,
    pub(super) icon_dialog: Option<IconDialogState>,
    /// This profile's running instances plus launches still being prepared.
    running_count: usize,
    log_panel: Entity<LogPanel>,
    /// API-resolved display names per mod_id, populated lazily after load.
    mod_names: HashMap<String, String>,
    /// Latest catalog release per mod_id, populated alongside display names.
    mod_latest_versions: HashMap<String, String>,
    /// Mod ids currently being updated. Kept per row so unrelated controls
    /// remain available while one download is in flight.
    updating_mods: HashSet<String>,
    /// Serializes separately requested updates for this profile: two batches
    /// can share a dependency, and would download over the same file and roll
    /// back each other's manifest entries.
    update_lock: Arc<Mutex<()>>,
    /// The latest profile read. Replacing it drops the older one, so a slow
    /// read can't land after a newer one.
    load: Task<()>,
}

pub(super) enum LoadState {
    Loading,
    Loaded(Box<ProfileEntry>),
    NotFound,
    Failed(String),
}

impl LibraryDetailView {
    pub fn new(profile_id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log_panel = cx.new(|cx| LogPanel::new(window, cx));
        // `render` reads `has_content` even while the panel isn't shown, and
        // a hidden panel's notify doesn't reach this (cached) view on its own.
        cx.observe(&log_panel, |_, _, cx| cx.notify()).detach();

        let mut view = Self {
            profile_id: profile_id.clone(),
            state: LoadState::Loading,
            bep_progress: None,
            launch_error: None,
            notice: None,
            export_progress: None,
            icon_dialog: None,
            running_count: game_runtime::current_state().profile_count(&profile_id),
            log_panel,
            mod_names: mod_catalog_cache::cached_names(),
            mod_latest_versions: mod_catalog_cache::cached_latest_versions(),
            updating_mods: HashSet::new(),
            update_lock: Arc::new(Mutex::new(())),
            load: Task::ready(()),
        };

        view.spawn_load(cx);
        cx.observe_global::<app_settings::SettingsGlobal>(|_, cx| cx.notify())
            .detach();

        // Reload when the window regains focus, so a DLL dropped into
        // BepInEx/plugins via the file manager shows up without leaving and
        // reopening the page.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.spawn_load(cx);
            }
        })
        .detach();

        // Backend events for *this* profile.
        events::listen(cx, |this, event, cx| match event {
            BackendEvent::BepInExProgress(p)
                if matches!(p.target_type, BepInExTargetType::Profile)
                    && p.target_id == this.profile_id =>
            {
                let done = matches!(p.stage.as_str(), "complete" | "failed");
                if p.stage == "failed" {
                    this.launch_error = Some(p.message.clone());
                }
                this.bep_progress = if done { None } else { Some(p) };
                cx.notify();
                if done {
                    this.spawn_load(cx);
                }
            }
            BackendEvent::GameStateChanged(payload) => {
                this.running_count = payload.profile_count(&this.profile_id);
                cx.notify();
                // Game state change ≈ new log content / mod changes.
                this.refresh_disk_state(cx);
            }
            BackendEvent::ProfileChanged(id) if id == this.profile_id => this.spawn_load(cx),
            BackendEvent::ZipProgress(p) if matches!(&p.op, ZipOp::Export(id) if *id == this.profile_id) =>
            {
                this.export_progress = Some(p.progress);
                cx.notify();
            }
            _ => {}
        });

        view
    }

    pub(super) fn spawn_load(&mut self, cx: &mut Context<Self>) {
        let id = self.profile_id.clone();
        self.load = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::get_profile_by_id(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(Some(p)) => LoadState::Loaded(Box::new(p)),
                    Ok(None) => LoadState::NotFound,
                    Err(e) => LoadState::Failed(e.to_string()),
                };
                cx.notify();
                this.refresh_disk_state(cx);
                this.fetch_mod_catalog_data(cx);
            });
        });
    }

    /// Resolve display names and latest releases for installed catalog mods.
    /// Successful lookups are shared across detail-page instances for the app
    /// session, so returning to a profile does not repeat network requests.
    fn fetch_mod_catalog_data(&self, cx: &mut Context<Self>) {
        let LoadState::Loaded(profile) = &self.state else {
            return;
        };
        let mod_ids: Vec<String> = profile.mods.iter().map(|m| m.mod_id.clone()).collect();
        if mod_ids.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let tasks: Vec<_> = mod_ids
                .into_iter()
                .map(|mod_id| {
                    let id_for_fetch = mod_id.clone();
                    let task = cx.background_executor().spawn(async move {
                        let name = mod_catalog_cache::fetch(&id_for_fetch).map(|m| m.name);
                        let latest = name
                            .as_ref()
                            .and_then(|_| mod_catalog_cache::fetch_latest_version(&id_for_fetch));
                        (name, latest)
                    });
                    (mod_id, task)
                })
                .collect();
            for (mod_id, task) in tasks {
                let (name, latest) = task.await;
                if name.is_some() || latest.is_some() {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(name) = name {
                            this.mod_names.insert(mod_id.clone(), name);
                        }
                        if let Some(latest) = latest {
                            this.mod_latest_versions.insert(mod_id, latest);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Reload the on-disk log shown on this page. Cheap to call repeatedly —
    /// runs on the background executor and pushes the new content into the
    /// `LogPanel` entity, so we never touch the disk inside `render()`.
    fn refresh_disk_state(&self, cx: &mut Context<Self>) {
        let LoadState::Loaded(profile) = &self.state else {
            return;
        };
        let path = profile.path.clone();
        let log_panel = self.log_panel.clone();
        cx.spawn(async move |_this, cx| {
            let log = cx
                .background_executor()
                .spawn(async move { profile_service::get_profile_log(&path, "LogOutput.log") })
                .await;
            log_panel.update(cx, |panel, cx| {
                panel.set_content(log, cx);
            });
        })
        .detach();
    }

    fn install_bepinex(&mut self, cx: &mut Context<Self>) {
        let id = self.profile_id.clone();
        self.launch_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::install_bepinex_for_profile(&id) })
                .await;
            if let Err(error) = result {
                warn!("install_bepinex_for_profile failed: {error}");
                let _ = this.update(cx, |this, cx| {
                    this.bep_progress = None;
                    this.launch_error = Some(error.to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toggle_mod(&mut self, file: String, enabled: bool, cx: &mut Context<Self>) {
        // Optimistic UI update; reverted by a reload if the on-disk op fails.
        if let LoadState::Loaded(profile) = &mut self.state {
            let catalog = profile
                .mods
                .iter_mut()
                .filter(|m| m.file.as_ref() == Some(&file));
            for entry in catalog {
                entry.enabled = enabled;
            }
            for entry in profile.custom_mods.iter_mut().filter(|m| m.file == file) {
                entry.enabled = enabled;
            }
        }
        cx.notify();

        let profile_id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { profile_service::set_plugin_enabled(&profile_id, &file, enabled) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("toggle mod failed: {e}");
                    this.launch_error = Some(t!("profile.toggle_failed", error = e).to_string());
                    this.spawn_load(cx);
                }
            });
        })
        .detach();
    }

    /// Update one or more outdated catalog mods as a rollback-safe batch.
    /// Required dependencies are installed first; optional branches remain
    /// opt-in via the normal install flow.
    fn update_mods(&mut self, mut updates: Vec<(String, String)>, cx: &mut Context<Self>) {
        updates.retain(|(mod_id, _)| !self.updating_mods.contains(mod_id));
        if updates.is_empty() {
            return;
        }
        self.updating_mods
            .extend(updates.iter().map(|(mod_id, _)| mod_id.clone()));
        self.notice = None;
        self.launch_error = None;
        cx.notify();

        let profile_id = self.profile_id.clone();
        let updating_ids: HashSet<String> =
            updates.iter().map(|(mod_id, _)| mod_id.clone()).collect();
        let updated_count = updates.len();
        let update_lock = self.update_lock.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _update_guard = update_lock.lock().map_err(|_| {
                        crate::backend::error::AppError::state("Mod update lock was poisoned")
                    })?;
                    mod_install_service::update_profile_mods(&profile_id, updates)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for mod_id in &updating_ids {
                    this.updating_mods.remove(mod_id);
                }
                match result {
                    Ok(()) => {
                        this.notice = Some(if updated_count == 1 {
                            t!("profile.updated_one_mod").to_string()
                        } else {
                            t!("profile.updated_mods", count = updated_count).to_string()
                        });
                    }
                    Err(e) => {
                        warn!("update mods failed: {e}");
                        this.launch_error =
                            Some(t!("profile.update_mods_failed", error = e).to_string());
                    }
                }
                cx.notify();
                this.spawn_load(cx);
            });
        })
        .detach();
    }

    /// Ask before removing a mod from the profile — deleting its files can't
    /// be undone from here.
    fn confirm_delete_mod(&mut self, target: ModRef, display: String, cx: &mut Context<Self>) {
        let view = cx.entity();
        confirm_danger(
            t!("profile.remove_mod_title"),
            t!("profile.remove_mod_desc", name = display),
            t!("profile.remove"),
            cx,
            move |cx| view.update(cx, |this, cx| this.delete_mod(target.clone(), cx)),
        );
    }

    fn delete_mod(&mut self, target: ModRef, cx: &mut Context<Self>) {
        // Optimistically drop the row; the reload afterwards confirms it (or
        // brings it back if the on-disk op failed).
        if let LoadState::Loaded(profile) = &mut self.state {
            match &target {
                ModRef::Catalog(mod_id) => profile.mods.retain(|m| &m.mod_id != mod_id),
                ModRef::Custom(file) => profile.custom_mods.retain(|m| &m.file != file),
            }
        }
        cx.notify();

        let profile_id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match target {
                        ModRef::Catalog(mod_id) => {
                            profile_service::uninstall_mod_from_profile(&profile_id, &mod_id)
                        }
                        ModRef::Custom(file) => {
                            profile_service::remove_custom_mod(&profile_id, &file)
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("delete mod failed: {e}");
                    this.launch_error =
                        Some(t!("profile.remove_mod_failed", error = e).to_string());
                }
                this.spawn_load(cx);
            });
        })
        .detach();
    }

    fn open_profile_folder(&self, cx: &App) {
        if let LoadState::Loaded(profile) = &self.state {
            cx.open_with_system(Path::new(&profile.path));
        }
    }

    fn launch(&mut self, cx: &mut Context<Self>) {
        let LoadState::Loaded(profile) = &self.state else {
            return;
        };
        let profile = profile.as_ref().clone();
        self.launch_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { launch_service::launch_modded_for_profile(profile) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("launch failed: {e}");
                    this.launch_error = Some(e.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let id = self.profile_id.clone();
        self.launch_error = None;
        cx.notify();
        cx.background_executor()
            .spawn(async move { game_runtime::stop_profile_instances(&id) })
            .detach();
    }

    /// Deleting a profile wipes its mods and logs, so it goes through a
    /// confirmation first.
    fn confirm_delete_profile(&mut self, cx: &mut Context<Self>) {
        let name = match &self.state {
            LoadState::Loaded(profile) => profile.name.clone(),
            _ => t!("profile.this_profile").to_string(),
        };
        let view = cx.entity();
        confirm_danger(
            t!("profile.delete_title"),
            t!("profile.delete_desc", name = name),
            t!("common.delete"),
            cx,
            move |cx| view.update(cx, |this, cx| this.delete_profile(cx)),
        );
    }

    fn delete_profile(&mut self, cx: &mut Context<Self>) {
        let id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::delete_profile(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("delete_profile failed: {e}");
                    this.launch_error = Some(t!("profile.delete_failed", error = e).to_string());
                    cx.notify();
                } else {
                    cx.emit(LibraryDetailEvent::Close);
                }
            });
        })
        .detach();
    }

    fn open_rename_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let LoadState::Loaded(profile) = &self.state else {
            return;
        };
        let name = profile.name.clone();
        let input = cx.new(|cx| {
            TextInput::new(window, cx)
                .placeholder(|| t!("library.profile_name"))
                .with_value(name)
        });
        let view = cx.entity();
        open_dialog(Some(input.focus_handle(cx)), cx, move |dialog, _, cx| {
            let (view, name) = (view.clone(), input.clone());
            dialog
                .title(t!("profile.rename_title"))
                .width(400.0)
                .child(Input::new(&input))
                .confirm(t!("common.save"), move |_, cx| {
                    let name = name.read(cx).value().trim().to_string();
                    close_dialog(cx);
                    view.update(cx, |this, cx| this.rename(name, cx));
                })
                .disabled(input.read(cx).value().trim().is_empty())
        });
    }

    fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        let id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::rename_profile(&id, &name) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.launch_error = Some(t!("profile.rename_failed", error = e).to_string());
                    cx.notify();
                }
                this.spawn_load(cx);
            });
        })
        .detach();
    }

    /// Open the native file picker and copy the chosen plugin .dll(s) into
    /// this profile's `BepInEx/plugins`. The reload afterwards surfaces them
    /// as custom mod entries.
    fn add_custom_mods(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t!("profile.add_dll_prompt").to_string().into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.add_mod_paths(paths, cx));
        })
        .detach();
    }

    /// Plugin .dlls dropped onto this profile's page go straight in — same
    /// path as the picker above.
    fn on_drop(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let dropped = file_drop::DroppedFiles::classify(paths);
        if dropped.plugins.is_empty() {
            self.launch_error = Some(if dropped.archives.is_empty() {
                t!("profile.drop_dll").to_string()
            } else {
                // Importing an archive here would create a second profile,
                // which is not what dropping it on this page suggests.
                t!("profile.drop_zip").to_string()
            });
            self.notice = None;
            cx.notify();
            return;
        }
        self.add_mod_paths(dropped.plugins.into_iter().map(PathBuf::from).collect(), cx);
    }

    fn add_mod_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let profile_id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut added = Vec::new();
                    for path in paths {
                        added.push(profile_service::import_mod_to_profile(
                            &profile_id,
                            &path.to_string_lossy(),
                        )?);
                    }
                    Ok::<_, crate::backend::error::AppError>(added)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(added) => {
                        this.notice =
                            Some(t!("profile.added", names = added.join(", ")).to_string());
                        this.launch_error = None;
                    }
                    Err(e) => {
                        this.launch_error =
                            Some(t!("library.add_mod_failed", error = e).to_string());
                        this.notice = None;
                    }
                }
                cx.notify();
                this.spawn_load(cx);
            });
        })
        .detach();
    }

    /// Write a `.url` shortcut for this profile onto the desktop. It opens the
    /// app via the `starlight://` scheme, which auto-launches the profile.
    #[cfg(windows)]
    fn create_desktop_shortcut(&mut self, cx: &mut Context<Self>) {
        let id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_shortcut_service::create_desktop_shortcut(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(path) => {
                        this.notice = Some(t!("profile.shortcut_created", path = path).to_string());
                        this.launch_error = None;
                    }
                    Err(e) => {
                        this.launch_error =
                            Some(t!("profile.shortcut_failed", error = e).to_string());
                        this.notice = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open the native save dialog and export this profile to the chosen .zip.
    fn export_profile(&mut self, cx: &mut Context<Self>) {
        let LoadState::Loaded(profile) = &self.state else {
            return;
        };
        let id = self.profile_id.clone();
        let suggested = format!("{}.zip", profile.name);
        let receiver = cx.prompt_for_new_path(&default_export_dir(), Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else {
                return;
            };
            let dest = path.to_string_lossy().into_owned();
            let dest_for_task = dest.clone();
            let _ = this.update(cx, |this, cx| {
                this.export_progress = Some(0.0);
                this.notice = None;
                this.launch_error = None;
                cx.notify();
            });
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::export_profile_zip(&id, &dest_for_task) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.export_progress = None;
                match result {
                    Ok(()) => this.notice = Some(t!("profile.exported", dest = dest).to_string()),
                    Err(e) => {
                        this.launch_error = Some(t!("profile.export_failed", error = e).to_string())
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Starting directory for the export save dialog (user home, else cwd).
fn default_export_dir() -> std::path::PathBuf {
    std::env::home_dir().unwrap_or_else(|| ".".into())
}

impl Render for LibraryDetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();

        let content = match &self.state {
            LoadState::Loading => page("library-detail-page").child(pulsing(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        skeleton(&theme)
                            .w_full()
                            .h(px(190.0))
                            .rounded(px(CARD_RADIUS)),
                    )
                    .child(skeleton(&theme).w_1_4().h(px(18.0)))
                    .child(
                        skeleton(&theme)
                            .w_full()
                            .h(px(160.0))
                            .rounded(px(CARD_RADIUS)),
                    ),
            )),
            LoadState::NotFound => {
                page("library-detail-page").child(Alert::error(t!("profile.not_found")))
            }
            LoadState::Failed(e) => {
                page("library-detail-page").child(Alert::error(t!("common.failed", error = e)))
            }
            LoadState::Loaded(profile) => {
                // Each section is built by a helper so its (large) element
                // temporaries live in that helper's stack frame, not all in
                // render()'s: one flat frame overflows the stack in debug
                // builds on Windows.
                let profile = profile.clone();
                let hero = self.render_hero(&profile, &theme, cx);
                let messages = self.render_messages(&theme, cx);
                let mods_section = self.render_mods_section(&profile, &theme, cx);
                let danger_zone = self.render_danger_zone(&theme, cx);
                let has_log = self.log_panel.read(cx).has_content();
                page("library-detail-page")
                    .child(hero)
                    .children(messages)
                    .child(mods_section)
                    .children(has_log.then(|| self.log_panel.clone()))
                    .child(danger_zone)
            }
        };

        let hover = theme.primary.opacity(0.05);
        div()
            .id("library-detail-drop")
            .size_full()
            // Dropping plugin .dlls anywhere on the page adds them to this profile.
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(hover))
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, _window, cx| {
                this.on_drop(dropped.paths(), cx);
            }))
            .child(content)
    }
}

impl LibraryDetailView {
    /// The hero's main action: Install BepInEx until it's present, then
    /// Launch / Stop. `None` while an install is in flight (the progress row
    /// covers that state).
    fn render_primary_controls(
        &self,
        // `Some` when BepInEx must be (re)installed before launching.
        install_label: Option<Cow<'static, str>>,
        installation_available: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.bep_progress.is_some() {
            return None;
        }
        if let Some(label) = install_label {
            return Some(
                Button::new("install-bepinex")
                    .primary()
                    .large()
                    .icon(IconName::Download)
                    .label(label)
                    .disabled(!installation_available)
                    .on_click(cx.listener(|this, _, _window, cx| this.install_bepinex(cx)))
                    .into_any_element(),
            );
        }
        // Pending launches count as running: Stop cancels them too.
        let running = self.running_count;
        let launch = |label| {
            Button::new("launch")
                .large()
                .icon(IconName::Play)
                .label(label)
                .disabled(!installation_available)
                .on_click(cx.listener(|this, _, _window, cx| this.launch(cx)))
        };
        let row = div().flex().flex_none().items_center().gap_2();
        if running == 0 {
            return Some(
                row.child(launch(t!("lobbies.launch")).primary())
                    .into_any_element(),
            );
        }
        let allow_multi = app_settings::get(cx).allow_multi_instance_launch;
        Some(
            row.children(allow_multi.then(|| launch(t!("profile.launch_another"))))
                .child(
                    Button::new("stop")
                        .danger()
                        .large()
                        .icon(IconName::Stop)
                        .label(if running > 1 {
                            t!("titlebar.stop_count", count = running)
                        } else {
                            t!("common.stop")
                        })
                        .on_click(cx.listener(|this, _, _window, cx| this.stop(cx))),
                )
                .into_any_element(),
        )
    }

    /// Quiet toolbar of secondary profile actions at the bottom of the hero.
    /// Rename and icon editing live inline on the hero itself.
    fn render_manage_buttons(&self, cx: &mut Context<Self>) -> AnyElement {
        let manage_buttons = div()
            .flex()
            .flex_1()
            .flex_wrap()
            .gap_1()
            .child(
                Button::new("open-profile-folder-action")
                    .ghost()
                    .small()
                    .icon(IconName::FolderOpen)
                    .label(t!("profile.open_folder"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.open_profile_folder(cx);
                    })),
            )
            .child(
                Button::new("export-profile-action")
                    .ghost()
                    .small()
                    .icon(IconName::Archive)
                    .label(t!("profile.export_zip"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.export_profile(cx);
                    })),
            );

        #[cfg(windows)]
        let manage_buttons = manage_buttons.child(
            Button::new("create-shortcut-action")
                .ghost()
                .small()
                .icon(IconName::ExternalLink)
                .label(t!("profile.desktop_shortcut"))
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.create_desktop_shortcut(cx);
                })),
        );

        manage_buttons.into_any_element()
    }

    fn render_title(
        &self,
        profile: &ProfileEntry,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let running = self.running_count;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_w(px(180.0))
            .child(
                div()
                    .group("profile-name-area")
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(26.0))
                            .line_height(px(34.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(profile.name.clone()),
                    )
                    .child(
                        Button::new("rename-profile")
                            .ghost()
                            .small()
                            .icon(IconName::Pencil)
                            .tooltip(t!("profile.rename_title"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_rename_dialog(window, cx);
                            })),
                    ),
            )
            .child(if running > 0 {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(13.0))
                    .text_color(theme.success)
                    .child(div().size(px(7.0)).rounded_full().bg(theme.success))
                    .child(t!("profile.instances_running", count = running).to_string())
            } else {
                muted(
                    t!(
                        "library.last_launched",
                        when = format::last_launched(profile.last_launched_at),
                    ),
                    theme,
                )
            })
            .child(muted(
                t!(
                    "profile.played",
                    time = format::play_time(profile.total_play_time)
                ),
                theme,
            ))
            .into_any_element()
    }

    fn render_hero(
        &self,
        profile: &ProfileEntry,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = app_settings::get(cx);
        let status = profile.bepinex_status(settings);
        let missing_installation = status == BepInExStatus::MissingInstallation;
        let (install_label, warning) = match status {
            BepInExStatus::NotInstalled => (
                Some(t!("profile.install_bepinex")),
                Some(t!("profile.bepinex_not_installed").to_string()),
            ),
            BepInExStatus::Incompatible => (
                Some(t!("profile.reinstall_bepinex")),
                profile.installation(settings).ok().map(|game| {
                    t!(
                        "profile.bepinex_incompatible",
                        platform = game.game_platform.display_name()
                    )
                    .to_string()
                }),
            ),
            BepInExStatus::MissingInstallation => {
                (None, Some(t!("profile.missing_install").to_string()))
            }
            BepInExStatus::Ready => (None, None),
        };
        let pick_installation = settings.show_installation_controls || missing_installation;
        let primary_controls =
            self.render_primary_controls(install_label, !missing_installation, cx);
        let title = self.render_title(profile, theme, cx);
        let manage_buttons = self.render_manage_buttons(cx);

        let icon = div()
            .group("profile-icon-area")
            .relative()
            .flex_none()
            .child(profile_icon(profile, 104.0, cx))
            .child(
                // Revealed on hover; hidden, it takes no clicks.
                div()
                    .id("profile-icon-edit")
                    .absolute()
                    .inset_0()
                    .rounded(px(14.0))
                    .bg(black().opacity(0.55))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .invisible()
                    .group_hover("profile-icon-area", |s| s.visible())
                    .on_click(cx.listener(|this, _, _window, cx| this.open_icon_dialog(cx)))
                    // White reads on the dark scrim regardless of theme.
                    .child(Icon::new(IconName::Pencil).size(20.0).color(white())),
            );

        card(theme)
            .rounded(px(CARD_RADIUS))
            .flex()
            .flex_none()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_5()
                    .p_5()
                    .child(icon)
                    .child(title)
                    .children(primary_controls),
            )
            .children(warning.map(|warning| {
                div()
                    .px_5()
                    .pb_4()
                    .child(Alert::new(Severity::Warning, warning))
            }))
            .children(self.bep_progress.as_ref().map(|p| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_5()
                    .pb_5()
                    .child(muted(format!("{} · {:.0}%", p.message, p.progress), theme))
                    .child(progress("bep-progress", Some(p.progress as f32), theme))
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(manage_buttons)
                    .when(pick_installation, |el| {
                        el.child(muted(t!("profile.launch_using"), theme))
                            .child(self.installation_picker(profile, cx))
                    }),
            )
            .into_any_element()
    }

    /// What the last action came to, and how far a running export is.
    fn render_messages(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let exporting = self.export_progress.map(|p| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(muted(
                    t!("profile.exporting", percent = format!("{p:.0}")),
                    theme,
                ))
                .child(progress("export-progress", Some(p as f32), theme))
                .into_any_element()
        });
        let error = self.launch_error.clone().map(|message| {
            Alert::error(message)
                .on_close(
                    "profile-error-close",
                    cx.listener(|this, _, _window, cx| {
                        this.launch_error = None;
                        cx.notify();
                    }),
                )
                .into_any_element()
        });
        let notice = self.notice.clone().map(|message| {
            Alert::new(Severity::Success, message)
                .on_close(
                    "profile-notice-close",
                    cx.listener(|this, _, _window, cx| {
                        this.notice = None;
                        cx.notify();
                    }),
                )
                .into_any_element()
        });
        [exporting, error, notice].into_iter().flatten().collect()
    }

    fn mod_rows(&self, profile: &ProfileEntry) -> Vec<ModRow> {
        let catalog = profile.mods.iter().map(|m| ModRow {
            target: ModRef::Catalog(m.mod_id.clone()),
            name: mod_display_name(m, &self.mod_names),
            file_note: None,
            version: m.version.clone(),
            file: m.file.clone(),
            enabled: m.enabled,
            update: self
                .mod_latest_versions
                .get(&m.mod_id)
                .filter(|latest| {
                    m.enabled && mod_catalog_cache::is_version_outdated(&m.version, latest)
                })
                .map(|latest| (m.mod_id.clone(), latest.clone())),
            updating: self.updating_mods.contains(&m.mod_id),
        });
        let custom = profile.custom_mods.iter().map(|m| ModRow {
            target: ModRef::Custom(m.file.clone()),
            name: m.display_name().to_string(),
            // The metadata name can be shared, e.g. by a native library's
            // helper DLLs.
            file_note: m.name.is_some().then(|| m.file_name().to_string()),
            version: m
                .version
                .clone()
                .unwrap_or_else(|| t!("profile.custom_mod").to_string()),
            file: Some(m.file.clone()),
            enabled: m.enabled,
            update: None,
            updating: false,
        });
        catalog.chain(custom).collect()
    }

    fn render_mod_row(
        &self,
        ix: usize,
        m: ModRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon = match &m.target {
            ModRef::Catalog(id) => mod_thumbnail(id, 38.0, cx).into_any_element(),
            ModRef::Custom(_) => thumbnail(None, IconName::Puzzle, 38.0, cx).into_any_element(),
        };
        let version = div()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(12.5))
            .text_color(theme.muted_foreground)
            .child(m.version)
            .children(m.update.as_ref().map(|(_, latest)| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(Icon::new(IconName::ArrowRight).size(12.0))
                    .child(div().text_color(theme.info).child(latest.clone()))
            }))
            .children(
                m.file_note
                    .map(|file| div().min_w_0().truncate().child(format!("· {file}"))),
            );
        let updating = m.updating;
        let (target, name) = (m.target, m.name.clone());
        let toggle_view = cx.entity();
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py(px(10.0))
            .when(ix > 0, |el| el.border_t_1().border_color(theme.border))
            .child(div().when(!m.enabled, |el| el.opacity(0.45)).child(icon))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(!m.enabled, |el| el.opacity(0.55))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(m.name.clone()),
                    )
                    .child(version),
            )
            .children(m.update.map(|update| {
                Button::new(("mod-update", ix))
                    .small()
                    .icon(IconName::Download)
                    .label(if updating {
                        t!("profile.updating_mod")
                    } else {
                        t!("profile.update_mod")
                    })
                    .loading(updating)
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.update_mods(vec![update.clone()], cx)
                    }))
            }))
            // Mods imported without a known filename can't be toggled on disk.
            .children(m.file.map(|file| {
                switch(
                    ("mod-toggle", ix),
                    m.name,
                    m.enabled,
                    updating,
                    cx,
                    move |enabled, _, cx| {
                        toggle_view
                            .update(cx, |this, cx| this.toggle_mod(file.clone(), enabled, cx))
                    },
                )
            }))
            .child(
                Button::new(("mod-delete", ix))
                    .ghost()
                    .small()
                    .icon(IconName::Trash)
                    .tooltip(t!("profile.remove_mod_title"))
                    .disabled(updating)
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.confirm_delete_mod(target.clone(), name.clone(), cx)
                    })),
            )
            .into_any_element()
    }

    fn render_mods_section(
        &self,
        profile: &ProfileEntry,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = self.mod_rows(profile);
        let updates: Vec<(String, String)> =
            rows.iter().filter_map(|row| row.update.clone()).collect();
        let updating_all = !self.updating_mods.is_empty();
        let header = section_header(t!("profile.mods_heading", count = rows.len()))
            .children((!updates.is_empty()).then(|| {
                Button::new("update-all-mods")
                    .primary()
                    .small()
                    .icon(IconName::Download)
                    .label(if updating_all {
                        t!("profile.updating_all_mods")
                    } else {
                        t!("profile.update_all_mods", count = updates.len())
                    })
                    .loading(updating_all)
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.update_mods(updates.clone(), cx)
                    }))
            }))
            .child(
                Button::new("install-mods")
                    .small()
                    .icon(IconName::Compass)
                    .label(t!("profile.install_mods"))
                    .on_click(
                        cx.listener(|_, _, _window, cx| cx.emit(LibraryDetailEvent::OpenExplore)),
                    ),
            )
            .child(
                Button::new("add-custom-mod")
                    .small()
                    .icon(IconName::Plus)
                    .label(t!("profile.add_dll"))
                    .on_click(cx.listener(|this, _, _window, cx| this.add_custom_mods(cx))),
            );
        let list = if rows.is_empty() {
            card(theme).child(empty_state(IconName::Puzzle, t!("profile.no_mods"), theme))
        } else {
            card(theme).children(
                rows.into_iter()
                    .enumerate()
                    .map(|(ix, row)| self.render_mod_row(ix, row, theme, cx)),
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .child(list)
            .into_any_element()
    }

    fn render_danger_zone(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(section_header(t!("profile.danger_zone")))
            .child(
                card(theme)
                    .border_color(theme.danger.opacity(0.35))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.0))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(t!("profile.delete_this_profile").to_string()),
                            )
                            .child(muted(t!("profile.delete_this_profile_desc"), theme)),
                    )
                    .child(
                        Button::new("delete-profile")
                            .danger()
                            .icon(IconName::Trash)
                            .label(t!("profile.delete_profile"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.confirm_delete_profile(cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// What a row's delete button removes: a catalog mod by id, a custom mod by
/// its plugin file.
#[derive(Clone)]
enum ModRef {
    Catalog(String),
    Custom(String),
}

/// One row of the mods list; catalog and custom mods render alike.
struct ModRow {
    target: ModRef,
    name: String,
    /// The plugin file, shown beside a name that isn't derived from it.
    file_note: Option<String>,
    version: String,
    /// Without one the mod can't be toggled on disk.
    file: Option<String>,
    enabled: bool,
    /// `(mod_id, latest version)` when a catalog update is available.
    update: Option<(String, String)>,
    updating: bool,
}

/// The label to show for a mod row. Falls back to the on-disk filename when
/// the API name hasn't been resolved (or doesn't exist), and finally to the
/// raw BepInEx GUID if we don't even have a filename.
fn mod_display_name(m: &ProfileModEntry, names: &HashMap<String, String>) -> String {
    if let Some(name) = names.get(&m.mod_id) {
        return name.clone();
    }
    if let Some(file) = m.file.as_deref().filter(|s| !s.is_empty()) {
        return file.to_string();
    }
    m.mod_id.clone()
}
