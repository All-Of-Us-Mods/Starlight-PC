//! Settings controls for linking and unlinking game installations.
use super::*;
use crate::backend::services::profile_service;
use crate::ui::overlay::confirm_danger;

pub(super) fn group(cx: &App) -> Group {
    let mut items = vec![
        Item::new(
            t!("settings.link_install"),
            Button::new("link-install")
                .icon(IconName::Link)
                .label(t!("settings.link_install"))
                .on_click(|_, _, cx| link(cx)),
        )
        .description(t!("settings.link_install_desc")),
    ];
    let installs = &app_settings::get(cx).game_installations;
    items.extend(installs.iter().map(|install| {
        let id = install.id.clone();
        let label = install.setup.label();
        Item::new(
            label.clone(),
            Button::new(SharedString::from(format!("unlink-{id}")))
                .label(t!("settings.unlink_install"))
                .on_click(move |_, _, cx| {
                    // Its saved game and launch settings go with it.
                    let id = id.clone();
                    confirm_danger(
                        t!("settings.unlink_title"),
                        t!("settings.unlink_desc", name = label),
                        t!("settings.unlink_install"),
                        cx,
                        move |cx| unlink(id.clone(), cx),
                    );
                }),
        )
    }));
    Group::new(t!("settings.linked_installs"), items)
}

fn link(cx: &mut App) {
    let mut settings = app_settings::get(cx).clone();
    match settings.link_current_installation() {
        Ok(()) => app_settings::update(cx, |s| s.game_installations = settings.game_installations),
        Err(e) => toast(Severity::Error, e.to_string(), cx),
    }
}

/// Unlink installation `id` unless a profile still launches through it. The
/// profile scan runs on the background executor.
fn unlink(id: String, cx: &mut App) {
    let profiles = cx
        .background_executor()
        .spawn(async { profile_service::get_profiles() });
    cx.spawn(async move |cx| {
        let profiles = profiles.await;
        cx.update(|cx| {
            let mut settings = app_settings::get(cx).clone();
            match profiles.and_then(|profiles| settings.unlink_installation(&id, &profiles)) {
                Ok(()) => {
                    app_settings::update(cx, |s| s.game_installations = settings.game_installations)
                }
                Err(e) => toast(Severity::Error, e.to_string(), cx),
            }
        });
    })
    .detach();
}
