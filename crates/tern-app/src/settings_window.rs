//! The Settings window (⌘,): a page per section, as in T3 Code. The pages
//! show and change what `settings.json` holds (its every key stays there
//! for editing by hand: General ▸ Settings file), and Connections turns on
//! `tern --web`, Tern's terminals in a browser on another device: it makes
//! one-time pairing links (with a QR code for a phone's camera), and lists
//! the paired devices to revoke them.
//!
//! Drawn by the `settings` templates; the code fills the rows and attaches
//! what each control does.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme, Sizable, WindowExt as _};
use gpui_kit::*;

use tern_agent::AgentId;
use tern_web::access::{self, Access, NewPairing};

#[cfg(target_os = "macos")]
use crate::permissions;
use crate::template::{self, Framed, on_event};
use crate::theme_picker::OpenSettings;
use crate::{restart, settings, style, theme_picker, update};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Appearance,
    Terminal,
    Editor,
    Agents,
    Connections,
    Workspaces,
    /// The worktree cleanup rules (Orca's Workspace Cleanup pane).
    Cleanup,
    Scripts,
    /// macOS only.
    Permissions,
}

/// Each section: what it is, its label and icon.
const SECTIONS: &[(Section, &str, &str)] = &[
    (Section::General, "General", "settings-2"),
    (Section::Appearance, "Appearance", "palette"),
    (Section::Terminal, "Terminal", "square-terminal"),
    (Section::Editor, "Editor", "file-code"),
    (Section::Agents, "Agents", "bot"),
    (Section::Connections, "Connections", "globe"),
    (Section::Workspaces, "Workspaces", "folder"),
    (Section::Cleanup, "Cleanup", "sparkles"),
    (Section::Scripts, "Scripts", "play"),
    (Section::Permissions, "Permissions", "shield-check"),
];

/// The group a section is listed under in the side list (T3 Code's).
fn nav_group(s: Section) -> &'static str {
    match s {
        Section::General | Section::Appearance | Section::Terminal | Section::Editor => "Preferences",
        Section::Agents => "Agents",
        Section::Workspaces | Section::Cleanup | Section::Scripts => "Code",
        Section::Connections => "Connections",
        Section::Permissions => "More",
    }
}

/// Whether the side list shows a group's heading (T3 Code hides the first
/// and the last).
fn nav_heading_shown(group: &str) -> bool {
    !matches!(group, "Preferences" | "More")
}

/// The sections this platform has.
fn sections() -> Vec<&'static (Section, &'static str, &'static str)> {
    SECTIONS.iter().filter(|s| cfg!(target_os = "macos") || s.0 != Section::Permissions).collect()
}

/// How often Connections looks again at the server (a server started or
/// stopped by hand shows too).
const REFRESH: Duration = Duration::from_secs(2);
/// How long a server may take to listen (it first asks Tailscale for its
/// address) before starting counts as failed.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// How long "Copied" shows.
const COPIED: Duration = Duration::from_secs(2);

/// The window while it is open, and its view.
#[derive(Default)]
struct Open(Option<(AnyWindowHandle, WeakEntity<SettingsView>)>);

impl Global for Open {}

actions!(tern, [ManageWorkspaces]);

pub fn init(cx: &mut App) {
    // Main windows don't handle it: they open `settings.json` on `OpenSettingsFile`.
    cx.on_action(|_: &OpenSettings, cx| open(cx));
    cx.on_action(|_: &ManageWorkspaces, cx| open_workspaces(cx));
}

/// Open the Settings window at its Workspaces page.
pub fn open_workspaces(cx: &mut App) {
    if let Err(e) = open_at(Section::Workspaces, cx) {
        log::error!("can't show the Workspaces page: {e}");
    }
}

/// Open Settings at the page of the project `root` is (a folder, or a
/// worktree of it), as T3 Code's Project settings.
pub fn open_project(root: PathBuf, cx: &mut App) {
    let root = crate::workspaces_page::head_of(&dunce::canonicalize(&root).unwrap_or(root));
    cx.defer(move |cx| {
        open_now(cx);
        if let Some((_, view)) = cx.default_global::<Open>().0.clone() {
            let _ = view.update(cx, |v, cx| v.show_project(root, cx));
        }
    });
}

/// Open Settings at `section` (once the window that asked is done updating).
fn open_at(section: Section, cx: &mut App) -> Result<(), &'static str> {
    cx.defer(move |cx| {
        open_now(cx);
        if let Some((_, view)) = cx.default_global::<Open>().0.clone()
            && view.update(cx, |v, cx| v.select(section, cx)).is_err()
        {
            log::error!("can't show the settings page: the view is gone");
        }
    });
    Ok(())
}

/// Open Settings: as T3 Code does, a modal over the main window in front
/// (else the first one); in a window of its own when there is none. Put
/// off until the window that asked (its action, its button) is done
/// updating: it can't be updated from inside its own update.
pub fn open(cx: &mut App) {
    cx.defer(open_now);
}

fn open_now(cx: &mut App) {
    let mains = crate::main_window::windows(cx);
    let front = cx.active_window().filter(|h| mains.iter().any(|(m, _)| m == h)).or_else(|| mains.first().map(|(h, _)| *h));
    if let Some(handle) = front {
        let opened = handle.update(cx, |_, window, cx| {
            let view = cx.new(|cx| {
                let mut v = SettingsView::new(window, cx);
                v.modal = true;
                v
            });
            let weak = view.downgrade();
            window.open_dialog(cx, move |dialog, window, _| {
                let viewport = window.viewport_size();
                let width = (viewport.width - px(64.)).min(px(1280.));
                let height = (viewport.height - px(96.)).min(px(960.));
                let view = view.clone();
                dialog
                    .w(width)
                    .p_0()
                    .margin_top(px(48.))
                    .close_button(false)
                    // Cached: the window under it draws every frame its terminals
                    // and spinners change, and the page (the Workspaces list
                    // above all) needn't be built again each time.
                    .content(move |c, _, _| {
                        c.child(div().h(height).w_full().child(view.clone().cached(StyleRefinement::default().size_full())))
                    })
            });
            weak
        });
        if let Ok(view) = opened {
            cx.default_global::<Open>().0 = Some((handle, view));
            return;
        }
    }
    if let Some((h, _)) = cx.default_global::<Open>().0.clone()
        && h.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let bounds = Bounds::centered(None, size(px(920.), px(640.)), cx);
    let opened = gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("Settings".into()), ..Default::default() }),
            window_min_size: Some(size(px(640.), px(420.))),
            window_background: crate::style::backdrop(cx).appearance,
            app_id: Some("dev.tern.Tern".into()),
            ..Default::default()
        },
        cx,
        |window, cx| cx.new(|cx| SettingsView::new(window, cx)),
    );
    match opened {
        Ok((handle, view)) => {
            cx.default_global::<Open>().0 = Some((handle, view.downgrade()));
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        },
        Err(e) => log::error!("failed to open the Settings window: {e}"),
    }
}

/// Debug control: open the window at the section labeled `label`.
#[cfg(debug_assertions)]
pub fn show(label: &str, cx: &mut App) -> String {
    let Some(&(section, ..)) = SECTIONS.iter().find(|s| s.1.eq_ignore_ascii_case(label)) else { return "error: no such section".into() };
    match open_at(section, cx) {
        Ok(()) => "ok".into(),
        Err(e) => format!("error: {e}"),
    }
}

/// Debug control: `click X Y`, `key K` (see `control`) in the window.
#[cfg(debug_assertions)]
pub fn input(line: &str, cx: &mut App) -> String {
    let Some((h, _)) = cx.default_global::<Open>().0.clone() else { return "error: no Settings window".into() };
    h.update(cx, |_, window, cx| crate::control::input(line, window, cx).unwrap_or_else(|| "error: unknown command".into()))
        .unwrap_or_else(|_| "error: window closed".into())
}

/// At launch: serve the terminals again if the app had that on (the server
/// outlives the app, but not a restart of the machine), and replace a server
/// an update left behind, which would keep serving its own, older page.
pub fn start_remote_at_launch(cx: &mut App) {
    cx.background_spawn(async move {
        if !tern_web::wanted() {
            return;
        }
        let started = match tern_web::serving() {
            None => tern_web::start(),
            Some(_) => tern_web::replace_outdated(),
        };
        if let Err(e) = started {
            log::warn!("can't start serving the terminals: {e}");
        }
    })
    .detach();
}

type Handler = Rc<dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)>;

/// Debug control: type `text` in agent `id`'s arguments field and press Return.
#[cfg(debug_assertions)]
pub fn type_args(id: &str, text: &str, cx: &mut App) -> String {
    let Some((h, view)) = cx.default_global::<Open>().0.clone() else { return "error: no Settings window".into() };
    let Ok(Some(field)) = view.read_with(cx, |v, _| v.arg_fields.get(&AgentId::new(id)).cloned()) else {
        return "error: no such field".into();
    };
    let typed = h.update(cx, |_, window, cx| {
        field.update(cx, |input, cx| {
            input.set_value(text.to_owned(), window, cx);
            cx.emit(InputEvent::Change);
            cx.emit(InputEvent::PressEnter { secondary: false, shift: false });
        })
    });
    if typed.is_ok() { "ok".into() } else { "error: window closed".into() }
}

/// Keep `value` as the arguments of agent `id`'s tabs.
fn save_args(id: &AgentId, value: &str, cx: &mut App) {
    if id.is(tern_agent::CLAUDE) {
        crate::window_state::set_claude_args(value);
    } else {
        settings::set_value(&["agents", "args", id.as_str()], (!value.is_empty()).then(|| value.into()), cx);
    }
}

