//! Usage bar, always under the window's panes (template `usage`): the
//! Claude account the shown tab runs as, the first one turned on when it
//! isn't a Claude tab (`usage.item`), with its limits as far as they fit
//! (`usage.item.limit`). Clicking it opens its whole report
//! (`usage.card`), which also lists every account (`usage.card.account`) to
//! run the shown tab as, open a tab as, rename, turn on or off, add or
//! remove. The numbers come from the app's one store ([`crate::usage`]),
//! the accounts from [`crate::accounts`].
//!
//! Beside it, when the shown tab is an agent's terminal (a chat has its own
//! by its send button), a ring of how full its
//! conversation's context window is (`usage.context`); clicking it opens
//! `usage.context.card`, which turns that tab's context limit on or off and
//! sets it (see [`crate::agents::ContextGuard`]), and asks for a handoff
//! to step away, or goes on from one (see [`crate::agents::Handoff`]).

use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState, MaskPattern};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Selectable, Sizable as _};
use gpui_kit::*;

use crate::accounts::{self, AccountStore};
use crate::agents::{ContextGuard, ContextUse, Handoff};
use crate::template::{self, Framed};
use crate::usage::{self, AccountUsage, Limit, UsageStore};

/// What the bar asks of the workspace it is in.
#[derive(Debug, Clone)]
pub enum UsageEvent {
    /// Run the shown Claude tab as this account instead.
    UseHere(String),
    /// A new Claude tab running as this account.
    NewTab(String),
    /// A tab that signs this account in (`claude auth login`).
    SignIn(String),
    /// Ask for a name and add an account.
    Add,
    /// Ask for this account's new name.
    Rename(String),
    /// Ask before removing this account.
    Remove(String),
    /// Ask which account the shown Claude tab switches to, then turn this
    /// one, which it runs as, off.
    TurnOff(String),
    /// What the shown tab's context card asks.
    Context(ContextAsk),
}

/// What a tab's context card asks of the workspace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContextAsk {
    /// Keep its context window in bounds so.
    Guard(ContextGuard),
    /// Ask its agent for a handoff, to step away.
    HandOff,
    /// Go on from its handoff in a fresh conversation.
    Resume,
}

/// The shown agent tab's context window: how full it is (once its agent
/// said), the limit it keeps and its handoff.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextShown {
    /// What the copy calls its agent (`Claude`).
    pub agent: String,
    pub usage: Option<ContextUse>,
    pub guard: ContextGuard,
    pub handoff: Handoff,
    /// Its agent can keep a limit and hand off (see [`crate::agents::guard_shown`]).
    pub guards: bool,
    /// Its daemon takes the user's handoffs.
    pub takes_handoffs: bool,
}

impl ContextShown {
    /// How full the ring is at `percent` of the window: with a limit it is
    /// full where that hands off.
    fn ring(&self, percent: f32) -> f32 {
        if self.guards && self.guard.on { (percent * 100. / f32::from(self.guard.limit).max(1.)).min(100.) } else { percent }
    }

    /// Close to the limit, or past it: a handoff is coming. The last fifth of
    /// the way, 10 points at most.
    fn near(&self, percent: f32) -> bool {
        let limit = f32::from(self.guard.limit);
        self.guards && self.guard.on && percent >= limit - (limit * 0.2).min(10.)
    }

