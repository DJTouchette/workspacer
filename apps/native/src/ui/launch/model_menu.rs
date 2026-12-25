//! The model menu: one pill that names the harness, model and effort, and a
//! popover to change them together. A rail on the left holds Favorites and
//! each harness; the middle lists models (search covers every harness); the
//! right column holds the chosen model's thinking level and context window;
//! the footer holds access.
//!
//! It serves two places. On New Agent ([`Target::Launch`]) it edits the
//! draft, and a model on another harness switches the harness. On a running
//! session ([`Target::Session`]) each pick is applied to the session at once
//! (`SetModel`, `SetEffort`, `SetPermission`). It offers the session's own
//! harness and the provider the conversation can switch to, which is a
//! handoff (`switch_session_provider`).
use super::*;
use gpui::{AnyElement, Bounds, MouseButton, Pixels};
use gpui_component::tooltip::Tooltip;
use wks_native::launch::{ModelChoice, account_slot, catalog_slot};
use wks_native::shell::navigation::FavoriteModel;

/// What the open menu edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Target {
    Launch,
    Session,
}

/// The rail's selection: starred models, or one harness's catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Tab {
    Favorites,
    Harness(String),
}

pub(in crate::ui) struct ModelMenuUi {
    pub(in crate::ui) open: Option<Target>,
    pub(in crate::ui) tab: Tab,
    pub(in crate::ui) query: Entity<InputState>,
    /// Where each pill was last laid out: the menu opens against it.
    pub(in crate::ui) launch_anchor: Bounds<Pixels>,
    pub(in crate::ui) session_anchor: Bounds<Pixels>,
    /// The session a [`Target::Session`] menu was opened for: selecting
    /// another closes it rather than applying picks to the wrong agent.
    pub(in crate::ui) session: Option<wks_native::kernel::SessionId>,
    _query_changes: gpui::Subscription,
}

impl ModelMenuUi {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let _query_changes = cx.subscribe_in(
            &query,
            window,
            |this: &mut Workspace, _, event: &gpui_component::input::InputEvent, window, cx| {
                match event {
                    gpui_component::input::InputEvent::Change => cx.notify(),
                    gpui_component::input::InputEvent::PressEnter { .. } => {
                        if let Some(row) = this.menu_rows(cx).into_iter().next() {
                            this.pick_menu_row(&row, window, cx);
                            this.close_model_menu(window, cx);
                        }
                    }
                    _ => {}
                }
            },
        );
        Self {
            open: None,
            tab: Tab::Favorites,
            query,
            launch_anchor: Bounds::default(),
            session_anchor: Bounds::default(),
            session: None,
            _query_changes,
        }
    }
}

/// One harness the menu offers.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct Harness {
    pub(in crate::ui) slot: String,
    pub(in crate::ui) provider: Provider,
    /// The ACP agent id; empty for a built-in.
    pub(in crate::ui) agent: String,
    pub(in crate::ui) name: String,
}

/// One model row.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct Row {
    pub(in crate::ui) harness: Harness,
    /// The exact ID; empty for the harness's own default.
    pub(in crate::ui) model: String,
    pub(in crate::ui) label: String,
    pub(in crate::ui) detail: Option<String>,
    pub(in crate::ui) favorite: bool,
}

/// The selector suffix of a row: `<slot>/<model>`, `default` for the default.
fn row_key(row: &Row) -> String {
    let model = if row.model.is_empty() {
        "default"
    } else {
        row.model.as_str()
    };
    format!("{}/{model}", row.harness.slot)
}

/// A catalog model as a row (named as the launch menu names it).
fn catalog_row(harness: &Harness, model: &ModelChoice, favorites: &[FavoriteModel]) -> Row {
    let label = model_name(model);
    let pretty = wks_native::launch::model_catalog::model_display_name;
    let same = label.eq_ignore_ascii_case(&model.id) || pretty(&label) == pretty(&model.id);
    Row {
        harness: harness.clone(),
        model: model.id.clone(),
        label,
        detail: (!same).then(|| model.id.clone()),
        favorite: favorites
            .iter()
            .any(|f| f.harness == harness.slot && f.model == model.id),
    }
}