/// A setting on a page.
struct Row {
    /// The titled card it is listed in (T3 Code's sections); "" has no title.
    group: &'static str,
    title: String,
    /// Its agent, whose logo it shows.
    agent: Option<AgentId>,
    /// The field for that agent's arguments.
    field: Option<Entity<InputState>>,
    description: String,
    /// An agent's command line, in a monospace line under the title (Orca's).
    command: Option<String>,
    /// Whether its details are open; `None`: it has none to show.
    open: Option<bool>,
    /// Shown faded: an agent not installed.
    dim: bool,
    /// A word beside the title (Default).
    badge: Option<&'static str>,
    problem: Option<String>,
    value: Option<String>,
    control: Control,
}

enum Control {
    None,
    Switch {
        on: bool,
        busy: bool,
        toggle: Handler,
    },
    Action {
        label: &'static str,
        busy: bool,
        run: Handler,
    },
    Stepper(Stepper),
    /// One of several choices, in a menu under a button showing the one
    /// chosen (Orca's select): their labels, the one chosen, and what
    /// picking the `n`th does.
    Menu {
        labels: Vec<String>,
        chosen: Option<usize>,
        pick: Pick,
    },
    /// One of a few choices, each a button: their labels, the one chosen,
    /// and what picking the `n`th does.
    Choice {
        labels: Vec<&'static str>,
        chosen: usize,
        pick: Pick,
    },
}

/// What picking a row's `n`th choice does.
type Pick = Rc<dyn Fn(usize, &mut App)>;

/// A row's choice buttons are numbered `row * CHOICE_STRIDE + choice`, so a
/// click tells both apart.
const CHOICE_STRIDE: usize = 16;

/// The Agents page's cards of agents found on the PATH, and of the others.
const INSTALLED: &str = "Installed";
const AVAILABLE: &str = "Available to install";

/// `rows`, listed in the card titled `group`.
fn grouped(group: &'static str, rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter().map(|r| Row { group, ..r }).collect()
}

/// A number in `settings.json`, changed a step at a time.
#[derive(Clone, Copy)]
struct Stepper {
    path: &'static [&'static str],
    value: f64,
    default: f64,
    step: f64,
    min: f64,
    max: f64,
    decimals: usize,
}

impl Stepper {
    fn show(&self, v: f64) -> String {
        format!("{v:.*}", self.decimals)
    }

    /// One step up (`1.`) or down (`-1.`), kept on the step's grid.
    fn stepped(&self, dir: f64) -> f64 {
        let v = ((self.value / self.step).round() + dir) * self.step;
        let scale = 10f64.powi(self.decimals as i32);
        (v.clamp(self.min, self.max) * scale).round() / scale
    }
}

impl Row {
    fn new(title: impl Into<String>) -> Self {
        Row {
            group: "",
            title: title.into(),
            agent: None,
            field: None,
            description: String::new(),
            command: None,
            open: None,
            dim: false,
            badge: None,
            problem: None,
            value: None,
            control: Control::None,
        }
    }

    /// A line under the title: what the row stands at (a path, a version,
    /// a state), or, as T3 Code's rows, what the setting does.
    fn about(mut self, d: impl Into<String>) -> Self {
        self.description = d.into();
        self
    }

    fn value(mut self, v: impl Into<String>) -> Self {
        self.value = Some(v.into());
        self
    }

    fn action(mut self, label: &'static str, run: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static) -> Self {
        self.control = Control::Action { label, busy: false, run: Rc::new(run) };
        self
    }

    fn choice(mut self, labels: Vec<&'static str>, chosen: usize, pick: impl Fn(usize, &mut App) + 'static) -> Self {
        self.control = Control::Choice { labels, chosen, pick: Rc::new(pick) };
        self
    }

    fn switch(mut self, on: bool, toggle: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static) -> Self {
        self.control = Control::Switch { on, busy: false, toggle: Rc::new(toggle) };
        self
    }

    fn busy(mut self, b: bool) -> Self {
        if let Control::Switch { busy, .. } | Control::Action { busy, .. } = &mut self.control {
            *busy = b;
        }
        self
    }

    fn scope(&self, i: usize, first: bool, theme: &gpui_kit::component::Theme) -> template::Scope {
        let mut s = template::Scope::new(format!("row-{i}"))
            .at(i)
            .var("first", first)
            .slot_opt("icon", self.agent.as_ref().map(|a| crate::agents::agent_icon_sized(a, 16., theme)))
            .slot_opt("field", self.field.as_ref().map(|f| Input::new(f).small()))
            .var("title", self.title.clone())
            .var("description", self.description.clone())
            .var("problem", self.problem.clone().unwrap_or_default())
            .var("has_icon", self.agent.is_some())
            .var("has_field", self.field.is_some())
            .var("command", self.command.clone().unwrap_or_default())
            .var("expandable", self.open.is_some())
            .var("open", self.open == Some(true))
            .var("dim", self.dim)
            .var("badge", self.badge.unwrap_or_default());
        match &self.control {
            Control::None => {},
            Control::Menu { labels, chosen, .. } => {
                let shown = chosen.and_then(|k| labels.get(k)).cloned().unwrap_or_else(|| "Choose…".into());
                s = s.var("menu", shown)
            },
            Control::Switch { on, busy, .. } => s = s.var("switch", true).var("on", *on).var("busy", *busy),
            Control::Action { label, busy, .. } => s = s.var("action", *label).var("busy", *busy),
            Control::Choice { labels, chosen, .. } => {
                let choices = labels
                    .iter()
                    .enumerate()
                    .map(|(k, l)| {
                        template::Scope::new(format!("choice-{i}-{k}")).var("label", *l).var("on", k == *chosen).at(i * CHOICE_STRIDE + k)
                    })
                    .collect();
                s = s.var("choice", true).numbered("choices", choices)
            },
            Control::Stepper(st) => {
                s = s
                    .var("stepper", true)
                    .var("value", st.show(st.value))
                    .var("default", st.show(st.default))
                    .var("changed", st.value != st.default)
                    .var("at_min", st.value <= st.min)
                    .var("at_max", st.value >= st.max)
            },
        }
        if let Some(v) = &self.value {
            s = s.var("value", v.clone());
        }
        s
    }
}

/// What Connections knows of the server.
#[derive(Default)]
struct Remote {
    /// The running server, as of the last look.
    serving: Option<tern_web::Serving>,
    /// Who has access, as of the last look.
    access: Access,
    /// The pairing link made here, until it's used, revoked or expired.
    pairing: Option<NewPairing>,
    /// Looked at least once.
    checked: bool,
    /// Starting or stopping the server, or changing who has access.
    busy: bool,
    error: Option<String>,
    copied: Option<Instant>,
}

/// What macOS lets Tern do, as of the last look.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Granted {
    notifications: permissions::Notifications,
}

#[cfg(target_os = "macos")]
fn look_up_permissions() -> Granted {
    Granted { notifications: permissions::notifications() }
}

/// Whether the server runs and who has access.
fn look_up() -> (Option<tern_web::Serving>, Access) {
    (tern_web::serving(), access::load())
}

pub struct SettingsView {
    section: Section,
    /// `settings.json` as of the templates' `generation` (each load compiles
    /// them anew).
    file: serde_json::Value,
    generation: u64,
    remote: Remote,
    /// Each agent and where its command is, as of the last look.
    agents: Option<Vec<(AgentId, Option<PathBuf>)>>,
    looking_for_agents: bool,
    /// Each installed agent's arguments field, made when the page shows.
    arg_fields: HashMap<AgentId, Entity<InputState>>,
    /// The fields changed and not saved yet.
    args_edited: HashSet<AgentId>,
    /// The agents whose details (their arguments field) are open.
    expanded: HashSet<AgentId>,
    _arg_subs: Vec<Subscription>,
    /// The field for `agents.context_limit`, made when the page shows.
    limit_field: Option<Entity<InputState>>,
    /// What is wrong with the limit typed there, until it is fixed.
    limit_problem: Option<String>,
    #[cfg(target_os = "macos")]
    granted: Option<Granted>,
    /// What the desktop does behind the window, as last set.
    backdrop: crate::style::Backdrop,
    /// Shown as a modal over a main window (T3 Code's), not in a window of its own.
    modal: bool,
    /// The Workspaces page, made when it first shows.
    workspaces: Option<Entity<crate::workspaces_page::WorkspacesPage>>,
    _workspaces_sub: Option<Subscription>,
    /// The project whose page shows in place of the Workspaces list, and
    /// what was looked up about it (None while looking).
    project: Option<(PathBuf, Option<ProjectInfo>)>,
    scripts: Option<Entity<crate::scripts::ScriptsPage>>,
    _refresh: Task<()>,
    _cleanup_sub: Subscription,
}