    /// Its values, for the rings and `usage.context.card`, `chat.context.card`.
    pub fn scope(&self, scope: template::Scope) -> template::Scope {
        let (g, percent) = (self.guard, self.usage.map(|u| u.percent));
        let used = match self.usage {
            Some(u) => format!("{}% of {} used", u.percent.round(), crate::agents::tokens_label(u.size)),
            None => format!("Not known until {} answers", self.agent),
        };
        let agent = &self.agent;
        scope
            .var("agent", agent.clone())
            .var("context", true)
            .var("context_ring", percent.map(|p| self.ring(p).to_string()).unwrap_or_default())
            .var("context_number", percent.map(|p| p.round().to_string()).unwrap_or_default())
            .var("context_text", percent.map(|p| format!("{}%", p.round())).unwrap_or_default())
            .var("context_used", used)
            .var("context_known", self.usage.is_some())
            .var("context_critical", percent.is_some_and(|p| p >= 90.))
            .var(
                "context_readout",
                self.usage.map_or_else(String::new, |u| {
                    let used = (u.size as f64 * f64::from(u.percent) / 100.) as u64;
                    let pct = (f64::from(u.percent) * 10.).round() / 10.;
                    format!("{}/{} ({pct}%)", crate::chat_view::token_count(used), crate::chat_view::token_count(u.size))
                }),
            )
            .var("can_guard", self.guards)
            .var("guarded", self.guards && g.on)
            .var("over", self.guards && g.on && percent.is_some_and(|p| p >= f32::from(g.limit)))
            .var("limit", format!("{}%", g.limit))
            .var("near", percent.is_some_and(|p| self.near(p)))
            .var("auto_switch", g.auto_switch)
            .var("can_hand_off", self.guards && self.takes_handoffs)
            .var("handing_off", self.handoff == Handoff::Asked)
            .var("handoff_ready", matches!(self.handoff, Handoff::Written(_)))
            .var(
                "handoff_text",
                match &self.handoff {
                    Handoff::None => String::new(),
                    Handoff::Asked => format!("{agent} is writing a handoff…"),
                    Handoff::Written(path) => format!("Handoff at {path}"),
                },
            )
    }
}

pub struct UsageView {
    store: Entity<UsageStore>,
    accounts: Entity<AccountStore>,
    card: Entity<UsageCard>,
    /// The account the shown Claude tab runs as; `None` when the shown tab
    /// isn't a Claude one.
    current: Option<String>,
    /// The agent whose own numbers it shows (see [`own_usage`]).
    own: Option<tern_agent::AgentId>,
    /// In a chat's message box (template `chat.usage`): the account it runs as.
    chat: Option<String>,
    /// The account the bar shows (see [`shown`]).
    shown: Option<String>,
    /// The card is open.
    open: bool,
    /// The shown Claude tab's context window; `None` when the shown tab
    /// isn't a Claude one.
    context: Option<ContextShown>,
    context_card: Entity<ContextCard>,
    /// The context card is open.
    context_open: bool,
    _subs: Vec<Subscription>,
    _tick: Task<()>,
}

impl EventEmitter<UsageEvent> for UsageView {}

impl UsageView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = usage::store(cx);
        let accounts = accounts::store(cx);
        let subs = vec![cx.observe(&store, |_, _, cx| cx.notify()), cx.observe(&accounts, |_, _, cx| cx.notify())];
        let bar = cx.entity().downgrade();
        let card = cx.new(|cx| {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
            cx.observe(&accounts, |_, _, cx| cx.notify()).detach();
            UsageCard { store: store.clone(), accounts: accounts.clone(), bar, current: None, own: None, chat: None }
        });
        // The times count down by the minute.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(30)).await;
                let Ok(card) = this.update(cx, |this, cx| {
                    cx.notify();
                    this.card.clone()
                }) else {
                    break;
                };
                card.update(cx, |_, cx| cx.notify());
            }
        });
        let bar = cx.entity().downgrade();
        let context_card = cx.new(|_| {
            ContextCard::new("usage.context.card", move |ask, cx| {
                let _ = bar.update(cx, |_, cx| cx.emit(UsageEvent::Context(ask)));
            })
        });
        Self {
            store,
            accounts,
            card,
            current: None,
            own: None,
            chat: None,
            shown: None,
            open: false,
            context: None,
            context_card,
            context_open: false,
            _subs: subs,
            _tick: tick,
        }
    }

    /// The numbers in the message box of a chat with `agent` as `account`.
    pub fn for_chat(agent: &tern_agent::AgentId, account: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(cx);
        this.own = own_usage(Some(agent));
        this.chat = Some(account);
        let (own, chat) = (this.own.clone(), this.chat.clone());
        this.card.update(cx, |c, _| (c.own, c.chat) = (own, chat));
        this
    }

    pub fn context(&self) -> Option<&ContextShown> {
        self.context.as_ref()
    }

    /// The shown tab's context window (`None`: it isn't a Claude tab).
    pub fn set_context(&mut self, context: Option<ContextShown>, cx: &mut Context<Self>) {
        if self.context != context {
            self.context_open &= context.is_some();
            self.context = context.clone();
            self.context_card.update(cx, |c, cx| {
                c.shown = context;
                cx.notify();
            });
            cx.notify();
        }
    }

    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// The shown tab runs as `current` (`None`: it isn't a Claude tab).
    pub fn set_current(&mut self, current: Option<String>, cx: &mut Context<Self>) {
        if self.current != current {
            self.current = current.clone();
            self.card.update(cx, |c, cx| {
                c.current = current;
                cx.notify();
            });
            cx.notify();
        }
    }

    /// The shown tab runs agent `agent`.
    pub fn set_tab_agent(&mut self, agent: Option<tern_agent::AgentId>, cx: &mut Context<Self>) {
        let own = own_usage(agent.as_ref());
        if self.own != own {
            self.own = own.clone();
            self.card.update(cx, |c, cx| {
                c.own = own;
                cx.notify();
            });
            cx.notify();
        }
    }

    /// Whose numbers it shows, when not the accounts'.
    pub fn own(&self) -> Option<&tern_agent::AgentId> {
        self.own.as_ref()
    }

    /// Closes the card and asks the workspace for `ev`.
    fn act(&mut self, ev: UsageEvent, cx: &mut Context<Self>) {
        self.open = false;
        cx.emit(ev);
        cx.notify();
    }
}

