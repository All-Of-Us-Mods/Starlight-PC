use gpui::{
    AnyElement, Context, Entity, Focusable as _, FontWeight, Render, SharedString, Window, div,
    prelude::*, px,
};
use log::warn;
use rust_i18n::t;
use serde_json::Value;

use crate::backend::api::{self, Server};
use crate::backend::deeplink::ServerLink;
use crate::backend::error::AppResult;
use crate::backend::services::region_service::{self, RegionInfo};
use crate::theme::{ActiveTheme as _, Theme};
use crate::ui::button::Button;
use crate::ui::controls::{
    Alert, CARD_RADIUS, Severity, card, checkbox, empty_state, pulsing, skeleton,
};
use crate::ui::icon::IconName;
use crate::ui::input::{Input, TextInput};
use crate::ui::overlay::{close_dialog, confirm_danger, open_dialog};
use crate::ui::profile_icon::thumbnail;
use crate::views::{muted, page, page_header, section_header};

pub struct ServersView {
    state: LoadState,
    /// Current contents of Among Us' `regionInfo.json`, or `None` if it could
    /// not be read.
    regions: Option<RegionInfo>,
    /// Why the region file couldn't be read, when `regions` is `None`. Kept
    /// because the reason is usually actionable — on Linux, an unset Wine
    /// prefix or Proton compat data path.
    regions_error: Option<String>,
    custom_dialog: Option<CustomServerInput>,
    notice: Option<String>,
    error: Option<String>,
}

/// Inputs for the add / edit server modal.
struct CustomServerInput {
    name: Entity<TextInput>,
    address: Entity<TextInput>,
    port: Entity<TextInput>,
    dtls: bool,
    error: Option<String>,
    /// The region being edited as it was loaded, or `None` when adding one.
    editing: Option<Value>,
}

enum LoadState {
    Loading,
    Loaded(Vec<Server>),
    Failed(String),
}

