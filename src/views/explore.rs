use std::ops::Range;
use std::time::Duration;

use gpui::{
    AnyElement, Axis, ClickEvent, Context, Entity, EventEmitter, Render, ScrollStrategy,
    SharedString, Task, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use log::warn;
use rust_i18n::t;

use super::{GRID_GAP, centered, columns, gutter, page_header, with_width};
use crate::backend::api::{self, ModResponse};
use crate::theme::ActiveTheme as _;
use crate::ui::button::Button;
use crate::ui::controls::{Alert, chip, empty_state, pulsing, segmented};
use crate::ui::icon::IconName;
use crate::ui::input::{Input, InputEvent, TextInput};
use crate::ui::mod_card::{self, MOD_CARD_MIN_WIDTH};
use crate::ui::scroll::Scrollbar;

/// The API can't sort or filter by mod type, so each query fetches (up to)
/// this many mods in one request and sorts and filters them here.
const FETCH_LIMIT: u32 = 500;
/// How long typing has to pause before it searches.
const SEARCH_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug)]
pub enum ExploreEvent {
    OpenMod(String),
}

impl EventEmitter<ExploreEvent> for ExploreView {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Trending,
    Downloads,
    Updated,
    Created,
}

impl SortBy {
    const ALL: [Self; 4] = [
        Self::Trending,
        Self::Downloads,
        Self::Updated,
        Self::Created,
    ];

    fn label(self) -> SharedString {
        match self {
            SortBy::Trending => t!("explore.sort.trending").into(),
            SortBy::Downloads => t!("explore.sort.downloads").into(),
            SortBy::Updated => t!("explore.sort.updated").into(),
            SortBy::Created => t!("explore.sort.newest").into(),
        }
    }

