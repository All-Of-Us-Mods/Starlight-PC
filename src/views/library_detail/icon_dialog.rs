//! Profile icon picker dialog. Lives as part of the library-detail page: its
//! state hangs off [`LibraryDetailView`], and the dialog reads it back out on
//! every frame while `icon_dialog` is `Some`.

use gpui::{AnyElement, App, Context, Entity, PathPromptOptions, div, prelude::*};
use rust_i18n::t;

use super::{LibraryDetailView, LoadState};
use crate::backend::services::profile_service::{self, ProfileIconSelection};
use crate::theme::ActiveTheme as _;
use crate::ui::button::Button;
use crate::ui::controls::{Alert, empty_state, radio_row, segmented};
use crate::ui::icon::IconName;
use crate::ui::overlay::{close_dialog, open_dialog};
use crate::ui::profile_icon::mod_thumbnail;
use crate::views::muted;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IconDialogMode {
    Default,
    Custom,
    Mod,
}

pub struct IconDialogState {
    pub mode: IconDialogMode,
    pub selected_mod_id: Option<String>,
    pub pending_custom: Option<(Vec<u8>, String)>,
    pub error: Option<String>,
}

impl LibraryDetailView {
    pub(super) fn open_icon_dialog(&mut self, cx: &mut Context<Self>) {
        let LoadState::Loaded(profile) = &self.state else {
            return;
        };
        let mode = match profile.icon_mode.as_deref() {
            Some("custom") => IconDialogMode::Custom,
            Some("mod") => IconDialogMode::Mod,
            _ => IconDialogMode::Default,
        };
        let selected_mod_id = profile
            .icon_mod_id
            .clone()
            .or_else(|| profile.mods.first().map(|m| m.mod_id.clone()));
        self.icon_dialog = Some(IconDialogState {
            mode,
            selected_mod_id,
            pending_custom: None,
            error: None,
        });
        let view = cx.entity();
        open_dialog(None, cx, move |dialog, _, cx| {
            let (on_save, on_cancel) = (view.clone(), view.clone());
            dialog
                .title(t!("icon.title"))
                .width(480.0)
                .child(icon_dialog_body(&view, cx))
                // Saving is asynchronous (and can fail validation), so
                // `save_icon` closes the dialog.
                .confirm(t!("common.save"), move |_, cx| {
                    on_save.update(cx, |this, cx| this.save_icon(cx));
                })
                .on_cancel(move |_, cx| {
                    on_cancel.update(cx, |this, _| this.icon_dialog = None);
                })
        });
    }

    pub(super) fn set_icon_mode(&mut self, mode: IconDialogMode, cx: &mut Context<Self>) {
        if let Some(state) = self.icon_dialog.as_mut() {
            state.mode = mode;
            state.error = None;
            if mode == IconDialogMode::Mod
                && state.selected_mod_id.is_none()
                && let LoadState::Loaded(profile) = &self.state
            {
                state.selected_mod_id = profile.mods.first().map(|m| m.mod_id.clone());
            }
            cx.notify();
        }
    }