/// The agent whose own numbers the bar shows for a tab of agent `tab`: one
/// with a quota and no accounts. Else it shows Claude's accounts.
fn own_usage(tab: Option<&tern_agent::AgentId>) -> Option<tern_agent::AgentId> {
    tab.filter(|a| !a.is(usage::ACCOUNT_AGENT) && tern_agent::registry().has(a.as_str(), tern_agent::Capability::Usage)).cloned()
}

/// The account the bar shows: the one the shown Claude tab runs as; else
/// the one it showed, while that is on; else the first one turned on. So
/// turning an account on never changes it.
fn shown(current: Option<&str>, before: Option<&str>, accounts: &AccountStore) -> String {
    if let Some(id) = current.filter(|id| accounts.get(id).is_some()) {
        return id.to_owned();
    }
    if let Some(id) = before.filter(|id| accounts.get(id).is_some_and(|a| a.active)) {
        return id.to_owned();
    }
    accounts.active().first().map_or(accounts::DEFAULT, |a| a.id.as_str()).to_owned()
}

/// A limit's values, for `usage.item.limit`, `usage.card.limit` and `usage.bar`.
pub(crate) fn limit_scope(l: &Limit, now: SystemTime) -> template::Scope {
    let used = f64::from(l.used.clamp(0., 100.));
    let pace = l.pace(now);
    let expected = pace.map_or(0., |p| f64::from(p.expected.clamp(0., 100.)));
    template::Scope::new(format!("usage-{}", l.name))
        .var("name", l.name.as_str())
        .var("short", l.short.as_str())
        .var("used", used)
        .var("rest", 100. - used)
        .var("used_text", format!("{}", used.round()))
        .var("left", format!("{}", (100. - used).round()))
        .var("resets", l.resets_in(now).unwrap_or_default())
        .var("warning", (80.0..95.).contains(&used))
        .var("critical", used >= 95.)
        .var("has_pace", pace.is_some())
        .var("pace", expected)
        .var("pace_rest", 100. - expected)
        .var("pace_text", pace.map(|p| p.describe(l.used)).unwrap_or_default())
}

/// Why an account shows no numbers, in a word or two; empty when it does.
fn note(u: &AccountUsage) -> &'static str {
    match (&u.report, &u.error) {
        (Some(_), _) => "",
        (None, Some(_)) => "Can't read usage",
        (None, None) if u.reading || !u.checked => "Reading…",
        (None, None) => "Not signed in",
    }
}