impl SettingsView {
    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let refresh = cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                tick = tick.wrapping_add(1);
                // A project's files edited meanwhile (its scripts, .worktreeinclude).
                if tick.is_multiple_of(3)
                    && this
                        .update(cx, |v, cx| {
                            if v.section == Section::Workspaces {
                                v.load_project(cx)
                            }
                        })
                        .is_err()
                {
                    break;
                }
                let Ok(look) = this.update(cx, |v, _| v.section == Section::Connections && !v.remote.busy) else { break };
                if look {
                    let found = cx.background_spawn(async move { look_up() }).await;
                    if this.update(cx, |v, cx| v.found(found, cx)).is_err() {
                        break;
                    }
                }
                // Changed in System Settings meanwhile, or answered at macOS's prompt.
                #[cfg(target_os = "macos")]
                if this.update(cx, |v, _| v.section == Section::Permissions).unwrap_or(false) {
                    let granted = cx.background_spawn(async move { look_up_permissions() }).await;
                    if this.update(cx, |v, cx| v.set_granted(granted, cx)).is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(REFRESH).await;
            }
        });
        SettingsView {
            section: Section::General,
            file: settings::file_value(cx),
            generation: generation(cx),
            remote: Remote::default(),
            agents: None,
            looking_for_agents: false,
            arg_fields: HashMap::new(),
            limit_field: None,
            limit_problem: None,
            args_edited: HashSet::new(),
            expanded: HashSet::new(),
            _arg_subs: Vec::new(),
            #[cfg(target_os = "macos")]
            granted: None,
            backdrop: crate::style::Backdrop::default(),
            modal: false,
            workspaces: None,
            _workspaces_sub: None,
            project: None,
            scripts: None,
            _refresh: refresh,
            _cleanup_sub: cx.observe_global::<crate::worktree_cleanup::State>(|_, cx| cx.notify()),
        }
    }

    /// Show `section`. Connections looks at the server at once, not at the
    /// next refresh, and Permissions at what macOS allows.
    fn select(&mut self, section: Section, cx: &mut Context<Self>) {
        if section == Section::Connections && self.section != section {
            cx.spawn(async move |this, cx| {
                let found = cx.background_spawn(async move { look_up() }).await;
                let _ = this.update(cx, |v, cx| v.found(found, cx));
            })
            .detach();
        }
        #[cfg(target_os = "macos")]
        if section == Section::Permissions && self.section != section {
            self.look_at_permissions(cx);
        }
        if section == Section::Agents && self.section != section {
            self.look_for_agents(cx);
            // Anew from what is saved: the Flags menu or the file may have changed it.
            self.arg_fields.clear();
            self._arg_subs.clear();
            self.limit_field = None;
            self.limit_problem = None;
        }
        // Anew each time it shows: folders and worktrees change meanwhile.
        if section == Section::Workspaces
            && (self.section != section || self.project.is_some())
            && let Some(page) = &self.workspaces
        {
            page.update(cx, |p, cx| p.rescan(cx));
        }
        if section == Section::Cleanup && self.section != section {
            // Counted again: worktrees changed meanwhile.
            cx.global_mut::<crate::worktree_cleanup::State>().preview = None;
        }
        // Its side list entry leads back to the list from a project's page.
        self.project = None;
        self.section = section;
        cx.notify();
    }

    /// Show the page of the project at `root` (Settings ▸ Workspaces ▸ it).
    fn show_project(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.select(Section::Workspaces, cx);
        self.project = Some((root.clone(), None));
        self.load_project(cx);
    }

    /// Look the project up again (off the UI thread): its branches, scripts.
    fn load_project(&mut self, cx: &mut Context<Self>) {
        let Some((root, _)) = self.project.clone() else { return };
        let open = crate::main_window::open_roots(cx).into_iter().map(|(p, _)| p).collect::<Vec<_>>();
        cx.spawn(async move |this, cx| {
            let info = cx.background_spawn(async move { ProjectInfo::look_up(root, &open) }).await;
            let _ = this.update(cx, |v, cx| {
                if let Some((at, slot)) = &mut v.project
                    && *at == info.root
                {
                    *slot = Some(info);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// See which agents are installed, off the UI thread.
    fn look_for_agents(&mut self, cx: &mut Context<Self>) {
        if self.looking_for_agents {
            return;
        }
        self.looking_for_agents = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { crate::agents::installed(&tern_agent::registry()) }).await;
            let _ = this.update(cx, |v, cx| {
                v.agents = Some(found);
                v.looking_for_agents = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Make the arguments field of each installed agent that has none.
    fn make_arg_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let installed: Vec<AgentId> = self
            .agents
            .iter()
            .flatten()
            .filter(|(id, at)| at.is_some() && !self.arg_fields.contains_key(id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in installed {
            let value = crate::agents::user_args(&id, cx);
            let field = cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder("Arguments for new tabs"));
            let agent = id.clone();
            self._arg_subs.push(cx.subscribe_in(&field, window, move |this, field, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => {
                    this.args_edited.insert(agent.clone());
                },
                InputEvent::PressEnter { .. } | InputEvent::Blur if this.args_edited.remove(&agent) => {
                    let value = field.read(cx).value().trim().to_owned();
                    save_args(&agent, &value, cx);
                },
                _ => {},
            }));
            self.arg_fields.insert(id, field);
        }
        if self.limit_field.is_none() {
            let value = self.get(&["agents", "context_limit"], cx).and_then(|v| v.as_u64()).filter(|&l| l > 0);
            let value = value.map(|l| l.to_string()).unwrap_or_default();
            let field = cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder("Off"));
            self._arg_subs.push(cx.subscribe_in(&field, window, |this, field, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } | InputEvent::Blur = ev {
                    let typed = field.read(cx).value().trim().to_owned();
                    this.save_limit(&typed, field, window, cx);
                }
            }));
            self.limit_field = Some(field);
        }
    }

    /// Keep the limit typed as `typed` in `agents.context_limit`: none when
    /// the field is empty; a number out of bounds becomes the nearest one.
    fn save_limit(&mut self, typed: &str, field: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::agents::ContextGuard;
        let limit = match (typed.is_empty(), ContextGuard::nearest(typed)) {
            (true, _) => None,
            (false, Some(limit)) => Some(limit),
            (false, None) => {
                self.limit_problem = Some(format!("Not a number: type {} to {}, or nothing.", ContextGuard::MIN, ContextGuard::MAX));
                cx.notify();
                return;
            },
        };
        self.limit_problem = None;
        if limit.map(|l| l.to_string()).as_deref() != Some(typed) && !typed.is_empty() {
            let shown = limit.map(|l| l.to_string()).unwrap_or_default();
            field.update(cx, |input, cx| input.set_value(shown, window, cx));
        }
        let saved = self.get(&["agents", "context_limit"], cx).and_then(|v| v.as_u64());
        if saved != limit.map(u64::from) {
            settings::set_value(&["agents", "context_limit"], limit.map(Into::into), cx);
        }
        cx.notify();
    }

    /// What a new tab opens (Orca's "Default agent" select): an installed
    /// agent, or the plain terminal.
    fn default_agent_row(&mut self, cx: &mut Context<Self>) -> Row {
        let default = self.text(&["agents", "default"], cx).unwrap_or_else(|| tern_agent::CLAUDE.to_owned());
        let registry = tern_agent::registry();
        let mut ids: Vec<String> = self.agents.iter().flatten().filter(|(_, at)| at.is_some()).map(|(id, _)| id.to_string()).collect();
        // One not installed (any more) still shows while it is the default.
        if default != crate::agents::DEFAULT_SHELL && !ids.contains(&default) {
            ids.push(default.clone());
        }
        ids.push(crate::agents::DEFAULT_SHELL.to_owned());
        let labels = ids
            .iter()
            .map(|id| {
                if id == crate::agents::DEFAULT_SHELL {
                    "Terminal".to_owned()
                } else {
                    registry.get(id).map_or_else(|| id.clone(), |d| d.name.clone())
                }
            })
            .collect();
        let chosen = ids.iter().position(|id| *id == default);
        Row {
            control: Control::Menu {
                labels,
                chosen,
                pick: Rc::new(move |k, cx| {
                    // Claude, the default's default, leaves the key out.
                    let value = ids.get(k).filter(|id| id.as_str() != tern_agent::CLAUDE).map(|id| id.clone().into());
                    settings::set_value(&["agents", "default"], value, cx);
                }),
            },
            ..Row::new("Default agent").about("What a new tab (⌘T) opens.")
        }
    }

    /// Each agent as Orca lists them: those found on the PATH under
    /// Installed, the others under Available to install, faded. An
    /// installed one opens to its arguments field.
    fn agent_rows(&mut self, cx: &mut Context<Self>) -> (Vec<Row>, Vec<Row>) {
        let default = self.text(&["agents", "default"], cx).unwrap_or_else(|| tern_agent::CLAUDE.to_owned());
        let registry = tern_agent::registry();
        let (mut here, mut missing) = (vec![], vec![]);
        for (id, at) in self.agents.clone().unwrap_or_default() {
            let Some(d) = registry.get(id.as_str()) else { continue };
            let mut row = Row::new(d.name.clone());
            row.badge = (default == id.as_str()).then_some("Default");
            match &at {
                Some(at) => {
                    let args = crate::agents::user_args(&id, cx);
                    let at = crate::dirs::tilde(at);
                    row.command = Some(if args.trim().is_empty() { at } else { format!("{at} {}", args.trim()) });
                    let open = self.expanded.contains(&id);
                    row.open = Some(open);
                    if open {
                        row.field = self.arg_fields.get(&id).cloned();
                    }
                    here.push(Row { agent: Some(id), ..row });
                },
                None => {
                    row.command = Some(d.command.clone());
                    row.dim = true;
                    row.description = "Not found on your PATH.".into();
                    missing.push(Row { agent: Some(id), ..row });
                },
            }
        }
        (here, missing)
    }

    fn found(&mut self, (serving, access): (Option<tern_web::Serving>, Access), cx: &mut Context<Self>) {
        if self.remote.busy {
            return;
        }
        self.remote.checked = true;
        if self.remote.serving != serving || self.remote.access != access {
            // Running after all (started by hand, or late): why it didn't start is old news.
            if serving.is_some() && self.remote.serving.is_none() {
                self.remote.error = None;
            }
            self.remote.serving = serving;
            self.set_access(access);
            cx.notify();
        } else if self.remote.pairing.is_some() {
            // Its countdown.
            cx.notify();
        }
    }

    /// Who has access now; the pairing link shown goes once it's used,
    /// revoked or expired.
    fn set_access(&mut self, access: Access) {
        let r = &mut self.remote;
        if r.pairing.as_ref().is_some_and(|p| !access.pairings.iter().any(|q| q.id == p.id) || p.expires <= access::now()) {
            r.pairing = None;
        }
        r.access = access;
    }

    /// `settings.json`, read again after a load.
    fn file(&mut self, cx: &App) -> &serde_json::Value {
        let g = generation(cx);
        if g != self.generation {
            self.generation = g;
            self.file = settings::file_value(cx);
        }
        &self.file
    }

    fn get(&mut self, path: &[&str], cx: &App) -> Option<serde_json::Value> {
        path.iter().try_fold(self.file(cx), |v, k| v.get(*k)).cloned()
    }

    fn number(&mut self, path: &'static [&'static str], default: f64, step: f64, (min, max): (f64, f64), cx: &App) -> Control {
        let value = self.get(path, cx).and_then(|v| v.as_f64()).unwrap_or(default);
        let decimals = if step < 0.1 {
            2
        } else if step < 1. {
            1
        } else {
            0
        };
        Control::Stepper(Stepper { path, value, default, step, min, max, decimals })
    }

    /// A window setting at `path`, a number: its default is the
    /// theme's `window.<prop>` when it sets one, else `builtin`.
    fn window_number(
        &mut self,
        path: &'static [&'static str],
        prop: &str,
        builtin: f64,
        step: f64,
        range: (f64, f64),
        cx: &App,
    ) -> Control {
        let default = settings::theme_element("window", prop, cx).and_then(|v| v.as_f64()).unwrap_or(builtin);
        self.number(path, default, step, range, cx)
    }

    fn flag(&mut self, path: &'static [&'static str], default: bool, cx: &App) -> (bool, Handler) {
        let on = self.get(path, cx).and_then(|v| v.as_bool()).unwrap_or(default);
        // Back to the default leaves the key out.
        let toggle: Handler = Rc::new(move |_, _, cx| settings::set_value(path, (on == default).then_some((!on).into()), cx));
        (on, toggle)
    }

    fn text(&mut self, path: &[&str], cx: &App) -> Option<String> {
        self.get(path, cx).and_then(|v| v.as_str().map(str::to_owned))
    }

    fn rows(&mut self, cx: &mut Context<Self>) -> Vec<Row> {
        match self.section {
            Section::General => {
                let mut app = vec![];
                if cfg!(target_os = "macos") {
                    let shown = tern_menubar::setting::enabled(&tern_menubar::setting::file());
                    app.push(Row::new("Menu bar icon").about("Show Tern's agents and their state in the menu bar.").switch(
                        shown,
                        |_, window, cx| {
                            window.dispatch_action(Box::new(crate::ToggleMenuBarIcon), cx);
                            // Drawn again once the action has changed the file.
                            cx.defer_in(window, |_, _, cx| cx.notify());
                        },
                    ));
                }
                app.push(
                    Row::new("Background terminals")
                        .about("The terminals run in a service that outlives the app.")
                        .action("Restart…", |_, window, cx| restart::confirm(window, cx)),
                );
                let mut rows = grouped("App", app);
                let (ask, toggle_ask) = self.flag(&["confirm", "close_running"], true, cx);
                rows.extend(grouped(
                    "Confirmations",
                    vec![
                        Row::new("Closing a running chat or terminal")
                            .about("Ask before stopping an agent or command that's still running.")
                            .switch(ask, move |v, w, cx| toggle_ask(v, w, cx)),
                    ],
                ));
                rows.extend(grouped(
                    "Files",
                    vec![
                        Row::new("Settings file")
                            .about("Every setting, including those not on these pages.")
                            .action("Open", |_, _, cx| crate::main_window::open_settings_file(cx)),
                        Row::new("Config folder")
                            .about(crate::dirs::tilde(&crate::dirs::config()))
                            .action("Show", |_, _, cx| cx.reveal_path(&crate::dirs::config())),
                    ],
                ));
                rows.extend(grouped(
                    "About",
                    vec![
                        Row::new("Version")
                            .about(format!("Tern {}", env!("CARGO_PKG_VERSION")))
                            .action("Check for Updates", |_, window, cx| window.dispatch_action(Box::new(update::CheckForUpdates), cx)),
                    ],
                ));
                rows
            },
            Section::Appearance => {
                let (_, theme) = settings::themes(cx);
                let (locked, lock) = self.flag(&["layout", "locked"], false, cx);
                let chat_size = crate::chat_settings::default_size(cx).round().into();
                let (least, most) = crate::chat_settings::TEXT_SIZES;
                let chat_sizes = (least.into(), most.into());
                let width = cx.global::<settings::AgentsConfig>().chat_width;
                let widths = settings::ChatWidth::ALL;
                let mut rows = grouped(
                    "Theme",
                    vec![
                        Row::new("Theme")
                            .about("Colors of the app, its terminals and its editor.")
                            .value(theme.to_string())
                            .action("Change…", |_, window, cx| theme_picker::open(window, cx)),
                        Row {
                            control: self.number(&["ui", "font_size"], 16., 1., (10., 24.), cx),
                            ..Row::new("Text size").about("Size of the app's text, in points.")
                        },
                    ],
                );
                rows.extend(grouped(
                    "Chat",
                    vec![
                        Row {
                            control: self.number(&["agents", "chat_font_size"], chat_size, 1., chat_sizes, cx),
                            ..Row::new("Chat text size").about("Size of the messages in chat tabs.")
                        },
                        Row::new("Chat width").about("How wide the messages may grow in a wide window.").choice(
                            widths.iter().map(|w| w.label()).collect(),
                            widths.iter().position(|w| *w == width).unwrap_or(0),
                            move |k, cx| widths[k].save(cx),
                        ),
                    ],
                ));
                rows.extend(grouped(
                    "Window",
                    vec![
                        Row {
                            control: self.window_number(&["ui", "window_opacity"], "background_opacity", 1., 0.05, (0., 1.), cx),
                            ..Row::new("Window opacity").about("Below 1, the desktop shows through the window.")
                        },
                        Row {
                            control: self.window_number(&["ui", "window_blur"], "background_blur", 20., 5., (0., 100.), cx),
                            ..Row::new("Background blur").about("How much the desktop behind a see-through window is blurred.")
                        },
                        Row::new("Lock layout")
                            .about("Turn off moving and resizing panels.")
                            .switch(locked, move |v, w, cx| lock(v, w, cx)),
                    ],
                ));
                rows
            },
            Section::Terminal => {
                let font = self.text(&["terminal", "font_family"], cx).unwrap_or_else(|| "Default".into());
                let mut rows = grouped(
                    "Font",
                    vec![
                        Row::new("Font").about("Set as terminal.font_family in the settings file.").value(font),
                        Row { control: self.number(&["terminal", "font_size"], 13., 1., (6., 40.), cx), ..Row::new("Font size") },
                        Row { control: self.number(&["terminal", "line_height"], 1.25, 0.05, (1., 2.), cx), ..Row::new("Line height") },
                    ],
                );
                let (read, toggle_read) = self.flag(&["terminal", "clipboard_read"], false, cx);
                let mut clipboard = vec![
                    Row::new("Programs can read the clipboard")
                        .about("Through OSC 52. Copying to the clipboard is always allowed.")
                        .switch(read, move |v, w, cx| toggle_read(v, w, cx)),
                ];
                if cfg!(windows) {
                    let (on, toggle) = self.flag(&["terminal", "ctrl_v_paste"], true, cx);
                    clipboard.push(Row::new("Ctrl+V pastes").switch(on, move |v, w, cx| toggle(v, w, cx)));
                }
                rows.extend(grouped("Clipboard", clipboard));
                rows
            },
            Section::Editor => {
                let font = self.text(&["editor", "font_family"], cx).unwrap_or_else(|| "The terminal's".into());
                grouped(
                    "Font",
                    vec![
                        Row::new("Font").about("Set as editor.font_family in the settings file.").value(font),
                        Row { control: self.number(&["editor", "font_size"], 13., 1., (6., 40.), cx), ..Row::new("Font size") },
                    ],
                )
            },
            Section::Agents => {
                let (tool, toggle_tool) = self.flag(&["agents", "show_tool"], true, cx);
                let (switch, toggle_switch) = self.flag(&["agents", "context_auto_switch"], true, cx);
                let (chat, toggle_chat) = self.flag(&["agents", "open_as_chat"], false, cx);
                let (cmd_enter, toggle_cmd_enter) = self.flag(&["agents", "send_with_cmd_enter"], false, cx);
                let (prs, toggle_prs) = self.flag(&["agents", "show_opened_prs"], true, cx);
                let (peeks, toggle_peeks) = self.flag(&["agents", "link_previews"], true, cx);
                let (marks, toggle_marks) = self.flag(&["agents", "mark_new_messages"], true, cx);
                let mut rows = grouped(
                    "New agents",
                    vec![
                        self.default_agent_row(cx),
                        Row::new("Open as chat")
                            .about("A new agent tab opens as Tern's chat instead of a terminal, for agents that have one.")
                            .switch(chat, move |v, w, cx| toggle_chat(v, w, cx)),
                        Row::new("Send with \u{2318}Enter")
                            .about("In a chat, \u{2318}Enter sends the message and Enter starts a new line.")
                            .switch(cmd_enter, move |v, w, cx| toggle_cmd_enter(v, w, cx)),
                    ],
                );
                rows.extend(grouped(
                    "Chat",
                    vec![
                        Row::new("Opened pull requests")
                            .about("List pull requests opened each turn with titles and line counts.")
                            .switch(prs, move |v, w, cx| toggle_prs(v, w, cx)),
                        Row::new("Link previews")
                            .about("Hover to preview a link. The site can see Tern's request.")
                            .switch(peeks, move |v, w, cx| toggle_peeks(v, w, cx)),
                        Row::new("Mark new messages")
                            .about("Mark where new messages start when you return to a chat.")
                            .switch(marks, move |v, w, cx| toggle_marks(v, w, cx)),
                    ],
                ));
                let (here, missing) = self.agent_rows(cx);
                rows.extend(grouped(INSTALLED, here));
                rows.extend(grouped(AVAILABLE, missing));
                rows.extend(grouped(
                    "Sidebar",
                    vec![
                        Row {
                            control: self.number(&["agents", "reply_lines"], 1., 1., (0., settings::MAX_REPLY_LINES as f64), cx),
                            ..Row::new("Reply lines").about("Lines of an agent's latest reply under its name; 0 hides it.")
                        },
                        Row::new("Show tool call")
                            .about("The tool call an agent made after that reply, under it.")
                            .switch(tool, move |v, w, cx| toggle_tool(v, w, cx)),
                        Row {
                            control: self.number(&["agents", "auto_settle_days"], 7., 1., (0., 90.), cx),
                            ..Row::new("Auto-settle after").about("Days idle before a thread settles by itself; 0 never. Pinned ones stay.")
                        },
                    ],
                ));
                rows.extend(grouped(
                    "Context",
                    vec![
                        Row {
                            field: self.limit_field.clone(),
                            problem: self.limit_problem.clone(),
                            ..Row::new("Context limit")
                                .about("Percent of the context window where an agent tab stops (5 to 100); empty for off.")
                        },
                        Row::new("Auto switch")
                            .about("At the limit, the agent writes a handoff and goes on in a fresh conversation.")
                            .switch(switch, move |v, w, cx| toggle_switch(v, w, cx)),
                    ],
                ));
                rows
            },
            Section::Connections => grouped("Remote access", self.remote_rows()),
            Section::Workspaces => match self.project.clone() {
                Some((_, Some(info))) => self.project_rows(info, cx),
                _ => Vec::new(),
            },
            Section::Cleanup => self.cleanup_rows(cx),
            Section::Scripts => Vec::new(),
            #[cfg(target_os = "macos")]
            Section::Permissions => grouped("macOS", self.permission_rows()),
            #[cfg(not(target_os = "macos"))]
            Section::Permissions => Vec::new(),
        }
    }

    #[cfg(target_os = "macos")]
    fn look_at_permissions(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let granted = cx.background_spawn(async move { look_up_permissions() }).await;
            let _ = this.update(cx, |v, cx| v.set_granted(granted, cx));
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    fn set_granted(&mut self, granted: Granted, cx: &mut Context<Self>) {
        if self.granted != Some(granted) {
            self.granted = Some(granted);
            cx.notify();
        }
    }

    #[cfg(target_os = "macos")]
    fn permission_rows(&self) -> Vec<Row> {
        use permissions::Notifications as N;
        let Some(g) = self.granted else {
            return vec![Row::new("Notifications").about("Looking…")];
        };
        let mut notifications = Row::new("Notifications").value(match g.notifications {
            N::Allowed => "Allowed",
            N::Hidden => "No banners",
            N::Denied => "Off",
            N::NotAsked => "Not asked",
            N::Unavailable => "Unavailable",
        });
        notifications.problem = match g.notifications {
            N::Denied => Some("macOS doesn't show Tern's notifications: turn on Allow Notifications for Tern in System Settings.".into()),
            N::Hidden => Some("Set to show no banners: pick Banners or Alerts for Tern in System Settings.".into()),
            N::Unavailable => Some("Only when Tern runs as an app, not from cargo run.".into()),
            N::Allowed | N::NotAsked => None,
        };
        notifications = match g.notifications {
            // macOS's prompt; the answer shows at the next look.
            N::NotAsked => notifications.action("Allow…", |_, _, _| permissions::ask_notifications()),
            N::Allowed => notifications.action("Send Test", |_, _, cx| {
                cx.show_system_notification(SystemNotification {
                    tag: "tern-test".into(),
                    title: "Tern notifications are on".into(),
                    body: "Tern tells you here when an agent finishes or needs your input.".into(),
                    actions: vec![],
                })
            }),
            N::Denied | N::Hidden => notifications.action("Open System Settings", |_, _, _| permissions::open_notification_settings()),
            N::Unavailable => notifications,
        };
        vec![notifications]
    }

    fn remote_rows(&self) -> Vec<Row> {
        let r = &self.remote;
        let description = match &r.serving {
            _ if !r.checked => "Looking…".to_owned(),
            None => String::new(),
            Some(s) if s.local_only => "No Tailscale address: only this machine can reach it".to_owned(),
            Some(_) => "Reachable over Tailscale".to_owned(),
        };
        let mut access = Row::new("Network access")
            .about(description)
            .switch(r.serving.is_some(), |v, _, cx| if v.remote.serving.is_some() { v.stop_remote(cx) } else { v.start_remote(cx) })
            .busy(r.busy || !r.checked);
        access.problem = r.error.clone();
        vec![access]
    }

    /// (Re)start the server; then wait for it to listen.
    fn start_remote(&mut self, cx: &mut Context<Self>) {
        let was_running = self.remote.serving.is_some();
        self.remote.busy = true;
        self.remote.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if was_running {
                        tern_web::stop().map_err(|e| format!("can't stop the server: {e}"))?;
                    }
                    tern_web::start().map_err(|e| format!("can't start the server: {e}"))
                })
                .await;
            let result = match result {
                Ok(()) => wait_for(cx, START_TIMEOUT, true).await.ok_or_else(|| {
                    let why = tern_web::last_log_line().unwrap_or_default();
                    format!("The server didn't start. {why}").trim().to_owned()
                }),
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |v, cx| {
                v.remote.busy = false;
                v.remote.checked = true;
                match result {
                    Ok(s) => v.remote.serving = Some(s),
                    Err(e) => {
                        v.remote.serving = None;
                        v.remote.error = Some(e);
                    },
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn stop_remote(&mut self, cx: &mut Context<Self>) {
        self.remote.busy = true;
        self.remote.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { tern_web::stop() }).await;
            let still = match result {
                Ok(()) => wait_for(cx, Duration::from_secs(3), false).await,
                Err(_) => tern_web::serving(),
            };
            let _ = this.update(cx, |v, cx| {
                v.remote.busy = false;
                v.remote.error = match (&result, &still) {
                    (Err(e), _) => Some(format!("can't stop the server: {e}")),
                    (Ok(()), Some(_)) => Some("The server is still running.".into()),
                    _ => None,
                };
                v.remote.serving = still;
                cx.notify();
            });
        })
        .detach();
    }

    /// The pairing link shown, on the server's address (`0`) or its
    /// MagicDNS name (`1`).
    fn pairing_link(&self, which: usize) -> Option<String> {
        let base = self.remote.serving.as_ref()?.links.get(which)?;
        Some(self.remote.pairing.as_ref()?.link(base))
    }

    /// Make a pairing link (in place of one not used yet).
    fn create_pairing(&mut self, cx: &mut Context<Self>) {
        self.change_access(|| access::pair().map(Some), cx);
    }

    /// Change who has access with `f` (in the background), then look again.
    /// `f` may make a pairing link to show.
    fn change_access(&mut self, f: impl FnOnce() -> std::io::Result<Option<NewPairing>> + Send + 'static, cx: &mut Context<Self>) {
        self.remote.busy = true;
        self.remote.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (result, now) = cx.background_spawn(async move { (f(), access::load()) }).await;
            let _ = this.update(cx, |v, cx| {
                v.remote.busy = false;
                match result {
                    Ok(Some(p)) => v.remote.pairing = Some(p),
                    Ok(None) => {},
                    Err(e) => v.remote.error = Some(format!("can't change who has access: {e}")),
                }
                v.set_access(now);
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_link(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.pairing_link(0) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(link));
        self.remote.copied = Some(Instant::now());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// The pairing link and the paired devices (`settings.remote`).
    fn render_remote(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = &self.remote;
        if !r.checked {
            return None;
        }
        let now = access::now();
        let link = self.pairing_link(0);
        let copied = r.copied.is_some_and(|t| t.elapsed() < COPIED);
        let mut devices = r.access.devices.clone();
        devices.sort_by_key(|d| std::cmp::Reverse(d.last_seen));
        let connected = |id: &str| r.serving.as_ref().is_some_and(|s| s.connected.iter().any(|c| c == id));
        let rows: Vec<template::Scope> = devices
            .iter()
            .map(|d| {
                let on = connected(&d.id);
                let used = if on { "Connected".to_owned() } else { format!("Last used {}", ago(now, d.last_seen)) };
                let role = if d.role.may_type() { "Can type" } else { "View only" };
                template::Scope::new(format!("device-{}", d.id))
                    .var("name", d.name.clone())
                    .var("detail", format!("{role} · {} · {used} · Paired {}", d.ip, ago(now, d.paired)))
                    .var("may_type", d.role.may_type())
                    .var("connected", on)
                    .var("busy", r.busy)
            })
            .collect();
        let summary = match devices.len() {
            0 => "No device is paired.".to_owned(),
            1 => "1 device can use your terminals.".to_owned(),
            n => format!("{n} devices can use your terminals."),
        };
        let left = r.pairing.as_ref().map_or(0, |p| p.expires.saturating_sub(now));
        let scope = template::Scope::new("remote")
            .var("serving", r.serving.is_some())
            .var("pairing", link.is_some())
            .var("link", link.clone().unwrap_or_default())
            .var("dns_link", self.pairing_link(1).unwrap_or_default())
            .var("expires", format!("Expires in {}:{:02}", left / 60, left % 60))
            .var("copy_label", if copied { "Copied" } else { "Copy Link" })
            .var("copy_icon", if copied { "check" } else { "copy" })
            .var("busy", r.busy)
            .var("devices_summary", summary)
            .var("has_devices", !devices.is_empty())
            .list("devices", rows)
            .slot_opt("qr", link.map(|l| qr_code(&l, cx)));
        let me = cx.entity().downgrade();
        let ids: Vec<String> = devices.iter().map(|d| d.id.clone()).collect();
        let roles: Vec<access::Role> = devices.iter().map(|d| d.role).collect();
        let pairing_id = r.pairing.as_ref().map(|p| p.id.clone());
        Some(template::render(
            "settings.remote",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("copy", Framed::Button(b)) => b.on_click(on_event(&me, |v, _: &ClickEvent, _, cx| v.copy_link(cx))).into_any_element(),
                ("create_link", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |v, _: &ClickEvent, _, cx| v.create_pairing(cx))).into_any_element()
                },
                ("revoke_link", Framed::Button(b)) => {
                    let Some(id) = pairing_id.clone() else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| {
                        let id = id.clone();
                        v.remote.pairing = None;
                        v.change_access(move || access::revoke_pairing(&id).map(|()| None), cx);
                    }))
                    .into_any_element()
                },
                ("revoke", Framed::Button(b)) => {
                    let Some(id) = ix.and_then(|i| ids.get(i)).cloned() else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| {
                        let id = id.clone();
                        v.change_access(move || access::revoke(&id).map(|()| None), cx);
                    }))
                    .into_any_element()
                },
                ("role", Framed::Button(b)) => {
                    let Some((id, role)) = ix.and_then(|i| Some((ids.get(i)?.clone(), *roles.get(i)?))) else {
                        return b.into_any_element();
                    };
                    let to = if role.may_type() { access::Role::View } else { access::Role::Drive };
                    b.on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| {
                        let id = id.clone();
                        v.change_access(move || access::set_role(&id, to).map(|()| None), cx);
                    }))
                    .into_any_element()
                },
                ("revoke_all", Framed::Button(b)) => b
                    .on_click(on_event(&me, |v, _: &ClickEvent, _, cx| {
                        v.remote.pairing = None;
                        v.change_access(|| access::revoke_all().map(|()| None), cx);
                    }))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        ))
    }
}

