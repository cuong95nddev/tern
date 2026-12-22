//! The model picker, as T3 Code's: the agents in a rail (starred models
//! first), the picked one's models with a search over them, the model's
//! reasoning levels beside, and a footer with the speed and the permissions.
//! A chat opens it over its message box, the new chat dialog under its
//! Agent field (template `model_picker`). It holds no choice of its own:
//! its owner tells it what is picked ([`ModelPicker::show`]) and is told
//! what the user picks ([`PickerEvent`]).

use std::rc::Rc;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::*;
use tern_agent::AgentId;
use tern_chat::{Model, PermissionMode};

use crate::model_catalog::{self, Catalog};
use crate::template::{self, Framed, on_event};

/// The models ⌘1 to ⌘9 pick.
const KEYS: usize = 9;

/// Pick the model at this place of the list (from 0).
#[derive(Clone, PartialEq, Action)]
#[action(namespace = model_picker, no_json)]
struct PickNth(usize);

pub fn bind_keys(cx: &mut App) {
    // The same keys pick a tab, bound without a context, which ranks as the
    // deepest one: these have to go as deep (the search box) and come after.
    let keys = |i| crate::platform::translate(&format!("cmd-{}", i + 1), None, cfg!(target_os = "macos"));
    cx.bind_keys((0..KEYS).map(|i| KeyBinding::new(&keys(i), PickNth(i), Some("ModelPicker > Input"))));
}

/// What the user picks.
#[derive(Debug, Clone, PartialEq)]
pub enum PickerEvent {
    /// Agent `agent` (None: a shell), with its model `model` (None: its own).
    Model {
        agent: Option<AgentId>,
        model: Option<String>,
    },
    /// A reasoning level; None: the model's own.
    Effort(Option<String>),
    Fast(bool),
    Ultracode(bool),
    Mode(PermissionMode),
    /// Open as a chat, or in a terminal.
    OpenIn {
        chat: bool,
    },
    Close,
}

/// What is picked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Choice {
    /// None: a shell.
    pub agent: Option<AgentId>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fast: bool,
    pub ultracode: bool,
}

/// What the picker shows: the owner's side of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shown {
    pub choice: Choice,
    /// The agents to pick from (None: a shell).
    pub agents: Vec<Option<AgentId>>,
    /// The conversation began: its agent stays.
    pub locked: bool,
    /// The model the agent runs, as it names it, and the level it runs at
    /// when the user picked none.
    pub running: Option<String>,
    pub running_effort: Option<String>,
    /// The models the chat's agent itself said it offers; empty: the
    /// catalog's (another chat, on another account or CLI, may say others).
    pub own_models: Vec<Model>,
    /// Why the fast mode can't be had.
    pub fast_blocked: Option<String>,
    /// The permission mode, and those to pick from; None: not here.
    pub modes: Option<(PermissionMode, Vec<PermissionMode>)>,
    /// As a chat (else in a terminal), and whether it can be one; None: not asked here.
    pub open_in: Option<(bool, bool)>,
    /// The Claude account its models are offered to.
    pub account: String,
}

/// A tab of the rail.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tab {
    Favorites,
    Agent(Option<AgentId>),
}

/// A row of the list: agent `agent` (None: a shell) with its model `model` (None: its own).
#[derive(Debug, Clone, PartialEq)]
struct Row {
    agent: Option<AgentId>,
    model: Option<String>,
    name: String,
    favorite: bool,
}

/// Where the arrow keys move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zone {
    Rail,
    List,
    /// On this level.
    Levels(usize),
}