/// `5h 27% · W 8%`: an account's limits in a line. A limit that started
/// over since it was read has no number (`W –`), and numbers the last read
/// failed to renew say so.
pub fn summary(u: &AccountUsage) -> String {
    match &u.report {
        Some(r) => limits_line(r, u.error.is_some(), SystemTime::now()),
        None => note(u).to_owned(),
    }
}

fn limits_line(r: &usage::Report, failed: bool, now: SystemTime) -> String {
    let mut parts: Vec<String> = r
        .limits
        .iter()
        .map(|l| match l.resets_at {
            Some(t) if t <= now => format!("{} –", l.short),
            _ => format!("{} {}%", l.short, l.used.round()),
        })
        .collect();
    if failed {
        parts.push("Out of date".into());
    }
    parts.join(" · ")
}

impl Render for UsageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn: someone may be looking, so keep the numbers fresh.
        self.store.update(cx, |s, _| s.seen());
        let id = shown(self.current.as_deref().or(self.chat.as_deref()), self.shown.as_deref(), self.accounts.read(cx));
        if self.shown.as_deref() != Some(id.as_str()) {
            self.shown = Some(id.clone());
            // The card shows it too.
            self.card.update(cx, |_, cx| cx.notify());
        }
        let now = SystemTime::now();
        let own = self.own.clone();
        let name = own.as_ref().map_or_else(|| self.accounts.read(cx).name(&id), crate::agents::agent_short_name);
        let in_chat = self.chat.is_some();
        let (limits, note) = self.store.update(cx, |s, _| {
            let u = match &own {
                Some(agent) => s.agent_usage(agent.as_str()),
                None => s.get(&id),
            };
            // A message box has room for the first, and those nearly used up.
            let fits = |i: usize, l: &Limit| !in_chat || i == 0 || l.used >= 80.;
            let limits = u
                .report
                .as_ref()
                .map(|r| r.limits.iter().enumerate().filter(|(i, l)| fits(*i, l)).map(|(_, l)| limit_scope(l, now)).collect());
            (limits, if own.is_some() && u.report.is_none() { "No usage yet" } else { note(u) })
        });
        let icon_agent = own.unwrap_or_else(|| self.store.read(cx).agent());
        let mut scope = template::Scope::new("usage")
            .var("name", name)
            .var("note", note)
            .var("open", self.open)
            .var("context_open", self.context_open)
            .slot("icon", crate::agents::agent_icon(&icon_agent, cx.theme()))
            .list("limits", limits.unwrap_or_default());
        if let Some(c) = &self.context {
            scope = c.scope(scope);
        }
        let (context_card, context_open) = (self.context_card.clone(), self.context_open);
        let me = cx.entity().downgrade();
        let card = self.card.clone();
        let open = self.open;
        template::render(
            if in_chat { "chat.usage" } else { "usage" },
            scope,
            &mut |name, _, f| match (name, f) {
                ("item", Framed::Box(d)) => {
                    let (me, card) = (me.clone(), card.clone());
                    Popover::new("usage-card")
                        .anchor(Anchor::BottomLeft)
                        .appearance(false)
                        .open(open)
                        .on_open_change(move |open, _, cx| {
                            let _ = me.update(cx, |this, cx| {
                                this.open = *open;
                                cx.notify();
                            });
                        })
                        .trigger(Trigger::new(d.id("usage-item")))
                        .content(move |_, _, _| card.clone())
                        .into_any_element()
                },
                ("context", Framed::Box(d)) => {
                    let (me, card) = (me.clone(), context_card.clone());
                    Popover::new("usage-context-card")
                        .anchor(Anchor::BottomLeft)
                        .appearance(false)
                        .open(context_open)
                        .on_open_change(move |open, _, cx| {
                            let _ = me.update(cx, |this, cx| {
                                this.context_open = *open;
                                cx.notify();
                            });
                        })
                        .trigger(Trigger::new(d.id("usage-context")))
                        .content(move |_, _, _| card.clone())
                        .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

/// A box that opens a popover when clicked, as a button does.
#[derive(IntoElement)]
pub(crate) struct Trigger {
    base: Stateful<Div>,
    selected: bool,
}

impl Trigger {
    pub(crate) fn new(base: Stateful<Div>) -> Self {
        Self { base, selected: false }
    }
}

impl Styled for Trigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for Trigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl Selectable for Trigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for Trigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.base
    }
}

/// The shown account's whole report and every account, open while the
/// bar's item is clicked.
pub struct UsageCard {
    store: Entity<UsageStore>,
    accounts: Entity<AccountStore>,
    bar: WeakEntity<UsageView>,
    /// As the bar's.
    current: Option<String>,
    /// As the bar's.
    own: Option<tern_agent::AgentId>,
    /// As the bar's.
    chat: Option<String>,
}

impl UsageCard {
    /// The card of agent `agent`, which has no accounts.
    fn render_own(&mut self, agent: tern_agent::AgentId, cx: &mut Context<Self>) -> AnyElement {
        let now = SystemTime::now();
        let scope = self.store.update(cx, |s, _| {
            let u = s.agent_usage(agent.as_str());
            let report = u.report.as_ref();
            let updated = u.updated.map_or_else(|| "Not read yet".to_owned(), |t| format!("Updated {}", usage::ago(t, now)));
            template::Scope::new("usage.card")
                .var("title", crate::agents::agent_short_name(&agent))
                .var("updated", updated)
                .var("plan", report.and_then(|r| r.plan.clone()).unwrap_or_default())
                .var("email", "")
                .var("error", "")
                .var("extra", "")
                .var("reading", u.reading)
                .var("has_accounts", false)
                .list("limits", report.map(|r| r.limits.iter().map(|l| limit_scope(l, now)).collect()).unwrap_or_default())
                .list("accounts", Vec::new())
        });
        let scope = scope.slot("icon", crate::agents::agent_icon(&agent, cx.theme()));
        let store = self.store.downgrade();
        template::render(
            "usage.card",
            scope,
            &mut |name, _, f| match (name, f) {
                ("refresh", Framed::Button(b)) => {
                    let (store, agent) = (store.clone(), agent.clone());
                    b.on_click(move |_, _, cx| {
                        let _ = store.update(cx, |s, _| s.refresh_agent(agent.as_str()));
                    })
                    .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
        .into_any_element()
    }
}

impl Render for UsageCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(agent) = self.own.clone() {
            return self.render_own(agent, cx);
        }
        // As the bar decided; worked out alike before it drew.
        let before = self.bar.upgrade().and_then(|b| b.read(cx).shown.clone());
        let account = shown(self.current.as_deref().or(self.chat.as_deref()), before.as_deref(), self.accounts.read(cx));
        let store = self.store.downgrade();
        let title = self.accounts.read(cx).name(&account);
        let list = self.accounts.read(cx).list.clone();
        let names: Vec<String> = list.iter().map(|a| self.accounts.read(cx).name(&a.id)).collect();
        let offered = list.iter().filter(|a| a.active).count();
        let now = SystemTime::now();
        let scope = self.store.update(cx, |s, _| {
            let entries = list
                .iter()
                .zip(&names)
                .map(|(a, name)| {
                    // The email, unless it is the name already, and the usage.
                    let email = accounts::email(&a.id).filter(|e| e != name).unwrap_or_default();
                    let detail = [email, summary(s.get(&a.id))].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ");
                    template::Scope::default()
                        .var("name", name.as_str())
                        .var("detail", detail)
                        .var("shown", a.id == account)
                        .var("sign_in", s.get(&a.id).needs_sign_in())
                        .var("active", a.active)
                        .var("last", a.active && offered <= 1)
                        .var("removable", a.id != accounts::DEFAULT)
                        .var("switch_tip", if a.active { "Turn Off" } else { "Turn On" })
                })
                .collect();
            let u = s.get(&account);
            let report = u.report.as_ref();
            let limits = report.map(|r| r.limits.iter().map(|l| limit_scope(l, now)).collect()).unwrap_or_default();
            let updated = match u.updated {
                Some(t) => format!("Updated {}", usage::ago(t, now)),
                None if u.reading => "Reading…".into(),
                None => "Not read yet".into(),
            };
            let error = match (&u.error, report) {
                (Some(e), _) => e.clone(),
                (None, None) if !u.reading && u.checked => "No sign-in yet: run /login in a Claude tab of this account".into(),
                _ => String::new(),
            };
            template::Scope::new("usage.card")
                .var("title", title.as_str())
                .var("updated", updated)
                .var("plan", report.and_then(|r| r.plan.clone()).unwrap_or_default())
                .var(
                    "email",
                    // Not when it is the title already.
                    report.and_then(|r| r.email.clone()).or_else(|| accounts::email(&account)).filter(|e| *e != title).unwrap_or_default(),
                )
                .var("error", error)
                .var("sign_in", u.needs_sign_in())
                .var("extra", report.and_then(|r| r.extra.clone()).unwrap_or_default())
                .var("reading", u.reading)
                .var("has_accounts", true)
                .list("limits", limits)
                .list("accounts", entries)
        });
        let scope = scope.slot("icon", crate::agents::agent_icon(&self.store.read(cx).agent(), cx.theme()));
        let (bar, accounts, tab) = (self.bar.clone(), self.accounts.downgrade(), self.current.clone());
        // Closes the card and asks the workspace for an event.
        let act = move |ev: UsageEvent| {
            let bar = bar.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let _ = bar.update(cx, |b, cx| b.act(ev.clone(), cx));
            }
        };
        template::render(
            "usage.card",
            scope,
            &mut |name, ix, f| {
                let a = ix.and_then(|ix| list.get(ix));
                match (name, f, a) {
                    ("refresh", Framed::Button(b), _) => {
                        let (store, account) = (store.clone(), account.clone());
                        b.on_click(move |_, _, cx| {
                            let _ = store.update(cx, |s, cx| s.refresh(&account, cx));
                        })
                        .into_any_element()
                    },
                    ("dashboard", Framed::Button(b), _) => b.on_click(|_, _, cx| cx.open_url(usage::DASHBOARD)).into_any_element(),
                    ("status", Framed::Button(b), _) => b.on_click(|_, _, cx| cx.open_url(usage::STATUS_PAGE)).into_any_element(),
                    ("add", Framed::Button(b), _) => b.on_click(act(UsageEvent::Add)).into_any_element(),
                    // In a Claude tab: run it as this account; else open one.
                    // One turned off can't be run as.
                    ("account", Framed::Box(d), Some(a)) => {
                        let ev = match &tab {
                            _ if !a.active => None,
                            Some(t) if *t == a.id => None,
                            Some(_) => Some(UsageEvent::UseHere(a.id.clone())),
                            None => Some(UsageEvent::NewTab(a.id.clone())),
                        };
                        let d = d.id(("usage-account", ix.unwrap_or_default()));
                        match ev {
                            Some(ev) => d.cursor_pointer().on_click(act(ev)).into_any_element(),
                            None => d.into_any_element(),
                        }
                    },
                    ("sign_in", Framed::Button(b), _) => b.on_click(act(UsageEvent::SignIn(account.clone()))).into_any_element(),
                    ("account_sign_in", Framed::Button(b), Some(a)) => b.on_click(act(UsageEvent::SignIn(a.id.clone()))).into_any_element(),
                    ("new_tab", Framed::Button(b), Some(a)) => b.on_click(act(UsageEvent::NewTab(a.id.clone()))).into_any_element(),
                    ("rename", Framed::Button(b), Some(a)) => b.on_click(act(UsageEvent::Rename(a.id.clone()))).into_any_element(),
                    ("remove", Framed::Button(b), Some(a)) => b.on_click(act(UsageEvent::Remove(a.id.clone()))).into_any_element(),
                    // Turning off the account the shown tab runs as asks
                    // which one it switches to first.
                    ("enable", Framed::Switch(sw), Some(a)) => {
                        let (accounts, id) = (accounts.clone(), a.id.clone());
                        let in_use = tab.as_deref() == Some(a.id.as_str());
                        let bar = self.bar.clone();
                        sw.on_click(move |on, _, cx| {
                            cx.stop_propagation();
                            if !*on && in_use {
                                let _ = bar.update(cx, |b, cx| b.act(UsageEvent::TurnOff(id.clone()), cx));
                            } else {
                                let _ = accounts.update(cx, |s, cx| s.set_active(&id, *on, cx));
                            }
                        })
                        .into_any_element()
                    },
                    (_, f, _) => f.into_any_element(),
                }
            },
            cx,
        )
        .into_any_element()
    }
}

/// Passes on what a context card asks.
type Tell = Rc<dyn Fn(ContextAsk, &mut App)>;

/// What a context ring opens: how full the tab's context window is, its
/// limit to turn on or off and type, and its handoff.
pub struct ContextCard {
    /// The template that draws it.
    template: &'static str,
    tell: Tell,
    shown: Option<ContextShown>,
    /// Where the limit is typed (made at the first draw: it needs the window).
    input: Option<(Entity<InputState>, Subscription)>,
}

impl ContextCard {
    /// A card drawn by `template`; `tell` passes on what it asks.
    pub fn new(template: &'static str, tell: impl Fn(ContextAsk, &mut App) + 'static) -> Self {
        Self { template, tell: Rc::new(tell), shown: None, input: None }
    }

    /// Show this from the next draw on.
    pub fn show(&mut self, shown: ContextShown) {
        self.shown = Some(shown);
    }

    /// The limit is being typed.
    pub fn typing(&self, window: &Window, cx: &App) -> bool {
        self.input.as_ref().is_some_and(|(i, _)| i.read(cx).focus_handle(cx).is_focused(window))
    }

    /// The limit field, made once, showing the limit while it isn't typed in.
    fn input(&mut self, limit: u8, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let input = match &self.input {
            Some((input, _)) => input.clone(),
            None => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .mask_pattern(MaskPattern::Number { separator: None, fraction: None })
                        .default_value(limit.to_string())
                });
                let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| {
                    let Some(g) = this.shown.as_ref().map(|s| s.guard) else { return };
                    let text = input.read(cx).value();
                    let limit = match ev {
                        // Taken as typed once it is a limit it can be.
                        InputEvent::Change => ContextGuard::typed(&text),
                        // Done typing: the nearest one, or back to what it was.
                        InputEvent::PressEnter { .. } | InputEvent::Blur => {
                            let limit = ContextGuard::nearest(&text).unwrap_or(g.limit);
                            if text.trim() != limit.to_string() {
                                input.update(cx, |i, cx| i.set_value(limit.to_string(), window, cx));
                            }
                            Some(limit)
                        },
                        InputEvent::Focus => None,
                    };
                    if let Some(limit) = limit.filter(|l| *l != g.limit) {
                        (this.tell.clone())(ContextAsk::Guard(ContextGuard { limit, ..g }), cx);
                    }
                });
                self.input = Some((input.clone(), sub));
                input
            },
        };
        let typing = input.read(cx).focus_handle(cx).is_focused(window);
        if !typing && input.read(cx).value() != limit.to_string() {
            input.update(cx, |i, cx| i.set_value(limit.to_string(), window, cx));
        }
        input
    }
}