/// The rows for `tab` and `query`: a search covers every offered harness;
/// otherwise Favorites in star order, or a harness's default then its
/// catalog. A starred ID its catalog does not list still shows, by its
/// pretty name, so a favorite never silently disappears.
pub(in crate::ui) fn rows(
    harnesses: &[Harness],
    known: &std::collections::BTreeMap<String, Vec<ModelChoice>>,
    favorites: &[FavoriteModel],
    tab: &Tab,
    query: &str,
) -> Vec<Row> {
    let catalog = |h: &Harness| known.get(&h.slot).map(Vec::as_slice).unwrap_or_default();
    let favorite_rows = || -> Vec<Row> {
        favorites
            .iter()
            .filter_map(|f| {
                let harness = harnesses.iter().find(|h| h.slot == f.harness)?;
                Some(match catalog(harness).iter().find(|m| m.id == f.model) {
                    Some(model) => catalog_row(harness, model, favorites),
                    None => Row {
                        harness: harness.clone(),
                        model: f.model.clone(),
                        label: wks_native::launch::model_catalog::model_display_name(&f.model),
                        detail: Some(f.model.clone()),
                        favorite: true,
                    },
                })
            })
            .collect()
    };
    let harness_rows = |h: &Harness| -> Vec<Row> {
        std::iter::once(Row {
            harness: h.clone(),
            model: String::new(),
            label: format!("{} default", h.name),
            detail: None,
            favorite: false,
        })
        .chain(catalog(h).iter().map(|m| catalog_row(h, m, favorites)))
        .collect()
    };
    let query = query.trim().to_lowercase();
    if !query.is_empty() {
        let mut seen = std::collections::BTreeSet::new();
        return favorite_rows()
            .into_iter()
            .chain(harnesses.iter().flat_map(harness_rows))
            .filter(|row| {
                row.label.to_lowercase().contains(&query)
                    || row.model.to_lowercase().contains(&query)
                    || row.harness.name.to_lowercase().contains(&query)
            })
            .filter(|row| seen.insert(row_key(row)))
            .collect();
    }
    match tab {
        Tab::Favorites => favorite_rows(),
        Tab::Harness(slot) => harnesses
            .iter()
            .find(|h| &h.slot == slot)
            .map(harness_rows)
            .unwrap_or_default(),
    }
}

/// "Ctrl 1" / "⌘1" for the Nth favorite (1-based), up to 9.
fn shortcut_label(n: usize) -> &'static str {
    const MAC: [&str; 9] = ["⌘1", "⌘2", "⌘3", "⌘4", "⌘5", "⌘6", "⌘7", "⌘8", "⌘9"];
    const OTHER: [&str; 9] = [
        "Ctrl 1", "Ctrl 2", "Ctrl 3", "Ctrl 4", "Ctrl 5", "Ctrl 6", "Ctrl 7", "Ctrl 8", "Ctrl 9",
    ];
    let table = if cfg!(target_os = "macos") {
        MAC
    } else {
        OTHER
    };
    table[n.clamp(1, 9) - 1]
}

const RAIL: f32 = 44.;
const LIST: f32 = 300.;
const SIDE: f32 = 180.;
const BODY_HEIGHT: f32 = 300.;
/// The pill's widest: a long model name truncates.
pub(in crate::ui) const PILL_MAX: f32 = 280.;

impl Workspace {
    /// The harnesses the open menu offers: every built-in and configured ACP
    /// agent on New Agent, the session's own on a session.
    pub(in crate::ui) fn menu_harnesses(&self) -> Vec<Harness> {
        let builtin = |provider: &Provider| Harness {
            slot: catalog_slot(provider, ""),
            provider: provider.clone(),
            agent: String::new(),
            name: provider.label().to_owned(),
        };
        // A session offers its own harness, and the provider it can switch
        // to inside the same conversation (see `switch_session_provider`).
        if self.model_menu.open == Some(Target::Session) {
            return self
                .selected_session()
                .map(|s| {
                    std::iter::once(builtin(&s.provider))
                        .chain(
                            wks_native::launch::handoff::target(s)
                                .ok()
                                .filter(|_| !s.stopped())
                                .map(|other| builtin(&other)),
                        )
                        .collect()
                })
                .unwrap_or_default();
        }
        HARNESSES
            .iter()
            .map(builtin)
            .chain(self.view.launch.acp_agents.iter().map(|agent| Harness {
                slot: catalog_slot(&Provider::Acp, &agent.id),
                provider: Provider::Acp,
                agent: agent.id.clone(),
                name: agent.name.clone(),
            }))
            .collect()
    }

    /// The catalogs the menu reads: everything loaded, with New Agent's own
    /// current list overlaid (it may be newer than the background copy).
    fn menu_catalogs(&self) -> std::collections::BTreeMap<String, Vec<ModelChoice>> {
        let mut known = self.view.launch.known.clone();
        let current = &self.view.launch.catalog;
        if !current.models.is_empty() {
            known.insert(current.key.known_slot(), current.models.clone());
        }
        // Claude's rows are the models of the account the menu is about; its
        // default account's until that list is in.
        let account = known.remove(&account_slot(&self.menu_account()));
        if let Some(models) = account {
            known.insert(account_slot(""), models);
        }
        known
    }

    /// The launch profile whose models the open menu lists for Claude: the
    /// session's, or the one New session will start on. Empty: the default.
    fn menu_account(&self) -> String {
        match self.model_menu.open {
            Some(Target::Session) => self
                .selected_session()
                .map(|s| self.extras.profiles.catalog_account(&s.profile_id))
                .unwrap_or_default(),
            _ => self.launch_account(),
        }
    }

    pub(in crate::ui) fn menu_rows(&self, cx: &App) -> Vec<Row> {
        let query = self.model_menu.query.read(cx).value().to_string();
        rows(
            &self.menu_harnesses(),
            &self.menu_catalogs(),
            &self.settings.favorite_models,
            &self.model_menu.tab,
            &query,
        )
    }