    /// Highest first. Mods that aren't trending follow by downloads.
    fn key(self, m: &ModResponse, trending: &[String]) -> (usize, i64) {
        let key = match self {
            SortBy::Trending => {
                let rank = trending.iter().rev().position(|id| *id == m.id);
                return (rank.map_or(0, |rank| rank + 1), m.downloads as i64);
            }
            SortBy::Downloads => m.downloads as i64,
            SortBy::Updated => m.updated_at,
            SortBy::Created => m.created_at,
        };
        (0, key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeFilter {
    All,
    AllClients,
    ClientOnly,
    HostOnly,
}

impl TypeFilter {
    const ALL: [Self; 4] = [
        Self::All,
        Self::AllClients,
        Self::ClientOnly,
        Self::HostOnly,
    ];

    fn label(self) -> SharedString {
        match self {
            TypeFilter::All => t!("explore.type.all").into(),
            TypeFilter::AllClients => t!("explore.type.all_clients").into(),
            TypeFilter::ClientOnly => t!("explore.type.client_only").into(),
            TypeFilter::HostOnly => t!("explore.type.host_only").into(),
        }
    }

    /// The `mod_type` value in the API's mod responses, `None` for no filter.
    fn api_value(self) -> Option<&'static str> {
        match self {
            TypeFilter::All => None,
            TypeFilter::AllClients => Some("All Clients"),
            TypeFilter::ClientOnly => Some("Client Only"),
            TypeFilter::HostOnly => Some("Host Only"),
        }
    }

    fn matches(self, m: &ModResponse) -> bool {
        match self.api_value() {
            None => true,
            Some(value) => m
                .mod_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(value)),
        }
    }
}

pub struct ExploreView {
    /// Every mod matching `query`, or `None` until the first load.
    mods: Option<Vec<ModResponse>>,
    /// Ids of the trending mods, best first. Empty until loaded.
    trending: Vec<String>,
    error: Option<String>,
    /// `mods` after the type filter, in display order, by index.
    shown: Vec<usize>,
    query: String,
    sort: SortBy,
    type_filter: TypeFilter,
    search_input: Entity<TextInput>,
    scroll: UniformListScrollHandle,
    /// The latest search. Replacing it drops the older one, so a slow
    /// response can't land after a newer one.
    fetch: Task<()>,
}

impl ExploreView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| TextInput::new(window, cx).placeholder(|| t!("explore.search")));
        cx.subscribe(
            &search_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.search(SEARCH_DELAY, cx),
                InputEvent::Submit => this.search(Duration::ZERO, cx),
                InputEvent::Blur => {}
            },
        )
        .detach();

        let mut view = Self {
            mods: None,
            trending: Vec::new(),
            error: None,
            shown: Vec::new(),
            query: String::new(),
            sort: SortBy::Trending,
            type_filter: TypeFilter::All,
            search_input,
            scroll: UniformListScrollHandle::new(),
            fetch: Task::ready(()),
        };
        view.fetch(Duration::ZERO, cx);
        view.fetch_trending(cx);
        view
    }

    fn search(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).value().trim().to_string();
        if query != self.query {
            self.query = query;
            self.fetch(delay, cx);
        }
    }

    /// Load the mods for the current query. The previous results stay up
    /// until the new ones arrive.
    fn fetch(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let query = self.query.clone();
        self.fetch = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let result = cx
                .background_executor()
                .spawn(async move {
                    if query.is_empty() {
                        api::fetch_mods(FETCH_LIMIT, 0)
                    } else {
                        api::search_mods(&query, FETCH_LIMIT, 0)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(mods) => {
                        this.mods = Some(mods);
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.to_string()),
                }
                this.arrange(cx);
            });
        });
    }

    /// Load the trending order on its own, so a slow response holds up neither
    /// the mods nor a search.
    fn fetch_trending(&mut self, cx: &mut Context<Self>) {
        let trending = cx
            .background_executor()
            .spawn(async { api::fetch_trending_mods() });
        cx.spawn(async move |this, cx| {
            let trending = trending.await;
            let _ = this.update(cx, |this, cx| match trending {
                Ok(mods) => {
                    this.trending = mods.into_iter().map(|m| m.id).collect();
                    if this.sort == SortBy::Trending {
                        this.arrange(cx);
                    }
                }
                // Only the order suffers.
                Err(e) => warn!("loading the trending mods failed: {e}"),
            });
        })
        .detach();
    }

    /// Recompute `shown` after the mods, the sort or the filter changed.
    fn arrange(&mut self, cx: &mut Context<Self>) {
        let mods = self.mods.as_deref().unwrap_or_default();
        self.shown = (0..mods.len())
            .filter(|&ix| self.type_filter.matches(&mods[ix]))
            .collect();
        self.shown
            .sort_by_key(|&ix| std::cmp::Reverse(self.sort.key(&mods[ix], &self.trending)));
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn render_rows(
        &self,
        rows: Range<usize>,
        columns: usize,
        gutter: f32,
        cx: &mut Context<Self>,
    ) -> Vec<impl IntoElement + use<>> {
        let mods = self.mods.as_deref().unwrap_or_default();
        rows.map(|row| {
            let cards = (0..columns).map(|column| {
                // An empty cell keeps the last row's cards in their columns.
                let cell = div().flex_1().min_w_0();
                let Some(&ix) = self.shown.get(row * columns + column) else {
                    return cell;
                };
                let id = mods[ix].id.clone();
                cell.child(
                    mod_card::mod_card(format!("explore-{id}").into(), &mods[ix], cx).on_click(
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(ExploreEvent::OpenMod(id.clone()));
                        }),
                    ),
                )
            });
            div()
                .flex()
                .w_full()
                .gap(px(GRID_GAP))
                .px(px(gutter))
                .pb(px(GRID_GAP))
                .children(cards)
        })
        .collect()
    }

    fn render_results(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let gutter = gutter(width);
        let columns = columns(width - 2.0 * gutter, MOD_CARD_MIN_WIDTH);
        let theme = cx.theme();
        if self.mods.is_none() && self.error.is_none() {
            return div()
                .size_full()
                .overflow_hidden()
                .px(px(gutter))
                .child(pulsing(
                    div()
                        .grid()
                        .grid_cols(columns as u16)
                        .gap(px(GRID_GAP))
                        .children((0..columns * 6).map(|_| mod_card::mod_card_skeleton(theme))),
                ))
                .into_any_element();
        }
        if self.shown.is_empty() {
            return empty_state(IconName::Search, t!("explore.no_mods"), theme).into_any_element();
        }
        let bar = self.scroll.0.borrow().base_handle.clone();
        div()
            .relative()
            .size_full()
            .child(
                uniform_list(
                    "explore-mods",
                    self.shown.len().div_ceil(columns),
                    cx.processor(move |this, rows, _, cx| {
                        this.render_rows(rows, columns, gutter, cx)
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::new("explore-bar".into(), bar, Axis::Vertical))
            .into_any_element()
    }
}

impl Render for ExploreView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let sorts = segmented(
            "sort",
            SortBy::ALL.map(SortBy::label),
            SortBy::ALL
                .iter()
                .position(|sort| *sort == self.sort)
                .unwrap_or_default(),
            cx,
            move |ix, _, cx| {
                view.update(cx, |this, cx| {
                    this.sort = SortBy::ALL[ix];
                    this.arrange(cx);
                })
            },
        );
        let types: Vec<_> = TypeFilter::ALL
            .into_iter()
            .enumerate()
            .map(|(ix, filter)| {
                chip(
                    ("type", ix),
                    filter.label(),
                    self.type_filter == filter,
                    cx,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.type_filter = filter;
                        this.arrange(cx);
                    }),
                )
            })
            .collect();
        let error = self.error.as_ref().map(|e| {
            Alert::error(t!("explore.load_failed", error = e)).child(
                Button::new("explore-retry")
                    .small()
                    .label(t!("common.retry"))
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.error = None;
                        cx.notify();
                        this.fetch(Duration::ZERO, cx);
                        this.fetch_trending(cx);
                    })),
            )
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                centered(div())
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(16.0))
                    .pt(px(28.0))
                    .pb(px(18.0))
                    .child(page_header(t!("nav.explore")))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(200.0))
                                    .child(Input::new(&self.search_input).icon(IconName::Search)),
                            )
                            .child(sorts),
                    )
                    .child(div().flex().flex_wrap().gap_2().children(types))
                    .children(error),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(with_width(cx, |this, width, _, cx| {
                        this.render_results(width, cx)
                    })),
            )
    }
}