/// How long before `now` the time `then` was, said shortly ("5 min ago").
fn ago(now: u64, then: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        86400..172800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86400),
    }
}

fn generation(cx: &App) -> u64 {
    cx.try_global::<template::Templates>().map_or(0, |t| t.generation())
}

/// Look at the server until it runs (`running`) or doesn't, for up to
/// `timeout`; what it serves at the end.
async fn wait_for(cx: &mut AsyncApp, timeout: Duration, running: bool) -> Option<tern_web::Serving> {
    let deadline = Instant::now() + timeout;
    loop {
        let s = cx.background_spawn(async move { tern_web::serving() }).await;
        if s.is_some() == running || Instant::now() >= deadline {
            return s;
        }
        cx.background_executor().timer(Duration::from_millis(200)).await;
    }
}

/// `url` as a QR code (`settings.qr`): dark squares on a light card, in
/// every theme, for a camera to read.
fn qr_code(url: &str, cx: &App) -> AnyElement {
    let look = style::el("settings.qr", cx);
    let side = look.px("size");
    let dark = look.color("color");
    let Some((width, modules)) = tern_web::qr(url) else { return div().into_any_element() };
    look.apply(div().flex_none())
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let cell = bounds.size.width / width as f32;
                    for (i, _) in modules.iter().enumerate().filter(|(_, d)| **d) {
                        let (x, y) = ((i % width) as f32, (i / width) as f32);
                        let origin = point(bounds.origin.x + cell * x, bounds.origin.y + cell * y);
                        // A hair over, so neighbors leave no seams.
                        window.paint_quad(fill(Bounds::new(origin, size(cell + px(0.5), cell + px(0.5))), dark));
                    }
                },
            )
            .size(side),
        )
        .into_any_element()
}