pub struct ModelPicker {
    shown: Shown,
    catalog: Entity<Catalog>,
    input: Entity<InputState>,
    tab: Tab,
    zone: Zone,
    /// The row the keys are on.
    at: usize,
    /// The search the keys were put back for (Enter reports a change too).
    query: String,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PickerEvent> for ModelPicker {}

impl Focusable for ModelPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

/// The models of `models` to list: not the "default" that only points at another.
fn listed(models: &[Model]) -> impl Iterator<Item = &Model> {
    models.iter().filter(|m| !(m.value == "default" && models.iter().any(|o| o.value != "default" && o.resolved == m.resolved)))
}

/// A running model's id without its context size (`claude-opus-5-5[1m]`).
fn bare(id: &str) -> &str {
    id.split('[').next().unwrap_or(id)
}

/// The model of `models` in use: the one `picked`, else the one the agent
/// says it runs, else the one it runs unless told otherwise.
pub fn in_use<'a>(models: &'a [Model], picked: Option<&str>, running: Option<&str>) -> Option<&'a Model> {
    let of =
        |id: &str| listed(models).find(|m| m.value == id).or_else(|| listed(models).find(|m| !id.is_empty() && m.resolved == bare(id)));
    match (picked, running) {
        (Some("default"), _) | (None, None) => {
            let own = models.iter().find(|m| m.is_default)?;
            of(&own.resolved).or(Some(own))
        },
        (Some(id), _) | (None, Some(id)) => of(id),
    }
}

/// `agent`'s model `name` in full: `Claude Opus 5.5`.
fn full_name(agent: &AgentId, name: &str) -> String {
    let maker = agent.is(tern_agent::CLAUDE) && !name.starts_with("Claude");
    if maker { format!("Claude {name}") } else { name.to_owned() }
}

/// A reasoning level as it reads: `xhigh` is "Extra High".
pub fn effort_label(level: &str) -> String {
    match level {
        "xhigh" => "Extra High".to_owned(),
        other => {
            let mut c = other.chars();
            c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
        },
    }
}

/// Agent `agent`'s logo, `size` pixels wide; a terminal for a shell.
pub fn agent_mark(agent: &Option<AgentId>, size: f32, cx: &App) -> AnyElement {
    match agent {
        Some(a) => crate::agents::agent_icon_sized(a, size, cx.theme()),
        None => Icon::new(IconName::SquareTerminal).size(px(size)).text_color(cx.theme().muted_foreground).into_any_element(),
    }
}

/// The agents a chat can be had with.
pub fn chat_agents() -> Vec<AgentId> {
    let registry = tern_agent::registry();
    let can = |d: &&tern_agent::Descriptor| {
        registry.has(d.id.as_str(), tern_agent::Capability::Chat) && tern_chat::chat_driver(d.id.as_str()).is_some()
    };
    registry.all().filter(can).map(|d| d.id.clone()).collect()
}

/// The rows of `agent`'s tab, its starred models first.
fn agent_rows(agent: &Option<AgentId>, models: &[Model], starred: impl Fn(&str) -> bool) -> Vec<Row> {
    let own = |name: String| vec![Row { agent: agent.clone(), model: None, name, favorite: false }];
    let Some(id) = agent else { return own("Terminal".into()) };
    if models.is_empty() {
        return own(format!("{}'s own model", crate::agents::agent_short_name(id)));
    }
    let row =
        |m: &Model| Row { agent: agent.clone(), model: Some(m.value.clone()), name: full_name(id, &m.name), favorite: starred(&m.value) };
    let mut rows: Vec<Row> = listed(models).map(row).collect();
    rows.sort_by_key(|r| !r.favorite);
    rows
}

/// The rows whose name, or maker, has each word of `query`: those whose
/// name begins with it first.
fn found(rows: Vec<(String, Row)>, query: &str) -> Vec<Row> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut hits: Vec<(bool, Row)> = rows
        .into_iter()
        .filter_map(|(maker, row)| {
            let name = row.name.to_lowercase();
            let text = format!("{} {name}", maker.to_lowercase());
            words.iter().all(|w| text.contains(w)).then(|| (!name.split(' ').any(|n| n.starts_with(&query)), row))
        })
        .collect();
    hits.sort_by_key(|(later, _)| *later);
    hits.into_iter().map(|(_, row)| row).collect()
}

