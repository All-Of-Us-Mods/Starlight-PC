//! Persistent launch target selection for a profile.
use super::*;
use crate::ui::select::Select;

impl LibraryDetailView {
    pub(super) fn installation_picker(
        &self,
        profile: &ProfileEntry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let settings = app_settings::get(cx);
        let current = match profile.installation(settings) {
            Ok(game) => game.game_platform.display_name().to_string(),
            Err(_) => t!("profile.missing_install").to_string(),
        };
        let (ids, labels): (Vec<_>, Vec<_>) =
            std::iter::once((None, t!("profile.default_install").into()))
                .chain(
                    settings
                        .game_installations
                        .iter()
                        .map(|i| (Some(i.id.clone()), i.setup.label().into())),
                )
                .unzip();
        let selected = ids.iter().position(|id| *id == profile.installation_id);
        let view = cx.entity();
        Select::new(
            "profile-installation",
            t!("profile.launch_using"),
            labels,
            selected,
            move |ix, _, cx| {
                view.update(cx, |this, cx| this.set_installation(ids[ix].clone(), cx));
            },
        )
        .text(current)
        .disabled(
            self.bep_progress.is_some() || !self.updating_mods.is_empty() || self.running_count > 0,
        )
    }

    fn set_installation(&mut self, installation_id: Option<String>, cx: &mut Context<Self>) {
        let profile_id = self.profile_id.clone();
        cx.spawn(async move |this, cx| {
            let id = installation_id.clone();
            let result = cx
                .background_executor()
                .spawn(async move { profile_service::set_installation(&profile_id, id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        if let LoadState::Loaded(profile) = &mut this.state {
                            profile.installation_id = installation_id;
                        }
                        this.launch_error = None;
                    }
                    Err(e) => this.launch_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