impl ServersView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::load(cx);
        Self {
            state: LoadState::Loading,
            regions: None,
            regions_error: None,
            custom_dialog: None,
            notice: None,
            error: None,
        }
    }

    /// Fetch the server list and read the current region file together.
    fn load(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (servers, regions) = cx
                .background_executor()
                .spawn(async { (api::fetch_servers(), region_service::read_region_info()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.state = match servers {
                    Ok(servers) => LoadState::Loaded(servers),
                    Err(e) => LoadState::Failed(e.to_string()),
                };
                this.set_regions(regions);
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_regions(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let regions = cx
                .background_executor()
                .spawn(async { region_service::read_region_info() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.set_regions(regions);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_regions(&mut self, regions: AppResult<RegionInfo>) {
        match regions {
            Ok(info) => {
                self.regions = Some(info);
                self.regions_error = None;
            }
            Err(e) => {
                self.regions = None;
                self.regions_error = Some(e.to_string());
            }
        }
    }

    fn add_server(&mut self, server: Server, cx: &mut Context<Self>) {
        self.error = None;
        self.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let name = server.name.clone();
                    region_service::add_server_region(&server).map(|added| (name, added))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((name, true)) => {
                        this.notice = Some(t!("servers.added", name = name).to_string())
                    }
                    Ok((name, false)) => {
                        this.notice = Some(t!("servers.already_added", name = name).to_string())
                    }
                    Err(e) => {
                        warn!("add region failed: {e}");
                        this.error = Some(e.to_string());
                    }
                }
                this.reload_regions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Add the server described by a `starlight://servers/add` link. Same path
    /// as the "Add custom server" dialog, minus the dialog.
    pub fn add_from_deep_link(&mut self, link: ServerLink, cx: &mut Context<Self>) {
        // `host` and `editable` have nowhere to live: user servers are stored
        // as Among Us regions (`regionInfo.json`), which has no field for
        // either. Logged so a link author can see they arrived.
        log::info!(
            "deep link adds server \"{}\" ({}:{}) hosted by {} (editable: {})",
            link.name,
            link.address,
            link.port,
            link.host,
            link.editable
        );
        self.error = None;
        self.notice = None;
        // A link arriving mid-add/edit wins: drop the half-filled dialog.
        if self.custom_dialog.take().is_some() {
            close_dialog(cx);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    region_service::add_custom_region(
                        &link.name,
                        &link.address,
                        link.port,
                        link.dtls,
                        link.translate_name,
                    )
                    .map(|added| (link.name, added))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((name, true)) => {
                        this.notice = Some(t!("servers.added", name = name).to_string())
                    }
                    Ok((name, false)) => {
                        this.notice = Some(t!("servers.already_added", name = name).to_string());
                    }
                    Err(e) => {
                        warn!("add region from deep link failed: {e}");
                        this.error = Some(e.to_string());
                    }
                }
                this.reload_regions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask before removing a region: a custom one's address is gone with it.
    fn confirm_remove_region(&mut self, region: Value, cx: &mut Context<Self>) {
        let view = cx.entity();
        confirm_danger(
            t!("servers.remove_title"),
            t!(
                "servers.remove_desc",
                name = region_service::region_name(&region)
            ),
            t!("profile.remove"),
            cx,
            move |cx| view.update(cx, |this, cx| this.remove_region(region.clone(), cx)),
        );
    }

    fn remove_region(&mut self, region: Value, cx: &mut Context<Self>) {
        self.error = None;
        self.notice = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { region_service::remove_region(&region) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = result {
                    warn!("remove region failed: {e}");
                    this.error = Some(e.to_string());
                }
                this.reload_regions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_custom_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_dialog(None, region_service::RegionFields::default(), window, cx);
    }

    /// Open the same dialog pre-filled with an installed region's current
    /// values; saving replaces that region in place.
    fn open_edit_dialog(&mut self, region: Value, window: &mut Window, cx: &mut Context<Self>) {
        let fields = region_service::region_fields(&region);
        self.open_dialog(Some(region), fields, window, cx);
    }

    fn open_dialog(
        &mut self,
        editing: Option<Value>,
        fields: region_service::RegionFields,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut input = |placeholder: SharedString, value: String| {
            cx.new(|cx| {
                TextInput::new(window, cx)
                    .placeholder(move || placeholder.clone())
                    .with_value(value)
            })
        };
        let name = input(t!("servers.my_server").into(), fields.name);
        let address = input("au-eu.example.com".into(), fields.address);
        let port = input(t!("servers.port").into(), fields.port.to_string());
        let focus = name.focus_handle(cx);
        self.custom_dialog = Some(CustomServerInput {
            name,
            address,
            port,
            dtls: fields.dtls,
            error: None,
            editing,
        });

        let view = cx.entity();
        open_dialog(Some(focus), cx, move |dialog, _, cx| {
            // Rebuilt every frame, so its fields are read back out of the view
            // rather than captured once.
            let Some(state) = view.read(cx).custom_dialog.as_ref() else {
                return dialog;
            };
            let field = |label: SharedString, input: &Entity<TextInput>| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(div().font_weight(FontWeight::MEDIUM).child(label))
                    .child(Input::new(input))
            };
            let (on_toggle, on_save, on_cancel) = (view.clone(), view.clone(), view.clone());
            let editing = state.editing.is_some();
            dialog
                .title(if editing {
                    t!("servers.edit_title")
                } else {
                    t!("servers.add_title")
                })
                .width(440.0)
                .child(field(t!("servers.name").into(), &state.name))
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .child(field(t!("servers.address").into(), &state.address).flex_1())
                        .child(field(t!("servers.port").into(), &state.port).w(px(96.0))),
                )
                .child(div().flex().child(checkbox(
                    "custom-dtls",
                    t!("servers.use_dtls"),
                    state.dtls,
                    false,
                    cx,
                    move |checked, _, cx| {
                        on_toggle.update(cx, |this, cx| {
                            if let Some(d) = this.custom_dialog.as_mut() {
                                d.dtls = checked;
                            }
                            cx.notify();
                        });
                    },
                )))
                .children(state.error.clone().map(Alert::error))
                // `submit_custom` closes the dialog; a rejected submit leaves
                // it open with its error shown.
                .confirm(
                    if editing {
                        t!("common.save")
                    } else {
                        t!("servers.add")
                    },
                    move |_, cx| on_save.update(cx, |this, cx| this.submit_custom(cx)),
                )
                .on_cancel(move |_, cx| {
                    on_cancel.update(cx, |this, _| this.custom_dialog = None);
                })
        });
    }

    fn submit_custom(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.custom_dialog.as_ref() else {
            return;
        };
        let name = dialog.name.read(cx).value().trim().to_string();
        let address = dialog.address.read(cx).value().trim().to_string();
        let port_text = dialog.port.read(cx).value().trim().to_string();
        let dtls = dialog.dtls;
        let editing = dialog.editing.clone();

        if name.is_empty() || address.is_empty() {
            if let Some(d) = self.custom_dialog.as_mut() {
                d.error = Some(t!("servers.name_address_required").to_string());
            }
            cx.notify();
            return;
        }
        let Ok(port) = port_text.parse::<u16>() else {
            if let Some(d) = self.custom_dialog.as_mut() {
                d.error = Some(t!("servers.port_invalid").to_string());
            }
            cx.notify();
            return;
        };
        // The same rule `update_region` enforces on save, checked here against
        // the loaded region list so a duplicate is caught while the dialog is
        // still open (and the typed address still on screen).
        let clash = self.regions.as_ref().and_then(|info| {
            region_service::conflicting_region_name(info, editing.as_ref(), &address, port)
        });
        if let Some(other) = clash {
            if let Some(d) = self.custom_dialog.as_mut() {
                d.error = Some(t!("servers.conflict", name = other).to_string());
            }
            cx.notify();
            return;
        }

        self.custom_dialog = None;
        close_dialog(cx);
        self.notice = None;
        self.error = None;
        cx.notify();

        if let Some(original) = editing {
            self.save_region_edit(original, name, address, port, dtls, cx);
            return;
        }

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    region_service::add_custom_region(
                        &name,
                        &address,
                        port,
                        dtls,
                        region_service::CUSTOM_TRANSLATE_NAME,
                    )
                    .map(|added| (name, added))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((name, true)) => {
                        this.notice = Some(t!("servers.added", name = name).to_string())
                    }
                    Ok((_, false)) => this.notice = Some(t!("servers.address_exists").to_string()),
                    Err(e) => {
                        warn!("add custom region failed: {e}");
                        this.error = Some(e.to_string());
                    }
                }
                this.reload_regions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Write an edited region back in place, found by its content when the
    /// dialog opened, so a region file changed underneath us (a lobby
    /// launch, a deep link, an in-game change) can't redirect the edit.
    fn save_region_edit(
        &mut self,
        original: Value,
        name: String,
        address: String,
        port: u16,
        dtls: bool,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let fields = region_service::RegionFields {
                        name: name.clone(),
                        address,
                        port,
                        dtls,
                    };
                    region_service::update_region(&original, &fields).map(|()| name)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(name) => this.notice = Some(t!("servers.saved", name = name).to_string()),
                    Err(e) => {
                        warn!("update region failed: {e}");
                        this.error = Some(e.to_string());
                    }
                }
                this.reload_regions(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn is_installed(&self, server: &Server) -> bool {
        self.regions.as_ref().is_some_and(|info| {
            info.regions
                .iter()
                .any(|r| region_service::region_has_server(r, &server.address, server.port))
        })
    }

    fn render_installed(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(info) = self.regions.as_ref() else {
            // Not known to have failed until the first read is done.
            if self.regions_error.is_none() && matches!(self.state, LoadState::Loading) {
                return loading_rows(2, theme);
            }
            let reason = self
                .regions_error
                .clone()
                .unwrap_or_else(|| t!("servers.regioninfo_unreadable").to_string());
            return Alert::new(Severity::Warning, reason).into_any_element();
        };
        if info.regions.is_empty() {
            return card(theme)
                .child(empty_state(
                    IconName::Globe,
                    t!("servers.no_regions"),
                    theme,
                ))
                .into_any_element();
        }

        let rows = info.regions.iter().enumerate().map(|(ix, region)| {
            let fields = region_service::region_fields(region);
            let (edit_region, remove_region) = (region.clone(), region.clone());
            // The address is what an edit actually changes, so show it.
            let target = format!(
                "{}:{}{}",
                fields.address,
                fields.port,
                if fields.dtls { " · DTLS" } else { "" }
            );
            server_row(ix, fields.name, target, theme, cx)
                .child(
                    Button::new(("edit-region", ix))
                        .ghost()
                        .small()
                        .icon(IconName::Pencil)
                        .tooltip(t!("servers.edit_tooltip"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_edit_dialog(edit_region.clone(), window, cx)
                        })),
                )
                .child(
                    Button::new(("remove-region", ix))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .tooltip(t!("servers.remove_tooltip"))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.confirm_remove_region(remove_region.clone(), cx)
                        })),
                )
        });
        card(theme).children(rows).into_any_element()
    }

    fn render_available(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let servers = match &self.state {
            LoadState::Loading => return loading_rows(4, theme),
            LoadState::Failed(e) => {
                return Alert::error(t!("servers.load_failed", error = e))
                    .child(
                        Button::new("servers-retry")
                            .small()
                            .label(t!("common.retry"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.state = LoadState::Loading;
                                cx.notify();
                                Self::load(cx);
                            })),
                    )
                    .into_any_element();
            }
            LoadState::Loaded(servers) => servers,
        };
        // Hide servers that are already configured (matched on host:port).
        let available: Vec<&Server> = servers.iter().filter(|s| !self.is_installed(s)).collect();
        if available.is_empty() {
            let text = if servers.is_empty() {
                t!("servers.none_available")
            } else {
                t!("servers.all_added")
            };
            return card(theme)
                .child(empty_state(IconName::Globe, text, theme))
                .into_any_element();
        }
        let rows = available.into_iter().enumerate().map(|(ix, server)| {
            let server_for_add = server.clone();
            let detail = t!(
                "servers.by_address",
                owner = server.owner,
                address = server.address,
                port = server.port,
            )
            .to_string();
            server_row(ix, server.name.clone(), detail, theme, cx).child(
                Button::new(("add-server", server.id as usize))
                    .small()
                    .icon(IconName::Plus)
                    .label(t!("servers.add"))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.add_server(server_for_add.clone(), cx)
                    })),
            )
        });
        card(theme).children(rows).into_any_element()
    }
}