    /// Favorites the open menu offers, in star order: the targets of the
    /// number shortcuts.
    fn menu_favorites(&self) -> Vec<Row> {
        rows(
            &self.menu_harnesses(),
            &self.menu_catalogs(),
            &self.settings.favorite_models,
            &Tab::Favorites,
            "",
        )
    }

    /// The slot and model the menu shows as chosen.
    fn menu_current(&self, cx: &App) -> (String, String) {
        match self.model_menu.open {
            Some(Target::Session) => self
                .selected_session()
                .map(|s| (catalog_slot(&s.provider, ""), s.model.clone()))
                .unwrap_or_default(),
            _ => {
                let model = if self.model_choice == "__custom" {
                    self.model.read(cx).value().trim().to_owned()
                } else {
                    self.model_choice.clone()
                };
                (catalog_slot(&self.provider, &self.acp_agent), model)
            }
        }
    }

    pub(in crate::ui) fn open_model_menu(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target == Target::Launch && self.launch_busy() {
            return;
        }
        if target == Target::Session && !self.supported_session() {
            return;
        }
        self.model_menu.open = Some(target);
        self.model_menu.session = match target {
            Target::Session => self.view.sessions.selected.clone(),
            Target::Launch => None,
        };
        self.model_menu
            .query
            .update(cx, |input, cx| input.set_value("", window, cx));
        let (slot, _) = self.menu_current(cx);
        self.model_menu.tab = if self.menu_favorites().is_empty() {
            Tab::Harness(slot)
        } else {
            Tab::Favorites
        };
        // Every offered harness's list, so Favorites and search can name
        // models on harnesses not chosen yet.
        let cwd = match target {
            Target::Session => self
                .selected_session()
                .map(|s| s.cwd.to_string())
                .unwrap_or_default(),
            Target::Launch => self.projects.cwd.clone(),
        };
        let keys = self
            .menu_harnesses()
            .into_iter()
            .map(|h| wks_native::launch::CatalogKey {
                cwd: if h.provider.is_claude() {
                    String::new()
                } else {
                    cwd.clone()
                },
                agent: if h.provider.is_claude() {
                    self.menu_account()
                } else {
                    h.agent
                },
                provider: h.provider,
            })
            .collect();
        self.command(Command::PrefetchModels(keys), cx);
        self.model_menu
            .query
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Close a menu whose subject went away: New Agent once a launch is on
    /// its way or the page is left, a session's once another is selected or
    /// the conversation is no longer shown.
    pub(in crate::ui) fn settle_model_menu(&mut self) {
        let stale = match self.model_menu.open {
            Some(Target::Launch) => !self.new_session || self.launch_busy(),
            Some(Target::Session) => {
                self.new_session
                    || self.screen != Screen::Conversation
                    || self.view.sessions.selected != self.model_menu.session
                    || !self.supported_session()
            }
            None => false,
        };
        if stale {
            self.model_menu.open = None;
        }
    }

    pub(in crate::ui) fn close_model_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.model_menu.open.take();
        match target {
            Some(Target::Launch) => {
                self.prompt.update(cx, |input, cx| input.focus(window, cx));
            }
            Some(Target::Session) => {
                self.composer
                    .update(cx, |input, cx| input.focus(window, cx));
            }
            None => {}
        }
        cx.notify();
    }

    /// Choose `row`. New Agent: switch to its harness when it is another,
    /// then select the model. A session: change its model now, keeping its
    /// context window when the new model offers it.
    pub(in crate::ui) fn pick_menu_row(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.model_menu.open {
            Some(Target::Launch) => self.pick_launch_model(row, window, cx),
            Some(Target::Session) => self.pick_session_model(row, cx),
            None => {}
        }
        cx.notify();
    }

    fn pick_launch_model(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        if self.launch_busy() {
            return;
        }
        let h = &row.harness;
        if h.provider == Provider::Acp {
            self.choose_acp_agent(h.agent.clone(), window, cx);
        } else {
            self.choose_provider(h.provider.clone(), window, cx);
        }
        self.load_models(false, cx);
        let catalog = self.menu_catalogs().remove(&h.slot).unwrap_or_default();
        let listed = catalog.iter().find(|m| m.id == row.model);
        if row.model.is_empty() || listed.is_some() {
            self.model_choice = row.model.clone();
            self.context_window = listed.and_then(|m| m.windows.first()).copied();
        } else {
            // A starred ID the catalog does not list: sent as typed.
            self.model_choice = "__custom".into();
            let id = row.model.clone();
            self.model
                .update(cx, |input, cx| input.set_value(id, window, cx));
            self.context_window = None;
        }
        let choice = self.model_choice.clone();
        self.model_picker.update(cx, |picker, cx| {
            picker.set_selected_value(&choice, window, cx)
        });
        self.reconcile_effort(window, cx);
    }

    fn pick_session_model(&mut self, row: &Row, cx: &mut Context<Self>) {
        let Some(session) = self.selected_session().cloned() else {
            return;
        };
        if row.harness.provider != session.provider {
            self.switch_session_provider(&session, row, cx);
            return;
        }
        if row.model.is_empty() || row.model == session.model {
            return;
        }
        let windows = self
            .menu_catalogs()
            .get(&row.harness.slot)
            .and_then(|c| c.iter().find(|m| m.id == row.model))
            .map(|m| m.windows.clone())
            .unwrap_or_default();
        let context_window = session_window(&session)
            .filter(|w| windows.contains(w))
            .or_else(|| windows.first().copied());
        self.act(
            Action::SetModel {
                model: row.model.clone(),
                context_window,
                effort: None,
            },
            cx,
        );
    }