/// What the page of a project shows, looked up off the UI thread.
#[derive(Clone)]
struct ProjectInfo {
    root: PathBuf,
    name: String,
    /// A repository's main checkout; `several`: a folder of several.
    git: bool,
    several: bool,
    open: bool,
    /// Its worktrees' folders.
    worktrees: Vec<PathBuf>,
    /// Local branches, then remote ones.
    branches: Vec<String>,
    /// The patterns of its `.worktreeinclude`.
    include: Vec<String>,
    scripts: Result<Option<crate::worktrees::Scripts>, String>,
    approved: bool,
}

impl ProjectInfo {
    /// Under its name: what it is, its worktrees, whether it is open.
    fn summary(&self) -> String {
        let kind = if self.git {
            "Git repository"
        } else if self.several {
            "Folder of several repositories"
        } else {
            "Folder, not git"
        };
        let worktrees = match self.worktrees.len() {
            0 => "no worktrees".to_owned(),
            1 => "1 worktree".to_owned(),
            n => format!("{n} worktrees"),
        };
        let open = if self.open { " · open in Tern" } else { "" };
        format!("{kind} · {worktrees}{open}")
    }

    fn look_up(root: PathBuf, open: &[PathBuf]) -> ProjectInfo {
        use tern_fs::{root_worktree, worktree};
        let git = worktree::git_dirs(&root).is_some();
        let several = !git && root_worktree::is_root(&root);
        let worktrees = if git {
            worktree::list(&root).unwrap_or_default().into_iter().filter(|w| !w.main && !w.prunable).map(|w| w.path).collect()
        } else if several {
            root_worktree::list(&root).into_iter().map(|rw| rw.path).collect()
        } else {
            vec![]
        };
        let include = std::fs::read_to_string(root.join(".worktreeinclude"))
            .map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect())
            .unwrap_or_default();
        let scripts = if git { crate::worktrees::scripts_of(&root) } else { Ok(None) };
        let approved = matches!(&scripts, Ok(Some(s)) if crate::worktrees::approved(s));
        ProjectInfo {
            name: root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned()),
            git,
            several,
            open: open.contains(&root),
            worktrees,
            branches: if git { tern_fs::git_log::branches(&root) } else { vec![] },
            include,
            scripts,
            approved,
            root,
        }
    }
}