    pub(super) fn pick_custom_icon(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("icon.choose_image_prompt").to_string().into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| format!(".{}", s.to_lowercase()))
                .unwrap_or_default();
            let read = cx
                .background_executor()
                .spawn(async move { std::fs::read(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(state) = this.icon_dialog.as_mut() {
                    match read {
                        Ok(bytes) if !bytes.is_empty() => {
                            state.pending_custom = Some((bytes, extension));
                            state.error = None;
                        }
                        Ok(_) => state.error = Some(t!("icon.image_empty").to_string()),
                        Err(e) => {
                            state.error = Some(t!("icon.image_read_failed", error = e).to_string())
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn save_icon(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.icon_dialog.as_ref() else {
            return;
        };
        let selection = match state.mode {
            IconDialogMode::Default => ProfileIconSelection::Default,
            IconDialogMode::Custom => {
                let LoadState::Loaded(profile) = &self.state else {
                    return;
                };
                let has_existing = profile.icon_mode.as_deref() == Some("custom")
                    && profile.custom_icon_extension.is_some();
                match state.pending_custom.clone() {
                    Some((bytes, extension)) => ProfileIconSelection::Custom { bytes, extension },
                    // Keeping the existing image is a no-op save: just close.
                    None if has_existing => {
                        self.icon_dialog = None;
                        close_dialog(cx);
                        return;
                    }
                    None => {
                        if let Some(s) = self.icon_dialog.as_mut() {
                            s.error = Some(t!("icon.choose_custom").to_string());
                        }
                        cx.notify();
                        return;
                    }
                }
            }
            IconDialogMode::Mod => {
                let Some(mod_id) = state.selected_mod_id.clone() else {
                    if let Some(s) = self.icon_dialog.as_mut() {
                        s.error = Some(t!("icon.select_mod").to_string());
                    }
                    cx.notify();
                    return;
                };
                ProfileIconSelection::Mod { mod_id }
            }
        };

        let id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::update_profile_icon(&id, selection) })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.icon_dialog = None;
                    close_dialog(cx);
                    this.spawn_load(cx);
                }
                Err(e) => {
                    if let Some(s) = this.icon_dialog.as_mut() {
                        s.error = Some(t!("icon.update_failed", error = e).to_string());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// Body of the icon dialog: the mode tabs plus the panel for the selected
/// mode.
fn icon_dialog_body(view: &Entity<LibraryDetailView>, cx: &App) -> AnyElement {
    const MODES: [IconDialogMode; 3] = [
        IconDialogMode::Default,
        IconDialogMode::Custom,
        IconDialogMode::Mod,
    ];

    let theme = cx.theme();
    let this = view.read(cx);
    let (Some(state), LoadState::Loaded(profile)) = (this.icon_dialog.as_ref(), &this.state) else {
        return div().into_any_element();
    };
    let mode = state.mode;

    let on_mode = view.clone();
    let tabs = segmented(
        "icon-mode-tabs",
        [
            t!("icon.tab_default").into(),
            t!("icon.tab_custom").into(),
            t!("icon.tab_mod").into(),
        ],
        MODES.iter().position(|m| *m == mode).unwrap_or(0),
        cx,
        move |ix, _, cx| on_mode.update(cx, |this, cx| this.set_icon_mode(MODES[ix], cx)),
    );

    let body = match mode {
        IconDialogMode::Default => muted(t!("icon.default_desc"), theme),
        IconDialogMode::Custom => {
            let has_pending = state.pending_custom.is_some();
            let has_existing = profile.icon_mode.as_deref() == Some("custom")
                && profile.custom_icon_extension.is_some();
            let status = if has_pending {
                t!("icon.image_ready")
            } else if has_existing {
                t!("icon.using_existing")
            } else {
                t!("icon.formats")
            };
            let on_pick = view.clone();
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .child(
                    Button::new("icon-pick-file")
                        .icon(IconName::FolderOpen)
                        .label(if has_pending || has_existing {
                            t!("icon.change_image")
                        } else {
                            t!("icon.choose_image")
                        })
                        .on_click(move |_, _, cx| {
                            on_pick.update(cx, |this, cx| this.pick_custom_icon(cx));
                        }),
                )
                .child(muted(status, theme))
        }
        IconDialogMode::Mod => {
            let mods: std::collections::BTreeSet<&String> =
                profile.mods.iter().map(|m| &m.mod_id).collect();
            if mods.is_empty() {
                div().child(empty_state(IconName::Puzzle, t!("icon.no_mods"), theme))
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(mods.into_iter().map(|mod_id| {
                        let name = this.mod_names.get(mod_id).unwrap_or(mod_id).clone();
                        let (view, picked) = (view.clone(), mod_id.clone());
                        radio_row(
                            gpui::SharedString::from(mod_id),
                            name.clone(),
                            state.selected_mod_id.as_ref() == Some(mod_id),
                            cx,
                            move |_, _, cx| {
                                view.update(cx, |this, cx| {
                                    if let Some(state) = this.icon_dialog.as_mut() {
                                        state.selected_mod_id = Some(picked.clone());
                                        state.error = None;
                                    }
                                    cx.notify();
                                })
                            },
                        )
                        .child(mod_thumbnail(mod_id, 34.0, cx))
                        .child(div().min_w_0().truncate().child(name))
                    }))
            }
        }
    };

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(tabs)
        .child(body)
        .children(state.error.clone().map(Alert::error))
        .into_any_element()
}