    /// A model on the other provider: the conversation goes on there. The
    /// hub writes its digest of the session, a new agent of that provider
    /// starts in the same folder with it and `continuesFrom` this one, and
    /// this one's agent ends; the timeline shows both, a divider between.
    fn switch_session_provider(&mut self, session: &Session, row: &Row, cx: &mut Context<Self>) {
        if self.view.launch.handoff.is_some() || self.view.launch.creating {
            self.extras.notice = "A switch or launch is already in progress".into();
            return;
        }
        let windows = self
            .menu_catalogs()
            .get(&row.harness.slot)
            .and_then(|c| c.iter().find(|m| m.id == row.model))
            .map(|m| m.windows.clone())
            .unwrap_or_default();
        let request = wks_native::launch::handoff::switch(
            session,
            wks_native::controller::NewSession {
                provider: row.harness.provider.clone(),
                model: row.model.clone(),
                context_window: windows.first().copied(),
                ..Default::default()
            },
        );
        if let Err(error) = request.validate(session) {
            self.extras.notice = error.to_string();
            return;
        }
        match self.controller.command(Command::Handoff(request)) {
            // The controller's notice says when the new agent is up.
            Ok(()) => self.model_menu.open = None,
            Err(error) => self.extras.notice = error.to_string(),
        }
        cx.notify();
    }

    fn toggle_menu_favorite(&mut self, row: &Row, cx: &mut Context<Self>) {
        self.settings.toggle_favorite(&row.harness.slot, &row.model);
        self.save_settings(cx);
    }

    /// Ctrl/Cmd+N: the Nth favorite, when there is one.
    fn pick_favorite(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.menu_favorites().into_iter().nth(n.wrapping_sub(1)) {
            Some(row) => {
                self.pick_menu_row(&row, window, cx);
                self.close_model_menu(window, cx);
                true
            }
            None => false,
        }
    }

    /// Pick a context window. New Agent: the launch's window. A session:
    /// change it now, as a model change to the same model; its current
    /// window again sends nothing.
    fn pick_menu_window(&mut self, tokens: u64, cx: &mut Context<Self>) {
        match self.model_menu.open {
            Some(Target::Session) => {
                let Some(session) = self.selected_session() else {
                    return;
                };
                if session.model.is_empty() || session_window(session) == Some(tokens) {
                    return;
                }
                let model = session.model.clone();
                self.act(
                    Action::SetModel {
                        model,
                        context_window: Some(tokens),
                        effort: None,
                    },
                    cx,
                );
            }
            _ => {
                if !self.launch_busy() {
                    self.context_window = Some(tokens);
                }
            }
        }
        cx.notify();
    }

    /// The thinking levels the chosen model takes, the one chosen ("" =
    /// default), and the chosen model's context windows with the one in use.
    fn menu_effort(&self) -> (Vec<String>, String, Vec<u64>, Option<u64>) {
        match self.model_menu.open {
            Some(Target::Session) => {
                let Some(s) = self.selected_session() else {
                    return Default::default();
                };
                let catalogs = self.menu_catalogs();
                let catalog = catalogs
                    .get(&catalog_slot(&s.provider, ""))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let model = session_catalog_model(catalog, &s.model);
                (
                    wks_native::launch::effort_levels(&s.provider, model, catalog),
                    s.effort.clone(),
                    model.map(|m| m.windows.clone()).unwrap_or_default(),
                    session_window(s),
                )
            }
            _ => {
                let (levels, _) = self.effort_options();
                let windows = self
                    .catalog_models
                    .iter()
                    .find(|m| m.id == self.model_choice)
                    .map(|m| m.windows.clone())
                    .unwrap_or_default();
                (levels, self.effort.clone(), windows, self.context_window)
            }
        }
    }