/// The days the inactive rule can wait, in its menu.
const INACTIVE_DAYS: [u32; 7] = [7, 14, 30, 60, 90, 180, 365];

fn days_label(d: u32) -> String {
    if d == 1 { "1 day".into() } else { format!("{d} days") }
}

/// The days menu: `days` among the choices (added when it is another).
fn days_menu(days: u32, pick: impl Fn(u32, &mut App) + 'static) -> Control {
    let mut all: Vec<u32> = INACTIVE_DAYS.to_vec();
    if !all.contains(&days) {
        all.push(days);
        all.sort_unstable();
    }
    let chosen = all.iter().position(|&d| d == days);
    let labels = all.iter().map(|&d| days_label(d)).collect();
    Control::Menu { labels, chosen, pick: Rc::new(move |k, cx| pick(all[k], cx)) }
}

/// What a rule would take now, after its description (Orca's preview well).
fn preview_line(on: bool, found: Option<(usize, u64)>, counting: bool) -> String {
    match found {
        _ if counting => " Counting what matches…".into(),
        None => String::new(),
        Some((0, _)) => " No worktree matches now.".into(),
        Some((n, bytes)) => {
            let what = if n == 1 { "1 worktree".to_owned() } else { format!("{n} worktrees") };
            let size = crate::workspaces_page::show_size((bytes, false));
            if on { format!(" Matches now: {what}, {size}.") } else { format!(" Would match now: {what}, {size}.") }
        },
    }
}

/// A file of the project's to edit: made (with `starter`) when missing,
/// then opened in the app that edits it.
fn edit_file(path: PathBuf, starter: &'static str, cx: &mut App) {
    if !path.exists() {
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, starter));
        if let Err(e) = made {
            log::error!("can't make {}: {e}", path.display());
            return;
        }
    }
    cx.open_with_system(&path);
}

impl SettingsView {
    /// Settings ▸ Cleanup: the global rules, what is always kept, what the
    /// last run did (Orca's Workspace Cleanup pane, T3 Code's Cleanup).
    fn cleanup_rows(&mut self, cx: &mut Context<Self>) -> Vec<Row> {
        use crate::worktree_cleanup as wc;
        wc::preview(cx);
        let rules = wc::global_rules(cx);
        let state = cx.global::<wc::State>();
        let (running, last, next) = (state.running, state.last.clone(), state.next);
        let preview = state.preview.filter(|p| p.rules.inactive_days == rules.inactive_days);
        let counting = state.previewing && preview.is_none();
        let (merged_on, merged_toggle) = self.flag(&["worktrees", "cleanup", "merged"], false, cx);
        let (inactive_on, inactive_toggle) = self.flag(&["worktrees", "cleanup", "inactive"], false, cx);
        let mut rows = vec![];
        let mut merged = Row::new("Delete merged worktrees").about(format!(
            "Its branch is merged into its repository's and nothing is uncommitted. The merged branch is deleted too.{}",
            preview_line(merged_on, preview.map(|p| p.merged), counting)
        ));
        merged.badge = Some("Recommended");
        merged.control = Control::Switch { on: merged_on, busy: false, toggle: merged_toggle };
        rows.push(merged);
        let mut inactive = Row::new("Delete inactive worktrees").about(format!(
            "Not used for {} and nothing uncommitted. A branch that isn't merged is kept.{}",
            days_label(rules.inactive_days),
            preview_line(inactive_on, preview.map(|p| p.inactive), counting)
        ));
        inactive.control = Control::Switch { on: inactive_on, busy: false, toggle: inactive_toggle };
        rows.push(inactive);
        if inactive_on {
            let mut days = Row::new("Inactive for").about("How long a worktree goes unused, as git last saw it worked in.");
            days.control = days_menu(rules.inactive_days, |d, cx| {
                settings::set_value(
                    &["worktrees", "cleanup", "inactive_days"],
                    (d != crate::projects::INACTIVE_DAYS).then_some(d.into()),
                    cx,
                )
            });
            rows.push(days);
        }
        let mut said = match &last {
            _ if running => "Running the rules…".to_owned(),
            None => "Cleanup hasn't run yet.".to_owned(),
            Some(r) => {
                let failed = r.items.len() - r.removed();
                let mut line = match r.removed() {
                    0 => format!("Last run {} deleted nothing.", wc::when(r.at)),
                    n => format!(
                        "Last run {} deleted {} and freed {}.",
                        wc::when(r.at),
                        if n == 1 { "1 worktree".to_owned() } else { format!("{n} worktrees") },
                        crate::workspaces_page::show_size((r.freed(), false))
                    ),
                };
                if failed > 0 {
                    line.push_str(&format!(" {failed} couldn't be deleted."));
                }
                line
            },
        };
        if rules.any()
            && !running
            && let Some(next) = next
        {
            said.push_str(&format!(" Next run {}.", wc::when(next)));
        }
        rows.push(
            Row::new("Run the rules now").about(said).action("Run Now", |_, _, cx| crate::worktree_cleanup::run(true, cx)).busy(running),
        );
        let mut rows = grouped("Automatic cleanup", rows);
        rows.extend(grouped(
            "Always kept",
            vec![
                Row::new("Protected worktrees").about(
                    "Open in Tern or with something running, with uncommitted changes, with commits only it has that aren't merged, or locked by git. Nothing is ever forced.",
                ),
                Row::new("Projects of their own").about(
                    "A project can follow these rules, pause them or have rules of its own: Workspaces ▸ its Project Settings.",
                ),
            ],
        ));
        if let Some(r) = last.filter(|r| !r.items.is_empty()) {
            let items = r
                .items
                .iter()
                .map(|i| {
                    let mut row = Row::new(i.name.clone()).about(format!("{} · {}", i.reason, i.project));
                    row.problem = i.error.clone();
                    if i.error.is_none() {
                        row = row.value(crate::workspaces_page::show_size((i.bytes, false)));
                    }
                    row
                })
                .collect();
            rows.extend(grouped("Last run", items));
        }
        rows
    }