impl Render for ContextCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = self.shown.clone() else { return div().into_any_element() };
        let g = shown.guard;
        let input = self.input(g.limit, window, cx);
        let track = f64::from(f32::from(crate::style::el("chat.context.card.track", cx).px("width")));
        let used = shown.usage.map_or(0., |u| f64::from(u.percent.clamp(0., 100.)) / 100.);
        let scope = shown
            .scope(template::Scope::new(self.template))
            .var("context_fill", track * used)
            .var("limit_at", track * f64::from(g.limit) / 100. - 1.)
            .slot("input", Input::new(&input).small());
        template::render(
            self.template,
            scope,
            &mut |name, _, f| match (name, f) {
                (switch @ ("guard" | "auto_switch"), Framed::Switch(sw)) => {
                    let tell = self.tell.clone();
                    let guarding = switch == "guard";
                    sw.on_click(move |on, _, cx| {
                        cx.stop_propagation();
                        let guard = if guarding { ContextGuard { on: *on, ..g } } else { ContextGuard { auto_switch: *on, ..g } };
                        tell(ContextAsk::Guard(guard), cx);
                    })
                    .into_any_element()
                },
                (button @ ("hand_off" | "resume"), Framed::Button(b)) => {
                    let tell = self.tell.clone();
                    let ask = if button == "hand_off" { ContextAsk::HandOff } else { ContextAsk::Resume };
                    b.on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        tell(ask, cx);
                    })
                    .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_bar_follows_the_shown_agent() {
        use tern_agent::AgentId;
        let tab = |id: &str| Some(AgentId::new(id));
        assert_eq!(super::own_usage(tab("codex").as_ref()), tab("codex"));
        // Claude's are the accounts' numbers; a shell or an agent with no
        // quota leaves the bar on them.
        assert_eq!(super::own_usage(tab("claude").as_ref()), None);
        assert_eq!(super::own_usage(tab("gemini").as_ref()), None);
        assert_eq!(super::own_usage(None), None);
    }

    #[test]
    fn a_limit_that_started_over_has_no_number() {
        use std::time::{Duration, UNIX_EPOCH};
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let limit = |short: &str, used: f32, resets: u64| crate::usage::Limit {
            name: short.into(),
            short: short.into(),
            used,
            resets_at: Some(UNIX_EPOCH + Duration::from_secs(resets)),
            length: Duration::from_secs(3600),
        };
        let r = crate::usage::Report { limits: vec![limit("5h", 12., 2_000_000), limit("W", 63., 500_000)], ..Default::default() };
        assert_eq!(super::limits_line(&r, false, now), "5h 12% · W –");
        assert_eq!(super::limits_line(&r, true, now), "5h 12% · W – · Out of date");
    }

    use super::ContextShown;
    use crate::agents::{ContextGuard, Handoff};
    use crate::template::Scope;

    #[test]
    fn the_context_card_names_the_tabs_agent() {
        let shown = ContextShown {
            agent: "Claude".into(),
            usage: None,
            guard: ContextGuard::default(),
            handoff: Handoff::Asked,
            guards: true,
            takes_handoffs: true,
        };
        let scope = shown.scope(Scope::new("t"));
        assert_eq!(scope.text_var("agent").as_deref(), Some("Claude"));
        assert_eq!(scope.text_var("handoff_text").as_deref(), Some("Claude is writing a handoff…"));
        assert_eq!(scope.text_var("context_used").as_deref(), Some("Not known until Claude answers"));
    }

    #[test]
    fn an_agent_that_cant_hand_off_shows_only_its_ring() {
        let shown = ContextShown {
            agent: "Codex".into(),
            usage: None,
            guard: ContextGuard { on: true, limit: 50, auto_switch: true },
            handoff: Handoff::None,
            guards: false,
            takes_handoffs: true,
        };
        let scope = shown.scope(Scope::new("t"));
        assert_eq!(scope.text_var("context").as_deref(), Some("true"));
        for name in ["can_guard", "guarded", "over", "near", "can_hand_off"] {
            assert_eq!(scope.text_var(name).as_deref(), Some("false"), "{name}");
        }
    }

    #[test]
    fn the_ring_is_full_where_it_hands_off() {
        let at = |percent: f32, on: bool| {
            let shown = ContextShown {
                agent: "Claude".into(),
                usage: Some(crate::agents::ContextUse { percent, size: 200_000 }),
                guard: ContextGuard { on, limit: 40, auto_switch: true },
                handoff: Handoff::None,
                guards: true,
                takes_handoffs: true,
            };
            let scope = shown.scope(Scope::new("t"));
            ["context_number", "context_ring", "near"].map(|v| scope.text_var(v).unwrap_or_default().to_string())
        };
        assert_eq!(at(20., true), ["20", "50", "false"]);
        assert_eq!(at(32., true), ["32", "80", "true"]);
        assert_eq!(at(55., true), ["55", "100", "true"]);
        // No limit: the window itself.
        assert_eq!(at(55., false), ["55", "55", "false"]);
    }
}