    fn pick_menu_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        match self.model_menu.open {
            Some(Target::Session) => {
                let current = self.selected_session().map(|s| s.effort.clone());
                if !effort.is_empty() && current.as_deref() != Some(effort.as_str()) {
                    self.act(Action::SetEffort(effort), cx);
                }
            }
            Some(Target::Launch) if !self.launch_busy() => {
                self.effort = effort;
                self.effort_key.clear();
            }
            _ => {}
        }
        cx.notify();
    }

    fn pick_menu_access(&mut self, mode: Permission, cx: &mut Context<Self>) {
        match self.model_menu.open {
            Some(Target::Session) => {
                let Some(provider) = self.selected_session().map(|s| s.provider.clone()) else {
                    return;
                };
                let Ok(wire) = mode.wire(&provider) else {
                    return;
                };
                self.extras.access_switching = true;
                self.act(
                    Action::SetPermission {
                        mode: wire.to_owned(),
                        label: mode.label().to_owned(),
                    },
                    cx,
                );
            }
            Some(Target::Launch) if !self.launch_busy() => self.permission = mode,
            _ => {}
        }
        cx.notify();
    }

    /// The pill's words: the model (or the harness's default) and a chosen
    /// thinking level.
    fn launch_pill_text(&self, cx: &App) -> String {
        let model = match self.model_choice.as_str() {
            "" => format!("{} default", self.harness_name()),
            "__custom" => {
                let id = self.model.read(cx).value().trim().to_owned();
                if id.is_empty() {
                    "Custom model".to_owned()
                } else {
                    wks_native::launch::model_catalog::model_display_name(&id)
                }
            }
            id => self
                .catalog_models
                .iter()
                .find(|m| m.id == id)
                .map(model_name)
                .unwrap_or_else(|| wks_native::launch::model_catalog::model_display_name(id)),
        };
        if self.effort.is_empty() {
            model
        } else {
            format!("{model} {}", wks_native::launch::effort_label(&self.effort))
        }
    }

    /// New Agent's one model control: the harness mark, the model and its
    /// thinking level; a click opens the menu above it.
    pub(in crate::ui) fn render_launch_model_pill(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let open = self.model_menu.open == Some(Target::Launch);
        let full = self.permission == Permission::FullAccess;
        chrome::interactive_control(div().id("launch-model-menu"), p, !busy)
            .debug_selector(|| "launch-model-menu".into())
            .relative()
            .max_w(px(PILL_MAX))
            .min_w_0()
            .flex_shrink_0()
            .h(px(control::HEIGHT_SM))
            .pl_2()
            .pr(px(6.))
            .rounded_full()
            .bg(rgb(p.selected))
            .when(open, |d| d.bg(rgb(p.border)))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(scale::META))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if busy { p.disabled } else { p.text }))
            .child(chrome::measure(
                cx.entity().downgrade(),
                // Read only when the menu opens, after a click on the
                // drawn pill: no redraw is needed when it moves.
                |this: &mut Self, bounds, _| {
                    this.model_menu.launch_anchor = bounds;
                    false
                },
            ))
            .child(chrome::provider_glyph(&self.provider, icon_size::LG, p))
            .child(div().min_w_0().truncate().child(self.launch_pill_text(cx)))
            .when(full, |d| {
                d.child(
                    div()
                        .debug_selector(|| "launch-model-menu-full-access".into())
                        .flex_shrink_0()
                        .text_color(rgb(p.warning))
                        .child(Permission::FullAccess.label()),
                )
            })
            .child(
                Icon::new(if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size(px(icon_size::XS))
                .text_color(rgb(p.muted)),
            )
            .when(!busy, |d| {
                d.hover(|s| s.bg(rgb(p.border)))
                    .tooltip(|window, cx| {
                        Tooltip::new("Model, thinking level and access").build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.model_menu.open.is_some() {
                            this.close_model_menu(window, cx)
                        } else {
                            this.open_model_menu(Target::Launch, window, cx)
                        }
                    }))
            })
    }

    /// The open menu over everything, against its pill, with a backdrop that
    /// closes it.
    pub(in crate::ui) fn render_model_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let target = self.model_menu.open?;
        let p = self.palette();
        let anchor = match target {
            Target::Launch => self.model_menu.launch_anchor,
            Target::Session => self.model_menu.session_anchor,
        };
        // Toward the room: up from a pill low in the window (the composer),
        // down from one high (the title chip).
        let below = anchor.center().y < window.viewport_size().height / 2.;
        let (corner, at) = if below {
            (
                gpui::Corner::TopLeft,
                gpui::point(anchor.left(), anchor.bottom() + px(6.)),
            )
        } else {
            (
                gpui::Corner::BottomLeft,
                gpui::point(anchor.left(), anchor.top() - px(6.)),
            )
        };
        let workspace = cx.entity().downgrade();
        let close = move |_: &gpui::MouseDownEvent, window: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |this, cx| this.close_model_menu(window, cx));
        };
        let menu =
            div()
                .id("model-menu")
                .debug_selector(|| "model-menu".into())
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .key_context("ModelMenu")
                .on_action(cx.listener(|this, _: &ModelMenuClose, window, cx| {
                    this.close_model_menu(window, cx)
                }))
                // Ctrl/Cmd+1…9 have no binding; the keys come here unclaimed.
                .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    let keys = &event.keystroke;
                    let platform = if cfg!(target_os = "macos") {
                        keys.modifiers.platform
                    } else {
                        keys.modifiers.control
                    };
                    if platform
                        && let Ok(n) = keys.key.parse::<usize>()
                        && (1..=9).contains(&n)
                        && this.pick_favorite(n, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .w(px(RAIL + LIST + SIDE))
                .flex()
                .flex_col()
                .rounded(px(p.panel_radius))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.surface))
                .shadow(chrome::floating_shadow(p))
                .overflow_hidden()
                .child(
                    div()
                        .h(px(BODY_HEIGHT))
                        .flex()
                        .child(self.render_menu_rail(cx))
                        .child(self.render_menu_list(cx))
                        .child(self.render_menu_side(cx)),
                )
                .child(self.render_menu_footer(cx));
        let layer = div()
            .id("model-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, close.clone())
            .on_mouse_down(MouseButton::Right, close)
            .child(
                gpui::anchored()
                    .anchor(corner)
                    .position(at)
                    .snap_to_window_with_margin(px(8.))
                    .child(menu),
            );
        Some(gpui::deferred(layer).with_priority(2).into_any_element())
    }

    fn render_menu_rail(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let searching = !self.model_menu.query.read(cx).value().trim().is_empty();
        let tab_button = |id: String, active: bool, mark: AnyElement, tip: String| {
            let selector = format!("model-menu-tab-{id}");
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .size(px(control::HEIGHT_SM))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(p.control_radius))
                .cursor_pointer()
                .when(active && !searching, |d| d.bg(rgb(p.selected)))
                .hover(|s| s.bg(rgb(p.selected)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(mark)
        };
        let favorites = tab_button(
            "favorites".into(),
            self.model_menu.tab == Tab::Favorites,
            Icon::new(IconName::Star)
                .size(px(icon_size::XL))
                .text_color(rgb(if self.model_menu.tab == Tab::Favorites {
                    p.accent
                } else {
                    p.muted
                }))
                .into_any_element(),
            "Favorites".into(),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.model_menu.tab = Tab::Favorites;
            cx.notify();
        }));
        div()
            .w(px(RAIL))
            .flex_shrink_0()
            .py_2()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .border_r_1()
            .border_color(rgb(p.border))
            .child(favorites)
            .child(div().w(px(20.)).h(px(1.)).my_1().bg(rgb(p.border)))
            .children(self.menu_harnesses().into_iter().map(|h| {
                let tab = Tab::Harness(h.slot.clone());
                let active = self.model_menu.tab == tab;
                // An agent's tooltip says whether it can start (a missing
                // command, a config problem).
                let tip = match self.view.launch.acp_agents.iter().find(|a| a.id == h.agent) {
                    Some(agent) if h.provider == Provider::Acp => {
                        format!("{} · {}", h.name, acp_agent_detail(agent))
                    }
                    _ => h.name.clone(),
                };
                tab_button(
                    h.slot.replace('/', "-"),
                    active,
                    chrome::provider_glyph(&h.provider, icon_size::XL, p),
                    tip,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model_menu.tab = tab.clone();
                    cx.notify();
                }))
            }))
    }

    fn render_menu_list(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let rows = self.menu_rows(cx);
        let (current_slot, current_model) = self.menu_current(cx);
        let favorites = self.menu_favorites();
        let shortcut = |row: &Row| {
            favorites
                .iter()
                .position(|f| f.harness.slot == row.harness.slot && f.model == row.model)
                .filter(|ix| *ix < 9)
                .map(|ix| shortcut_label(ix + 1))
        };
        let searching = !self.model_menu.query.read(cx).value().trim().is_empty();
        let empty = match (&self.model_menu.tab, searching) {
            (_, true) => "No model matches.",
            (Tab::Favorites, false) => "Star a model to keep it here.",
            (Tab::Harness(_), false) => "Loading models…",
        };
        let can_star = self.model_menu.open == Some(Target::Launch)
            || self.model_menu.open == Some(Target::Session);
        div()
            .w(px(LIST))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .debug_selector(|| "model-menu-search".into())
                    .px_2()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Search)
                            .size(px(icon_size::SM))
                            .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.model_menu.query).appearance(false)),
                    ),
            )
            .child(
                div()
                    .id("model-menu-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(rows.is_empty(), |d| {
                        d.child(
                            div()
                                .p_3()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.muted))
                                .child(empty),
                        )
                    })
                    .children(rows.into_iter().map(|row| {
                        let key = row_key(&row);
                        let chosen = row.harness.slot == current_slot && row.model == current_model;
                        let keycap_text = shortcut(&row);
                        let star_row = row.clone();
                        let pick_row = row.clone();
                        let selector = format!("model-menu-row-{key}");
                        let star_selector = format!("model-menu-star-{key}");
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .group("model-row")
                            .min_h(px(control::HEIGHT_SM))
                            .px_2()
                            .rounded(px(p.control_radius))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(p.selected)))
                            .when(chosen, |d| d.bg(rgb(p.selected)))
                            .child(chrome::provider_glyph(
                                &row.harness.provider,
                                icon_size::LG,
                                p,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(scale::BODY))
                                            .text_color(rgb(p.text))
                                            .child(row.label.clone()),
                                    )
                                    .when(chosen, |d| {
                                        d.child(
                                            Icon::new(IconName::Check)
                                                .size(px(icon_size::SM))
                                                .text_color(rgb(p.accent)),
                                        )
                                    })
                                    .when_some(row.detail.clone(), |d, detail| {
                                        d.child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(scale::CAPTION))
                                                .text_color(rgb(p.muted))
                                                .child(detail),
                                        )
                                    }),
                            )
                            .when_some(keycap_text, |d, text| d.child(keycap(text, p)))
                            .when(can_star && !row.model.is_empty(), |d| {
                                let favorite = row.favorite;
                                d.child(
                                    div()
                                        .id(SharedString::from(star_selector.clone()))
                                        .debug_selector(move || star_selector.clone())
                                        .flex_shrink_0()
                                        .p(px(2.))
                                        .rounded(px(radius::TAG))
                                        // Shown on the row's hover; still
                                        // hit-testable (opacity, not
                                        // visibility).
                                        .when(!favorite, |d| {
                                            d.opacity(0.)
                                                .group_hover("model-row", |s| s.opacity(1.))
                                        })
                                        .hover(|s| s.bg(rgb(p.border)))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(if favorite {
                                                "Remove from favorites"
                                            } else {
                                                "Add to favorites"
                                            })
                                            .build(window, cx)
                                        })
                                        .child(
                                            Icon::new(if favorite {
                                                IconName::Star
                                            } else {
                                                IconName::StarOff
                                            })
                                            .size(px(icon_size::SM))
                                            .text_color(rgb(if favorite {
                                                p.warning
                                            } else {
                                                p.muted
                                            })),
                                        )
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_menu_favorite(&star_row, cx);
                                        })),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_menu_row(&pick_row, window, cx)
                            }))
                    })),
            )
    }

    fn render_menu_side(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        // A session's menu on the other provider's tab: what a pick there
        // does, instead of the current model's levels.
        if self.model_menu.open == Some(Target::Session)
            && let Some(s) = self.selected_session()
            && let Tab::Harness(slot) = &self.model_menu.tab
            && *slot != catalog_slot(&s.provider, "")
        {
            let other = self
                .menu_harnesses()
                .into_iter()
                .find(|h| &h.slot == slot)
                .map(|h| h.name)
                .unwrap_or_default();
            return div()
                .debug_selector(|| "model-menu-switch-note".into())
                .w(px(SIDE))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("Switch to {other}")),
                )
                .child(format!(
                    "This conversation continues with {other} in the same folder. It starts \
                     from a summary of everything so far, which stays above a divider. The \
                     {} agent is ended.",
                    s.provider.label()
                ));
        }
        let (levels, chosen, windows, window_choice) = self.menu_effort();
        let session = self.model_menu.open == Some(Target::Session);
        let (_, model) = self.menu_current(cx);
        let heading = |text: &'static str| {
            div()
                .px_2()
                .pt_2()
                .pb_1()
                .text_size(px(scale::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(text)
        };
        let option = |id: String, label: String, active: bool| {
            let selector = format!("model-menu-{id}");
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector.clone())
                .h(px(control::HEIGHT_SM))
                .px_2()
                .rounded(px(p.control_radius))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.selected)))
                .text_size(px(scale::BODY))
                .text_color(rgb(if active { p.text } else { p.prose }))
                .child(label)
                .when(active, |d| {
                    d.child(
                        Icon::new(IconName::Check)
                            .size(px(icon_size::SM))
                            .text_color(rgb(p.accent)),
                    )
                })
        };
        // A session's level is whatever it runs at: no "default" to go back
        // to, so a session shows the row only while it runs at the
        // provider's default, marked, and choosing it sends nothing.
        let default_effort = (!session || chosen.is_empty()).then(|| {
            option("effort-default".into(), "Default".into(), chosen.is_empty())
                .on_click(cx.listener(|this, _, _, cx| this.pick_menu_effort(String::new(), cx)))
        });
        div()
            .w(px(SIDE))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .p_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(heading("Thinking level"))
                    .child(
                        div()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(if model.is_empty() {
                                String::new()
                            } else {
                                wks_native::launch::model_catalog::model_display_name(&model)
                            }),
                    ),
            )
            .when(levels.is_empty(), |d| {
                d.child(
                    div()
                        .px_2()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child("This model has no levels to choose."),
                )
            })
            .when(!levels.is_empty(), |d| d.children(default_effort))
            .children(levels.into_iter().map(|level| {
                let active = level == chosen;
                let pick = level.clone();
                option(
                    format!("effort-{level}"),
                    wks_native::launch::effort_label(&level),
                    active,
                )
                .on_click(
                    cx.listener(move |this, _, _, cx| this.pick_menu_effort(pick.clone(), cx)),
                )
            }))
            .when(!windows.is_empty(), |d| {
                d.child(heading("Context window"))
                    .children(windows.into_iter().map(|tokens| {
                        option(
                            format!("window-{tokens}"),
                            context_label(tokens),
                            window_choice == Some(tokens),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.pick_menu_window(tokens, cx)),
                        )
                    }))
            })
    }

    fn render_menu_footer(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let (provider, current) = match self.model_menu.open {
            Some(Target::Session) => match self.selected_session() {
                Some(s) => (
                    s.provider.clone(),
                    Permission::from_wire(&s.provider, s.access_mode()),
                ),
                None => (Provider::Claude, None),
            },
            _ => (self.provider.clone(), Some(self.permission)),
        };
        let launch = self.model_menu.open == Some(Target::Launch);
        div()
            .px_2()
            .py(px(6.))
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().flex().items_center().gap_1().when(launch, |d| {
                d.child(
                    self.quiet_button("model-menu-custom", "Custom ID…", IconName::Settings2, true)
                        .debug_selector(|| "model-menu-custom".into())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.model_choice = "__custom".into();
                            let choice = this.model_choice.clone();
                            this.model_picker.update(cx, |picker, cx| {
                                picker.set_selected_value(&choice, window, cx)
                            });
                            this.launch_details_open = true;
                            if !this.projects.cwd.is_empty() {
                                this.projects.picker_open = false;
                            }
                            this.model_menu.open = None;
                            this.model.update(cx, |input, cx| input.focus(window, cx));
                            cx.notify();
                        })),
                )
            }))
            .child(
                div()
                    .debug_selector(|| "model-menu-access".into())
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .children(Permission::choices(&provider).iter().copied().map(|mode| {
                        let active = current == Some(mode);
                        let selector = format!("model-menu-access-{}", mode.label());
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .h(px(24.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded_full()
                            .cursor_pointer()
                            .text_size(px(scale::CAPTION))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(match (active, mode) {
                                (true, Permission::FullAccess) => p.warning,
                                (true, _) => p.text,
                                _ => p.muted,
                            }))
                            .when(active, |d| d.bg(rgb(p.selected)))
                            .hover(|s| s.text_color(rgb(p.text)))
                            .tooltip(move |window, cx| {
                                Tooltip::new(mode.description()).build(window, cx)
                            })
                            .child(mode.label())
                            .when(!active, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.pick_menu_access(mode, cx)
                                }))
                            })
                    })),
            )
    }
}