    /// A project's page (T3 Code's Project settings, Orca's repository
    /// pane): where it is, where its new worktrees start and what they
    /// get, its worktree scripts, its cleanup, and taking it off the list.
    fn project_rows(&mut self, info: ProjectInfo, cx: &mut Context<Self>) -> Vec<Row> {
        use crate::projects::{self, Mode};
        let me = cx.entity().downgrade();
        let root = info.root.clone();
        let saved = projects::get(&root);
        let mut rows = vec![];

        let reveal = root.clone();
        rows.push(
            Row::new("Folder")
                .about(crate::dirs::tilde(&root))
                .action(if cfg!(target_os = "macos") { "Reveal" } else { "Show" }, move |_, _, cx| cx.reveal_path(&reveal)),
        );
        if !info.open {
            let at = root.clone();
            rows.push(
                Row::new("In Tern").about("Not open now.").action("Open", move |_, _, cx| crate::main_window::open_folder(at.clone(), cx)),
            );
        }
        let mut rows = grouped("Project", rows);

        if info.git {
            let mut base = Row::new("Base branch").about("What a new worktree's branch starts from when none is picked.");
            let mut labels = vec!["Checked-out branch".to_owned()];
            labels.extend(info.branches.iter().cloned());
            let chosen = match &saved.worktree_base {
                None => Some(0),
                Some(b) => info.branches.iter().position(|x| x == b).map(|k| k + 1),
            };
            if chosen.is_none()
                && let Some(b) = &saved.worktree_base
            {
                base.problem = Some(format!("{b} is gone: new worktrees start from the checked-out branch."));
            }
            let (branches, at, m) = (info.branches.clone(), root.clone(), me.clone());
            base.control = Control::Menu {
                labels,
                chosen,
                pick: Rc::new(move |k, cx| {
                    let to = k.checked_sub(1).and_then(|k| branches.get(k).cloned());
                    if let Err(e) = projects::update(&at, |p| p.worktree_base = to) {
                        log::error!("can't keep the base branch: {e}");
                    }
                    let _ = m.update(cx, |_, cx| cx.notify());
                }),
            };
            let place = Row::new("Where they go").about(".worktrees/NAME in the repository, which git ignores, on a branch tern/NAME.");
            let include = if info.include.is_empty() {
                "None. List files such as .env in .worktreeinclude, as in .gitignore, to copy them into each new worktree.".to_owned()
            } else {
                let more = info.include.len().saturating_sub(5);
                let mut l = info.include.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                if more > 0 {
                    l.push_str(&format!(" and {more} more"));
                }
                format!("Copied from .worktreeinclude: {l}.")
            };
            let file = root.join(".worktreeinclude");
            let copied = Row::new("Files copied in").about(include).action("Edit", move |_, _, cx| {
                edit_file(file.clone(), "# Files to copy into each new worktree, as in .gitignore\n.env\n", cx)
            });
            rows.extend(grouped("New worktrees", vec![base, place, copied]));

            // The scripts of .tern/worktree.json (Orca's worktree hooks).
            let (setup, archive, problem) = match &info.scripts {
                Ok(Some(s)) => (s.setup.clone(), s.archive.clone(), None),
                Ok(None) => (None, None, None),
                Err(e) => (None, None, Some(e.clone())),
            };
            let status: Option<&'static str> = match &info.scripts {
                Ok(Some(_)) if info.approved => Some("Approved"),
                Ok(Some(_)) => Some("Needs approval"),
                _ => None,
            };
            let script = |title: &str, command: Option<String>, what: &str| {
                let mut r = Row::new(title).about(match &command {
                    Some(c) => c.clone(),
                    None => format!("None: {what}."),
                });
                if command.is_some() {
                    r.badge = status;
                }
                r
            };
            let mut s = vec![
                script("Setup script", setup, "runs in a new worktree to ready it (install, build)"),
                script("Archive script", archive, "runs in a worktree before it is deleted; failing keeps it"),
            ];
            let file = root.join(crate::worktrees::SETUP_FILE);
            let mut edit = Row::new("Scripts file").about(format!(
                "{}, shared with everyone working in the repository. Its scripts run only once you approve the file as it is.",
                crate::worktrees::SETUP_FILE
            ));
            edit.problem = problem;
            edit = match &info.scripts {
                Ok(Some(found)) if !info.approved => {
                    let found = found.clone();
                    edit.action("Approve", move |v, _, cx| {
                        if let Err(e) = crate::worktrees::approve(&found) {
                            log::error!("can't approve the worktree scripts: {e}");
                        }
                        v.load_project(cx);
                    })
                },
                _ => edit.action("Edit", move |_, _, cx| edit_file(file.clone(), "{\n  \"setup\": \"\",\n  \"archive\": \"\"\n}\n", cx)),
            };
            s.push(edit);
            rows.extend(grouped("Worktree scripts", s));
        }

        if info.git || info.several {
            let global = crate::worktree_cleanup::global_rules(cx);
            let mut mode = Row::new("Automatic cleanup").about(match saved.cleanup {
                Mode::Global => format!("Following the global rules (Settings ▸ Cleanup): {}.", global.summary()),
                Mode::Off => format!("Paused for {}: its worktrees stay until deleted by hand.", info.name),
                Mode::Custom => format!("Rules for {} only.", info.name),
            });
            let (at, m) = (root.clone(), me.clone());
            mode = mode.choice(
                vec!["Use global", "Off", "Custom"],
                match saved.cleanup {
                    Mode::Global => 0,
                    Mode::Off => 1,
                    Mode::Custom => 2,
                },
                move |k, cx| {
                    let to = [Mode::Global, Mode::Off, Mode::Custom][k];
                    // Custom starts from the global rules, as Orca's.
                    let made = projects::update(&at, |p| {
                        if to == Mode::Custom && p.cleanup != Mode::Custom {
                            p.rules = global;
                        }
                        p.cleanup = to;
                    });
                    if let Err(e) = made {
                        log::error!("can't keep the project's cleanup: {e}");
                    }
                    let _ = m.update(cx, |_, cx| cx.notify());
                },
            );
            let mut c = vec![mode];
            if saved.cleanup == Mode::Custom {
                let r = saved.rules;
                let toggle = |f: fn(&mut projects::Rules)| -> Handler {
                    let at = root.clone();
                    Rc::new(move |_, _, cx| {
                        if let Err(e) = projects::update(&at, |p| f(&mut p.rules)) {
                            log::error!("can't keep the project's cleanup: {e}");
                        }
                        cx.notify();
                    })
                };
                let mut merged = Row::new("Delete merged worktrees").about("Its branch is merged and nothing is uncommitted.");
                merged.control = Control::Switch { on: r.merged, busy: false, toggle: toggle(|r| r.merged = !r.merged) };
                let mut inactive = Row::new("Delete inactive worktrees").about(format!("Not used for {}.", days_label(r.inactive_days)));
                inactive.control = Control::Switch { on: r.inactive, busy: false, toggle: toggle(|r| r.inactive = !r.inactive) };
                c.push(merged);
                c.push(inactive);
                if r.inactive {
                    let (at, m) = (root.clone(), me.clone());
                    let mut days = Row::new("Inactive for");
                    days.control = days_menu(r.inactive_days, move |d, cx| {
                        if let Err(e) = projects::update(&at, |p| p.rules.inactive_days = d) {
                            log::error!("can't keep the project's cleanup: {e}");
                        }
                        let _ = m.update(cx, |_, cx| cx.notify());
                    });
                    c.push(days);
                }
            }
            rows.extend(grouped("Cleanup", c));
        }