impl ModelPicker {
    pub fn new(shown: Shown, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let catalog = model_catalog::store(cx);
        let subs = vec![
            cx.observe(&catalog, |_, _, cx| cx.notify()),
            cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    if query != this.query {
                        this.query = query;
                        (this.at, this.zone) = (0, Zone::List);
                        this.scroll.scroll_to_item(0);
                    }
                    cx.notify();
                },
                InputEvent::PressEnter { .. } => this.enter(cx),
                _ => {},
            }),
        ];
        let tab = Tab::Agent(shown.choice.agent.clone());
        let mut this =
            Self { shown, catalog, input, tab, zone: Zone::List, at: 0, query: String::new(), scroll: ScrollHandle::new(), _subs: subs };
        this.begin(cx);
        this
    }

    /// The keys start on the model in use.
    fn begin(&mut self, cx: &mut Context<Self>) {
        let on = self.model(cx);
        self.at = self.rows(cx).iter().position(|r| self.is_on(r, on.as_ref())).unwrap_or(0);
        self.scroll.scroll_to_item(self.at);
    }

    /// What its owner has picked, and may pick.
    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        if shown == self.shown {
            return;
        }
        if shown.choice.agent != self.shown.choice.agent && self.tab != Tab::Favorites {
            self.tab = Tab::Agent(shown.choice.agent.clone());
        }
        self.shown = shown;
        cx.notify();
    }

    fn models(&self, agent: &Option<AgentId>, cx: &App) -> Vec<Model> {
        if *agent == self.shown.choice.agent && !self.shown.own_models.is_empty() {
            return self.shown.own_models.clone();
        }
        agent.as_ref().map(|a| self.catalog.read(cx).offer(a, &self.shown.account).models).unwrap_or_default()
    }

    /// The model in use.
    fn model(&self, cx: &App) -> Option<Model> {
        let models = self.models(&self.shown.choice.agent, cx);
        in_use(&models, self.shown.choice.model.as_deref(), self.shown.running.as_deref()).cloned()
    }

    fn is_on(&self, row: &Row, on: Option<&Model>) -> bool {
        row.agent == self.shown.choice.agent && row.model.as_ref() == on.map(|m| &m.value)
    }

    /// The agents whose models may be picked.
    fn open_agents(&self) -> Vec<Option<AgentId>> {
        let own = |a: &&Option<AgentId>| !self.shown.locked || **a == self.shown.choice.agent;
        self.shown.agents.iter().filter(own).cloned().collect()
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        let catalog = self.catalog.read(cx);
        let all = |agent: &Option<AgentId>| {
            let starred = |v: &str| agent.as_ref().is_some_and(|a| catalog.is_favorite(a, v));
            agent_rows(agent, &self.models(agent, cx), starred)
        };
        if !self.query.trim().is_empty() {
            let maker = |a: &Option<AgentId>| a.as_ref().map_or_else(|| "shell".to_owned(), crate::agents::agent_name);
            let rows = self.open_agents().iter().flat_map(|a| all(a).into_iter().map(|r| (maker(a), r)).collect::<Vec<_>>()).collect();
            return found(rows, self.query.trim());
        }
        match &self.tab {
            Tab::Agent(agent) => all(agent),
            Tab::Favorites => {
                let open = self.open_agents();
                let shown = catalog.favorites().iter().filter(|f| open.contains(&Some(f.agent.clone())));
                shown
                    .map(|f| Row {
                        agent: Some(f.agent.clone()),
                        model: Some(f.value.clone()),
                        name: full_name(&f.agent, &f.name),
                        favorite: true,
                    })
                    .collect()
            },
        }
    }

    /// The levels to pick from: each, and before them the model's own when
    /// nothing says which that is.
    fn levels(&self, cx: &App) -> Vec<Option<String>> {
        let Some(m) = self.model(cx).filter(|m| !m.efforts.is_empty()) else { return vec![] };
        let own = self.own_effort(&m).is_none().then_some(None);
        own.into_iter().chain(m.efforts.into_iter().map(Some)).collect()
    }

    /// The level model `m` runs at unless the user picks one.
    fn own_effort(&self, m: &Model) -> Option<String> {
        m.default_effort.clone().or_else(|| self.shown.running_effort.clone()).filter(|e| m.efforts.contains(e))
    }

    fn effort(&self, cx: &App) -> Option<String> {
        let m = self.model(cx)?;
        self.shown.choice.effort.clone().filter(|e| m.efforts.contains(e)).or_else(|| self.own_effort(&m))
    }

    fn pick(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows(cx).get(at).cloned() else { return };
        (self.at, self.zone) = (at, Zone::List);
        cx.emit(PickerEvent::Model { agent: row.agent, model: row.model });
        cx.notify();
    }

    fn pick_level(&mut self, at: usize, cx: &mut Context<Self>) {
        if let Some(level) = self.levels(cx).get(at).cloned() {
            cx.emit(PickerEvent::Effort(level));
        }
    }

    fn select_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.at = 0;
        self.scroll.scroll_to_item(0);
        let on = self.model(cx);
        if let Some(at) = self.rows(cx).iter().position(|r| self.is_on(r, on.as_ref())) {
            self.at = at;
            self.scroll.scroll_to_item(at);
        }
        cx.notify();
    }

    /// The rail's tabs the user may go to.
    fn tabs(&self) -> Vec<Tab> {
        std::iter::once(Tab::Favorites).chain(self.open_agents().into_iter().map(Tab::Agent)).collect()
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        match self.zone {
            Zone::Levels(at) => self.pick_level(at, cx),
            Zone::List => self.pick(self.at, cx),
            Zone::Rail => {
                self.zone = Zone::List;
                cx.notify();
            },
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        match self.zone {
            Zone::Rail => {
                let tabs = self.tabs();
                let at = tabs.iter().position(|t| *t == self.tab).unwrap_or(0) as isize + by;
                self.select_tab(tabs[at.clamp(0, tabs.len() as isize - 1) as usize].clone(), cx);
            },
            Zone::List => {
                let n = self.rows(cx).len() as isize;
                if n > 0 {
                    self.at = (self.at as isize + by).rem_euclid(n) as usize;
                    self.scroll.scroll_to_item(self.at);
                }
            },
            Zone::Levels(at) => {
                let last = self.levels(cx).len().saturating_sub(1) as isize;
                self.zone = Zone::Levels((at as isize + by).clamp(0, last) as usize);
            },
        }
        cx.notify();
    }

    /// Left and Right go between the rail, the list and the levels, from the
    /// ends of what is typed. Whether the key was taken.
    fn across(&mut self, right: bool, cx: &mut Context<Self>) -> bool {
        let input = self.input.read(cx);
        let end = input.cursor() == input.value().len() && input.selected_range().is_empty();
        let next = match (self.zone, right) {
            (Zone::Rail, true) => Zone::List,
            (Zone::List, true) if end && !self.levels(cx).is_empty() => {
                // The column shows the picked model's levels: a row the keys
                // are on is picked first.
                let on = self.model(cx);
                let rows = self.rows(cx);
                if let Some(r) = rows.get(self.at).filter(|r| !self.is_on(r, on.as_ref())) {
                    cx.emit(PickerEvent::Model { agent: r.agent.clone(), model: r.model.clone() });
                }
                let effort = self.effort(cx);
                Zone::Levels(self.levels(cx).iter().position(|l| *l == effort).unwrap_or(0))
            },
            (Zone::List, false) if self.query.is_empty() => Zone::Rail,
            (Zone::Levels(_), false) => Zone::List,
            (Zone::Rail, false) | (Zone::Levels(_), true) => return true,
            _ => return false,
        };
        self.zone = next;
        cx.notify();
        true
    }

    fn star(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(Row { agent: Some(agent), model: Some(value), name, .. }) = self.rows(cx).get(at).cloned() else { return };
        let name = name.strip_prefix("Claude ").map(str::to_owned).unwrap_or(name);
        self.catalog.update(cx, |c, cx| c.toggle_favorite(&agent, &value, &name, cx));
    }

    /// The permissions' menu, opening up from its button.
    fn mode_menu(b: component::button::Button, current: PermissionMode, modes: Vec<PermissionMode>, me: &WeakEntity<Self>) -> AnyElement {
        let me = me.clone();
        b.dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |m, window, cx| {
                let me = me.clone();
                crate::chat_view::mode_menu(m, current, &modes, window, cx, move |mode, cx| {
                    let _ = me.update(cx, |_, cx| cx.emit(PickerEvent::Mode(mode)));
                })
            })
            .into_any_element()
    }
}