/// The catalog row a session's model belongs to: its own id, or a Claude
/// alias's family row for a `[1m]` selection.
fn session_catalog_model<'a>(catalog: &'a [ModelChoice], model: &str) -> Option<&'a ModelChoice> {
    let base = model.strip_suffix("[1m]").unwrap_or(model);
    catalog
        .iter()
        .find(|m| m.id == model)
        .or_else(|| catalog.iter().find(|m| m.id == base))
}

/// The window a session runs with: what it selected, else what its status
/// line reports, else what a `[1m]` id carries.
fn session_window(session: &wks_native::sessions::session::Session) -> Option<u64> {
    session
        .context_window
        .or(session.context.status_window)
        .or_else(|| session.model.ends_with("[1m]").then_some(1_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harness(provider: Provider) -> Harness {
        Harness {
            slot: catalog_slot(&provider, ""),
            name: provider.label().to_owned(),
            provider,
            agent: String::new(),
        }
    }

    fn model(id: &str, label: &str) -> ModelChoice {
        ModelChoice {
            id: id.into(),
            label: label.into(),
            ..Default::default()
        }
    }

    fn fixture() -> (
        Vec<Harness>,
        std::collections::BTreeMap<String, Vec<ModelChoice>>,
    ) {
        let harnesses = vec![harness(Provider::Claude), harness(Provider::Codex)];
        let mut known = std::collections::BTreeMap::new();
        known.insert(
            "claude".to_owned(),
            vec![model("opus", "Opus 5.5"), model("sonnet", "Sonnet 5.5")],
        );
        known.insert("codex".to_owned(), vec![model("gpt-6.2", "GPT 6.2")]);
        (harnesses, known)
    }

    fn fav(harness: &str, model: &str) -> FavoriteModel {
        FavoriteModel {
            harness: harness.into(),
            model: model.into(),
        }
    }

    #[test]
    fn a_harness_tab_lists_its_default_then_its_catalog() {
        let (harnesses, known) = fixture();
        let rows = rows(&harnesses, &known, &[], &Tab::Harness("claude".into()), "");
        let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Claude default", "Opus 5.5", "Sonnet 5.5"]);
        assert!(rows[0].model.is_empty());
    }

    #[test]
    fn favorites_keep_star_order_across_harnesses_and_survive_a_missing_catalog() {
        let (harnesses, known) = fixture();
        let favorites = [
            fav("codex", "gpt-6.2"),
            fav("claude", "opus"),
            fav("claude", "retired-model"),
            // A harness this menu does not offer is left out.
            fav("antigravity", "gemini"),
        ];
        let rows = rows(&harnesses, &known, &favorites, &Tab::Favorites, "");
        let keys: Vec<_> = rows.iter().map(row_key).collect();
        assert_eq!(
            keys,
            ["codex/gpt-6.2", "claude/opus", "claude/retired-model"]
        );
        assert!(rows.iter().all(|r| r.favorite));
        assert_eq!(rows[2].detail.as_deref(), Some("retired-model"));
    }

    #[test]
    fn search_covers_every_harness_once() {
        let (harnesses, known) = fixture();
        let favorites = [fav("claude", "opus")];
        let hits = rows(
            &harnesses,
            &known,
            &favorites,
            &Tab::Harness("codex".into()),
            "OPUS",
        );
        assert_eq!(hits.len(), 1, "the favorite and its catalog row are one");
        assert_eq!(row_key(&hits[0]), "claude/opus");
        let by_harness = rows(&harnesses, &known, &[], &Tab::Favorites, "codex");
        assert_eq!(
            by_harness.iter().map(row_key).collect::<Vec<_>>(),
            ["codex/default", "codex/gpt-6.2"]
        );
    }
}