        let gone = info.clone();
        let remove = Row::new("Remove from Tern")
            .about("Closes it and its worktrees in Tern and takes them off the list. Files stay on disk, so you can open it again later.")
            .action("Remove…", move |v, window, cx| v.remove_project(gone.clone(), window, cx));
        rows.extend(grouped("Danger zone", vec![remove]));
        rows
    }

    /// Ask, then close the project and its worktrees and take them off the
    /// list (Orca's "Remove project"), and show the list again.
    fn remove_project(&mut self, info: ProjectInfo, window: &mut Window, cx: &mut Context<Self>) {
        let mut detail = vec![format!("Path: {}", crate::dirs::tilde(&info.root))];
        if !info.worktrees.is_empty() {
            detail.push(format!(
                "{} taken off the list too; their folders stay.",
                if info.worktrees.len() == 1 {
                    "Its worktree is".to_owned()
                } else {
                    format!("Its {} worktrees are", info.worktrees.len())
                }
            ));
        }
        detail.push("What runs in them ends. Files stay on disk.".into());
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove {} from Tern?", info.name),
            Some(&detail.join("\n")),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            cx.update(|cx| {
                for p in info.worktrees.iter().chain([&info.root]) {
                    if let Err(e) = crate::main_window::close_folder(p, true, cx) {
                        log::warn!("can't close {}: {e}", p.display());
                    }
                    crate::window_state::forget_recent(p);
                }
            });
            let _ = this.update(cx, |v, cx| v.select(Section::Workspaces, cx));
        })
        .detach();
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::style::sync_backdrop(&mut self.backdrop, window, cx);
        if self.section == Section::Agents {
            self.make_arg_fields(window, cx);
        }
        let rows = self.rows(cx);
        let extra = match self.section {
            Section::Connections => self.render_remote(cx),
            Section::Workspaces if self.project.is_some() => None,
            Section::Workspaces => {
                if self.workspaces.is_none() {
                    let page = cx.new(|cx| crate::workspaces_page::WorkspacesPage::new(window, cx));
                    self._workspaces_sub =
                        Some(cx.subscribe(&page, |v, _, ev: &crate::workspaces_page::OpenProject, cx| v.show_project(ev.0.clone(), cx)));
                    self.workspaces = Some(page);
                }
                self.workspaces.clone().map(|p| p.into_any_element())
            },
            Section::Scripts => {
                let page = self.scripts.get_or_insert_with(|| cx.new(|cx| crate::scripts::ScriptsPage::new(window, cx)));
                Some(page.clone().into_any_element())
            },
            _ => None,
        };
        let sections = self::sections();
        let &(_, title, _) = *sections.iter().find(|s| s.0 == self.section).expect("every section is listed");
        let mut last_group = "";
        let sections = sections
            .iter()
            .enumerate()
            .map(|(k, &&(s, label, icon))| {
                let group = nav_group(s);
                let starts = group != last_group;
                last_group = group;
                // As T3 Code's, Preferences and More show no heading: space alone sets them apart.
                let caption = if starts && nav_heading_shown(group) { group } else { "" };
                template::Scope::new(format!("section-{label}"))
                    .var("label", label)
                    .var("icon", icon)
                    .var("active", s == self.section)
                    .var("caption", caption)
                    .var("spaced", starts && k > 0 && caption.is_empty())
            })
            .collect();
        // The rows, in a titled card each run of one group (T3 Code's
        // sections); numbered across them, as the handlers find them.
        let mut groups: Vec<template::Scope> = vec![];
        let mut i = 0;
        while i < rows.len() {
            let group = rows[i].group;
            let end = (i..rows.len()).find(|&j| rows[j].group != group).unwrap_or(rows.len());
            let items = (i..end).map(|k| rows[k].scope(k, k == i, cx.theme())).collect();
            // Orca's headings of the agent cards: a count, and Refresh by the installed ones.
            let count = match group {
                INSTALLED => format!("{} detected", end - i),
                AVAILABLE => format!("{} agents", end - i),
                _ => String::new(),
            };
            groups.push(
                template::Scope::new(format!("group-{i}"))
                    .var("title", group)
                    .var("count", count)
                    .var("quiet", group == AVAILABLE)
                    .var("refresh", group == INSTALLED)
                    .var("looking", self.looking_for_agents)
                    .numbered("rows", items),
            );
            i = end;
        }
        // A project's page: back to the list, its name and folder over it.
        let (back, page_title, page_detail) = match (&self.project, self.section) {
            (Some((root, info)), Section::Workspaces) => (
                "Workspaces",
                root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned()),
                match info {
                    Some(i) => i.summary(),
                    None => "Looking at it…".to_owned(),
                },
            ),
            _ => ("", String::new(), String::new()),
        };
        let scope = template::Scope::new("settings")
            .var("mono", crate::platform::terminal_font(cx).to_string())
            .var("title", title)
            .var("back", back)
            .var("page_title", page_title)
            .var("page_detail", page_detail)
            .list("sections", sections)
            .var("has_groups", !groups.is_empty())
            .list("groups", groups)
            .slot_opt("extra", extra);
        let me = cx.entity().downgrade();
        let handler =
            |ix: Option<usize>, pick: fn(&Control) -> Option<Handler>| ix.and_then(|i| rows.get(i)).and_then(|r| pick(&r.control));
        let body = template::render(
            "settings",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("section", Framed::Box(d)) => {
                    let Some(&(section, ..)) = ix.and_then(|i| self::sections().get(i).copied()) else { return d.into_any_element() };
                    d.id(("settings-section", ix.unwrap_or(0)))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| v.select(section, cx)))
                        .into_any_element()
                },
                ("page", Framed::Box(d)) => d.id("settings-page").overflow_y_scroll().into_any_element(),
                ("back", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |v, _: &ClickEvent, _, cx| v.select(Section::Workspaces, cx))).into_any_element()
                },
                ("refresh_agents", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |v, _: &ClickEvent, _, cx| v.look_for_agents(cx))).into_any_element()
                },
                ("agent_row", Framed::Box(d)) => {
                    let Some(id) = ix.and_then(|i| rows.get(i)).filter(|r| r.open.is_some()).and_then(|r| r.agent.clone()) else {
                        return d.into_any_element();
                    };
                    d.id(("settings-agent", ix.unwrap_or(0)))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |v, _: &ClickEvent, _, cx| {
                            if !v.expanded.remove(&id) {
                                v.expanded.insert(id.clone());
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                },
                ("menu", Framed::Button(b)) => {
                    let Some(Control::Menu { labels, chosen, pick }) = ix.and_then(|i| rows.get(i)).map(|r| &r.control) else {
                        return b.into_any_element();
                    };
                    let (labels, chosen, pick) = (labels.clone(), *chosen, pick.clone());
                    b.dropdown_menu(move |menu, window, cx| {
                        let entries = labels
                            .iter()
                            .enumerate()
                            .map(|(k, l)| template::Scope::default().var("label", l.clone()).var("on", Some(k) == chosen))
                            .collect();
                        let pick = pick.clone();
                        let items: template::MenuItems = Rc::new(move |name, entry| {
                            let (k, pick) = (entry.filter(|_| name == "pick")?, pick.clone());
                            Some(Rc::new(move |_, _, cx| pick(k, cx)))
                        });
                        template::menu(
                            "menu.settings_choice",
                            template::Scope::new("settings-choice").list("choices", entries),
                            menu,
                            items,
                            window,
                            cx,
                        )
                    })
                    .into_any_element()
                },
                ("close", Framed::Button(b)) => {
                    let modal = self.modal;
                    b.on_click(move |_, window, cx| {
                        if modal {
                            window.close_dialog(cx);
                        } else {
                            window.remove_window();
                        }
                    })
                    .into_any_element()
                },
                ("switch", Framed::Box(d)) => {
                    let pick = |c: &Control| match c {
                        Control::Switch { toggle, busy: false, .. } => Some(toggle.clone()),
                        _ => None,
                    };
                    match handler(ix, pick) {
                        Some(h) => d
                            .id(("settings-switch", ix.unwrap_or(0)))
                            .cursor_pointer()
                            .on_click(on_event(&me, move |v, _: &ClickEvent, w, cx| h(v, w, cx)))
                            .into_any_element(),
                        None => d.into_any_element(),
                    }
                },
                ("action", Framed::Button(b)) => {
                    let pick = |c: &Control| match c {
                        Control::Action { run, .. } => Some(run.clone()),
                        _ => None,
                    };
                    match handler(ix, pick) {
                        Some(h) => b.on_click(on_event(&me, move |v, _: &ClickEvent, w, cx| h(v, w, cx))).into_any_element(),
                        None => b.into_any_element(),
                    }
                },
                ("choice", Framed::Button(b)) => {
                    let Some(n) = ix else { return b.into_any_element() };
                    let (row, k) = (n / CHOICE_STRIDE, n % CHOICE_STRIDE);
                    let Some(Control::Choice { pick, chosen, .. }) = rows.get(row).map(|r| &r.control) else { return b.into_any_element() };
                    if k == *chosen {
                        return b.into_any_element();
                    }
                    let pick = pick.clone();
                    b.on_click(move |_, _, cx| pick(k, cx)).into_any_element()
                },
                (step @ ("inc" | "dec" | "reset"), Framed::Button(b)) => {
                    let Some(Control::Stepper(st)) = ix.and_then(|i| rows.get(i)).map(|r| &r.control) else { return b.into_any_element() };
                    let st = *st;
                    let to = match step {
                        "inc" => Some(st.stepped(1.)),
                        "dec" => Some(st.stepped(-1.)),
                        _ => None,
                    };
                    b.on_click(move |_, _, cx| {
                        // The default leaves the key out.
                        let value = to.filter(|v| *v != st.default).and_then(|v| match st.decimals {
                            0 => Some((v as i64).into()),
                            _ => serde_json::Number::from_f64(v).map(Into::into),
                        });
                        settings::set_value(st.path, value, cx);
                    })
                    .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        div().id("settings-window").size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::Stepper;

    #[test]
    fn steps_stay_on_the_grid_and_in_range() {
        let st = Stepper { path: &["x"], value: 1.25, default: 1.25, step: 0.05, min: 1., max: 2., decimals: 2 };
        assert_eq!(st.stepped(1.), 1.3);
        assert_eq!(st.stepped(-1.), 1.2);
        assert_eq!(Stepper { value: 2., ..st }.stepped(1.), 2.);
        assert_eq!(Stepper { value: 1.27, ..st }.stepped(1.), 1.3);
        let size = Stepper { path: &["x"], value: 13., default: 13., step: 1., min: 6., max: 40., decimals: 0 };
        assert_eq!(size.stepped(1.), 14.);
        assert_eq!(Stepper { value: 6., ..size }.stepped(-1.), 6.);
        assert_eq!(size.show(13.), "13");
        assert_eq!(st.show(1.3), "1.30");
    }
}
