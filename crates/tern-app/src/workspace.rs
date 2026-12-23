//! One workspace = one project folder: explorer / scratches | tabs (terminals,
//! files, diffs, scratches) | changes. A window shows one of its workspaces at a time (see
//! `main_window`), and a workspace can move between windows.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, WindowExt, h_resizable, resizable_panel, v_resizable};
use gpui_kit::*;
use tern_bridge::HookEvent;
use tern_fs::ChangeBatch;
use tern_fs::git_log::CommitFile;
use tern_mux::client::Connector;
use tern_term::{SpawnConfig, TermSize};

use crate::accounts;
use crate::arrange::{self, Arrangement, Kept};
use crate::changes_view::{ChangesEvent, ChangesView};
use crate::chat_view::{ChatEvent, ChatView, Draft, DraftAsk, Waiting};
use crate::details_card::{self, DetailsCard};
use crate::diff_pane::{DiffPane, InCommit};
use crate::dock::{ActiveDrag, Change, DraggedPart, DropHint, OnChange};
use crate::file_icons;
use crate::file_tree_view::{CollapseAll, FileTreeEvent, FileTreeView, NewFile, NewFolder, Refresh};
use crate::git_log_view::{GitLog, GitLogEvent};
use crate::git_row::{self, GitRow};
use crate::history_view::{HistoryEvent, HistoryView};
use crate::main_window::AgentsView;
use crate::new_chat::Launch;
use crate::new_tab::{NewTabButton, Open, Tool};
use crate::palette::{self, Palette, PaletteEvent};
use crate::panel_tab::PanelTab;
use crate::panes::{self, Edge, Layout, PaneId, Zone};
use crate::platform::bind;
use crate::scratch::{self, Scratch};
use crate::scratches_view::{ScratchesEvent, ScratchesView};
use crate::scripts::{self, Does, Script};
use crate::services_view::{ServiceRow, ServicesEvent, ServicesView};
use crate::settings;
use crate::shells_view::{ShellRow, ShellsEvent, ShellsView};
use crate::style;
use crate::system_view::SystemView;
use crate::template::{self, Framed, on_event};
use crate::terminal_view::{ActivityStatus, TerminalConfig, TerminalEvent, TerminalView};
use crate::theme_picker::OpenSettingsFile;
use crate::thread_order::now_rank;
use crate::usage_view::{ContextAsk, UsageEvent, UsageView};
use crate::viewer::{self, Viewer, ViewerEvent};
use crate::window_state::{self, SavedGroup, SavedPanels, SavedTab, SavedWorkspace, TabLayout};
use tern_agent::{AgentId, Capability};

/// What a name dialog does with the typed name (see `Workspace::ask_name`).
type ApplyName = Rc<dyn Fn(&mut Workspace, &str, &mut Window, &mut Context<Workspace>)>;

/// What an account dialog does with the picked account (see `Workspace::pick_account`).
type PickThen = Rc<dyn Fn(&mut Workspace, &str, &mut Window, &mut Context<Workspace>)>;

actions!(
    workspace,
    [
        NewDefaultTab,
        NewClaudeTab,
        NewClaudeChat,
        // Its name before other agents, kept for user templates.
        #[action(deprecated_aliases = ["workspace::SwitchClaudeView"])]
        SwitchAgentView,
        NewShellTab,
        NewScratch,
        OpenScratchesFolder,
        CloseTab,
        NextTab,
        PrevTab,
        ToggleExplorer,
        ToggleChanges,
        OpenGitLog,
        ToggleScratches,
        CommandPalette,
        GoToFile,
        SearchInFiles,
        ToggleShells,
        ToggleServices,
        ToggleHistory,
        ToggleSystem,
        ShowResources,
        ToggleUsage,
        ToggleWorkspaceStatus,
        ToggleAgents,
        ToggleRightPanel,
        ToggleDetails,
        ResetLayout,
        NewPanel,
        ToggleEditLayout,
        ClosePane,
        RefreshChanges,
        FocusTerminal,
        SplitRight,
        SplitDown,
        ToggleZoomPane,
        TileTabs,
        FocusPaneLeft,
        FocusPaneRight,
        FocusPaneUp,
        FocusPaneDown,
        Tab1,
        Tab2,
        Tab3,
        Tab4,
        Tab5,
        Tab6,
        Tab7,
        Tab8,
        Tab9
    ]
);

/// A new tab running agent `.0` (an id of `tern_agent`): with Tern wired in
/// when it can (`Capability::Launch`), else a shell that starts it.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct NewAgentTab(pub SharedString);

/// A chat with the agent of this id.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct NewAgentChat(pub SharedString);

/// Run the user's script of this name (see `crate::scripts`).
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct RunScript(pub SharedString);

/// The template the panes are drawn with: it holds the pane dock.
const PANES: &str = "panes";

/// While the window is in front, the details card asks its remote what is
/// new this often (T3 Code's automatic fetch)...
const REMOTE_EVERY: Duration = Duration::from_secs(30);
/// ...and the git status shown is read again this often, should the watcher
/// have missed a change (Orca's safety poll). A multiple of [`REMOTE_EVERY`].
const RECHECK_EVERY: Duration = Duration::from_secs(60);
/// Coming back to the window reads it again, but not sooner than this after
/// the last time (Orca's gap between two).
const RECHECK_GAP: Duration = Duration::from_secs(3);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        bind("cmd-t", NewDefaultTab, None),
        bind("cmd-shift-t", NewShellTab, None),
        bind("ctrl-cmd-n", NewScratch, None),
        bind("cmd-w", CloseTab, None),
        bind("cmd-shift-]", NextTab, None),
        bind("cmd-shift-[", PrevTab, None),
        bind("cmd-b", ToggleExplorer, None),
        bind("cmd-shift-g", ToggleChanges, None),
        bind("cmd-shift-s", ToggleScratches, None),
        bind("cmd-shift-p", CommandPalette, None),
        bind("cmd-p", GoToFile, None),
        bind("cmd-shift-f", SearchInFiles, None),
        bind("cmd-j", FocusTerminal, None),
        bind("cmd-alt-b", ToggleRightPanel, None),
        bind("cmd-shift-b", ToggleDetails, None),
        bind("cmd-\\", SplitRight, None),
        bind("cmd-shift-\\", SplitDown, None),
        bind("cmd-shift-enter", ToggleZoomPane, None),
        bind("ctrl-cmd-left", FocusPaneLeft, None),
        bind("ctrl-cmd-right", FocusPaneRight, None),
        bind("ctrl-cmd-up", FocusPaneUp, None),
        bind("ctrl-cmd-down", FocusPaneDown, None),
        bind("cmd-1", Tab1, None),
        bind("cmd-2", Tab2, None),
        bind("cmd-3", Tab3, None),
        bind("cmd-4", Tab4, None),
        bind("cmd-5", Tab5, None),
        bind("cmd-6", Tab6, None),
        bind("cmd-7", Tab7, None),
        bind("cmd-8", Tab8, None),
        bind("cmd-9", Tab9, None),
    ]);
    if cfg!(target_os = "macos") {
        // Shift-\ is | on US layouts; elsewhere Ctrl+Shift+\ already splits right.
        cx.bind_keys([bind("cmd-|", SplitDown, None)]);
    } else {
        cx.bind_keys([bind("ctrl-tab", NextTab, None), bind("ctrl-shift-tab", PrevTab, None)]);
    }
}

#[derive(Clone, PartialEq, Eq)]
enum TabKind {
    /// Runs an agent: with Tern wired in where Tern can
    /// (`Capability::Launch`, ...), else its command alone.
    Agent(AgentId),
    Shell,
}

impl TabKind {
    /// What a new tab opens, by `agents.default`: an id Tern doesn't know
    /// (its file was removed) is Claude's.
    fn default_of(id: Option<&str>, registry: &tern_agent::Registry) -> Self {
        match id {
            Some(crate::agents::DEFAULT_SHELL) => Self::Shell,
            Some(id) if registry.get(id).is_some() => Self::Agent(AgentId::new(id)),
            _ => Self::claude(),
        }
    }

    fn default_tab(cx: &App) -> Self {
        Self::default_of(cx.try_global::<crate::settings::AgentsConfig>().and_then(|c| c.default.as_deref()), &tern_agent::registry())
    }

    fn claude() -> Self {
        Self::Agent(AgentId::new(tern_agent::CLAUDE))
    }

    /// The agent it runs.
    fn agent(&self) -> Option<&AgentId> {
        match self {
            Self::Agent(a) => Some(a),
            Self::Shell => None,
        }
    }

    /// Tern has `cap` for the agent it runs.
    fn has(&self, cap: Capability) -> bool {
        self.agent().is_some_and(|a| tern_agent::registry().has(a.as_str(), cap))
    }

    /// It runs Claude Code: accounts, `claude attach` and its session files
    /// are Claude's own.
    fn is_claude(&self) -> bool {
        self.agent().is_some_and(|a| a.is(tern_agent::CLAUDE))
    }
}

/// Where a thread's messages are, for the agents panel's Search.
pub enum ThreadSource {
    /// A chat holds them.
    Chat(Entity<ChatView>),
    /// A terminal's agent saves them: in `known`, else in `session`'s file.
    Saved { agent: AgentId, known: Option<PathBuf>, config: Option<PathBuf>, root: PathBuf, session: Option<String> },
}

struct TermTab {
    view: Entity<TerminalView>,
    /// Title set with Rename…, shown instead of the terminal's own.
    rename: Option<SharedString>,
    kind: TabKind,
    /// Hook token for Claude tabs.
    token: Option<String>,
    /// The Claude conversation running here (from hooks), to resume it.
    session: Option<String>,
    /// The Claude account it runs as (see [`crate::accounts`]).
    account: String,
    /// Its program was started with `--resume`: if that fails at once
    /// (Claude saved no conversation), start a new one.
    resuming: bool,
    /// When the tab last showed a notification, to drop a second one for
    /// the same event (OSC 9 and the status change of one turn).
    notified: Option<Instant>,
    /// Rang the bell while not shown; cleared when shown.
    rang: bool,
    /// Shows no notifications (and tells its daemon session not to).
    muted: bool,
    /// The output file of an agent's shell it follows (see `open_shell`).
    follows: Option<PathBuf>,
    /// How full its Claude conversation's context window is, from its
    /// status line.
    context: Option<crate::agents::ContextUse>,
    /// How it keeps that window in bounds (set from its context ring).
    guard: crate::agents::ContextGuard,
    /// The handoff it can go on from.
    handoff: crate::agents::Handoff,
    /// What its Claude conversation is doing now (its latest sentence and
    /// tool call), read from its transcript on each hook.
    recent: tern_chat::Recent,
    /// That read, a moment after the last hook (a newer hook replaces it).
    recent_read: Option<Task<()>>,
    /// Where its conversation is saved, as its hooks tell.
    transcript: Option<PathBuf>,
    /// A task another agent gave it (`tern --task`) and its answer.
    task: crate::agent_tasks::Track,
    /// Where its agent works.
    works: WorksIn,
    /// Runs `claude auth login` for its account (see `sign_in_account`):
    /// its usage is read again when it ends.
    signs_in: bool,
    _subs: Vec<Subscription>,
}

/// Where the agent of a tab (a terminal or a chat) works.
#[derive(Debug, Clone, Default, PartialEq)]
struct WorksIn {
    /// The worktree below the tab's folder, when not the folder itself
    /// ([`Workspace::track_worktree`]).
    worktree: Option<PathBuf>,
    /// That is what its agent said (it made that worktree, or `tern
    /// --worktree use`), not read from its hooks: they leave it be.
    said: bool,
    /// The working folder its hooks last named.
    cwd: Option<PathBuf>,
}

impl WorksIn {
    /// As the session keeps it.
    fn saved(&self) -> Option<(PathBuf, bool)> {
        self.worktree.clone().map(|w| (w, self.said))
    }
}

/// How the agents sidebar names worktree `w` below folder `root`: its
/// name, and the repository's when it is a worktree of a repository below
/// the folder (telling apart worktrees named alike).
pub(crate) fn worktree_tag(root: &Path, w: &Path) -> String {
    let name = w.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let repo = w.parent().and_then(Path::parent).filter(|r| *r != root).and_then(Path::file_name);
    match repo {
        Some(repo) => format!("{name} · {}", repo.to_string_lossy()),
        None => name,
    }
}

/// What the Changes panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChangesPick {
    /// The folder's changes.
    Folder,
    /// This worktree's changes.
    Worktree(PathBuf),
}

/// The Changes panel of a worktree below a workspace's folder, with a
/// watcher of its own: the folder's skips its `.worktrees`.
struct WorktreeChanges {
    root: PathBuf,
    view: Entity<ChangesView>,
    _watcher: Option<tern_fs::FsWatcher>,
    _pump: Task<()>,
    _sub: Subscription,
}

/// A tab in the center tab bar: a terminal, a file opened from the
/// explorer, a file diff opened from Changes or the Git Log's preview, a
/// scratch file, or the Git Log.
enum CenterTab {
    Term(Box<TermTab>),
    File {
        view: Entity<Viewer>,
        _subs: Vec<Subscription>,
    },
    Diff(Entity<DiffPane>),
    Scratch {
        view: Entity<Scratch>,
        _sub: Subscription,
    },
    Log {
        view: Entity<GitLog>,
        _sub: Subscription,
    },
    /// `muted`: shows no notifications (and tells its daemon chat not to).
    Chat {
        view: Entity<ChatView>,
        muted: bool,
        works: WorksIn,
        _sub: Subscription,
    },
    Browser {
        view: Entity<crate::browser::BrowserView>,
        _sub: Subscription,
    },
    /// Side panel `part`, moved here from the right panel.
    Panel {
        part: &'static str,
        view: Entity<PanelTab>,
    },
}

impl CenterTab {
    /// Its notifications are off (a terminal or a chat).
    fn muted(&self) -> bool {
        match self {
            CenterTab::Term(t) => t.muted,
            CenterTab::Chat { muted, .. } => *muted,
            _ => false,
        }
    }

    /// Where its agent works, for a tab that can hold one.
    fn works(&self) -> Option<&WorksIn> {
        match self {
            CenterTab::Term(t) => Some(&t.works),
            CenterTab::Chat { works, .. } => Some(works),
            _ => None,
        }
    }

    fn works_mut(&mut self) -> Option<&mut WorksIn> {
        match self {
            CenterTab::Term(t) => Some(&mut t.works),
            CenterTab::Chat { works, .. } => Some(works),
            _ => None,
        }
    }

    /// Its agent's session in the daemon: a terminal's, or a chat.
    fn mux_id(&self, cx: &App) -> Option<u64> {
        match self {
            CenterTab::Term(t) => t.view.read(cx).mux_id(),
            CenterTab::Chat { view, .. } => view.read(cx).chat_id(),
            _ => None,
        }
    }

    fn term(&self) -> Option<&TermTab> {
        match self {
            CenterTab::Term(t) => Some(t),
            CenterTab::File { .. }
            | CenterTab::Diff(_)
            | CenterTab::Scratch { .. }
            | CenterTab::Log { .. }
            | CenterTab::Chat { .. }
            | CenterTab::Browser { .. }
            | CenterTab::Panel { .. } => None,
        }
    }

    fn term_mut(&mut self) -> Option<&mut TermTab> {
        match self {
            CenterTab::Term(t) => Some(t),
            _ => None,
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            CenterTab::Term(t) => t.view.focus_handle(cx),
            CenterTab::File { view, .. } => view.focus_handle(cx),
            CenterTab::Diff(d) => d.focus_handle(cx),
            CenterTab::Scratch { view: s, .. } => s.focus_handle(cx),
            CenterTab::Log { view, .. } => view.focus_handle(cx),
            CenterTab::Chat { view, .. } => view.focus_handle(cx),
            CenterTab::Browser { view, .. } => view.focus_handle(cx),
            CenterTab::Panel { view, .. } => view.focus_handle(cx),
        }
    }

    fn entity_id(&self) -> EntityId {
        match self {
            CenterTab::Term(t) => t.view.entity_id(),
            CenterTab::File { view, .. } => view.entity_id(),
            CenterTab::Diff(d) => d.entity_id(),
            CenterTab::Scratch { view, .. } => view.entity_id(),
            CenterTab::Log { view, .. } => view.entity_id(),
            CenterTab::Chat { view, .. } => view.entity_id(),
            CenterTab::Browser { view, .. } => view.entity_id(),
            CenterTab::Panel { view, .. } => view.entity_id(),
        }
    }

    /// The file a file, diff or scratch tab shows.
    fn file_path(&self, cx: &App) -> Option<PathBuf> {
        match self {
            CenterTab::Term(_) | CenterTab::Log { .. } | CenterTab::Chat { .. } | CenterTab::Browser { .. } | CenterTab::Panel { .. } => {
                None
            },
            CenterTab::File { view, .. } => view.read(cx).path().map(Path::to_owned),
            CenterTab::Diff(d) => Some(d.read(cx).path().to_owned()),
            CenterTab::Scratch { view, .. } => Some(view.read(cx).path().to_owned()),
        }
    }
}

/// The payload of a center tab drag.
#[derive(Clone)]
pub struct DraggedTab {
    tab: EntityId,
    name: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        style::drag_chip(self.name.clone(), None, cx)
    }
}

/// The payload of a tab group drag (its chip).
#[derive(Clone)]
struct DraggedGroup {
    group: u64,
    name: SharedString,
    color: Hsla,
}

impl Render for DraggedGroup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scope = template::Scope::new("drag_group").var("text", self.name.clone()).var("group_color", self.color);
        template::render_plain("drag_group", scope, cx)
    }
}

/// Tab group colors, as Chrome offers them: saved name, menu label, color.
const GROUP_COLORS: [(&str, &str, u32); 9] = [
    ("grey", "Grey", 0x8b8f94),
    ("blue", "Blue", 0x4c8bf5),
    ("red", "Red", 0xe5534b),
    ("yellow", "Yellow", 0xe8a317),
    ("green", "Green", 0x34a853),
    ("pink", "Pink", 0xe8459a),
    ("purple", "Purple", 0xa25ce8),
    ("cyan", "Cyan", 0x14a3b8),
    ("orange", "Orange", 0xf28b30),
];

/// Claude's options in a menu, and which are on.
fn claude_flags() -> Vec<template::Scope> {
    let args = window_state::claude_args();
    let entry = |(label, flag): &(&'static str, &'static str)| {
        template::Scope::default().var("label", *label).var("flag", *flag).var("on", window_state::has_flag(&args, flag))
    };
    CLAUDE_FLAGS.iter().map(entry).collect()
}

fn group_color(ix: usize) -> Hsla {
    rgb(GROUP_COLORS[ix % GROUP_COLORS.len()].2).into()
}

/// A project's mark, as T3 Code makes it (`projectMonogram.ts`): the first
/// word's first character, then the first digit after it, else the last
/// word's first letter, else the word's last letter ("t3code" T3, "my app"
/// MA, "tern" TN).
pub(crate) fn monogram(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let Some(first) = words.first() else { return "PR".to_owned() };
    let mut chars = first.chars();
    let lead = chars.next().unwrap_or('P');
    let rest: Vec<char> = chars.collect();
    let second = rest
        .iter()
        .find(|c| c.is_ascii_digit())
        .copied()
        .or_else(|| (words.len() > 1).then(|| words[words.len() - 1].chars().next()).flatten())
        .or_else(|| rest.last().copied());
    lead.to_uppercase().chain(second.into_iter().flat_map(char::to_uppercase)).collect()
}

/// A project's color: one of 18 Tailwind hues, the 400 shade on dark, 600 on
/// light. The one T3 Code gives its name (`projectIdentity.ts`), unless
/// another project shown has it or one that looks like it ([`free_hue`]).
pub(crate) fn project_color(name: &str, dark: bool) -> Hsla {
    const DARK: [u32; 18] = [
        0x9ca3af, 0xf87171, 0xfb923c, 0xfbbf24, 0xfacc15, 0xa3e635, 0x4ade80, 0x34d399, 0x2dd4bf, 0x22d3ee, 0x38bdf8, 0x60a5fa, 0x818cf8,
        0xa78bfa, 0xc084fc, 0xe879f9, 0xf472b6, 0xfb7185,
    ];
    const LIGHT: [u32; 18] = [
        0x4b5563, 0xdc2626, 0xea580c, 0xd97706, 0xca8a04, 0x65a30d, 0x16a34a, 0x059669, 0x0d9488, 0x0891b2, 0x0284c7, 0x2563eb, 0x4f46e5,
        0x7c3aed, 0x9333ea, 0xc026d3, 0xdb2777, 0xe11d48,
    ];
    // Kept while Tern runs: a project's color doesn't change under the user.
    static TAKEN: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(vec![]);
    let name = name.to_lowercase();
    let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    let ix = match taken.iter().find(|(n, _)| *n == name) {
        Some((_, ix)) => *ix,
        None => {
            let wants = name.chars().fold(0usize, |i, c| (i * 31 + c as usize) % HUES);
            let ix = free_hue(wants, &taken.iter().map(|(_, ix)| *ix).collect::<Vec<_>>());
            taken.push((name, ix));
            ix
        },
    };
    rgb(if dark { DARK[ix] } else { LIGHT[ix] }).into()
}

/// How many hues projects take: a gray, then the rest around the color wheel.
const HUES: usize = 18;

/// The hue for a project that would have hue `wants` beside those `taken`:
/// that one when none of them is it or next to it on the wheel (amber and
/// yellow read as one), else the one furthest from them all, the nearest to
/// `wants` of those.
fn free_hue(wants: usize, taken: &[usize]) -> usize {
    let apart = |a: usize, b: usize| match (a, b) {
        _ if a == b => 0,
        // Gray looks like no other.
        (0, _) | (_, 0) => HUES,
        _ => a.abs_diff(b).min(HUES - 1 - a.abs_diff(b)),
    };
    let room = |h: usize| taken.iter().map(|t| apart(h, *t)).min().unwrap_or(HUES);
    if room(wants) >= 2 {
        return wants;
    }
    // Gray last: it reads as no color.
    (1..HUES)
        .chain([0])
        .max_by_key(|&h| (if h == 0 { room(h).min(1) } else { room(h) }, std::cmp::Reverse(apart(h, wants))))
        .unwrap_or(wants)
}

/// This machine's name, as the agents' cards show it ("VNCPHAMT6L").
pub(crate) fn machine_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        #[cfg(unix)]
        let name = {
            let mut buf = [0u8; 256];
            // SAFETY: buf is writable for its length; gethostname writes a NUL-ended name into it.
            let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
            let end = buf.iter().position(|&b| b == 0).unwrap_or(0);
            if ok { String::from_utf8_lossy(&buf[..end]).into_owned() } else { String::new() }
        };
        #[cfg(not(unix))]
        let name = std::env::var("COMPUTERNAME").unwrap_or_default();
        name.trim_end_matches(".local").to_owned()
    })
}

/// A named, colored run of center tabs that can collapse to its chip, like
/// Chrome's tab groups. Its tabs always sit next to each other.
struct TabGroup {
    id: u64,
    name: SharedString,
    /// Index into `GROUP_COLORS`.
    color: usize,
    collapsed: bool,
}

impl TabGroup {
    /// The name, or its color's when it has none.
    fn title(&self) -> String {
        if self.name.is_empty() { format!("{} Group", GROUP_COLORS[self.color].1) } else { self.name.to_string() }
    }
}

/// What the tab bar shows, in order: each group's chip, then its tabs unless
/// the group is collapsed.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Group(u64),
    Tab(usize),
}

/// An entry of a tab list as its frames need it.
struct TabEntry {
    slot: Slot,
    /// What a drag of it shows.
    name: SharedString,
    /// Its line in the overflow menu.
    label: SharedString,
    /// Its group's color.
    color: Hsla,
    /// The tab, for a drag.
    tab: Option<EntityId>,
}

/// A pane's tab strip scroll state.
struct PaneUi {
    /// The tab strip's scroll, when tabs don't wrap.
    tab_scroll: ScrollHandle,
    /// The vertical tab list's scroll.
    vtab_scroll: ScrollHandle,
    /// The slot last scrolled into view, to reveal a newly active tab once.
    revealed: Option<usize>,
}

impl Default for PaneUi {
    fn default() -> Self {
        Self { tab_scroll: ScrollHandle::new(), vtab_scroll: ScrollHandle::new(), revealed: None }
    }
}

/// Shared app services (one per process).
#[derive(Clone)]
pub struct Services {
    /// The background daemon the terminals run in.
    pub mux: Arc<Connector>,
    pub hook_events: flume::Receiver<HookEvent>,
    /// Sessions the menu bar agent asked to show, and agents' requests.
    pub ui_requests: flume::Receiver<tern_mux::client::UiRequest>,
    pub terminal: TerminalConfig,
}

pub struct Workspace {
    root: PathBuf,
    /// The agent tabs pinned atop the agents panel's threads view.
    pinned: HashSet<EntityId>,
    /// The agent tabs settled: listed under the threads view's Settled.
    settled: HashSet<EntityId>,
    /// The agent tabs snoozed, and until when. One whose time came stays here,
    /// as "Woke", until it is seen.
    snoozed: HashMap<EntityId, u64>,
    /// When each agent tab was last at work (Unix seconds): idle long
    /// enough, it settles by itself.
    last_active: HashMap<EntityId, u64>,
    /// The threads' places in the threads view, higher first (see
    /// `thread_order`). A draft has none until it begins.
    ranks: HashMap<EntityId, u64>,
    /// The details card (⌘⇧B).
    details: Entity<DetailsCard>,
    _details_sub: Subscription,
    /// It shows beside a chat: kept, as the panels are.
    details_beside: bool,
    /// It lies over what this tab shows, until a press outside.
    details_over: Option<Option<EntityId>>,
    /// The floating workspace (see `crate::floating`): no folder of its own,
    /// so nothing reads, watches or indexes `root`, and only its center shows.
    floating: bool,
    /// When the folder is a git worktree: its repository's main checkout
    /// and the branch it has checked out (kept up as git changes); for a
    /// root worktree (`tern_fs::root_worktree`), its root.
    worktree: Option<(PathBuf, Option<String>)>,
    /// When the folder is a root worktree: its repositories, relative to it.
    worktree_repos: Vec<PathBuf>,
    /// When the folder is a root (no repository, repositories below it):
    /// those repositories, relative to it.
    repos_below: Vec<PathBuf>,
    /// When the folder is a repository's main checkout, or a root: the
    /// worktrees Tern made of it (in its `.worktrees`), open or not.
    tern_worktrees: Vec<KnownWorktree>,
    /// Whether the folder is in a git repository (read with `repos_below`).
    in_repo: bool,
    /// Definitions in the workspace's files, for go to definition in file tabs.
    symbols: Arc<crate::symbols::Index>,
    /// The language servers of file tabs.
    lsp: Arc<tern_lsp::Manager>,
    /// Servers already reported failing to start.
    lsp_failed: HashSet<String>,
    /// When each language server's exit was last told: not again for a while.
    lsp_exited: HashMap<String, std::time::Instant>,
    _lsp_events: Task<()>,
    /// When git status was last read again unasked ([`Self::recheck_git`]).
    rechecked: Option<Instant>,
    /// Reads git status, and the details card's remote, again now and then
    /// ([`RECHECK_EVERY`]): the watcher alone may miss a change.
    _recheck: Task<()>,
    services: Services,
    tree: Entity<FileTreeView>,
    changes: Entity<ChangesView>,
    /// The changes of the worktrees below the folder its agents work in
    /// ([`TermTab::works_in`]), shown instead of `changes` while such an
    /// agent's tab is the active one.
    wt_changes: Vec<WorktreeChanges>,
    /// The worktrees below the folder (read off the window): each a card
    /// of the agents panel.
    below: Vec<tern_fs::root_worktree::Below>,
    _below_read: Option<Task<()>>,
    /// What the Changes panel shows, as picked while the tab it holds for
    /// was the active one (other tabs show what their agent works in).
    changes_pick: Option<(Option<EntityId>, ChangesPick)>,
    scratches: Entity<ScratchesView>,
    shells: Entity<ShellsView>,
    services_view: Entity<ServicesView>,
    history: Entity<HistoryView>,
    usage: Entity<UsageView>,
    system: Entity<SystemView>,
    tabs: Vec<CenterTab>,
    active: usize,
    /// The tab last right-clicked, for the tab context menu.
    menu_tab: Option<usize>,
    /// The group whose chip was last right-clicked, for the group menu.
    menu_group: Option<u64>,
    groups: Vec<TabGroup>,
    /// The group each grouped tab is in, by the tab's entity.
    tab_group: HashMap<EntityId, u64>,
    /// The file or diff tab in preview mode, like VS Code's: a single click in the
    /// explorer shows its file here instead of opening another tab. It is
    /// kept (pinned) once double-clicked or edited.
    preview_tab: Option<EntityId>,
    next_group: u64,
    _rename: Option<Subscription>,
    show_explorer: bool,
    show_changes: bool,
    show_scratches: bool,
    /// The command palette and Search in Files, made when first opened and
    /// kept, so a search is still there when it opens again.
    palette: Option<(Entity<Palette>, Subscription)>,
    show_shells: bool,
    show_services: bool,
    show_history: bool,
    show_system: bool,
    show_usage: bool,
    /// The Workspace Status widget shows (never in the floating workspace).
    show_workspace_status: bool,
    status_widget: Entity<crate::status_widget::WorkspaceStatusView>,
    show_agents: bool,
    /// The right side's panels Toggle Right Panel hid, to show again.
    right_hidden: Vec<String>,
    /// The right panel (the dock that is a row of tabs) shows.
    right_open: bool,
    /// That dock's name, when the templates have one.
    tabs_dock: Option<String>,
    /// How the center is split into panes, like VS Code's editor groups.
    layout: Layout,
    /// The pane each tab is in.
    tab_pane: HashMap<EntityId, PaneId>,
    /// The tab each pane shows.
    pane_active: HashMap<PaneId, EntityId>,
    /// The pane keys and new tabs go to; `active` is its tab when it has one.
    focused: PaneId,
    next_pane: PaneId,
    /// The pane filling the center by itself, while one is maximized.
    zoomed: Option<PaneId>,
    /// Bumped to give the splits even sizes again.
    layout_epoch: usize,
    /// A tab drag started here is on: the panes show their drop zones.
    tab_drag: bool,
    pane_ui: RefCell<HashMap<PaneId, PaneUi>>,
    /// Where the side panels sit, per template and docks (`arrange::key`).
    arrangements: Kept,
    /// The `Panels` revision the side panels follow.
    panels_rev: u64,
    /// Bumped when the parts move, the layout resets or the arrangement is
    /// fitted again: the docks' splits start over from the arrangement.
    docks_epoch: usize,
    /// The templates generation and key the arrangement was last fitted to.
    arranged_for: Option<(u64, String)>,
    /// The arrangement for `arranged_for`, shared by every frame until it
    /// changes.
    arranged: Option<Arc<Arrangement>>,
    /// What fitting the stored arrangement to the templates found.
    arrange_problems: Vec<String>,
    /// Where the floating parts sit, as last drawn.
    float_area: Option<Bounds<Pixels>>,
    /// The agents panel of the window showing this workspace (see `main_window`).
    agents: Option<Entity<AgentsView>>,
    /// The windows of the parts in windows of their own, by part (None
    /// while one opens).
    part_windows: HashMap<String, Option<AnyWindowHandle>>,
    /// Takes the keys while no tab has them, so they still reach the
    /// workspace's actions.
    focus: FocusHandle,
    /// The right panel's list of panels to open.
    launcher: FocusHandle,
    _subs: Vec<Subscription>,
}

/// A terminal tab: its title, its agent and its view.
pub struct TermTabInfo {
    pub id: EntityId,
    pub title: String,
    pub agent: Option<AgentId>,
    pub view: Entity<TerminalView>,
}

pub enum WorkspaceEvent {
    /// Tabs opened, closed, switched or renamed, or a side panel shown or
    /// hidden: the session should be saved.
    TabsChanged,
    /// A chat not yet begun asks to begin elsewhere.
    Draft { chat: Entity<ChatView>, ask: DraftAsk },
    /// Session History asks to go on with a saved session in its own folder.
    OpenSession { root: PathBuf, agent: String, id: String, chat: bool },
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

/// The side panels, the same in every workspace: those hidden and where they
/// sit. A workspace whose panels change publishes them here; the others follow.
#[derive(Default)]
pub struct Panels {
    pub saved: SavedPanels,
    /// Bumped on every change.
    rev: u64,
}

impl Global for Panels {}

impl Panels {
    pub fn new(saved: SavedPanels) -> Self {
        Self { saved, rev: 0 }
    }
}

/// Common `claude` flags, toggled from the new-tab menu.
const CLAUDE_FLAGS: [(&str, &str); 2] = [("Skip Permissions", "--dangerously-skip-permissions"), ("Chrome", "--chrome")];

/// The tab layout choices (scroll, wrap, vertical), for every window: the
/// `layouts` list of `menu.tab_layout`.
fn tab_layout_entries() -> Vec<template::Scope> {
    let now = window_state::tab_layout();
    TabLayout::ALL.iter().map(|(layout, label)| template::Scope::default().var("label", *label).var("on", now == *layout)).collect()
}

/// A menu item that runs `f` on the workspace.
fn on_ws(
    ws: &WeakEntity<Workspace>,
    f: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> Option<template::MenuHandler> {
    let ws = ws.clone();
    Some(Rc::new(move |_, window, cx| {
        let _ = ws.update(cx, |this, cx| f(this, window, cx));
    }))
}

/// `s` as one word of the shell Claude tabs run in (see `platform::shell`).
/// The environment a Claude of `account` runs with (its config folder),
/// and the account it runs as: the default one when `account` is gone.
pub(crate) fn claude_env<'a>(account: &'a str, cx: &mut App) -> (&'a str, std::collections::HashMap<String, String>) {
    let mut env = std::collections::HashMap::new();
    let account = if accounts::listed(account, cx) { account } else { accounts::DEFAULT };
    if let Some(dir) = accounts::config_dir(account) {
        // Made when the account was added, and kept up at start; made
        // again only when it went missing.
        if !dir.is_dir()
            && let Err(e) = accounts::prepare(account)
        {
            log::warn!("accounts: prepare {account}: {e}");
        }
        env.insert("CLAUDE_CONFIG_DIR".into(), dir.to_string_lossy().into_owned());
    }
    // Hooks post to 127.0.0.1; keep them off the user's proxy.
    let no_proxy = ["NO_PROXY", "no_proxy"].iter().find_map(|k| std::env::var(k).ok()).filter(|v| !v.is_empty());
    let no_proxy = match no_proxy {
        Some(v) => format!("{v},127.0.0.1,localhost"),
        None => "127.0.0.1,localhost".to_owned(),
    };
    env.insert("NO_PROXY".into(), no_proxy.clone());
    env.insert("no_proxy".into(), no_proxy);
    (account, env)
}

pub(crate) fn shell_quote(s: &str) -> String {
    if cfg!(windows) {
        // PowerShell: inside single quotes only `'` is special, and it takes
        // the curly quotes U+2018–U+201B for one too. Double them all.
        let mut out = String::from("'");
        for c in s.chars() {
            if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
                out.push(c);
            }
            out.push(c);
        }
        out.push('\'');
        out
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The agent a terminal tab shows: the one running in it (`detected`), else
/// the one it was opened for, else Claude (an older tab with hooks).
fn tab_agent(detected: Option<AgentId>, kind: &TabKind) -> AgentId {
    detected.or_else(|| kind.agent().cloned()).unwrap_or_else(|| AgentId::new(tern_agent::CLAUDE))
}

/// Now, in Unix seconds.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A thread last at work `at` is idle for `days` days by `now` (0: never).
fn idle_past(at: u64, now: u64, days: u32) -> bool {
    days > 0 && now.saturating_sub(at) >= u64::from(days) * 24 * 60 * 60
}

/// The agent New Tab (⌘T) opens, and whether as a chat; None for a shell.
pub fn default_agent(cx: &App) -> Option<(AgentId, bool)> {
    let kind = TabKind::default_tab(cx);
    let chat = chats(&kind) && cx.try_global::<crate::settings::AgentsConfig>().is_some_and(|c| c.open_as_chat);
    Some((kind.agent()?.clone(), chat))
}

/// A tab of `kind` can show its conversation as a chat: its agent has one
/// and a chat driver for it.
fn chats(kind: &TabKind) -> bool {
    kind.has(Capability::Chat) && kind.agent().is_some_and(|a| tern_chat::chat_driver(a.as_str()).is_some())
}

/// An agent tab whose program ended (`live`: while Tern watched, with exit
/// `code`) goes on as a shell. An agent Tern launches with its integration
/// (`integrated`) does when it ended on purpose (`/exit`, code 0); otherwise
/// it is restarted or resumed. Any other agent runs as the tab's program in
/// place of a shell, so it does however it ended: a command that isn't
/// installed or a crash leaves a shell to fix it from, not a dead tab.
fn goes_on_as_shell(integrated: bool, live: bool, code: Option<i32>) -> bool {
    live && (!integrated || code == Some(0))
}

/// Why an agent's tab can't show its conversation the other way now (a
/// terminal as a chat with `to_chat`, a chat in a terminal), or `None` when
/// it can. `status` is the tab's, `session` its conversation, `bg` whether
/// that conversation runs in the background (`/bg`).
fn switch_blocker(status: ActivityStatus, session: Option<&str>, bg: bool, to_chat: bool) -> Option<&'static str> {
    if matches!(status, ActivityStatus::Working | ActivityStatus::Blocked) {
        return Some("The agent is in the middle of a turn: switch once it waits for you.");
    }
    if to_chat && session.is_none() {
        return Some("The agent hasn't started a conversation in this tab yet.");
    }
    if to_chat && bg {
        return Some("This conversation runs in the background (/bg): only a terminal can attach to it.");
    }
    None
}

/// The background job (`/bg`) running conversation `session`, if one still
/// does: Claude won't `--resume` it then, only `claude attach` it. Read from
/// the session files Claude keeps in `sessions/<pid>.json`.
fn claude_bg_job(sessions: &Path, session: &str) -> Option<String> {
    live_session_files(sessions, session)
        .into_iter()
        .filter(|v| v["kind"].as_str() == Some("bg"))
        .find_map(|v| v["jobId"].as_str().filter(|j| !j.is_empty()).map(str::to_owned))
}

/// The files in `sessions` (Claude Code's `sessions` folder) of the
/// running processes that show conversation `session`.
fn live_session_files(sessions: &Path, session: &str) -> Vec<serde_json::Value> {
    let Ok(entries) = std::fs::read_dir(sessions) else { return vec![] };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice::<serde_json::Value>(&std::fs::read(e.path()).ok()?).ok())
        .filter(|v| v["sessionId"].as_str() == Some(session))
        // Not a file left behind by a Claude that's gone.
        .filter(|v| v["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).is_some_and(|p| accounts::alive(p) != Some(false)))
        .collect()
}

impl Workspace {
    /// Open `saved.folder` with `saved`'s tabs (none when none of them can
    /// come back: the workspace stays open without tabs).
    pub fn new(saved: SavedWorkspace, services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(saved, services, false, window, cx)
    }

    /// The floating workspace, at `saved.folder` (home, usually).
    pub fn new_floating(saved: SavedWorkspace, services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(saved, services, true, window, cx)
    }

    fn build(saved: SavedWorkspace, services: Services, floating: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = saved.folder;
        let project = project_features(floating);
        let (panels, panels_rev) = cx.try_global::<Panels>().map(|p| (p.saved.clone(), p.rev)).unwrap_or_default();
        let shown = |name: &str| !panels.hidden.iter().any(|h| h == name);
        let tree =
            cx.new(|cx| if project { FileTreeView::new(root.clone(), window, cx) } else { FileTreeView::inert(root.clone(), window, cx) });
        let changes =
            cx.new(|cx| if project { ChangesView::new(root.clone(), window, cx) } else { ChangesView::inert(root.clone(), window, cx) });
        let scratches = cx.new(ScratchesView::new);
        let shells = cx.new(ShellsView::new);
        let services_view = cx.new(|cx| {
            if project { ServicesView::new(root.clone(), services.mux.clone(), cx) } else { ServicesView::inert(services.mux.clone(), cx) }
        });
        let usage = cx.new(UsageView::new);
        let system = cx.new(SystemView::new);
        let history = cx.new(|cx| HistoryView::new(project.then(|| root.clone()), window, cx));
        let history_sub = cx.subscribe_in(&history, window, |this, _, ev: &HistoryEvent, window, cx| match ev {
            HistoryEvent::Resume { session, chat } => this.resume_saved(session, *chat, window, cx),
            HistoryEvent::OpenLog(p) => this.open_log(p.clone(), window, cx),
            HistoryEvent::Hide => {
                this.hide_part("history", cx);
            },
        });

        let tree_sub = cx.subscribe_in(&tree, window, |this, _, ev: &FileTreeEvent, window, cx| match ev {
            FileTreeEvent::OpenFile { path, pin } => {
                this.open_file(path.clone(), *pin, window, cx);
                // A preview keeps the keyboard in the explorer, as in VS Code.
                if !pin {
                    window.focus(&this.tree.focus_handle(cx), cx);
                }
            },
            FileTreeEvent::Moved { from, to } => this.file_moved(from, to, window, cx),
            FileTreeEvent::Deleted(paths) => this.files_deleted(paths, window, cx),
            FileTreeEvent::Changed(batch) => {
                // A checkout in a worktree changes the branch it shows.
                if !batch.git_repos.is_empty() || batch.rescan {
                    if this.worktree.is_some() {
                        this.read_worktree();
                    } else {
                        this.tern_worktrees = tern_worktrees_of(&this.root);
                        // The agents panel's worktree cards follow.
                        this.read_below(cx);
                    }
                    cx.notify();
                }
                this.changes.update(cx, |c, cx| c.files_changed(batch, cx));
                this.files_changed(batch, window, cx);
            },
            FileTreeEvent::Hide => {
                this.hide_part("explorer", cx);
            },
        });
        let changes_sub = cx.subscribe_in(&changes, window, |this, _, ev: &ChangesEvent, window, cx| this.on_changes(ev, true, window, cx));
        let scratches_sub = cx.subscribe_in(&scratches, window, |this, _, ev: &ScratchesEvent, window, cx| match ev {
            ScratchesEvent::Open(p) => this.open_scratch(p.clone(), window, cx),
            ScratchesEvent::New(ext) => this.new_scratch(ext, window, cx),
            ScratchesEvent::Delete(p) => this.confirm_delete_scratch(p.clone(), window, cx),
            ScratchesEvent::Hide => {
                this.hide_part("scratches", cx);
            },
        });
        let shells_sub = cx.subscribe_in(&shells, window, |this, _, ev: &ShellsEvent, window, cx| match ev {
            ShellsEvent::Open(row) => this.open_shell(row, window, cx),
            ShellsEvent::Hide => {
                this.hide_part("shells", cx);
            },
        });
        let services_sub = cx.subscribe_in(&services_view, window, |this, _, ev: &ServicesEvent, window, cx| match ev {
            ServicesEvent::Open(row) => this.open_service(row, window, cx),
            ServicesEvent::Started if !this.show_services => {
                // Its tab; the right panel opens for it only when it held nothing.
                this.right_open |= this.right_tabs().0.is_empty();
                this.show_services = true;
                this.panels_changed(cx);
            },
            ServicesEvent::Started => {},
            ServicesEvent::Hide => {
                this.hide_part("services", cx);
            },
        });
        let details = cx.new(|cx| DetailsCard::new(services_view.clone(), window, cx));
        let _details_sub =
            cx.subscribe_in(&details, window, |this, _, act: &details_card::Act, window, cx| this.on_details(act, window, cx));
        let status_widget = cx.new(|cx| crate::status_widget::WorkspaceStatusView::new(changes.clone(), services_view.clone(), cx));
        let status_sub = cx.subscribe_in(&status_widget, window, |this, _, ev: &crate::status_widget::StatusEvent, window, cx| {
            let part = match ev {
                crate::status_widget::StatusEvent::OpenChanges => "changes",
                crate::status_widget::StatusEvent::OpenServices => "services",
            };
            this.reveal_part(part, window, cx);
        });
        let usage_sub = cx.subscribe_in(&usage, window, |this, _, ev: &UsageEvent, window, cx| this.on_usage(ev, window, cx));

        let (lsp_tx, lsp_rx) = flume::unbounded();
        let servers =
            if project { cx.try_global::<settings::LspConfig>().cloned().unwrap_or_default().servers } else { Default::default() };
        let lsp = tern_lsp::Manager::new(root.clone(), servers, lsp_tx);
        lsp.set_path_provider(Arc::new(crate::platform::login_path));
        let _lsp_events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = lsp_rx.recv_async().await {
                if this.update_in(cx, |this, window, cx| this.lsp_event(event, window, cx)).is_err() {
                    break;
                }
            }
        });
        let _recheck = cx.spawn_in(window, async move |this, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(REMOTE_EVERY).await;
                ticks += 1;
                let local = ticks.is_multiple_of(RECHECK_EVERY.as_secs() as u32 / REMOTE_EVERY.as_secs() as u32);
                if this.update_in(cx, |this, window, cx| this.recheck_tick(local, window, cx)).is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            rechecked: None,
            _recheck,
            pinned: HashSet::new(),
            settled: HashSet::new(),
            snoozed: HashMap::new(),
            last_active: HashMap::new(),
            ranks: HashMap::new(),
            details,
            _details_sub,
            details_beside: shown("details") && project,
            details_over: None,
            floating,
            worktree: None,
            worktree_repos: vec![],
            repos_below: vec![],
            tern_worktrees: if project { tern_worktrees_of(&root) } else { vec![] },
            in_repo: false,
            symbols: if project { crate::symbols::Index::new(root.clone()) } else { crate::symbols::Index::inert(root.clone()) },
            lsp,
            lsp_failed: HashSet::new(),
            lsp_exited: HashMap::new(),
            _lsp_events,
            root,
            services,
            tree,
            changes,
            wt_changes: vec![],
            below: vec![],
            _below_read: None,
            changes_pick: None,
            scratches,
            shells,
            services_view,
            history,
            usage,
            system,
            tabs: vec![],
            active: 0,
            menu_tab: None,
            menu_group: None,
            groups: vec![],
            tab_group: HashMap::new(),
            preview_tab: None,
            next_group: 0,
            _rename: None,
            show_explorer: shown("explorer"),
            show_changes: shown("changes"),
            show_scratches: shown("scratches"),
            palette: None,
            show_shells: shown("shells"),
            show_services: shown("services"),
            show_history: shown("history"),
            show_system: shown("system"),
            show_usage: shown("usage"),
            show_workspace_status: shown("workspace_status") && !floating,
            status_widget,
            show_agents: shown("agents"),
            right_hidden: vec![],
            // Not over nothing: the panels to open show only when asked for.
            right_open: project
                && shown("right_panel")
                && ["explorer", "changes", "scratches", "shells", "services", "history"].iter().any(|p| shown(p)),
            tabs_dock: None,
            layout: Layout::Pane(0),
            tab_pane: HashMap::new(),
            pane_active: HashMap::new(),
            focused: 0,
            next_pane: 1,
            zoomed: None,
            layout_epoch: 0,
            tab_drag: false,
            pane_ui: RefCell::new(HashMap::new()),
            docks_epoch: 0,
            arrangements: Kept::new(panels.arrangements.iter().map(|(k, e)| (k.as_str(), e.as_str()))),
            panels_rev,
            arranged_for: None,
            arranged: None,
            arrange_problems: vec![],
            float_area: None,
            agents: None,
            part_windows: HashMap::new(),
            focus: cx.focus_handle(),
            launcher: cx.focus_handle(),
            _subs: vec![
                tree_sub,
                changes_sub,
                scratches_sub,
                shells_sub,
                history_sub,
                services_sub,
                usage_sub,
                status_sub,
                cx.observe_global::<Panels>(Self::follow_panels),
                // Back in front: something may have changed while away.
                cx.observe_window_activation(window, |this, window, cx| {
                    if window.is_window_active() {
                        this.recheck_git(false, cx);
                    }
                }),
                cx.observe_global::<settings::LspConfig>(|this, cx| {
                    if project_features(this.floating) {
                        this.lsp.set_configs(cx.global::<settings::LspConfig>().servers.clone())
                    }
                }),
            ],
        };
        let (panes, tab_panes, pane_active) = (saved.panes, saved.tab_panes, saved.pane_active);
        // Saved tab index → the tab it became (some don't come back).
        let mut made = vec![];
        let groups: Vec<u64> = saved
            .groups
            .iter()
            .map(|g| {
                let color = GROUP_COLORS.iter().position(|c| c.0 == g.color).unwrap_or(0);
                this.add_group(g.name.clone().into(), color, g.collapsed)
            })
            .collect();
        for (i, tab) in saved.tabs.into_iter().enumerate() {
            let before = this.tabs.len();
            match tab {
                SavedTab::Agent { agent, name, session, mux, account, guard, handoff, works_in } => {
                    let account = account.unwrap_or_else(|| accounts::DEFAULT.into());
                    // An agent no longer known runs as a shell.
                    let kind = if tern_agent::registry().get(agent.as_str()).is_some() { TabKind::Agent(agent) } else { TabKind::Shell };
                    this.add_term(kind, name, session, mux, &account, window, cx);
                    if let Some(CenterTab::Term(t)) = this.tabs.get_mut(before) {
                        t.guard = crate::agents::ContextGuard::from_saved(guard, crate::agents::ContextGuard::new_tab(cx));
                        t.handoff = handoff.map_or_else(Default::default, crate::agents::Handoff::Written);
                    }
                    this.restore_works_in(before, works_in, window, cx);
                },
                SavedTab::Shell { name, mux } => this.add_term(TabKind::Shell, name, None, mux, accounts::DEFAULT, window, cx),
                SavedTab::Chat { agent, session, account, mux, guard, handoff, works_in } => {
                    let account = account.unwrap_or_else(|| accounts::DEFAULT.into());
                    this.add_chat(&agent, &account, Some(session), mux, window, cx);
                    if let Some(CenterTab::Chat { view, .. }) = this.tabs.get(before) {
                        let new = crate::agents::ContextGuard::new_tab(cx);
                        view.update(cx, |v, _| {
                            v.set_guard(crate::agents::ContextGuard::from_saved(guard, new));
                            v.set_handoff(handoff.map_or_else(Default::default, crate::agents::Handoff::Written));
                        });
                        this.restore_works_in(before, works_in, window, cx);
                    }
                },
                SavedTab::File(p) if p.is_file() => this.open_file(p, true, window, cx),
                SavedTab::Diff(p) => this.open_diff_tab(cx.new(|cx| DiffPane::new(p, cx)), window, cx),
                SavedTab::CommitDiff { repo, hash, rel, from } => {
                    let commit = InCommit { repo, hash, rel, from };
                    this.open_diff_tab(cx.new(|cx| DiffPane::in_commit(commit, cx)), window, cx)
                },
                SavedTab::GitLog => this.open_git_log(window, cx),
                SavedTab::Panel(part) => this.open_panel_tab(&part, window, cx),
                // Only a web address: the file was edited by hand.
                SavedTab::Browser(url) if crate::browser::is_web(&url) => this.add_browser(url, window, cx),
                SavedTab::Browser(_) => {},
                SavedTab::Scratch(p) if p.is_file() => this.open_scratch(p, window, cx),
                SavedTab::File(_) | SavedTab::Scratch(_) => {},
            }
            if this.tabs.len() > before {
                made.push((i, this.tabs[before].entity_id()));
                if saved.pinned.contains(&i) {
                    this.pinned.insert(this.tabs[before].entity_id());
                }
                if saved.settled.contains(&i) {
                    this.settled.insert(this.tabs[before].entity_id());
                }
                if let Some((_, until)) = saved.snoozed.iter().find(|(k, _)| *k == i) {
                    this.snoozed.insert(this.tabs[before].entity_id(), *until);
                }
                if let Some((_, at)) = saved.last_active.iter().find(|(k, _)| *k == i) {
                    this.last_active.insert(this.tabs[before].entity_id(), *at);
                }
                let rank = saved.ranks.iter().find(|(k, _)| *k == i).map(|(_, r)| *r);
                // An older session has none: its last tab is its newest.
                let older = saved.ranks.is_empty() && this.agent_tab(before, cx);
                if let Some(rank) = rank.or_else(|| older.then(|| crate::thread_order::restored_rank(i))) {
                    this.ranks.insert(this.tabs[before].entity_id(), rank);
                }
                if saved.muted.contains(&i) {
                    match &mut this.tabs[before] {
                        CenterTab::Term(t) => t.muted = true,
                        CenterTab::Chat { muted, .. } => *muted = true,
                        _ => {},
                    }
                }
            }
            if this.tabs.len() > before
                && let Some(&g) = saved.tab_groups.get(i).copied().flatten().and_then(|g| groups.get(g))
            {
                this.tab_group.insert(this.tabs[before].entity_id(), g);
            }
        }
        if project {
            this.read_worktree();
            if this.worktree.is_none() {
                this.repos_below = repos_below(&this.root);
                this.in_repo = tern_fs::git::repo_for(&this.root).is_some();
            }
            this.read_below(cx);
        }
        this.regroup();
        this.restore_panes(&panes, &tab_panes, &pane_active, &made);
        if !this.tabs.is_empty() {
            this.activate(saved.active.min(this.tabs.len() - 1), window, cx);
        }
        this
    }

    /// Split the center as saved: `layout` (`Layout::encode`), each saved
    /// tab's pane and each pane's tab; `made` maps saved tabs to new ones.
    fn restore_panes(&mut self, layout: &str, tab_panes: &[usize], pane_active: &[Option<usize>], made: &[(usize, EntityId)]) {
        let Some(layout) = Layout::decode(layout) else { return };
        let ids: Vec<PaneId> = layout.panes().iter().map(|_| self.new_pane()).collect();
        self.layout = layout.renumber(&ids);
        self.focused = ids[0];
        let tab = |i: usize| made.iter().find(|(s, _)| *s == i).map(|(_, id)| *id);
        for &(i, id) in made {
            self.tab_pane.insert(id, tab_panes.get(i).and_then(|k| ids.get(*k)).copied().unwrap_or(ids[0]));
        }
        for (k, a) in pane_active.iter().enumerate() {
            if let (Some(&p), Some(id)) = (ids.get(k), a.and_then(tab)) {
                self.pane_active.insert(p, id);
            }
        }
    }

    /// What reopens this workspace at the next launch.
    pub fn saved(&self, cx: &App) -> SavedWorkspace {
        let tabs = self
            .tabs
            .iter()
            .map(|t| match t {
                CenterTab::Term(t) => {
                    let name = t.rename.as_ref().map(|r| r.to_string());
                    let mux = t.view.read(cx).mux_id();
                    match &t.kind {
                        TabKind::Agent(agent) => SavedTab::Agent {
                            agent: agent.clone(),
                            name,
                            session: t.session.clone(),
                            mux,
                            account: (t.account != accounts::DEFAULT).then(|| t.account.clone()),
                            guard: t.guard.saved(),
                            handoff: match &t.handoff {
                                crate::agents::Handoff::Written(path) => Some(path.clone()),
                                _ => None,
                            },
                            works_in: t.works.saved(),
                        },
                        TabKind::Shell => SavedTab::Shell { name, mux },
                    }
                },
                CenterTab::File { view, .. } => SavedTab::File(view.read(cx).path().map(Path::to_owned).unwrap_or_default()),
                CenterTab::Diff(d) => match d.read(cx).commit() {
                    Some(c) => {
                        SavedTab::CommitDiff { repo: c.repo.clone(), hash: c.hash.clone(), rel: c.rel.clone(), from: c.from.clone() }
                    },
                    None => SavedTab::Diff(d.read(cx).path().to_owned()),
                },
                CenterTab::Scratch { view, .. } => SavedTab::Scratch(view.read(cx).path().to_owned()),
                CenterTab::Log { .. } => SavedTab::GitLog,
                CenterTab::Panel { part, .. } => SavedTab::Panel((*part).to_owned()),
                CenterTab::Browser { view, .. } => SavedTab::Browser(view.read(cx).url().to_owned()),
                CenterTab::Chat { view, works, .. } => {
                    let v = view.read(cx);
                    SavedTab::Chat {
                        agent: v.agent(),
                        session: v.session().to_owned(),
                        account: (v.account() != accounts::DEFAULT).then(|| v.account().to_owned()),
                        mux: v.chat_id(),
                        guard: v.guard().saved(),
                        handoff: match v.handoff() {
                            crate::agents::Handoff::Written(path) => Some(path.clone()),
                            _ => None,
                        },
                        works_in: works.saved(),
                    }
                },
            })
            .collect();
        let groups = self
            .groups
            .iter()
            .map(|g| SavedGroup { name: g.name.to_string(), color: GROUP_COLORS[g.color].0.into(), collapsed: g.collapsed })
            .collect();
        let tab_groups = (0..self.tabs.len()).map(|i| self.group_of(i).and_then(|g| self.groups.iter().position(|x| x.id == g))).collect();
        let order = self.layout.panes();
        let (panes, tab_panes, pane_active) = if order.len() > 1 || !self.layout.parts().is_empty() {
            (
                self.layout.encode(&order),
                (0..self.tabs.len()).map(|i| order.iter().position(|p| *p == self.pane_of(i)).unwrap_or(0)).collect(),
                order.iter().map(|p| self.pane_active_ix(*p)).collect(),
            )
        } else {
            Default::default()
        };
        let muted = (0..self.tabs.len()).filter(|&i| self.tabs[i].muted()).collect();
        let pinned = (0..self.tabs.len()).filter(|&i| self.pinned.contains(&self.tabs[i].entity_id())).collect();
        let settled = (0..self.tabs.len()).filter(|&i| self.settled.contains(&self.tabs[i].entity_id())).collect();
        let snoozed = (0..self.tabs.len()).filter_map(|i| Some((i, *self.snoozed.get(&self.tabs[i].entity_id())?))).collect();
        let last_active = (0..self.tabs.len()).filter_map(|i| Some((i, *self.last_active.get(&self.tabs[i].entity_id())?))).collect();
        let ranks = (0..self.tabs.len()).filter_map(|i| Some((i, *self.ranks.get(&self.tabs[i].entity_id())?))).collect();
        SavedWorkspace {
            folder: self.root.clone(),
            tabs,
            tab_groups,
            groups,
            active: self.active,
            panes,
            tab_panes,
            pane_active,
            muted,
            pinned,
            settled,
            snoozed,
            last_active,
            ranks,
        }
    }

    /// The side panels as this workspace has them.
    fn saved_panels(&self) -> SavedPanels {
        let hidden = [
            ("explorer", self.show_explorer),
            ("changes", self.show_changes),
            ("scratches", self.show_scratches),
            ("shells", self.show_shells),
            ("services", self.show_services),
            ("history", self.show_history),
            ("system", self.show_system),
            ("usage", self.show_usage),
            ("workspace_status", self.show_workspace_status),
            ("agents", self.show_agents),
            ("right_panel", self.right_open),
            ("details", self.details_beside),
        ]
        .into_iter()
        .filter(|(_, shown)| !shown)
        .map(|(name, _)| name.to_owned())
        .collect();
        SavedPanels { hidden, arrangements: self.saved_arrangements() }
    }

    /// Another workspace changed the side panels: show them the same.
    fn follow_panels(&mut self, cx: &mut Context<Self>) {
        let Some(p) = cx.try_global::<Panels>() else { return };
        if p.rev == self.panels_rev {
            return;
        }
        self.panels_rev = p.rev;
        let shown = |name: &str| !p.saved.hidden.iter().any(|h| h == name);
        self.right_open = project_features(self.floating) && shown("right_panel");
        self.details_beside = project_features(self.floating) && shown("details");
        (
            self.show_explorer,
            self.show_changes,
            self.show_scratches,
            self.show_shells,
            self.show_services,
            self.show_history,
            self.show_system,
            self.show_usage,
            self.show_agents,
        ) = (
            shown("explorer"),
            shown("changes"),
            shown("scratches"),
            shown("shells"),
            shown("services"),
            shown("history"),
            shown("system"),
            shown("usage"),
            shown("agents"),
        );
        self.show_workspace_status = shown("workspace_status") && !self.floating;
        self.arrangements = Kept::new(p.saved.arrangements.iter().map(|(k, e)| (k.as_str(), e.as_str())));
        // Fit again: the docks' splits start over from the new arrangement.
        self.arranged_for = None;
        self.arranged = None;
        cx.notify();
    }

    fn subscribe_viewer(viewer: &Entity<Viewer>, window: &Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        vec![
            cx.subscribe_in(viewer, window, |this, _, ev: &ViewerEvent, window, cx| match ev {
                ViewerEvent::OpenFile(p) => this.open_file(p.clone(), false, window, cx),
                ViewerEvent::OpenFileAt { path, line, col } => this.open_file_at(path.clone(), *line, Some(*col), window, cx),
                ViewerEvent::ChooseTargets { title, targets } => this.choose_targets(title.clone(), targets.clone(), window, cx),
            }),
            // Dirty marker in the tab label.
            cx.observe(viewer, |_, _, cx| cx.notify()),
        ]
    }

    /// The workspace moved into `window`. Views holding text inputs listen
    /// for focus in the window they were made in, so rebuild those here,
    /// keeping what they showed (unsaved file edits included).
    pub fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._rename = None;
        for tab in &mut self.tabs {
            let old = tab.entity_id();
            if let CenterTab::File { view, _subs } = tab {
                let state = view.read(cx).state(cx);
                let root = self.root.clone();
                *view = cx.new(|cx| {
                    let mut v = Viewer::new(root, self.symbols.clone(), self.lsp.clone(), window, cx);
                    v.restore(state, window, cx);
                    v
                });
                *_subs = Self::subscribe_viewer(view, window, cx);
            }
            // A page is a native view of the window it was made in: it
            // moves into this one, with the tab's new view.
            if let CenterTab::Browser { view, _sub } = tab {
                let old_view = view.clone();
                *view = cx.new(|cx| crate::browser::BrowserView::moved(&old_view, window, cx));
                *_sub = cx.subscribe_in(view, window, Self::on_browser_event);
            }
            if let CenterTab::Scratch { view, _sub } = tab {
                view.update(cx, |s, cx| s.flush(cx));
                let path = view.read(cx).path().to_owned();
                *view = cx.new(|cx| Scratch::open(path, window, cx));
                *_sub = cx.observe(view, |_, _, cx| cx.notify());
            }
            // Their events reach this workspace through the window they were
            // made in, which may close: through this one now.
            match tab {
                CenterTab::Term(t) => t._subs = vec![cx.subscribe_in(&t.view, window, Self::on_terminal_event)],
                CenterTab::Chat { view, _sub, .. } => {
                    view.update(cx, |v, cx| v.rehost(window, cx));
                    *_sub = cx.subscribe_in(view, window, Self::on_chat_event);
                },
                _ => {},
            }
            // The views above are new entities: keep their tabs' groups.
            if let Some(g) = self.tab_group.remove(&old) {
                self.tab_group.insert(tab.entity_id(), g);
            }
            if let Some(p) = self.tab_pane.remove(&old) {
                self.tab_pane.insert(tab.entity_id(), p);
            }
            for shown in self.pane_active.values_mut().filter(|id| **id == old) {
                *shown = tab.entity_id();
            }
            if self.preview_tab == Some(old) {
                self.preview_tab = Some(tab.entity_id());
            }
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The workspace is being closed: save scratches (dropping empty ones).
    /// Terminals and hook registrations go when the workspace is dropped.
    /// End every terminal's program (the workspace or its window was
    /// closed). Quitting Tern doesn't: they keep running in the background.
    /// Services run on.
    pub fn end_terminals(&mut self, cx: &mut Context<Self>) {
        for t in self.tabs.iter().filter_map(CenterTab::term) {
            if !self.shows_service(t, cx) {
                t.view.update(cx, |v, _| v.close());
            }
        }
    }

    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if let CenterTab::Scratch { view, .. } = tab {
                view.update(cx, |s, cx| s.close(cx));
            }
        }
    }

    pub fn is_floating(&self) -> bool {
        self.floating
    }

    /// The floating workspace's folder changed (`floating.cwd`): new tabs
    /// start there; running ones stay where they are.
    pub fn set_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        debug_assert!(self.floating, "only the floating workspace changes its folder");
        if self.root != root {
            self.root = root;
            cx.emit(WorkspaceEvent::TabsChanged);
            cx.notify();
        }
    }

    /// The folder's name, for tab and window titles.
    pub fn name(&self) -> String {
        self.root.file_name().map_or_else(|| self.root.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_active(window, cx);
    }

    /// How to start a terminal of `kind` running as Claude account
    /// `account`: a Claude tab, or a shell one that runs `claude` as it.
    /// One removed since runs as the default account.
    /// `args` goes after the user's own arguments (shell syntax).
    fn spawn_config(&self, kind: &TabKind, resume: Option<&str>, account: &str, args: &str, cx: &mut App) -> (SpawnConfig, SharedString) {
        let with = |user: String| [user.as_str(), args].iter().filter(|a| !a.is_empty()).copied().collect::<Vec<_>>().join(" ");
        let shell = crate::platform::shell();
        let (account, mut env) = claude_env(account, cx);
        env.insert("TERM_PROGRAM_VERSION".into(), env!("CARGO_PKG_VERSION").to_owned());
        let (args, title) = match kind {
            TabKind::Shell => {
                // Only Claude's hooks need the proxy bypass.
                env.remove("NO_PROXY");
                env.remove("no_proxy");
                (crate::platform::shell_args(), "shell".into())
            },
            // Its command, run as Claude's is (the tab goes on as a shell
            // when it ends): with Tern's hooks when it takes them, resuming
            // conversation `resume`.
            TabKind::Agent(agent) if !agent.is(tern_agent::CLAUDE) => {
                env.remove("NO_PROXY");
                env.remove("no_proxy");
                let registry = tern_agent::registry();
                let line = match registry.get(agent.as_str()) {
                    Some(d) if kind.has(Capability::Launch) => {
                        let start = crate::agents::start_line(d, &with(crate::agents::user_args(agent, cx)));
                        resume.and_then(|id| crate::agents::resume_line(&start, agent, id)).unwrap_or(start)
                    },
                    Some(d) => crate::agents::plain_line(d, &with(crate::agents::user_args(agent, cx))),
                    None => agent.to_string(),
                };
                (crate::platform::shell_command_args(&line), crate::agents::agent_short_name(agent).into())
            },
            TabKind::Agent(agent) => {
                // Run through an interactive login shell so PATH from rc files
                // applies: its descriptor's command and args (a user file may
                // change them), the user's own arguments, the hook settings.
                let registry = tern_agent::registry();
                let Some(d) = registry.get(agent.as_str()) else { unreachable!("Claude is built in") };
                let claude = crate::agents::start_line(d, &with(window_state::claude_args()));
                // A conversation that can't be resumed (deleted, ...) ends
                // Claude at once: the tab then starts a new one (see
                // `on_terminal_event`), not on every failed exit.
                // One moved to the background (`/bg`) is attached to instead.
                let bg = resume.and_then(|id| claude_bg_job(&accounts::claude_dir(account)?.join("sessions"), id));
                let claude = match (bg, resume) {
                    (Some(job), _) => format!("{} attach {}", d.command, shell_quote(&job)),
                    (None, Some(id)) => crate::agents::resume_line(&claude, agent, id).unwrap_or(claude),
                    (None, None) => claude,
                };
                (crate::platform::shell_command_args(&claude), "claude".into())
            },
        };
        (
            SpawnConfig {
                program: Some(shell),
                args,
                cwd: Some(self.root.clone()),
                env,
                size: TermSize { cols: 120, rows: 40, cell_width: 8, cell_height: 16 },
                scrollback: 10_000,
            },
            title,
        )
    }

    /// A new tab of `kind`. A Claude one runs as the active account, or
    /// asks which when several are.
    fn add_tab(&mut self, kind: TabKind, window: &mut Window, cx: &mut Context<Self>) {
        // `agents.open_as_chat`: an agent with a chat opens as one.
        if let TabKind::Agent(agent) = &kind
            && chats(&kind)
            && cx.try_global::<crate::settings::AgentsConfig>().is_some_and(|c| c.open_as_chat)
        {
            return self.new_agent_chat(agent.clone(), window, cx);
        }
        self.add_term_tab(kind, window, cx);
    }

    /// A new terminal tab of `kind`, whatever `agents.open_as_chat` says.
    fn add_term_tab(&mut self, kind: TabKind, window: &mut Window, cx: &mut Context<Self>) {
        // Only Claude has accounts.
        if !kind.is_claude() {
            return self.add_term(kind, None, None, None, accounts::DEFAULT, window, cx);
        }
        let active: Vec<String> = accounts::store(cx).read(cx).active().iter().map(|a| a.id.clone()).collect();
        match active.as_slice() {
            [one] => self.add_term(kind, None, None, None, one, window, cx),
            _ => {
                let then: PickThen = Rc::new(|this, id, window, cx| this.new_claude_tab_as(id, window, cx));
                self.pick_account("New Claude Tab As".into(), SharedString::default(), None, then, window, cx)
            },
        }
    }

    /// Turns off account `id`, which the shown Claude tab runs as, once the
    /// user picked the account the tab switches to.
    fn turn_off_account(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = accounts::store(cx).read(cx).name(&id);
        let off = id.clone();
        let then: PickThen = Rc::new(move |this, to, window, cx| {
            this.switch_account(to, window, cx);
            accounts::store(cx).update(cx, |a, cx| a.set_active(&off, false, cx));
        });
        let note = format!("This tab runs as {name}: pick the account it switches to");
        self.pick_account(format!("Turn Off {name}").into(), note.into(), Some(id), then, window, cx);
    }

    /// A new Claude chat, running as the active account or as the one the
    /// user picks when several are.
    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active: Vec<String> = accounts::store(cx).read(cx).active().iter().map(|a| a.id.clone()).collect();
        match active.as_slice() {
            [one] => self.add_chat(&AgentId::new(tern_agent::CLAUDE), &one.clone(), None, None, window, cx),
            _ => {
                let then: PickThen =
                    Rc::new(|this, id, window, cx| this.add_chat(&AgentId::new(tern_agent::CLAUDE), id, None, None, window, cx));
                self.pick_account("New Claude Chat As".into(), SharedString::default(), None, then, window, cx)
            },
        }
    }

    /// A chat with `agent`: Claude's asks which account.
    fn new_agent_chat(&mut self, agent: AgentId, window: &mut Window, cx: &mut Context<Self>) {
        if agent.is(tern_agent::CLAUDE) {
            return self.new_chat(window, cx);
        }
        let account = accounts::store(cx).read(cx).active().first().map(|a| a.id.clone()).unwrap_or_default();
        self.add_chat(&agent, &account, None, None, window, cx);
    }

    /// A chat tab with `agent` running as `account`: conversation
    /// `session`, or a new one; attached to the daemon's chat `mux` when it
    /// still runs. Nothing when the agent has no chat driver.
    fn add_chat(
        &mut self,
        agent: &AgentId,
        account: &str,
        session: Option<String>,
        mux: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_chat_view(agent, account, session, mux, window, cx);
    }

    /// [`Self::add_chat`], giving its view.
    fn add_chat_view(
        &mut self,
        agent: &AgentId,
        account: &str,
        session: Option<String>,
        mux: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ChatView>> {
        let Some(driver) = tern_chat::chat_driver(agent.as_str()) else {
            log::warn!("chat: {agent} has no chat driver");
            return None;
        };
        let (account, _) = claude_env(account, cx);
        let account = account.to_owned();
        let root = self.root.clone();
        let connector = self.services.mux.clone();
        let view = cx.new(|cx| ChatView::new(driver, root, account, session, mux, connector, window, cx));
        // The floating workspace is no project: its chats stay in it.
        let floating = self.floating;
        view.update(cx, |v, _| v.set_movable(!floating));
        let sub = cx.subscribe_in(&view, window, Self::on_chat_event);
        let ix = self.push_tab(CenterTab::Chat { view: view.clone(), muted: false, works: WorksIn::default(), _sub: sub });
        self.activate(ix, window, cx);
        Some(view)
    }

    /// What the usage bar, or a chat's, asks.
    fn on_usage(&mut self, ev: &UsageEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            UsageEvent::UseHere(id) => self.switch_account(id, window, cx),
            UsageEvent::NewTab(id) => self.new_claude_tab_as(id, window, cx),
            UsageEvent::SignIn(id) => self.sign_in_account(id, window, cx),
            UsageEvent::Add => self.add_account(window, cx),
            UsageEvent::Rename(id) => self.rename_account(id.clone(), window, cx),
            UsageEvent::Remove(id) => self.confirm_remove_account(id.clone(), window, cx),
            UsageEvent::TurnOff(id) => self.turn_off_account(id.clone(), window, cx),
            UsageEvent::Context(ContextAsk::Guard(guard)) => self.set_guard(*guard, cx),
            UsageEvent::Context(ContextAsk::HandOff) => self.hand_off(cx),
            UsageEvent::Context(ContextAsk::Resume) => self.resume_handoff(cx),
        }
    }

    /// What a chat tab's view tells: its title, conversation, status, ...
    fn on_chat_event(&mut self, view: &Entity<ChatView>, ev: &ChatEvent, window: &mut Window, cx: &mut Context<Self>) {
        let this = self;
        match ev {
            ChatEvent::Title => cx.notify(),
            ChatEvent::Usage(ev) => this.on_usage(ev, window, cx),
            ChatEvent::OpenFile(path) => this.open_file(path.clone(), true, window, cx),
            ChatEvent::OpenChange(path) => this.open_change(path.clone(), window, cx),
            // Another agent for it: a chat of that one takes its place.
            ChatEvent::Draft(DraftAsk::Agent(agent, model)) => {
                let account = view.read(cx).account().to_owned();
                let draft = view.update(cx, |v, cx| v.take_draft(window, cx));
                let old = view.entity_id();
                this.drop_tab(old, window, cx);
                this.add_draft(agent, &account, draft.with(agent.clone(), model.clone()), window, cx);
            },
            ChatEvent::Draft(ask) => cx.emit(WorkspaceEvent::Draft { chat: view.clone(), ask: ask.clone() }),
            // `/fork`, `/side`: a chat of its own on a copy of the conversation.
            // T3 Code's side chat "Add to chat": the main chat gets it as a
            // chip on its next message (opened again when it was closed).
            ChatEvent::OpenSession { agent, id } => this.open_saved_session(agent, id, true, window, cx),
            ChatEvent::AddToChat { parent, id, title } => {
                let open = this.tabs.iter().position(|t| matches!(t, CenterTab::Chat { view: v, .. } if v.read(cx).session() == parent));
                let main = match open {
                    Some(ix) => {
                        this.activate(ix, window, cx);
                        match &this.tabs[ix] {
                            CenterTab::Chat { view, .. } => Some(view.clone()),
                            _ => None,
                        }
                    },
                    None => {
                        let agent = crate::chat_read::find(parent).map_or_else(|| view.read(cx).agent(), |(a, _)| a);
                        let account = view.read(cx).account().to_owned();
                        this.add_chat_view(&agent, &account, Some(parent.clone()), None, window, cx)
                    },
                };
                match main {
                    Some(main) => main.update(cx, |v, cx| v.attach_chat(id, title, window, cx)),
                    None => window.push_notification("The main chat of this side chat is gone.", cx),
                }
            },
            ChatEvent::Fork { fork, at, then } => {
                let (agent, account) = (view.read(cx).agent(), view.read(cx).account().to_owned());
                if let Some(new) = this.add_chat_view(&agent, &account, None, None, window, cx) {
                    new.update(cx, |v, cx| v.begin_fork(fork.clone(), *at, then.clone(), window, cx));
                }
            },
            // Attached (maybe to a new daemon): its id goes into the saved
            // session, and the daemon keeps its mute and its limit.
            ChatEvent::Chat => {
                if let Some(id) = view.read(cx).chat_id() {
                    if this.tabs.iter().any(|t| matches!(t, CenterTab::Chat { view: v, muted: true, .. } if v == view)) {
                        this.services.mux.set_muted(id, true);
                    }
                    let guard = view.read(cx).guard();
                    this.services.mux.set_context_guard(id, guard.sent_limit(), guard.auto_switch);
                    match view.update(cx, |v, _| v.take_waiting()) {
                        Some(Waiting::HandOff) => this.chat_hand_off(view, id, cx),
                        Some(Waiting::Resume) => this.chat_resume(view, id, cx),
                        None => {},
                    }
                }
                cx.emit(WorkspaceEvent::TabsChanged);
                cx.notify();
            },
            ChatEvent::Context | ChatEvent::Background => cx.notify(),
            ChatEvent::Work { cwd, paths } => {
                if let Some(ix) = this.tabs.iter().position(|t| t.entity_id() == view.entity_id()) {
                    this.follow_work(ix, cwd.as_ref(), paths, window, cx);
                }
            },
            ChatEvent::Conversation => {
                cx.emit(WorkspaceEvent::TabsChanged);
                cx.notify();
            },
            ChatEvent::Status => {
                let status = view.read(cx).status();
                this.was_active(view.entity_id(), status, cx);
                if status == ActivityStatus::Done {
                    this.turn_ended(view.entity_id(), cx);
                }
                // A snoozed thread's finished turns are no news.
                let asleep = status == ActivityStatus::Done && this.is_snoozed(view.entity_id());
                if !asleep {
                    crate::dock_badge::status_changed(view, status, window, cx);
                }
                crate::caffeine::settle(cx);
                // Finished or waiting out of sight: say so, titled by its task.
                let muted = this.tabs.iter().any(|t| matches!(t, CenterTab::Chat { view: v, muted: true, .. } if v == view));
                if !muted && !asleep && (!window.is_window_active() || !this.tab_shown(view.entity_id())) {
                    let name = crate::agents::agent_short_name(&view.read(cx).agent());
                    let task = tern_term::status::task_name(view.read(cx).title(), &format!("{name} Chat"));
                    if let Some((title, body)) = tern_term::status::status_notification(status, &name, task.as_deref()) {
                        notify_system(&title, &body, cx);
                    }
                }
                cx.notify();
            },
        }
    }

    /// A new Claude tab running as `account`.
    pub fn new_claude_tab_as(&mut self, account: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.add_term(TabKind::claude(), None, None, None, account, window, cx);
    }

    /// A tab that signs account `account` in: Claude Code's `auth login`, run
    /// with the account's folder. Its usage is read again when it ends.
    fn sign_in_account(&mut self, account: &str, window: &mut Window, cx: &mut Context<Self>) {
        let account = if accounts::listed(account, cx) { account.to_owned() } else { accounts::DEFAULT.to_owned() };
        let registry = tern_agent::registry();
        let Some(claude) = registry.get(tern_agent::CLAUDE) else { return };
        let (mut cfg, _) = self.spawn_config(&TabKind::Shell, None, &account, "", cx);
        cfg.args = crate::platform::shell_command_args(&format!("{} auth login", claude.command));
        let title = format!("Sign In · {}", accounts::store(cx).read(cx).name(&account));
        let (config, connector) = (self.services.terminal.clone(), self.services.mux.clone());
        let view = cx.new(|cx| TerminalView::new(cfg, false, None, title.clone(), config, connector, cx));
        let sub = cx.subscribe_in(&view, window, Self::on_terminal_event);
        let tab = TermTab {
            view,
            rename: Some(title.into()),
            kind: TabKind::Shell,
            token: None,
            session: None,
            account,
            resuming: false,
            notified: None,
            rang: false,
            muted: false,
            follows: None,
            context: None,
            guard: Default::default(),
            handoff: Default::default(),
            recent: Default::default(),
            recent_read: None,
            transcript: None,
            task: Default::default(),
            works: WorksIn::default(),
            signs_in: true,
            _subs: vec![sub],
        };
        let ix = self.push_tab(CenterTab::Term(Box::new(tab)));
        self.activate(ix, window, cx);
    }

    /// Ask for an active account but `except`, titled `title` with `note`
    /// under the list: click one, or type its number; `then` gets it.
    fn pick_account(
        &mut self,
        title: SharedString,
        note: SharedString,
        except: Option<String>,
        then: PickThen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = accounts::store(cx).read(cx);
        let ids: Vec<(String, String)> =
            store.active().iter().filter(|a| except.as_deref() != Some(a.id.as_str())).map(|a| (a.id.clone(), store.name(&a.id))).collect();
        let store = crate::usage::store(cx);
        // Key, name, email, usage.
        let rows: Rc<Vec<[String; 4]>> = Rc::new(
            ids.iter()
                .enumerate()
                .map(|(i, (id, name))| {
                    let summary = store.update(cx, |s, _| crate::usage_view::summary(s.get(id)));
                    let key = if i < 9 { (i + 1).to_string() } else { String::new() };
                    // The email, unless it is the name already.
                    [key, name.clone(), accounts::email(id).filter(|e| e != name).unwrap_or_default(), summary]
                })
                .collect(),
        );
        let ids: Rc<Vec<String>> = Rc::new(ids.into_iter().map(|(id, _)| id).collect());
        let ws = cx.entity().downgrade();
        let focus = cx.focus_handle();
        let first = std::cell::Cell::new(true);
        let pick = Rc::new(move |ws: &WeakEntity<Self>, id: &str, window: &mut Window, cx: &mut App| {
            window.close_dialog(cx);
            let _ = ws.update(cx, |this, cx| then(this, id, window, cx));
        });
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                focus.focus(window, cx);
            }
            let footer = template::render(
                "dialog.pick_account.footer",
                template::Scope::new("pick-account"),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            let (rows, ids, ws, focus, pick) = (rows.clone(), ids.clone(), ws.clone(), focus.clone(), pick.clone());
            let note = note.clone();
            dialog.w(style::dialog_width(false, cx)).title(title.clone()).footer(footer).content(move |c, _, cx| {
                let rows = rows
                    .iter()
                    .map(|[key, name, email, usage]| {
                        template::Scope::default()
                            .var("key", key.as_str())
                            .var("name", name.as_str())
                            .var("detail", email.as_str())
                            .var("usage", usage.as_str())
                    })
                    .collect();
                let scope = template::Scope::new("pick-account").var("note", note.clone()).list("accounts", rows);
                let body = template::render(
                    "dialog.pick_account",
                    scope,
                    &mut |n, ix, f| match (n, f) {
                        ("body", Framed::Box(d)) => {
                            let (ids, ws, pick) = (ids.clone(), ws.clone(), pick.clone());
                            d.track_focus(&focus)
                                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                                    // A bare digit: a chord is a shortcut.
                                    if ev.keystroke.modifiers.modified() {
                                        return;
                                    }
                                    let n = ev.keystroke.key.parse::<usize>().ok().filter(|n| *n >= 1);
                                    if let Some(id) = n.and_then(|n| ids.get(n - 1)) {
                                        pick(&ws, id, window, cx);
                                    }
                                })
                                .into_any_element()
                        },
                        ("account", Framed::Box(d)) => {
                            let ix = ix.unwrap_or_default();
                            let Some(id) = ids.get(ix).cloned() else { return d.into_any_element() };
                            let (ws, pick) = (ws.clone(), pick.clone());
                            d.id(("pick-account", ix))
                                .cursor_pointer()
                                .on_click(move |_, window, cx| pick(&ws, &id, window, cx))
                                .into_any_element()
                        },
                        (_, f) => f.into_any_element(),
                    },
                    cx,
                );
                c.child(body)
            })
        });
    }

    /// Runs the shown Claude tab as account `id` instead: its `claude`
    /// ends and a new one starts, where `/resume` finds the conversation
    /// (the accounts share them).
    fn switch_account(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(CenterTab::Term(t)) = self.tabs.get_mut(self.active) else { return };
        if !t.kind.is_claude() || t.account == id {
            return;
        }
        t.account = id.to_owned();
        t.token = None;
        t.session = None;
        t.resuming = false;
        let view = t.view.clone();
        let (cfg, _) = self.spawn_config(&TabKind::claude(), None, id, "", cx);
        view.update(cx, |v, cx| {
            v.set_spawn_config(cfg);
            v.set_hook(true);
            v.start(cx);
        });
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
        self.focus_active(window, cx);
    }

    /// Ask for a name, add an account by it and open a Claude tab running
    /// as it, where `/login` signs it in.
    fn add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let apply = |this: &mut Self, name: &str, window: &mut Window, cx: &mut Context<Self>| {
            this._rename = None;
            window.close_dialog(cx);
            match accounts::store(cx).update(cx, |a, cx| a.add(name, cx)) {
                Ok(id) => this.new_claude_tab_as(&id, window, cx),
                Err(e) => {
                    log::error!("accounts: add: {e}");
                    this.focus_active(window, cx);
                },
            }
        };
        self.ask_name("Add Claude Account", SharedString::default(), Rc::new(apply), window, cx);
    }

    /// Ask for account `id`'s new name.
    fn rename_account(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = accounts::store(cx).read(cx).name(&id);
        let apply = move |this: &mut Self, name: &str, window: &mut Window, cx: &mut Context<Self>| {
            accounts::store(cx).update(cx, |a, cx| a.rename(&id, name, cx));
            this._rename = None;
            window.close_dialog(cx);
            this.focus_active(window, cx);
        };
        self.ask_name("Rename Account", current.into(), Rc::new(apply), window, cx);
    }

    /// Ask before removing account `id`.
    fn confirm_remove_account(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = accounts::store(cx).read(cx).name(&id);
        window.open_dialog(cx, move |dialog, _, cx| {
            let footer = template::render(
                "dialog.remove_account.footer",
                template::Scope::new("remove-account"),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let id = id.clone();
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            accounts::store(cx).update(cx, |a, cx| a.remove(&id, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            let name = name.clone();
            dialog
                .w(style::dialog_width(false, cx))
                .title("Remove Claude Account")
                .content(move |c, _, cx| {
                    let scope = template::Scope::new("remove-account").var("name", name.clone());
                    c.child(template::render_plain("dialog.remove_account", scope, cx))
                })
                .footer(footer)
        });
    }

    /// A new terminal tab named `rename`: background session `mux` when it
    /// still runs, else a new program (a Claude one resumes `session`).
    #[allow(clippy::too_many_arguments)]
    fn add_term(
        &mut self,
        kind: TabKind,
        rename: Option<String>,
        session: Option<String>,
        mux: Option<u64>,
        account: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = self.push_term(kind, rename, session, mux, account, "", window, cx);
        self.activate(ix, window, cx);
    }

    /// A terminal tab as [`Self::add_term`] adds it, not shown yet: its index.
    #[allow(clippy::too_many_arguments)]
    fn push_term(
        &mut self,
        kind: TabKind,
        rename: Option<String>,
        session: Option<String>,
        mux: Option<u64>,
        account: &str,
        args: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        // Known once the daemon answers (`TerminalEvent::Ready`).
        let token = None;
        let (cfg, title) = self.spawn_config(&kind, session.as_deref(), account, args, cx);
        let config = self.services.terminal.clone();
        let connector = self.services.mux.clone();
        let hook = kind.has(Capability::Status);
        let agent = kind.agent().map(ToString::to_string);
        let view = cx.new(|cx| {
            let mut view = TerminalView::new(cfg, hook, mux, title, config, connector, cx);
            view.set_hook_agent(agent);
            view
        });
        let sub = cx.subscribe_in(&view, window, Self::on_terminal_event);
        let rename = rename.map(Into::into);
        // Set again at each start (`Ready`): only a `--resume` it starts,
        // not a running Claude it reattaches to, says something by exiting
        // at once.
        let resuming = session.is_some();
        // A conversation it resumes shows its latest words at once, not only
        // after its next hook.
        let recent_read = session.as_deref().zip(kind.agent()).and_then(|(id, agent)| {
            let config =
                if agent.as_str() == tern_agent::CODEX { tern_chat::codex::rollout::codex_home() } else { accounts::claude_dir(account)? };
            let path = tern_chat::sessions::transcript_path(agent.as_str(), &config, &self.root, id)?;
            Some(Self::read_recent(agent.clone(), view.entity_id(), path, Some(self.root.clone()), cx))
        });
        let account = account.to_owned();
        let tab = TermTab {
            view,
            rename,
            kind,
            token,
            session,
            account,
            resuming,
            notified: None,
            rang: false,
            muted: false,
            follows: None,
            context: None,
            guard: crate::agents::ContextGuard::new_tab(cx),
            handoff: Default::default(),
            recent: Default::default(),
            recent_read,
            transcript: None,
            task: Default::default(),
            works: WorksIn::default(),
            signs_in: false,
            _subs: vec![sub],
        };
        self.push_tab(CenterTab::Term(Box::new(tab)))
    }

    /// The shells the agents in this workspace's terminals run commands in,
    /// oldest first.
    fn shell_rows(&self, cx: &App) -> Vec<ShellRow> {
        let mut rows = vec![];
        for (i, t) in self.tabs.iter().enumerate() {
            let Some(term) = t.term() else { continue };
            let v = term.view.read(cx);
            let Some(agent) = v.agent().filter(|_| !v.shells().is_empty()) else { continue };
            let agent = crate::agents::display_name(&self.tab_info(i, cx).0, &agent);
            rows.extend(v.shells().iter().map(|s| ShellRow { tab: t.entity_id(), agent: agent.clone(), shell: s.clone() }));
        }
        rows.sort_by_key(|r| (r.shell.started, r.shell.pid));
        rows
    }

    /// Show service `row`'s terminal: the tab showing it, else a new one.
    fn open_service(&mut self, row: &ServiceRow, window: &mut Window, cx: &mut Context<Self>) {
        self.show_session(row.id, row.spec.name.clone(), window, cx);
    }

    /// Show the terminal of the daemon's session `id`: the tab showing it,
    /// else a new one called `name`.
    fn show_session(&mut self, id: u64, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.mux_ids(cx).iter().position(|i| *i == Some(id)) {
            return self.activate(ix, window, cx);
        }
        self.add_term(TabKind::Shell, Some(name), None, Some(id), accounts::DEFAULT, window, cx);
    }

    /// Show what shell `row` runs: a tab following its output file (the
    /// one already open, else a new one), or its agent's tab when its
    /// output goes to no file.
    fn open_shell(&mut self, row: &ShellRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(output) = row.shell.output.clone() else {
            return self.show_tab(row.tab, window, cx);
        };
        if let Some(ix) = self.tabs.iter().position(|t| t.term().is_some_and(|t| t.follows.as_ref() == Some(&output))) {
            return self.activate(ix, window, cx);
        }
        let (mut cfg, _) = self.spawn_config(&TabKind::Shell, None, accounts::DEFAULT, "", cx);
        // From its start, and on past the shell's end. Run directly, not
        // through a shell: the path is whatever the agent's shell opened.
        let Some(path) = output.to_str() else { return self.show_tab(row.tab, window, cx) };
        cfg.program = Some("/usr/bin/tail".to_owned());
        cfg.args = ["-n", "+1", "-F", "--", path].map(str::to_owned).to_vec();
        let title = crate::shells_view::first_line(&row.shell.command);
        let (config, connector) = (self.services.terminal.clone(), self.services.mux.clone());
        let view = cx.new(|cx| TerminalView::new(cfg, false, None, title.clone(), config, connector, cx));
        let sub = cx.subscribe_in(&view, window, Self::on_terminal_event);
        let tab = TermTab {
            view,
            rename: Some(title.into()),
            kind: TabKind::Shell,
            token: None,
            session: None,
            account: accounts::DEFAULT.into(),
            resuming: false,
            notified: None,
            rang: false,
            muted: false,
            follows: Some(output),
            context: None,
            guard: Default::default(),
            handoff: Default::default(),
            recent: Default::default(),
            recent_read: None,
            transcript: None,
            task: Default::default(),
            works: WorksIn::default(),
            signs_in: false,
            _subs: vec![sub],
        };
        let ix = self.push_tab(CenterTab::Term(Box::new(tab)));
        self.activate(ix, window, cx);
    }

    /// A tab for background chat `c` that no tab shows, attached to it.
    pub fn adopt_chat(&mut self, c: &tern_mux::proto::ChatInfo, window: &mut Window, cx: &mut Context<Self>) {
        let account = if c.account.is_empty() { accounts::DEFAULT } else { c.account.as_str() };
        let session = (!c.session.is_empty()).then(|| c.session.clone());
        self.add_chat(&c.agent_id(), account, session, Some(c.id), window, cx);
    }

    /// A tab for background session `s` that no tab shows. A Claude one
    /// runs as the account its `claude` does, and resumes its conversation
    /// if it has to start again.
    pub fn adopt_session(&mut self, s: &tern_mux::proto::SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        if s.agent_id().is_some_and(|a| a.is(tern_agent::CLAUDE)) {
            let ids: Vec<String> = accounts::store(cx).read(cx).list.iter().map(|a| a.id.clone()).collect();
            let account = s
                .agent_session_id()
                .and_then(|session| {
                    ids.into_iter()
                        .find(|id| accounts::claude_dir(id).is_some_and(|d| !live_session_files(&d.join("sessions"), session).is_empty()))
                })
                .unwrap_or_else(|| accounts::DEFAULT.into());
            // Claude names its tab itself.
            self.add_term(TabKind::claude(), None, s.agent_session_id().map(str::to_owned), Some(s.id), &account, window, cx);
        } else {
            self.add_term(TabKind::Shell, s.title.clone(), None, Some(s.id), accounts::DEFAULT, window, cx);
        }
    }

    /// Each tab's background session id (`None` for other tabs), by index.
    pub fn mux_ids(&self, cx: &App) -> Vec<Option<u64>> {
        self.tabs.iter().map(|t| t.mux_id(cx)).collect()
    }

    /// Make tab `ix` the active one.
    pub fn show_tab_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(ix, window, cx);
    }

    /// Create a scratch file of type `ext` and open it.
    fn new_scratch(&mut self, ext: &str, window: &mut Window, cx: &mut Context<Self>) {
        match scratch::create(&scratch::dir(), ext) {
            Ok(path) => self.open_scratch(path, window, cx),
            Err(e) => notify_system("Cannot create scratch file", &e.to_string(), cx),
        }
    }

    /// Open a scratch file in a tab, or switch to the tab already showing it.
    fn open_scratch(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.tabs.iter().position(|t| matches!(t, CenterTab::Scratch { view, .. } if view.read(cx).path() == path));
        if let Some(ix) = existing {
            return self.activate(ix, window, cx);
        }
        let view = cx.new(|cx| Scratch::open(path, window, cx));
        let sub = cx.observe(&view, |_, _, cx| cx.notify());
        let ix = self.push_tab(CenterTab::Scratch { view, _sub: sub });
        self.activate(ix, window, cx);
    }

    /// Ask before deleting scratch file `path`.
    fn confirm_delete_scratch(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ws = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let footer = template::render(
                "dialog.delete_scratch.footer",
                template::Scope::new("delete-scratch"),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let (ws, path) = (ws.clone(), path.clone());
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = ws.update(cx, |this, cx| this.delete_scratch(&path, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            let name = name.clone();
            dialog
                .w(style::dialog_width(false, cx))
                .title("Delete Scratch File")
                .content(move |c, _, cx| {
                    let scope = template::Scope::new("delete-scratch").var("name", name.clone());
                    c.child(template::render_plain("dialog.delete_scratch", scope, cx))
                })
                .footer(footer)
        });
    }

    /// Close the tab showing scratch `path` (if any), then delete the file.
    fn delete_scratch(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.tabs.iter().position(|t| matches!(t, CenterTab::Scratch { view, .. } if view.read(cx).path() == path));
        if let Some(ix) = open {
            self.close_tab(ix, window, cx);
        }
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            window.push_notification(format!("Delete failed: {e}"), cx);
        }
        self.scratches.update(cx, |s, cx| s.refresh(cx));
    }

    /// What closing tab `ix` would end: an agent's turn in progress, in a
    /// terminal or a chat (an idle conversation resumes at the next launch),
    /// a chat's subagents or background commands, or a program a shell runs
    /// (not the `tail` following an agent's shell: it opens again).
    fn running_in(&self, ix: usize, cx: &App) -> Option<String> {
        if let Some(CenterTab::Chat { view, .. }) = self.tabs.get(ix) {
            return chat_running(view.read(cx));
        }
        let t = self.tabs.get(ix)?.term()?;
        // Closing a service's tab leaves it running.
        if t.follows.is_some() || self.shows_service(t, cx) {
            return None;
        }
        let v = t.view.read(cx);
        match &t.kind {
            TabKind::Agent(agent) => {
                let registry = tern_agent::registry();
                let name = registry.get(agent.as_str()).map_or_else(|| agent.to_string(), |d| d.short_name.clone());
                matches!(v.status(), ActivityStatus::Working | ActivityStatus::Blocked).then(|| format!("{name}, mid-turn"))
            },
            TabKind::Shell => v.foreground_job(),
        }
    }

    /// Whether `t` shows a service's terminal (see [`ServicesView`]).
    fn shows_service(&self, t: &TermTab, cx: &App) -> bool {
        t.view.read(cx).mux_id().is_some_and(|id| self.services_view.read(cx).is_service(id))
    }

    /// Everything closing this workspace would end (see `running_in`).
    pub fn running(&self, cx: &App) -> Vec<String> {
        (0..self.tabs.len()).filter_map(|i| self.running_in(i, cx)).collect()
    }

    /// Close tab `ix`, asking first when that ends a running program.
    fn request_close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.tabs.get(ix).map(CenterTab::entity_id) else { return };
        if self.is_lone_draft(ix, cx) {
            return;
        }
        match self.running_in(ix, cx) {
            None => self.close_tab(ix, window, cx),
            Some(job) => confirm_close(vec![job], "this tab", window, cx, move |this: &mut Self, window, cx| {
                if let Some(ix) = this.tabs.iter().position(|t| t.entity_id() == id) {
                    this.close_tab(ix, window, cx);
                }
            }),
        }
    }

    /// Whether tab `ix` is a Claude terminal or chat, which can show its
    /// conversation the other way: `Some(to_chat)`.
    fn agent_view_switch(&self, ix: usize) -> Option<bool> {
        match self.tabs.get(ix)? {
            CenterTab::Term(t) if chats(&t.kind) => Some(true),
            CenterTab::Chat { .. } => Some(false),
            _ => None,
        }
    }

    /// Show tab `ix`'s Claude conversation the other way, in its place: a
    /// terminal's as a chat, a chat's in a terminal (resumed there). Its
    /// program ends first, so two never write the conversation.
    fn switch_agent_view(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(to_chat) = self.agent_view_switch(ix) else { return };
        let (agent, status, session, account) = match &self.tabs[ix] {
            CenterTab::Term(t) => {
                let Some(agent) = t.kind.agent().cloned() else { return };
                (agent, t.view.read(cx).status(), t.session.clone(), t.account.clone())
            },
            CenterTab::Chat { view, .. } => {
                let v = view.read(cx);
                (v.agent(), v.status(), Some(v.session().to_owned()).filter(|s| !s.is_empty()), v.account().to_owned())
            },
            _ => return,
        };
        let bg = to_chat
            && session
                .as_deref()
                .is_some_and(|s| accounts::claude_dir(&account).is_some_and(|d| claude_bg_job(&d.join("sessions"), s).is_some()));
        if let Some(why) = switch_blocker(status, session.as_deref(), bg, to_chat) {
            window.push_notification(why, cx);
            return;
        }
        let muted = self.tabs[ix].muted();
        let works = self.tabs[ix].works().cloned().unwrap_or_default();
        // Its limit and its handoff go along; a handoff asked for ends with
        // the program.
        let (guard, handoff) = match &self.tabs[ix] {
            CenterTab::Term(t) => (t.guard, t.handoff.clone()),
            CenterTab::Chat { view, .. } => (view.read(cx).guard(), view.read(cx).handoff().clone()),
            _ => return,
        };
        let handoff = if matches!(handoff, crate::agents::Handoff::Written(_)) { handoff } else { Default::default() };
        match &self.tabs[ix] {
            CenterTab::Term(t) => t.view.update(cx, |v, _| v.close()),
            CenterTab::Chat { view, .. } => view.update(cx, |v, _| v.close()),
            _ => {},
        }
        // Made in the old tab's pane, then put in its place.
        self.focused = self.pane_of(ix);
        // A chat is only offered for an agent with a chat driver
        // (`agent_view_switch`): the new tab is the last one.
        let before = self.tabs.len();
        if to_chat {
            self.add_chat(&agent, &account, session, None, window, cx);
        } else {
            self.add_term(TabKind::Agent(agent), None, session, None, &account, window, cx);
        }
        if self.tabs.len() == before {
            return;
        }
        let Some(mut new) = self.tabs.pop() else { return };
        if let Some(w) = new.works_mut() {
            *w = works;
        }
        match &mut new {
            CenterTab::Term(t) => (t.muted, t.guard, t.handoff) = (muted, guard, handoff),
            CenterTab::Chat { view, muted: m, .. } => {
                *m = muted;
                view.update(cx, |v, _| {
                    v.set_guard(guard);
                    v.set_handoff(handoff);
                });
            },
            _ => {},
        }
        self.replace_tab(ix, new);
        self.sync_panes();
        self.activate(ix, window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Put `new` in tab `ix`'s place: its pane, its group and what is kept of it.
    fn replace_tab(&mut self, ix: usize, new: CenterTab) {
        let (old_id, new_id) = (self.tabs[ix].entity_id(), new.entity_id());
        self.tabs[ix] = new;
        if self.pinned.remove(&old_id) {
            self.pinned.insert(new_id);
        }
        if self.settled.remove(&old_id) {
            self.settled.insert(new_id);
        }
        if let Some(until) = self.snoozed.remove(&old_id) {
            self.snoozed.insert(new_id, until);
        }
        if let Some(at) = self.last_active.remove(&old_id) {
            self.last_active.insert(new_id, at);
        }
        if let Some(rank) = self.ranks.remove(&old_id) {
            self.ranks.insert(new_id, rank);
        }
        self.tab_pane.remove(&new_id);
        if let Some(pane) = self.tab_pane.remove(&old_id) {
            self.tab_pane.insert(new_id, pane);
        }
        if let Some(group) = self.tab_group.remove(&old_id) {
            self.tab_group.insert(new_id, group);
        }
        for shown in self.pane_active.values_mut() {
            if *shown == old_id {
                *shown = new_id;
            }
        }
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let pane = self.pane_of(ix);
        let active_id = self.tabs.get(self.active).map(CenterTab::entity_id);
        let tab = self.tabs.remove(ix);
        let id = tab.entity_id();
        self.tab_group.remove(&id);
        self.tab_pane.remove(&id);
        self.prune_groups();
        self.prune_worktree_changes();
        if let CenterTab::Scratch { view, .. } = &tab {
            view.update(cx, |s, cx| s.close(cx));
        }
        if let CenterTab::Chat { view, .. } = &tab {
            view.update(cx, |v, _| v.close());
        }
        if let Some(t) = tab.term() {
            // A service's terminal runs on: its tab only lets go of it.
            if !self.shows_service(t, cx) {
                t.view.update(cx, |v, _| v.close());
            }
        }
        if self.tabs.is_empty() {
            cx.emit(WorkspaceEvent::TabsChanged);
            cx.notify();
            return;
        }
        // Its pane shows its next tab (else the one before); a pane left
        // without tabs closes.
        let next = (ix..self.tabs.len()).chain((0..ix).rev()).find(|&i| self.pane_of(i) == pane && !self.hidden(i));
        let next = next.or_else(|| (0..self.tabs.len()).find(|&i| self.pane_of(i) == pane));
        if self.pane_active.get(&pane) == Some(&id)
            && let Some(n) = next
        {
            self.pane_active.insert(pane, self.tabs[n].entity_id());
        }
        self.active = match active_id.filter(|a| *a != id).and_then(|a| self.tabs.iter().position(|t| t.entity_id() == a)) {
            Some(i) => i,
            None => next.unwrap_or(0),
        };
        self.drop_if_empty(pane);
        self.sync_panes();
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Move the tab showing entity `id` to slot `to`, into group `join` (or
    /// out of any), keeping it active.
    fn move_tab(&mut self, id: EntityId, to: usize, join: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|t| t.entity_id() == id) else { return };
        let to = to.min(self.tabs.len() - 1);
        // The pane of the tab (or group) it is dropped on.
        let old = self.pane_of(from);
        let pane = match join.and_then(|g| self.group_tabs(g)) {
            Some(r) => self.pane_of(r.start),
            None => self.pane_of(to),
        };
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        match join.filter(|&g| self.group(g).is_some()) {
            Some(g) => self.tab_group.insert(id, g),
            None => self.tab_group.remove(&id),
        };
        self.tab_pane.insert(id, pane);
        self.regroup();
        if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == id) {
            self.activate(ix, window, cx);
        }
        if old != pane {
            self.drop_if_empty(old);
        }
    }

    /// Move the tab showing entity `id` to the front of group `g`.
    fn move_tab_to_group(&mut self, id: EntityId, g: u64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(from), Some(r)) = (self.tabs.iter().position(|t| t.entity_id() == id), self.group_tabs(g)) else { return };
        let to = if from < r.start { r.start - 1 } else { r.start };
        self.move_tab(id, to, Some(g), window, cx);
    }

    fn group(&self, id: u64) -> Option<&TabGroup> {
        self.groups.iter().find(|g| g.id == id)
    }

    fn group_mut(&mut self, id: u64) -> Option<&mut TabGroup> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    /// The group tab `ix` is in.
    fn group_of(&self, ix: usize) -> Option<u64> {
        self.tabs.get(ix).and_then(|t| self.tab_group.get(&t.entity_id()).copied())
    }

    /// Group `id`'s tabs (they are next to each other).
    fn group_tabs(&self, id: u64) -> Option<Range<usize>> {
        let first = (0..self.tabs.len()).find(|&i| self.group_of(i) == Some(id))?;
        let last = (0..self.tabs.len()).rfind(|&i| self.group_of(i) == Some(id))?;
        Some(first..last + 1)
    }

    /// Whether tab `ix` is folded away in a collapsed group.
    fn hidden(&self, ix: usize) -> bool {
        self.group_of(ix).and_then(|g| self.group(g)).is_some_and(|g| g.collapsed)
    }

    /// The shown tab of `ix`'s pane closest to it, looking right first.
    fn nearest_visible(&self, ix: usize) -> Option<usize> {
        let pane = self.pane_of(ix);
        (ix..self.tabs.len()).chain((0..ix).rev()).find(|&i| self.pane_of(i) == pane && !self.hidden(i))
    }

    fn expand_group_of(&mut self, ix: usize) {
        if let Some(g) = self.group_of(ix).and_then(|g| self.group_mut(g)) {
            g.collapsed = false;
        }
    }

    /// The bar's slots: group chips and the tabs that show, of every pane.
    #[cfg(debug_assertions)] // the debug control socket
    fn slots(&self) -> Vec<Slot> {
        self.layout.panes().into_iter().flat_map(|p| self.slots_in(p)).collect()
    }

    /// Pane `pane`'s bar slots.
    fn slots_in(&self, pane: PaneId) -> Vec<Slot> {
        let mut out = vec![];
        let mut last = None;
        for i in (0..self.tabs.len()).filter(|&i| self.pane_of(i) == pane) {
            let g = self.group_of(i);
            if let Some(g) = g
                && last != Some(g)
            {
                out.push(Slot::Group(g));
            }
            last = g;
            if !self.hidden(i) {
                out.push(Slot::Tab(i));
            }
        }
        out
    }

    fn add_group(&mut self, name: SharedString, color: usize, collapsed: bool) -> u64 {
        let id = self.next_group;
        self.next_group += 1;
        self.groups.push(TabGroup { id, name, color: color % GROUP_COLORS.len(), collapsed });
        id
    }

    /// Run `f`, then point `active` back at the tab it was on.
    fn keep_active(&mut self, f: impl FnOnce(&mut Self)) {
        let id = self.tabs.get(self.active).map(CenterTab::entity_id);
        f(self);
        if let Some(ix) = id.and_then(|id| self.tabs.iter().position(|t| t.entity_id() == id)) {
            self.active = ix;
        }
    }

    /// Gather each group's tabs where its first tab is, and drop groups
    /// left without tabs.
    fn regroup(&mut self) {
        self.keep_active(|this| {
            let ids: Vec<Option<u64>> = (0..this.tabs.len()).map(|i| this.group_of(i)).collect();
            let mut seen = HashSet::new();
            let mut order = vec![];
            for (i, g) in ids.iter().enumerate() {
                match g {
                    None => order.push(i),
                    Some(g) if seen.insert(*g) => order.extend((i..ids.len()).filter(|&j| ids[j] == Some(*g))),
                    Some(_) => {},
                }
            }
            let mut old: Vec<Option<CenterTab>> = std::mem::take(&mut this.tabs).into_iter().map(Some).collect();
            this.tabs = order.into_iter().filter_map(|i| old[i].take()).collect();
        });
        self.prune_groups();
    }

    /// Forget closed tabs and groups without tabs.
    fn prune_groups(&mut self) {
        let live: HashSet<EntityId> = self.tabs.iter().map(CenterTab::entity_id).collect();
        let groups = &self.groups;
        self.tab_group.retain(|id, g| live.contains(id) && groups.iter().any(|x| x.id == *g));
        let used: HashSet<u64> = self.tab_group.values().copied().collect();
        self.groups.retain(|g| used.contains(&g.id));
    }

    /// Put tab `ix` in group `g`, beside its tabs, or take it out of its
    /// group (it goes right after the group).
    fn set_tab_group(&mut self, ix: usize, g: Option<u64>) {
        let Some(id) = self.tabs.get(ix).map(CenterTab::entity_id) else { return };
        let old = self.pane_of(ix);
        match g {
            Some(g) => {
                if let Some(r) = self.group_tabs(g)
                    && !r.contains(&ix)
                {
                    // A group's tabs share a pane.
                    self.tab_pane.insert(id, self.pane_of(r.start));
                    // The tab goes to the group, not the group to the tab.
                    self.keep_active(|this| {
                        let tab = this.tabs.remove(ix);
                        this.tabs.insert(if ix < r.start { r.end - 1 } else { r.end }, tab);
                    });
                }
                self.tab_group.insert(id, g);
            },
            None => {
                self.tab_group.remove(&id);
            },
        }
        self.regroup();
        self.drop_if_empty(old);
    }

    fn groups_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_panes();
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// A new group holding tab `ix`, in a color no group has yet.
    fn new_group(&mut self, ix: usize) -> u64 {
        let n = GROUP_COLORS.len();
        // Blue first, grey last.
        let color = (1..=n).map(|c| c % n).find(|c| !self.groups.iter().any(|g| g.color == *c)).unwrap_or(self.groups.len() + 1);
        let g = self.add_group(SharedString::default(), color, false);
        self.set_tab_group(ix, Some(g));
        g
    }

    /// Group tab `ix` on its own, then ask for the group's name, as Chrome does.
    fn add_to_new_group(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let g = self.new_group(ix);
        self.groups_changed(cx);
        self.rename_group(g, window, cx);
    }

    fn add_to_group(&mut self, ix: usize, g: u64, cx: &mut Context<Self>) {
        self.set_tab_group(ix, Some(g));
        self.groups_changed(cx);
    }

    fn remove_from_group(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        self.set_tab_group(ix, None);
        self.groups_changed(cx);
    }

    /// Collapse group `g` to its chip, or expand it. The active tab moves
    /// out of a group that collapses; a group holding every tab stays open.
    fn toggle_group(&mut self, g: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.group_mut(g) else { return };
        group.collapsed = !group.collapsed;
        if self.hidden(self.active) {
            match self.nearest_visible(self.active) {
                Some(ix) => self.activate(ix, window, cx),
                None => self.expand_group_of(self.active),
            }
        }
        self.groups_changed(cx);
    }

    fn set_group_color(&mut self, g: u64, color: usize, cx: &mut Context<Self>) {
        if let Some(group) = self.group_mut(g) {
            group.color = color;
        }
        self.groups_changed(cx);
    }

    fn set_group_name(&mut self, g: u64, name: &str, cx: &mut Context<Self>) {
        if let Some(group) = self.group_mut(g) {
            group.name = name.trim().to_owned().into();
        }
        self.groups_changed(cx);
    }

    fn ungroup(&mut self, g: u64, _: &mut Window, cx: &mut Context<Self>) {
        self.tab_group.retain(|_, x| *x != g);
        self.prune_groups();
        self.groups_changed(cx);
    }

    fn close_group(&mut self, g: u64, window: &mut Window, cx: &mut Context<Self>) {
        let doomed: HashSet<EntityId> = self.tab_group.iter().filter(|(_, x)| **x == g).map(|(id, _)| *id).collect();
        self.close_where(|_, t| doomed.contains(&t.entity_id()), window, cx);
    }

    /// A new terminal tab at the end of group `g`.
    fn new_tab_in_group(&mut self, kind: TabKind, g: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(kind, window, cx);
        self.set_tab_group(self.tabs.len() - 1, Some(g));
        self.groups_changed(cx);
    }

    /// Move group `g`'s tabs to where tab `to` is (`to` = the tab count: the
    /// end), never into another group.
    fn move_group(&mut self, g: u64, to: usize, cx: &mut Context<Self>) {
        let Some(r) = self.group_tabs(g) else { return };
        if r.contains(&to) {
            return;
        }
        let pane = (to < self.tabs.len()).then(|| self.pane_of(to));
        self.keep_active(|this| {
            let target = match this.group_of(to).and_then(|h| this.group_tabs(h)) {
                Some(t) => t,
                None => to.min(this.tabs.len())..(to + 1).min(this.tabs.len()),
            };
            let block: Vec<CenterTab> = this.tabs.drain(r.clone()).collect();
            // Dropped further right: after the target; else before it.
            let at = if target.start > r.start { target.end - r.len() } else { target.start };
            this.tabs.splice(at..at, block);
        });
        if let Some(p) = pane {
            self.set_group_pane(g, p);
        }
        self.groups_changed(cx);
    }

    /// Move group `g`'s tabs to pane `pane`.
    fn set_group_pane(&mut self, g: u64, pane: PaneId) {
        let Some(r) = self.group_tabs(g) else { return };
        let old = self.pane_of(r.start);
        for i in r {
            self.tab_pane.insert(self.tabs[i].entity_id(), pane);
        }
        if old != pane {
            self.drop_if_empty(old);
        }
    }

    /// The next (or previous) tab that shows, wrapping around.
    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tabs: Vec<usize> = self.pane_tabs(self.focused).into_iter().filter(|&i| !self.hidden(i)).collect();
        let n = tabs.len();
        if n == 0 {
            return;
        }
        let at = tabs.iter().position(|&i| i == self.active).unwrap_or(0);
        let next = if forward { (at + 1) % n } else { (at + n - 1) % n };
        self.activate(tabs[next], window, cx);
    }

    /// `view`'s finished turn is seen: no longer news, here nor in its
    /// daemon (a UI attaching later shows it seen too).
    fn see_done(&self, view: &Entity<TerminalView>, cx: &mut App) {
        let (done, id) = {
            let v = view.read(cx);
            (v.status() == ActivityStatus::Done, v.mux_id())
        };
        view.update(cx, |v, cx| v.clear_done_status(cx));
        if let (true, Some(id)) = (done, id) {
            self.services.mux.seen(id);
        }
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            // A tab picked by number or from a menu opens its group.
            self.expand_group_of(ix);
            self.active = ix;
            self.focused = self.pane_of(ix);
            self.pane_active.insert(self.focused, self.tabs[ix].entity_id());
            self.sync_panes();
            if let CenterTab::Term(t) = &mut self.tabs[ix] {
                t.rang = false;
                let view = t.view.clone();
                self.see_done(&view, cx);
            }
            self.see_woken(cx);
            self.focus_active(window, cx);
            cx.emit(WorkspaceEvent::TabsChanged);
            cx.notify();
        }
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active) {
            Some(t) => window.focus(&t.focus_handle(cx), cx),
            // No tab: the explorer may not show, the workspace always does.
            None => window.focus(&self.focus, cx),
        }
    }

    /// Show `file`'s diff in commit `hash` of `repo` in the preview popup.
    fn preview_commit_diff(&mut self, repo: PathBuf, hash: String, file: CommitFile, window: &mut Window, cx: &mut Context<Self>) {
        let short: String = hash.chars().take(8).collect();
        let title: SharedString = format!("{}  {}  ({short})", file.path, file.status.letter()).into();
        let commit = InCommit { repo, hash, rel: file.path, from: file.from };
        let pane = cx.new(|cx| DiffPane::in_commit(commit, cx));
        self.show_diff_preview(pane, title, window, cx);
    }

    /// Open the Git Log tab, or switch to it.
    fn open_git_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t, CenterTab::Log { .. })) {
            self.activate(ix, window, cx);
            return;
        }
        let view = cx.new(|cx| GitLog::new(self.root.clone(), window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &GitLogEvent, window, cx| match ev {
            GitLogEvent::PreviewDiff { repo, hash, file } => this.preview_commit_diff(repo.clone(), hash.clone(), file.clone(), window, cx),
        });
        let ix = self.push_tab(CenterTab::Log { view, _sub: sub });
        self.activate(ix, window, cx);
    }

    /// `pane` in a popup centered on the window, with a button to move it
    /// into a center tab.
    fn show_diff_preview(&mut self, pane: Entity<DiffPane>, title: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        window.close_all_dialogs(cx);
        let ws = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let vp = window.viewport_size();
            let body = pane.clone();
            let footer = template::render(
                "dialog.diff_preview.footer",
                template::Scope::new("diff-preview"),
                &mut |n, _, f| match (n, f) {
                    ("open_in_tab", Framed::Button(b)) => {
                        let (pane, ws) = (pane.clone(), ws.clone());
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = ws.update(cx, |this, cx| this.open_diff_tab(pane.clone(), window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            dialog
                .w(vp.width * 0.8)
                .margin_top(vp.height * 0.06)
                .title(title.clone())
                .content(move |c, window, cx| {
                    let height = f64::from(f32::from(window.viewport_size().height * 0.7));
                    let scope = template::Scope::new("diff-preview").var("height", height).slot("diff", body.clone());
                    c.child(template::render_plain("dialog.diff_preview", scope, cx))
                })
                .footer(footer)
        });
    }

    /// An image from a terminal in a popup centered on the window, like a
    /// diff preview, with a button to open it in a center tab.
    fn preview_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        window.close_all_dialogs(cx);
        let ws = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let vp = window.viewport_size();
            let open = path.clone();
            let ws = ws.clone();
            let footer = template::render(
                "dialog.image_preview.footer",
                template::Scope::new("image-preview"),
                &mut |n, _, f| match (n, f) {
                    ("open_in_tab", Framed::Button(b)) => {
                        let (open, ws) = (open.clone(), ws.clone());
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = ws.update(cx, |this, cx| this.open_file(open.clone(), true, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            let shown = path.clone();
            dialog
                .w(vp.width * 0.8)
                .margin_top(vp.height * 0.06)
                .title("Image")
                .content(move |c, window, cx| {
                    let height = f64::from(f32::from(window.viewport_size().height * 0.7));
                    let muted = cx.theme().muted_foreground;
                    let image = img(shown.clone()).size_full().object_fit(ObjectFit::ScaleDown).with_fallback({
                        let failed = template::text("Cannot decode image".to_owned(), cx);
                        move || div().text_color(muted).child(failed.clone()).into_any_element()
                    });
                    let scope = template::Scope::new("image-preview").var("height", height).slot("image", image);
                    c.child(template::render_plain("dialog.image_preview", scope, cx))
                })
                .footer(footer)
        });
    }

    /// The tab showing the diff of `path` (in `commit`, or against HEAD).
    fn diff_ix(&self, path: &Path, commit: Option<&InCommit>, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t, CenterTab::Diff(d) if d.read(cx).path() == path && d.read(cx).commit() == commit))
    }

    /// Show changed file `path` as a click on it in the Changes panel does:
    /// the panel, the file picked in it, and its diff in a preview tab. One
    /// with nothing uncommitted (committed since, say) has no diff: the file.
    fn open_change(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let worktree = self.wt_changes.iter().find(|c| path.starts_with(&c.root));
        let changes = worktree.map_or_else(|| self.changes.clone(), |c| c.view.clone());
        if !changes.update(cx, |c, cx| c.select(&path, cx)) {
            return self.open_file(path, true, window, cx);
        }
        self.reveal_part("changes", window, cx);
        self.open_diff(path, false, window, cx);
    }

    /// Show `path`'s diff against HEAD in a center tab, or switch to the tab
    /// already showing it. `pin` as [`Self::open_file`]'s.
    fn open_diff(&mut self, path: PathBuf, pin: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.diff_ix(&path, None, cx) else {
            let pane = cx.new(|cx| DiffPane::new(path, cx));
            return self.place_tab(CenterTab::Diff(pane), pin, window, cx);
        };
        if pin {
            self.pin_tab(ix, cx);
        }
        self.activate(ix, window, cx);
    }

    /// Show `pane` as a center tab that stays; a tab already showing that file is
    /// reused instead.
    fn open_diff_tab(&mut self, pane: Entity<DiffPane>, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.diff_ix(pane.read(cx).path(), pane.read(cx).commit(), cx);
        match existing {
            Some(ix) => {
                if let CenterTab::Diff(d) = &self.tabs[ix] {
                    d.update(cx, |d, cx| d.reload(cx));
                }
                self.pin_tab(ix, cx);
                self.activate(ix, window, cx);
            },
            None => {
                let ix = self.push_tab(CenterTab::Diff(pane));
                self.activate(ix, window, cx);
            },
        }
    }

    /// What the language servers report.
    fn lsp_event(&mut self, event: tern_lsp::LspEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            tern_lsp::LspEvent::Missing { server, hint } => {
                let hint = hint.map(|h| format!(" To install it: {h}")).unwrap_or_default();
                window.push_notification(format!("{server} is not installed: navigation uses names only.{hint}"), cx);
            },
            tern_lsp::LspEvent::Failed { server, message, hint } => {
                log::warn!("language server {server}: {message}");
                // Once a session: it is tried again now and then, failing the same way.
                if self.lsp_failed.insert(server.clone()) {
                    let hint = hint.map(|h| format!(" If it isn't installed: {h}")).unwrap_or_default();
                    window.push_notification(format!("{server} could not start: navigation uses names only.{hint}"), cx);
                }
            },
            tern_lsp::LspEvent::Exited { server } => {
                log::warn!("language server {server} exited");
                let told = self.lsp_exited.get(&server).is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(600));
                if !told {
                    self.lsp_exited.insert(server.clone(), std::time::Instant::now());
                    window
                        .push_notification(format!("{server} stopped: it starts again when needed, navigation uses names meanwhile."), cx);
                }
            },
            tern_lsp::LspEvent::Settled { server } => {
                // Asked again where it shows; a hidden tab asks once it scrolls, changes or is focused.
                let shown: HashSet<usize> = self.shown_panes().into_iter().filter_map(|p| self.pane_active_ix(p)).collect();
                for (i, t) in self.tabs.iter().enumerate() {
                    if let CenterTab::File { view, .. } = t
                        && view.read(cx).path().is_some_and(|p| self.lsp.serves(p, &server))
                    {
                        view.update(cx, |v, cx| v.lsp_settled(shown.contains(&i), cx));
                    }
                }
            },
        }
    }

    /// Reload open files and diffs affected by `batch`.
    fn files_changed(&mut self, batch: &ChangeBatch, window: &mut Window, cx: &mut Context<Self>) {
        self.symbols.changed(&batch.paths);
        self.lsp.files_changed(&batch.paths);
        for t in &self.tabs {
            match t {
                CenterTab::File { view, .. } => view.update(cx, |v, cx| v.files_changed(&batch.paths, window, cx)),
                // Below.
                CenterTab::Diff(_) => {},
                CenterTab::Log { view, .. } => view.update(cx, |v, cx| v.files_changed(batch, cx)),
                CenterTab::Term(_)
                | CenterTab::Scratch { .. }
                | CenterTab::Chat { .. }
                | CenterTab::Browser { .. }
                | CenterTab::Panel { .. } => {},
            }
        }
        self.diffs_changed(batch, cx);
    }

    /// Reload the diff tabs affected by `batch`.
    fn diffs_changed(&self, batch: &ChangeBatch, cx: &mut Context<Self>) {
        for t in &self.tabs {
            if let CenterTab::Diff(d) = t {
                d.update(cx, |d, cx| d.files_changed(batch, cx));
            }
        }
    }

    /// Point file tabs showing `from` (or something inside it) at `to`.
    fn file_moved(&mut self, from: &Path, to: &Path, window: &mut Window, cx: &mut Context<Self>) {
        for t in &self.tabs {
            if let CenterTab::File { view, .. } = t
                && let Some(rest) = view.read(cx).path().and_then(|p| p.strip_prefix(from).ok())
            {
                let path = to.join(rest);
                view.update(cx, |v, cx| v.set_path(path, window, cx));
            }
        }
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Close the file and diff tabs of trashed `paths`, except files with
    /// unsaved edits (saving brings them back).
    fn files_deleted(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let gone = |t: &CenterTab| {
            let dirty = matches!(t, CenterTab::File { view, .. } if view.read(cx).is_dirty());
            !dirty && !matches!(t, CenterTab::Scratch { .. }) && t.file_path(cx).is_some_and(|f| paths.iter().any(|p| f.starts_with(p)))
        };
        let doomed: HashSet<EntityId> = self.tabs.iter().filter(|t| gone(t)).map(CenterTab::entity_id).collect();
        if doomed.is_empty() {
            return;
        }
        self.close_where(|_, t| doomed.contains(&t.entity_id()), window, cx);
    }

    /// Open `path` in a center tab, or switch to the tab already showing it.
    /// Unless `pin`, it replaces the file in the preview tab (VS Code's
    /// single click); `pin` keeps the tab it ends up in (double click).
    fn open_file(&mut self, path: PathBuf, pin: bool, window: &mut Window, cx: &mut Context<Self>) {
        let existing =
            self.tabs.iter().position(|t| matches!(t, CenterTab::File { view, .. } if view.read(cx).path() == Some(path.as_path())));
        let preview = self.preview_ix(cx);
        // A file previewed already takes the new one; a diff gives its place.
        let reuse = existing.or_else(|| preview.filter(|&ix| matches!(self.tabs[ix], CenterTab::File { .. })));
        if let Some(ix) = reuse {
            if let CenterTab::File { view, .. } = &self.tabs[ix] {
                view.update(cx, |v, cx| v.open(path, window, cx));
            }
            if pin && self.preview_tab == Some(self.tabs[ix].entity_id()) {
                self.preview_tab = None;
            }
            return self.activate(ix, window, cx);
        }
        let root = self.root.clone();
        let view = cx.new(|cx| {
            let mut v = Viewer::new(root, self.symbols.clone(), self.lsp.clone(), window, cx);
            v.open(path, window, cx);
            v
        });
        let _subs = Self::subscribe_viewer(&view, window, cx);
        self.place_tab(CenterTab::File { view, _subs }, pin, window, cx);
    }

    /// Show new file or diff tab `tab`: in the preview tab's place if there
    /// is one, else at the end. Unless `pin`, it is the preview tab then.
    fn place_tab(&mut self, tab: CenterTab, pin: bool, window: &mut Window, cx: &mut Context<Self>) {
        let preview = self.preview_ix(cx);
        if !pin || preview.is_some() {
            self.preview_tab = (!pin).then(|| tab.entity_id());
        }
        let ix = match preview {
            Some(ix) => {
                self.replace_tab(ix, tab);
                ix
            },
            None => self.push_tab(tab),
        };
        self.activate(ix, window, cx);
    }

    /// The preview tab's index, while it still shows a diff or an unedited file.
    fn preview_ix(&self, cx: &App) -> Option<usize> {
        let id = self.preview_tab?;
        self.tabs.iter().position(|t| match t {
            CenterTab::File { view, .. } => view.entity_id() == id && !view.read(cx).is_dirty(),
            CenterTab::Diff(d) => d.entity_id() == id,
            _ => false,
        })
    }

    /// Keep tab `i` instead of letting the next preview replace it.
    fn pin_tab(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.tabs.get(i).is_some_and(|t| self.preview_tab == Some(t.entity_id())) {
            self.preview_tab = None;
            cx.notify();
        }
    }

    /// Whether `view` is the tab shown in one of the panes.
    fn is_shown(&self, view: &Entity<TerminalView>) -> bool {
        self.tab_shown(view.entity_id())
    }

    /// The tab whose view is `id` is on screen.
    fn tab_shown(&self, id: EntityId) -> bool {
        self.shown_panes().into_iter().any(|p| self.pane_active_ix(p).is_some_and(|i| self.tabs[i].entity_id() == id))
    }

    fn term_tab_mut(&mut self, view: &Entity<TerminalView>) -> Option<&mut TermTab> {
        self.tabs.iter_mut().find_map(|t| match t {
            CenterTab::Term(t) if &t.view == view => Some(t.as_mut()),
            _ => None,
        })
    }

    /// Tell the daemon the context guard of `view`'s Claude tab.
    fn send_guard(&mut self, view: &Entity<TerminalView>, cx: &App) {
        let Some(t) = self.term_tab_mut(view).filter(|t| t.kind.has(Capability::Steer)) else { return };
        let guard = t.guard;
        if let Some(id) = view.read(cx).mux_id() {
            self.services.mux.set_context_guard(id, guard.sent_limit(), guard.auto_switch);
        }
    }

    /// The shown Claude tab keeps its context window in bounds as `guard` says.
    fn set_guard(&mut self, guard: crate::agents::ContextGuard, cx: &mut Context<Self>) {
        self.context_ask(self.active, ContextAsk::Guard(guard), cx);
    }

    /// The context window of tab `ix`'s agent: how full it is, the limit it
    /// keeps, its handoff; None when its agent tells nothing of it.
    fn context_of(&self, ix: usize, cx: &App) -> Option<crate::usage_view::ContextShown> {
        match self.tabs.get(ix)? {
            CenterTab::Chat { view, .. } => view.read(cx).context_shown(),
            CenterTab::Term(t) if t.kind.has(Capability::Context) => Some(crate::usage_view::ContextShown {
                agent: t.kind.agent().map(crate::agents::agent_short_name).unwrap_or_default(),
                usage: t.context,
                guard: t.guard,
                handoff: t.handoff.clone(),
                guards: t.kind.agent().is_some_and(|a| crate::agents::guard_shown(a.as_str())),
                takes_handoffs: self.services.mux.takes_handoffs(),
            }),
            _ => None,
        }
    }

    /// Do what a context card asks of tab `ix`'s agent: keep a limit, hand
    /// off, go on from its handoff.
    fn context_ask(&mut self, ix: usize, ask: ContextAsk, cx: &mut Context<Self>) {
        let mux = self.services.mux.clone();
        let t = match self.tabs.get_mut(ix) {
            Some(CenterTab::Chat { view, .. }) => {
                let view = view.clone();
                return self.chat_context(&view, ask, cx);
            },
            Some(CenterTab::Term(t)) if t.kind.has(Capability::Steer) => t,
            _ => return,
        };
        let id = t.view.read(cx).mux_id();
        match ask {
            ContextAsk::Guard(guard) => {
                t.guard = guard;
                let view = t.view.clone();
                self.send_guard(&view, cx);
                cx.emit(WorkspaceEvent::TabsChanged);
            },
            ContextAsk::HandOff => {
                let Some(id) = id else { return };
                t.handoff = crate::agents::Handoff::Asked;
                mux.ask_handoff(id);
            },
            ContextAsk::Resume => {
                let Some(id) = id else { return };
                let crate::agents::Handoff::Written(path) = std::mem::take(&mut t.handoff) else { return };
                mux.resume_handoff(id, Some(path));
                cx.emit(WorkspaceEvent::TabsChanged);
            },
        }
        cx.notify();
    }

    /// Quote `text` in the shown chat, else the last chat tab, and show it.
    fn quote_in_chat(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.shown_chat().or_else(|| {
            self.tabs.iter().rev().find_map(|t| match t {
                CenterTab::Chat { view, .. } => Some(view.clone()),
                _ => None,
            })
        });
        let Some(chat) = chat else {
            window.push_notification("Open a chat to add this to.", cx);
            return;
        };
        self.show_tab(chat.entity_id(), window, cx);
        chat.update(cx, |c, cx| c.quote(text, window, cx));
    }

    /// The shown tab's chat, if it is one.
    fn shown_chat(&self) -> Option<Entity<ChatView>> {
        match self.tabs.get(self.active)? {
            CenterTab::Chat { view, .. } => Some(view.clone()),
            _ => None,
        }
    }

    /// Ask the shown Claude tab's conversation for a handoff: it writes one
    /// and stops, for the user to go on from later.
    fn hand_off(&mut self, cx: &mut Context<Self>) {
        self.context_ask(self.active, ContextAsk::HandOff, cx);
    }

    /// The shown Claude tab goes on from its handoff in a fresh conversation.
    fn resume_handoff(&mut self, cx: &mut Context<Self>) {
        self.context_ask(self.active, ContextAsk::Resume, cx);
    }

    /// Do what chat `view`'s context card asks.
    fn chat_context(&mut self, view: &Entity<ChatView>, ask: ContextAsk, cx: &mut Context<Self>) {
        let id = view.read(cx).chat_id();
        match (ask, id) {
            (ContextAsk::Guard(guard), id) => {
                view.update(cx, |v, _| v.set_guard(guard));
                if let Some(id) = id {
                    self.services.mux.set_context_guard(id, guard.sent_limit(), guard.auto_switch);
                }
                cx.emit(WorkspaceEvent::TabsChanged);
                cx.notify();
            },
            (ContextAsk::HandOff, Some(id)) => self.chat_hand_off(view, id, cx),
            (ContextAsk::HandOff, None) => view.update(cx, |v, cx| v.start_for(Waiting::HandOff, cx)),
            (ContextAsk::Resume, Some(id)) => self.chat_resume(view, id, cx),
            (ContextAsk::Resume, None) => view.update(cx, |v, cx| v.start_for(Waiting::Resume, cx)),
        }
        view.update(cx, |_, cx| cx.notify());
    }

    /// Ask chat `id`'s conversation for a handoff.
    fn chat_hand_off(&mut self, view: &Entity<ChatView>, id: u64, cx: &mut Context<Self>) {
        view.update(cx, |v, _| v.set_handoff(crate::agents::Handoff::Asked));
        self.services.mux.ask_handoff(id);
        cx.notify();
    }

    /// Chat `id` goes on from its handoff in a fresh conversation.
    fn chat_resume(&mut self, view: &Entity<ChatView>, id: u64, cx: &mut Context<Self>) {
        let crate::agents::Handoff::Written(path) = view.read(cx).handoff().clone() else { return };
        view.update(cx, |v, _| v.set_handoff(Default::default()));
        self.services.mux.resume_handoff(id, Some(path));
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Show a notification for `view`'s tab unless it is muted or showed
    /// one moments ago (Claude Code sends OSC 9 and a status change for one
    /// event).
    fn notify_for(&mut self, view: &Entity<TerminalView>, title: &str, body: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.term_tab_mut(view) else { return };
        if tab.muted || tab.notified.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return;
        }
        tab.notified = Some(Instant::now());
        notify_system(title, body, cx);
    }

    /// The agent `view` runs (`Claude` when it can't tell) and the task its
    /// tab is named for, for its notifications.
    fn task_of(&self, view: &Entity<TerminalView>, cx: &App) -> (String, Option<String>) {
        let v = view.read(cx);
        let tab = self.tabs.iter().filter_map(CenterTab::term).find(|t| t.view == *view);
        let agent = crate::agents::agent_name(&tab_agent(v.agent(), tab.map_or(&TabKind::Shell, |t| &t.kind)));
        let rename = tab.and_then(|t| t.rename.clone());
        let title = rename.map_or_else(|| v.title().to_string(), |r| r.to_string());
        let task = tern_term::status::task_name(&title, &agent);
        (agent, task)
    }

    /// Mute tab `ix`'s notifications, or unmute them.
    fn toggle_mute(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        let (id, muted) = match self.tabs.get_mut(ix) {
            Some(CenterTab::Term(t)) => {
                t.muted = !t.muted;
                (t.view.read(cx).mux_id(), t.muted)
            },
            Some(CenterTab::Chat { view, muted, .. }) => {
                *muted = !*muted;
                (view.read(cx).chat_id(), *muted)
            },
            _ => return,
        };
        if let Some(id) = id {
            self.services.mux.set_muted(id, muted);
        }
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    fn on_terminal_event(&mut self, view: &Entity<TerminalView>, ev: &TerminalEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            TerminalEvent::TitleChanged => cx.notify(),
            TerminalEvent::Ready { token, attached } => {
                if let Some(t) = self.term_tab_mut(view) {
                    t.token = token.clone();
                    // A Claude started anew runs `--resume` of its session
                    // (see `spawn_config`); one it reattached to doesn't.
                    t.resuming = !*attached && t.kind.has(Capability::Session) && t.session.is_some();
                }
                // The daemon (maybe a new one) keeps its limit, and its mute.
                self.send_guard(view, cx);
                if let Some(t) = self.term_tab_mut(view)
                    && t.muted
                    && let Some(id) = view.read(cx).mux_id()
                {
                    self.services.mux.set_muted(id, true);
                }
                // Its id goes into the saved session.
                cx.emit(WorkspaceEvent::TabsChanged);
            },
            // A Claude tab starting again resumes its conversation; if that
            // fails at once, a new one starts (see `Exited`).
            TerminalEvent::Restored => {
                if let Some(t) = self.term_tab_mut(view) {
                    t.resuming = t.kind.has(Capability::Session) && t.session.is_some();
                }
            },
            TerminalEvent::Exited { code, quick, live } => {
                // Signed in (or gave up): read its usage again.
                if let Some(t) = self.term_tab_mut(view)
                    && std::mem::take(&mut t.signs_in)
                {
                    let account = t.account.clone();
                    crate::usage::store(cx).update(cx, |s, cx| s.refresh(&account, cx));
                }
                // The agent ended (see `goes_on_as_shell`): the tab goes on
                // as a shell, as if the agent had been started from one.
                if let Some(t) = self.term_tab_mut(view)
                    && t.kind.agent().is_some()
                    && goes_on_as_shell(t.kind.has(Capability::Launch), *live, *code)
                {
                    t.kind = TabKind::Shell;
                    t.token = None;
                    t.session = None;
                    t.resuming = false;
                    let account = t.account.clone();
                    let (cfg, _) = self.spawn_config(&TabKind::Shell, None, &account, "", cx);
                    view.update(cx, |v, cx| {
                        v.set_spawn_config(cfg);
                        v.set_hook(false);
                        v.start(cx);
                    });
                    cx.emit(WorkspaceEvent::TabsChanged);
                    cx.notify();
                    return;
                }
                // `claude --resume` failing at once: the conversation is
                // gone; start a new one in its place.
                let restart = match self.term_tab_mut(view) {
                    Some(t) if t.resuming && *quick && code.is_some_and(|c| c != 0) => {
                        t.resuming = false;
                        t.session = None;
                        Some((t.kind.clone(), t.account.clone()))
                    },
                    Some(t) => {
                        t.resuming = false;
                        None
                    },
                    None => None,
                };
                if let Some((kind, account)) = restart {
                    let (cfg, _) = self.spawn_config(&kind, None, &account, "", cx);
                    view.update(cx, |v, cx| {
                        v.set_spawn_config(cfg);
                        v.start(cx);
                    });
                    cx.emit(WorkspaceEvent::TabsChanged);
                } else if let Some(t) = self.term_tab_mut(view)
                    && t.kind.has(Capability::Session)
                {
                    // Enter restarts it: resume the conversation it had.
                    let (kind, session, account) = (t.kind.clone(), t.session.clone(), t.account.clone());
                    let (cfg, _) = self.spawn_config(&kind, session.as_deref(), &account, "", cx);
                    view.update(cx, |v, _| v.set_spawn_config(cfg));
                }
                cx.notify();
            },
            TerminalEvent::StatusChanged(status) => {
                self.was_active(view.entity_id(), *status, cx);
                if *status == ActivityStatus::Done {
                    self.turn_ended(view.entity_id(), cx);
                }
                // A snoozed thread's finished turns are no news.
                let asleep = *status == ActivityStatus::Done && self.is_snoozed(view.entity_id());
                if !asleep {
                    crate::dock_badge::status_changed(view, *status, window, cx);
                }
                crate::caffeine::settle(cx);
                // Finished in front of you: seen, so not left as done.
                if *status == ActivityStatus::Done && window.is_window_active() && self.is_shown(view) {
                    self.see_done(view, cx);
                }
                // A turn told finished as it ended (`TurnFinished`): its
                // work draining is not news.
                if !asleep && (!window.is_window_active() || !self.is_shown(view)) && !view.read(cx).done_told() {
                    let (agent, task) = self.task_of(view, cx);
                    if let Some((title, body)) = tern_term::status::status_notification(*status, &agent, task.as_deref()) {
                        self.notify_for(view, &title, &body, cx);
                    }
                }
                cx.notify();
            },
            TerminalEvent::TurnFinished => {
                if self.is_snoozed(view.entity_id()) {
                    return;
                }
                if !window.is_window_active() || !self.is_shown(view) {
                    let (agent, task) = self.task_of(view, cx);
                    if let Some((title, body)) = tern_term::status::status_notification(ActivityStatus::Done, &agent, task.as_deref()) {
                        self.notify_for(view, &title, &body, cx);
                    }
                }
            },
            TerminalEvent::Notify { title, body } => {
                if !window.is_window_active() || !self.is_shown(view) {
                    let title = match title {
                        Some(t) if !t.is_empty() => t.clone(),
                        _ => {
                            let (agent, task) = self.task_of(view, cx);
                            task.unwrap_or(agent)
                        },
                    };
                    self.notify_for(view, &title, body, cx);
                }
            },
            TerminalEvent::Bell => {
                let shown = self.is_shown(view);
                if shown && window.is_window_active() {
                    window.play_system_bell();
                    return;
                }
                if !shown && let Some(t) = self.term_tab_mut(view) {
                    t.rang = true;
                }
                if !window.is_window_active() {
                    window.request_attention();
                }
                cx.notify();
            },
            TerminalEvent::PreviewImage(path) => self.preview_image(path.clone(), window, cx),
            TerminalEvent::OpenPath { path, line, col } => self.open_path(path, *line, *col, window, cx),
        }
    }

    /// Opens a path a link names (a terminal's, a chat's): a file in a tab,
    /// at `line` when given; a folder in the explorer.
    fn open_path(&mut self, path: &std::path::Path, line: Option<u32>, col: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        // No explorer to show a folder in, or a file no tab can show
        // (an archive, a binary, ...): the system's file manager.
        if path.is_dir() && (!path.starts_with(&self.root) || !project_features(self.floating)) {
            return cx.reveal_path(path);
        }
        if !path.is_dir() && !crate::viewer::can_show(path) {
            return cx.reveal_path(path);
        }
        if path.is_dir() {
            self.reveal_part("explorer", window, cx);
            self.tree.update(cx, |t, cx| t.reveal(path, window, cx));
            return cx.notify();
        }
        match line {
            Some(line) => self.open_file_at(path.to_path_buf(), line, col, window, cx),
            None => self.open_file(path.to_path_buf(), false, window, cx),
        }
    }

    /// What a Changes panel (the folder's or a worktree's) asks for; `own`:
    /// the folder's, whose statuses the explorer shows.
    fn on_changes(&mut self, ev: &ChangesEvent, own: bool, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            ChangesEvent::OpenDiff { path, pin } => {
                if own {
                    self.tree.update(cx, |t, cx| t.reveal(path, window, cx));
                }
                self.open_diff(path.clone(), *pin, window, cx);
                // As a file previewed from the explorer.
                if !pin {
                    window.focus(&self.shown_changes(cx).focus_handle(cx), cx);
                }
            },
            ChangesEvent::Updated(map) if own => {
                let map = map.clone();
                self.tree.update(cx, |t, cx| t.set_git(map, cx));
                cx.notify();
            },
            // The details card tells of them.
            ChangesEvent::Updated(_) => cx.notify(),
            ChangesEvent::Hide => {
                self.hide_part("changes", cx);
            },
            ChangesEvent::OpenLog => self.open_git_log(window, cx),
        }
    }

    /// What the Changes panel shows now: what was picked for the active
    /// tab, else the worktree its agent works in (or its diff is from),
    /// else the folder.
    fn changes_shown(&self, cx: &App) -> ChangesPick {
        let tab = self.tabs.get(self.active);
        let active = tab.map(CenterTab::entity_id);
        if let Some((tab, pick)) = &self.changes_pick
            && *tab == active
        {
            return pick.clone();
        }
        let worktree = match tab {
            // The list a diff was opened from stays when it opens.
            Some(CenterTab::Diff(d)) => {
                let d = d.read(cx);
                self.wt_changes.iter().map(|c| &c.root).find(|w| d.commit().is_none() && d.path().starts_with(w)).cloned()
            },
            _ => tab.and_then(CenterTab::works).and_then(|w| w.worktree.clone()),
        };
        match worktree {
            Some(w) => ChangesPick::Worktree(w),
            None => ChangesPick::Folder,
        }
    }

    /// The Changes panel as drawn: [`Self::changes_shown`].
    fn changes_panel(&self, cx: &App) -> AnyView {
        self.shown_changes(cx).into()
    }

    /// Show `pick` in the Changes panel, for the active tab.
    fn pick_changes(&mut self, pick: ChangesPick, window: &mut Window, cx: &mut Context<Self>) {
        match &pick {
            ChangesPick::Worktree(w) if !self.wt_changes.iter().any(|c| c.root == *w) => {
                let changes = Self::worktree_changes(w.clone(), window, cx);
                self.wt_changes.push(changes);
            },
            _ => {},
        }
        self.changes_pick = Some((self.tabs.get(self.active).map(CenterTab::entity_id), pick));
        self.prune_worktree_changes();
        cx.notify();
    }

    /// Show worktree `w`'s changes in the Changes panel (None: the
    /// folder's), for the active tab: its card in the agents panel was picked.
    pub fn show_changes_of(&mut self, w: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_changes(w.map_or(ChangesPick::Folder, ChangesPick::Worktree), window, cx);
    }

    /// Read the worktrees below the folder again, off the window: the
    /// agents panel's cards follow.
    fn read_below(&mut self, cx: &mut Context<Self>) {
        if !project_features(self.floating) || self.worktree.is_some() {
            return;
        }
        let root = self.root.clone();
        self._below_read = Some(cx.spawn(async move |this, cx| {
            let below = cx.background_spawn(async move { tern_fs::root_worktree::below(&root) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.below != below {
                    this.below = below;
                    cx.notify();
                }
            });
        }));
    }

    /// The Changes panel shown: the worktree's the active tab's agent works
    /// in, else the folder's.
    fn shown_changes(&self, cx: &App) -> Entity<ChangesView> {
        match self.changes_shown(cx) {
            ChangesPick::Worktree(w) => {
                self.wt_changes.iter().find(|c| c.root == w).map_or_else(|| self.changes.clone(), |c| c.view.clone())
            },
            _ => self.changes.clone(),
        }
    }

    /// Follow the worktree below the folder the agent of the tab hook `ev`
    /// came from works in. Its tab stays in the folder it was opened in (its
    /// program runs there), but an agent moves: Claude's hooks name the
    /// folder its Bash tool's `cd` took it to, and the files it writes say
    /// where it works. Only a worktree or a main checkout below the folder
    /// tells ([`tern_fs::root_worktree::place`]): the folder itself is where
    /// a resumed agent starts again, still on its worktree's work.
    fn track_worktree(&mut self, ev: &HookEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.tabs.iter().position(|t| matches!(t, CenterTab::Term(t) if t.token.as_deref() == Some(ev.token.as_str())));
        if let Some(ix) = ix {
            self.follow_work(ix, ev.cwd.as_ref(), &ev.paths, window, cx);
        }
    }

    /// The agent of tab `ix` (a terminal or a chat) is in folder `cwd`, when
    /// told, and wrote `paths` (see [`Self::track_worktree`]).
    fn follow_work(&mut self, ix: usize, cwd: Option<&PathBuf>, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        if !project_features(self.floating) {
            return;
        }
        let root = self.root.clone();
        let Some(works) = self.tabs.get_mut(ix).and_then(CenterTab::works_mut).filter(|w| !w.said) else { return };
        use tern_fs::root_worktree::{Place, place};
        let mut works_in = works.worktree.clone();
        let mut moved = |p: Place| match p {
            Place::Worktree(w) => works_in = Some(w),
            Place::Checkout => works_in = None,
            Place::Neither => {},
        };
        // Looked up only when it changes: most hooks name the same one.
        if let Some(cwd) = cwd.filter(|c| works.cwd.as_ref() != Some(*c)) {
            works.cwd = Some(cwd.clone());
            moved(place(&root, cwd));
        }
        // A file written in a worktree tells more than one written outside.
        let wrote: Vec<Place> = paths.iter().map(|p| place(&root, p)).collect();
        if let Some(p) = wrote.iter().find(|p| matches!(p, Place::Worktree(_))).or_else(|| wrote.iter().find(|p| **p == Place::Checkout)) {
            moved(p.clone());
        }
        self.set_works_in(ix, works_in, false, window, cx);
    }

    /// The agent tab of session `mux`, when here, works in worktree `path`
    /// below this folder (None: in the folder), as its agent said: this
    /// folder, or why not.
    pub fn tab_works_in(
        &mut self,
        mux: u64,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Result<PathBuf, String>> {
        let ix = self.tabs.iter().position(|t| t.mux_id(cx) == Some(mux))?;
        if let Some(p) = &path
            && tern_fs::root_worktree::containing(&self.root, p).as_ref() != Some(p)
        {
            return Some(Err(format!("{} is no worktree Tern made below your tab's folder {}", p.display(), self.root.display())));
        }
        self.set_works_in(ix, path, true, window, cx);
        Some(Ok(self.root.clone()))
    }

    /// Tab `ix`'s agent works in worktree `works_in` (None: the folder);
    /// `said`: as it said ([`WorksIn::said`]).
    fn set_works_in(&mut self, ix: usize, works_in: Option<PathBuf>, said: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(works) = self.tabs.get_mut(ix).and_then(CenterTab::works_mut) else { return };
        let changed = works.said != said;
        works.said = said;
        if works.worktree == works_in {
            if changed {
                cx.emit(WorkspaceEvent::TabsChanged);
            }
            return;
        }
        works.worktree = works_in.clone();
        if let Some(w) = works_in
            && !self.wt_changes.iter().any(|c| c.root == w)
        {
            let changes = Self::worktree_changes(w, window, cx);
            self.wt_changes.push(changes);
        }
        self.prune_worktree_changes();
        // Saved with the session: it reopens there.
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Tab `ix` works again where the session kept it (the worktree, and
    /// whether its agent said so), when that is still a worktree of this
    /// folder's: it may have been removed meanwhile.
    fn restore_works_in(&mut self, ix: usize, saved: Option<(PathBuf, bool)>, window: &mut Window, cx: &mut Context<Self>) {
        let (worktree, said) = saved.map_or((None, false), |(w, said)| (Some(w), said));
        let worktree = worktree.filter(|w| tern_fs::root_worktree::containing(&self.root, w).as_ref() == Some(w));
        self.set_works_in(ix, worktree, said, window, cx);
    }

    /// The Changes panel of worktree `root`, kept up to date by a watcher.
    fn worktree_changes(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> WorktreeChanges {
        let name = root.file_name().map(|n| SharedString::from(n.to_string_lossy().into_owned()));
        let view = cx.new(|cx| {
            let mut c = ChangesView::new(root.clone(), window, cx);
            c.set_worktree(name, cx);
            c
        });
        let (tx, rx) = flume::unbounded::<ChangeBatch>();
        let watcher = tern_fs::FsWatcher::new(&root, Duration::from_millis(40), move |b| {
            let _ = tx.send(b);
        })
        .map_err(|e| log::warn!("worktree watcher failed: {e}"))
        .ok();
        let weak = view.downgrade();
        let pump = cx.spawn(async move |this, cx| {
            while let Ok(batch) = rx.recv_async().await {
                if weak.update(cx, |c, cx| c.files_changed(&batch, cx)).is_err() {
                    break;
                }
                // The folder's watcher doesn't tell of them.
                let _ = this.update(cx, |this, cx| this.diffs_changed(&batch, cx));
            }
        });
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &ChangesEvent, window, cx| this.on_changes(ev, false, window, cx));
        WorktreeChanges { root, view, _watcher: watcher, _pump: pump, _sub: sub }
    }

    /// Drop the worktree Changes panels no agent here works in any more.
    fn prune_worktree_changes(&mut self) {
        let mut used: HashSet<&PathBuf> = self.tabs.iter().filter_map(CenterTab::works).filter_map(|w| w.worktree.as_ref()).collect();
        if let Some((_, ChangesPick::Worktree(w))) = &self.changes_pick {
            used.insert(w);
        }
        self.wt_changes.retain(|c| used.contains(&c.root));
    }

    pub fn on_hook(&mut self, ev: HookEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.track_worktree(&ev, window, cx);
        // Only events from this window's tabs.
        let Some(tab) = self.tabs.iter_mut().find_map(|t| match t {
            CenterTab::Term(t) if t.token.as_deref() == Some(ev.token.as_str()) => Some(t),
            _ => None,
        }) else {
            return;
        };
        tab.task.on_hook(&ev);
        // Whose transcript the hook names, when Tern can read it.
        let agent = tab.kind.agent().cloned();
        let transcript_agent = agent.clone().filter(|_| tab.kind.has(Capability::Transcript));
        let status_line = ev.event == tern_bridge::statusline::EVENT;
        if status_line {
            let context = crate::agents::ContextUse::read(&ev.raw);
            if tab.context != context {
                tab.context = context;
                cx.notify();
            }
            // Its account's plan limits, fresher than the usage store's
            // last read.
            if agent.as_ref().is_some_and(|a| a.is(crate::usage::ACCOUNT_AGENT))
                && let Some(live) = crate::usage::Live::read(&ev.raw)
            {
                let account = tab.account.clone();
                crate::usage::store(cx).update(cx, |s, cx| s.live(&account, live, cx));
            }
        }
        // The handoff it can go on from: the one its last turn named, until
        // a fresh conversation starts.
        let handoff = match ev.event.as_str() {
            "Stop" => tern_bridge::context::handoff_of(&ev.raw).map(crate::agents::Handoff::Written),
            "SessionStart" if matches!(ev.raw.get("source").and_then(|s| s.as_str()), Some("clear" | "startup")) => {
                Some(crate::agents::Handoff::None)
            },
            _ => None,
        };
        if let Some(handoff) = handoff.filter(|h| *h != tab.handoff) {
            tab.handoff = handoff;
            cx.emit(WorkspaceEvent::TabsChanged);
            cx.notify();
        }
        if ev.session_id.is_some() && tab.session != ev.session_id {
            tab.session = ev.session_id.clone();
            // Should Claude have to start again (Enter, its daemon
            // restarted), it resumes this conversation.
            if tab.kind.has(Capability::Session) {
                let (view, kind, account) = (tab.view.clone(), tab.kind.clone(), tab.account.clone());
                let (cfg, _) = self.spawn_config(&kind, ev.session_id.as_deref(), &account, "", cx);
                view.update(cx, |v, _| v.set_spawn_config(cfg));
            }
            cx.emit(WorkspaceEvent::TabsChanged);
        }
        if status_line {
            return;
        }
        if let Some(path) = ev.raw.get("transcript_path").and_then(|p| p.as_str()).map(PathBuf::from)
            && let Some(agent) = transcript_agent
        {
            let tab = self.tabs.iter().find_map(|t| match t {
                CenterTab::Term(t) if t.token.as_deref() == Some(ev.token.as_str()) => Some(t.view.entity_id()),
                _ => None,
            });
            if let Some(tab) = tab {
                let read = Self::read_recent(agent, tab, path.clone(), ev.cwd.clone(), cx);
                if let Some(CenterTab::Term(t)) = self.tabs.iter_mut().find(|t| t.entity_id() == tab) {
                    t.transcript = Some(path);
                    t.recent_read = Some(read);
                }
            }
        }
        let paths: Vec<PathBuf> = ev.paths.into_iter().filter(|p| p.starts_with(&self.root)).collect();
        if paths.is_empty() {
            return;
        }
        let batch = ChangeBatch { paths, git_repos: vec![], rescan: false };
        // No explorer or git changes for a home folder: they would look for
        // repositories all through it.
        if project_features(self.floating) {
            self.tree.update(cx, |t, cx| t.mark_agent_edit(&batch.paths, agent.as_ref(), cx));
            self.changes.update(cx, |c, cx| c.files_changed(&batch, cx));
        }
        self.files_changed(&batch, window, cx);
    }

    /// Read what the conversation of the tab whose terminal is `tab` is doing from
    /// its transcript at `path`, off the UI thread, once its hooks pause:
    /// a turn sends several at once, and Claude may not have written the
    /// latest lines yet.
    fn read_recent(agent: AgentId, tab: EntityId, path: PathBuf, cwd: Option<PathBuf>, cx: &mut Context<Self>) -> Task<()> {
        const SETTLE: Duration = Duration::from_millis(250);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let read = cx.background_spawn(async move { tern_chat::sessions::read_recent(agent.as_str(), &path, cwd.as_deref()) }).await;
            let recent = match read {
                Ok(r) => r,
                Err(e) => {
                    log::debug!("agents: read transcript: {e}");
                    return;
                },
            };
            let _ = this.update(cx, |this, cx| {
                let tab = this.tabs.iter_mut().find_map(|t| match t {
                    CenterTab::Term(t) if t.view.entity_id() == tab => Some(t),
                    _ => None,
                });
                if let Some(tab) = tab
                    && tab.recent != recent
                {
                    tab.recent = recent;
                    cx.notify();
                }
            });
        })
    }

    /// A new tab of `agent` for a task another agent gives it
    /// (`agent_tasks`), left behind the shown tab: its terminal, to hand the
    /// task to once the agent takes input.
    pub fn start_task(&mut self, agent: AgentId, by: Option<u64>, window: &mut Window, cx: &mut Context<Self>) -> Entity<TerminalView> {
        let kind = TabKind::Agent(agent);
        // A Claude tab runs as the first active account: no picker for a
        // tab nobody opened by hand.
        let account = match kind.is_claude() {
            true => accounts::store(cx).read(cx).active().first().map_or_else(|| accounts::DEFAULT.to_owned(), |a| a.id.clone()),
            false => accounts::DEFAULT.to_owned(),
        };
        let ix = self.push_term(kind, None, None, None, &account, "", window, cx);
        self.sync_panes();
        let CenterTab::Term(t) = &mut self.tabs[ix] else { unreachable!("push_term pushes a terminal") };
        t.task.starting(by);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
        t.view.clone()
    }

    /// The agent tab with task id `id` (its terminal's entity id).
    fn task_tab(&self, id: u64) -> Option<&TermTab> {
        self.tabs.iter().filter_map(CenterTab::term).find(|t| t.view.entity_id().as_u64() == id)
    }

    /// Agent tab `id` and its task as `agent_tasks` tells it.
    pub fn task_report(&self, id: u64, cx: &App) -> Option<crate::agent_tasks::Report> {
        let tab = self.tabs.iter().find(|t| t.entity_id().as_u64() == id)?;
        self.report_of(tab, cx)
    }

    /// Every agent tab and its task, in tab order.
    pub fn task_reports(&self, cx: &App) -> Vec<crate::agent_tasks::Report> {
        (0..self.tabs.len()).filter(|&i| self.agent_tab(i, cx)).filter_map(|i| self.report_of(&self.tabs[i], cx)).collect()
    }

    /// `None` for a tab that holds no terminal or chat.
    fn report_of(&self, tab: &CenterTab, cx: &App) -> Option<crate::agent_tasks::Report> {
        let t = match tab {
            CenterTab::Term(t) => t,
            CenterTab::Chat { view, .. } => {
                return Some(crate::agent_tasks::chat_report(view.entity_id().as_u64(), self.root.clone(), view.read(cx)));
            },
            _ => return None,
        };
        let v = t.view.read(cx);
        let agent = v.agent().or_else(|| t.kind.agent().cloned());
        let title = t.rename.as_ref().map_or_else(|| v.title().to_string(), ToString::to_string);
        Some(t.task.report(t.view.entity_id().as_u64(), agent, title, self.root.clone(), v))
    }

    /// Agent tab `id` is handed a new prompt now (see [`Self::start_task`]):
    /// its terminal, or why not.
    pub fn ask_task(&mut self, id: u64, by: Option<u64>, cx: &mut Context<Self>) -> Result<Entity<TerminalView>, String> {
        let report = self.task_report(id, cx).ok_or_else(|| format!("no agent tab {id}"))?;
        if self.task_tab(id).is_none() {
            return Err(format!("agent tab {id} is the user's chat: only the user writes to it"));
        }
        report.can_ask()?;
        // A dialog it shows (one it asked as it started, say) would take the
        // prompt's Enter as its answer: the user answers it.
        if self.task_tab(id).is_some_and(|t| t.view.read(cx).screen_asks()) {
            return Err(format!("agent tab {id} asks the user something in its tab"));
        }
        let tab = self.tabs.iter_mut().filter_map(CenterTab::term_mut).find(|t| t.view.entity_id().as_u64() == id);
        let tab = tab.ok_or_else(|| format!("no agent tab {id}"))?;
        tab.task.asked(Instant::now());
        tab.task.gave(by);
        Ok(tab.view.clone())
    }

    /// Close agent tab `id`, ending its agent, when a task opened it: an
    /// agent closes the tabs it gave tasks to, not the user's.
    pub fn close_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let ix = self.tabs.iter().position(|t| t.term().is_some_and(|t| t.view.entity_id().as_u64() == id));
        let ix = ix.ok_or_else(|| format!("no agent tab {id}"))?;
        if !self.tabs[ix].term().is_some_and(|t| t.task.opened()) {
            return Err(format!("agent tab {id} wasn't opened for a task: only the user closes it"));
        }
        self.close_tab(ix, window, cx);
        Ok(())
    }

    /// Change agent tab `id`'s task with `f`.
    pub fn update_task(&mut self, id: u64, f: impl FnOnce(&mut crate::agent_tasks::Track), cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().filter_map(CenterTab::term_mut).find(|t| t.view.entity_id().as_u64() == id) {
            f(&mut tab.task);
            cx.notify();
        }
    }

    /// The agent tab (its background session) that gave agent tab `id` its
    /// task.
    pub fn task_giver(&self, id: u64) -> Option<u64> {
        self.task_tab(id).and_then(|t| t.task.giver())
    }

    /// Agent tab `id` asks a question without waiting (Codex's
    /// `request_user_input_async`).
    pub fn task_asks_async(&self, id: u64) -> bool {
        self.task_tab(id).is_some_and(|t| t.task.asks_async())
    }

    /// Agent tab `id`'s terminal.
    pub fn task_view(&self, id: u64) -> Option<Entity<TerminalView>> {
        self.task_tab(id).map(|t| t.view.clone())
    }

    /// The tasks with news for the agent tab that gave them (each with that
    /// tab's background session).
    /// A task back at work has no news: what it asks or ends with next is
    /// news again, even when it is blocked once more.
    pub fn task_news(&mut self, cx: &App) -> Vec<(crate::agent_tasks::Report, u64)> {
        let reports: Vec<_> = self
            .tabs
            .iter()
            // Only a task with a giver has someone to tell: no screen read
            // for the others, each second.
            .filter(|t| t.term().is_some_and(|t| t.task.giver().is_some()))
            .filter_map(|t| self.report_of(t, cx))
            .collect();
        let mut news = Vec::new();
        for report in reports {
            let Some(tab) = self.tabs.iter_mut().filter_map(CenterTab::term_mut).find(|t| t.view.entity_id().as_u64() == report.id) else {
                continue;
            };
            if report.news().is_none() {
                tab.task.quiet();
            } else if let Some(by) = tab.task.to_tell(&report) {
                news.push((report, by));
            }
        }
        news
    }

    /// The chat tab of chat `chat` in the daemon.
    pub fn chat_view(&self, chat: u64, cx: &App) -> Option<Entity<ChatView>> {
        self.tabs.iter().find_map(|t| match t {
            CenterTab::Chat { view, .. } if view.read(cx).chat_id() == Some(chat) => Some(view.clone()),
            _ => None,
        })
    }

    /// The terminal of the tab running background session `mux`.
    pub fn session_view(&self, mux: u64, cx: &App) -> Option<Entity<TerminalView>> {
        self.tabs.iter().filter_map(CenterTab::term).find(|t| t.view.read(cx).mux_id() == Some(mux)).map(|t| t.view.clone())
    }

    /// The terminal tabs, in tab order: the agents the monitor lists.
    pub fn term_tabs(&self, cx: &App) -> Vec<TermTabInfo> {
        self.tabs
            .iter()
            .enumerate()
            .filter_map(|(i, tab)| {
                let t = tab.term()?;
                Some(TermTabInfo {
                    id: t.view.entity_id(),
                    title: self.tab_info(i, cx).0,
                    agent: t.view.read(cx).agent().or_else(|| t.kind.agent().cloned()),
                    view: t.view.clone(),
                })
            })
            .collect()
    }

    /// The chat tabs, in tab order: the agents the monitor lists besides
    /// the terminals'. Each one's entity, title and view.
    pub fn chat_tabs(&self, cx: &App) -> Vec<(EntityId, String, Entity<ChatView>)> {
        self.tabs
            .iter()
            .enumerate()
            .filter_map(|(i, tab)| match tab {
                CenterTab::Chat { view, .. } => Some((tab.entity_id(), self.tab_info(i, cx).0, view.clone())),
                _ => None,
            })
            .collect()
    }

    /// Where the agents panel's Search reads what each agent tab's
    /// conversation said.
    pub fn thread_sources(&self) -> Vec<(EntityId, ThreadSource)> {
        self.tabs
            .iter()
            .filter_map(|tab| {
                let source = match tab {
                    CenterTab::Chat { view, .. } => ThreadSource::Chat(view.clone()),
                    CenterTab::Term(t) => {
                        let agent = t.kind.agent().filter(|_| t.kind.has(Capability::Transcript))?.clone();
                        let config = crate::chat_view::agent_config(agent.as_str(), &t.account);
                        let (known, session, root) = (t.transcript.clone(), t.session.clone(), self.root.clone());
                        ThreadSource::Saved { agent, known, config, root, session }
                    },
                    _ => return None,
                };
                Some((tab.entity_id(), source))
            })
            .collect()
    }

    /// Open find on `text` in agent tab `id`: where Search found it.
    pub fn find_in_tab(&mut self, id: EntityId, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.iter().find(|t| t.entity_id() == id) {
            Some(CenterTab::Chat { view, .. }) => view.clone().update(cx, |v, cx| v.find_text(text, window, cx)),
            Some(CenterTab::Term(t)) => t.view.clone().update(cx, |v, cx| v.find_text(text, window, cx)),
            _ => {},
        }
    }

    /// The tabs running an agent (terminals and chats), as the window's
    /// agents panel lists them under this workspace's folder, in tab order:
    /// each one's entity and its `sidebar.tab` values. `here` is whether
    /// this workspace is the shown one.
    pub fn sidebar_tabs(&self, here: bool, cx: &App) -> Vec<(EntityId, template::Scope, ActivityStatus)> {
        let close_key = crate::platform::shortcut("⌘W").to_string();
        (0..self.tabs.len())
            .filter_map(|i| {
                let (label, _, _) = self.tab_info(i, cx);
                let id = self.tabs[i].entity_id();
                let row = |label: String| {
                    template::Scope::new(format!("side-tab-{}", id.as_u64()))
                        .var("label", label)
                        .var("active", here && i == self.active)
                        .var("shown", self.pane_active.get(&self.pane_of(i)) == Some(&id))
                        .var("close_key", close_key.clone())
                        .var("buttons", true)
                        .var("kind", self.tab_kind(i, cx))
                        .slot_opt("icon", self.tab_icon(i, None, cx))
                };
                match &self.tabs[i] {
                    CenterTab::Term(t) if t.kind.agent().is_some() || t.view.read(cx).agent().is_some() => {
                        let v = t.view.read(cx);
                        let (now, agent) = (v.status(), tab_agent(v.agent(), &t.kind));
                        let row = row(crate::agents::display_name(&label, &agent));
                        let scope = crate::agents::recent_vars(row, &t.recent, cx);
                        Some((id, crate::agents::ring_vars(scope, v, t.rang, t.context, cx.theme()), now))
                    },
                    CenterTab::Chat { view, .. } => {
                        let v = view.read(cx);
                        // A draft lists while it shows or holds words, named by them.
                        let draft = v.is_draft();
                        if draft && !v.typed(cx) && !(here && i == self.active) {
                            return None;
                        }
                        let label = if draft { v.draft_title(cx) } else { label };
                        let scope = crate::agents::recent_vars(row(label).var("draft", draft), &v.recent(), cx);
                        Some((id, crate::agents::chat_ring_vars(scope, v, cx.theme()), v.status()))
                    },
                    _ => None,
                }
            })
            .collect()
    }

    /// `d`, the agents panel row of tab `id`: dragged into a pane, the tab moves
    /// there; a right click opens the tab's menu. `ghost` makes what the
    /// pointer drags, given where in the row it was pressed.
    pub fn sidebar_tab_row<G: Render>(
        ws: &WeakEntity<Self>,
        id: EntityId,
        d: Stateful<Div>,
        ghost: impl Fn(SharedString, Point<Pixels>, &mut Window, &mut App) -> Entity<G> + 'static,
        cx: &App,
    ) -> AnyElement {
        let name = ws
            .upgrade()
            .and_then(|w| {
                let w = w.read(cx);
                let ix = w.tabs.iter().position(|t| t.entity_id() == id)?;
                Some(w.tab_info(ix, cx).1)
            })
            .unwrap_or_default();
        let menu_ws = ws.clone();
        let start = Self::drag_start(ws.clone());
        d.on_drag(DraggedTab { tab: id, name }, move |d, at, window, cx| {
            start(d, at, window, cx);
            ghost(d.name.clone(), at, window, cx)
        })
        .context_menu(move |menu, window, cx| {
            let Some(this) = menu_ws.upgrade() else { return menu };
            let this = this.read(cx);
            let Some(ix) = this.tabs.iter().position(|t| t.entity_id() == id) else { return menu };
            let (name, scope, items) = Self::tab_menu(&menu_ws, ix, this, cx);
            template::menu(name, scope, menu, items, window, cx)
        })
        .into_any_element()
    }

    /// Close the tab with entity `id`, asking first when that ends a running program.
    pub fn request_close_id(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == id) {
            self.request_close_tab(ix, window, cx);
        }
    }

    /// Whether tab `id` is pinned atop the agents panel's threads view.
    pub fn is_pinned(&self, id: EntityId) -> bool {
        self.pinned.contains(&id)
    }

    /// Pin tab `id` atop the threads view, or unpin it; kept in the session.
    pub fn toggle_pin(&mut self, id: EntityId, cx: &mut Context<Self>) {
        if !self.pinned.remove(&id) {
            self.pinned.insert(id);
            self.wake(id, cx);
        }
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Tab `id`'s place in the threads view (see `thread_order`); None for
    /// a draft, above them all.
    pub fn rank(&self, id: EntityId) -> Option<u64> {
        self.ranks.get(&id).copied()
    }

    /// Move tab `id` in the threads view. Kept in the session by what follows.
    pub fn set_rank(&mut self, id: EntityId, rank: u64) {
        self.ranks.insert(id, rank);
    }

    /// Rank the threads that began since: first in the threads view.
    pub fn rank_new(&mut self, cx: &App) {
        let now = now_rank();
        for ix in 0..self.tabs.len() {
            let id = self.tabs[ix].entity_id();
            if !self.ranks.contains_key(&id) && self.agent_tab(ix, cx) {
                // Of several, the last tab is the newest.
                self.ranks.insert(id, now + ix as u64);
            }
        }
    }

    /// Put tab `id` in `section` of the threads view (Pinned, Active or
    /// Settled), at `rank`: what a drop there does.
    pub fn place_thread(&mut self, id: EntityId, section: u8, rank: u64, cx: &mut Context<Self>) {
        use crate::thread_order::{PINNED, SETTLED};
        if section == SETTLED {
            self.settled.insert(id);
            self.pinned.remove(&id);
            self.snoozed.remove(&id);
        } else {
            let away = self.is_settled(id, cx) || self.snoozed.contains_key(&id);
            self.settled.remove(&id);
            self.snoozed.remove(&id);
            if away {
                // Its days to settle by itself start again.
                self.last_active.insert(id, now_secs());
            }
            if section == PINNED {
                self.pinned.insert(id);
            } else {
                self.pinned.remove(&id);
            }
            self.ranks.insert(id, rank);
        }
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// The icon of tab `id`'s agent.
    pub fn icon_of(&self, id: EntityId, cx: &App) -> Option<AnyElement> {
        self.tab_icon(self.tabs.iter().position(|t| t.entity_id() == id)?, None, cx)
    }

    /// Whether tab `id` is settled (T3 Code's Settled section).
    pub fn is_settled(&self, id: EntityId, cx: &App) -> bool {
        self.settled.contains(&id) || self.auto_settled(id, cx)
    }

    /// Tab `id` was idle for `agents.auto_settle_days` and isn't pinned.
    fn auto_settled(&self, id: EntityId, cx: &App) -> bool {
        let days = cx.try_global::<crate::settings::AgentsConfig>().map_or(7, |c| c.auto_settle_days);
        !self.pinned.contains(&id)
            && !self.snoozed.contains_key(&id)
            && self.last_active.get(&id).is_some_and(|at| idle_past(*at, now_secs(), days))
    }

    /// How long ago tab `id` was last at work, when known.
    pub fn idle_for(&self, id: EntityId) -> Option<Duration> {
        self.last_active.get(&id).map(|at| Duration::from_secs(now_secs().saturating_sub(*at)))
    }

    /// Tab `id` went to `status`: a turn that starts, asks or ends is
    /// activity, which brings a settled thread back (T3 Code's rule).
    /// The agent of tab `id` finished a turn: what it did may be a commit or
    /// a push, which change no file the watcher sees in the worktree. Read
    /// the status of where it works again, and the details card's line.
    fn turn_ended(&mut self, id: EntityId, cx: &mut Context<Self>) {
        if !project_features(self.floating) {
            return;
        }
        let worktree = self.tabs.iter().find(|t| t.entity_id() == id).and_then(CenterTab::works).and_then(|w| w.worktree.clone());
        let view = worktree.and_then(|w| self.wt_changes.iter().find(|c| c.root == w).map(|c| c.view.clone()));
        view.unwrap_or_else(|| self.changes.clone()).update(cx, |c, cx| c.refresh(false, cx));
        if self.details_shown(cx).is_some() {
            self.details.update(cx, |d, cx| d.recheck_remote(cx));
        }
    }

    /// Read the git status shown again, unless that was done within
    /// [`RECHECK_GAP`] (`force`: whatever the gap).
    fn recheck_git(&mut self, force: bool, cx: &mut Context<Self>) {
        if !project_features(self.floating) || !force && self.rechecked.is_some_and(|t| t.elapsed() < RECHECK_GAP) {
            return;
        }
        self.rechecked = Some(Instant::now());
        self.shown_changes(cx).update(cx, |c, cx| c.refresh(false, cx));
    }

    /// The timer's tick, every [`REMOTE_EVERY`]: while the window is in
    /// front, the details card asks its remote what is new, and every
    /// [`RECHECK_EVERY`] (`local`) the status shown is read again.
    fn recheck_tick(&mut self, local: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        if local {
            self.recheck_git(false, cx);
        }
        if self.details_shown(cx).is_some() {
            self.details.update(cx, |d, cx| d.recheck_remote(cx));
        }
    }

    fn was_active(&mut self, id: EntityId, status: ActivityStatus, cx: &App) {
        let idle = self.auto_settled(id, cx);
        if status != ActivityStatus::None {
            self.last_active.insert(id, now_secs());
        }
        if status == ActivityStatus::Working && (self.settled.remove(&id) || idle) {
            self.ranks.insert(id, now_rank());
        }
        // A question ends a snooze, as a turn the user starts does. One that
        // goes on by itself, out of sight, doesn't (T3 Code's rules).
        if self.is_snoozed(id) {
            match status {
                ActivityStatus::Working | ActivityStatus::Blocked if self.tab_shown(id) => {
                    self.snoozed.remove(&id);
                },
                ActivityStatus::Blocked => {
                    self.snoozed.insert(id, now_secs());
                },
                _ => {},
            }
        }
    }

    /// Whether tab `ix` is a thread: an agent's, or a chat begun.
    fn agent_tab(&self, ix: usize, cx: &App) -> bool {
        match self.tabs.get(ix) {
            Some(CenterTab::Term(t)) => t.kind.agent().is_some() || t.view.read(cx).agent().is_some(),
            Some(CenterTab::Chat { view, .. }) => !view.read(cx).is_draft(),
            _ => false,
        }
    }

    /// Tab `ix` can be snoozed: a thread that doesn't wait for the user (that
    /// would wake it at once).
    fn can_snooze(&self, ix: usize, cx: &App) -> bool {
        let status = match self.tabs.get(ix) {
            Some(CenterTab::Term(t)) => t.view.read(cx).status(),
            Some(CenterTab::Chat { view, .. }) => view.read(cx).status(),
            _ => return false,
        };
        self.agent_tab(ix, cx) && status != ActivityStatus::Blocked
    }

    /// Until when tab `id` is snoozed, its time not yet come.
    pub fn snoozed_until(&self, id: EntityId) -> Option<u64> {
        self.snoozed.get(&id).copied().filter(|until| *until > now_secs())
    }

    fn is_snoozed(&self, id: EntityId) -> bool {
        self.snoozed_until(id).is_some()
    }

    /// Tab `id` woke from its snooze and wasn't seen since.
    pub fn woke(&self, id: EntityId) -> bool {
        self.snoozed.contains_key(&id) && !self.is_snoozed(id)
    }

    /// Put tab `id` away until `until` (Unix seconds).
    pub fn snooze(&mut self, id: EntityId, until: u64, cx: &mut Context<Self>) {
        self.snoozed.insert(id, until);
        self.settled.remove(&id);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// End tab `id`'s snooze, or its "Woke" mark. Its days to settle by
    /// itself start again.
    pub fn wake(&mut self, id: EntityId, cx: &mut Context<Self>) {
        if self.snoozed.remove(&id).is_some() {
            self.last_active.insert(id, now_secs());
            cx.emit(WorkspaceEvent::TabsChanged);
            cx.notify();
        }
    }

    /// The tabs shown that woke are seen.
    pub fn see_woken(&mut self, cx: &mut Context<Self>) {
        let seen: Vec<EntityId> = self.snoozed.keys().copied().filter(|id| self.woke(*id) && self.tab_shown(*id)).collect();
        for id in seen {
            self.wake(id, cx);
        }
    }

    /// `b` opening the snooze times of tab `id`.
    pub fn snooze_button(b: Button, ws: WeakEntity<Self>, id: EntityId) -> AnyElement {
        b.dropdown_menu(move |menu, window, cx| {
            let (presets, rows) = Self::snooze_rows();
            let ws = ws.clone();
            let items: template::MenuItems = Rc::new(move |name, entry| Self::snooze_item(&ws, id, &presets, name, entry));
            template::menu("menu.snooze", template::Scope::new("snooze-menu").list("snoozes", rows), menu, items, window, cx)
        })
        .into_any_element()
    }

    /// The snooze menu's times now, and their rows.
    fn snooze_rows() -> (Vec<crate::snooze::Preset>, Vec<template::Scope>) {
        let presets = crate::snooze::presets(chrono::Local::now());
        let rows = presets.iter().map(|p| template::Scope::default().var("label", p.label).var("time", p.when.clone())).collect();
        (presets, rows)
    }

    /// What item `name` of the snooze menu does to tab `id`.
    fn snooze_item(
        ws: &WeakEntity<Self>,
        id: EntityId,
        presets: &[crate::snooze::Preset],
        name: &str,
        entry: Option<usize>,
    ) -> Option<template::MenuHandler> {
        match name {
            "snooze" => {
                let preset = presets.get(entry?)?.clone();
                on_ws(ws, move |this, _, cx| {
                    if let Some(until) = preset.wake(now_secs()) {
                        this.snooze(id, until, cx);
                    }
                })
            },
            "snooze_custom" => {
                let ws = ws.clone();
                Some(Rc::new(move |_, window, cx| {
                    let ws = ws.clone();
                    let apply = Rc::new(move |until, _: &mut Window, cx: &mut App| {
                        let _ = ws.update(cx, |this, cx| this.snooze(id, until, cx));
                    });
                    crate::snooze::ask_custom(apply, window, cx);
                }))
            },
            _ => None,
        }
    }

    /// The tab shown.
    pub fn active_tab(&self) -> Option<EntityId> {
        self.tabs.get(self.active).map(CenterTab::entity_id)
    }

    /// Whether tab `id` is one of its tabs.
    pub fn has_tab(&self, id: EntityId) -> bool {
        self.tabs.iter().any(|t| t.entity_id() == id)
    }

    /// A chat with nothing sent yet: the one shown, else the first.
    fn draft(&self, cx: &App) -> Option<EntityId> {
        let is = |t: &CenterTab| matches!(t, CenterTab::Chat { view, .. } if view.read(cx).is_draft());
        self.tabs.get(self.active).filter(|t| is(t)).or_else(|| self.tabs.iter().find(|t| is(t))).map(CenterTab::entity_id)
    }

    /// New thread here (⌘⌥N): the draft there is (one per project, as in T3
    /// Code), else a new chat with the default agent (Claude when it has no
    /// chat); with `agents.open_as_chat` off, the default tab (⌘T) instead.
    pub fn new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.try_global::<crate::settings::AgentsConfig>().is_some_and(|c| c.open_as_chat) {
            return self.new_default_tab(window, cx);
        }
        if let Some(id) = self.draft(cx) {
            return self.show_tab(id, window, cx);
        }
        self.new_agent_chat(Self::draft_agent(cx), window, cx);
    }

    /// The agent a new thread begins with: the default one, Claude when that has no chat.
    fn draft_agent(cx: &App) -> AgentId {
        let kind = TabKind::default_tab(cx);
        kind.agent().filter(|_| chats(&kind)).cloned().unwrap_or_else(|| AgentId::new(tern_agent::CLAUDE))
    }

    /// Shown with no tab at all, it begins a new thread by itself, as T3 Code
    /// does. A layout of several empty panes was asked for: it stays.
    fn fill_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() || self.layout.panes().len() > 1 {
            return;
        }
        // After this draw, and after what else opens a tab now.
        cx.defer_in(window, |this, window, cx| {
            if !this.tabs.is_empty() || this.layout.panes().len() > 1 {
                return;
            }
            // Not `new_agent_chat`, which may ask for the account.
            let account = accounts::on(cx);
            let dialog = window.focused(cx).filter(|_| window.has_active_dialog(cx));
            this.add_chat(&Self::draft_agent(cx), &account, None, None, window, cx);
            if let Some(focus) = dialog {
                window.focus(&focus, cx);
            }
        });
    }

    /// Tab `ix` is a new thread nothing was typed in, and the only tab: closing
    /// it would only make another.
    fn is_lone_draft(&self, ix: usize, cx: &App) -> bool {
        let empty = |t: &CenterTab| matches!(t, CenterTab::Chat { view, .. } if view.read(cx).is_draft() && !view.read(cx).typed(cx));
        self.tabs.len() == 1 && self.layout.panes().len() == 1 && self.tabs.get(ix).is_some_and(empty)
    }

    /// A chat with `agent` as `account` holding `draft`, shown. It takes the
    /// place of an empty draft here.
    pub fn add_draft(
        &mut self,
        agent: &AgentId,
        account: &str,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ChatView>> {
        let old = self.tabs.iter().find_map(|t| match t {
            CenterTab::Chat { view, .. } if view.read(cx).is_draft() && !view.read(cx).typed(cx) => Some(t.entity_id()),
            _ => None,
        });
        self.add_chat(agent, account, None, None, window, cx);
        let Some(CenterTab::Chat { view, .. }) = self.tabs.get(self.active) else { return None };
        let view = view.clone();
        view.update(cx, |v, cx| v.set_draft(draft, window, cx));
        if let Some(old) = old {
            self.drop_tab(old, window, cx);
        }
        Some(view)
    }

    /// Close tab `id` without asking (a draft that moved elsewhere).
    pub fn drop_tab(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == id) {
            self.close_tab(ix, window, cx);
        }
    }

    /// Settle tab `id`, or bring it back to Active; kept in the session.
    /// A settled tab is no longer pinned.
    pub fn toggle_settle(&mut self, id: EntityId, cx: &mut Context<Self>) {
        if self.is_settled(id, cx) {
            self.settled.remove(&id);
            // One that settled by itself starts its days again.
            self.last_active.insert(id, now_secs());
            // Back, it is first, as a new one.
            self.ranks.insert(id, now_rank());
        } else {
            self.settled.insert(id);
            self.pinned.remove(&id);
            self.snoozed.remove(&id);
        }
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Open what the new chat dialog picked: a chat begun with its choice,
    /// or a terminal running the agent so (or a shell).
    pub fn launch(&mut self, launch: Launch, window: &mut Window, cx: &mut Context<Self>) {
        let Launch { choice, account, chat } = launch;
        let Some(agent) = choice.agent.clone() else { return self.add_tab(TabKind::Shell, window, cx) };
        let kind = TabKind::Agent(agent.clone());
        let account = account.unwrap_or_else(|| accounts::on(cx));
        if chat && chats(&kind) {
            self.add_draft(&agent, &account, Draft::begin(agent.clone(), &choice), window, cx);
            return;
        }
        let args = crate::agents::model_args(&agent, choice.model.as_deref(), choice.effort.as_deref());
        let account = if kind.is_claude() { account } else { accounts::DEFAULT.to_owned() };
        let ix = self.push_term(kind, None, None, None, &account, &args, window, cx);
        self.activate(ix, window, cx);
    }

    /// Open the default tab (see `TabKind::default_tab`).
    pub fn new_default_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(TabKind::default_tab(cx), window, cx);
    }

    /// Show the tab with entity `id` and give it focus.
    pub fn show_tab(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == id) {
            // Another pane filling the center would hide it.
            if self.zoomed.is_some_and(|z| z != self.pane_of(ix)) {
                self.zoomed = None;
            }
            self.activate(ix, window, cx);
        }
    }

    /// Open a tab running `agent`: a chat when `agents.open_as_chat` says so,
    /// else a terminal (Claude may ask which account first).
    pub fn new_agent_tab(&mut self, agent: AgentId, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(TabKind::Agent(agent), window, cx);
    }

    /// What tab `i` shows: its label, its name for drags, and a terminal's
    /// activity badge. Whole: the tab strip cuts them (`short_label`), the
    /// agents panel to its width.
    fn tab_info(&self, i: usize, cx: &App) -> (String, SharedString, Option<(&'static str, Hsla)>) {
        let theme = cx.theme();
        let t = match &self.tabs[i] {
            CenterTab::Term(t) => t,
            CenterTab::File { view, .. } => {
                let v = view.read(cx);
                let name = v.path().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dot = if v.is_dirty() { " ●" } else { "" };
                return (format!("{name}{dot}"), name.into(), None);
            },
            CenterTab::Diff(d) => {
                let path = d.read(cx).path();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                return (name.clone(), format!("± {name}").into(), None);
            },
            CenterTab::Scratch { view: s, .. } => {
                let s = s.read(cx);
                let dot = if s.is_dirty() { " ●" } else { "" };
                return (format!("{}{dot}", s.title()), s.title().to_string().into(), None);
            },
            CenterTab::Log { .. } => return ("Git Log".into(), "Git Log".into(), None),
            CenterTab::Panel { part, .. } => {
                let title = crate::dock::part_title(part);
                return (title.to_string(), title, None);
            },
            CenterTab::Browser { view, .. } => {
                let title = view.read(cx).title().to_string();
                return (title.clone(), title.into(), None);
            },
            CenterTab::Chat { view, .. } => {
                let v = view.read(cx);
                let label = v.title().to_owned();
                let badge = if v.waiting() { Some(("! ", theme.danger)) } else { None };
                return (label.clone(), format!("✦ {label}").into(), badge);
            },
        };
        let v = t.view.read(cx);
        let badge = match v.status() {
            // At work shows on its card in the agents panel, not on the tab.
            ActivityStatus::Working => ("", theme.warning),
            ActivityStatus::Blocked => ("! ", theme.danger),
            ActivityStatus::Done => ("✓ ", theme.success),
            ActivityStatus::None if t.rang => ("🔔 ", theme.warning),
            ActivityStatus::None => ("", theme.success),
        };
        let label = t.rename.as_ref().map_or_else(|| v.title().to_string(), |r| r.to_string());
        let prefix = if t.kind.agent().is_some() { "✦ " } else { "" };
        let name = format!("{prefix}{label}").into();
        (label, name, Some(badge))
    }

    /// Tab `i`'s whole name for the pane title, which cuts it to its own width.
    fn full_title(&self, i: usize, cx: &App) -> String {
        match &self.tabs[i] {
            CenterTab::Term(t) => t.rename.as_ref().map_or_else(|| t.view.read(cx).title().to_string(), |r| r.to_string()),
            _ => self.tab_info(i, cx).0,
        }
    }

    /// Whether tab `i` is the preview tab (shown in italics).
    fn is_preview(&self, i: usize, cx: &App) -> bool {
        self.preview_ix(cx) == Some(i)
    }

    /// What tab `i` holds, for a template to pick its icon by.
    fn tab_kind(&self, i: usize, cx: &App) -> &'static str {
        match &self.tabs[i] {
            CenterTab::Term(t) if t.kind.agent().is_some() || t.view.read(cx).agent().is_some() => "agent",
            CenterTab::Term(_) => "shell",
            CenterTab::File { .. } => "file",
            CenterTab::Scratch { .. } => "scratch",
            CenterTab::Diff(_) => "diff",
            CenterTab::Log { .. } => "log",
            CenterTab::Chat { .. } => "chat",
            CenterTab::Browser { .. } => "browser",
            CenterTab::Panel { .. } => "panel",
        }
    }

    /// Tab `i`'s icon, so every tab's label starts at the same place: a
    /// terminal's agent (else its kind's), a file's type, a diff's.
    fn tab_icon(&self, i: usize, mono: Option<Hsla>, cx: &App) -> Option<AnyElement> {
        let theme = cx.theme();
        let mono = mono.unwrap_or(theme.muted_foreground);
        let file = |path: Option<&Path>| {
            let name = path.and_then(Path::file_name).map(|n| n.to_string_lossy()).unwrap_or_default();
            let (icon, color) = file_icons::file_icon(&name, theme);
            Icon::new(icon).text_color(color).small().flex_shrink_0().into_any_element()
        };
        let t = match &self.tabs[i] {
            CenterTab::Term(t) => t,
            CenterTab::File { view, .. } => return Some(file(view.read(cx).path())),
            CenterTab::Scratch { view, .. } => return Some(file(Some(view.read(cx).path()))),
            CenterTab::Diff(_) => {
                return Some(Icon::new(AssetIcon::FileDiff).text_color(mono).small().flex_shrink_0().into_any_element());
            },
            CenterTab::Log { .. } => {
                return Some(Icon::new(AssetIcon::GitCommitHorizontal).text_color(mono).small().flex_shrink_0().into_any_element());
            },
            CenterTab::Chat { view, .. } => return Some(crate::agents::agent_icon(&view.read(cx).agent(), theme)),
            CenterTab::Browser { .. } => {
                return Some(Icon::new(AssetIcon::Globe).text_color(mono).small().flex_shrink_0().into_any_element());
            },
            CenterTab::Panel { part, .. } => {
                let icon = Icon::default().path(template::icon_path(crate::dock::part_icon(part)));
                return Some(icon.text_color(mono).small().flex_shrink_0().into_any_element());
            },
        };
        let agent = t.view.read(cx).agent().or_else(|| t.kind.agent().cloned());
        Some(match agent {
            Some(a) => crate::agents::agent_icon(&a, theme),
            None => Icon::new(AssetIcon::SquareTerminal).text_color(mono).small().flex_shrink_0().into_any_element(),
        })
    }

    /// The tool strip button of `part`: its icon, whether its panel shows,
    /// its tooltip.
    fn part_button(&self, part: &str) -> Option<(&'static str, bool, String)> {
        let shortcut = crate::platform::shortcut;
        let (on, tooltip) = match part {
            "explorer" => (self.show_explorer, format!("Explorer ({})", shortcut("⌘B"))),
            "scratches" => (self.show_scratches, format!("Scratches ({})", shortcut("⌘⇧S"))),
            "changes" => (self.show_changes, format!("Changes ({})", shortcut("⌘⇧G"))),
            "shells" => (self.show_shells, "Shells".to_owned()),
            "services" => (self.show_services, "Services".to_owned()),
            "history" => (self.show_history, "Session History".to_owned()),
            "system" => (self.show_system, "System".to_owned()),
            "usage" => (self.show_usage, "Usage".to_owned()),
            "workspace_status" => (self.show_workspace_status, "Workspace Status".to_owned()),
            "agents" => (self.show_agents, "Agents".to_owned()),
            _ => return None,
        };
        Some((crate::dock::part_icon(part), on, tooltip))
    }

    /// This workspace's values for every template: `<part>_on` says a panel
    /// shows, `editing_layout` that the layout is edited.
    pub fn shared_values(&self, cx: &App) -> Vec<(&'static str, template::Value)> {
        let on = |name, part| (name, self.part_button(part).is_some_and(|(_, on, _)| on).into());
        let (background, settings_error) = self.title_status(cx);
        vec![
            ("background_status", background.into()),
            ("settings_error", settings_error.into()),
            on("explorer_on", "explorer"),
            ("right_panel_on", self.right_panel_on(cx).into()),
            ("right_panel_key", crate::platform::shortcut("⌘⌥B").to_string().into()),
            on("scratches_on", "scratches"),
            on("changes_on", "changes"),
            on("shells_on", "shells"),
            on("services_on", "services"),
            on("history_on", "history"),
            on("system_on", "system"),
            on("usage_on", "usage"),
            on("agents_on", "agents"),
            ("editing_layout", crate::dock::editing(cx).into()),
        ]
    }

    /// The buttons of the panels docked on the right, for the main window's
    /// title bar (template `title_bar`, list `parts`), with what each does.
    pub fn title_parts(&mut self, cx: &mut Context<Self>) -> (Vec<template::Scope>, Vec<TitleClick>) {
        let arrangement = self.arrangement(cx);
        let parts = self.strip_parts("right", arrangement.as_deref(), cx);
        let me = cx.entity().downgrade();
        parts
            .into_iter()
            .map(|(p, (icon, on, tooltip))| {
                let toggle = Self::strip_toggle(&p);
                let me = me.clone();
                let click: TitleClick = Rc::new(move |w, cx| {
                    let _ = me.update(cx, |this, cx| toggle(this, w, cx));
                });
                (
                    template::Scope::new(format!("part-{p}"))
                        .var("part", p.as_str())
                        .var("icon", icon)
                        .var("on", on)
                        .var("tooltip", tooltip),
                    click,
                )
            })
            .unzip()
    }

    /// What the title bar says is wrong: with the background terminals
    /// (empty while they run in this build's daemon), with the settings
    /// (empty without a problem).
    pub fn title_status(&self, cx: &App) -> (String, String) {
        let background = match self.services.mux.server_version() {
            // An update's new UI keeps talking to the old daemon until
            // its terminals end.
            Some(v) if v != env!("CARGO_PKG_VERSION") => format!("Background: Tern {v} (updates once its terminals end)"),
            Some(_) if self.services.mux.server_same_build() == Some(false) => {
                "Background: an older build (updates once its terminals end)".to_owned()
            },
            Some(_) => String::new(),
            None => "Background: unavailable".to_owned(),
        };
        let mut settings_error: Vec<String> =
            cx.try_global::<crate::settings::SettingsStatus>().and_then(|s| s.error.as_ref().map(|e| e.to_string())).into_iter().collect();
        settings_error.extend(self.arrange_problems.iter().cloned());
        (background, settings_error.join("; "))
    }

    /// Hide the panels on the right side, or show again those it hid (the
    /// first there when none): T3 Code's right panel toggle (⌘⌥B).
    fn toggle_right_panel(&mut self, _: &ToggleRightPanel, window: &mut Window, cx: &mut Context<Self>) {
        let arrangement = self.arrangement(cx);
        if self.tabs_dock.is_some() {
            self.right_open = !self.right_open && project_features(self.floating);
            // With no tab it lists the panels, each opened by its letter.
            if self.right_open && self.right_tabs().0.is_empty() {
                window.focus(&self.launcher, cx);
            } else if !self.right_open && self.launcher.is_focused(window) {
                self.focus_active(window, cx);
            }
            return self.panels_changed(cx);
        }
        let parts = self.right_dock_parts(arrangement.as_deref(), cx);
        let shown: Vec<String> = parts.iter().filter(|(_, (_, on, _))| *on).map(|(p, _)| p.clone()).collect();
        let flip = if shown.is_empty() {
            let back: Vec<String> =
                std::mem::take(&mut self.right_hidden).into_iter().filter(|p| parts.iter().any(|(q, _)| q == p)).collect();
            if back.is_empty() { parts.first().map(|(p, _)| vec![p.clone()]).unwrap_or_default() } else { back }
        } else {
            self.right_hidden = shown.clone();
            shown
        };
        for p in flip {
            Self::strip_toggle(&p)(self, window, cx);
        }
    }

    /// Whether a panel on the right side shows (as last laid out).
    fn right_panel_on(&self, cx: &App) -> bool {
        if self.tabs_dock.is_some() {
            return self.right_open;
        }
        self.right_dock_parts(self.arranged.as_deref(), cx).iter().any(|(_, (_, on, _))| *on)
    }

    /// The parts in the dock named `right` (the built-in one's without an
    /// arrangement), with their buttons.
    fn right_dock_parts(&self, arrangement: Option<&Arrangement>, cx: &App) -> Vec<(String, (&'static str, bool, String))> {
        let parts: Vec<String> = match arrangement {
            Some(a) => {
                let docked = a.docks.get("right").cloned().flatten();
                let parts: Vec<String> = docked.iter().flat_map(|t| t.parts()).map(str::to_owned).collect();
                a.with_group_parts(parts)
            },
            None => ["explorer", "changes", "scratches", "shells", "services", "history"].map(String::from).to_vec(),
        };
        let widget = |p: &str| cx.try_global::<template::Templates>().is_some_and(|t| t.is_widget(p));
        parts.into_iter().filter(|p| !widget(p)).filter_map(|p| self.part_button(&p).map(|b| (p, b))).collect()
    }

    /// What the strip button of `part` does: toggle its panel.
    fn strip_toggle(part: &str) -> fn(&mut Self, &mut Window, &mut Context<Self>) {
        match part {
            "explorer" => |this, w, cx| this.toggle_explorer(&ToggleExplorer, w, cx),
            "scratches" => |this, w, cx| this.toggle_scratches(&ToggleScratches, w, cx),
            "shells" => |this, w, cx| this.toggle_shells(&ToggleShells, w, cx),
            "services" => |this, w, cx| this.toggle_services(&ToggleServices, w, cx),
            "history" => |this, w, cx| this.toggle_history(&ToggleHistory, w, cx),
            "system" => |this, w, cx| this.toggle_system(&ToggleSystem, w, cx),
            "usage" => |this, w, cx| this.toggle_usage(&ToggleUsage, w, cx),
            "workspace_status" => |this, w, cx| this.toggle_workspace_status(&ToggleWorkspaceStatus, w, cx),
            "agents" => |this, w, cx| this.toggle_agents(&ToggleAgents, w, cx),
            _ => |this, w, cx| this.toggle_changes(&ToggleChanges, w, cx),
        }
    }

    /// The parts with a button on the `left` or `right` strip: those in the
    /// docks it shows, in their order (the built-in sides without an
    /// arrangement), with their buttons.
    fn strip_parts(&self, side: &str, arrangement: Option<&Arrangement>, cx: &App) -> Vec<(String, (&'static str, bool, String))> {
        let parts: Vec<String> = match (arrangement, cx.try_global::<template::Templates>()) {
            (Some(a), Some(t)) => t
                .docks("workspace")
                .iter()
                .filter(|d| t.dock_strip("workspace", &d.name).as_deref() == Some(side))
                .flat_map(|d| {
                    let docked = a.docks.get(&d.name).cloned().flatten();
                    let mut parts: Vec<String> = docked.iter().flat_map(|t| t.parts()).map(str::to_owned).collect();
                    // A floating part's button stays with the dock it came from, as does one in the center.
                    parts.extend(a.floating.iter().filter(|(_, f)| f.from == *d.name).map(|(p, _)| p.clone()));
                    parts.extend(a.center.iter().filter(|(_, from)| **from == *d.name).map(|(p, _)| p.clone()));
                    // The panels in a group have their buttons where the group's is.
                    a.with_group_parts(parts)
                })
                .collect(),
            _ if side == "left" => vec!["explorer".into(), "scratches".into()],
            _ => vec!["changes".into(), "shells".into(), "services".into(), "history".into()],
        };
        // Widgets are shown and hidden from the Widgets list, not the strips.
        let widget = |p: &str| cx.try_global::<template::Templates>().is_some_and(|t| t.is_widget(p));
        parts.into_iter().filter(|p| !widget(p)).filter_map(|p| self.part_button(&p).map(|b| (p, b))).collect()
    }

    /// The `left` tool strip, IntelliJ style (template `tool_strip.left`):
    /// a button per part in the docks it shows. Each toggles its panel, so a
    /// hidden panel is one click away. The right one's buttons sit in the
    /// main window's title bar (see `title_parts`).
    fn strip(&self, side: &str, arrangement: Option<&Arrangement>, cx: &mut Context<Self>) -> AnyElement {
        let parts = self.strip_parts(side, arrangement, cx);
        let items = parts
            .iter()
            .map(|(p, (icon, on, tooltip))| {
                template::Scope::new("strip").var("part", p.as_str()).var("icon", *icon).var("on", *on).var("tooltip", tooltip.as_str())
            })
            .collect();
        let name = if side == "left" { "tool_strip.left" } else { "tool_strip.right" };
        let scope = template::Scope::new(name).list("parts", items);
        template::render(
            name,
            scope,
            &mut |frame, ix, f| match (frame, ix.and_then(|i| parts.get(i)), f) {
                ("part", Some((part, _)), Framed::Button(b)) => {
                    let toggle = Self::strip_toggle(part);
                    b.on_click(cx.listener(move |this, _, w, cx| toggle(this, w, cx))).into_any_element()
                },
                (_, _, f) => f.into_any_element(),
            },
            cx,
        )
    }

    /// The values `pane.buttons` reads for pane `pane`, on `scope`.
    fn pane_vars(&self, pane: PaneId, scope: template::Scope, cx: &App) -> template::Scope {
        let shortcut = |k| crate::platform::shortcut(k).to_string();
        let merged = crate::main_window::title_merged(cx);
        // The Claude tab it shows can switch terminal ⇄ chat.
        let switch = self.pane_active_ix(pane).and_then(|ix| self.agent_view_switch(ix));
        // The top left pane has the button that brings the agents panel back.
        let top_left = self.zoomed.unwrap_or_else(|| self.layout.top_left()) == pane;
        let sidebar_hidden = !self.show_agents && project_features(self.floating) && top_left;
        scope
            .var("panes", self.layout.panes().len())
            .var("to_chat", switch == Some(true))
            .var("to_terminal", switch == Some(false))
            .var("zoomed", self.zoomed == Some(pane))
            // The pane layout menu sits on the top right pane; with the title bar
            // merged (macOS), the window menu too, and the top left one keeps the
            // traffic lights' corner free when no agents panel is left of it.
            .var("corner", self.zoomed.unwrap_or_else(|| self.layout.top_right()) == pane)
            .var("window_top", merged && (self.zoomed == Some(pane) || self.layout.rects().iter().any(|(p, r)| *p == pane && r[1] <= 0.)))
            .var("traffic_lights", merged && sidebar_hidden)
            .var("sidebar_hidden", sidebar_hidden)
            .var("can_panel", project_features(self.floating))
            .var("details_key", shortcut("⌘⇧B"))
            .var("details_on", self.details_shown(cx).is_some())
            .var("split_key", shortcut("⌘\\"))
            .var("zoom_key", shortcut("⌘⇧↩"))
            .var("close_key", shortcut("⌘W"))
            .var("borders", self.borders())
    }

    /// The values that name the project shown (its mark, color and name), on
    /// `scope`; none in the floating workspace, which is no project.
    fn project_vars(&self, scope: template::Scope, cx: &App) -> template::Scope {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        // A Tern worktree's folder (`REPO/.worktrees/NAME`) is its
        // repository's project, in worktree NAME.
        let repo = self.root.parent().filter(|p| p.file_name().is_some_and(|n| n == tern_fs::worktree::DIR)).and_then(Path::parent);
        let (project, own) = match repo.and_then(name) {
            _ if !project_features(self.floating) => (String::new(), None),
            Some(repo) => (repo, name(&self.root)),
            None => (self.name(), None),
        };
        let color = project_color(&project, cx.theme().is_dark());
        // The worktree the shown tab works in, after the project's name.
        let worktree = match self.changes_shown(cx) {
            ChangesPick::Worktree(w) if project_features(self.floating) => name(&w),
            _ => own,
        };
        scope
            .var("worktree", worktree.unwrap_or_default())
            .var("has_project", !project.is_empty())
            .var("project_bg", color.opacity(0.14))
            .var("project_text", color)
            .var("mark", monogram(&project))
            .var("project", project)
    }

    /// The button that opens the details card; the card knows where it is.
    fn details_button(&self, b: Button, cx: &Context<Self>) -> AnyElement {
        let at = self.details.read(cx).button();
        let b = b.on_click(cx.listener(|this, _, window, cx| this.toggle_details(window, cx)));
        div().relative().child(b).child(details_card::spot(move |r| *at.borrow_mut() = r)).into_any_element()
    }

    /// What pane `pane`'s buttons do (`pane.buttons`, `pane.new_tab`,
    /// `pane.empty`); `f` back when `name` is none of them.
    #[allow(clippy::result_large_err)] // `Framed` is gpui's builders, which move by value.
    fn pane_frame(ws: &WeakEntity<Self>, pane: PaneId, name: &str, f: Framed) -> Result<AnyElement, Framed> {
        type Act = fn(&mut Workspace, PaneId, &mut Window, &mut Context<Workspace>);
        let Framed::Button(b) = f else { return Err(f) };
        let on = |act: Act| on_event(ws, move |this, _: &ClickEvent, window, cx| act(this, pane, window, cx));
        Ok(match name {
            "split" => b.on_click(on(|this, pane, window, cx| {
                this.focus_pane_state(pane);
                let ix = this.pane_active_ix(pane).unwrap_or(this.active);
                this.split(ix, Edge::Right, window, cx);
            })),
            "zoom" => b.on_click(on(|this, pane, window, cx| {
                this.focus_pane(pane, window, cx);
                this.toggle_zoom(cx);
            })),
            "close_pane" => b.on_click(on(|this, pane, window, cx| this.close_pane(pane, window, cx))),
            "switch_view" => b.on_click(on(|this, pane, window, cx| {
                this.focus_pane_state(pane);
                if let Some(ix) = this.pane_active_ix(pane) {
                    this.switch_agent_view(ix, window, cx);
                }
            })),
            "new_default" => b.on_click(on(|this, pane, window, cx| {
                this.focus_pane_state(pane);
                this.add_tab(TabKind::default_tab(cx), window, cx);
            })),
            "new_claude" => b.on_click(on(|this, pane, window, cx| {
                this.focus_pane_state(pane);
                this.add_tab(TabKind::claude(), window, cx);
            })),
            "new_shell" => b.on_click(on(|this, pane, window, cx| {
                this.focus_pane_state(pane);
                this.add_tab(TabKind::Shell, window, cx);
            })),
            "pane_layout" => return Ok(Self::pane_layout_menu(b, ws.clone()).into_any_element()),
            "new_tab" => return Ok(NewTabButton::new(b, ws.clone(), Some(pane)).into_any_element()),
            _ => return Err(Framed::Button(b)),
        }
        .into_any_element())
    }

    /// The pane layout button's menu on `b`.
    pub fn pane_layout_menu(b: Button, ws: WeakEntity<Self>) -> impl IntoElement {
        b.dropdown_menu(move |menu, window, cx| {
            let Some(this) = ws.upgrade() else { return menu };
            let scope = this.read(cx).layout_menus(template::Scope::new("pane-layout"));
            let ws = ws.clone();
            template::menu("menu.pane_layout", scope, menu, Rc::new(move |n, e| Self::layout_item(&ws, n, e)), window, cx)
        })
    }

    /// The menu of a tab bar's empty space (`menu.tab_bar`): the layouts,
    /// the widgets, Claude's options.
    fn bar_menu(ws: &WeakEntity<Self>, this: &Self, cx: &App) -> (&'static str, template::Scope, template::MenuItems) {
        let rows = this.widget_rows(cx);
        let widgets = rows.iter().map(|(_, _, label, on)| template::Scope::default().var("label", label.as_str()).var("on", *on)).collect();
        let scope = this
            .layout_menus(template::Scope::new("tab-bar"))
            .var("has_widgets", !rows.is_empty())
            .list("widgets", widgets)
            .list("flags", claude_flags());
        let ws = ws.clone();
        let items: template::MenuItems = Rc::new(move |name, entry| match name {
            "widget" => {
                let part = rows.get(entry?)?.0;
                on_ws(&ws, move |this, _, cx| this.toggle_widget(part, cx))
            },
            _ => Self::claude_item(&ws, name, entry).or_else(|| Self::layout_item(&ws, name, entry)),
        });
        ("menu.tab_bar", scope, items)
    }

    /// What the items of Claude's options in a menu do.
    fn claude_item(ws: &WeakEntity<Self>, name: &str, entry: Option<usize>) -> Option<template::MenuHandler> {
        match name {
            "flag" => {
                let (_, flag) = *CLAUDE_FLAGS.get(entry?)?;
                Some(Rc::new(move |_, _, _| {
                    window_state::set_claude_args(&window_state::toggle_flag(&window_state::claude_args(), flag));
                }))
            },
            "edit_args" => on_ws(ws, |this, window, cx| this.edit_claude_args(window, cx)),
            _ => None,
        }
    }

    /// The tabs but the shown one, for the + menu's search.
    pub fn other_tabs(&self, cx: &App) -> Vec<(EntityId, String)> {
        let tabs = self.tabs.iter().enumerate().filter(|(i, _)| *i != self.active);
        tabs.map(|(i, t)| (t.entity_id(), self.full_title(i, cx))).collect()
    }

    /// Tab `id`'s icon.
    pub fn tab_mark(&self, id: EntityId, cx: &App) -> Option<AnyElement> {
        let i = self.tabs.iter().position(|t| t.entity_id() == id)?;
        self.tab_icon(i, None, cx)
    }

    /// Open what the + menu picked, in pane `pane` (None: the focused one).
    pub fn open_from_menu(&mut self, open: Open, pane: Option<PaneId>, window: &mut Window, cx: &mut Context<Self>) {
        // A tab there is shows where it is.
        if let (Some(pane), false) = (pane, matches!(open, Open::Tab(_))) {
            self.focus_pane_state(pane);
        }
        match open {
            Open::Tab(id) => self.show_tab(id, window, cx),
            Open::Tool(Tool::Terminal) => self.add_tab(TabKind::Shell, window, cx),
            Open::Tool(Tool::Scratch) => self.new_scratch("txt", window, cx),
            Open::Tool(Tool::Markdown) => self.new_scratch("md", window, cx),
            Open::Tool(Tool::GitLog) => self.open_git_log(window, cx),
            Open::Tool(Tool::NewChat) => window.defer(cx, |window, cx| window.dispatch_action(Box::new(crate::main_window::NewThread), cx)),
            Open::Tool(Tool::Browser) => self.new_browser_tab(window, cx),
            Open::Chat(agent) => self.new_agent_chat(agent, window, cx),
            Open::Terminal(agent) => self.add_term_tab(TabKind::Agent(agent), window, cx),
            Open::Options(agent) => {
                let ask = crate::main_window::NewThreadWith(agent.to_string().into());
                window.defer(cx, move |window, cx| window.dispatch_action(Box::new(ask), cx));
            },
            Open::Session(id) => {
                let shown = self.tabs.iter().position(|t| matches!(t, CenterTab::Chat { view, .. } if view.read(cx).session() == id));
                match shown {
                    Some(ix) => self.activate(ix, window, cx),
                    None => {
                        let account = accounts::on(cx);
                        self.add_chat(&AgentId::new(tern_agent::CLAUDE), &account, Some(id), None, window, cx);
                    },
                }
            },
            Open::File(path) => self.open_file(path, false, window, cx),
            Open::Scratch(path) => self.open_scratch(path, window, cx),
            Open::Url(url) if crate::browser::in_tab(&url, false, cx) => self.open_browser(url, window, cx),
            Open::Url(url) => cx.open_url(&url),
        }
    }

    /// The entries of a tab list for `slots`: what each is, and its values
    /// for the tab and group templates. `mono` gives a tab's icon color by
    /// whether it is the shown one.
    fn tab_entries(&self, slots: &[Slot], mono: impl Fn(bool) -> Option<Hsla>, cx: &App) -> (Vec<TabEntry>, Vec<template::Scope>) {
        let close_key = crate::platform::shortcut("⌘W").to_string();
        let mut entries = vec![];
        let mut scopes = vec![];
        for slot in slots {
            match *slot {
                Slot::Group(g) => {
                    let Some(group) = self.group(g) else { continue };
                    let tabs = self.group_tabs(g).map_or(0, |r| r.len());
                    let count = group.collapsed.then_some(tabs);
                    let name = group.name.clone();
                    let text = match count {
                        Some(n) if name.is_empty() => n.to_string(),
                        Some(n) => format!("{name}  {n}"),
                        None => name.to_string(),
                    };
                    let color = group_color(group.color);
                    scopes.push(
                        template::Scope::new(format!("group-{g}"))
                            .var("group", true)
                            .var("name", name.clone())
                            .var("text", text)
                            .var("collapsed", group.collapsed)
                            .var("open", !group.collapsed && tabs > 0)
                            .var("count", tabs)
                            .var("group_color", color),
                    );
                    entries.push(TabEntry { slot: *slot, name: name.clone(), label: group.title().into(), color, tab: None });
                },
                Slot::Tab(i) => {
                    let (label, name, badge) = self.tab_info(i, cx);
                    let (label, name) = (short_label(label), short_label(name.to_string()).into());
                    let active = self.pane_active_ix(self.pane_of(i)) == Some(i);
                    let group = self.group_of(i).and_then(|g| Some((self.group(g)?, self.group_tabs(g)?)));
                    let mut scope = template::Scope::new(format!("tab-{}", self.tabs[i].entity_id().as_u64()))
                        .var("label", label.clone())
                        .var("active", active)
                        .var("preview", self.is_preview(i, cx))
                        .var("grouped", group.is_some())
                        .var("close_key", close_key.clone())
                        .var("kind", self.tab_kind(i, cx))
                        .var("lone_draft", self.is_lone_draft(i, cx))
                        .slot_opt("icon", self.tab_icon(i, mono(active), cx));
                    if let Some((b, color)) = badge.filter(|(b, _)| !b.is_empty()) {
                        scope = scope.var("badge", b.trim()).var("badge_color", color);
                    }
                    let mut color = Hsla::default();
                    if let Some((g, r)) = group {
                        color = group_color(g.color);
                        scope = scope.var("group_color", color).var("group_first", i == r.start).var("group_last", i + 1 == r.end);
                    }
                    scopes.push(scope);
                    entries.push(TabEntry { slot: *slot, name, label: label.into(), color, tab: Some(self.tabs[i].entity_id()) });
                },
            }
        }
        (entries, scopes)
    }

    /// What the boxes of a tab list do (`pane_tab_bar`, `vertical_tabs`):
    /// tabs and group chips, their close buttons, the space after them, the
    /// right-click menu on `root`; the pane's buttons. `f` back for others.
    #[allow(clippy::result_large_err)] // As `pane_frame`.
    fn tab_list_frame(
        ws: &WeakEntity<Self>,
        pane: PaneId,
        entries: &[TabEntry],
        handle: &Option<DraggedPart>,
        move_window: bool,
        (name, ix, f): (&str, Option<usize>, Framed),
    ) -> Result<AnyElement, Framed> {
        let drop_bg = |cx: &App| cx.theme().list_hover;
        let entry = ix.and_then(|ix| entries.get(ix));
        Ok(match (name, f, entry) {
            ("root", Framed::Box(d), _) => Self::tab_menu_frame(d, pane, ws).into_any_element(),
            ("end", Framed::Box(d), _) => {
                let d = d.id(("tabs-end", pane as usize));
                match handle.clone() {
                    // With no title bar, its empty space moves the window, as a title bar's does.
                    _ if move_window => d.on_mouse_down(MouseButton::Left, |ev, window, _| {
                        if ev.click_count == 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    }),
                    // Else it drags the whole pane.
                    Some(p) => d.on_drag(p, crate::dock::start_drag),
                    None => d,
                }
            }
            .drag_over::<DraggedTab>(move |s, _, _, cx| s.bg(drop_bg(cx)))
            .drag_over::<DraggedGroup>(move |s, _, _, cx| s.bg(drop_bg(cx)))
            .on_drop(on_event(ws, move |this, d: &DraggedTab, window, cx| this.move_tab_to_pane(d.tab, pane, window, cx)))
            .on_drop(on_event(ws, move |this, d: &DraggedGroup, _, cx| {
                this.move_group(d.group, this.tabs.len(), cx);
                this.set_group_pane(d.group, pane);
                this.groups_changed(cx);
            }))
            .into_any_element(),
            ("tab", Framed::Box(d), Some(&TabEntry { slot: Slot::Tab(i), ref name, tab: Some(tab), .. })) => {
                let drag = DraggedTab { tab, name: name.clone() };
                d.id(("tab", i))
                    .on_click(on_event(ws, move |this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() > 1 {
                            this.pin_tab(i, cx);
                        }
                        this.activate(i, window, cx);
                    }))
                    .on_mouse_down(MouseButton::Right, on_event(ws, move |this, _: &MouseDownEvent, _, _| this.menu_tab = Some(i)))
                    .on_drag(drag, Self::drag_start(ws.clone()))
                    .drag_over::<DraggedTab>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                    .drag_over::<DraggedGroup>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                    .on_drop(on_event(ws, move |this, d: &DraggedTab, window, cx| {
                        let join = this.group_of(i);
                        this.move_tab(d.tab, i, join, window, cx);
                    }))
                    .on_drop(on_event(ws, move |this, d: &DraggedGroup, _, cx| this.move_group(d.group, i, cx)))
                    .into_any_element()
            },
            ("chip" | "group", Framed::Box(d), Some(&TabEntry { slot: Slot::Group(g), ref name, color, .. })) => {
                let drag = DraggedGroup { group: g, name: name.clone(), color };
                d.id(("group", g as usize))
                    .on_click(on_event(ws, move |this, _: &ClickEvent, window, cx| this.toggle_group(g, window, cx)))
                    .on_mouse_down(MouseButton::Right, on_event(ws, move |this, _: &MouseDownEvent, _, _| this.menu_group = Some(g)))
                    .on_drag(drag, Self::drag_start(ws.clone()))
                    .drag_over::<DraggedTab>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                    .drag_over::<DraggedGroup>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                    .on_drop(on_event(ws, move |this, d: &DraggedTab, window, cx| this.move_tab_to_group(d.tab, g, window, cx)))
                    .on_drop(on_event(ws, move |this, d: &DraggedGroup, _, cx| {
                        if let Some(r) = this.group_tabs(g) {
                            this.move_group(d.group, r.start, cx);
                        }
                    }))
                    .into_any_element()
            },
            ("close", Framed::Button(b), Some(&TabEntry { slot: Slot::Tab(i), .. })) => b
                .on_click(on_event(ws, move |this, _: &ClickEvent, window, cx| {
                    // Don't let the tab's own click activate it.
                    cx.stop_propagation();
                    this.request_close_tab(i, window, cx);
                }))
                .into_any_element(),
            (name, f, _) => return Self::pane_frame(ws, pane, name, f),
        })
    }

    /// `d` with the tab bar's right-click menu: the tab or group menu, picked
    /// by what was clicked; the tab layouts on empty space.
    fn tab_menu_frame(d: Div, pane: PaneId, ws: &WeakEntity<Self>) -> impl IntoElement {
        let menu_ws = ws.clone();
        d.id(("tab-menu", pane as usize))
            // Before the tabs' own handlers pick what the menu is for.
            .capture_any_mouse_down(on_event(ws, |this, ev: &MouseDownEvent, _, _| {
                if ev.button == MouseButton::Right {
                    this.menu_tab = None;
                    this.menu_group = None;
                }
            }))
            .context_menu(move |menu, window, cx| {
                let ws = &menu_ws;
                let Some(this) = ws.upgrade() else { return menu };
                let this = this.read(cx);
                let (name, scope, items) = if let Some(g) = this.menu_group.filter(|&g| this.group(g).is_some()) {
                    Self::group_menu(ws, g, this)
                } else if let Some(ix) = this.menu_tab.filter(|&ix| ix < this.tabs.len()) {
                    Self::tab_menu(ws, ix, this, cx)
                } else {
                    Self::bar_menu(ws, this, cx)
                };
                template::menu(name, scope, menu, items, window, cx)
            })
    }

    /// Pane `pane`'s header in the Title Only layout (`pane_header`, T3
    /// Code's): the project, its tab's title (a menu of the pane's tabs and
    /// the tab's own items), the pane's buttons.
    fn render_pane_header(&self, pane: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let slots = self.slots_in(pane);
        let shown = self.pane_active_ix(pane);
        let (entries, _) = self.tab_entries(&slots, |_| None, cx);
        let title = shown.and_then(|ix| entries.iter().find(|e| e.slot == Slot::Tab(ix))).map(|e| e.label.clone()).unwrap_or_default();
        let scope = self.pane_vars(pane, template::Scope::new(format!("pane-header-{pane}")), cx);
        let scope = self.project_vars(scope, cx).var("title", title);
        let ws = cx.entity().downgrade();
        let handle = self.pane_handle(pane, cx);
        let merged = crate::main_window::title_merged(cx);
        template::render(
            "pane_header",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("bar", Framed::Box(d)) => Self::tab_menu_frame(d, pane, &ws).into_any_element(),
                ("project", Framed::Box(d)) => d
                    .id(("pane-header-project", pane as usize))
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::main_window::NewThread), cx))
                    .into_any_element(),
                ("title_menu", Framed::Button(b)) => {
                    let ws = ws.clone();
                    let menu: Vec<(Slot, SharedString)> = entries.iter().map(|e| (e.slot, e.label.clone())).collect();
                    b.dropdown_caret(true)
                        .dropdown_menu(move |m, window, cx| {
                            let tabs = menu
                                .iter()
                                .map(|(slot, label)| {
                                    template::Scope::default().var("label", label.clone()).var("on", shown.map(Slot::Tab) == Some(*slot))
                                })
                                .collect();
                            let slots: Vec<Slot> = menu.iter().map(|(slot, _)| *slot).collect();
                            let (scope, inner) = match ws.upgrade() {
                                Some(this) => {
                                    let this = this.read(cx);
                                    match shown.filter(|&ix| ix < this.tabs.len()) {
                                        Some(ix) => {
                                            let (_, scope, inner) = Self::tab_menu(&ws, ix, this, cx);
                                            (scope.var("has_tab", true), Some(inner))
                                        },
                                        None => (template::Scope::new("pane-header-menu"), None),
                                    }
                                },
                                None => (template::Scope::new("pane-header-menu"), None),
                            };
                            let ws = ws.clone();
                            let items: template::MenuItems = Rc::new(move |name, entry| {
                                if name == "show" {
                                    let slot = *slots.get(entry?)?;
                                    return on_ws(&ws, move |this, window, cx| match slot {
                                        Slot::Group(g) => this.toggle_group(g, window, cx),
                                        Slot::Tab(i) => this.activate(i, window, cx),
                                    });
                                }
                                inner.as_ref().and_then(|f| f(name, entry))
                            });
                            template::menu("menu.pane_header", scope.list("tabs", tabs), m.scrollable(true), items, window, cx)
                        })
                        .into_any_element()
                },
                ("details", Framed::Button(b)) => self.details_button(b, cx),
                (name, f) => {
                    Self::tab_list_frame(&ws, pane, &entries, &handle, merged, (name, ix, f)).unwrap_or_else(Framed::into_any_element)
                },
            },
            cx,
        )
    }

    /// Pane `pane`'s horizontal tab bar (`pane_tab_bar`): one scrolling row,
    /// or rows that wrap.
    fn render_tab_bar(&self, pane: PaneId, cx: &mut Context<Self>) -> AnyElement {
        if window_state::tab_layout() == TabLayout::Header {
            return self.render_pane_header(pane, cx);
        }
        let slots = self.slots_in(pane);
        let shown = self.pane_active_ix(pane);
        let active_slot = slots.iter().position(|s| Some(*s) == shown.map(Slot::Tab)).unwrap_or(0);
        let scroll = self.ui(pane, |u| u.tab_scroll.clone());
        let wrap = window_state::tab_layout() == TabLayout::Wrap;
        let mono = |active| {
            let look = style::el(if active { "pane_tab_bar.tab_active" } else { "pane_tab_bar.tab" }, cx);
            look.is_set("icon_text").then(|| look.color("icon_text"))
        };
        let (entries, items) = self.tab_entries(&slots, mono, cx);
        if wrap {
            // Reveal the active tab again once tabs scroll.
            self.ui(pane, |u| u.revealed = None);
        } else if self.ui(pane, |u| u.revealed.replace(active_slot)) != Some(active_slot) {
            scroll.scroll_to_item(active_slot);
        }
        let overflows = !wrap && scroll.max_offset().x > px(0.);
        // A thin bar along the strip's bottom edge while hovered, like VS Code's.
        let scrollbar = overflows.then(|| {
            Scrollbar::horizontal(&scroll).id(("tab-scrollbar", pane as usize)).mode(ScrollbarMode::Hover).styles(|s| {
                s.track(|t| t.width(px(4.)))
                    .track_hover(|t| t.width(px(4.)))
                    .track_active(|t| t.width(px(4.)))
                    .thumb(|t| t.width(px(3.)).inset(px(0.)))
                    .thumb_hover(|t| t.width(px(4.)).inset(px(0.)))
                    .thumb_active(|t| t.width(px(4.)).inset(px(0.)))
            })
        });
        let scope = self
            .project_vars(self.pane_vars(pane, template::Scope::new(format!("tab-bar-{pane}")), cx), cx)
            .var("lead", project_features(self.floating) && self.zoomed.unwrap_or_else(|| self.layout.top_left()) == pane)
            .var("wrap", wrap)
            .var("overflows", overflows)
            // With tabs, wrapped rows hold the project as their first tab's head.
            .var("tabs", !items.is_empty())
            .list("items", items)
            .slot_opt("scrollbar", scrollbar);
        let ws = cx.entity().downgrade();
        let handle = self.pane_handle(pane, cx);
        let merged = crate::main_window::title_merged(cx);
        template::render(
            "pane_tab_bar",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("bar", Framed::Box(d)) => Self::tab_menu_frame(d, pane, &ws).into_any_element(),
                ("project", Framed::Box(d)) => d
                    .id(("tab-bar-project", pane as usize))
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::main_window::NewThread), cx))
                    .into_any_element(),
                ("tabs", Framed::Box(d)) => {
                    // The strip only takes sideways scrolls; let a mouse wheel move it too.
                    let wheel = scroll.clone();
                    d.id(("term-tabs", pane as usize))
                        .overflow_x_scroll()
                        .track_scroll(&scroll)
                        .on_scroll_wheel(on_event(&ws, move |_, ev: &ScrollWheelEvent, window, cx| {
                            let d = ev.delta.pixel_delta(window.line_height());
                            if d.y.abs() > d.x.abs() {
                                let max = wheel.max_offset().x;
                                let mut offset = wheel.offset();
                                offset.x = (offset.x + d.y).min(px(0.)).max(-max);
                                wheel.set_offset(offset);
                                cx.notify();
                            }
                        }))
                        .into_any_element()
                },
                // Lists every tab once they don't all fit.
                ("more", Framed::Button(b)) => {
                    let ws = ws.clone();
                    let menu: Vec<(Slot, SharedString)> = entries.iter().map(|e| (e.slot, e.label.clone())).collect();
                    b.dropdown_caret(true)
                        .dropdown_menu(move |m, window, cx| {
                            let tabs = menu
                                .iter()
                                .map(|(slot, label)| {
                                    template::Scope::default().var("label", label.clone()).var("on", shown.map(Slot::Tab) == Some(*slot))
                                })
                                .collect();
                            let slots: Vec<Slot> = menu.iter().map(|(slot, _)| *slot).collect();
                            let ws = ws.clone();
                            let items: template::MenuItems = Rc::new(move |name, entry| {
                                let slot = *slots.get(entry?).filter(|_| name == "show")?;
                                on_ws(&ws, move |this, window, cx| match slot {
                                    Slot::Group(g) => this.toggle_group(g, window, cx),
                                    Slot::Tab(i) => this.activate(i, window, cx),
                                })
                            });
                            let scope = template::Scope::new("tabs").list("tabs", tabs);
                            template::menu("menu.tabs", scope, m.scrollable(true), items, window, cx)
                        })
                        .anchor(Anchor::TopRight)
                        .into_any_element()
                },
                ("details", Framed::Button(b)) => self.details_button(b, cx),
                (name, f) => {
                    Self::tab_list_frame(&ws, pane, &entries, &handle, merged, (name, ix, f)).unwrap_or_else(Framed::into_any_element)
                },
            },
            cx,
        )
    }

    /// The widgets the Widgets list shows (none in the floating workspace):
    /// each one's name, icon, label and whether it shows.
    fn widget_rows(&self, cx: &App) -> Vec<(&'static str, &'static str, String, bool)> {
        if self.floating {
            return vec![];
        }
        let names = cx.try_global::<template::Templates>().map(|t| t.widgets()).unwrap_or_default();
        names
            .into_iter()
            .filter_map(|p| {
                let (icon, on, tooltip) = self.part_button(p)?;
                Some((p, icon, tooltip.split(" (").next().unwrap_or_default().to_owned(), on))
            })
            .collect()
    }

    /// Whether there are widgets to list here.
    pub fn has_widgets(&self, cx: &App) -> bool {
        !self.widget_rows(cx).is_empty()
    }

    /// Shows widget `part`, or puts it away. Shown again, it is where it
    /// was; one never placed goes next to the usage or system widget, else
    /// at the end of the main dock.
    pub fn toggle_widget(&mut self, part: &str, cx: &mut Context<Self>) {
        if self.part_shown(part) {
            self.set_shown(part, false);
            self.panels_changed(cx);
            return;
        }
        let placed = self.arrangement(cx).is_none_or(|a| a.dock_of(part).is_some() || a.floating.contains_key(part));
        if placed {
            self.set_shown(part, true);
            self.panels_changed(cx);
            return;
        }
        let a = self.arrangement(cx);
        let near = ["usage", "system"].into_iter().find_map(|n| a.as_ref()?.dock_of(n).map(|d| (d.to_owned(), n)));
        let (dock, at) = match near {
            Some((dock, n)) => (dock, arrange::Drop::After(n.to_owned())),
            None => ("main".to_owned(), arrange::Drop::End),
        };
        let kind = cx.try_global::<template::Templates>().and_then(|t| t.kind_of(part)).unwrap_or(arrange::GROUP_KIND).to_owned();
        self.arrangement_changed(Change::Move { part: part.to_owned().into(), kind: kind.into(), dock: dock.into(), at }, cx);
    }

    /// The Widgets list (template `widgets.list`): a row per widget, whose
    /// click shows it or puts it away and which drags it into the layout.
    /// `pop`: the popover it is in, closed when a drag starts.
    pub fn widgets_list(
        ws: &WeakEntity<Self>,
        pop: Option<WeakEntity<gpui_kit::component::popover::PopoverState>>,
        cx: &mut App,
    ) -> AnyElement {
        let Some(this) = ws.upgrade() else { return div().into_any_element() };
        let rows = this.read(cx).widget_rows(cx);
        let locked = cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0);
        let items: Vec<template::Scope> = rows
            .iter()
            .enumerate()
            .map(|(i, (part, icon, label, on))| {
                template::Scope::new(format!("widget-{part}"))
                    .var("part", *part)
                    .var("icon", *icon)
                    .var("label", label.as_str())
                    .var("on", *on)
                    .at(i)
            })
            .collect();
        let scope = template::Scope::new("widgets.list").numbered("widgets", items);
        template::render(
            "widgets.list",
            scope,
            &mut |name, ix, f| match (name, f, ix.and_then(|i| rows.get(i))) {
                ("widget", Framed::Box(d), Some((part, _, label, _))) => {
                    let (ws, part_name) = (ws.clone(), *part);
                    let d = d.id(SharedString::from(format!("widgets-list-{part}"))).cursor_pointer().on_click(move |_, _, cx| {
                        let _ = ws.update(cx, |w, cx| w.toggle_widget(part_name, cx));
                    });
                    if locked {
                        return d.into_any_element();
                    }
                    let kind =
                        cx.try_global::<template::Templates>().and_then(|t| t.kind_of(part)).unwrap_or(arrange::GROUP_KIND).to_owned();
                    let dragged = DraggedPart {
                        part: (*part).into(),
                        kind: kind.into(),
                        title: label.clone().into(),
                        floating: false,
                        popped: false,
                    };
                    let pop = pop.clone();
                    d.on_drag(dragged, move |p, at, window, cx| {
                        // The list is over the layout: out of the way of the drop.
                        if let Some(pop) = pop.as_ref() {
                            let _ = pop.update(cx, |p, cx| p.dismiss(window, cx));
                        }
                        crate::dock::start_drag(p, at, window, cx)
                    })
                    .into_any_element()
                },
                (_, f, _) => f.into_any_element(),
            },
            cx,
        )
    }

    /// The pane whose corner has the details card, and the chat it shows.
    fn details_pane(&self) -> (PaneId, Option<&Entity<ChatView>>) {
        let pane = self.zoomed.unwrap_or_else(|| self.layout.top_right());
        let chat = self.pane_active_ix(pane).and_then(|ix| match &self.tabs[ix] {
            CenterTab::Chat { view, .. } => Some(view),
            _ => None,
        });
        (pane, chat)
    }

    /// Whether the details card, if open, lies over what its pane shows: a
    /// chat with room for it makes that.
    fn details_lies_over(&self, cx: &App) -> bool {
        let room = details_card::room(cx);
        !self.details_pane().1.is_some_and(|c| c.read(cx).width().is_none_or(|w| details_card::fits(w, room)))
    }

    /// The tab the details card's pane shows.
    fn details_tab(&self) -> Option<EntityId> {
        self.pane_active_ix(self.details_pane().0).map(|ix| self.tabs[ix].entity_id())
    }

    /// How the details card shows: over what its pane shows (true), or
    /// beside a chat; None while it is closed.
    fn details_shown(&self, cx: &App) -> Option<bool> {
        if !project_features(self.floating) {
            return None;
        }
        let over = self.details_lies_over(cx);
        let on = if over { self.details_over == Some(self.details_tab()) } else { self.details_beside };
        on.then_some(over)
    }

    /// Open or close the details card (⌘⇧B).
    fn toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !project_features(self.floating) {
            return;
        }
        let (open, over) = (self.details_shown(cx).is_none(), self.details_lies_over(cx));
        self.details.update(cx, |d, cx| if open { d.opened(over, window, cx) } else { d.closed(window, cx) });
        if over {
            self.details_over = open.then(|| self.details_tab());
            cx.notify();
        } else {
            self.details_beside = open;
            self.panels_changed(cx);
        }
    }

    /// Tell the details card what it shows, and the chat beside it how much
    /// room to leave.
    fn sync_details(&mut self, cx: &mut Context<Self>) {
        let shown = self.details_shown(cx);
        if let Some(over) = shown {
            let repos = self.shown_changes(cx).read(cx).repos().iter().map(details_card::Repo::of).collect();
            // The context window of the agent its pane shows.
            let context = self.pane_active_ix(self.details_pane().0).and_then(|ix| self.context_of(ix, cx));
            let facts = details_card::Facts { dir: self.details_dir(cx), repos, context };
            self.details.update(cx, |d, cx| d.show(facts, over, cx));
        }
        let beside = if shown == Some(false) { self.details_pane().1.map(Entity::entity_id) } else { None };
        let (room, end) = (details_card::room(cx), self.details.read(cx).end());
        for t in &self.tabs {
            if let CenterTab::Chat { view, .. } = t {
                let (room, end) = if beside == Some(view.entity_id()) { (room, end) } else { Default::default() };
                view.update(cx, |v, cx| v.set_room(room, end, cx));
            }
        }
    }

    /// The folder the details card tells of: the worktree the Changes panel
    /// shows (the active tab's agent works there), else the workspace's.
    fn details_dir(&self, cx: &App) -> PathBuf {
        match self.changes_shown(cx) {
            ChangesPick::Worktree(w) if self.wt_changes.iter().any(|c| c.root == w) => w,
            _ => self.root.clone(),
        }
    }

    /// What the details card asks.
    fn on_details(&mut self, act: &details_card::Act, window: &mut Window, cx: &mut Context<Self>) {
        use details_card::Act;
        if let Act::Context(ask) = act {
            // The card stays open: it shows what changed.
            let Some(ix) = self.pane_active_ix(self.details_pane().0) else { return };
            return self.context_ask(ix, *ask, cx);
        }
        self.details_over = None;
        cx.notify();
        match act {
            Act::Close | Act::Context(_) => {},
            Act::Changes(root) => {
                self.reveal_part("changes", window, cx);
                self.shown_changes(cx).update(cx, |c, cx| c.show_repo(root, cx));
            },
            Act::Commit(root) => {
                self.reveal_part("changes", window, cx);
                let changes = self.shown_changes(cx);
                changes.update(cx, |c, cx| c.check_only(root, cx));
                let message = changes.read(cx).message().clone();
                // Once it is drawn, if the panel was closed.
                window.on_next_frame(move |window, cx| message.update(cx, |m, cx| m.focus(window, cx)));
            },
            Act::Log(root) => {
                self.open_git_log(window, cx);
                if let Some(CenterTab::Log { view, .. }) = self.tabs.get(self.active) {
                    view.update(cx, |v, cx| v.show_repo(root, cx));
                }
            },
            Act::NewBranch(git) => {
                let git = git.clone();
                let apply = move |this: &mut Self, name: &str, window: &mut Window, cx: &mut Context<Self>| {
                    let name = name.trim().replace(' ', "-");
                    if name.is_empty() {
                        return;
                    }
                    this._rename = None;
                    window.close_dialog(cx);
                    this.focus_active(window, cx);
                    git.update(cx, |g, cx| g.new_branch(&name, window, cx));
                };
                self.ask_name("New Branch", SharedString::default(), Rc::new(apply), window, cx);
            },
            Act::ConfirmPush(git) => self.confirm_push(git.clone(), window, cx),
            Act::Open(row) => match row.ports.first() {
                Some(port) => crate::browser::open(&format!("http://localhost:{port}"), false, window, cx),
                None => self.open_service(row, window, cx),
            },
            Act::Services => self.reveal_part("services", window, cx),
            Act::Run(script) => self.run_script(script.clone(), window, cx),
        }
    }

    /// The user's scripts for the project shown.
    fn scripts(&self, cx: &mut App) -> Vec<Script> {
        let project = crate::new_chat::project_of(self.details_dir(cx)).0;
        scripts::store(cx).read(cx).of(&project)
    }

    /// Run the user's `script` where the details card says: a command as a
    /// service of its name, shown in its tab; a prompt in a new chat.
    fn run_script(&mut self, script: Script, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.details_dir(cx);
        let project = crate::new_chat::project_of(dir.clone()).0;
        scripts::store(cx).update(cx, |s, cx| s.ran(&project, script.id, cx));
        let command = match script.does {
            Does::Run(command) => command,
            Does::Ask { agent, prompt } => {
                // A chat runs in the workspace's folder, whatever worktree below it is shown.
                let prompt = if dir == self.root { prompt } else { format!("{prompt}\n\nWork in the worktree {}.", dir.display()) };
                let account = accounts::on(cx);
                if let Some(chat) = self.add_chat_view(&AgentId::new(&agent), &account, None, None, window, cx) {
                    chat.update(cx, |c, cx| c.ask(prompt, window, cx));
                }
                return;
            },
        };
        let name = script.name;
        self.services_view.update(cx, |s, _| s.expect(name.clone(), dir.clone()));
        let spec = tern_mux::proto::ServiceSpec { name: name.clone(), command, cwd: dir, by: None, started: 0 };
        cx.spawn_in(window, async move |this, cx| {
            let ran = cx.background_spawn(async move { crate::agent_cli::run_script(spec) }).await;
            let _ = this.update_in(cx, |this, window, cx| match ran {
                Ok((id, ended)) => {
                    // The tab that showed how it ended last time gives way.
                    if let Some(ix) = ended.and_then(|old| this.mux_ids(cx).iter().position(|i| *i == Some(old))) {
                        let old = this.tabs[ix].entity_id();
                        this.show_session(id, name, window, cx);
                        this.drop_tab(old, window, cx);
                    } else {
                        this.show_session(id, name, window, cx);
                    }
                },
                Err(e) => {
                    window.push_notification(Notification::error(e).title(format!("Could not run {name}")).autohide(false), cx);
                },
            });
        })
        .detach();
    }

    /// Ask before pushing to the default branch.
    fn confirm_push(&mut self, row: Entity<GitRow>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((branch, remote, ahead)) = row.read(cx).to_push() else { return };
        let commits = if ahead == 1 { "1 commit".to_owned() } else { format!("{ahead} commits") };
        let scope = move || {
            template::Scope::new("push-default").var("branch", branch.clone()).var("remote", remote.clone()).var("commits", commits.clone())
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let footer = template::render(
                "dialog.push_default.footer",
                scope(),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let row = row.clone();
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            row.update(cx, |g, cx| g.run(git_row::Act::Push, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            let scope = scope.clone();
            dialog
                .w(style::dialog_width(false, cx))
                .title("Push to the Default Branch")
                .content(move |c, _, cx| c.child(template::render_plain("dialog.push_default", scope(), cx)))
                .footer(footer)
        });
    }

    /// Pane `pane`'s tabs as a list down its left (`vertical_tabs`), like
    /// Edge's or Arc's vertical tabs.
    fn render_vertical_tabs(&self, pane: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let slots = self.slots_in(pane);
        let shown = self.pane_active_ix(pane);
        let active_slot = slots.iter().position(|s| Some(*s) == shown.map(Slot::Tab)).unwrap_or(0);
        let scroll = self.ui(pane, |u| u.vtab_scroll.clone());
        if self.ui(pane, |u| u.revealed.replace(active_slot)) != Some(active_slot) {
            scroll.scroll_to_item(active_slot);
        }
        let (entries, items) = self.tab_entries(&slots, |_| None, cx);
        let scope = self.pane_vars(pane, template::Scope::new(format!("vertical-tabs-{pane}")), cx).list("items", items);
        let ws = cx.entity().downgrade();
        let handle = self.pane_handle(pane, cx);
        template::render(
            "vertical_tabs",
            scope,
            &mut |name, ix, f| match (name, f) {
                ("list", Framed::Box(d)) => d.id(("vtabs", pane as usize)).overflow_y_scroll().track_scroll(&scroll).into_any_element(),
                ("details", Framed::Button(b)) => self.details_button(b, cx),
                (name, f) => {
                    Self::tab_list_frame(&ws, pane, &entries, &handle, false, (name, ix, f)).unwrap_or_else(Framed::into_any_element)
                },
            },
            cx,
        )
    }

    /// Right-click menu of tab `ix`: the template, its values, what its items do.
    fn tab_menu(ws: &WeakEntity<Self>, ix: usize, this: &Self, cx: &App) -> (&'static str, template::Scope, template::MenuItems) {
        let is_file = |t: &CenterTab| !matches!(t, CenterTab::Term(_));
        let tab = &this.tabs[ix];
        let path = tab.file_path(cx);
        let siblings = this.pane_tabs(this.pane_of(ix));
        let own = this.group_of(ix);
        let others: Vec<&TabGroup> = this.groups.iter().filter(|g| Some(g.id) != own).collect();
        let ids: Vec<u64> = others.iter().map(|g| g.id).collect();
        let id = tab.entity_id();
        let thread = this.agent_tab(ix, cx);
        let (presets, snooze_rows) = if thread { Self::snooze_rows() } else { Default::default() };
        let groups = others.iter().map(|g| template::Scope::default().var("title", g.title()).var("color", group_color(g.color))).collect();
        let scope = template::Scope::new("tab-menu")
            .var("others", siblings.len() >= 2)
            .var("right", siblings.last().is_some_and(|&l| l > ix))
            // Terminals stay, so this never empties the window.
            .var("file_tabs", !this.tabs.iter().all(is_file) && this.tabs.iter().any(is_file))
            .var("grouped", own.is_some())
            .var("renamable", matches!(tab, CenterTab::Term(_) | CenterTab::Scratch { .. }))
            .var("terminal", tab.term().is_some())
            .var("mutable", matches!(tab, CenterTab::Term(_) | CenterTab::Chat { .. }))
            .var("to_chat", this.agent_view_switch(ix) == Some(true))
            .var("to_terminal", this.agent_view_switch(ix) == Some(false))
            .var("muted", tab.muted())
            .var("diff_file", matches!(tab, CenterTab::Diff(_)) && path.as_ref().is_some_and(|p| p.is_file()))
            .var("has_path", path.is_some())
            .var("reveal", crate::platform::REVEAL)
            .var("thread", thread)
            .var("pinned", this.pinned.contains(&id))
            .var("settled", this.is_settled(id, cx))
            .var("snoozed", this.is_snoozed(id))
            .var("can_snooze", this.can_snooze(ix, cx))
            .list("snoozes", snooze_rows)
            .list("groups", groups)
            .list("layouts", tab_layout_entries());
        let ws = ws.clone();
        let items: template::MenuItems = Rc::new(move |name, entry| {
            type Handler = fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>);
            let f: Handler = match name {
                "close" => Self::close_tab,
                "close_others" => Self::close_others,
                "close_right" => Self::close_to_right,
                "close_file_tabs" => Self::close_file_tabs,
                "new_group" => Self::add_to_new_group,
                "add_to_group" => {
                    let id = *ids.get(entry?)?;
                    return on_ws(&ws, move |this, _, cx| this.add_to_group(ix, id, cx));
                },
                "remove_from_group" => Self::remove_from_group,
                "snooze" | "snooze_custom" => return Self::snooze_item(&ws, id, &presets, name, entry),
                "wake" => return on_ws(&ws, move |this, _, cx| this.wake(id, cx)),
                "pin" => return on_ws(&ws, move |this, _, cx| this.toggle_pin(id, cx)),
                "settle" => return on_ws(&ws, move |this, _, cx| this.toggle_settle(id, cx)),
                "rename" => Self::rename_tab,
                "mute" => Self::toggle_mute,
                "switch_view" => Self::switch_agent_view,
                "open_file" => Self::open_tab_file,
                "copy_path" => Self::copy_tab_path,
                "reveal" => Self::reveal_tab_file,
                "split_right" => |this, ix, w, cx| this.split(ix, Edge::Right, w, cx),
                "split_left" => |this, ix, w, cx| this.split(ix, Edge::Left, w, cx),
                "split_down" => |this, ix, w, cx| this.split(ix, Edge::Bottom, w, cx),
                "split_up" => |this, ix, w, cx| this.split(ix, Edge::Top, w, cx),
                _ => return Self::layout_item(&ws, name, entry),
            };
            on_ws(&ws, move |this, window, cx| f(this, ix, window, cx))
        });
        ("menu.tab", scope, items)
    }

    /// Right-click menu of group `g`'s chip: the template, its values, what its items do.
    fn group_menu(ws: &WeakEntity<Self>, g: u64, this: &Self) -> (&'static str, template::Scope, template::MenuItems) {
        let (collapsed, color) = this.group(g).map_or((false, 0), |group| (group.collapsed, group.color));
        let colors = GROUP_COLORS
            .iter()
            .enumerate()
            .map(|(ix, (_, label, _))| template::Scope::default().var("label", *label).var("color", group_color(ix)).var("on", color == ix))
            .collect();
        let scope = template::Scope::new("group-menu")
            .var("collapsed", collapsed)
            .var("all", this.group_tabs(g).is_some_and(|r| r.len() == this.tabs.len()))
            .list("colors", colors);
        let ws = ws.clone();
        let items: template::MenuItems = Rc::new(move |name, entry| {
            type Handler = fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>);
            let f: Handler = match name {
                "rename" => Self::rename_group,
                "new_claude" => |this, g, w, cx| this.new_tab_in_group(TabKind::claude(), g, w, cx),
                "new_shell" => |this, g, w, cx| this.new_tab_in_group(TabKind::Shell, g, w, cx),
                "toggle" => Self::toggle_group,
                "color" => {
                    let ix = entry?;
                    return on_ws(&ws, move |this, _, cx| this.set_group_color(g, ix, cx));
                },
                "ungroup" => Self::ungroup,
                "close" => Self::close_group,
                _ => return None,
            };
            on_ws(&ws, move |this, window, cx| f(this, g, window, cx))
        });
        ("menu.tab_group", scope, items)
    }

    /// Close every tab `close` picks, last first, asking first when that
    /// ends running programs. Refuses to close them all.
    fn close_where(&mut self, close: impl Fn(usize, &CenterTab) -> bool, window: &mut Window, cx: &mut Context<Self>) {
        let doomed: HashSet<EntityId> = self.tabs.iter().enumerate().filter(|(i, t)| close(*i, t)).map(|(_, t)| t.entity_id()).collect();
        if doomed.len() == self.tabs.len() {
            return;
        }
        let jobs: Vec<String> =
            (0..self.tabs.len()).filter(|&i| doomed.contains(&self.tabs[i].entity_id())).filter_map(|i| self.running_in(i, cx)).collect();
        let close_now = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            while let Some(ix) = this.tabs.iter().rposition(|t| doomed.contains(&t.entity_id())) {
                this.close_tab(ix, window, cx);
            }
        };
        if jobs.is_empty() {
            close_now(self, window, cx);
        } else {
            confirm_close(jobs, "these tabs", window, cx, close_now);
        }
    }

    fn close_others(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keep) = self.tabs.get(ix).map(CenterTab::entity_id) else { return };
        let pane = self.pane_of(ix);
        let doomed: HashSet<EntityId> =
            self.pane_tabs(pane).into_iter().map(|i| self.tabs[i].entity_id()).filter(|id| *id != keep).collect();
        self.close_where(|_, t| doomed.contains(&t.entity_id()), window, cx);
        if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == keep) {
            self.activate(ix, window, cx);
        }
    }

    fn close_to_right(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane_of(ix);
        let doomed: HashSet<EntityId> = self.pane_tabs(pane).into_iter().filter(|&i| i > ix).map(|i| self.tabs[i].entity_id()).collect();
        self.close_where(|_, t| doomed.contains(&t.entity_id()), window, cx);
    }

    fn close_file_tabs(&mut self, _: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_where(|_, t| !matches!(t, CenterTab::Term(_)), window, cx);
    }

    fn open_tab_file(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.tabs.get(ix).and_then(|t| t.file_path(cx)) {
            self.open_file(path, true, window, cx);
        }
    }

    fn copy_tab_path(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.tabs.get(ix).and_then(|t| t.file_path(cx)) {
            cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
        }
    }

    fn reveal_tab_file(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.tabs.get(ix).and_then(|t| t.file_path(cx)) {
            cx.reveal_path(&path);
        }
    }

    /// Ask for a new name: a terminal tab's title, or a scratch file's name.
    fn rename_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let current: SharedString = match self.tabs.get(ix) {
            Some(CenterTab::Term(t)) => t.rename.clone().unwrap_or_else(|| t.view.read(cx).title().to_string().into()),
            Some(CenterTab::Scratch { view, .. }) => view.read(cx).title().clone(),
            _ => return,
        };
        let id = self.tabs[ix].entity_id();
        self.ask_name("Rename", current, Rc::new(move |this, name, window, cx| this.apply_rename(id, name, window, cx)), window, cx);
    }

    /// Ask for group `g`'s name.
    fn rename_group(&mut self, g: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.group(g).map(|g| g.name.clone()) else { return };
        let apply = move |this: &mut Self, name: &str, window: &mut Window, cx: &mut Context<Self>| {
            this.set_group_name(g, name, cx);
            this._rename = None;
            window.close_dialog(cx);
            this.focus_active(window, cx);
        };
        self.ask_name("Name Group", current, Rc::new(apply), window, cx);
    }

    /// A dialog titled `title` asking for a name, starting from `current`;
    /// `apply` takes what was typed (and closes the dialog when it is good).
    fn ask_name(&mut self, title: &'static str, current: SharedString, apply: ApplyName, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
        let on_enter = apply.clone();
        self._rename = Some(cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let name = input.read(cx).value().to_string();
                on_enter(this, &name, window, cx);
            }
        }));
        let ws = cx.entity().downgrade();
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let field = input.clone();
            let footer = template::render(
                "dialog.name.footer",
                template::Scope::new("name"),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let (input, ws, apply) = (input.clone(), ws.clone(), apply.clone());
                        b.on_click(move |_, window, cx| {
                            let name = input.read(cx).value().to_string();
                            let _ = ws.update(cx, |this, cx| apply(this, &name, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            dialog
                .w(style::dialog_width(false, cx))
                .title(title)
                .content(move |c, _, cx| {
                    let scope = template::Scope::new("name").slot("field", Input::new(&field));
                    c.child(template::render_plain("dialog.name", scope, cx))
                })
                .footer(footer)
        });
    }

    /// Ask for the arguments every new `claude` gets.
    fn edit_claude_args(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx).default_value(window_state::claude_args()).placeholder("--dangerously-skip-permissions --chrome")
        });
        self._rename = Some(cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                window_state::set_claude_args(&input.read(cx).value());
                this._rename = None;
                window.close_dialog(cx);
                this.focus_active(window, cx);
            }
        }));
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let field = input.clone();
            let footer = template::render(
                "dialog.claude_args.footer",
                template::Scope::new("claude-args"),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let input = input.clone();
                        b.on_click(move |_, window, cx| {
                            window_state::set_claude_args(&input.read(cx).value());
                            window.close_dialog(cx);
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            dialog
                .w(style::dialog_width(true, cx))
                .title("Claude Arguments")
                .content(move |c, _, cx| {
                    let scope = template::Scope::new("claude-args").slot("field", Input::new(&field));
                    c.child(template::render_plain("dialog.claude_args", scope, cx))
                })
                .footer(footer)
        });
    }

    fn apply_rename(&mut self, id: EntityId, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let result = match self.tabs.iter_mut().find(|t| t.entity_id() == id) {
            Some(CenterTab::Term(t)) => {
                let name = name.trim();
                t.rename = (!name.is_empty()).then(|| name.to_owned().into());
                Ok(())
            },
            Some(CenterTab::Scratch { view, .. }) => view.update(cx, |s, cx| s.rename(name, cx)),
            _ => Ok(()),
        };
        match result {
            Ok(()) => {
                self._rename = None;
                window.close_dialog(cx);
                self.focus_active(window, cx);
                cx.emit(WorkspaceEvent::TabsChanged);
            },
            Err(e) => window.push_notification(e, cx),
        }
        cx.notify();
    }

    /// The arrangements to keep, by key: those the user changed or a session
    /// brought. Defaults aren't kept, so start sizes from the settings apply.
    fn saved_arrangements(&self) -> Vec<(String, String)> {
        self.arrangements.saved()
    }

    /// The arrangement of the `workspace` template's docks, fitted to the
    /// templates once per change of settings; None when it has no docks.
    fn arrangement(&mut self, cx: &App) -> Option<Arc<Arrangement>> {
        let templates = cx.try_global::<template::Templates>()?;
        let docks = templates.docks("workspace");
        if docks.is_empty() {
            return None;
        }
        let key = arrange::key("workspace", &docks);
        let now = Some((templates.generation(), key.clone()));
        if self.arranged_for != now {
            self.arranged_for = now;
            self.arranged = None;
            let parts = templates.parts();
            let parts: Vec<(&str, &str)> = parts.iter().map(|(n, k)| (*n, k.as_str())).collect();
            let center = templates.pane_dock(PANES).parts;
            self.arrange_problems = self.arrangements.fit(&key, &docks, &parts, &center);
            self.tabs_dock = docks.iter().find(|d| d.tabbed).map(|d| d.name.clone());
            self.docks_epoch += 1;
        }
        if self.arranged.is_none() {
            self.arranged = self.arrangements.get(&key).cloned().map(Arc::new);
        }
        self.arranged.clone()
    }

    /// The user moved or resized a part: keep it in the arrangement.
    fn arrangement_changed(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some((_, key)) = &self.arranged_for else { return };
        let key = key.clone();
        let Some(a) = self.arrangements.get_mut(&key) else { return };
        self.arranged = None;
        match change {
            Change::Move { part, kind, dock, at } => {
                let docks = cx.try_global::<template::Templates>().map(|t| t.docks("workspace")).unwrap_or_default();
                if !a.move_part(&part, &kind, &dock, at, &docks) {
                    return;
                }
                // The splits' sizes were the old parts'.
                self.docks_epoch += 1;
                // A part moved by hand is one the user wants to see.
                self.set_shown(&part, true);
            },
            Change::Resize { dock, path, sizes } => a.set_sizes(&dock, &path, &sizes),
            Change::Hide { part } => self.set_shown(&part, false),
            // `layout_changed`'s.
            Change::Show { .. } | Change::ToEditor { .. } => return,
            Change::Activate { dock, path, part } => {
                if !a.set_active(&dock, &path, &part) {
                    return;
                }
            },
            Change::Width { dock, width } => {
                a.widths.insert(dock.to_string(), width);
            },
            Change::Float { part, rect, area } => {
                let docked = !a.floating.contains_key(&*part);
                if !a.float_part(&part, rect, area) {
                    return;
                }
                if docked {
                    self.docks_epoch += 1;
                }
            },
            Change::Window { part, display, rect } => {
                let docked = !a.floating.contains_key(&*part);
                if !a.pop_out(&part, &display, rect) {
                    return;
                }
                if docked {
                    self.docks_epoch += 1;
                }
            },
            Change::Dock { part, kind } => {
                let docks = cx.try_global::<template::Templates>().map(|t| t.docks("workspace")).unwrap_or_default();
                if !a.dock_part(&part, &kind, &docks) {
                    return;
                }
                self.docks_epoch += 1;
            },
            Change::GroupMode { group, mode } => {
                if !a.set_group_mode(&group, mode) {
                    return;
                }
                self.docks_epoch += 1;
            },
            Change::GroupBorder { group, on } => {
                if !a.set_group_border(&group, on) {
                    return;
                }
            },
            Change::AddGroup { dock, at } => {
                let docks = cx.try_global::<template::Templates>().map(|t| t.docks("workspace")).unwrap_or_default();
                if a.add_group(&dock, at, &docks).is_none() {
                    return;
                }
                self.docks_epoch += 1;
            },
            Change::CloseGroup { group } => {
                let templates = cx.try_global::<template::Templates>();
                let docks = templates.map(|t| t.docks("workspace")).unwrap_or_default();
                let parts = templates.map(|t| t.parts()).unwrap_or_default();
                let parts: Vec<(&str, &str)> = parts.iter().map(|(n, k)| (*n, k.as_str())).collect();
                let centered = a.center.contains_key(&*group);
                if !a.close_group(&group, &docks, &parts) {
                    return;
                }
                if centered {
                    self.layout.remove_part(&group);
                    self.layout_epoch += 1;
                }
                self.docks_epoch += 1;
            },
            Change::Center { part, target, edge } => {
                let leaf = Layout::Part(part.to_string());
                if target == leaf || !self.layout.has(&target) {
                    return;
                }
                if a.center_part(&part) {
                    self.docks_epoch += 1;
                }
                self.layout.remove_part(&part);
                self.layout.split_leaf(&target, leaf, edge);
                self.layout_epoch += 1;
                self.zoomed = None;
                self.set_shown(&part, true);
            },
        }
        self.arrangements.touch(&key);
        self.panels_changed(cx);
    }

    /// Floats `part` from its header's menu, under the pointer.
    fn float_part(&mut self, a: &crate::dock::FloatPart, window: &mut Window, cx: &mut Context<Self>) {
        let Some(area) = self.float_area else { return };
        if cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0) {
            return;
        }
        let rect = crate::dock::float_rect(window.mouse_position(), point(px(40.), px(12.)), area, cx);
        let change = Change::Float { part: a.0.clone(), rect, area: crate::dock::area_size(area) };
        self.arrangement_changed(change, cx);
    }

    /// Adds an empty panel group at the end of the right dock (else the
    /// first that takes panels), and edits the layout so it shows.
    fn new_panel(&mut self, _: &NewPanel, window: &mut Window, cx: &mut Context<Self>) {
        if cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0) {
            return;
        }
        let docks = cx.try_global::<template::Templates>().map(|t| t.docks("workspace")).unwrap_or_default();
        let takes = |d: &&arrange::DockInfo| d.takes("", arrange::GROUP_KIND);
        let Some(dock) = docks.iter().filter(takes).find(|d| d.name == "right").or_else(|| docks.iter().find(takes)) else { return };
        let change = Change::AddGroup { dock: dock.name.clone().into(), at: arrange::Drop::End };
        self.arrangement_changed(change, cx);
        if !crate::dock::editing(cx) {
            self.toggle_edit_layout(&ToggleEditLayout, window, cx);
        }
    }

    /// Starts or ends editing the layout: only then are panel groups added
    /// and whole panels drag (their headers and tabs drag any time).
    pub fn toggle_edit_layout(&mut self, _: &ToggleEditLayout, _: &mut Window, cx: &mut Context<Self>) {
        let on = !crate::dock::editing(cx);
        cx.set_global(crate::dock::LayoutEdit(on));
        self.docks_epoch += 1;
        cx.refresh_windows();
    }

    /// Docks floating `part` again, from its header's menu.
    fn dock_part(&mut self, a: &crate::dock::DockPart, _: &mut Window, cx: &mut Context<Self>) {
        self.dock_named(&a.0, cx);
    }

    /// Docks `part` again, floating or in a window of its own.
    pub fn dock_named(&mut self, part: &str, cx: &mut Context<Self>) {
        let kind = cx.try_global::<template::Templates>().and_then(|t| t.kind_of(part).map(str::to_owned));
        let Some(kind) = kind else { return };
        self.arrangement_changed(Change::Dock { part: part.to_owned().into(), kind: kind.into() }, cx);
    }

    /// Moves `part` to a window of its own, from its header's menu: its size
    /// as it floats (else the `floating` element's), its top-left near the
    /// pointer.
    fn pop_out(&mut self, a: &crate::dock::PopOutPart, window: &mut Window, cx: &mut Context<Self>) {
        self.pop_out_near(&a.0, window.mouse_position(), window, cx);
    }

    /// Moves `part` to a window of its own with its top-left near `at`
    /// (window coordinates, maybe outside it).
    fn pop_out_near(&mut self, part: &str, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let frame = window.bounds();
        let chrome = frame.size.height - window.viewport_size().height;
        let at = frame.origin + point(px(0.), chrome) + at - point(px(40.), px(12.));
        let display = window.display(cx).and_then(|d| d.uuid().ok()).map(|u| u.to_string()).unwrap_or_default();
        self.pop_out_at(part, display, (f32::from(at.x), f32::from(at.y)), None, cx);
    }

    /// A drag let go outside the window: a part dragged there moves to a
    /// window of its own where it was let go.
    fn dropped_outside(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.viewport_size();
        let p = ev.position;
        if p.x >= px(0.) && p.y >= px(0.) && p.x < size.width && p.y < size.height {
            return;
        }
        let Some(d) = cx.try_global::<ActiveDrag>().and_then(|d| d.0.clone()) else { return };
        if d.kind == "pane" || d.popped {
            return;
        }
        self.pop_out_near(&d.part, p, window, cx);
    }

    /// Moves `part` to a window of its own with its top-left at `at` on
    /// display `display`, `size` big (else as it floats, or the `floating`
    /// element's size).
    fn pop_out_at(&mut self, part: &str, display: String, at: (f32, f32), size: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let locked = cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0);
        let windowless = cx.try_global::<crate::dock::Floats>().is_some_and(|f| f.windowless.contains(part));
        if locked || windowless {
            return;
        }
        let float = self.arranged.as_ref().and_then(|a| a.floating.get(part));
        // Its window moves with the system's title bar, which says where it is.
        if float.is_some_and(|f| f.window.is_some()) {
            return;
        }
        let floating = float.map(|f| (f.w, f.h));
        let look = style::el("floating", cx);
        let (w, h) = size.or(floating).unwrap_or((f32::from(look.px("width")), f32::from(look.px("height"))));
        let rect = arrange::Rect { x: at.0, y: at.1, w, h };
        self.arrangement_changed(Change::Window { part: part.to_owned().into(), display, rect }, cx);
    }

    /// Part `part`'s own window moved or resized: keep where it is.
    pub fn part_window_moved(&mut self, part: &str, display: &str, rect: arrange::Rect, cx: &mut Context<Self>) {
        let popped = self.arranged.as_ref().and_then(|a| a.floating.get(part)).is_some_and(|f| f.window.is_some());
        if popped {
            self.arrangement_changed(Change::Window { part: part.to_owned().into(), display: display.to_owned(), rect }, cx);
        }
    }

    /// Floats `part`, in a window of its own, over the docks again: in the
    /// middle of the workspace.
    pub fn float_from_window(&mut self, part: &str, cx: &mut Context<Self>) {
        let Some(area) = self.float_area else { return };
        if cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0) {
            return;
        }
        let (aw, ah) = crate::dock::area_size(area);
        let look = style::el("floating", cx);
        let (w, h) = (f32::from(look.px("width")).min(aw), f32::from(look.px("height")).min(ah));
        let rect = arrange::Rect { x: (aw - w) / 2., y: (ah - h) / 2., w, h };
        self.arrangement_changed(Change::Float { part: part.to_owned().into(), rect, area: (aw, ah) }, cx);
    }

    /// Opens a window for each part the arrangement puts in one and that
    /// shows, and closes the others.
    fn sync_part_windows(&mut self, arrangement: Option<&Arrangement>, cx: &mut Context<Self>) {
        let wanted: Vec<(String, arrange::Float)> = arrangement
            .iter()
            .flat_map(|a| a.floating.iter())
            .filter(|(p, f)| f.window.is_some() && self.part_shown(p))
            .map(|(p, f)| (p.clone(), f.clone()))
            .collect();
        let open = cx.windows();
        // Closed from outside (its close button docks it; this is anything else).
        self.part_windows.retain(|_, h| h.is_none_or(|h| open.contains(&h)));
        let stale: Vec<String> = self.part_windows.keys().filter(|p| !wanted.iter().any(|(w, _)| w == *p)).cloned().collect();
        for p in stale {
            if let Some(Some(h)) = self.part_windows.remove(&p) {
                crate::part_window::close(h, cx);
            }
        }
        for (part, f) in wanted {
            if self.part_windows.contains_key(&part) {
                continue;
            }
            let Some(r) = f.window_rect() else { continue };
            self.part_windows.insert(part.clone(), None);
            let bounds = Bounds::new(point(px(r.x), px(r.y)), size(px(r.w), px(r.h)));
            let display = f.window.clone().unwrap_or_default();
            let ws = cx.entity();
            cx.defer(move |cx| {
                let (display, bounds) = match window_state::resolve(&display, WindowBounds::Windowed(bounds), cx) {
                    Some((d, _)) => (Some(d), bounds),
                    // Its display is gone, or it would be off it.
                    None => (None, Bounds::centered(None, bounds.size, cx)),
                };
                let handle = crate::part_window::open(ws.clone(), part.clone().into(), display, bounds, cx);
                ws.update(cx, |this, cx| {
                    if let Some(slot) = this.part_windows.get_mut(&part) {
                        *slot = handle;
                    } else if let Some(h) = handle {
                        // No longer wanted meanwhile.
                        crate::part_window::close(h, cx);
                    }
                });
            });
        }
    }

    /// Shows or hides `part` (a panel or a widget; it keeps its place).
    pub(crate) fn set_shown(&mut self, part: &str, on: bool) {
        match part {
            "explorer" => self.show_explorer = on,
            "scratches" => self.show_scratches = on,
            "changes" => self.show_changes = on,
            "shells" => self.show_shells = on,
            "services" => self.show_services = on,
            "history" => self.show_history = on,
            "system" => self.show_system = on,
            "usage" => self.show_usage = on,
            "workspace_status" => self.show_workspace_status = on && !self.floating,
            "agents" => self.show_agents = on,
            _ => {},
        }
    }

    /// Whether `part` shows (its strip button is on).
    pub(crate) fn part_shown(&self, part: &str) -> bool {
        match part {
            "explorer" => self.show_explorer,
            "scratches" => self.show_scratches,
            "changes" => self.show_changes,
            "shells" => self.show_shells,
            "services" => self.show_services,
            "history" => self.show_history,
            "system" => self.show_system,
            "usage" => self.show_usage,
            "workspace_status" => self.show_workspace_status,
            "agents" => self.show_agents,
            _ => true,
        }
    }

    /// The values and slots the parts are drawn with, here or in windows of their own.
    pub fn part_scope(&self, cx: &App) -> template::Scope {
        // One in a tab of the editor is there, and nowhere else.
        let shows = |part: &str| self.part_shown(part) && self.panel_tab(part).is_none();
        template::Scope::new(format!("workspace-{}", self.docks_epoch))
            .var("explorer", shows("explorer"))
            .var("scratches", shows("scratches"))
            .var("changes", shows("changes"))
            .var("shells", shows("shells"))
            .var("services", shows("services"))
            .var("history", shows("history"))
            .var("right_panel", self.right_open)
            .var("system", self.show_system)
            .var("usage", self.show_usage)
            .var("workspace_status", self.show_workspace_status)
            .var("agents", shows("agents"))
            .var("path", self.root.display().to_string())
            .slot("explorer", self.tree.clone().cached(cache_layout()))
            .slot("scratches", self.scratches.clone().cached(cache_layout()))
            .slot("changes", self.changes_panel(cx).cached(cache_layout()))
            .slot("shells", self.shells.clone().cached(cache_layout()))
            .slot("services", self.services_view.clone().cached(cache_layout()))
            .slot("history", self.history.clone().cached(cache_layout()))
            .slot("system", self.system.clone().cached(cache_layout()))
            .slot("usage", self.usage.clone().cached(cache_layout()))
            .slot("workspace_status", self.status_widget.clone().cached(cache_layout()))
            // Cached like the others: drawn again when its window or a
            // workspace changes (`AgentsView` observes them), not with every
            // frame a terminal draws.
            .slot_opt("agents", self.agents.clone().map(|a| a.cached(cache_layout())))
    }

    /// `part_scope` with the arrangement, for drawing a part outside the
    /// docks (among the panes, in a window of its own): a panel group draws
    /// the panels in it, and takes drops, as in a dock.
    pub fn arranged_scope(&self, me: WeakEntity<Self>, cx: &App) -> template::Scope {
        let scope = self.part_scope(cx);
        let Some(a) = self.arranged.clone() else { return scope };
        let on_change: OnChange = Rc::new(move |change, window, cx| {
            let _ = me.update(cx, |this, cx| this.layout_changed(change, window, cx));
        });
        scope.docks(a, on_change)
    }

    /// The agents panel to draw: its window's.
    pub fn set_agents(&mut self, agents: Entity<AgentsView>) {
        self.agents = Some(agents);
    }

    /// Puts the side panels back where the templates place them.
    fn reset_layout(&mut self, _: &ResetLayout, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, key)) = self.arranged_for.take() {
            self.arrangements.reset(&key);
        }
        self.arrange_problems.clear();
        self.docks_epoch += 1;
        self.panels_changed(cx);
    }

    /// A side panel was shown, hidden, moved or resized: show it so in every
    /// workspace, and keep it so at the next launch.
    fn panels_changed(&mut self, cx: &mut Context<Self>) {
        // It has no side panels: what it holds must not reach the others'.
        if !project_features(self.floating) {
            return;
        }
        let saved = self.saved_panels();
        let panels = cx.default_global::<Panels>();
        panels.rev += 1;
        panels.saved = saved;
        self.panels_rev = panels.rev;
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// The tab of the editor that holds panel `part`.
    fn panel_tab(&self, part: &str) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t, CenterTab::Panel { part: p, .. } if *p == part))
    }

    /// Whether `part` is one of the right panel's tabs (put away or not).
    fn in_tabs(&mut self, part: &str, cx: &App) -> bool {
        let Some(a) = self.arrangement(cx) else { return false };
        self.tabs_dock.as_ref().and_then(|d| a.docks.get(d)).is_some_and(|t| t.as_ref().is_some_and(|t| t.has(part)))
    }

    /// The right panel's tabs that show here, and which of them is on top.
    fn right_tabs(&self) -> (Vec<String>, usize) {
        let tree = self.tabs_dock.as_ref().and_then(|d| self.arranged.as_ref()?.docks.get(d)?.clone());
        let shown = |p: &str| self.part_shown(p) && self.panel_tab(p).is_none();
        match tree.and_then(|t| arrange::shown(&t, &shown)) {
            Some(arrange::Shown::Stack { parts, active, .. }) => (parts, active),
            Some(arrange::Shown::Part(p)) => (vec![p], 0),
            _ => (vec![], 0),
        }
    }

    /// Shows panel `part` wherever it is: its tab in the right panel, which
    /// opens, or its tab in the editor.
    fn reveal_part(&mut self, part: &str, window: &mut Window, cx: &mut Context<Self>) {
        let was = self.part_shown(part);
        self.set_shown(part, true);
        if let Some(ix) = self.panel_tab(part) {
            return self.activate(ix, window, cx);
        }
        let open = self.right_open;
        if self.in_tabs(part, cx)
            && let Some(dock) = self.tabs_dock.clone()
        {
            self.right_open = true;
            self.arrangement_changed(Change::Activate { dock: dock.into(), path: vec![], part: part.to_owned().into() }, cx);
        }
        if !was || open != self.right_open {
            self.panels_changed(cx);
        }
    }

    /// Puts panel `part` away; the right panel closes after its last tab.
    fn hide_part(&mut self, part: &str, cx: &mut Context<Self>) {
        self.set_shown(part, false);
        if self.in_tabs(part, cx) && self.right_tabs().0.is_empty() {
            self.right_open = false;
        }
        self.panels_changed(cx);
    }

    /// What `part`'s key and buttons do: show it, or put it away when it
    /// shows. In the right panel that closes the panel, which keeps its tabs.
    fn toggle_part(&mut self, part: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.panel_tab(part) {
            if self.active == ix {
                self.close_tab(ix, window, cx);
                return self.reveal_part(part, window, cx);
            }
            return self.activate(ix, window, cx);
        }
        if !self.in_tabs(part, cx) {
            self.set_shown(part, !self.part_shown(part));
            return self.panels_changed(cx);
        }
        let (tabs, active) = self.right_tabs();
        if self.right_open && tabs.get(active).is_some_and(|p| p == part) {
            self.right_open = false;
            return self.panels_changed(cx);
        }
        self.reveal_part(part, window, cx);
    }

    /// Opens panel `part` as a tab of the editor, or shows the one there is.
    fn open_panel_tab(&mut self, part: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.panel_tab(part) {
            return self.activate(ix, window, cx);
        }
        let Some(part) = crate::panel_tab::named(part).filter(|_| project_features(self.floating)) else { return };
        let view = cx.new(PanelTab::new);
        let ix = self.push_tab(CenterTab::Panel { part, view });
        self.activate(ix, window, cx);
    }

    /// What the user did to the docks, with a window to do it in.
    fn layout_changed(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        match change {
            Change::Show { part } => {
                // Picked in the right panel: there it goes, from the editor too.
                if let Some(ix) = self.panel_tab(&part) {
                    self.close_tab(ix, window, cx);
                }
                self.reveal_part(&part, window, cx);
            },
            Change::ToEditor { part } => {
                self.open_panel_tab(&part, window, cx);
                // Nothing left beside it.
                if self.right_tabs().0.is_empty() {
                    self.right_open = false;
                }
                self.panels_changed(cx);
            },
            Change::Hide { part } => self.hide_part(&part, cx),
            change => self.arrangement_changed(change, cx),
        }
    }

    fn toggle_explorer(&mut self, _: &ToggleExplorer, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_part("explorer", window, cx);
    }

    fn toggle_changes(&mut self, _: &ToggleChanges, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_part("changes", window, cx);
    }

    fn toggle_scratches(&mut self, _: &ToggleScratches, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_part("scratches", window, cx);
    }

    /// Show the command palette, or Search in Files.
    fn open_palette(&mut self, mode: palette::Mode, window: &mut Window, cx: &mut Context<Self>) {
        // Its files are a whole home folder: none to go to or search.
        if !project_features(self.floating) {
            return;
        }
        let p = self.palette(window, cx);
        let scripts = self.scripts(cx).into_iter().map(|s| s.name).collect();
        p.update(cx, |p, _| p.set_scripts(scripts));
        palette::open(&p, mode, window, cx);
    }

    /// Offer `targets` (implementations, super methods) in the palette.
    fn choose_targets(&mut self, title: String, targets: Vec<palette::Target>, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.palette(window, cx);
        palette::open_targets(&p, title, targets, window, cx);
    }

    /// The palette, made the first time.
    fn palette(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Palette> {
        if self.palette.is_none() {
            let root = self.root.clone();
            let p = cx.new(|cx| Palette::new(root, window, cx));
            let sub = cx.subscribe_in(&p, window, |this, _, ev: &PaletteEvent, window, cx| {
                window.close_dialog(cx);
                this.focus_active(window, cx);
                match ev {
                    PaletteEvent::Run(action) => {
                        // Once focus is back in the workspace, which handles most of them.
                        let action = action.boxed_clone();
                        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
                    },
                    PaletteEvent::Open { path, line, col } => this.open_file_at(path.clone(), *line, Some(*col), window, cx),
                    PaletteEvent::OpenFile(path) => this.open_file(path.clone(), false, window, cx),
                    PaletteEvent::Close => {},
                }
            });
            self.palette = Some((p, sub));
        }
        self.palette.as_ref().map(|(p, _)| p.clone()).expect("made above")
    }

    /// Open `path` (as a preview) with the cursor at 1-based `line`, `col`.
    fn open_file_at(&mut self, path: PathBuf, line: u32, col: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(path.clone(), false, window, cx);
        let view = self.tabs.iter().find_map(|t| match t {
            CenterTab::File { view, .. } if view.read(cx).path() == Some(path.as_path()) => Some(view.clone()),
            _ => None,
        });
        if let Some(view) = view {
            view.update(cx, |v, cx| v.go_to(line, col, window, cx));
        }
    }

    fn toggle_shells(&mut self, _: &ToggleShells, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_part("shells", window, cx);
    }

    fn toggle_history(&mut self, _: &ToggleHistory, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_part("history", window, cx);
    }

    /// Go on with saved session `s` (Session History): here when it was
    /// started in this folder, else in its own folder's workspace.
    fn resume_saved(&mut self, s: &tern_chat::history::Session, chat: bool, window: &mut Window, cx: &mut Context<Self>) {
        let canon = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        match s.cwd.as_deref() {
            Some(dir) if !project_features(self.floating) || canon(dir) != canon(&self.root) => {
                if !dir.is_dir() {
                    let note = format!("{} is gone: the session can only go on in the folder it was started in.", dir.display());
                    window.push_notification(note, cx);
                    return;
                }
                cx.emit(WorkspaceEvent::OpenSession { root: dir.to_owned(), agent: s.agent.clone(), id: s.id.clone(), chat });
            },
            _ => self.open_saved_session(&s.agent, &s.id, chat, window, cx),
        }
    }

    /// Go on with `agent`'s saved conversation `id` in a chat tab (else a
    /// terminal tab); a tab showing it already comes forward instead.
    pub fn open_saved_session(&mut self, agent: &str, id: &str, chat: bool, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.tabs.iter().position(|t| match t {
            CenterTab::Chat { view, .. } => view.read(cx).session() == id,
            CenterTab::Term(t) => t.session.as_deref() == Some(id),
            _ => false,
        });
        if let Some(ix) = shown {
            return self.activate(ix, window, cx);
        }
        let agent = AgentId::new(agent);
        let claude = agent.is(tern_agent::CLAUDE);
        let account = if claude { accounts::on(cx) } else { accounts::DEFAULT.to_owned() };
        if chat {
            self.add_chat(&agent, &account, Some(id.to_owned()), None, window, cx);
        } else {
            let kind = if claude { TabKind::claude() } else { TabKind::Agent(agent) };
            self.add_term(kind, None, Some(id.to_owned()), None, &account, window, cx);
        }
    }

    /// Show a saved session's file: in a tab, unless it is too big to.
    fn open_log(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        const TAB_MAX: u64 = 8 << 20;
        if path.metadata().is_ok_and(|m| m.len() > TAB_MAX) {
            cx.reveal_path(&path);
        } else {
            self.open_file(path, true, window, cx);
        }
    }

    fn toggle_services(&mut self, _: &ToggleServices, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_part("services", window, cx);
    }

    fn toggle_system(&mut self, _: &ToggleSystem, _: &mut Window, cx: &mut Context<Self>) {
        self.show_system = !self.show_system;
        self.panels_changed(cx);
    }

    /// Open the Resources card beside the details card, which opens; where
    /// there is none (the floating workspace), over the System widget.
    fn show_resources(&mut self, _: &ShowResources, window: &mut Window, cx: &mut Context<Self>) {
        if project_features(self.floating) {
            if self.details_shown(cx).is_none() {
                self.toggle_details(window, cx);
            }
            return self.details.update(cx, |d, cx| d.show_resources(cx));
        }
        if !self.show_system {
            self.show_system = true;
            self.panels_changed(cx);
        }
        self.system.update(cx, |s, cx| s.open_card(cx));
    }

    fn toggle_workspace_status(&mut self, _: &ToggleWorkspaceStatus, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_widget("workspace_status", cx);
    }

    fn toggle_usage(&mut self, _: &ToggleUsage, _: &mut Window, cx: &mut Context<Self>) {
        self.show_usage = !self.show_usage;
        self.panels_changed(cx);
    }

    pub fn toggle_agents(&mut self, _: &ToggleAgents, _: &mut Window, cx: &mut Context<Self>) {
        self.show_agents = !self.show_agents;
        self.panels_changed(cx);
    }

    fn ui<R>(&self, pane: PaneId, f: impl FnOnce(&mut PaneUi) -> R) -> R {
        f(self.pane_ui.borrow_mut().entry(pane).or_default())
    }

    fn new_pane(&mut self) -> PaneId {
        let p = self.next_pane;
        self.next_pane += 1;
        p
    }

    /// The pane tab `ix` is in.
    fn pane_of(&self, ix: usize) -> PaneId {
        self.tabs
            .get(ix)
            .and_then(|t| self.tab_pane.get(&t.entity_id()))
            .copied()
            .filter(|p| self.layout.contains(*p))
            .unwrap_or(self.focused)
    }

    /// Pane `pane`'s tabs, in order.
    fn pane_tabs(&self, pane: PaneId) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| self.pane_of(i) == pane).collect()
    }

    /// The tab pane `pane` shows, if it has any.
    fn pane_active_ix(&self, pane: PaneId) -> Option<usize> {
        let tabs = self.pane_tabs(pane);
        let shown = self.pane_active.get(&pane).and_then(|id| tabs.iter().copied().find(|&i| self.tabs[i].entity_id() == *id));
        shown.or_else(|| tabs.iter().copied().find(|&i| !self.hidden(i))).or(tabs.first().copied())
    }

    /// The panes on screen.
    fn shown_panes(&self) -> Vec<PaneId> {
        match self.zoomed.filter(|z| self.layout.contains(*z)) {
            Some(z) => vec![z],
            None => self.layout.panes(),
        }
    }

    /// Add `tab` at the end, in the focused pane; its index.
    /// Opens `url` in a browser tab: the one already showing it, else a
    /// new one in the focused pane.
    pub fn open_browser(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self.tabs.iter().position(|t| matches!(t, CenterTab::Browser { view, .. } if view.read(cx).url() == url));
        match existing {
            Some(ix) => self.activate(ix, window, cx),
            None => self.add_browser(url, window, cx),
        }
    }

    fn on_open_browser(&mut self, action: &crate::browser::OpenBrowser, window: &mut Window, cx: &mut Context<Self>) {
        self.open_browser(action.0.to_string(), window, cx);
    }

    /// A new blank browser tab, shown, its address field taking the keys.
    fn new_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| crate::browser::BrowserView::new(crate::browser::BLANK.to_owned(), window, cx));
        self.push_browser(view.clone(), window, cx);
        // After the tab takes focus, which hands the keys to its page.
        window.defer(cx, move |window, cx| view.update(cx, |v, cx| v.type_address(window, cx)));
    }

    /// A new browser tab loading `url`, shown.
    fn add_browser(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| crate::browser::BrowserView::new(url, window, cx));
        self.push_browser(view, window, cx);
    }

    fn push_browser(&mut self, view: Entity<crate::browser::BrowserView>, window: &mut Window, cx: &mut Context<Self>) {
        let _sub = cx.subscribe_in(&view, window, Self::on_browser_event);
        let ix = self.push_tab(CenterTab::Browser { view, _sub });
        self.activate(ix, window, cx);
    }

    fn on_browser_event(
        &mut self,
        view: &Entity<crate::browser::BrowserView>,
        ev: &crate::browser::BrowserEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::browser::BrowserEvent;
        // No page is made on Linux: a tab only changes there.
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = (view, window);
        match ev {
            BrowserEvent::Changed => cx.notify(),
            #[cfg(target_os = "macos")]
            BrowserEvent::Pressed => {
                if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == view.entity_id()) {
                    let pane = self.pane_of(ix);
                    self.focus_pane(pane, window, cx);
                }
            },
            #[cfg(any(target_os = "macos", windows))]
            BrowserEvent::OpenTab(url) => self.add_browser(url.clone(), window, cx),
            #[cfg(target_os = "macos")]
            BrowserEvent::Popup(popup) => {
                if let Some((url, popup, inbox)) = popup.borrow_mut().take() {
                    let view = cx.new(|cx| crate::browser::BrowserView::adopt(url, popup, inbox, window, cx));
                    self.push_browser(view, window, cx);
                }
            },
            #[cfg(any(target_os = "macos", windows))]
            BrowserEvent::Close => {
                if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == view.entity_id()) {
                    self.close_tab(ix, window, cx);
                }
            },
        }
    }

    /// Shows the pages of the browser tabs the panes show, and hides every
    /// other one: all of them when the workspace is not drawn (`drawn`
    /// false, or [`Self::hide_pages`]). A page is a native view, which
    /// does not go away with the element that laid it out.
    fn present_pages(&mut self, drawn: bool, cx: &mut Context<Self>) {
        let shown: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                CenterTab::Browser { view, .. } => Some((view.clone(), drawn && self.tab_shown(view.entity_id()))),
                _ => None,
            })
            .collect();
        for (view, shown) in shown {
            view.update(cx, |v, cx| v.set_shown(shown, cx));
        }
    }

    /// Hides every browser tab's page: the window no longer draws this
    /// workspace.
    pub fn hide_pages(&mut self, cx: &mut Context<Self>) {
        self.present_pages(false, cx);
    }

    fn push_tab(&mut self, tab: CenterTab) -> usize {
        self.tab_pane.insert(tab.entity_id(), self.focused);
        self.tabs.push(tab);
        self.tabs.len() - 1
    }

    /// Make the panes agree with the tabs: every tab in a pane that exists,
    /// `focused` one of them, and each pane showing one of its tabs that
    /// is not folded away. `active` picks the focused pane when that has tabs.
    fn sync_panes(&mut self) {
        let panes = self.layout.panes();
        if !panes.contains(&self.focused) {
            self.focused = panes[0];
        }
        let live: HashSet<EntityId> = self.tabs.iter().map(CenterTab::entity_id).collect();
        let focused = self.focused;
        self.tab_pane.retain(|id, _| live.contains(id));
        for t in &self.tabs {
            let p = self.tab_pane.entry(t.entity_id()).or_insert(focused);
            if !panes.contains(p) {
                *p = focused;
            }
        }
        self.pane_active.retain(|p, id| panes.contains(p) && live.contains(id));
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        }
        if self.active < self.tabs.len() && !self.pane_tabs(self.focused).is_empty() {
            self.focused = self.pane_of(self.active);
            self.pane_active.insert(self.focused, self.tabs[self.active].entity_id());
        }
        for p in panes {
            let Some(mut ix) = self.pane_active_ix(p) else { continue };
            if self.hidden(ix) {
                match self.nearest_visible(ix) {
                    Some(v) => ix = v,
                    None => self.expand_group_of(ix),
                }
            }
            self.pane_active.insert(p, self.tabs[ix].entity_id());
            if p == self.focused {
                self.active = ix;
            }
        }
    }

    /// Close pane `pane` if it has no tabs; the pane before it takes focus,
    /// as in VS Code. The last pane stays.
    fn drop_if_empty(&mut self, pane: PaneId) {
        if !self.pane_tabs(pane).is_empty() {
            return;
        }
        let order = self.layout.panes();
        if !self.layout.remove(pane) {
            return;
        }
        self.pane_active.remove(&pane);
        self.pane_ui.borrow_mut().remove(&pane);
        if self.zoomed == Some(pane) {
            self.zoomed = None;
        }
        if self.focused == pane {
            let k = order.iter().position(|p| *p == pane).unwrap_or(0);
            self.focus_pane_state(if k > 0 { order[k - 1] } else { order[1] });
        }
        self.sync_panes();
    }

    fn focus_pane_state(&mut self, pane: PaneId) {
        self.focused = pane;
        if let Some(ix) = self.pane_active_ix(pane) {
            self.active = ix;
        }
    }

    /// Make `pane` the one keys and new tabs go to.
    fn focus_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_pane_state(pane);
        self.sync_panes();
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Focus the pane next to the focused one on side `edge`.
    fn focus_toward(&mut self, edge: Edge, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.layout.neighbor(self.focused, edge) {
            if self.zoomed.is_some() {
                self.zoomed = Some(p);
            }
            self.focus_pane(p, window, cx);
        }
    }

    /// Close pane `pane`. Its tabs move to the pane before it rather than
    /// closing, so no terminal is lost.
    fn close_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.layout.panes();
        let Some(k) = order.iter().position(|p| *p == pane).filter(|_| order.len() > 1) else { return };
        let into = if k > 0 { order[k - 1] } else { order[1] };
        for i in self.pane_tabs(pane) {
            self.tab_pane.insert(self.tabs[i].entity_id(), into);
        }
        if self.focused == pane {
            self.focus_pane_state(into);
        }
        self.drop_if_empty(pane);
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Move the tab showing entity `id` to the end of pane `pane`, out of
    /// its group; a pane it leaves empty closes.
    fn move_tab_to_pane(&mut self, id: EntityId, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|t| t.entity_id() == id) else { return };
        let old = self.pane_of(from);
        // The pane it leaves shows its neighbor.
        if self.pane_active.get(&old) == Some(&id)
            && let Some(n) = (from + 1..self.tabs.len()).chain((0..from).rev()).find(|&i| self.pane_of(i) == old && !self.hidden(i))
        {
            self.pane_active.insert(old, self.tabs[n].entity_id());
        }
        let tab = self.tabs.remove(from);
        self.tabs.push(tab);
        self.tab_group.remove(&id);
        self.tab_pane.insert(id, pane);
        self.regroup();
        if let Some(ix) = self.tabs.iter().position(|t| t.entity_id() == id) {
            self.activate(ix, window, cx);
        }
        if old != pane {
            self.drop_if_empty(old);
        }
    }

    /// Split tab `ix`'s pane on side `edge`. The tab moves to the new pane;
    /// when it is its pane's only tab (or the focused pane is empty) the new
    /// pane gets a new terminal like it instead, as iTerm's split does.
    fn split(&mut self, ix: usize, edge: Edge, window: &mut Window, cx: &mut Context<Self>) {
        let empty = self.pane_tabs(self.focused).is_empty();
        let pane = if empty || ix >= self.tabs.len() { self.focused } else { self.pane_of(ix) };
        let tabs = self.pane_tabs(pane);
        let new = self.new_pane();
        self.layout.split(pane, new, edge);
        self.zoomed = None;
        if tabs.len() >= 2 && tabs.contains(&ix) {
            self.move_tab_to_pane(self.tabs[ix].entity_id(), new, window, cx);
        } else {
            let kind = tabs.contains(&ix).then(|| self.tabs[ix].term()).flatten().map_or(TabKind::Shell, |t| t.kind.clone());
            self.focused = new;
            self.add_tab(kind, window, cx);
        }
    }

    /// What dropping the tab showing `id` on part `zone` of pane `pane`'s
    /// content does: join that pane, or split it on that side.
    fn drop_in_pane(&mut self, id: EntityId, pane: PaneId, zone: Zone, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|t| t.entity_id() == id) else { return };
        let same = self.pane_of(from) == pane;
        match zone {
            Zone::Center if same => self.activate(from, window, cx),
            Zone::Center => self.move_tab_to_pane(id, pane, window, cx),
            // Nothing to split off from its own pane.
            Zone::Edge(_) if same && self.pane_tabs(pane).len() < 2 => self.activate(from, window, cx),
            Zone::Edge(edge) => {
                let new = self.new_pane();
                self.layout.split(pane, new, edge);
                self.zoomed = None;
                self.move_tab_to_pane(id, new, window, cx);
            },
        }
    }

    /// Lay the panes out as `cols` × `rows`, like VS Code's Editor Layout:
    /// panes keep their tabs in order, new ones start empty, and the tabs
    /// of panes that no longer fit join the last one.
    fn apply_layout(&mut self, cols: usize, rows: usize, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.layout.panes();
        let n = cols * rows;
        let mut ids: Vec<PaneId> = old.iter().copied().take(n).collect();
        while ids.len() < n {
            ids.push(self.new_pane());
        }
        let last = ids[n - 1];
        for p in old.iter().skip(n) {
            for i in self.pane_tabs(*p) {
                self.tab_pane.insert(self.tabs[i].entity_id(), last);
            }
            self.pane_active.remove(p);
            self.pane_ui.borrow_mut().remove(p);
        }
        self.layout = Layout::grid(cols, rows, &ids);
        self.layout_epoch += 1;
        self.zoomed = None;
        self.sync_panes();
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// One tab per pane in a grid that fits them all (tmux's tiled layout);
    /// past 12 tabs, panes share. A group's tabs stay together.
    fn tile_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        let (cols, rows) = panes::grid_for(n);
        self.apply_layout(cols, rows, window, cx);
        let order = self.layout.panes();
        let k = order.len();
        for i in 0..n {
            let p = if n <= k { order[i] } else { order[i * k / n] };
            self.tab_pane.insert(self.tabs[i].entity_id(), p);
        }
        let groups: Vec<u64> = self.groups.iter().map(|g| g.id).collect();
        for g in groups {
            if let Some(r) = self.group_tabs(g) {
                let p = self.pane_of(r.start);
                for i in r {
                    self.tab_pane.insert(self.tabs[i].entity_id(), p);
                }
            }
        }
        self.pane_active.clear();
        self.focused = self.pane_of(self.active);
        for p in order {
            self.drop_if_empty(p);
        }
        self.sync_panes();
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Let the focused pane fill the center, or put the others back.
    fn toggle_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoomed = if self.zoomed.is_some() || self.layout.panes().len() < 2 { None } else { Some(self.focused) };
        cx.notify();
    }

    /// Show the focused pane's `n`th tab (`usize::MAX`: its last).
    fn activate_nth(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.pane_tabs(self.focused);
        let ix = if n == usize::MAX { tabs.last() } else { tabs.get(n) };
        if let Some(&ix) = ix {
            self.activate(ix, window, cx);
        }
    }

    /// A drag's start. While a tab is dragged, the panes show where it can go.
    fn drag_start<T: Clone + Render>(ws: WeakEntity<Self>) -> impl Fn(&T, Point<Pixels>, &mut Window, &mut App) -> Entity<T> + 'static {
        move |d, _, _, cx| {
            if std::any::TypeId::of::<T>() == std::any::TypeId::of::<DraggedTab>() {
                let _ = ws.update(cx, |this, cx| {
                    this.tab_drag = true;
                    cx.notify();
                });
            }
            cx.new(|_| d.clone())
        }
    }

    /// `scope` with what `menu.pane_layout` and `menu.tab_layout` show here.
    fn layout_menus(&self, scope: template::Scope) -> template::Scope {
        let order = self.layout.panes();
        let presets = panes::PRESETS
            .iter()
            .map(|&(cols, rows, label)| {
                let on = order.len() == cols * rows && self.layout == Layout::grid(cols, rows, &order);
                template::Scope::default().var("label", label).var("on", on)
            })
            .collect();
        scope.var("panes", order.len()).list("presets", presets).list("layouts", tab_layout_entries())
    }

    /// What the items of `menu.pane_layout` and `menu.tab_layout` do.
    fn layout_item(ws: &WeakEntity<Self>, name: &str, entry: Option<usize>) -> Option<template::MenuHandler> {
        match name {
            "preset" => {
                let (cols, rows, _) = *panes::PRESETS.get(entry?)?;
                on_ws(ws, move |this, window, cx| this.apply_layout(cols, rows, window, cx))
            },
            "even" => on_ws(ws, |this, _, cx| {
                this.layout_epoch += 1;
                cx.notify();
            }),
            "tab_layout" => {
                let (layout, _) = *TabLayout::ALL.get(entry?)?;
                Some(Rc::new(move |_, _, cx| {
                    window_state::set_tab_layout(layout);
                    cx.refresh_windows();
                }))
            },
            _ => None,
        }
    }

    /// The center's split `node`; `path` names its resizable groups.
    fn render_layout(&self, node: &Layout, path: &str, cx: &mut Context<Self>) -> AnyElement {
        match node {
            Layout::Pane(p) => self.render_pane(*p, cx),
            Layout::Part(name) => self.render_center_part(name, cx),
            Layout::Split(axis, children) => {
                let id = SharedString::from(format!("panes-{}-{path}", self.layout_epoch));
                let group = match axis {
                    Axis::Horizontal => h_resizable(id),
                    Axis::Vertical => v_resizable(id),
                };
                // Template `split.cell` draws the lines between the panes.
                let on = self.borders();
                let panels: Vec<_> = children
                    .iter()
                    .enumerate()
                    .map(|(k, c)| {
                        let path = format!("{path}.{k}");
                        let body = self.render_layout(c, &path, cx);
                        let line = (k > 0).then_some(on);
                        let (left, top) = if *axis == Axis::Horizontal { (line, None) } else { (None, line) };
                        // Any size, down to nothing.
                        let cell = template::split_cell(format!("panes-{path}"), left, top, on, body, cx);
                        resizable_panel().size_range(px(0.)..Pixels::MAX).child(template::clipped(cell))
                    })
                    .collect();
                group.with_handle_appearance(template::no_line()).children(panels).into_any_element()
            },
        }
    }

    /// Whether the panes are drawn with their borders: not in a panel group
    /// without them.
    fn borders(&self) -> bool {
        self.arranged.as_ref().is_none_or(|a| a.dock_of(PANES).is_none_or(|d| a.bordered(d)))
    }

    /// Pane `pane`: its tabs and the one it shows, its drop zones while a
    /// tab is dragged, and a line along its top when it has focus.
    fn render_pane(&self, pane: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let has_focus = pane == self.focused;
        let focus_line = self.zoomed.is_none() && self.layout.panes().len() > 1 && has_focus;
        let vertical = window_state::tab_layout() == TabLayout::Vertical;
        let title = self.pane_active_ix(pane).map(|ix| self.full_title(ix, cx)).unwrap_or_default();
        let content = match self.pane_active_ix(pane).map(|ix| &self.tabs[ix]) {
            // Cached: one terminal's output then redraws only itself.
            Some(CenterTab::Term(t)) => t.view.clone().cached(cache_layout()).into_any_element(),
            Some(CenterTab::File { view, .. }) => view.clone().cached(cache_layout()).into_any_element(),
            Some(CenterTab::Diff(d)) => d.clone().cached(cache_layout()).into_any_element(),
            Some(CenterTab::Scratch { view: s, .. }) => s.clone().cached(cache_layout()).into_any_element(),
            Some(CenterTab::Log { view, .. }) => view.clone().cached(cache_layout()).into_any_element(),
            Some(CenterTab::Chat { view, .. }) => view.clone().into_any_element(),
            Some(CenterTab::Browser { view, .. }) => view.clone().into_any_element(),
            Some(CenterTab::Panel { part, view }) => self.render_panel_tab(part, view, cx),
            None => self.empty_pane(pane, cx).into_any_element(),
        };
        let scope = template::Scope::new(format!("pane-{pane}"))
            .var("focused", has_focus)
            .var("focus_line", focus_line)
            .var("vertical", vertical)
            .var("title", title)
            .var("tabs", self.pane_tabs(pane).len())
            .var("borders", self.borders())
            .slot("content", content)
            .slot_opt("details", (pane == self.details_pane().0 && self.details_shown(cx).is_some()).then(|| self.details.clone()))
            .slot_opt("drop_overlay", self.drops_on_panes(cx).map(|dock| self.drop_overlay(pane, dock, cx)));
        let scope = if vertical {
            scope.slot("vertical_tabs", self.render_vertical_tabs(pane, cx))
        } else {
            scope.slot("tab_bar", self.render_tab_bar(pane, cx))
        };
        let focus = cx.listener(move |this, _: &MouseDownEvent, window, cx| {
            if this.focused != pane {
                this.focus_pane(pane, window, cx);
            }
        });
        let mut focus = Some(focus);
        template::render(
            "pane",
            scope,
            &mut |frame, _, d| match (frame, d, focus.take()) {
                ("pane", Framed::Box(d), Some(f)) => d.id(("pane", pane as usize)).capture_any_mouse_down(f).into_any_element(),
                (_, d, _) => d.into_any_element(),
            },
            cx,
        )
    }

    /// What an empty pane (from a layout preset) shows (`pane.empty`).
    fn empty_pane(&self, pane: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let ws = cx.entity().downgrade();
        let scope = template::Scope::new(format!("empty-{pane}"));
        template::render(
            "pane.empty",
            scope,
            &mut |name, _, f| Self::pane_frame(&ws, pane, name, f).unwrap_or_else(Framed::into_any_element),
            cx,
        )
    }

    /// What the pane dock allows (`"dock": "center"`).
    fn pane_dock(cx: &App) -> template::PaneDock {
        cx.try_global::<template::Templates>().map(|t| t.pane_dock(PANES)).unwrap_or_default()
    }

    /// While a tab or a pane of this workspace is dragged and the pane dock
    /// takes it somewhere: what it allows.
    fn drops_on_panes(&self, cx: &Context<Self>) -> Option<template::PaneDock> {
        let dock = Self::pane_dock(cx);
        let dragged = cx.try_global::<ActiveDrag>().and_then(|d| d.0.as_ref());
        let pane = dragged.is_some_and(|p| self.dragged_pane(p, cx.entity_id()).is_some());
        let panel = dragged.is_some_and(|p| dock.takes(&p.part, &p.kind));
        (cx.has_active_drag() && (self.tab_drag || pane && dock.panes || panel) && (dock.edges || dock.stack)).then_some(dock)
    }

    /// Whether a panel (not a tab or a pane) is dragged.
    fn panel_dragged(cx: &App) -> bool {
        cx.try_global::<ActiveDrag>().and_then(|d| d.0.as_ref()).is_some_and(|p| p.kind != "pane")
    }

    /// Panel `part` in a tab of the editor.
    fn render_panel_tab(&self, part: &'static str, view: &Entity<PanelTab>, cx: &mut Context<Self>) -> AnyElement {
        let body = template::render_part(part, self.arranged_scope(cx.entity().downgrade(), cx).var(part, true), cx);
        let focus = view.focus_handle(cx);
        div().track_focus(&focus).size_full().flex().flex_col().min_w_0().min_h_0().child(body).into_any_element()
    }

    /// Part `name` among the panes, drawn as in a dock, with drop zones on
    /// its sides while a tab, a pane or a panel the pane dock takes is dragged.
    fn render_center_part(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let body = template::render_part(name, self.arranged_scope(cx.entity().downgrade(), cx), cx);
        let d = div().relative().size_full().flex().flex_col().min_w_0().min_h_0().child(body);
        let Some(dock) = self.drops_on_panes(cx).filter(|d| d.edges) else { return d.into_any_element() };
        let own = cx.try_global::<ActiveDrag>().and_then(|d| d.0.as_ref()).is_some_and(|p| *p.part == *name);
        if own {
            // Let go on its own place: nothing happens (it doesn't float).
            return d.child(div().absolute().inset_0().on_drop(|_: &DraggedPart, _, _| {})).into_any_element();
        }
        let ws = cx.entity().downgrade();
        let target = Layout::Part(name.to_owned());
        if arrange::is_group(name) {
            // Its middle takes panels into it; its sides go beside it.
            let sides = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];
            let bands: Vec<Div> = crate::dock::side_bands::<DraggedPart>(&sides, cx)
                .into_iter()
                .map(|(edge, band)| {
                    let (ws, target, dock) = (ws.clone(), target.clone(), dock.clone());
                    let hover = crate::style::el("drop_zone.hover", cx);
                    let on_tab = {
                        let (ws, target) = (ws.clone(), target.clone());
                        move |t: &DraggedTab, window: &mut Window, cx: &mut App| {
                            let _ = ws.update(cx, |this, cx| {
                                this.tab_drag = false;
                                this.tab_beside(t.tab, &target, edge, window, cx);
                            });
                        }
                    };
                    band.drag_over::<DraggedTab>(move |s, _, _, _| hover.apply(s)).on_drop(on_tab).on_drop(
                        move |p: &DraggedPart, window, cx| {
                            let _ = ws.update(cx, |this, cx| this.drop_part_beside(p, &target, edge, &dock, window, cx));
                        },
                    )
                })
                .collect();
            return d.children(bands).into_any_element();
        }
        let area = format!("{}:part:{name}", cx.entity_id());
        let overlay = crate::dock::zone_overlay(&area, cx);
        let on_tab = {
            let (ws, target) = (ws.clone(), target.clone());
            move |t: &DraggedTab, zone: Zone, window: &mut Window, cx: &mut App| {
                let Zone::Edge(edge) = zone else { return };
                let _ = ws.update(cx, |this, cx| {
                    this.tab_drag = false;
                    this.tab_beside(t.tab, &target, edge, window, cx);
                });
            }
        };
        let overlay = crate::dock::on_zones(overlay, area.clone().into(), true, false, on_tab);
        let overlay = crate::dock::on_zones(overlay, area.into(), true, false, move |p: &DraggedPart, zone, window, cx| {
            let Zone::Edge(edge) = zone else { return };
            let _ = ws.update(cx, |this, cx| this.drop_part_beside(p, &target, edge, &dock, window, cx));
        });
        d.child(overlay).into_any_element()
    }

    /// What dropping `p` (a pane or a panel) on side `edge` of `target` among
    /// the panes does: it moves there.
    fn drop_part_beside(
        &mut self,
        p: &DraggedPart,
        target: &Layout,
        edge: Edge,
        dock: &template::PaneDock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(from) = self.dragged_pane(p, cx.entity_id()) {
            return self.move_pane_beside(from, target, edge, window, cx);
        }
        let locked = cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0);
        if !locked && dock.takes(&p.part, &p.kind) {
            self.arrangement_changed(Change::Center { part: p.part.clone(), target: target.clone(), edge }, cx);
        }
    }

    /// The tab showing `id` in a new pane on side `edge` of `target`.
    fn tab_beside(&mut self, id: EntityId, target: &Layout, edge: Edge, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.iter().any(|t| t.entity_id() == id) || !self.layout.has(target) {
            return;
        }
        let new = self.new_pane();
        self.layout.split_leaf(target, Layout::Pane(new), edge);
        self.zoomed = None;
        self.move_tab_to_pane(id, new, window, cx);
    }

    /// Pane `from` (dragged by its tab bar) moved to side `edge` of `target`.
    fn move_pane_beside(&mut self, from: PaneId, target: &Layout, edge: Edge, window: &mut Window, cx: &mut Context<Self>) {
        if *target == Layout::Pane(from) || !self.layout.has(target) || !self.layout.remove(from) {
            return;
        }
        self.layout.split_leaf(target, Layout::Pane(from), edge);
        self.layout_epoch += 1;
        self.zoomed = None;
        self.sync_panes();
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// What dragging pane `pane` by its tab bar's empty space drags, when the
    /// pane dock takes panes and there is another pane to drop it on.
    fn pane_handle(&self, pane: PaneId, cx: &Context<Self>) -> Option<DraggedPart> {
        let locked = cx.try_global::<crate::dock::LayoutLock>().is_some_and(|l| l.0);
        if locked || !Self::pane_dock(cx).panes || self.layout.panes().len() < 2 {
            return None;
        }
        let title = self.pane_active_ix(pane).map(|ix| self.full_title(ix, cx)).unwrap_or_default();
        Some(DraggedPart {
            part: format!("pane:{}:{pane}", cx.entity_id()).into(),
            kind: "pane".into(),
            title: title.into(),
            floating: false,
            popped: false,
        })
    }

    /// The pane of this workspace that `p` drags, if it drags one.
    fn dragged_pane(&self, p: &DraggedPart, me: EntityId) -> Option<PaneId> {
        let (owner, pane) = p.part.strip_prefix("pane:")?.split_once(':')?;
        (owner == me.to_string()).then(|| pane.parse().ok()).flatten()
    }

    /// Over pane `pane`'s content while a tab or a pane is dragged: the part
    /// under the pointer lights up where it would go (VS Code's drop zones).
    fn drop_overlay(&self, pane: PaneId, dock: template::PaneDock, cx: &mut Context<Self>) -> Div {
        let area = format!("{}:pane:{pane}", cx.entity_id());
        let overlay = crate::dock::zone_overlay(&area, cx);
        let ws = cx.entity().downgrade();
        let on_tab = {
            let ws = ws.clone();
            move |d: &DraggedTab, zone: Zone, window: &mut Window, cx: &mut App| {
                let _ = ws.update(cx, |this, cx| {
                    this.tab_drag = false;
                    this.drop_in_pane(d.tab, pane, zone, window, cx);
                });
            }
        };
        let overlay = crate::dock::on_zones(overlay, area.clone().into(), dock.edges, dock.stack, on_tab);
        // A panel goes on a pane's side, never into it.
        let stack = dock.stack && !Self::panel_dragged(cx);
        crate::dock::on_zones(overlay, area.into(), dock.edges, stack, move |p: &DraggedPart, zone, window, cx| {
            let _ = ws.update(cx, |this, cx| match (this.dragged_pane(p, cx.entity_id()), zone) {
                (Some(from), zone) => this.drop_pane(from, pane, zone, window, cx),
                (None, Zone::Edge(edge)) => this.drop_part_beside(p, &Layout::Pane(pane), edge, &dock, window, cx),
                (None, Zone::Center) => {},
            });
        })
    }

    /// What dropping pane `from` (dragged by its tab bar) on part `zone` of
    /// pane `to` does: its tabs join `to`, or it moves to that side of `to`.
    fn drop_pane(&mut self, from: PaneId, to: PaneId, zone: Zone, window: &mut Window, cx: &mut Context<Self>) {
        if from == to || !self.layout.contains(from) || !self.layout.contains(to) {
            return;
        }
        match zone {
            Zone::Center => {
                for i in self.pane_tabs(from) {
                    self.tab_pane.insert(self.tabs[i].entity_id(), to);
                }
                if self.focused == from {
                    self.focus_pane_state(to);
                }
                self.drop_if_empty(from);
            },
            Zone::Edge(edge) => return self.move_pane_beside(from, &Layout::Pane(to), edge, window, cx),
        }
        self.zoomed = None;
        self.sync_panes();
        self.focus_active(window, cx);
        cx.emit(WorkspaceEvent::TabsChanged);
        cx.notify();
    }

    /// Non-input control commands (see `control`).
    #[cfg(debug_assertions)]
    pub fn control_query(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) -> String {
        match line.trim() {
            "state" => {
                let tabs: Vec<String> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let g = self
                            .group_of(i)
                            .and_then(|g| self.groups.iter().position(|x| x.id == g))
                            .map(|g| format!("@{g}:"))
                            .unwrap_or_default();
                        g + &match t {
                            CenterTab::Term(t) => {
                                format!("term:{}", t.rename.clone().unwrap_or_else(|| t.view.read(cx).title().to_string().into()))
                            },
                            CenterTab::File { view, .. } => format!("file:{}", view.read(cx).debug_state(cx)),
                            CenterTab::Diff(d) => format!("diff:{}", d.read(cx).path().display()),
                            CenterTab::Log { view, .. } => format!("git_log:{}", view.read(cx).root().display()),
                            CenterTab::Chat { view, .. } => format!("chat:{}", view.read(cx).session()),
                            CenterTab::Browser { view, .. } => format!("browser:{}", view.read(cx).url()),
                            CenterTab::Panel { part, .. } => format!("panel:{part}"),
                            CenterTab::Scratch { view: s, .. } => {
                                let s = s.read(cx);
                                format!("scratch:{}{}", s.path().display(), if s.is_dirty() { "*" } else { "" })
                            },
                        }
                    })
                    .collect();
                let groups: Vec<String> = self
                    .groups
                    .iter()
                    .map(|g| format!("{}:{}{}", g.name, GROUP_COLORS[g.color].0, if g.collapsed { ":collapsed" } else { "" }))
                    .collect();
                let order = self.layout.panes();
                let pane_tabs: Vec<Vec<usize>> = order.iter().map(|p| self.pane_tabs(*p)).collect();
                let shown: Vec<Option<usize>> = order.iter().map(|p| self.pane_active_ix(*p)).collect();
                let arrange =
                    self.arranged_for.as_ref().and_then(|(_, k)| self.arrangements.get(k)).map(Arrangement::encode).unwrap_or_default();
                format!(
                    "tabs={tabs:?} groups={groups:?} panes={} pane_tabs={pane_tabs:?} shown={shown:?} focused={} zoomed={} slots={} active={} dialog={} changes={} scratches={} arrange {arrange}",
                    self.layout.encode(&order),
                    order.iter().position(|p| *p == self.focused).unwrap_or(0),
                    self.zoomed.is_some(),
                    self.slots().len(),
                    self.active,
                    window.has_active_dialog(cx),
                    self.show_changes,
                    if self.show_scratches { self.scratches.read(cx).len() as isize } else { -1 }
                )
            },
            cmd if cmd.starts_with("term-") => {
                let Some(view) = self.tabs.get(self.active).and_then(CenterTab::term).map(|t| t.view.clone()) else {
                    return "error: the active tab is no terminal".into();
                };
                let (name, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
                match name {
                    // `\n` = Enter, `\e` = Escape, `\a` = BEL.
                    "term-type" => {
                        let bytes = arg.replace("\\n", "\r").replace("\\e", "\x1b").replace("\\a", "\x07").into_bytes();
                        view.update(cx, |v, cx| v.write_input(bytes, cx));
                        "ok".into()
                    },
                    "term-screen" => view.read(cx).debug_screen(),
                    "term-info" => {
                        let rang: Vec<bool> = self.tabs.iter().filter_map(CenterTab::term).map(|t| t.rang).collect();
                        format!("{} rang={rang:?} running={:?}", view.read(cx).debug_info(), self.running(cx))
                    },
                    "term-paste-path" => {
                        let paths: Vec<PathBuf> = arg.split('|').map(PathBuf::from).collect();
                        view.update(cx, |v, cx| v.debug_paste_paths(&paths, cx));
                        "ok".into()
                    },
                    _ => format!("error: unknown command {name:?}"),
                }
            },
            "tree" => format!("{} focused={}", self.tree.read(cx).debug_state(cx), self.tree.focus_handle(cx).contains_focused(window, cx)),
            cmd if cmd.starts_with("scratch-new ") => {
                self.new_scratch(cmd["scratch-new ".len()..].trim(), window, cx);
                "ok".into()
            },
            cmd if cmd.starts_with("scratch-open ") => {
                let name = cmd["scratch-open ".len()..].trim();
                match scratch::list(&scratch::dir()).into_iter().find(|p| p.file_name().is_some_and(|n| n == name)) {
                    Some(path) => {
                        self.open_scratch(path, window, cx);
                        "ok".into()
                    },
                    None => format!("error: no scratch named {name:?}"),
                }
            },
            cmd if cmd.starts_with("scratch-text ") => match self.tabs.get(self.active) {
                Some(CenterTab::Scratch { view: s, .. }) => {
                    let text = cmd["scratch-text ".len()..].replace("\\n", "\n");
                    s.update(cx, |s, cx| s.set_text(&text, window, cx));
                    "ok".into()
                },
                _ => "error: active tab is not a scratch buffer".into(),
            },
            // Drop tab FROM onto slot TO, as a drag in the tab bar does.
            cmd if cmd.starts_with("tab-move ") => {
                let mut n = cmd["tab-move ".len()..].split_whitespace().map(str::parse::<usize>);
                match (n.next(), n.next()) {
                    (Some(Ok(from)), Some(Ok(to))) if from < self.tabs.len() => {
                        let join = self.group_of(to.min(self.tabs.len() - 1));
                        self.move_tab(self.tabs[from].entity_id(), to, join, window, cx);
                        "ok".into()
                    },
                    _ => "error: tab-move FROM TO".into(),
                }
            },
            // Scroll, wrap or list tabs vertically (as the menus' Tab Layout does).
            cmd if cmd.starts_with("tab-layout ") => match TabLayout::parse(&cmd["tab-layout ".len()..]) {
                Some(layout) => {
                    window_state::set_tab_layout(layout);
                    cx.refresh_windows();
                    "ok".into()
                },
                None => "error: tab-layout scroll|wrap|vertical".into(),
            },
            "tab-scroll" => {
                let scroll = self.ui(self.focused, |u| u.tab_scroll.clone());
                let (offset, max) = (scroll.offset().x, scroll.max_offset().x);
                format!("offset={} max={} layout={}", f32::from(offset), f32::from(max), window_state::tab_layout().key())
            },
            // Tab groups, by tab index and group index (as in `state`).
            cmd if cmd.starts_with("group-") => {
                let mut args = cmd.split_whitespace();
                let op = args.next().unwrap_or_default();
                let mut num = || args.next().and_then(|n| n.parse::<usize>().ok());
                let rest = cmd.splitn(3, ' ').nth(2).unwrap_or_default().to_owned();
                let group = |this: &Self, n: Option<usize>| n.and_then(|n| this.groups.get(n)).map(|g| g.id);
                match op {
                    "group-new" => match num().filter(|&ix| ix < self.tabs.len()) {
                        Some(ix) => {
                            self.new_group(ix);
                            self.groups_changed(cx);
                            "ok".into()
                        },
                        None => "error: group-new TAB".into(),
                    },
                    "group-add" => match (num().filter(|&ix| ix < self.tabs.len()), num()) {
                        (Some(ix), g) => match group(self, g) {
                            Some(g) => {
                                self.add_to_group(ix, g, cx);
                                "ok".into()
                            },
                            None => "error: no such group".into(),
                        },
                        _ => "error: group-add TAB GROUP".into(),
                    },
                    "group-remove" => match num() {
                        Some(ix) => {
                            self.remove_from_group(ix, window, cx);
                            "ok".into()
                        },
                        None => "error: group-remove TAB".into(),
                    },
                    "group-move" => match (group(self, num()), num()) {
                        (Some(g), Some(to)) => {
                            self.move_group(g, to, cx);
                            "ok".into()
                        },
                        _ => "error: group-move GROUP TAB".into(),
                    },
                    _ => {
                        let Some(g) = group(self, num()) else { return "error: no such group".into() };
                        match op {
                            "group-toggle" => self.toggle_group(g, window, cx),
                            "group-name" => self.set_group_name(g, &rest, cx),
                            "group-color" => match GROUP_COLORS.iter().position(|c| c.0 == rest.trim()) {
                                Some(c) => self.set_group_color(g, c, cx),
                                None => return "error: unknown color".into(),
                            },
                            "group-ungroup" => self.ungroup(g, window, cx),
                            "group-close" => self.close_group(g, window, cx),
                            _ => return format!("error: unknown command {op:?}"),
                        }
                        "ok".into()
                    },
                }
            },
            // Panes, by tab index and pane index (as in `state`).
            cmd if cmd.starts_with("pane-") => {
                let mut args = cmd.split_whitespace();
                let op = args.next().unwrap_or_default();
                let args: Vec<&str> = args.collect();
                let num = |k: usize| args.get(k).and_then(|n| n.parse::<usize>().ok());
                let order = self.layout.panes();
                let tab = num(0).filter(|&i| i < self.tabs.len());
                match op {
                    // What dropping tab TAB on part ZONE of pane PANE's content does.
                    "pane-drop" => match (tab, num(1).and_then(|k| order.get(k)), args.get(2).and_then(|z| Zone::parse(z))) {
                        (Some(ix), Some(&p), Some(zone)) => self.drop_in_pane(self.tabs[ix].entity_id(), p, zone, window, cx),
                        _ => return "error: pane-drop TAB PANE center|left|right|up|down".into(),
                    },
                    "pane-split" => match (tab, args.get(1).and_then(|e| Edge::parse(e))) {
                        (Some(ix), Some(edge)) => self.split(ix, edge, window, cx),
                        _ => return "error: pane-split TAB left|right|up|down".into(),
                    },
                    "pane-layout" => match (num(0), num(1)) {
                        (Some(c), Some(r)) if (1..=4).contains(&c) && (1..=4).contains(&r) => self.apply_layout(c, r, window, cx),
                        _ => return "error: pane-layout COLS ROWS".into(),
                    },
                    // What dropping pane FROM (dragged by its tab bar) on part ZONE of pane TO does.
                    "pane-move" => match (
                        num(0).and_then(|k| order.get(k)),
                        num(1).and_then(|k| order.get(k)),
                        args.get(2).and_then(|z| Zone::parse(z)),
                    ) {
                        (Some(&from), Some(&to), Some(zone)) => self.drop_pane(from, to, zone, window, cx),
                        _ => return "error: pane-move FROM TO center|left|right|up|down".into(),
                    },
                    "pane-tile" => self.tile_tabs(window, cx),
                    "pane-zoom" => self.toggle_zoom(cx),
                    "pane-focus" => match (num(0).and_then(|k| order.get(k)), args.first().and_then(|e| Edge::parse(e))) {
                        (Some(&p), _) => self.focus_pane(p, window, cx),
                        (_, Some(edge)) => self.focus_toward(edge, window, cx),
                        _ => return "error: pane-focus PANE|left|right|up|down".into(),
                    },
                    "pane-close" => match num(0).and_then(|k| order.get(k)) {
                        Some(&p) => self.close_pane(p, window, cx),
                        None => return "error: pane-close PANE".into(),
                    },
                    _ => return format!("error: unknown command {op:?}"),
                }
                "ok".into()
            },
            // Floats PART at X Y (pixels from the workspace's top-left), W wide and H high.
            cmd if cmd.starts_with("part-float ") => {
                let args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
                let n: Option<Vec<f32>> = args.iter().skip(1).map(|a| a.parse().ok()).collect();
                let (Some(part), Some([x, y, w, h]), Some(area)) = (args.first(), n.as_deref(), self.float_area) else {
                    return "error: part-float PART X Y W H".into();
                };
                let rect = arrange::Rect { x: *x, y: *y, w: *w, h: *h };
                let change = Change::Float { part: (*part).to_owned().into(), rect, area: crate::dock::area_size(area) };
                self.arrangement_changed(change, cx);
                "ok".into()
            },
            // Moves PART to a window of its own at X Y (pixels on this window's display), W wide and H high.
            cmd if cmd.starts_with("part-window ") => {
                let args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
                let n: Option<Vec<f32>> = args.iter().skip(1).map(|a| a.parse().ok()).collect();
                let (Some(part), Some([x, y, w, h])) = (args.first(), n.as_deref()) else {
                    return "error: part-window PART X Y W H".into();
                };
                let display = window.display(cx).and_then(|d| d.uuid().ok()).map(|u| u.to_string()).unwrap_or_default();
                self.pop_out_at(part, display, (*x, *y), Some((*w, *h)), cx);
                "ok".into()
            },
            cmd if cmd.starts_with("part-dock ") => {
                self.dock_part(&crate::dock::DockPart(cmd["part-dock ".len()..].trim().to_owned().into()), window, cx);
                "ok".into()
            },
            "layout-edit" => {
                self.toggle_edit_layout(&ToggleEditLayout, window, cx);
                "ok".into()
            },
            "panel-new" => {
                self.new_panel(&NewPanel, window, cx);
                "ok".into()
            },
            // Lays out GROUP's panels as MODE, draws it with its borders or
            // without, or closes it.
            cmd if cmd.starts_with("panel-mode ") || cmd.starts_with("panel-border ") || cmd.starts_with("panel-close ") => {
                let args: Vec<&str> = cmd.split_whitespace().collect();
                let (verb, group, arg) = (args.first().copied(), args.get(1), args.get(2).copied());
                let change = match (verb, group, arg, arg.and_then(arrange::GroupMode::parse)) {
                    (Some("panel-mode"), Some(g), _, Some(mode)) => Change::GroupMode { group: (*g).to_owned().into(), mode },
                    (Some("panel-border"), Some(g), Some(on @ ("on" | "off")), _) => {
                        Change::GroupBorder { group: (*g).to_owned().into(), on: on == "on" }
                    },
                    (Some("panel-close"), Some(g), None, _) => Change::CloseGroup { group: (*g).to_owned().into() },
                    _ => return "error: panel-mode GROUP grid|tabs|stack, panel-border GROUP on|off, or panel-close GROUP".into(),
                };
                self.arrangement_changed(change, cx);
                "ok".into()
            },
            "layout-reset" => {
                self.reset_layout(&ResetLayout, window, cx);
                "ok".into()
            },
            "resources" => {
                self.show_resources(&ShowResources, window, cx);
                "ok".into()
            },
            "history-show" => {
                self.toggle_history(&ToggleHistory, window, cx);
                "ok".into()
            },
            cmd if cmd.starts_with("history-") => {
                let cmd = cmd["history-".len()..].to_owned();
                self.history.update(cx, |h, cx| h.control(&cmd, cx))
            },
            // What the menu bar's Open does for session or chat ID.
            cmd if cmd.starts_with("reveal ") => {
                let Ok(id) = cmd["reveal ".len()..].trim().parse::<u64>() else { return "error: reveal ID".into() };
                cx.defer(move |cx| crate::main_window::reveal_session(id, cx));
                "ok".into()
            },
            cmd if cmd == "chat-new" || cmd.starts_with("chat-new ") => {
                let agent = AgentId::new(cmd.split_whitespace().nth(1).unwrap_or(tern_agent::CLAUDE));
                self.add_chat(&agent, accounts::DEFAULT, None, None, window, cx);
                "ok".into()
            },
            // `claude-switch`: its name before other agents.
            "agent-switch" | "claude-switch" => {
                self.switch_agent_view(self.active, window, cx);
                "ok".into()
            },
            cmd if cmd.starts_with("agent-new ") => {
                let id = cmd["agent-new ".len()..].trim();
                if tern_agent::registry().get(id).is_none() {
                    return format!("error: no agent {id} (tern --agents lists them)");
                }
                self.new_agent_tab(AgentId::new(id), window, cx);
                "ok".into()
            },
            cmd if cmd.starts_with("chat-open ") => {
                let mut words = cmd["chat-open ".len()..].split_whitespace();
                let id = words.next().unwrap_or_default().to_owned();
                let agent = words.next().unwrap_or(tern_agent::CLAUDE);
                self.add_chat(&AgentId::new(agent), accounts::DEFAULT, Some(id), None, window, cx);
                "ok".into()
            },
            cmd if cmd.starts_with("chat-") => {
                let Some(CenterTab::Chat { view, .. }) = self.tabs.get(self.active) else {
                    return "error: the active tab is no chat".into();
                };
                let view = view.clone();
                let (name, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
                match name {
                    "chat-send" => {
                        view.update(cx, |v, cx| v.debug_send(arg, false, window, cx));
                        "ok".into()
                    },
                    "chat-steer" => {
                        view.update(cx, |v, cx| v.debug_send(arg, true, window, cx));
                        "ok".into()
                    },
                    "chat-type" => {
                        view.update(cx, |v, cx| v.debug_type(arg, window, cx));
                        "ok".into()
                    },
                    "chat-state" => view.read(cx).debug_state(cx),
                    "chat-trust" => {
                        view.update(cx, |v, cx| v.debug_trust(cx));
                        "ok".into()
                    },
                    "chat-mode" => view.update(cx, |v, cx| v.debug_mode(arg, cx)),
                    "chat-effort" => view.update(cx, |v, cx| v.debug_effort(arg, cx)),
                    "chat-rewind" => view.update(cx, |v, cx| v.debug_rewind(arg, window, cx)),
                    "chat-agent" => view.update(cx, |v, cx| v.debug_agent(arg, cx)),
                    "chat-switch" => view.update(cx, |v, cx| v.debug_switch(arg, window, cx)),
                    "chat-limit" => view.update(cx, |v, cx| v.debug_limit(arg, cx)),
                    "chat-account" => view.update(cx, |v, cx| v.debug_account(arg, cx)),
                    // Click button NAME on the last open request (`allow`, `deny`, ...).
                    "chat-answer" => view.update(cx, |v, cx| v.debug_answer(arg, cx)),
                    _ => format!("error: unknown command {name:?}"),
                }
            },
            // What dropping PART in DOCK does: before, after, onto or on a side of TARGET, or at its end.
            cmd if cmd.starts_with("part-move ") => {
                let args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
                let at = match (args.get(2).copied(), args.get(3)) {
                    (Some("before"), Some(t)) => arrange::Drop::Before((*t).to_owned()),
                    (Some("after"), Some(t)) => arrange::Drop::After((*t).to_owned()),
                    (Some("stack"), Some(t)) => arrange::Drop::Stack((*t).to_owned()),
                    (Some(e), Some(t)) if arrange::Edge::parse(e).is_some() => {
                        arrange::Drop::Edge((*t).to_owned(), arrange::Edge::parse(e).unwrap())
                    },
                    (Some("end"), None) => arrange::Drop::End,
                    _ => return "error: part-move PART DOCK before|after|stack|left|right|up|down|end [TARGET]".into(),
                };
                let (part, dock) = (args[0], args[1]);
                let kind = cx.try_global::<template::Templates>().and_then(|t| t.kind_of(part).map(str::to_owned));
                let Some(kind) = kind else { return format!("error: no part {part:?}") };
                let change = Change::Move { part: part.to_owned().into(), kind: kind.into(), dock: dock.to_owned().into(), at };
                self.arrangement_changed(change, cx);
                "ok".into()
            },
            // What dropping PART on side EDGE of TARGET (a pane's index, or a part among the panes) does.
            cmd if cmd.starts_with("part-center ") => {
                let args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
                let order = self.layout.panes();
                let target = match args.get(1) {
                    Some(t) if t.chars().all(|c| c.is_ascii_digit()) => {
                        t.parse::<usize>().ok().and_then(|k| order.get(k)).map(|p| Layout::Pane(*p))
                    },
                    Some(t) => Some(Layout::Part((*t).to_owned())),
                    None => None,
                };
                let (Some(part), Some(target), Some(edge)) = (args.first(), target, args.get(2).and_then(|e| Edge::parse(e))) else {
                    return "error: part-center PART PANE|PART left|right|up|down".into();
                };
                let kind = cx.try_global::<template::Templates>().and_then(|t| t.kind_of(part).map(str::to_owned));
                let Some(kind) = kind else { return format!("error: no part {part:?}") };
                let p =
                    DraggedPart { part: (*part).to_owned().into(), kind: kind.into(), title: "".into(), floating: false, popped: false };
                self.drop_part_beside(&p, &target, edge, &Self::pane_dock(cx), window, cx);
                "ok".into()
            },
            // Open a file with the cursor at 1-based LINE and COL.
            cmd if cmd.starts_with("file-at ") => {
                let mut parts = cmd["file-at ".len()..].split_whitespace();
                match (parts.next(), parts.next().and_then(|l| l.parse().ok()), parts.next().and_then(|c| c.parse().ok())) {
                    (Some(rel), Some(line), Some(col)) => {
                        self.open_file_at(self.root.join(rel), line, Some(col), window, cx);
                        "ok".into()
                    },
                    _ => "error: file-at REL LINE COL".into(),
                }
            },
            "context-state" => match self.shown_chat() {
                Some(chat) => format!("{:?}", chat.read(cx).context_shown()),
                None => format!("{:?}", self.usage.read(cx).context()),
            },
            "context-hand-off" => {
                self.hand_off(cx);
                "ok".into()
            },
            "context-resume" => {
                self.resume_handoff(cx);
                "ok".into()
            },
            cmd if cmd.starts_with("context-guard ") => {
                let mut parts = cmd["context-guard ".len()..].split_whitespace();
                let Some(limit) = parts.next().and_then(|l| l.parse().ok()) else { return "error: context-guard LIMIT [manual]".into() };
                self.set_guard(crate::agents::ContextGuard { on: true, limit, auto_switch: parts.next().is_none() }, cx);
                "ok".into()
            },
            cmd if cmd.starts_with("file-open ") => {
                let path = self.root.join(cmd["file-open ".len()..].trim());
                self.open_file(path, true, window, cx);
                "ok".into()
            },
            // What a click on web link URL does (`browser::open`).
            cmd if cmd.starts_with("browser-open ") => {
                let url = cmd["browser-open ".len()..].trim().to_owned();
                crate::browser::open(&url, false, window, cx);
                "ok".into()
            },
            other => format!("error: unknown command {other:?}"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// When the folder is a git worktree: its repository's main checkout,
    /// and the branch it has checked out.
    pub fn worktree(&self) -> Option<(&Path, Option<&str>)> {
        self.worktree.as_ref().map(|(main, branch)| (main.as_path(), branch.as_deref()))
    }

    /// The worktrees Tern made below the folder, as last read.
    pub fn worktrees_below(&self) -> &[tern_fs::root_worktree::Below] {
        &self.below
    }

    /// The worktree below the folder the agent of tab `id` works in.
    pub fn tab_worktree(&self, id: EntityId) -> Option<&Path> {
        self.tabs.iter().find(|t| t.entity_id() == id)?.works()?.worktree.as_deref()
    }

    /// When the folder is a root: its repositories.
    pub fn repos_below(&self) -> &[PathBuf] {
        &self.repos_below
    }

    /// Whether worktrees can be made of the folder: a repository's
    /// checkout, or a folder of repositories (not a worktree itself).
    pub fn makes_worktrees(&self) -> bool {
        self.worktree.is_none() && (self.in_repo || !self.repos_below.is_empty())
    }

    /// Read what the folder is a worktree of, and of what repositories.
    fn read_worktree(&mut self) {
        match tern_fs::root_worktree::of(&self.root) {
            Some(rw) => {
                self.worktree = Some((rw.root.clone(), rw.branch().map(str::to_owned)));
                self.worktree_repos = rw.repos.into_iter().map(|(p, _)| p).collect();
            },
            None => {
                self.worktree = tern_fs::worktree::linked(&self.root);
                self.worktree_repos.clear();
            },
        }
    }

    /// Read [`Self::tern_worktrees`] again (one was made or removed).
    pub fn refresh_worktrees(&mut self, cx: &mut Context<Self>) {
        // A worktree removed: its agents work in the folder again.
        let mut gone = false;
        for works in self.tabs.iter_mut().filter_map(CenterTab::works_mut) {
            if works.worktree.as_ref().is_some_and(|w| !w.exists()) {
                *works = WorksIn::default();
                gone = true;
            }
        }
        if gone {
            self.prune_worktree_changes();
            cx.emit(WorkspaceEvent::TabsChanged);
        }
        if let Some((_, ChangesPick::Worktree(w))) = &self.changes_pick
            && !w.exists()
        {
            self.changes_pick = None;
        }
        self.read_below(cx);
        if self.worktree.is_none() {
            self.tern_worktrees = tern_worktrees_of(&self.root);
            self.repos_below = repos_below(&self.root);
            self.in_repo = tern_fs::git::repo_for(&self.root).is_some();
            cx.notify();
        } else {
            self.read_worktree();
            cx.notify();
        }
    }
}

/// A worktree Tern made of a repository or a root, open or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownWorktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// For a root worktree: its repositories.
    pub repos: Vec<PathBuf>,
}

/// The repositories of `root` when it is a root (see
/// `tern_fs::root_worktree`).
fn repos_below(root: &Path) -> Vec<PathBuf> {
    if tern_fs::root_worktree::is_root(root) { tern_fs::root_worktree::repos_of(root) } else { vec![] }
}

/// The worktrees in `root`'s `.worktrees` that git says are `root`'s, or
/// the root worktrees of `root` when it is a root, by folder name: a few
/// small files read, no git run.
fn tern_worktrees_of(root: &Path) -> Vec<KnownWorktree> {
    let Ok(dir) = std::fs::read_dir(root.join(tern_fs::worktree::DIR)) else { return vec![] };
    let mut out: Vec<KnownWorktree> = dir
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| {
            let (main, branch) = tern_fs::worktree::linked(&p)?;
            let same = |a: &Path, b: &Path| dunce::canonicalize(a).ok() == dunce::canonicalize(b).ok();
            same(&main, root).then_some(KnownWorktree { path: dunce::canonicalize(&p).unwrap_or(p), branch, repos: vec![] })
        })
        .collect();
    if out.is_empty() && tern_fs::root_worktree::is_root(root) {
        out = tern_fs::root_worktree::list(root)
            .into_iter()
            .map(|rw| KnownWorktree {
                branch: rw.branch().map(str::to_owned),
                repos: rw.repos.into_iter().map(|(p, _)| p).collect(),
                path: rw.path,
            })
            .collect();
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// What closing chat `v` would end, as Orca's busy chat: its turn (or its
/// start), the subagents it started, or the commands it runs in the
/// background.
fn chat_running(v: &ChatView) -> Option<String> {
    let registry = tern_agent::registry();
    let agent = v.agent();
    let name = registry.get(agent.as_str()).map_or_else(|| agent.to_string(), |d| d.short_name.clone());
    if matches!(v.status(), ActivityStatus::Working | ActivityStatus::Blocked) {
        return Some(format!("{name}, mid-turn"));
    }
    let (agents, commands) = (v.running_subagents(), v.background_commands());
    let plural = |n: usize, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
    match (agents, commands) {
        (0, 0) => None,
        (a, 0) => Some(format!("{name}, {}", plural(a, "subagent"))),
        (0, c) => Some(format!("{name}, {}", plural(c, "background command"))),
        (a, c) => Some(format!("{name}, {} and {}", plural(a, "subagent"), plural(c, "background command"))),
    }
}

/// Ask before closing `what` while `jobs` run in it; `then` closes it. With
/// `confirm.close_running` off (the dialog's "Don't ask again"), it closes
/// at once.
pub fn confirm_close<T: 'static>(
    jobs: Vec<String>,
    what: &str,
    window: &mut Window,
    cx: &mut Context<T>,
    then: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
) {
    if !crate::settings::ConfirmCloseRunning::on(cx) {
        return cx.defer_in(window, then);
    }
    let detail = format!("Still running: {}. Closing stops {}.", jobs.join(", "), if jobs.len() == 1 { "it" } else { "them" });
    let title = format!("Close {what}?");
    let me = cx.entity().downgrade();
    // Its buttons are drawn each frame; the first click closes it.
    let then = Rc::new(RefCell::new(Some(then)));
    let skip = Rc::new(Cell::new(false));
    window.open_dialog(cx, move |dialog, _, cx| {
        let (then, skip, me) = (then.clone(), skip.clone(), me.clone());
        let scope = || template::Scope::new("close-running").var("skip", skip.get());
        let footer = template::render(
            "dialog.close_running.footer",
            scope(),
            &mut |n, _, f| match (n, f) {
                ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                ("ok", Framed::Button(b)) => {
                    let (then, skip, me) = (then.clone(), skip.clone(), me.clone());
                    b.on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        if skip.get() {
                            crate::settings::ConfirmCloseRunning::turn_off(cx);
                        }
                        if let Some(then) = then.borrow_mut().take() {
                            let _ = me.update(cx, |this, cx| then(this, window, cx));
                        }
                    })
                    .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        let (detail, skip) = (detail.clone(), skip.clone());
        dialog.w(style::dialog_width(false, cx)).title(title.clone()).footer(footer).content(move |c, _, cx| {
            let skip = skip.clone();
            let scope = template::Scope::new("close-running").var("detail", detail.clone()).var("skip", skip.get());
            c.child(template::render(
                "dialog.close_running",
                scope,
                &mut |n, _, f| match (n, f) {
                    ("skip", Framed::Checkbox(b)) => {
                        let skip = skip.clone();
                        b.on_click(move |on, window, _| {
                            skip.set(*on);
                            window.refresh();
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            ))
        })
    });
}

/// The layout of a cached view: it fills the place it is given (a cached
/// view isn't measured from its contents).
fn cache_layout() -> StyleRefinement {
    StyleRefinement::default().size_full()
}

pub(crate) fn notify_system(title: &str, body: &str, cx: &mut App) {
    cx.show_system_notification(SystemNotification {
        tag: "tern".into(),
        title: title.to_owned().into(),
        body: body.to_owned().into(),
        actions: vec![],
    });
}

/// What a title bar button of a panel does.
pub type TitleClick = Rc<dyn Fn(&mut Window, &mut App)>;

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !project_features(self.floating) {
            // Drawn: in a window's panes, or in its place.
            self.present_pages(true, cx);
            self.fill_empty(window, cx);
            return self.render_floating(cx).into_any_element();
        }
        // Session History lists the sessions of where the active tab works.
        let works_in = match self.changes_shown(cx) {
            ChangesPick::Worktree(w) => w,
            ChangesPick::Folder => self.root.clone(),
        };
        self.history.update(cx, |h, cx| h.set_current(Some(works_in), cx));
        // The floating workspace, shown here, takes the panes' place.
        let guest_here = crate::floating::shown_here(window.window_handle(), cx).is_some_and(|f| f.entity_id() != cx.entity_id());
        self.present_pages(!guest_here, cx);
        if !guest_here {
            self.fill_empty(window, cx);
        }
        // Its agents' shells come and go with their tabs (a terminal tells
        // of a change by notifying this): the panel redraws only on a change.
        let shells = self.shell_rows(cx);
        self.shells.update(cx, |s, cx| s.set(shells, cx));
        // A drag that ended outside every drop target leaves these behind.
        if !cx.has_active_drag() {
            self.tab_drag = false;
            if cx.try_global::<DropHint>().is_some_and(|h| h.0.is_some()) {
                cx.set_global(DropHint(None));
            }
            if cx.try_global::<crate::dock::Resizing>().is_some_and(|r| r.0.is_some()) {
                cx.set_global(crate::dock::Resizing(None));
            }
            if cx.try_global::<ActiveDrag>().is_some_and(|d| d.0.is_some()) {
                cx.set_global(ActiveDrag(None));
                // Other windows drew zones for the drag too.
                cx.defer(|cx| cx.refresh_windows());
            }
        }
        self.sync_panes();
        self.sync_details(cx);
        let arrangement = self.arrangement(cx);
        // The parts the arrangement puts among the panes, and no others.
        let centered: Vec<&str> = arrangement.iter().flat_map(|a| a.center.keys().map(String::as_str)).collect();
        if self.layout.fit_parts(&centered) {
            self.layout_epoch += 1;
        }
        // The floating workspace, while this window shows it, takes the
        // place of the panes (the side panels stay).
        let guest = crate::floating::shown_here(window.window_handle(), cx).filter(|f| f.entity_id() != cx.entity_id());
        let center = match (&guest, self.zoomed.filter(|z| self.layout.contains(*z))) {
            (Some(_), _) => None,
            (None, Some(z)) => Some(self.render_pane(z, cx)),
            (None, None) => {
                let layout = self.layout.shown(&|p| self.part_shown(p)).unwrap_or_else(|| self.layout.clone());
                Some(self.render_layout(&layout, "0", cx))
            },
        };

        let left_strip = self.strip("left", arrangement.as_deref(), cx);
        let mut scope = self.part_scope(cx).launcher(self.launcher.clone());
        if guest.is_some() {
            // The panels of this folder say nothing of the floating workspace.
            for part in ["explorer", "changes", "scratches", "shells", "services", "right_panel"] {
                scope = scope.var(part, false);
            }
        }
        let ws = cx.entity().downgrade();
        let on_change: OnChange = Rc::new(move |change, window, cx| {
            let _ = ws.update(cx, |this, cx| this.layout_changed(change, window, cx));
        });
        let floats = crate::dock::Floats {
            floating: arrangement
                .iter()
                .flat_map(|a| a.floating.iter().filter(|(_, f)| f.window.is_none()).map(|(p, _)| p.clone()))
                .collect(),
            popped: arrangement
                .iter()
                .flat_map(|a| a.floating.iter().filter(|(_, f)| f.window.is_some()).map(|(p, _)| p.clone()))
                .collect(),
            centered: arrangement.iter().flat_map(|a| a.center.keys().cloned()).collect(),
            ..Default::default()
        };
        if let Some(a) = arrangement.clone() {
            scope = scope.docks(a, on_change.clone());
        }
        // The bar marks the account the shown Claude tab runs as. Told
        // after this draw, not during it.
        let current = self.tabs.get(self.active).and_then(CenterTab::term).filter(|t| t.kind.is_claude()).map(|t| t.account.clone());
        if self.usage.read(cx).current() != current.as_deref() {
            let usage = self.usage.clone();
            cx.defer(move |cx| usage.update(cx, |u, cx| u.set_current(current, cx)));
        }
        // Whose quota the bar shows.
        let tab_agent = match self.tabs.get(self.active) {
            Some(CenterTab::Term(t)) => t.kind.agent().cloned(),
            Some(CenterTab::Chat { view, .. }) => Some(view.read(cx).agent()),
            _ => None,
        };
        if self.usage.read(cx).own() != tab_agent.as_ref().filter(|a| !a.is(tern_agent::CLAUDE)) {
            let usage = self.usage.clone();
            cx.defer(move |cx| usage.update(cx, |u, cx| u.set_tab_agent(tab_agent, cx)));
        }
        // And how full its context window is, with the limit it keeps. A
        // chat shows that itself, by its send button.
        let context = self.tabs.get(self.active).filter(|t| matches!(t, CenterTab::Term(_))).and_then(|_| self.context_of(self.active, cx));
        if self.usage.read(cx).context() != context.as_ref() {
            let usage = self.usage.clone();
            cx.defer(move |cx| usage.update(cx, |u, cx| u.set_context(context, cx)));
        }
        // The panes are a panel of their own (template `panes`), so they move as the others do.
        let panes = match (guest, center) {
            (Some(guest), _) => guest.into_any_element(),
            (None, center) => {
                template::render(PANES, template::Scope::new(PANES).slot_opt("center", center), &mut |_, _, d| d.into_any_element(), cx)
            },
        };
        let scope = scope.slot("left_strip", left_strip).slot("panes", panes);
        // A tab says the name of the panels in the right panel and the editor:
        // their headers, drawn after this, only hold their buttons.
        let mut tabbed: std::collections::BTreeSet<String> = arrangement
            .iter()
            .filter_map(|a| a.docks.get(self.tabs_dock.as_ref()?)?.as_ref())
            .flat_map(|t| t.parts())
            .map(str::to_owned)
            .collect();
        tabbed.extend(self.tabs.iter().filter_map(|t| match t {
            CenterTab::Panel { part, .. } => Some((*part).to_owned()),
            _ => None,
        }));
        if cx.try_global::<crate::dock::TabbedParts>().is_none_or(|p| p.0 != tabbed) {
            cx.set_global(crate::dock::TabbedParts(tabbed));
            // The panels are drawn from a cache until told.
            cx.defer(|cx| cx.refresh_windows());
        }
        // The panels draw their headers after this: a pinned part's header doesn't drag.
        let pinned = cx.try_global::<template::Templates>().map(|t| t.pinned(&scope)).unwrap_or_default();
        if cx.try_global::<crate::dock::PinnedParts>().is_none_or(|p| p.0 != pinned) {
            cx.set_global(crate::dock::PinnedParts(pinned));
        }
        let grounded = cx.try_global::<template::Templates>().map(|t| t.grounded(&scope)).unwrap_or_default();
        let windowless = cx.try_global::<template::Templates>().map(|t| t.windowless(&scope)).unwrap_or_default();
        let floats = crate::dock::Floats { grounded, windowless, ..floats };
        if cx.try_global::<crate::dock::Floats>().is_none_or(|f| *f != floats) {
            cx.set_global(floats);
        }
        self.sync_part_windows(arrangement.as_deref(), cx);
        let body = template::render("workspace", scope, &mut |_, _, d| d.into_any_element(), cx);

        // Where the floating parts sit, for the header menu's Float.
        let ws = cx.entity().downgrade();
        let area = canvas(
            move |bounds, _, cx| {
                let _ = ws.update(cx, |this, _| this.float_area = Some(bounds));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let el = crate::dock::floats(div(), arrangement, on_change);
        self.tab_actions(el, cx)
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .on_action(cx.listener(Self::float_part))
            .on_action(cx.listener(Self::on_open_browser))
            .on_action(cx.listener(|this, a: &crate::link_text::OpenPath, w, cx| this.open_path(&a.path, a.line, a.col, w, cx)))
            .on_action(cx.listener(|this, a: &crate::chat_view::QuoteInChat, w, cx| this.quote_in_chat(&a.0, w, cx)))
            .on_action(cx.listener(|this, a: &crate::chat_view::RunInTerminal, w, cx| {
                this.add_term_tab(TabKind::Shell, w, cx);
                if let Some(t) = this.tabs.get(this.active).and_then(|t| t.term()) {
                    t.view.update(cx, |v, cx| v.run_line(&a.0, cx));
                }
            }))
            .on_action(cx.listener(Self::new_panel))
            .on_action(cx.listener(Self::toggle_edit_layout))
            .on_action(cx.listener(Self::dock_part))
            .on_action(cx.listener(Self::pop_out))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::dropped_outside))
            .on_action(cx.listener(Self::toggle_explorer))
            // The explorer's and changes' commands from a button outside them; in the explorer, its own handlers come first.
            .on_action(cx.listener(|this, a: &NewFile, w, cx| this.tree.update(cx, |t, cx| t.on_new_file(a, w, cx))))
            .on_action(cx.listener(|this, a: &NewFolder, w, cx| this.tree.update(cx, |t, cx| t.on_new_folder(a, w, cx))))
            .on_action(cx.listener(|this, a: &Refresh, w, cx| this.tree.update(cx, |t, cx| t.on_refresh(a, w, cx))))
            .on_action(cx.listener(|this, a: &CollapseAll, w, cx| this.tree.update(cx, |t, cx| t.on_collapse_all(a, w, cx))))
            .on_action(cx.listener(|this, _: &RefreshChanges, _, cx| this.shown_changes(cx).update(cx, |c, cx| c.refresh(true, cx))))
            .on_action(cx.listener(Self::toggle_changes))
            .on_action(cx.listener(|this, _: &OpenGitLog, window, cx| this.open_git_log(window, cx)))
            .on_action(cx.listener(Self::toggle_scratches))
            .on_action(cx.listener(|this, _: &CommandPalette, w, cx| this.open_palette(palette::Mode::Commands, w, cx)))
            .on_action(cx.listener(|this, _: &GoToFile, w, cx| this.open_palette(palette::Mode::Files, w, cx)))
            .on_action(cx.listener(|this, _: &SearchInFiles, w, cx| this.open_palette(palette::Mode::Search, w, cx)))
            .on_action(cx.listener(Self::toggle_shells))
            .on_action(cx.listener(Self::toggle_services))
            .on_action(cx.listener(Self::toggle_history))
            .on_action(cx.listener(Self::toggle_system))
            .on_action(cx.listener(Self::show_resources))
            .on_action(cx.listener(Self::toggle_usage))
            .on_action(cx.listener(Self::toggle_right_panel))
            .on_action(cx.listener(|this, _: &ToggleDetails, window, cx| this.toggle_details(window, cx)))
            .on_action(cx.listener(|this, a: &RunScript, window, cx| {
                let found = this.scripts(cx).into_iter().find(|s| s.name == *a.0);
                if let Some(script) = found {
                    this.run_script(script, window, cx);
                }
            }))
            .on_action(cx.listener(Self::toggle_workspace_status))
            .on_action(cx.listener(Self::toggle_agents))
            .on_action(cx.listener(Self::reset_layout))
            .child(area)
            .child(body)
            .into_any_element()
    }
}

impl Workspace {
    /// The actions on tabs and panes, the same in the floating workspace.
    fn tab_actions<E: InteractiveElement>(&self, el: E, cx: &mut Context<Self>) -> E {
        el.on_action(cx.listener(|this, _: &NewDefaultTab, w, cx| this.add_tab(TabKind::default_tab(cx), w, cx)))
            .on_action(cx.listener(|this, _: &NewClaudeTab, w, cx| this.add_tab(TabKind::claude(), w, cx)))
            .on_action(cx.listener(|this, _: &NewClaudeChat, w, cx| this.new_chat(w, cx)))
            .on_action(cx.listener(|this, a: &NewAgentChat, w, cx| this.new_agent_chat(AgentId::new(&a.0), w, cx)))
            .on_action(cx.listener(|this, _: &SwitchAgentView, w, cx| this.switch_agent_view(this.active, w, cx)))
            .on_action(cx.listener(|this, a: &NewAgentTab, w, cx| {
                this.new_agent_tab(AgentId::new(&a.0), w, cx);
            }))
            .on_action(cx.listener(|this, _: &NewShellTab, w, cx| this.add_tab(TabKind::Shell, w, cx)))
            .on_action(cx.listener(|this, _: &NewScratch, w, cx| this.new_scratch("txt", w, cx)))
            .on_action(cx.listener(|_, _: &OpenScratchesFolder, _, cx| {
                let dir = scratch::dir();
                let _ = std::fs::create_dir_all(&dir);
                cx.open_with_system(&dir);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, w, cx| {
                // An empty pane closes itself.
                if this.pane_tabs(this.focused).is_empty() {
                    this.close_pane(this.focused, w, cx);
                } else {
                    this.request_close_tab(this.active, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SplitRight, w, cx| this.split(this.active, Edge::Right, w, cx)))
            .on_action(cx.listener(|this, _: &SplitDown, w, cx| this.split(this.active, Edge::Bottom, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleZoomPane, _, cx| this.toggle_zoom(cx)))
            .on_action(cx.listener(|this, _: &TileTabs, w, cx| this.tile_tabs(w, cx)))
            .on_action(cx.listener(|this, _: &FocusPaneLeft, w, cx| this.focus_toward(Edge::Left, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPaneRight, w, cx| this.focus_toward(Edge::Right, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPaneUp, w, cx| this.focus_toward(Edge::Top, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPaneDown, w, cx| this.focus_toward(Edge::Bottom, w, cx)))
            .on_action(cx.listener(|this, _: &NextTab, w, cx| this.step_tab(true, w, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, w, cx| this.step_tab(false, w, cx)))
            .on_action(cx.listener(|this, _: &ClosePane, w, cx| this.close_pane(this.focused, w, cx)))
            .on_action(cx.listener(|this, _: &OpenSettingsFile, w, cx| this.open_file(settings::settings_path(cx), true, w, cx)))
            .on_action(cx.listener(|this, _: &FocusTerminal, w, cx| this.focus_active(w, cx)))
            // Reached only when focus is outside the file tab (it handles these itself).
            .on_action(cx.listener(|this, a: &viewer::ToggleDiff, w, cx| {
                if let Some(CenterTab::File { view, .. }) = this.tabs.get(this.active) {
                    view.clone().update(cx, |v, cx| v.toggle_diff(a, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &viewer::ToggleWordWrap, _, cx| {
                viewer::toggle_word_wrap();
                match this.tabs.get(this.active) {
                    Some(CenterTab::File { view, .. }) => view.update(cx, |_, cx| cx.notify()),
                    Some(CenterTab::Scratch { view, .. }) => view.update(cx, |_, cx| cx.notify()),
                    _ => {},
                }
            }))
            .on_action(cx.listener(|this, a: &viewer::TogglePreview, w, cx| {
                if let Some(CenterTab::File { view, .. }) = this.tabs.get(this.active) {
                    view.clone().update(cx, |v, cx| v.toggle_preview(a, w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &Tab1, w, cx| this.activate_nth(0, w, cx)))
            .on_action(cx.listener(|this, _: &Tab2, w, cx| this.activate_nth(1, w, cx)))
            .on_action(cx.listener(|this, _: &Tab3, w, cx| this.activate_nth(2, w, cx)))
            .on_action(cx.listener(|this, _: &Tab4, w, cx| this.activate_nth(3, w, cx)))
            .on_action(cx.listener(|this, _: &Tab5, w, cx| this.activate_nth(4, w, cx)))
            .on_action(cx.listener(|this, _: &Tab6, w, cx| this.activate_nth(5, w, cx)))
            .on_action(cx.listener(|this, _: &Tab7, w, cx| this.activate_nth(6, w, cx)))
            .on_action(cx.listener(|this, _: &Tab8, w, cx| this.activate_nth(7, w, cx)))
            .on_action(cx.listener(|this, _: &Tab9, w, cx| this.activate_nth(usize::MAX, w, cx)))
    }

    /// The floating workspace: its tabs and panes alone, no side panels.
    fn render_floating(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        self.sync_panes();
        let center = match self.zoomed.filter(|z| self.layout.contains(*z)) {
            Some(z) => self.render_pane(z, cx),
            None => self.render_layout(&self.layout.clone(), "0", cx),
        };
        let panes = template::render(PANES, template::Scope::new(PANES).slot("center", center), &mut |_, _, d| d.into_any_element(), cx);
        let el = div()
            .id("floating-workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .on_action(cx.listener(Self::on_open_browser));
        self.tab_actions(el, cx).child(panes)
    }
}

/// Whether a workspace has a project (a folder of its own): its files, git,
/// language servers, side panels. The floating workspace has none.
fn project_features(floating: bool) -> bool {
    !floating
}

pub fn services(terminal: TerminalConfig) -> Services {
    let (tx, rx) = flume::unbounded();
    let hooks: tern_mux::client::HookSink = Arc::new(move |token, body| {
        if let Some(ev) = HookEvent::parse(token, &body) {
            let _ = tx.send(ev);
        }
    });
    let (ui_tx, ui_rx) = flume::unbounded();
    let ui: tern_mux::client::UiSink = Arc::new(move |r| {
        let _ = ui_tx.send(r);
    });
    let mux = Arc::new(Connector::new(tern_mux::paths::mux_dir(), true, hooks, ui));
    Services { mux, hook_events: rx, ui_requests: ui_rx, terminal }
}

/// A tab's label as the tab strip shows it: at most 28 characters.
fn short_label(label: String) -> String {
    if label.chars().count() > 28 { label.chars().take(27).collect::<String>() + "…" } else { label }
}

#[cfg(test)]
mod tests {
    use super::{ActivityStatus, TabKind, claude_bg_job, idle_past, project_features, switch_blocker};

    #[test]
    fn floating_has_no_project_features() {
        assert!(!project_features(true));
        assert!(project_features(false));
    }

    #[test]
    fn a_new_tab_opens_the_default_or_else_claude() {
        let registry = tern_agent::Registry::builtin();
        let agent = |id| match TabKind::default_of(id, &registry) {
            TabKind::Agent(a) => a.to_string(),
            TabKind::Shell => "shell".to_owned(),
        };
        assert_eq!(agent(None), tern_agent::CLAUDE);
        assert_eq!(agent(Some("codex")), "codex");
        assert_eq!(agent(Some("shell")), "shell");
        assert_eq!(agent(Some("removed-agent")), tern_agent::CLAUDE);
    }

    #[test]
    fn an_agent_tab_goes_on_as_a_shell_when_its_agent_ends() {
        use super::goes_on_as_shell;
        // An integrated agent (Claude): only when it ended on purpose.
        assert!(goes_on_as_shell(true, true, Some(0)));
        assert!(!goes_on_as_shell(true, true, Some(1)));
        // Any other agent, however it ended: a missing command (127), a crash.
        assert!(goes_on_as_shell(false, true, Some(127)));
        assert!(goes_on_as_shell(false, true, None));
        // Found ended after a restart: left as it is.
        assert!(!goes_on_as_shell(false, false, Some(127)));
    }

    #[test]
    fn an_agent_tab_is_named_for_its_own_agent_before_it_is_detected() {
        use super::{TabKind, tab_agent};
        use tern_agent::AgentId;
        let codex = TabKind::Agent(AgentId::new("codex"));
        assert_eq!(tab_agent(None, &codex).as_str(), "codex");
        // What runs in it wins: a shell that started Codex.
        assert_eq!(tab_agent(Some(AgentId::new("codex")), &TabKind::Shell).as_str(), "codex");
        assert_eq!(tab_agent(Some(AgentId::new("claude")), &codex).as_str(), "claude");
        assert_eq!(tab_agent(None, &TabKind::Shell).as_str(), "claude");
    }

    #[test]
    fn only_an_agent_with_a_chat_driver_switches_to_a_chat() {
        use super::{TabKind, chats};
        assert!(chats(&TabKind::claude()));
        assert!(chats(&TabKind::Agent(tern_agent::AgentId::new("codex"))));
        assert!(chats(&TabKind::Agent(tern_agent::AgentId::new("opencode"))));
        assert!(!chats(&TabKind::Agent(tern_agent::AgentId::new("gemini"))));
        assert!(!chats(&TabKind::Shell));
    }

    #[test]
    fn projects_shown_together_look_apart() {
        use super::{HUES, free_hue};
        assert_eq!(free_hue(3, &[]), 3);
        assert_eq!(free_hue(3, &[9]), 3);
        // Amber is taken: neither it nor the yellow beside it.
        assert!(free_hue(3, &[3]).abs_diff(3) >= 2);
        assert!(free_hue(4, &[3]).abs_diff(3) >= 2);
        // All alike by name: every hue is used before one comes twice.
        let mut taken = vec![];
        for _ in 0..HUES {
            taken.push(free_hue(3, &taken));
        }
        taken.sort_unstable();
        assert_eq!(taken, (0..HUES).collect::<Vec<_>>());
        assert!(free_hue(3, &taken) < HUES);
    }

    #[test]
    fn threads_settle_after_their_days_idle() {
        let day = 24 * 60 * 60;
        assert!(!idle_past(0, 7 * day - 1, 7));
        assert!(idle_past(0, 7 * day, 7));
        assert!(!idle_past(0, 900 * day, 0), "0 never settles");
        assert!(!idle_past(5 * day, day, 1), "a clock set back");
    }

    #[test]
    fn new_agent_chat_lists_agents_with_chat() {
        let ids: Vec<String> = crate::model_picker::chat_agents().iter().map(ToString::to_string).collect();
        assert_eq!(ids, ["claude", "codex", "opencode"]);
    }

    #[test]
    fn the_old_switch_action_name_still_names_it() {
        use gpui_kit::Action as _;
        assert!(super::SwitchAgentView::deprecated_aliases().contains(&"workspace::SwitchClaudeView"));
    }

    #[test]
    fn a_claude_tab_switches_only_while_it_waits() {
        use ActivityStatus as S;
        // A terminal with a conversation, waiting or done: to a chat.
        assert_eq!(switch_blocker(S::None, Some("s"), false, true), None);
        assert_eq!(switch_blocker(S::Done, Some("s"), false, true), None);
        // Mid-turn, or asking for a permission: that turn would be cut.
        assert!(switch_blocker(S::Working, Some("s"), false, true).is_some());
        assert!(switch_blocker(S::Blocked, Some("s"), false, false).is_some());
        // No conversation yet: nothing a chat could resume.
        assert!(switch_blocker(S::None, None, false, true).is_some());
        // Moved to the background: only `claude attach` (a terminal) reaches it.
        assert!(switch_blocker(S::None, Some("s"), true, true).is_some());
        // A chat goes to a terminal, even one that never started.
        assert_eq!(switch_blocker(S::None, None, false, false), None);
        assert_eq!(switch_blocker(S::Done, Some("s"), true, false), None);
    }

    #[test]
    fn finds_the_background_job_of_a_live_session() {
        let dir = std::env::temp_dir().join(format!("tern-claude-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let me = std::process::id();
        let write = |name: &str, body: String| std::fs::write(dir.join(name), body).unwrap();
        write("1.json", format!(r#"{{"pid":{me},"sessionId":"aaa","kind":"interactive"}}"#));
        write("2.json", format!(r#"{{"pid":{me},"sessionId":"bbb","kind":"bg","jobId":"bbb1"}}"#));
        // No such process: left behind.
        write("3.json", r#"{"pid":999999,"sessionId":"ccc","kind":"bg","jobId":"ccc1"}"#.to_owned());
        write("4.key", "bbb".to_owned());

        assert_eq!(claude_bg_job(&dir, "bbb").as_deref(), Some("bbb1"));
        assert_eq!(claude_bg_job(&dir, "aaa"), None);
        assert_eq!(claude_bg_job(&dir, "ccc"), None);
        assert_eq!(claude_bg_job(&dir, "zzz"), None);
        assert_eq!(claude_bg_job(&dir.join("missing"), "bbb"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