impl Render for ModelPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let searching = !self.query.trim().is_empty();
        let on = self.model(cx);
        let rows = self.rows(cx);
        self.at = self.at.min(rows.len().saturating_sub(1));
        let mut tabs = self.shown.agents.clone();
        // Those that can be picked first.
        tabs.sort_by_key(|a| self.shown.locked && *a != self.shown.choice.agent);
        let tips: Vec<String> = tabs
            .iter()
            .map(|a| {
                let name = a.as_ref().map_or_else(|| "Terminal".to_owned(), crate::agents::agent_name);
                let shut = self.shown.locked && *a != self.shown.choice.agent;
                if shut { format!("{name} is unavailable in this thread. Start a new thread to switch agents.") } else { name }
            })
            .collect();
        let rail = tabs
            .iter()
            .map(|a| {
                template::Scope::default()
                    .slot("icon", agent_mark(a, 20., cx))
                    .var("on", self.tab == Tab::Agent(a.clone()))
                    .var("shut", self.shown.locked && *a != self.shown.choice.agent)
            })
            .collect();
        let keyed = self.zone == Zone::List;
        let list = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let key = if i < KEYS { crate::platform::shortcut(&format!("⌘{}", i + 1)).to_string() } else { String::new() };
                template::Scope::default()
                    .slot("icon", agent_mark(&r.agent, 16., cx))
                    .var("cursor", keyed && i == self.at)
                    .var("name", r.name.as_str())
                    .var("on", self.is_on(r, on.as_ref()))
                    .var("favorite", r.favorite)
                    .var("can_star", r.model.is_some())
                    .var("key", key)
            })
            .collect();
        let effort = self.effort(cx);
        let own = on.as_ref().and_then(|m| self.own_effort(m));
        let levels = self.levels(cx);
        let level_rows = levels
            .iter()
            .enumerate()
            .map(|(i, l)| {
                template::Scope::default()
                    .var("name", l.as_deref().map_or_else(|| "Default".to_owned(), effort_label))
                    .var("on", *l == effort)
                    .var("own", l.is_some() && *l == own && *l != effort)
                    .var("cursor", self.zone == Zone::Levels(i))
            })
            .collect();
        let agent = self.shown.choice.agent.clone();
        let offer = agent.as_ref().map(|a| self.catalog.read(cx).offer(a, &self.shown.account)).unwrap_or_default();
        // Told to a terminal's agent by nothing Tern has.
        let chat = self.shown.open_in.is_none_or(|(chat, _)| chat);
        let tabbed = match &self.tab {
            Tab::Agent(Some(a)) if !searching => {
                self.catalog.read(cx).asking(a, &self.shown.account) && self.models(&self.tab_agent(), cx).is_empty()
            },
            _ => false,
        };
        let mut scope = template::Scope::new("model-picker")
            .slot("input", Input::new(&self.input).appearance(false).small())
            .var("searching", searching)
            .var("focus_list", keyed)
            .var("favorites", self.tab == Tab::Favorites)
            .list("rail", rail)
            .list("models", list)
            .var("loading", tabbed)
            .var(
                "note",
                match (rows.is_empty(), searching) {
                    (false, _) => "",
                    (true, false) => "No favorites yet",
                    (true, true) => "No models found",
                },
            )
            .var(
                "level_title",
                if agent.as_ref().is_some_and(|a| a.is(tern_agent::CLAUDE) || a.is(tern_agent::CODEX)) { "Reasoning" } else { "Effort" },
            )
            .var("model", on.as_ref().map(|m| m.name.clone()).unwrap_or_default())
            .var("no_levels", levels.is_empty())
            .list("levels", level_rows)
            .var("can_fast", chat && on.as_ref().is_some_and(|m| m.fast))
            .var("fast", self.shown.choice.fast)
            .var("fast_blocked", self.shown.fast_blocked.is_some())
            .var("fast_tip", self.shown.fast_blocked.clone().unwrap_or_else(|| "Faster replies, for more of your usage".to_owned()))
            .var("can_ultracode", chat && offer.ultracode)
            .var("ultracode", self.shown.choice.ultracode);
        if let Some((chat, can_chat)) = self.shown.open_in {
            scope = scope.var("open_in", true).var("chat", chat).var("can_chat", can_chat);
        }
        if let Some((mode, _)) = &self.shown.modes {
            let (icon, label, _) = crate::chat_view::mode_look(*mode);
            scope = scope.var("can_mode", true).var("mode_icon", icon).var("mode_label", label);
        }
        let modes = self.shown.modes.clone();
        let open = self.shown.locked.then(|| self.shown.choice.agent.clone());
        let scroll = self.scroll.clone();
        let tabs = Rc::new(tabs);
        template::render(
            "model_picker",
            scope,
            &mut |name, item, f| match (name, f) {
                ("picker", Framed::Box(d)) => d
                    .key_context("ModelPicker")
                    .occlude()
                    // A press on the rail, a model or a level leaves the keys
                    // with the search, not with what is behind the picker.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .capture_action(on_event(&me, |_, _: &Escape, _, cx| {
                        cx.stop_propagation();
                        cx.emit(PickerEvent::Close);
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveUp, _, cx| {
                        this.step(-1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveDown, _, cx| {
                        this.step(1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveLeft, _, cx| {
                        if this.across(false, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveRight, _, cx| {
                        if this.across(true, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .on_action(on_event(&me, |this: &mut Self, n: &PickNth, _, cx| this.pick(n.0, cx)))
                    .into_any_element(),
                ("favorites", Framed::Box(d)) => d
                    .id("model-picker-favorites")
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new("Favorites").build(window, cx))
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.select_tab(Tab::Favorites, cx)))
                    .into_any_element(),
                ("agent", Framed::Box(d)) => {
                    let Some((agent, tip)) = item.and_then(|i| tabs.get(i).cloned().zip(tips.get(i).cloned())) else {
                        return d.into_any_element();
                    };
                    let d = d
                        .id(("model-picker-agent", item.unwrap_or_default()))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
                    if open.as_ref().is_some_and(|own| *own != agent) {
                        return d.cursor_not_allowed().into_any_element();
                    }
                    d.cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                            this.select_tab(Tab::Agent(agent.clone()), cx);
                        }))
                        .into_any_element()
                },
                ("rail", Framed::Box(d)) => d.id("model-picker-rail").overflow_y_scroll().into_any_element(),
                ("models", Framed::Box(d)) => crate::chat_view::scroll_box(d, "model-picker-list".into(), scroll.clone()),
                ("model", Framed::Box(d)) => {
                    let at = item.unwrap_or_default();
                    d.id(("model-picker-model", at))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.pick(at, cx)))
                        .into_any_element()
                },
                ("star", Framed::Button(b)) => {
                    let at = item.unwrap_or_default();
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.star(at, cx);
                    }))
                    .into_any_element()
                },
                ("level", Framed::Box(d)) => {
                    let at = item.unwrap_or_default();
                    d.id(("model-picker-level", at))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.pick_level(at, cx)))
                        .into_any_element()
                },
                ("standard" | "fast", Framed::Button(b)) => {
                    let ev = PickerEvent::Fast(name == "fast");
                    b.on_click(on_event(&me, move |_: &mut Self, _: &ClickEvent, _, cx| cx.emit(ev.clone()))).into_any_element()
                },
                ("ultracode", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        cx.emit(PickerEvent::Ultracode(!this.shown.choice.ultracode));
                    }))
                    .into_any_element(),
                ("in_chat" | "in_terminal", Framed::Button(b)) => {
                    let chat = name == "in_chat";
                    b.on_click(on_event(&me, move |_: &mut Self, _: &ClickEvent, _, cx| cx.emit(PickerEvent::OpenIn { chat })))
                        .into_any_element()
                },
                ("mode", Framed::Button(b)) => match modes.clone() {
                    Some((mode, modes)) => Self::mode_menu(b, mode, modes, &me),
                    None => b.into_any_element(),
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

impl ModelPicker {
    /// The agent whose tab shows.
    fn tab_agent(&self) -> Option<AgentId> {
        match &self.tab {
            Tab::Agent(a) => a.clone(),
            Tab::Favorites => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use tern_agent::AgentId;
    use tern_chat::Model;

    use super::{Row, agent_rows, found, in_use};

    fn model(value: &str, resolved: &str, name: &str) -> Model {
        Model { value: value.into(), resolved: resolved.into(), name: name.into(), is_default: value == "default", ..Default::default() }
    }

    fn claude() -> Vec<Model> {
        vec![
            model("default", "claude-opus-5-5", "Default (recommended)"),
            model("opus", "claude-opus-5-5", "Opus 5.5"),
            model("haiku", "claude-haiku-5-5", "Haiku 5.5"),
            model("claude-opus-4-8", "claude-opus-4-8", "Opus 4.8"),
        ]
    }

    fn names(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn the_model_in_use_is_the_picked_then_the_running_then_the_default() {
        let all = claude();
        let name = |picked, running| in_use(&all, picked, running).map(|m| m.name.as_str());
        assert_eq!(name(Some("haiku"), Some("claude-opus-5-5")), Some("Haiku 5.5"));
        assert_eq!(name(None, Some("claude-opus-4-8[1m]")), Some("Opus 4.8"));
        // "default" only points at one of the others.
        assert_eq!(name(None, None), Some("Opus 5.5"));
        assert_eq!(name(Some("default"), None), Some("Opus 5.5"));
        assert_eq!(name(None, Some("something-else")), None);
    }

    #[test]
    fn every_model_is_listed_the_starred_first() {
        let agent = Some(AgentId::new(tern_agent::CLAUDE));
        let rows = |star: &'static str| agent_rows(&agent, &claude(), move |v| v == star);
        assert_eq!(names(&rows("")), ["Claude Opus 5.5", "Claude Haiku 5.5", "Claude Opus 4.8"]);
        assert_eq!(names(&rows("claude-opus-4-8")), ["Claude Opus 4.8", "Claude Opus 5.5", "Claude Haiku 5.5"]);
        assert_eq!(agent_rows(&None, &[], |_| false).len(), 1);
    }

    #[test]
    fn search_takes_each_word_and_the_maker() {
        let agent = Some(AgentId::new(tern_agent::CLAUDE));
        let rows = || agent_rows(&agent, &claude(), |_| false).into_iter().map(|r| ("Claude Code".to_owned(), r)).collect::<Vec<_>>();
        assert_eq!(names(&found(rows(), "opus 4")), ["Claude Opus 4.8"]);
        assert_eq!(names(&found(rows(), "code hai")), ["Claude Haiku 5.5"]);
        assert_eq!(found(rows(), "zzz"), []);
    }
}