/// A row of a card listing servers; add its buttons as children.
fn server_row(ix: usize, name: String, detail: String, theme: &Theme, cx: &gpui::App) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_4()
        .py(px(10.0))
        .when(ix > 0, |el| el.border_t_1().border_color(theme.border))
        .child(thumbnail(None, IconName::Globe, 36.0, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .ml_1()
                .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                .child(muted(detail, theme).truncate()),
        )
}

fn loading_rows(count: usize, theme: &Theme) -> AnyElement {
    pulsing(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children((0..count).map(|_| {
                skeleton(theme)
                    .w_full()
                    .h(px(56.0))
                    .rounded(px(CARD_RADIUS))
            })),
    )
    .into_any_element()
}

impl Render for ServersView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        page("servers-page").child(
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
                        .child(
                            page_header(t!("nav.servers")).child(
                                Button::new("add-custom-server")
                                    .icon(IconName::Plus)
                                    .label(t!("servers.add_custom"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_custom_dialog(window, cx)
                                    })),
                            ),
                        )
                        .child(muted(t!("servers.description"), &theme)),
                )
                .children(self.error.clone().map(|message| {
                    Alert::error(message).on_close(
                        "servers-error-close",
                        cx.listener(|this, _, _window, cx| {
                            this.error = None;
                            cx.notify();
                        }),
                    )
                }))
                .children(self.notice.clone().map(|message| {
                    Alert::new(Severity::Success, message).on_close(
                        "servers-notice-close",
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
                        .child(section_header(t!("servers.installed_regions")))
                        .child(self.render_installed(&theme, cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(section_header(t!("servers.available")))
                        .child(self.render_available(&theme, cx)),
                ),
        )
    }
}
