//! A window: its active workspace, whose agents panel lists the window's
//! workspaces (one per folder) with the terminals running an agent, like T3
//! Code's projects and threads; or a welcome page when it has none (like VS
//! Code with no folder open). Workspaces move between windows: drag a folder
//! out of the agents panel onto another Tern window to join it, or anywhere
//! else to give it a window of its own; the folder's menu does the same.

use std::collections::{HashMap, HashSet};

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{ActiveTheme, Sizable as _, WindowExt as _};
use gpui_kit::*;

use crate::chat_view::{ChatView, DraftAsk};
use crate::floating;
use crate::new_chat::{self, Begin, Launch, NewChat, Place, SessionRow};
use crate::new_tab::NewTabButton;
use crate::platform::bind;
use crate::template::{self, Framed, on_event};
use crate::theme_picker::{self, OpenSettingsFile, SelectTheme};
use crate::thread_order::{self, ACTIVE, Drawn, Key, PINNED, Row, SETTLED, SNOOZED};
use crate::workspace::{DraggedTab, Panels, ToggleAgents, Workspace, WorkspaceEvent, confirm_close};
use crate::{AppServices, OpenFolder, window_state};
use tern_term::status::ActivityStatus;

actions!(window, [CloseWorkspace, NextWorkspace, PrevWorkspace, NewWindow, NewThread, NewThreadHere, GoBack, GoForward]);

/// The new chat dialog, on agent `.0`.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = window, no_json)]
pub struct NewThreadWith(pub SharedString);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        bind("cmd-shift-w", CloseWorkspace, None),
        bind("cmd-alt-right", NextWorkspace, None),
        bind("cmd-alt-left", PrevWorkspace, None),
        bind("cmd-shift-n", NewWindow, None),
        bind("cmd-alt-n", NewThreadHere, None),
        bind("cmd-n", NewThread, None),
        bind("cmd-[", GoBack, None),
        bind("cmd-]", GoForward, None),
    ]);
}

/// Every Tern window, in opening order.
#[derive(Default)]
struct Registry(Vec<(AnyWindowHandle, WeakEntity<MainWindow>)>);

impl Global for Registry {}

/// Live windows, dropping entries for closed ones.
/// Every workspace with its window: the frontmost window first, and in
/// each window its shown workspace first.
pub fn workspaces(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
    let mut wins = windows(cx);
    if let Some(stack) = cx.window_stack() {
        wins.sort_by_key(|(h, _)| stack.iter().position(|s| s == h).unwrap_or(usize::MAX));
    }
    let mut out = Vec::new();
    for (h, m) in wins {
        let m = m.read(cx);
        let mut ws: Vec<_> = m.slots.iter().map(|s| s.ws.clone()).collect();
        if m.active < ws.len() {
            let active = ws.remove(m.active);
            ws.insert(0, active);
        }
        out.extend(ws.into_iter().map(|w| (h, w)));
    }
    out.extend(floating::entry(cx));
    out
}

/// The workspace each window shows, frontmost window first.
pub fn shown_workspaces(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
    let mut wins = windows(cx);
    if let Some(stack) = cx.window_stack() {
        wins.sort_by_key(|(h, _)| stack.iter().position(|s| s == h).unwrap_or(usize::MAX));
    }
    wins.into_iter().filter_map(|(h, m)| Some((h, m.read(cx).active_ws()?.clone()))).collect()
}

/// Every workspace with its window, in a steady order: windows as they
/// opened, and in each its tabs' order.
pub fn all_workspaces(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
    let mut out = Vec::new();
    for (h, m) in windows(cx) {
        out.extend(m.read(cx).slots.iter().map(|s| (h, s.ws.clone())));
    }
    out.extend(floating::entry(cx));
    out
}

/// Bring `ws` forward in its window `handle`, and Tern with it.
pub fn reveal(handle: AnyWindowHandle, ws: &Entity<Workspace>, cx: &mut App) {
    let id = ws.entity_id();
    let main = windows(cx).into_iter().find(|(h, _)| *h == handle).map(|(_, m)| m);
    let _ = handle.update(cx, |_, window, cx| {
        if let Some(main) = main {
            main.update(cx, |m, cx| {
                if let Some(ix) = m.position(id) {
                    m.activate(ix, window, cx);
                } else if ws.read(cx).is_floating() {
                    floating::show(window, cx);
                    cx.notify();
                }
            });
        }
        window.activate_window();
    });
    cx.activate(true);
}

/// Whether the title bar is merged into the window's top (macOS,
/// `title_bar.merged`): no bar of its own, its buttons in the window menu.
pub fn title_merged(cx: &App) -> bool {
    cfg!(target_os = "macos") && crate::style::el("title_bar", cx).num("merged") != 0.
}

/// The threads view's sections, in order (T3 Code's).
const SECTIONS: [&str; 4] = ["Pinned", "Active", "Snoozed", "Settled"];
/// The tabs Back goes through.
const MAX_VISITED: usize = 100;

/// An item of the agents panel's workspace picker: a workspace's folder,
/// or a worktree card under it (`parent`).
#[derive(Clone)]
struct PickRow {
    path: PathBuf,
    name: String,
    /// A worktree open on its own: its tag beside its repository's name.
    tag: Option<String>,
    parent: Option<PathBuf>,
    /// The workspace showing it, when one does.
    slot: Option<usize>,
    /// Its agents' states (a folder's: its worktree cards' too).
    states: Vec<ActivityStatus>,
}

/// Whether the agents panel draws an item, given whether the user hid it,
/// and then whether it tags it as hidden: the active workspace, and one
/// with an agent waiting for the user, show anyway.
fn shows(hidden: bool, active: bool, blocked: bool) -> Option<bool> {
    match (hidden, active || blocked) {
        (false, _) => Some(false),
        (true, true) => Some(true),
        (true, false) => None,
    }
}

/// Whether `handle` is a Tern window (not a part's or a dialog's).
pub fn is_main(handle: AnyWindowHandle, cx: &mut App) -> bool {
    windows(cx).iter().any(|(h, _)| *h == handle)
}

/// Draw every window's agents panel again (the floating workspace's agents
/// changed: they show in each).
pub fn refresh_agents(cx: &mut App) {
    for (_, main) in windows(cx) {
        let agents = main.read(cx).agents.clone();
        agents.update(cx, |_, cx| cx.notify());
    }
}

/// Goes on with a saved session (Session History) in the first window, in
/// the workspace of its folder `root`: for the floating workspace, which has
/// no window of its own.
pub fn open_session(root: PathBuf, agent: String, id: String, chat: bool, cx: &mut App) {
    let Some((handle, main)) = windows(cx).into_iter().next() else { return };
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        main.update(cx, |m, cx| m.open_session(root, &agent, &id, chat, window, cx));
    });
}

/// Opens `url` in a browser tab of workspace `ws` (any window's active one
/// when `None` or not open), brought to the front. Whether some window took
/// it.
pub fn open_browser(url: &str, ws: Option<EntityId>, cx: &mut App) -> bool {
    let all = windows(cx);
    let found = ws
        .and_then(|id| all.iter().find_map(|(h, m)| Some((*h, m.clone(), m.read(cx).position(id)?))))
        .or_else(|| all.iter().find_map(|(h, m)| (!m.read(cx).slots.is_empty()).then(|| (*h, m.clone(), m.read(cx).active))));
    let Some((handle, main, ix)) = found else { return false };
    let url = url.to_owned();
    handle
        .update(cx, |_, window, cx| {
            main.update(cx, |m, cx| {
                if m.active != ix {
                    m.activate(ix, window, cx);
                }
                if let Some(ws) = m.active_ws().cloned() {
                    ws.update(cx, |w, cx| w.open_browser(url, window, cx));
                }
            });
            window.activate_window();
        })
        .is_ok()
}

pub(crate) fn windows(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<MainWindow>)> {
    let open = cx.windows();
    let reg = cx.default_global::<Registry>();
    reg.0.retain(|(h, w)| w.upgrade().is_some() && open.contains(h));
    reg.0.iter().filter_map(|(h, w)| Some((*h, w.upgrade()?))).collect()
}

/// Session bookkeeping: whether to save it, and whether the app is quitting
/// (windows closing then must not shrink the saved session).
#[derive(Default)]
pub struct Session {
    pub persist: bool,
    pub quitting: bool,
}

impl Global for Session {}

/// Save every window and its workspaces, to reopen at the next launch.
pub fn save_session(cx: &mut App) {
    let s = cx.default_global::<Session>();
    if !s.persist || s.quitting {
        return;
    }
    let saved: Vec<window_state::SavedWindow> = windows(cx)
        .into_iter()
        .map(|(_, main)| {
            let m = main.read(cx);
            window_state::SavedWindow {
                placement: m.placement.clone(),
                workspaces: m.slots.iter().map(|s| s.ws.read(cx).saved(cx)).collect(),
                active: m.active,
                hidden: m.saved_hidden(cx),
            }
        })
        .collect();
    let panels = cx.try_global::<Panels>().map(|p| p.saved.clone()).unwrap_or_default();
    let floating = floating::saved(cx);
    window_state::save_session(&window_state::SavedSession { windows: saved, panels, floating });
}

/// Reopen the last session's windows. False when there was none.
pub fn restore_session(cx: &mut App) -> bool {
    let session = window_state::load_session();
    let known = known_mux_ids(&session);
    let window_state::SavedSession { windows: saved, panels, floating: saved_floating } = session;
    cx.set_global(Panels::new(panels));
    // Made in the first window that opens.
    floating::restore(saved_floating, cx);
    for w in &saved {
        let at = w.placement.as_ref().and_then(|(uuid, bounds)| window_state::resolve(uuid, *bounds, cx));
        open_window(Content::Workspaces(w.workspaces.clone(), w.active, w.hidden.clone()), at, cx);
    }
    adopt_orphans(known, cx);
    !saved.is_empty()
}

/// Starting at a folder: the last session's windows stay closed, but its
/// side panels and its floating workspace come back. The sessions it shows.
pub fn restore_floating(cx: &mut App) -> HashSet<u64> {
    let window_state::SavedSession { panels, floating, .. } = window_state::load_session();
    cx.set_global(Panels::new(panels));
    let known = known_mux_ids(&window_state::SavedSession { floating: floating.clone(), ..Default::default() });
    floating::restore(floating, cx);
    known
}

/// The floating workspace's name: its folder, as `~` for home.
fn home_name(ws: &Entity<Workspace>, cx: &App) -> String {
    crate::dirs::tilde(ws.read(cx).root()).trim_end_matches('/').to_owned()
}

/// Give the keys of window `handle` back to what it shows (the floating
/// workspace left it).
pub fn refocus(handle: AnyWindowHandle, cx: &mut App) {
    let Some((_, main)) = windows(cx).into_iter().find(|(h, _)| *h == handle) else { return };
    let _ = handle.update(cx, |_, window, cx| main.update(cx, |m, cx| m.focus_active(window, cx)));
}

/// The background sessions and chats the saved tabs show, the floating
/// workspace's too.
pub fn known_mux_ids(session: &window_state::SavedSession) -> HashSet<u64> {
    session
        .windows
        .iter()
        .flat_map(|w| &w.workspaces)
        .chain(&session.floating)
        .flat_map(|ws| &ws.tabs)
        .filter_map(|t| match t {
            window_state::SavedTab::Agent { mux, .. }
            | window_state::SavedTab::Shell { mux, .. }
            | window_state::SavedTab::Chat { mux, .. } => *mux,
            _ => None,
        })
        .collect()
}

/// Background sessions and chats no saved tab knows (the session wasn't
/// saved before a crash): running ones open as tabs in the first window, so
/// nothing runs unseen; ended ones go. Services stay as they are: the
/// Services panel shows them.
pub fn adopt_orphans(known: std::collections::HashSet<u64>, cx: &mut App) {
    let mux = cx.global::<AppServices>().0.mux.clone();
    // Asking the daemon can take a while: off the UI thread.
    let task = cx.background_spawn(async move {
        let client = mux.existing()?;
        let list = client.list().ok()?;
        let mut live = vec![];
        for s in list.into_iter().filter(|s| !known.contains(&s.id) && s.service.is_none()) {
            if s.exited {
                client.close(s.id);
            } else {
                live.push(s);
            }
        }
        let mut chats = vec![];
        for c in client.list_chats().unwrap_or_default().into_iter().filter(|c| !known.contains(&c.id) && !c.attached) {
            if c.exited {
                client.close_chat(c.id);
            } else {
                chats.push(c);
            }
        }
        Some((live, chats))
    });
    cx.spawn(async move |cx| {
        if let Some((live, chats)) = task.await {
            if !live.is_empty() {
                cx.update(|cx| adopt(live, cx));
            }
            if !chats.is_empty() {
                cx.update(|cx| adopt_chats(chats, cx));
            }
        }
    })
    .detach();
}

/// Chats running without a tab: each opens in the first window, attached
/// to, in the workspace of its folder if one is open.
fn adopt_chats(chats: Vec<tern_mux::proto::ChatInfo>, cx: &mut App) {
    log::info!("adopting {} background chats", chats.len());
    if windows(cx).is_empty() {
        open_folder(chats[0].cwd.clone(), cx);
    }
    let Some((handle, main)) = windows(cx).into_iter().next() else { return };
    let _ = handle.update(cx, |_, window, cx| {
        main.update(cx, |m, cx| {
            for c in &chats {
                let ws = m.slots.iter().find(|s| s.ws.read(cx).root() == c.cwd).or(m.slots.get(m.active)).map(|s| s.ws.clone());
                if let Some(ws) = ws {
                    ws.update(cx, |w, cx| w.adopt_chat(c, window, cx));
                }
            }
        })
    });
}

fn adopt(live: Vec<tern_mux::proto::SessionInfo>, cx: &mut App) {
    log::info!("adopting {} background sessions", live.len());
    if windows(cx).is_empty() {
        // No window to put them in: open one at the first one's folder.
        let root = live[0].cwd.clone().unwrap_or_else(|| std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default());
        open_folder(root, cx);
    }
    adopt_into_first(live, cx);
}

fn adopt_into_first(live: Vec<tern_mux::proto::SessionInfo>, cx: &mut App) {
    let Some((handle, main)) = windows(cx).into_iter().next() else { return };
    let _ = handle.update(cx, |_, window, cx| {
        main.update(cx, |m, cx| {
            if let Some(ws) = m.active_ws().cloned() {
                ws.update(cx, |w, cx| {
                    for s in &live {
                        w.adopt_session(s, window, cx);
                    }
                });
            }
        })
    });
}

/// Where Open (from the menu bar) puts session `id`.
#[derive(Debug, PartialEq, Eq)]
pub enum RevealTarget {
    /// A tab shows it already.
    Focus { window: usize, ws: usize, tab: usize },
    /// A new tab in the active window's active workspace.
    AdoptIntoActive,
    /// No window: one opens, with it.
    NewWindow,
    /// It ended meanwhile.
    Nothing,
}

/// `tabs[w][ws]` = the mux ids of window `w`'s workspace `ws`'s tabs
/// (`None` for non-terminal tabs); `known`: the daemon has the session.
pub fn reveal_target(tabs: &[Vec<Vec<Option<u64>>>], id: u64, known: bool) -> RevealTarget {
    if !known {
        return RevealTarget::Nothing;
    }
    for (window, wss) in tabs.iter().enumerate() {
        for (ws, ids) in wss.iter().enumerate() {
            if let Some(tab) = ids.iter().position(|t| *t == Some(id)) {
                return RevealTarget::Focus { window, ws, tab };
            }
        }
    }
    if tabs.is_empty() { RevealTarget::NewWindow } else { RevealTarget::AdoptIntoActive }
}

/// Show background session `id` (asked from the menu bar): focus the tab
/// showing it, else adopt it into the active workspace, else into a new
/// window at its folder. Nothing if it has ended.
pub fn reveal_session(id: u64, cx: &mut App) {
    let client = cx.global::<AppServices>().0.mux.existing();
    let info = client.as_ref().and_then(|c| c.list().ok()).and_then(|l| l.into_iter().find(|s| s.id == id));
    // Not a session: a chat, maybe.
    let chat = match (&info, &client) {
        (None, Some(c)) => c.list_chats().ok().and_then(|l| l.into_iter().find(|c| c.id == id && !c.exited)),
        _ => None,
    };
    if let Some(ws) = floating::workspace(cx)
        && let Some(tab) = ws.read(cx).mux_ids(cx).iter().position(|m| *m == Some(id))
    {
        let target = cx.active_window().filter(|h| is_main(*h, cx)).or_else(|| windows(cx).first().map(|(h, _)| *h));
        if let Some(handle) = target {
            let _ = handle.update(cx, |_, window, cx| {
                floating::show(window, cx);
                ws.update(cx, |w, cx| w.show_tab_at(tab, window, cx));
                window.activate_window();
            });
            cx.activate(true);
        }
        return;
    }
    let wins = windows(cx);
    let tabs: Vec<Vec<Vec<Option<u64>>>> =
        wins.iter().map(|(_, m)| m.read(cx).slots.iter().map(|s| s.ws.read(cx).mux_ids(cx)).collect()).collect();
    let target = reveal_target(&tabs, id, info.is_some() || chat.is_some());
    log::info!("show session {id}: {target:?}");
    match target {
        RevealTarget::Nothing => log::info!("session {id} is gone; nothing to show"),
        RevealTarget::Focus { window: w, ws, tab } => {
            let (handle, main) = wins[w].clone();
            let _ = handle.update(cx, |_, window, cx| {
                main.update(cx, |m, cx| {
                    m.activate(ws, window, cx);
                    if let Some(ws) = m.active_ws().cloned() {
                        ws.update(cx, |w, cx| w.show_tab_at(tab, window, cx));
                    }
                });
                window.activate_window();
            });
        },
        RevealTarget::AdoptIntoActive | RevealTarget::NewWindow => {
            if let Some(chat) = chat {
                adopt_chats(vec![chat], cx);
                cx.activate(true);
                return;
            }
            let Some(info) = info else { return };
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            // The active window, else the first (as `open_folder` picks).
            let target = cx.active_window().and_then(|a| wins.iter().find(|(h, _)| *h == a).cloned()).or_else(|| wins.first().cloned());
            let Some((handle, main)) = target else {
                // No window: one at its folder, holding just it.
                open_window(Content::Workspaces(vec![adoption_workspace(&info, &home)], 0, vec![]), None, cx);
                cx.activate(true);
                return;
            };
            let _ = handle.update(cx, |_, window, cx| {
                main.update(cx, |m, cx| match m.active_ws().cloned() {
                    Some(ws) => ws.update(cx, |w, cx| w.adopt_session(&info, window, cx)),
                    // A welcome page: a workspace at its folder, holding just it.
                    None => {
                        let services = cx.global::<AppServices>().0.clone();
                        let ws = cx.new(|cx| Workspace::new(adoption_workspace(&info, &home), services, window, cx));
                        m.insert(ws, None, window, cx);
                    },
                });
                window.activate_window();
            });
        },
    }
    cx.activate(true);
}

/// A workspace at session `s`'s folder (`home` without one) whose only tab
/// shows it: no default Claude tab beside it.
pub fn adoption_workspace(s: &tern_mux::proto::SessionInfo, home: &Path) -> window_state::SavedWorkspace {
    let tab = if s.agent_id().is_some_and(|a| a.is(tern_agent::CLAUDE)) {
        window_state::SavedTab::Agent {
            agent: tern_agent::AgentId::new(tern_agent::CLAUDE),
            name: None,
            session: s.agent_session_id().map(str::to_owned),
            mux: Some(s.id),
            account: None,
            guard: None,
            handoff: None,
            works_in: None,
        }
    } else {
        window_state::SavedTab::Shell { name: s.title.clone(), mux: Some(s.id) }
    };
    window_state::SavedWorkspace {
        tabs: vec![tab],
        ..window_state::SavedWorkspace::fresh(s.cwd.clone().unwrap_or_else(|| home.to_owned()))
    }
}

/// What a new window starts with.
pub enum Content {
    Welcome,
    /// Workspaces to open, which one is active, and the folders the agents
    /// panel hides.
    Workspaces(Vec<window_state::SavedWorkspace>, usize, Vec<PathBuf>),
    Workspace(Entity<Workspace>),
}

/// Open a window. With `at`, it is placed there; otherwise where the last
/// window was, cascaded when another window is open.
pub fn open_window(content: Content, at: Option<(DisplayId, WindowBounds)>, cx: &mut App) {
    let (display_id, window_bounds) = match at {
        Some((display, bounds)) => (Some(display), bounds),
        None => {
            let (display, mut bounds) = match window_state::load(cx) {
                Some((display, bounds)) => (Some(display), bounds),
                None => (None, WindowBounds::Windowed(Bounds::centered(None, size(px(1440.), px(900.)), cx))),
            };
            if !cx.windows().is_empty()
                && let WindowBounds::Windowed(b) = &mut bounds
            {
                b.origin += point(px(30.), px(30.));
            }
            (display, bounds)
        },
    };
    let opened = gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(window_bounds),
            display_id,
            // The window draws its own title bar (`render_title_bar`).
            titlebar: Some(TitlebarOptions {
                title: Some("Tern".into()),
                traffic_light_position: Some(traffic_lights_at(cx)),
                ..gpui_kit::component::TitleBar::title_bar_options()
            }),
            app_owns_titlebar_drag: true,
            window_background: crate::style::appearance_under_pages(cx),
            // Matches the Linux desktop entry (packaging/linux), for its icon.
            app_id: Some("dev.tern.Tern".into()),
            ..Default::default()
        },
        cx,
        move |window, cx| {
            cx.new(|cx| {
                let mut this = MainWindow::new(window, cx);
                match content {
                    Content::Welcome => {},
                    Content::Workspaces(saved, active, hidden) => {
                        let services = cx.global::<AppServices>().0.clone();
                        for saved in saved {
                            let services = services.clone();
                            let ws = cx.new(|cx| Workspace::new(saved, services, window, cx));
                            this.insert(ws, None, window, cx);
                        }
                        this.activate(active, window, cx);
                        // After the workspaces: opening one shows it.
                        this.hidden = hidden.into_iter().collect();
                    },
                    Content::Workspace(ws) => this.adopt(ws, None, window, cx),
                }
                // The floating workspace heads the agents panel: made with
                // the first window, so the session's agents run from the start.
                if floating::workspace(cx).is_none() {
                    floating::ensure(window, cx);
                } else {
                    // Its window closed while no other was open.
                    floating::house(window, cx);
                }
                this
            })
        },
    );
    match opened {
        Ok((handle, main)) => {
            cx.default_global::<Registry>().0.push((handle, main.downgrade()));
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        },
        Err(e) => log::error!("failed to open window: {e}"),
    }
}

/// `settings.json` in a tab of the active Tern window (else the first).
pub fn open_settings_file(cx: &mut App) {
    let active = cx.active_window();
    let all = windows(cx);
    let Some((handle, _)) = all.iter().find(|(h, _)| Some(*h) == active).or(all.first()) else {
        cx.open_with_system(&crate::settings::settings_path(cx));
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        window.dispatch_action(Box::new(OpenSettingsFile), cx);
    });
}

/// Open `root` in the active window as a new workspace tab (or focus it
/// wherever it is already open); a new window when no window is open.
pub fn open_folder(root: PathBuf, cx: &mut App) {
    let target = cx.active_window().and_then(|a| windows(cx).into_iter().find(|(h, _)| *h == a)).or_else(|| windows(cx).into_iter().next());
    match target {
        Some((handle, main)) => {
            let _ = handle.update(cx, |_, window, cx| main.update(cx, |m, cx| m.open_folder(root, window, cx)));
        },
        None => {
            let root = dunce::canonicalize(&root).unwrap_or(root);
            window_state::push_recent(&root);
            crate::menus::install(cx);
            open_window(Content::Workspaces(vec![window_state::SavedWorkspace::fresh(root)], 0, vec![]), None, cx)
        },
    }
}

/// Where macOS puts the traffic lights: in the middle of the bar they sit
/// over, in line with its title (the agents panel's, else the title bar).
fn traffic_lights_at(cx: &App) -> Point<Pixels> {
    const SIZE: f32 = 14.;
    let title_bar = crate::style::el("title_bar", cx);
    let bar = if title_merged(cx) { crate::style::el("agents.header", cx).px("height") } else { title_bar.px("height") };
    point(title_bar.px("traffic_left"), ((bar - px(SIZE)) / 2.).max(px(4.)))
}

/// The agent tab of session `by` works in worktree `path` below its
/// folder (None: in its folder), as its agent said: its folder, or why not.
pub fn tab_works_in(by: u64, path: Option<PathBuf>, cx: &mut App) -> Result<PathBuf, String> {
    let path = path.map(|p| dunce::canonicalize(&p).unwrap_or(p));
    for (handle, ws) in workspaces(cx) {
        let done = handle.update(cx, |_, window, cx| ws.update(cx, |w, cx| w.tab_works_in(by, path.clone(), window, cx)));
        if let Ok(Some(done)) = done {
            return done;
        }
    }
    Err("no agent tab of yours in Tern".into())
}

/// Show worktree `root` (just made by `tern --worktree`) as a folder,
/// under its repository's, without taking the user from what they look at:
/// in the window of agent tab `by` (who made it), else of its repository,
/// else the active one; a new window when none is open.
pub fn open_worktree(root: PathBuf, by: Option<u64>, cx: &mut App) {
    let root = dunce::canonicalize(&root).unwrap_or(root);
    refresh_worktrees(cx);
    let all = windows(cx);
    if all.iter().any(|(_, m)| m.read(cx).slots.iter().any(|s| s.ws.read(cx).root() == root)) {
        return;
    }
    let main = tern_fs::root_worktree::owner(&root).map(|(main, _)| main);
    let holds =
        |m: &Entity<MainWindow>, cx: &App, f: &dyn Fn(&Workspace, &App) -> bool| m.read(cx).slots.iter().any(|s| f(s.ws.read(cx), cx));
    let target = all
        .iter()
        .find(|(_, m)| by.is_some() && holds(m, cx, &|ws, cx| ws.mux_ids(cx).contains(&by)))
        .or_else(|| all.iter().find(|(_, m)| main.as_deref().is_some_and(|main| holds(m, cx, &|ws, _| ws.root() == main))))
        .or_else(|| {
            all.iter().find(|(_, m)| {
                main.as_deref().is_some_and(|main| holds(m, cx, &|ws, _| ws.worktree().is_none() && main.starts_with(ws.root())))
            })
        })
        .or_else(|| cx.active_window().and_then(|a| all.iter().find(|(h, _)| *h == a)))
        .or_else(|| all.first())
        .cloned();
    match target {
        Some((handle, m)) => {
            let _ = handle.update(cx, |_, window, cx| {
                m.update(cx, |m, cx| {
                    m.add_folder(root.clone(), window, cx);
                    m.offer_setup(root, window, cx);
                })
            });
        },
        None => open_folder(root, cx),
    }
}

/// A worktree's card in the agents panel: its folder, its tag, the
/// workspace it is open as, and its agents (each with its workspace's place).
struct WorktreeCard {
    path: PathBuf,
    tag: String,
    slot: Option<usize>,
    tabs: Vec<(usize, (EntityId, template::Scope, ActivityStatus))>,
}

impl WorktreeCard {
    /// The card of folder `path` in `cards`, added when missing.
    fn of<'a>(cards: &'a mut Vec<WorktreeCard>, path: &Path) -> &'a mut WorktreeCard {
        let ix = match cards.iter().position(|c| c.path == path) {
            Some(ix) => ix,
            None => {
                cards.push(WorktreeCard { path: path.to_owned(), tag: String::new(), slot: None, tabs: vec![] });
                cards.len() - 1
            },
        };
        &mut cards[ix]
    }
}

/// The workspace (its place in `roots`) whose group a worktree of
/// repository `main` shows in: the repository's own, else the deepest open
/// folder holding it that isn't a worktree itself; never workspace `me`.
fn group_for(main: &Path, me: usize, roots: &[PathBuf], is_worktree: &[bool]) -> Option<usize> {
    if let Some(j) = roots.iter().position(|r| r == main).filter(|j| *j != me) {
        return Some(j);
    }
    roots
        .iter()
        .enumerate()
        .filter(|(j, r)| *j != me && !is_worktree[*j] && main.starts_with(r))
        .max_by_key(|(_, r)| r.components().count())
        .map(|(j, _)| j)
}

/// Read again, in every window, which worktrees each repository's folder
/// has (one was made or removed): their cards come and go.
pub fn refresh_worktrees(cx: &mut App) {
    for (_, ws) in workspaces(cx) {
        ws.update(cx, |w, cx| w.refresh_worktrees(cx));
    }
}

/// Close the workspace of folder `root` wherever it shows (its terminals
/// end): whether one did. Not while programs run in it, unless `force`.
pub fn close_folder(root: &Path, force: bool, cx: &mut App) -> Result<bool, String> {
    let root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    for (handle, m) in windows(cx) {
        let Some(ix) = m.read(cx).slots.iter().position(|s| s.ws.read(cx).root() == root) else { continue };
        let jobs = m.read(cx).slots[ix].ws.read(cx).running(cx);
        if !jobs.is_empty() && !force {
            return Err(format!(
                "{} is open in Tern with programs running in it ({}): end them, or --force ends them too",
                root.display(),
                jobs.join("; ")
            ));
        }
        handle.update(cx, |_, window, cx| m.update(cx, |m, cx| m.close(ix, window, cx))).map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

/// The folders open as workspaces in every window, each with what runs in
/// it.
pub fn open_roots(cx: &mut App) -> Vec<(PathBuf, Vec<String>)> {
    let mut out = vec![];
    for (_, m) in windows(cx) {
        for s in &m.read(cx).slots {
            let w = s.ws.read(cx);
            out.push((w.root().to_owned(), w.running(cx)));
        }
    }
    out
}

/// Ask for a folder and open it as a workspace.
pub fn prompt_open_folder(cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Open".into()) });
    cx.spawn(async move |cx| {
        let picked = rx.await.ok().and_then(Result::ok).flatten().and_then(|p| p.into_iter().next());
        if let Some(dir) = picked {
            cx.update(|cx| open_folder(dir, cx));
        }
    })
    .detach();
}

/// Hand a Claude hook event to every workspace; each keeps its own tabs'.
pub fn dispatch_hook(ev: tern_bridge::HookEvent, cx: &mut App) {
    for (handle, main) in windows(cx) {
        let _ = handle.update(cx, |_, window, cx| {
            for ws in main.read(cx).slots.iter().map(|s| s.ws.clone()).collect::<Vec<_>>() {
                ws.update(cx, |w, cx| w.on_hook(ev.clone(), window, cx));
            }
        });
    }
    if let Some((handle, ws)) = floating::entry(cx) {
        let _ = handle.update(cx, |_, window, cx| ws.update(cx, |w, cx| w.on_hook(ev, window, cx)));
    }
}

/// What a box of the agents panel does, on its window even when the panel
/// is in a window of its own (which then gives way to it).
fn on_main<E: ?Sized + 'static>(
    me: &WeakEntity<MainWindow>,
    f: impl Fn(&mut MainWindow, &E, &mut Window, &mut Context<MainWindow>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let me = me.clone();
    move |e, window, cx| {
        let Some(main) = me.upgrade() else { return };
        let handle = main.read(cx).handle;
        if window.window_handle() == handle {
            main.update(cx, |this, cx| f(this, e, window, cx));
        } else {
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                main.update(cx, |this, cx| f(this, e, window, cx));
            });
        }
    }
}

/// The agents panel of a window, drawn by its `MainWindow` wherever a
/// workspace docks it.
pub struct AgentsView {
    main: WeakEntity<MainWindow>,
    /// Drawn again with its window, also when in a window of its own.
    _sub: Option<Subscription>,
}

impl Render for AgentsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.main.upgrade() {
            Some(main) => {
                let (panel, moving) = main.update(cx, |m, cx| (m.render_agents(cx), m.slides.moving(Instant::now())));
                if moving {
                    window.request_animation_frame();
                }
                panel
            },
            None => div().into_any_element(),
        }
    }
}

struct Slot {
    ws: Entity<Workspace>,
    _subs: [Subscription; 2],
}

/// The payload of a workspace tab drag.
#[derive(Clone)]
struct DraggedWorkspace {
    ws: EntityId,
    name: SharedString,
}

impl Render for DraggedWorkspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::style::drag_chip(self.name.clone(), Some("folder-open"), cx)
    }
}

/// A row of the threads list as last drawn, for a drag over it.
#[derive(Clone, Copy)]
struct ThreadRow {
    row: Row,
    /// The thread's tab, and its workspace's place (None: the floating one).
    tab: Option<(Option<usize>, EntityId)>,
}

impl ThreadRow {
    fn key(&self) -> Option<Key> {
        match (self.row, self.tab) {
            (Row::Section(s), _) => Some(Key::Section(s)),
            (_, Some((_, id))) => Some(Key::Thread(id.as_u64())),
            _ => None,
        }
    }
}

/// A thread's card being dragged in the threads view, as in T3 Code: the
/// card follows the pointer, a gap opens where it would go.
struct ThreadDrag {
    slot: Option<usize>,
    id: EntityId,
    /// The section it comes from, and whether some were pinned then.
    from: u8,
    pinned_any: bool,
    /// Where in the card it was pressed, and the card's size.
    grab: Pixels,
    size: Size<Pixels>,
    /// The pointer, and whether it is over the panel: elsewhere a drop is a
    /// pane's.
    at: Point<Pixels>,
    over: bool,
    /// The section and the rank a drop gives it now.
    to: Option<(u8, u64)>,
    /// The card's values.
    card: template::Scope,
}

impl ThreadDrag {
    /// What a drop does beyond moving it, in words.
    fn verb(&self) -> &'static str {
        match (self.from, self.to) {
            (from, Some((to, _))) if from == to => "",
            (_, Some((PINNED, _))) => "Pin",
            (_, Some((SETTLED, _))) => "Settle",
            (PINNED, Some(_)) => "Unpin",
            (SNOOZED, Some(_)) => "Wake",
            (SETTLED, Some(_)) => "Back to Active",
            _ => "",
        }
    }
}

/// What the pointer drags from the agents panel: over its threads list the
/// thread's card, elsewhere a chip with its name.
struct ThreadGhost {
    main: WeakEntity<MainWindow>,
    id: EntityId,
    name: SharedString,
}

impl ThreadGhost {
    /// The drag of tab `id`, pressed at `at` in its row, starts.
    fn start(
        main: &WeakEntity<MainWindow>,
        id: EntityId,
        name: SharedString,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let pointer = window.mouse_position();
        let _ = main.update(cx, |m, cx| m.start_thread_drag(id, at, pointer, cx));
        let main = main.clone();
        cx.new(|_| ThreadGhost { main, id, name })
    }
}

impl Render for ThreadGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card = self.main.upgrade().and_then(|m| m.read(cx).thread_ghost(self.id, cx));
        card.unwrap_or_else(|| crate::style::drag_chip(self.name.clone(), None, cx))
    }
}

pub struct MainWindow {
    /// Closed by the user (not by quitting): its terminals end with it.
    ends_terminals: bool,
    handle: AnyWindowHandle,
    /// The agents panel its workspaces draw.
    agents: Entity<AgentsView>,
    slots: Vec<Slot>,
    active: usize,
    /// The workspaces whose agents the agents panel hides.
    collapsed: HashSet<EntityId>,
    /// The worktree cards folded in the agents panel, by folder.
    collapsed_wt: HashSet<PathBuf>,
    /// The threads view's folded sections (places in `SECTIONS`).
    closed_sections: HashSet<u8>,
    /// The worktrees being removed: their cards say so until they go.
    removing: HashSet<PathBuf>,
    /// Why removing a worktree failed, on its card until it is picked.
    remove_failed: HashMap<PathBuf, String>,
    /// The folders (workspaces', worktree cards') the agents panel hides.
    hidden: HashSet<PathBuf>,
    /// What the agents panel's workspace picker lists, as last drawn.
    pick_rows: Vec<PickRow>,
    /// The workspace picker's search field.
    pick_query: Entity<InputState>,
    /// The agents panel's Search field: what it holds filters the threads.
    thread_query: Entity<InputState>,
    /// The threads it found (None in the first place: the floating
    /// workspace's), as listed, and which of them Enter shows.
    thread_hits: Vec<(Option<usize>, EntityId)>,
    thread_hit: usize,
    /// What its words are in, in the threads' messages.
    thread_search: crate::thread_search::ThreadSearch,
    /// The tabs shown, oldest first, and which of them is now: Back and
    /// Forward step through them.
    visited: Vec<(EntityId, EntityId)>,
    visit: usize,
    /// The folders' branches, on the threads' cards, and when each was read.
    branches: HashMap<PathBuf, (Instant, Option<String>)>,
    /// The workspace whose tab is being dragged.
    dragging: Option<EntityId>,
    /// The threads list's rows as last drawn (none while it shows folders or
    /// what Search found), and the one being dragged.
    thread_list: Vec<ThreadRow>,
    thread_drag: Option<ThreadDrag>,
    /// The rows making way for it, how far off each was last drawn, whether
    /// a drag was on then, and the card just let go with where it was.
    slides: thread_order::Slides,
    slid: Vec<f32>,
    drag_drawn: bool,
    dropped: Option<(Key, f32)>,
    /// Scrolls the list while a thread is dragged near its edge.
    _drag_scroll: Option<Task<()>>,
    /// The agents panel's list, and the workspace last scrolled into view.
    tab_scroll: ScrollHandle,
    revealed: Option<usize>,
    title: String,
    /// What the desktop does behind the window, as last set.
    backdrop: Option<crate::style::Backdrop>,
    /// Where the window is, for the saved session.
    placement: Option<(String, WindowBounds)>,
    focus: FocusHandle,
    /// Keeps the window's bounds and activation observed.
    _subs: Vec<Subscription>,
    _save_placement: Task<()>,
    /// The agents panel's next redraw for its times: in a second (while an
    /// agent works) or in half a minute.
    _tick: Option<(bool, Task<()>)>,
    /// Enter in the New Worktree dialog's name field.
    _worktree_input: Option<Subscription>,
    /// The New Session dialog's fields: Enter starts, typing filters.
    _new_chat: Option<Subscription>,
}

impl MainWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A drag or a resize sends many: kept once they stop.
        let bounds_sub = cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            this.placement = window_state::placement(window, cx);
            this._save_placement = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(400)).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some((uuid, bounds)) = &this.placement {
                        window_state::save_placement(uuid, *bounds);
                    }
                    this.changed(cx);
                });
            });
        });
        // The agent's own menu may have hidden it meanwhile.
        let activation_sub = cx.observe_window_activation(window, |_: &mut Self, window, cx| {
            if window.is_window_active() {
                crate::menus::install(cx);
                crate::dock_badge::clear(cx);
            }
        });
        // A theme for each of light and dark follows the system's.
        let appearance_sub = cx.observe_window_appearance(window, |_: &mut Self, _, cx| crate::settings::appearance_changed(cx));
        // The focused view went away (a panel moved, closed or popped out):
        // keys would only reach the window's root, past the workspace's actions.
        let focus_lost_sub = cx.on_focus_lost(window, |this: &mut Self, window, cx| this.focus_active(window, cx));
        // The close button asks first when that ends running programs.
        let me = cx.entity().downgrade();
        let confirmed = Rc::new(Cell::new(false));
        window.on_window_should_close(cx, move |window, cx| {
            // The last window going quits Tern: like ⌘Q, its terminals keep
            // running and it comes back at the next launch.
            if windows(cx).len() <= 1 {
                return true;
            }
            let jobs = me.upgrade().map(|m| m.read(cx).running(cx)).unwrap_or_default();
            if jobs.is_empty() || confirmed.get() {
                // Closed by the user: its terminals end with it.
                if let Some(me) = me.upgrade() {
                    me.update(cx, |m, _| m.ends_terminals = true);
                }
                return true;
            }
            let Some(me) = me.upgrade() else { return true };
            let confirmed = confirmed.clone();
            me.update(cx, |_, cx| {
                confirm_close(jobs, "this window", window, cx, move |this: &mut Self, window, _| {
                    confirmed.set(true);
                    this.ends_terminals = true;
                    window.remove_window();
                })
            });
            false
        });
        cx.on_release(|this: &mut Self, cx| {
            template::forget_docks(this.handle.window_id(), cx);
            floating::window_closed(this.handle, cx);
            let end = this.ends_terminals;
            for slot in &this.slots {
                slot.ws.update(cx, |w, cx| {
                    w.shutdown(cx);
                    if end {
                        w.end_terminals(cx);
                    }
                });
            }
        })
        .detach();
        let pick_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search projects..."));
        let pick_sub = cx.subscribe(&pick_query, |_, _, _: &InputEvent, cx| cx.notify());
        let thread_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let thread_sub = cx.subscribe_in(&thread_query, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev
                && let Some(&(slot, id)) = this.thread_hits.get(this.thread_hit)
            {
                this.show_thread(slot, id, window, cx);
                this.thread_query.update(cx, |q, cx| q.set_value("", window, cx));
                this.thread_search = Default::default();
            }
            if let InputEvent::Change = ev {
                this.thread_hit = 0;
                this.search_messages(cx);
            }
            cx.notify();
        });
        let main = cx.entity();
        let agents = cx.new(|cx| AgentsView { main: main.downgrade(), _sub: Some(cx.observe(&main, |_, _, cx| cx.notify())) });
        Self {
            ends_terminals: false,
            handle: window.window_handle(),
            agents,
            slots: vec![],
            active: 0,
            collapsed: HashSet::new(),
            collapsed_wt: HashSet::new(),
            // Snoozed and Settled start folded, as in T3 Code.
            closed_sections: HashSet::from([2, 3]),
            removing: HashSet::new(),
            remove_failed: HashMap::new(),
            hidden: HashSet::new(),
            pick_rows: vec![],
            pick_query,
            thread_query,
            thread_hits: vec![],
            thread_hit: 0,
            thread_search: Default::default(),
            visited: vec![],
            visit: 0,
            branches: HashMap::new(),
            thread_list: vec![],
            thread_drag: None,
            slides: Default::default(),
            slid: vec![],
            drag_drawn: false,
            dropped: None,
            _drag_scroll: None,
            dragging: None,
            tab_scroll: ScrollHandle::new(),
            revealed: None,
            title: String::new(),
            backdrop: None,
            placement: window_state::placement(window, cx),
            focus: cx.focus_handle(),
            _subs: vec![bounds_sub, activation_sub, appearance_sub, focus_lost_sub, pick_sub, thread_sub],
            _save_placement: Task::ready(()),
            _tick: None,
            _worktree_input: None,
            _new_chat: None,
        }
    }

    /// The hidden folders worth saving: those still open here (their
    /// worktrees too), in a steady order.
    fn saved_hidden(&self, cx: &App) -> Vec<PathBuf> {
        let roots: Vec<PathBuf> = self.slots.iter().map(|s| s.ws.read(cx).root().to_owned()).collect();
        let mut out: Vec<PathBuf> = self.hidden.iter().filter(|p| roots.iter().any(|r| p.starts_with(r))).cloned().collect();
        out.sort();
        out
    }

    /// Whether the picker's row hides: it, or its folder, was hidden.
    fn row_hidden(&self, row: &PickRow) -> bool {
        self.hidden.contains(&row.path) || row.parent.as_ref().is_some_and(|p| self.hidden.contains(p))
    }

    /// Whether the panel shows only some folders.
    fn filtering(&self) -> bool {
        self.pick_rows.iter().any(|r| self.row_hidden(r))
    }

    /// The picker's folder rows shown (no worktree cards).
    fn folders_shown(&self) -> Vec<&PickRow> {
        self.pick_rows.iter().filter(|r| r.parent.is_none() && !self.row_hidden(r)).collect()
    }

    /// Show every folder (All projects).
    fn pick_all(&mut self, cx: &mut Context<Self>) {
        self.hidden.clear();
        self.changed(cx);
        cx.notify();
    }

    /// Show only the folder of the picker's row `ix`, as T3 Code's click does.
    fn pick_only(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.pick_rows.get(ix).map(|r| r.path.clone()) else { return };
        self.hidden = self.pick_rows.iter().filter(|r| r.parent.is_none() && r.path != path).map(|r| r.path.clone()).collect();
        self.changed(cx);
        cx.notify();
    }

    /// A click on the Projects menu's row `ix`: with every folder shown it
    /// picks only that one, else it is added or taken away; taking away the
    /// last one shows every folder again. The menu stays open to pick more.
    fn pick_toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.filtering() {
            return self.pick_only(ix, cx);
        }
        self.toggle_pick(ix, cx);
        if self.folders_shown().is_empty() {
            self.pick_all(cx);
        }
    }

    /// Show or hide the picker's row `ix`. A folder takes its worktree cards
    /// along; a card of a hidden folder brings the folder back with only it.
    fn toggle_pick(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.pick_rows.get(ix).cloned() else { return };
        let cards_of = |rows: &[PickRow], folder: &Path| -> Vec<PathBuf> {
            rows.iter().filter(|r| r.parent.as_deref() == Some(folder)).map(|r| r.path.clone()).collect()
        };
        match &row.parent {
            None if self.hidden.remove(&row.path) => {
                for p in cards_of(&self.pick_rows, &row.path) {
                    self.hidden.remove(&p);
                }
            },
            None => {
                self.hidden.insert(row.path);
            },
            Some(parent) if self.hidden.remove(parent) => {
                self.hidden.extend(cards_of(&self.pick_rows, parent).into_iter().filter(|p| *p != row.path));
                self.hidden.remove(&row.path);
            },
            Some(_) => {
                if !self.hidden.remove(&row.path) {
                    self.hidden.insert(row.path);
                }
            },
        }
        self.changed(cx);
        cx.notify();
    }

    /// The Projects menu (template `agents.pick`), as T3 Code's: a search
    /// field, Add project, All projects, then each project, the pinned ones
    /// first; a click adds a project to those shown or takes it away.
    fn pick_menu(me: &WeakEntity<Self>, pop: WeakEntity<PopoverState>, cx: &mut App) -> AnyElement {
        let Some(this) = me.upgrade() else { return div().into_any_element() };
        let m = this.read(cx);
        let query = m.pick_query.read(cx).value().trim().to_lowercase();
        let (filtering, dark) = (m.filtering(), cx.theme().is_dark());
        let pinned = window_state::pinned_projects();
        let mut shown: Vec<(usize, &PickRow)> =
            m.pick_rows.iter().enumerate().filter(|(_, r)| r.parent.is_none() && r.name.to_lowercase().contains(&query)).collect();
        shown.sort_by_key(|(_, r)| !pinned.contains(&r.path));
        let rows: Vec<template::Scope> = shown
            .into_iter()
            .map(|(i, r)| {
                let color = crate::workspace::project_color(&r.name, dark);
                template::Scope::new(format!("pick-{}", r.path.display()))
                    .var("name", r.name.clone())
                    .var("wt_name", r.tag.clone().unwrap_or_default())
                    .var("mark", crate::workspace::monogram(&r.name))
                    .var("project_bg", color.opacity(0.14))
                    .var("project_text", color)
                    .var("on", filtering && !m.row_hidden(r))
                    .var("pinned", pinned.contains(&r.path))
                    .at(i)
            })
            .collect();
        let scope = template::Scope::new("agents.pick")
            .var("folders", !window_state::agents_threads())
            .var("all", !filtering)
            .var("searching", !query.is_empty())
            .slot("field", Input::new(&m.pick_query).appearance(false).small())
            .var("no_match", rows.is_empty())
            .numbered("rows", rows);
        let drag: Vec<Option<DraggedWorkspace>> = m
            .pick_rows
            .iter()
            .map(|r| {
                let slot = r.slot.filter(|_| r.parent.is_none()).and_then(|k| m.slots.get(k))?;
                Some(DraggedWorkspace { ws: slot.ws.entity_id(), name: slot.ws.read(cx).name().into() })
            })
            .collect();
        let slots: Vec<Option<usize>> = m.pick_rows.iter().map(|r| r.slot.filter(|_| r.parent.is_none())).collect();
        let drop_bg = |cx: &App| cx.theme().list_hover;
        // Close the menu once what was clicked is done.
        let dismiss = |window: &mut Window, cx: &mut App, pop: &WeakEntity<PopoverState>| {
            let pop = pop.clone();
            window.defer(cx, move |window, cx| {
                let _ = pop.update(cx, |p, cx| p.dismiss(window, cx));
            });
        };
        template::render(
            "agents.pick",
            scope,
            &mut |name, ix, f| match (name, f, ix) {
                ("pick_row", Framed::Box(d), Some(i)) => {
                    let d = d.id(("agents-pick-row", i)).cursor_pointer().on_click(on_main(me, move |this, _: &ClickEvent, _, cx| {
                        this.pick_toggle(i, cx);
                    }));
                    // A folder's row moves its workspace in the list.
                    match (drag.get(i).cloned().flatten(), slots.get(i).copied().flatten()) {
                        (Some(payload), Some(to)) => d
                            .on_drag(payload, |d, _, _, cx| cx.new(|_| d.clone()))
                            .drag_over::<DraggedWorkspace>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                            .on_drop(on_main(me, move |this, d: &DraggedWorkspace, window, cx| {
                                this.dragging = None;
                                this.reorder(d.ws, to, window, cx);
                            }))
                            .into_any_element(),
                        _ => d.into_any_element(),
                    }
                },
                ("pick_pin", Framed::Button(b), Some(i)) => b
                    .on_click(on_main(me, move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(r) = this.pick_rows.get(i) {
                            window_state::toggle_pinned_project(&r.path);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                ("pick_settings", Framed::Button(b), _) => {
                    let pop = pop.clone();
                    b.on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        dismiss(window, cx, &pop);
                        crate::settings_window::open_workspaces(cx);
                    })
                    .into_any_element()
                },
                (name @ ("pick_threads" | "pick_folders"), Framed::Button(b), _) => {
                    let threads = name == "pick_threads";
                    b.on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        if window_state::agents_threads() != threads {
                            window_state::set_agents_threads(threads);
                            cx.defer(refresh_agents);
                        }
                    })
                    .into_any_element()
                },
                ("pick_all", Framed::Box(d), _) => {
                    let pop = pop.clone();
                    d.id("agents-pick-all")
                        .cursor_pointer()
                        .on_click(on_main(me, move |this, _: &ClickEvent, window, cx| {
                            this.pick_all(cx);
                            dismiss(window, cx, &pop);
                        }))
                        .into_any_element()
                },
                ("pick_add", Framed::Box(d), _) => {
                    let pop = pop.clone();
                    d.id("agents-pick-add")
                        .cursor_pointer()
                        .on_click(move |_, window, cx| {
                            dismiss(window, cx, &pop);
                            prompt_open_folder(cx);
                        })
                        .into_any_element()
                },
                ("pick_list", Framed::Box(d), _) => d.id("agents-pick-list").overflow_y_scroll().into_any_element(),
                (_, f, _) => f.into_any_element(),
            },
            cx,
        )
    }

    /// Workspaces or placement changed: save the session once this update ends.
    fn changed(&self, cx: &mut Context<Self>) {
        cx.defer(save_session);
    }

    fn active_ws(&self) -> Option<&Entity<Workspace>> {
        self.slots.get(self.active).map(|s| &s.ws)
    }

    fn position(&self, id: EntityId) -> Option<usize> {
        self.slots.iter().position(|s| s.ws.entity_id() == id)
    }

    /// Open `root` as a new workspace here, unless some window already has
    /// it open: then that one comes forward.
    pub fn open_folder(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let root = dunce::canonicalize(&root).unwrap_or(root);
        window_state::push_recent(&root);
        crate::menus::install(cx);
        if let Some(ix) = self.slots.iter().position(|s| s.ws.read(cx).root() == root) {
            return self.activate(ix, window, cx);
        }
        let me = cx.entity_id();
        for (handle, main) in windows(cx) {
            if main.entity_id() == me {
                continue;
            }
            if let Some(ix) = main.read(cx).slots.iter().position(|s| s.ws.read(cx).root() == root) {
                let _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    main.update(cx, |m, cx| m.activate(ix, window, cx));
                });
                return;
            }
        }
        let at = self.place_for(&root, cx);
        let services = cx.global::<AppServices>().0.clone();
        let ws = cx.new(|cx| Workspace::new(window_state::SavedWorkspace::fresh(root), services, window, cx));
        self.insert(ws, at, window, cx);
    }

    /// Go on with `agent`'s saved conversation `id` in the workspace of
    /// folder `root` (opened when no window has it), in a chat tab or a
    /// terminal tab (Session History).
    fn open_session(&mut self, root: PathBuf, agent: &str, id: &str, chat: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_folder(root.clone(), window, cx);
        let root = dunce::canonicalize(&root).unwrap_or(root);
        if let Some(ix) = self.slots.iter().position(|s| s.ws.read(cx).root() == root) {
            self.hide_floating(window, cx);
            let ws = self.slots[ix].ws.clone();
            ws.update(cx, |w, cx| w.open_saved_session(agent, id, chat, window, cx));
            return;
        }
        // Another window has it, and came forward.
        for (handle, main) in windows(cx) {
            let Some(ws) = main.read(cx).slots.iter().find(|s| s.ws.read(cx).root() == root).map(|s| s.ws.clone()) else { continue };
            let _ = handle.update(cx, |_, window, cx| ws.update(cx, |w, cx| w.open_saved_session(agent, id, chat, window, cx)));
            return;
        }
    }

    /// Open `root` as a new workspace here, in its place (see
    /// [`Self::place_for`]), leaving the shown one shown.
    fn add_folder(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.place_for(&root, cx).unwrap_or(self.slots.len());
        let services = cx.global::<AppServices>().0.clone();
        let ws = cx.new(|cx| Workspace::new(window_state::SavedWorkspace::fresh(root), services, window, cx));
        let shown = self.active_ws().cloned();
        self.insert(ws, Some(at), window, cx);
        if let Some(ix) = shown.and_then(|ws| self.position(ws.entity_id())) {
            self.activate(ix, window, cx);
        }
    }

    /// Where a workspace for `root` goes when `root` is a git worktree of a
    /// repository open here: after that repository's, and its worktrees'.
    fn place_for(&self, root: &Path, cx: &App) -> Option<usize> {
        let (main, _) = tern_fs::root_worktree::owner(root)?;
        let (roots, is_worktree) = self.roots_and_worktrees(cx);
        let first = group_for(&main, usize::MAX, &roots, &is_worktree)?;
        let rest = self.slots[first + 1..]
            .iter()
            .take_while(|s| s.ws.read(cx).worktree().is_some_and(|(m, _)| group_for(m, usize::MAX, &roots, &is_worktree) == Some(first)))
            .count();
        Some(first + 1 + rest)
    }

    /// Every workspace's folder, and whether it is a git worktree.
    fn roots_and_worktrees(&self, cx: &App) -> (Vec<PathBuf>, Vec<bool>) {
        self.slots.iter().map(|s| (s.ws.read(cx).root().to_owned(), s.ws.read(cx).worktree().is_some())).unzip()
    }

    fn insert(&mut self, ws: Entity<Workspace>, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let sub = cx.subscribe_in(&ws, window, |this, ws, ev: &WorkspaceEvent, window, cx| match ev {
            WorkspaceEvent::TabsChanged => {
                // A closed tab may have been the last working agent.
                crate::caffeine::settle(cx);
                this.visited_now(cx);
                this.changed(cx)
            },
            WorkspaceEvent::Draft { chat, ask } => this.move_draft(ws.clone(), chat.clone(), ask.clone(), window, cx),
            WorkspaceEvent::OpenSession { root, agent, id, chat } => this.open_session(root.clone(), agent, id, *chat, window, cx),
        });
        // The agents panel shows its tabs' titles and activity.
        let agents = self.agents.clone();
        let observe = cx.observe(&ws, move |_, ws, cx| {
            ws.update(cx, |w, cx| w.rank_new(cx));
            agents.update(cx, |_, cx| cx.notify())
        });
        ws.update(cx, |w, _| w.set_agents(self.agents.clone()));
        // A folder opened (again) shows in the agents panel.
        self.hidden.remove(ws.read(cx).root());
        let ix = at.unwrap_or(self.slots.len()).min(self.slots.len());
        self.slots.insert(ix, Slot { ws, _subs: [sub, observe] });
        self.activate(ix, window, cx);
    }

    /// Take in a workspace that was showing in another window.
    fn adopt(&mut self, ws: Entity<Workspace>, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        ws.update(cx, |w, cx| w.rehost(window, cx));
        self.insert(ws, at, window, cx);
    }

    /// Remove workspace `ix` without dropping it (it is moving elsewhere).
    fn take(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Workspace>> {
        if ix >= self.slots.len() {
            return None;
        }
        // Dialogs (diff preview, rename) belong to the workspace leaving.
        window.close_all_dialogs(cx);
        let slot = self.slots.remove(ix);
        if ix < self.active || self.active >= self.slots.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.focus_active(window, cx);
        self.changed(cx);
        cx.notify();
        Some(slot.ws)
    }

    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.slots.len() {
            // Going to a folder: the floating workspace gives way, and its
            // dialogs (an account to pick, a close to confirm) with it.
            if floating::shown_here(self.handle, cx).is_some() {
                window.close_all_dialogs(cx);
                floating::hide(cx);
            }
            self.active = ix;
            self.focus_active(window, cx);
            self.changed(cx);
            cx.notify();
            // Once the tab it goes on to show is the one shown.
            cx.defer_in(window, |this, _, cx| this.visited_now(cx));
        }
    }

    /// Note the tab shown, for Back: what was ahead is forgotten.
    fn visited_now(&mut self, cx: &mut Context<Self>) {
        let Some(now) = self.active_ws().and_then(|ws| Some((ws.entity_id(), ws.read(cx).active_tab()?))) else { return };
        if self.visited.get(self.visit) == Some(&now) {
            return;
        }
        self.visited.truncate(self.visit + 1);
        self.visited.push(now);
        let over = self.visited.len().saturating_sub(MAX_VISITED);
        self.visited.drain(..over);
        self.visit = self.visited.len() - 1;
        self.agents.update(cx, |_, cx| cx.notify());
    }

    /// The next visited tab in direction `by` that is still open: its place
    /// in `visited`, its workspace's slot.
    fn visit_to(&self, by: isize, cx: &App) -> Option<(usize, usize, EntityId)> {
        let mut at = self.visit;
        loop {
            at = at.checked_add_signed(by)?;
            let (ws, tab) = *self.visited.get(at)?;
            if let Some(ix) = self.position(ws)
                && self.slots[ix].ws.read(cx).has_tab(tab)
                && self.visited.get(self.visit) != Some(&(ws, tab))
            {
                return Some((at, ix, tab));
            }
        }
    }

    /// Back (`by` -1) or Forward (1) through the tabs shown.
    fn go(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((at, ix, tab)) = self.visit_to(by, cx) else { return };
        self.visit = at;
        self.show_thread(Some(ix), tab, window, cx);
    }

    /// Show tab `id` of workspace `slot` (None: the floating workspace's).
    fn show_thread(&mut self, slot: Option<usize>, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let ws = match slot {
            Some(i) => {
                let Some(ws) = self.slots.get(i).map(|s| s.ws.clone()) else { return };
                if i != self.active || floating::shown_here(self.handle, cx).is_some() {
                    self.activate(i, window, cx);
                }
                ws
            },
            None => {
                self.show_floating(window, cx);
                let Some(ws) = floating::workspace(cx) else { return };
                ws
            },
        };
        let found = self.thread_search.found(id).map(|f| f.hit.clone());
        ws.update(cx, |w, cx| {
            w.show_tab(id, window, cx);
            // Listed for a message: find opens on it.
            if let Some(text) = found {
                w.find_in_tab(id, &text, window, cx);
            }
        });
    }

    /// Look for Search's words in what the threads said, once the typing pauses.
    fn search_messages(&mut self, cx: &mut Context<Self>) {
        let query = self.thread_query.read(cx).value().trim().to_owned();
        let mut sources = vec![];
        if tern_chat::search::searchable(&query) {
            for s in &self.slots {
                sources.extend(s.ws.read(cx).thread_sources());
            }
            if let Some(ws) = floating::workspace(cx) {
                sources.extend(ws.read(cx).thread_sources());
            }
        }
        self.thread_search.start(query, sources, |this| &mut this.thread_search, cx);
    }

    /// Step through what Search found.
    fn step_hit(&mut self, by: isize, cx: &mut Context<Self>) {
        if !self.thread_hits.is_empty() {
            self.thread_hit = (self.thread_hit as isize + by).rem_euclid(self.thread_hits.len() as isize) as usize;
            // A search's list has only its threads.
            self.tab_scroll.scroll_to_item(self.thread_hit);
            cx.notify();
        }
    }

    /// A draft in the folder shown; a folder first when none is open.
    fn new_thread_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match floating::shown_here(self.handle, cx).or_else(|| self.active_ws().cloned()) {
            Some(ws) => ws.update(cx, |w, cx| w.new_thread(window, cx)),
            None => prompt_open_folder(cx),
        }
    }

    /// Chat `chat` of `ws`, nothing sent in it yet, begins elsewhere: in
    /// another folder, or in a new worktree, where it is then sent.
    fn move_draft(&mut self, ws: Entity<Workspace>, chat: Entity<ChatView>, ask: DraftAsk, window: &mut Window, cx: &mut Context<Self>) {
        match ask {
            // Its workspace's own doing.
            DraftAsk::Agent(..) => {},
            DraftAsk::Project(root) => {
                self.open_folder(root.clone(), window, cx);
                self.carry_draft(&ws, &chat, &root, window, cx);
            },
            DraftAsk::Worktree { base } => {
                let root = ws.read(cx).root().to_owned();
                let name = crate::worktrees::name_from(&chat.read(cx).draft_title(cx));
                let task = cx.background_spawn(async move {
                    let name = name.and_then(|n| crate::worktrees::free_name(&root, &n).ok());
                    let several = tern_fs::git::repo_for(&root).is_none() && tern_fs::root_worktree::is_root(&root);
                    if several {
                        // A folder of several repositories: a root worktree of them all.
                        let repos: Vec<String> =
                            tern_fs::root_worktree::repos_of(&root).iter().map(|p| p.to_string_lossy().into_owned()).collect();
                        crate::worktrees::make_root(&root, name.as_deref(), Some(&repos), None, base.as_deref()).map(|m| m.rw.path)
                    } else {
                        crate::worktrees::make(&root, name.as_deref(), None, base.as_deref()).map(|m| m.path)
                    }
                });
                cx.spawn_in(window, async move |this, cx| {
                    let made = task.await;
                    let _ = cx.update(|_, cx| refresh_worktrees(cx));
                    let _ = this.update_in(cx, |this, window, cx| match made {
                        Ok(path) => {
                            // Closed meanwhile: the worktree stays, nothing starts in it.
                            if !ws.read(cx).has_tab(chat.entity_id()) {
                                return;
                            }
                            this.open_folder(path.clone(), window, cx);
                            if let Some(chat) = this.carry_draft(&ws, &chat, &path, window, cx) {
                                chat.update(cx, |c, cx| c.send_draft(window, cx));
                            }
                            this.offer_setup(path, window, cx);
                        },
                        Err(e) => {
                            chat.update(cx, |c, cx| c.not_prepared(cx));
                            window.push_notification(format!("Could not make the worktree: {e}"), cx);
                        },
                    });
                })
                .detach();
            },
        }
    }

    /// Move draft `chat` of `from` to the workspace of folder `root` here:
    /// the chat it goes on in. It stays when that folder isn't in this window.
    fn carry_draft(
        &mut self,
        from: &Entity<Workspace>,
        chat: &Entity<ChatView>,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ChatView>> {
        let root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        let to = self.slots.iter().map(|s| s.ws.clone()).find(|w| w.read(cx).root() == root)?;
        let (agent, account) = (chat.read(cx).agent(), chat.read(cx).account().to_owned());
        let draft = chat.update(cx, |c, cx| c.take_draft(window, cx));
        // A worktree just made for it is where it begins.
        let draft = if to.read(cx).worktree().is_some() { draft.here() } else { draft };
        from.update(cx, |w, cx| w.drop_tab(chat.entity_id(), window, cx));
        let moved = to.update(cx, |w, cx| w.add_draft(&agent, &account, draft, window, cx));
        if let Some(ix) = self.position(to.entity_id()) {
            self.activate(ix, window, cx);
        }
        moved
    }

    /// The branch folder `root` has checked out, read at most every few
    /// seconds; None on its repository's default branch, which says nothing.
    fn branch_shown(&mut self, root: &Path) -> Option<String> {
        if let Some((at, b)) = self.branches.get(root)
            && at.elapsed() < Duration::from_secs(5)
        {
            return b.clone();
        }
        let b = tern_fs::worktree::branch_of(root).filter(|b| tern_fs::worktree::default_branch(root).as_ref() != Some(b));
        self.branches.insert(root.to_owned(), (Instant::now(), b.clone()));
        b
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = floating::shown_here(self.handle, cx) {
            return ws.update(cx, |w, cx| w.focus(window, cx));
        }
        match self.active_ws() {
            Some(ws) => ws.update(cx, |w, cx| w.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    #[cfg(debug_assertions)]
    /// Show the floating workspace here, hide it, or move it here.
    fn toggle_floating(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The dialogs of what it covers or uncovers don't stay over the other.
        window.close_all_dialogs(cx);
        floating::toggle(window, cx);
        if floating::shown_here(self.handle, cx).is_none() {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// Show the floating workspace here (from the agents panel).
    fn show_floating(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        floating::show(window, cx);
        cx.notify();
    }

    /// Hide the floating workspace, giving the keys back to the folder's.
    fn hide_floating(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if floating::shown_here(self.handle, cx).is_some() {
            // Its dialogs (an account to pick, a rename) go with it.
            window.close_all_dialogs(cx);
            floating::hide(cx);
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// Close workspace `ix`: its terminals end. The window stays, showing
    /// the welcome page when it was the last.
    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = self.take(ix, window, cx) {
            ws.update(cx, |w, cx| {
                w.shutdown(cx);
                w.end_terminals(cx);
            });
        }
    }

    /// Close workspace `ix`, asking first when that ends running programs.
    fn request_close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.slots.get(ix).map(|s| s.ws.clone()) else { return };
        let jobs = ws.read(cx).running(cx);
        if jobs.is_empty() {
            return self.close(ix, window, cx);
        }
        confirm_close(jobs, "this workspace", window, cx, move |this: &mut Self, window, cx| {
            if let Some(ix) = this.position(ws.entity_id()) {
                this.close(ix, window, cx);
            }
        });
    }

    fn request_close_others(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keep) = self.slots.get(ix).map(|s| s.ws.entity_id()) else { return };
        let jobs: Vec<String> = self.slots.iter().filter(|s| s.ws.entity_id() != keep).flat_map(|s| s.ws.read(cx).running(cx)).collect();
        let close_others = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            while let Some(other) = this.slots.iter().position(|s| s.ws.entity_id() != keep) {
                this.close(other, window, cx);
            }
        };
        if jobs.is_empty() {
            close_others(self, window, cx);
        } else {
            confirm_close(jobs, "the other workspaces", window, cx, close_others);
        }
    }

    /// What closing this window would end.
    fn running(&self, cx: &App) -> Vec<String> {
        self.slots.iter().flat_map(|s| s.ws.read(cx).running(cx)).collect()
    }

    /// Move workspace `ix` to a new window (at `at`, else cascaded).
    fn detach(&mut self, ix: usize, at: Option<(DisplayId, WindowBounds)>, window: &mut Window, cx: &mut Context<Self>) {
        if self.slots.len() < 2 {
            return;
        }
        if let Some(ws) = self.take(ix, window, cx) {
            cx.defer(move |cx| open_window(Content::Workspace(ws), at, cx));
        }
    }

    /// Move workspace `ix` into `target`'s window. A window left empty by
    /// the move closes, like dragging a browser's only tab into another.
    fn move_to(&mut self, ix: usize, target: AnyWindowHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, main)) = windows(cx).into_iter().find(|(h, _)| *h == target) else { return };
        let Some(ws) = self.take(ix, window, cx) else { return };
        let _ = target.update(cx, |_, window, cx| {
            window.activate_window();
            main.update(cx, |m, cx| m.adopt(ws, None, window, cx));
        });
        if self.slots.is_empty() {
            window.remove_window();
        }
    }

    /// Move a workspace tab to slot `to` within this window.
    fn reorder(&mut self, id: EntityId, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.position(id) else { return };
        let to = to.min(self.slots.len() - 1);
        let slot = self.slots.remove(from);
        self.slots.insert(to, slot);
        self.activate(to, window, cx);
    }

    /// The workspace a thread's tab is in (None: the floating one).
    fn thread_ws(&self, slot: Option<usize>, cx: &App) -> Option<Entity<Workspace>> {
        match slot {
            Some(i) => self.slots.get(i).map(|s| s.ws.clone()),
            None => floating::workspace(cx),
        }
    }

    /// Drag the card of tab `id`, pressed at `grab` in it, with the pointer
    /// at `at`: a draft, or a row that is no thread's card, only goes to panes.
    fn start_thread_drag(&mut self, id: EntityId, grab: Point<Pixels>, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.thread_drag = None;
        let Some(ix) = self.thread_list.iter().position(|r| r.tab.is_some_and(|(_, t)| t == id)) else { return };
        let ThreadRow { row: Row::Thread(Some(rank)), tab: Some((slot, _)) } = self.thread_list[ix] else { return };
        let Some(bounds) = self.tab_scroll.bounds_for_item(ix) else { return };
        let mut from = ACTIVE;
        for r in &self.thread_list[..ix] {
            if let Row::Section(s) = r.row {
                from = s;
            }
        }
        self.spread_ranks(cx);
        // The card has the same space on both sides of the list.
        let pad = (at.x - grab.x - bounds.left()).max(px(0.));
        self.thread_drag = Some(ThreadDrag {
            slot,
            id,
            from,
            pinned_any: matches!(self.thread_list[0].row, Row::Section(PINNED)),
            grab: grab.y,
            size: size(bounds.size.width - pad * 2., bounds.size.height),
            at,
            over: true,
            to: matches!(from, PINNED | ACTIVE | SETTLED).then_some((from, rank)),
            card: Default::default(),
        });
        cx.notify();
    }

    /// Make room between the ranks of the threads listed, where two are too
    /// close for a third.
    fn spread_ranks(&mut self, cx: &mut Context<Self>) {
        for section in self.thread_list.split(|r| matches!(r.row, Row::Section(_))) {
            let ranked: Vec<_> = section
                .iter()
                .filter_map(|r| if let (Row::Thread(Some(k)), Some(tab)) = (r.row, r.tab) { Some((k, tab)) } else { None })
                .collect();
            let ranks: Vec<u64> = ranked.iter().map(|(k, _)| *k).collect();
            // The settled ones are in the order of their times.
            if !ranks.is_sorted_by(|a, b| a >= b) {
                continue;
            }
            for (&(old, (slot, id)), new) in ranked.iter().zip(thread_order::spread(&ranks)) {
                if old != new
                    && let Some(ws) = self.thread_ws(slot, cx)
                {
                    ws.update(cx, |w, _| w.set_rank(id, new));
                }
            }
        }
        for r in &mut self.thread_list {
            if let (Row::Thread(Some(_)), Some((slot, id))) = (r.row, r.tab) {
                let ws = match slot {
                    Some(i) => self.slots.get(i).map(|s| s.ws.clone()),
                    None => floating::workspace(cx),
                };
                r.row = Row::Thread(ws.and_then(|w| w.read(cx).rank(id)));
            }
        }
    }

    /// The pointer moved to `at` dragging a thread, the panel at `panel`.
    fn drag_thread_to(&mut self, at: Point<Pixels>, panel: Bounds<Pixels>, cx: &mut Context<Self>) {
        let Some(d) = &mut self.thread_drag else { return };
        d.at = at;
        d.over = panel.contains(&at);
        self.aim_thread(cx);
        if self._drag_scroll.is_none() && self.drag_scroll_by() != px(0.) {
            self._drag_scroll = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                    let on = this.update(cx, |this, cx| {
                        let by = this.drag_scroll_by();
                        let on = by != px(0.) && cx.has_active_drag();
                        if on {
                            let offset = this.tab_scroll.offset();
                            let y = (offset.y + by).clamp(-this.tab_scroll.max_offset().y, px(0.));
                            this.tab_scroll.set_offset(point(offset.x, y));
                            this.aim_thread(cx);
                            cx.notify();
                        } else {
                            this._drag_scroll = None;
                        }
                        on
                    });
                    if !on.unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
    }

    /// How far the list scrolls in a frame for a thread dragged near its top
    /// or bottom.
    fn drag_scroll_by(&self) -> Pixels {
        let Some(d) = self.thread_drag.as_ref().filter(|d| d.over) else { return px(0.) };
        let (list, edge) = (self.tab_scroll.bounds(), px(32.));
        if d.at.y < list.top() + edge {
            px(8.)
        } else if d.at.y > list.bottom() - edge {
            px(-8.)
        } else {
            px(0.)
        }
    }

    /// The top of the threads list's row `ix` as laid out, not where it
    /// slides, and before scrolling.
    fn row_top(&self, ix: usize) -> Option<Pixels> {
        let off = self.slid.get(ix).copied().unwrap_or(0.);
        Some(self.tab_scroll.bounds_for_item(ix)?.top() - px(off))
    }

    /// The threads list's rows as last drawn, in the window.
    fn rows_drawn(&self) -> Vec<Drawn> {
        let scroll = self.tab_scroll.offset().y;
        let mut end: Option<f32> = None;
        let mut rows = vec![];
        for (ix, r) in self.thread_list.iter().enumerate() {
            let (Some(key), Some(top), Some(b)) = (r.key(), self.row_top(ix), self.tab_scroll.bounds_for_item(ix)) else { break };
            let (top, height) = (f32::from(top + scroll), f32::from(b.size.height));
            rows.push(Drawn { key, top, lead: end.map_or(0., |e| top - e), height });
            end = Some(top + height);
        }
        rows
    }

    /// Where the dragged thread would go now.
    fn aim_thread(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.thread_drag else { return };
        let mut to = None;
        if d.over {
            let mut rows = vec![];
            for (ix, r) in self.thread_list.iter().enumerate() {
                let Some(row_top) = self.row_top(ix) else { break };
                // Left out: the card, and the headers that came with a pin.
                let came = !d.pinned_any && matches!(r.row, Row::Section(PINNED | ACTIVE));
                if came || r.tab.is_some_and(|(_, id)| id == d.id) {
                    continue;
                }
                // With the space under it.
                let Some(end) = self.row_top(ix + 1) else { break };
                rows.push((r.row, f32::from(end - row_top)));
            }
            let Some(first) = self.row_top(0) else { return };
            let top = first + self.tab_scroll.offset().y;
            let middle = d.at.y - d.grab + d.size.height / 2.;
            to = thread_order::spot(&rows, f32::from(middle - top)).and_then(|s| {
                let rank = thread_order::between(s.above, s.below, thread_order::now_rank())?;
                Some((s.section, rank))
            });
        }
        if let Some(d) = self.thread_drag.as_mut().filter(|d| d.to != to) {
            d.to = to;
            cx.notify();
        }
    }

    /// The dragged thread is let go over the panel.
    fn drop_thread(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.thread_drag.take() else { return };
        self.dropped = Some((Key::Thread(d.id.as_u64()), f32::from(d.at.y - d.grab)));
        cx.notify();
        let Some((section, rank)) = d.to.filter(|(to, _)| !(*to == SETTLED && d.from == SETTLED)) else { return };
        if let Some(ws) = self.thread_ws(d.slot, cx) {
            ws.update(cx, |w, cx| w.place_thread(d.id, section, rank, cx));
        }
    }

    /// The dragged card of tab `id`, while it is over the panel.
    fn thread_ghost(&self, id: EntityId, cx: &App) -> Option<AnyElement> {
        let d = self.thread_drag.as_ref().filter(|d| d.id == id && d.over)?;
        let icon = self.thread_ws(d.slot, cx).and_then(|ws| ws.read(cx).icon_of(id, cx));
        let scope = d.card.values("thread-ghost").var("active", true).var("drop_verb", d.verb()).slot_opt("icon", icon);
        let card = template::render_plain("agents.thread.raised", scope, cx);
        Some(div().w(d.size.width).child(card).into_any_element())
    }

    /// A workspace tab was dropped at `pos` (window coordinates) outside the
    /// window: join the Tern window under it, or open a new window there.
    fn drop_outside(&mut self, id: EntityId, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id) else { return };
        let Some(display) = window.display(cx) else { return };
        let frame = window.bounds();
        // Window bounds are relative to the window's display, frame included.
        let chrome = frame.size.height - window.viewport_size().height;
        let at = frame.origin + point(px(0.), chrome) + pos;
        let me = window.window_handle();
        let others: Vec<AnyWindowHandle> = windows(cx).into_iter().map(|(h, _)| h).filter(|h| *h != me).collect();
        // Front to back, so the visible window under the pointer wins.
        let mut order = cx.window_stack().unwrap_or_default();
        order.retain(|h| others.contains(h));
        let unlisted: Vec<AnyWindowHandle> = others.iter().filter(|h| !order.contains(h)).copied().collect();
        order.extend(unlisted);
        let display_id = display.id();
        let target = order.into_iter().find(|h| {
            h.update(cx, |_, w, cx| w.display(cx).is_some_and(|d| d.id() == display_id) && w.bounds().contains(&at)).unwrap_or(false)
        });
        match target {
            Some(target) => self.move_to(ix, target, window, cx),
            None => {
                let size = window.viewport_size();
                // Put the dragged tab roughly under the pointer.
                let origin = at - point(px(80.), chrome + px(16.));
                self.detach(ix, Some((display_id, WindowBounds::Windowed(Bounds::new(origin, size)))), window, cx)
            },
        }
    }

    /// The agents panel (`agents`), a part every workspace of the window
    /// draws: each workspace's folder with its agents' terminals under it,
    /// unless collapsed. Picking one shows its tab and gives it focus.
    fn render_agents(&mut self, cx: &mut Context<Self>) -> AnyElement {
        #[derive(Clone, Copy)]
        enum Entry {
            Folder(usize),
            Tab(usize, EntityId),
            /// The floating workspace's agents.
            FloatingTab(EntityId),
            /// A worktree's card: of workspace `main`'s folder, open as
            /// workspace `slot` or not; its folder is `wt_paths[path]`.
            Worktree {
                main: usize,
                slot: Option<usize>,
                path: usize,
            },
            /// A line of text in a card (why removing its worktree failed).
            Line,
            /// Threads view: a section's header (see `SECTIONS`).
            Section(u8),
        }
        /// Threads view: an agent's card, before it takes its shelf.
        struct Thread {
            entry: Entry,
            scope: template::Scope,
            project: String,
            worktree: Option<String>,
            pinned: bool,
            /// Settled and not at work again.
            settled: bool,
            /// Until when it is snoozed.
            snoozed: Option<u64>,
            /// Back from a snooze, not seen yet.
            woke: bool,
            status: ActivityStatus,
            /// How long ago it was last at work.
            idle: Option<Duration>,
            /// The folder it works in.
            root: PathBuf,
            /// Its place, higher first (see `thread_order`); a draft has none.
            rank: Option<u64>,
        }
        impl Thread {
            fn id(&self) -> EntityId {
                let (Entry::Tab(_, id) | Entry::FloatingTab(id)) = self.entry else { unreachable!("a thread is a tab") };
                id
            }

            /// Its workspace (None: the floating one).
            fn slot(&self) -> Option<usize> {
                if let Entry::Tab(i, _) = self.entry { Some(i) } else { None }
            }
        }
        // What Search holds filters every thread, whatever the view.
        let find = tern_chat::search::fold(self.thread_query.read(cx).value().trim());
        let threads = window_state::agents_threads() || !find.is_empty();
        let mut thread_rows: Vec<Thread> = vec![];
        let shortcut = |k| crate::platform::shortcut(k).to_string();
        let close_key = shortcut("⌘⇧W");
        // Every row and card, numbered in one run (nested lists included):
        // a frame's index is its place here.
        let mut entries = vec![];
        let mut items = vec![];
        // What each agent's ring says, in words.
        let mut tips: HashMap<EntityId, SharedString> = HashMap::new();
        let mut active_row = 0;
        let mut working = false;
        // What the workspace picker lists.
        let mut pick_rows: Vec<PickRow> = vec![];
        let blocked = |s: &[ActivityStatus]| s.contains(&ActivityStatus::Blocked);
        // Each workspace a group, headed by its folder's name on its color.
        // An entry of a card: whether it starts the card.
        let card_vars = |scope: template::Scope, first: bool| scope.var("card_first", first).var("card_top", first);
        // A card's last entry closes it.
        let close_card = |items: &mut Vec<template::Scope>, start: usize| {
            if items.len() > start
                && let Some(s) = items.pop()
            {
                items.push(s.var("card_last", true));
            }
        };
        // An open worktree's agents show under the folder it is of (its
        // repository, or the open folder holding it: a folder of several
        // repositories), each tagged with the worktree.
        let (roots, is_worktree) = self.roots_and_worktrees(cx);
        let main_of: Vec<Option<usize>> = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (main, _) = s.ws.read(cx).worktree()?;
                group_for(main, i, &roots, &is_worktree)
            })
            .collect();
        // An agent under its folder's head: a thread's card, less the folder line.
        let folder_row = |scope: template::Scope| scope.var("thread", true).var("in_folder", true);
        // The floating workspace's agents first, with no folder row (the
        // header's terminal button opens one).
        let floating_ws = floating::workspace(cx);
        let floating_shown = floating::shown_here(self.handle, cx).is_some();
        if let Some(fws) = &floating_ws {
            let tabs = fws.read(cx).sidebar_tabs(floating_shown, cx);
            let start = items.len();
            let home = home_name(fws, cx);
            for (id, scope, status) in tabs {
                working |= status == ActivityStatus::Working;
                if let Some(tip) = scope.text_var("tip") {
                    tips.insert(id, tip);
                }
                if threads {
                    let pinned = fws.read(cx).is_pinned(id);
                    let settled = fws.read(cx).is_settled(id, cx) && status != ActivityStatus::Working;
                    let entry = Entry::FloatingTab(id);
                    let (idle, root) = (fws.read(cx).idle_for(id), fws.read(cx).root().to_owned());
                    let (snoozed, woke) = (fws.read(cx).snoozed_until(id), fws.read(cx).woke(id));
                    let (project, rank) = (home.clone(), fws.read(cx).rank(id));
                    thread_rows.push(Thread {
                        entry,
                        scope,
                        project,
                        worktree: None,
                        pinned,
                        settled,
                        snoozed,
                        woke,
                        status,
                        idle,
                        root,
                        rank,
                    });
                    continue;
                }
                entries.push(Entry::FloatingTab(id));
                let first = items.len() == start;
                items.push(card_vars(folder_row(scope).at(entries.len() - 1), first));
            }
            close_card(&mut items, start);
        }
        // The worktree cards' folders: `Entry::Worktree`'s `path` is a place here.
        let mut wt_paths: Vec<PathBuf> = vec![];
        for i in 0..self.slots.len() {
            if main_of[i].is_some() {
                continue;
            }
            if i == self.active {
                active_row = items.len();
            }
            // The floating workspace, when shown, is what is active here.
            let shown = i == self.active && !floating_shown;
            let main_ws = self.slots[i].ws.clone();
            let open = !self.collapsed.contains(&main_ws.entity_id());
            let ws = main_ws.read(cx);
            // The folder's agents, but those that work in a worktree below
            // it: they show on that worktree's card.
            let mut own = vec![];
            let mut cards: Vec<WorktreeCard> = vec![];
            for tab in ws.sidebar_tabs(shown, cx) {
                match ws.tab_worktree(tab.0) {
                    Some(w) => WorktreeCard::of(&mut cards, w).tabs.push((i, tab)),
                    None => own.push(tab),
                }
            }
            // Every worktree below it, open here or not; and those open
            // here with its repository's group, with their agents.
            for b in ws.worktrees_below() {
                WorktreeCard::of(&mut cards, &b.path);
            }
            for k in (0..self.slots.len()).filter(|k| main_of[*k] == Some(i)) {
                let card = WorktreeCard::of(&mut cards, &roots[k]);
                card.slot = Some(k);
                card.tabs
                    .extend(self.slots[k].ws.read(cx).sidebar_tabs(k == self.active && !floating_shown, cx).into_iter().map(|t| (k, t)));
            }
            for card in &mut cards {
                card.tag = crate::workspace::worktree_tag(&roots[i], &card.path);
            }
            cards.sort_by(|a, b| a.tag.cmp(&b.tag));
            let own_states: Vec<ActivityStatus> = own.iter().map(|(_, _, s)| *s).collect();
            let all: Vec<ActivityStatus> =
                own_states.iter().copied().chain(cards.iter().flat_map(|c| c.tabs.iter().map(|(_, (_, _, s))| *s))).collect();
            working |= all.contains(&ActivityStatus::Working);
            let name = ws.name();
            // A worktree whose repository isn't open here: a worktree card,
            // named after its repository.
            let orphan = ws.worktree().map(|(main, _)| main.to_owned());
            let folder_path = roots[i].clone();
            let folder_hidden = self.hidden.contains(&folder_path);
            pick_rows.push(PickRow {
                path: folder_path.clone(),
                name: match &orphan {
                    Some(main) => main.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    None => name.to_string(),
                },
                tag: orphan.as_ref().map(|_| name.to_string()),
                parent: None,
                slot: Some(i),
                states: all.clone(),
            });
            // Hidden by the user (see `shows`).
            let head = shows(folder_hidden, i == self.active && !threads, blocked(&own_states));
            if let Some(hidden_tag) = head {
                let start = items.len();
                let folder = template::Scope::new(format!("side-ws-{}", main_ws.entity_id().as_u64()))
                    .var("folder", true)
                    .var("active", shown)
                    .var("open", open)
                    .var("buttons", true)
                    .var("close_key", close_key.clone())
                    .var("hidden_tag", hidden_tag)
                    .var("new_worktree", ws.makes_worktrees());
                let folder = match &orphan {
                    Some(main) => folder
                        .var("name", main.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
                        .var("wt_name", name.clone())
                        .var("worktree", true),
                    None => folder.var("name", name.clone()),
                };
                // As its threads' cards show it (the Threads view).
                let folder = folder.var("project_text", crate::workspace::project_color(&name, cx.theme().is_dark()));
                entries.push(Entry::Folder(i));
                items.push(card_vars(folder.at(entries.len() - 1), true));
                if open || threads {
                    for (id, scope, status) in own {
                        if let Some(tip) = scope.text_var("tip") {
                            tips.insert(id, tip);
                        }
                        if threads {
                            let (project, worktree) = match &orphan {
                                Some(main) => {
                                    (main.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), Some(name.clone()))
                                },
                                None => (name.clone(), None),
                            };
                            let pinned = ws.is_pinned(id);
                            let settled = ws.is_settled(id, cx) && status != ActivityStatus::Working;
                            let (entry, idle, root) = (Entry::Tab(i, id), ws.idle_for(id), folder_path.clone());
                            let (snoozed, woke, rank) = (ws.snoozed_until(id), ws.woke(id), ws.rank(id));
                            thread_rows.push(Thread {
                                entry,
                                scope,
                                project,
                                worktree,
                                pinned,
                                settled,
                                snoozed,
                                woke,
                                status,
                                idle,
                                root,
                                rank,
                            });
                            continue;
                        }
                        entries.push(Entry::Tab(i, id));
                        items.push(card_vars(folder_row(scope).at(entries.len() - 1), false));
                    }
                }
                close_card(&mut items, start);
            }
            // Each worktree a card of its own, named after the folder and
            // tagged with the worktree.
            for card in cards {
                let card_states: Vec<ActivityStatus> = card.tabs.iter().map(|(_, (_, _, s))| *s).collect();
                let card_active = card.slot.is_some_and(|k| k == self.active);
                pick_rows.push(PickRow {
                    path: card.path.clone(),
                    name: card.tag.clone(),
                    tag: None,
                    parent: Some(folder_path.clone()),
                    slot: card.slot,
                    states: card_states.clone(),
                });
                let hidden = folder_hidden || self.hidden.contains(&card.path);
                let Some(hidden_tag) = shows(hidden, card_active && !threads, blocked(&card_states)) else { continue };
                if card.slot.is_some_and(|k| k == self.active) {
                    active_row = items.len();
                }
                let open = !self.collapsed_wt.contains(&card.path);
                let removing = self.removing.contains(&card.path);
                let start = items.len();
                let head = template::Scope::new(format!("side-wt-{}", card.path.display()))
                    .var("folder", true)
                    .var("name", name.clone())
                    .var("wt_name", card.tag.clone())
                    .var("worktree", true)
                    .var("project_text", crate::workspace::project_color(&name, cx.theme().is_dark()))
                    .var("active", card.slot.is_some_and(|k| k == self.active) && !floating_shown)
                    .var("open", open)
                    .var("buttons", !removing)
                    .var("hidden_tag", hidden_tag)
                    .var("removing", removing);
                entries.push(Entry::Worktree { main: i, slot: card.slot, path: wt_paths.len() });
                wt_paths.push(card.path.clone());
                items.push(card_vars(head.at(entries.len() - 1), true));
                // Being removed: a line under its name says so.
                if removing {
                    entries.push(Entry::Line);
                    let line = template::Scope::new(format!("side-wt-{}-removing", card.path.display()))
                        .var("removing_line", true)
                        .var("removing", true);
                    items.push(card_vars(line.at(entries.len() - 1), false));
                }
                // Removing it failed: why, under its name.
                if let Some(e) = self.remove_failed.get(&card.path) {
                    entries.push(Entry::Line);
                    let line = template::Scope::new(format!("side-wt-{}-failed", card.path.display()))
                        .var("error", format!("Could not remove: {e}"));
                    items.push(card_vars(line.at(entries.len() - 1), false));
                }
                if open || threads {
                    for (k, (id, scope, status)) in card.tabs {
                        if let Some(tip) = scope.text_var("tip") {
                            tips.insert(id, tip);
                        }
                        if threads {
                            let tab_ws = self.slots.get(k).map(|s| s.ws.read(cx));
                            let pinned = tab_ws.is_some_and(|w| w.is_pinned(id));
                            let settled = tab_ws.is_some_and(|w| w.is_settled(id, cx)) && status != ActivityStatus::Working;
                            let worktree = Some(card.tag.clone());
                            let project = name.clone();
                            let (entry, root) = (Entry::Tab(k, id), card.path.clone());
                            let idle = tab_ws.and_then(|w| w.idle_for(id));
                            let rank = tab_ws.and_then(|w| w.rank(id));
                            let (snoozed, woke) = tab_ws.map_or((None, false), |w| (w.snoozed_until(id), w.woke(id)));
                            thread_rows.push(Thread {
                                entry,
                                scope,
                                project,
                                worktree,
                                pinned,
                                settled,
                                snoozed,
                                woke,
                                status,
                                idle,
                                root,
                                rank,
                            });
                            continue;
                        }
                        entries.push(Entry::Tab(k, id));
                        items.push(card_vars(folder_row(scope).var("removing", removing).at(entries.len() - 1), false));
                    }
                }
                close_card(&mut items, start);
            }
        }
        // Threads view: every agent a card, in place of the folders, in T3
        // Code's sections: Pinned, Active, Snoozed, Settled (each headed, folding),
        // the newest first unless dragged (see `thread_order`), so no card
        // moves by itself; the settled ones by when they were last at work.
        let mut next_wake = u64::MAX;
        let before = if self.drag_drawn { self.rows_drawn() } else { vec![] };
        self.thread_list.clear();
        // Let go elsewhere, or given up.
        if !cx.has_active_drag() || !threads || !find.is_empty() {
            self.thread_drag = None;
        }
        if threads {
            entries.clear();
            items.clear();
            active_row = 0;
            self.thread_hits.clear();
            let mut sections: [Vec<Thread>; 4] = Default::default();
            // Found only by what was said in it: under those found by name.
            let mut said = vec![];
            for t in &mut thread_rows {
                // Where a drop would put it.
                if let Some(d) = self.thread_drag.as_ref().filter(|d| d.id == t.id())
                    && let Some((to, rank)) = d.to
                {
                    (t.pinned, t.settled, t.snoozed, t.rank) = (to == PINNED, to == SETTLED, None, Some(rank));
                }
            }
            thread_rows.sort_by_key(|t| std::cmp::Reverse(t.rank.unwrap_or(u64::MAX)));
            for t in thread_rows {
                next_wake = next_wake.min(t.snoozed.unwrap_or(u64::MAX));
                if !find.is_empty() {
                    let has = |v: &str| tern_chat::search::fold(v).contains(&find);
                    let says = |name: &str| t.scope.text_var(name).is_some_and(|v| has(&v));
                    // One flat list, as T3 Code's.
                    if has(&t.project) || says("label") {
                        self.thread_search.named(t.id());
                        sections[1].push(t);
                    } else if self.thread_search.found(t.id()).is_some() || says("say") {
                        said.push(t);
                    }
                    continue;
                }
                let at = if t.snoozed.is_some() {
                    2
                } else if t.settled {
                    3
                } else if t.pinned {
                    0
                } else {
                    1
                };
                sections[at].push(t);
            }
            sections[1].append(&mut said);
            let (dark, now) = (cx.theme().is_dark(), crate::workspace::now_secs());
            // T3 Code heads Pinned, Snoozed and Settled; Active only under Pinned.
            // While a thread is dragged, the sections it can go to show empty too.
            let dragged = self.thread_drag.as_ref().map(|d| (d.id, d.over, d.pinned_any));
            let pinned_any = !sections[0].is_empty() || dragged.is_some_and(|(_, _, any)| any);
            let headed_at = |at: usize| at != 1 || pinned_any;
            sections[SETTLED as usize].sort_by_key(|t| t.idle.unwrap_or(Duration::MAX));
            for (at, mut rows) in sections.into_iter().enumerate() {
                let takes = match at as u8 {
                    PINNED | ACTIVE => pinned_any,
                    at => at == SETTLED,
                };
                if rows.is_empty() && !(dragged.is_some() && takes) {
                    continue;
                }
                // A search looks in the folded ones too.
                let open = !find.is_empty() || !self.closed_sections.contains(&(at as u8));
                let headed = headed_at(at);
                if headed {
                    entries.push(Entry::Section(at as u8));
                    self.thread_list.push(ThreadRow { row: Row::Section(at as u8), tab: None });
                    items.push(
                        template::Scope::new(format!("agents-section-{at}"))
                            .var("section", true)
                            .var("section_name", SECTIONS[at])
                            .var("count", rows.len().to_string())
                            .var("open", open)
                            .var("card_first", at > 0 && entries.len() > 1)
                            .at(entries.len() - 1),
                    );
                }
                if !open && headed {
                    // Folded, it still opens the gap.
                    rows.retain(|t| dragged.is_some_and(|(id, ..)| id == t.id()));
                }
                for t in rows {
                    entries.push(t.entry);
                    self.thread_list.push(ThreadRow { row: Row::Thread(t.rank), tab: Some((t.slot(), t.id())) });
                    let id = t.id();
                    let mut hit = false;
                    if !find.is_empty() {
                        hit = self.thread_hits.len() == self.thread_hit;
                        self.thread_hits.push((t.slot(), t.id()));
                    }
                    let found = self.thread_search.found(t.id()).filter(|_| !find.is_empty()).cloned();
                    let scope = match t.idle {
                        Some(idle) => t.scope.var("time", crate::agents::ago_label(idle)),
                        None => t.scope,
                    };
                    // A worktree's card is tagged with its name; a folder's with its branch.
                    let branch = t.worktree.or_else(|| self.branch_shown(&t.root)).unwrap_or_default();
                    let scope = match found {
                        Some(f) => scope
                            .var("found", true)
                            .var("found_user", f.user)
                            .var("found_before", f.before)
                            .var("found_hit", f.hit)
                            .var("found_after", f.after),
                        None => scope,
                    };
                    let scope = scope
                        .var("hit", hit)
                        .var("thread", true)
                        .var("project_text", crate::workspace::project_color(&t.project, dark))
                        .var("machine", crate::workspace::machine_name())
                        .var("project", t.project)
                        .var("thread_wt", branch)
                        .var("pinned", t.pinned)
                        .var("settled", t.settled)
                        .var("snoozed", t.snoozed.is_some())
                        .var("wakes", t.snoozed.map(|until| crate::snooze::wake_label(until, now)).unwrap_or_default())
                        .var("woke", t.woke)
                        .var("can_snooze", t.status != ActivityStatus::Blocked)
                        .at(entries.len() - 1);
                    // The pointer has the card: here is its gap.
                    if let Some(d) = self.thread_drag.as_mut().filter(|d| d.id == id) {
                        d.card = scope.values("thread-card");
                    }
                    items.push(scope.var("dragged", dragged.is_some_and(|(d, over, _)| d == id && over)));
                }
            }
        }
        // Only Search's hits: they don't move.
        if !find.is_empty() {
            self.thread_list.clear();
        }
        if !find.is_empty() && items.is_empty() && !self.thread_search.pending() {
            entries.push(Entry::Line);
            items.push(template::Scope::new("agents-no-match").var("no_match", true).at(0));
        }
        // The rows make way for the dragged card, and close up behind it.
        let now = Instant::now();
        let keys: Vec<Key> = self.thread_list.iter().filter_map(ThreadRow::key).collect();
        self.slides.go(&before, &keys, self.dropped.take(), now);
        self.drag_drawn = self.thread_drag.is_some();
        self.slid = keys.iter().map(|k| self.slides.offset(*k, now)).collect();
        let slid = self.slid.clone();
        // The list's first group needs no space above it.
        if !threads && !items.is_empty() {
            let first = items.remove(0);
            items.insert(0, first.var("card_first", false));
        }
        if self.revealed.replace(self.active) != Some(self.active) {
            self.tab_scroll.scroll_to_item(active_row);
        }
        // Working times count seconds; ended turns' ages, minutes.
        if self._tick.as_ref().is_none_or(|(fast, _)| working && !fast) {
            // A snoozed thread is back as its time comes.
            let to_wake = next_wake.saturating_sub(crate::workspace::now_secs()).max(1);
            let wait = Duration::from_secs(if working { 1 } else { to_wake.min(30) });
            self._tick = Some((
                working,
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| {
                        this._tick = None;
                        if let Some(ws) = this.active_ws() {
                            ws.update(cx, |w, cx| w.see_woken(cx));
                        }
                        cx.notify();
                    });
                }),
            ));
        }
        let home = floating_ws.as_ref().map(|w| home_name(w, cx)).unwrap_or_else(|| "~".into());
        self.pick_rows = pick_rows;
        let (filtering, dark) = (self.filtering(), cx.theme().is_dark());
        let picked: Vec<String> = self.folders_shown().iter().map(|r| r.name.clone()).collect();
        let alert = self.pick_rows.iter().any(|r| self.row_hidden(r) && blocked(&r.states));
        let buttons = template::Scope::new("agents.header.buttons")
            .var("home", home)
            .slot("field", Input::new(&self.thread_query).appearance(false).small().cleanable(true))
            .var("new_thread_key", crate::platform::shortcut("⌘N").to_string())
            .var("filtering", filtering)
            .var("picked", picked.join(", "))
            .var("pick_alert", alert);
        // The close button hides the panel in the workspace it shows.
        let active = self.active_ws().map(|w| w.downgrade());
        let me_header = cx.entity().downgrade();
        let search_buttons = buttons;
        let (can_back, can_forward) = (self.visit_to(-1, cx).is_some(), self.visit_to(1, cx).is_some());
        let header = crate::dock::panel_header(
            "agents",
            "agents.header",
            "Tern",
            None,
            template::Scope::new("agents.header.buttons").var("title", "Tern").var("can_back", can_back).var("can_forward", can_forward),
            &mut |name, _, f| match (name, f) {
                (name @ ("back" | "forward"), Framed::Button(b)) => {
                    let by = if name == "back" { -1 } else { 1 };
                    b.on_click(on_main(&me_header, move |this, _: &ClickEvent, window, cx| this.go(by, window, cx))).into_any_element()
                },
                ("close", Framed::Button(b)) => {
                    let ws = active.clone();
                    b.on_click(move |_, window, cx| {
                        let _ = ws.as_ref().map(|w| w.update(cx, |w, cx| w.toggle_agents(&ToggleAgents, window, cx)));
                    })
                    .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        // Under the title: T3 Code's search row (Search, Projects, New thread).
        let search = template::render(
            "agents.search",
            search_buttons,
            &mut |name, _, f| match (name, f) {
                ("search_box", Framed::Box(d)) => {
                    let query = self.thread_query.clone();
                    d.id("agents-search")
                        .capture_action(move |_: &gpui_kit::component::input::Escape, window, cx| {
                            if !query.read(cx).value().is_empty() {
                                query.update(cx, |q, cx| q.set_value("", window, cx));
                                cx.stop_propagation();
                            }
                        })
                        .capture_action(on_main(&me_header, |this, _: &gpui_kit::component::input::MoveUp, _, cx| this.step_hit(-1, cx)))
                        .capture_action(on_main(&me_header, |this, _: &gpui_kit::component::input::MoveDown, _, cx| this.step_hit(1, cx)))
                        .into_any_element()
                },
                ("pick", Framed::Button(b)) => {
                    let me = me_header.clone();
                    // Filtered: the projects shown stacked like avatars, in place of
                    // the folder: three marks at most, then +N for the rest. Each is
                    // opaque and ringed in the panel's color, so the one over it
                    // reads apart.
                    let b = if filtering {
                        const SHOWN: usize = 3;
                        let panel = crate::style::el("agents", cx).color("background");
                        let shown = if picked.len() > SHOWN { SHOWN - 1 } else { picked.len() };
                        let mut marks: Vec<template::Scope> = picked
                            .iter()
                            .take(shown)
                            .map(|name| {
                                let color = crate::workspace::project_color(name, dark);
                                template::Scope::default()
                                    .var("mark", crate::workspace::monogram(name))
                                    .var("project_bg", panel.blend(color.opacity(0.3)))
                                    .var("project_text", color)
                            })
                            .collect();
                        let more = picked.len() - shown;
                        if more > 0 {
                            marks.push(
                                template::Scope::default()
                                    .var("mark", format!("+{more}"))
                                    .var("project_bg", cx.theme().muted)
                                    .var("project_text", cx.theme().muted_foreground),
                            );
                        }
                        let scope = template::Scope::new("agents.pick.marks").list("marks", marks).var("ring", panel);
                        b.child(template::render("agents.pick.marks", scope, &mut |_, _, f| f.into_any_element(), cx))
                    } else {
                        b
                    };
                    Popover::new("agents-pick")
                        .anchor(Anchor::TopLeft)
                        .p(px(4.))
                        .trigger(b)
                        .content(move |_, _, cx| {
                            let pop = cx.entity().downgrade();
                            Self::pick_menu(&me, pop, cx)
                        })
                        .into_any_element()
                },
                ("new_thread", Framed::Button(b)) => b
                    .on_click(on_main(&me_header, |this, e: &ClickEvent, window, cx| {
                        if e.modifiers().shift { this.new_thread_here(window, cx) } else { this.ask_new_chat(None, window, cx) }
                    }))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        // The title bar merged (macOS): the traffic lights sit over the
        // header's left, a space that moves the window as the bar did.
        let header = if title_merged(cx) {
            let inset = crate::style::el("title_bar", cx).px("traffic_inset");
            div()
                .flex()
                .flex_row()
                .items_center()
                .child(div().id("agents-traffic-lights").flex_shrink_0().w(inset).h_full().min_h(px(36.)).on_mouse_down(
                    MouseButton::Left,
                    |ev, window, _| {
                        if ev.click_count == 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    },
                ))
                .child(div().flex_1().min_w_0().child(header))
                .into_any_element()
        } else {
            header
        };
        let header = div().flex().flex_col().child(header).child(search).into_any_element();
        let footer = template::render("agents.footer", template::Scope::new("agents.footer"), &mut |_, _, f| f.into_any_element(), cx);
        let scope = template::Scope::new("agents").slot("header", header).slot("footer", footer).numbered("items", items);
        let me = cx.entity().downgrade();
        let workspaces: Vec<Entity<Workspace>> = self.slots.iter().map(|s| s.ws.clone()).collect();
        let drag: Vec<DraggedWorkspace> =
            self.slots.iter().map(|s| DraggedWorkspace { ws: s.ws.entity_id(), name: s.ws.read(cx).name().into() }).collect();
        let drop_bg = |cx: &App| cx.theme().list_hover;
        // What dragging tab `id`'s row shows under the pointer.
        let ghost_me = me.clone();
        let ghost_of = move |id: EntityId| {
            let me = ghost_me.clone();
            move |name, at, window: &mut Window, cx: &mut App| ThreadGhost::start(&me, id, name, at, window, cx)
        };
        let scroll = self.tab_scroll.clone();
        template::render(
            "agents",
            scope,
            &mut |name, ix, f| match (name, f, ix.and_then(|i| entries.get(i).copied())) {
                ("card", Framed::Box(d), _) if ix.is_some_and(|i| slid.get(i).is_some_and(|off| *off != 0.)) => {
                    d.relative().top(px(slid[ix.unwrap_or(0)])).into_any_element()
                },
                ("panel", Framed::Box(d), _) => d
                    .on_drag_move(on_main(&me, |this, ev: &DragMoveEvent<DraggedTab>, _, cx| {
                        this.drag_thread_to(ev.event.position, ev.bounds, cx);
                    }))
                    .on_drop(on_main(&me, |this, _: &DraggedTab, _, cx| this.drop_thread(cx)))
                    .into_any_element(),
                ("list", Framed::Box(d), _) => d.id("agents-list").overflow_y_scroll().track_scroll(&scroll).into_any_element(),
                ("folder", Framed::Box(d), Some(Entry::Folder(i))) if i < drag.len() => {
                    let start = me.clone();
                    let menu_me = me.clone();
                    d.id(("agents-folder", i))
                        .on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                            if let Some(s) = this.slots.get(i) {
                                this.collapsed.remove(&s.ws.entity_id());
                            }
                            this.activate(i, window, cx);
                        }))
                        .on_drag(drag[i].clone(), move |d, _, _, cx| {
                            let id = d.ws;
                            let _ = start.update(cx, |m, _| m.dragging = Some(id));
                            cx.new(|_| d.clone())
                        })
                        .drag_over::<DraggedWorkspace>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                        .on_drop(on_main(&me, move |this, d: &DraggedWorkspace, window, cx| {
                            this.dragging = None;
                            this.reorder(d.ws, i, window, cx);
                        }))
                        .context_menu(move |menu, window, cx| {
                            let Some(this) = menu_me.upgrade() else { return menu };
                            let this = this.read(cx);
                            let Some(slot) = this.slots.get(i) else { return menu };
                            let (root, single) = (slot.ws.read(cx).root().to_owned(), this.slots.len() < 2);
                            Self::tab_menu(menu, &menu_me, i, root, single, window, cx)
                        })
                        .into_any_element()
                },
                ("folder", Framed::Box(d), Some(Entry::Worktree { main, slot, path })) => {
                    let wt = wt_paths.get(path).cloned().unwrap_or_default();
                    let menu_me = me.clone();
                    let d = d.id(("agents-worktree", path)).on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        if this.removing.contains(&wt) {
                            return;
                        }
                        this.remove_failed.remove(&wt);
                        this.collapsed_wt.remove(&wt);
                        match slot {
                            Some(k) => this.activate(k, window, cx),
                            // Not open: its folder's Changes panel shows it.
                            None => {
                                this.activate(main, window, cx);
                                if let Some(ws) = this.slots.get(main).map(|s| s.ws.clone()) {
                                    ws.update(cx, |w, cx| w.show_changes_of(Some(wt.clone()), window, cx));
                                }
                            },
                        }
                    }));
                    match slot {
                        Some(k) => d
                            .context_menu(move |menu, window, cx| {
                                let Some(this) = menu_me.upgrade() else { return menu };
                                let this = this.read(cx);
                                let Some(slot) = this.slots.get(k) else { return menu };
                                let (root, single) = (slot.ws.read(cx).root().to_owned(), this.slots.len() < 2);
                                Self::tab_menu(menu, &menu_me, k, root, single, window, cx)
                            })
                            .into_any_element(),
                        None => d.into_any_element(),
                    }
                },
                ("toggle", Framed::Box(d), Some(Entry::Worktree { path, .. })) => {
                    let wt = wt_paths.get(path).cloned().unwrap_or_default();
                    d.id(("agents-wt-toggle", path))
                        .on_click(on_main(&me, move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            if !this.collapsed_wt.remove(&wt) {
                                this.collapsed_wt.insert(wt.clone());
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                },
                ("new_tab", Framed::Button(b), Some(Entry::Worktree { slot, path, .. })) => match slot.and_then(|k| workspaces.get(k)) {
                    Some(ws) => NewTabButton::new(b, ws.downgrade(), None).into_any_element(),
                    // Not open: open it, as a folder of its own, with a new
                    // session (the default tab) shown in it.
                    None => {
                        let wt = wt_paths.get(path).cloned().unwrap_or_default();
                        b.on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.add_folder(wt.clone(), window, cx);
                            let Some(ix) = this.slots.iter().position(|s| s.ws.read(cx).root() == wt) else { return };
                            this.activate(ix, window, cx);
                            let ws = this.slots[ix].ws.clone();
                            ws.update(cx, |w, cx| w.new_default_tab(window, cx));
                        }))
                        .into_any_element()
                    },
                },
                ("close", Framed::Button(b), Some(Entry::Worktree { path, .. })) => {
                    let wt = wt_paths.get(path).cloned().unwrap_or_default();
                    b.on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.ask_remove_worktree(wt.clone(), window, cx);
                    }))
                    .into_any_element()
                },
                ("tab", Framed::Box(d), Some(Entry::FloatingTab(id))) => {
                    let d = d.id(("agents-tab", id.as_u64() as usize)).on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        this.show_floating(window, cx);
                        if let Some(ws) = floating::workspace(cx) {
                            ws.update(cx, |w, cx| w.show_tab(id, window, cx));
                        }
                    }));
                    match &floating_ws {
                        Some(ws) => Workspace::sidebar_tab_row(&ws.downgrade(), id, d, ghost_of(id), cx),
                        None => d.into_any_element(),
                    }
                },
                ("close", Framed::Button(b), Some(Entry::FloatingTab(id))) => b
                    .on_click(on_main(&me, move |_, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        if let Some(ws) = floating::workspace(cx) {
                            ws.update(cx, |w, cx| w.request_close_id(id, window, cx));
                        }
                    }))
                    .into_any_element(),
                ("new_worktree", Framed::Button(b), Some(Entry::Folder(i))) => b
                    .on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        if let Some(root) = this.slots.get(i).map(|s| s.ws.read(cx).root().to_owned()) {
                            this.ask_new_worktree(root, window, cx);
                        }
                    }))
                    .into_any_element(),
                ("toggle", Framed::Box(d), Some(Entry::Folder(i))) => d
                    .id(("agents-toggle", i))
                    .on_click(on_main(&me, move |this, _: &ClickEvent, _, cx| {
                        // Don't let the folder's own click activate it.
                        cx.stop_propagation();
                        if let Some(id) = this.slots.get(i).map(|s| s.ws.entity_id())
                            && !this.collapsed.remove(&id)
                        {
                            this.collapsed.insert(id);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                ("new_tab", Framed::Button(b), Some(Entry::Folder(i))) => match workspaces.get(i) {
                    Some(ws) => NewTabButton::new(b, ws.downgrade(), None).into_any_element(),
                    None => b.into_any_element(),
                },
                ("close", Framed::Button(b), Some(Entry::Folder(i))) => b
                    .on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        // Don't let the folder's own click activate it.
                        cx.stop_propagation();
                        this.request_close_folder(i, window, cx);
                    }))
                    .into_any_element(),
                ("tab", Framed::Box(d), Some(Entry::Tab(i, id))) => {
                    let d = d.id(("agents-tab", id.as_u64() as usize)).on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        this.show_thread(Some(i), id, window, cx);
                    }));
                    match workspaces.get(i) {
                        Some(ws) => Workspace::sidebar_tab_row(&ws.downgrade(), id, d, ghost_of(id), cx),
                        None => d.into_any_element(),
                    }
                },
                ("status", Framed::Box(d), Some(Entry::Tab(_, id) | Entry::FloatingTab(id))) => match tips.get(&id).cloned() {
                    Some(tip) => d
                        .id(("agents-status", id.as_u64() as usize))
                        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                        .into_any_element(),
                    None => d.into_any_element(),
                },
                ("close", Framed::Button(b), Some(Entry::Tab(i, id))) => b
                    .on_click(on_main(&me, move |this, _: &ClickEvent, window, cx| {
                        // Don't let the row's own click show it.
                        cx.stop_propagation();
                        if let Some(ws) = this.slots.get(i).map(|s| s.ws.clone()) {
                            ws.update(cx, |w, cx| w.request_close_id(id, window, cx));
                        }
                    }))
                    .into_any_element(),
                ("pin", Framed::Button(b), Some(entry @ (Entry::Tab(_, id) | Entry::FloatingTab(id)))) => b
                    .on_click(on_main(&me, move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let ws = match entry {
                            Entry::Tab(i, _) => this.slots.get(i).map(|s| s.ws.clone()),
                            _ => floating::workspace(cx),
                        };
                        if let Some(ws) = ws {
                            ws.update(cx, |w, cx| w.toggle_pin(id, cx));
                        }
                    }))
                    .into_any_element(),
                ("section", Framed::Box(d), Some(Entry::Section(at))) => d
                    .id(("agents-section", at as usize))
                    .on_click(on_main(&me, move |this, _: &ClickEvent, _, cx| {
                        if !this.closed_sections.remove(&at) {
                            this.closed_sections.insert(at);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                ("snooze", Framed::Button(b), Some(Entry::Tab(i, id))) => match workspaces.get(i) {
                    Some(ws) => Workspace::snooze_button(b, ws.downgrade(), id),
                    None => b.into_any_element(),
                },
                ("snooze", Framed::Button(b), Some(Entry::FloatingTab(id))) => match &floating_ws {
                    Some(ws) => Workspace::snooze_button(b, ws.downgrade(), id),
                    None => b.into_any_element(),
                },
                ("wake", Framed::Button(b), Some(entry @ (Entry::Tab(_, id) | Entry::FloatingTab(id)))) => b
                    .on_click(on_main(&me, move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let ws = match entry {
                            Entry::Tab(i, _) => this.slots.get(i).map(|s| s.ws.clone()),
                            _ => floating::workspace(cx),
                        };
                        if let Some(ws) = ws {
                            ws.update(cx, |w, cx| w.wake(id, cx));
                        }
                    }))
                    .into_any_element(),
                ("settle", Framed::Button(b), Some(entry @ (Entry::Tab(_, id) | Entry::FloatingTab(id)))) => b
                    .on_click(on_main(&me, move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let ws = match entry {
                            Entry::Tab(i, _) => this.slots.get(i).map(|s| s.ws.clone()),
                            _ => floating::workspace(cx),
                        };
                        if let Some(ws) = ws {
                            ws.update(cx, |w, cx| w.toggle_settle(id, cx));
                        }
                    }))
                    .into_any_element(),
                ("end", Framed::Box(d), _) => d
                    .id("agents-end")
                    .drag_over::<DraggedWorkspace>(move |s, _, _, cx| s.bg(drop_bg(cx)))
                    .on_drop(on_main(&me, |this, d: &DraggedWorkspace, window, cx| {
                        this.dragging = None;
                        let last = this.slots.len().saturating_sub(1);
                        this.reorder(d.ws, last, window, cx);
                    }))
                    .into_any_element(),
                (_, f, _) => f.into_any_element(),
            },
            cx,
        )
    }

    /// Right-click menu of workspace `ix`'s folder in the agents panel.
    fn tab_menu(
        menu: PopupMenu,
        me: &WeakEntity<Self>,
        ix: usize,
        root: PathBuf,
        single: bool,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let me_id = me.entity_id();
        let mut others = vec![];
        let mut labels = vec![];
        for (handle, main) in windows(cx).into_iter().filter(|(_, m)| m.entity_id() != me_id) {
            let names: Vec<String> = main.read(cx).slots.iter().map(|s| s.ws.read(cx).name()).collect();
            labels
                .push(template::Scope::default().var("label", if names.is_empty() { "Empty Window".to_owned() } else { names.join(", ") }));
            others.push(handle);
        }
        // Worktrees: of a folder in a git repository, and of one.
        let worktree = tern_fs::root_worktree::owner(&root).is_some();
        let git = worktree || tern_fs::git::repo_for(&root).is_some() || tern_fs::root_worktree::is_root(&root);
        let me = me.clone();
        let items: template::MenuItems = Rc::new(move |name, entry| {
            type Handler = Box<dyn Fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>)>;
            let f: Handler = match name {
                "close" => Box::new(move |this, window, cx| this.request_close(ix, window, cx)),
                "close_others" => Box::new(move |this, window, cx| this.request_close_others(ix, window, cx)),
                "move_new_window" => Box::new(move |this, window, cx| this.detach(ix, None, window, cx)),
                "move_to_window" => {
                    let handle = *others.get(entry?)?;
                    Box::new(move |this, window, cx| this.move_to(ix, handle, window, cx))
                },
                "copy_path" => {
                    let root = root.clone();
                    return Some(Rc::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(root.display().to_string()))));
                },
                "reveal" => {
                    let root = root.clone();
                    return Some(Rc::new(move |_, _, cx| cx.reveal_path(&root)));
                },
                "project_settings" => {
                    let root = root.clone();
                    return Some(Rc::new(move |_, _, cx| crate::settings_window::open_project(root.clone(), cx)));
                },
                "new_worktree" => {
                    let root = root.clone();
                    Box::new(move |this, window, cx| this.ask_new_worktree(root.clone(), window, cx))
                },
                "remove_worktree" => {
                    let root = root.clone();
                    Box::new(move |this, window, cx| this.ask_remove_worktree(root.clone(), window, cx))
                },
                _ => return None,
            };
            let me = me.clone();
            Some(Rc::new(move |_, window, cx| {
                let _ = me.update(cx, |this, cx| f(this, window, cx));
            }))
        });
        let scope = template::Scope::new("workspace-menu")
            .var("single", single)
            .var("reveal", crate::platform::REVEAL)
            .var("git", git)
            .var("worktree", worktree)
            .list("windows", labels);
        template::menu("menu.workspace_tab", scope, menu, items, window, cx)
    }

    /// Where the new chat dialog can start one: the floating workspace's
    /// folder (no path), each open folder, then the recent ones not open.
    fn session_rows(&self, cx: &App) -> Vec<SessionRow> {
        let git = |p: &Path| tern_fs::git::repo_for(p).is_some() || tern_fs::root_worktree::is_root(p);
        let mut rows = vec![];
        if let Some(fws) = floating::workspace(cx) {
            rows.push(SessionRow { path: None, name: home_name(&fws, cx), detail: "Home".into(), open: true, git: false, branch: None });
        }
        let roots: Vec<PathBuf> = self.slots.iter().map(|s| s.ws.read(cx).root().to_owned()).collect();
        for (s, root) in self.slots.iter().zip(&roots) {
            // A worktree is picked in its project's Worktree field.
            let (project, worktree) = new_chat::project_of(root.clone());
            if worktree.is_some() {
                if !roots.contains(&project) && !rows.iter().any(|r: &SessionRow| r.path.as_ref() == Some(&project)) {
                    rows.push(SessionRow::closed(project));
                }
                continue;
            }
            rows.push(SessionRow {
                path: Some(root.clone()),
                name: s.ws.read(cx).name(),
                detail: crate::dirs::tilde(root),
                open: true,
                git: git(root),
                branch: tern_fs::worktree::branch_of(root),
            });
        }
        for p in window_state::recent_folders().into_iter().filter(|p| !roots.contains(p) && p.is_dir()) {
            if !rows.iter().any(|r| r.path.as_ref() == Some(&p)) && tern_fs::root_worktree::owner(&p).is_none() {
                rows.push(SessionRow::closed(p));
            }
        }
        rows
    }

    /// The new chat dialog (⌘N): where it begins, and with which agent and
    /// model: `agent`'s, else as the last one.
    fn ask_new_chat(&mut self, agent: Option<tern_agent::AgentId>, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let rows = self.session_rows(cx);
        // The shown folder, else home.
        let shown = self.active_ws().map(|w| w.read(cx).root().to_owned()).filter(|_| floating::shown_here(self.handle, cx).is_none());
        // The project the panel is filtered to, when it is one.
        let filtered = match &self.folders_shown()[..] {
            [only] if self.filtering() => Some(only.path.clone()),
            _ => None,
        };
        let (at, worktree) = filtered.or(shown).map(new_chat::project_of).unzip();
        let picked = rows.iter().position(|r| r.path.is_some() && r.path == at).unwrap_or(0);
        let view = cx.new(|cx| NewChat::new(rows, picked, worktree.flatten().as_deref(), window, cx));
        if let Some(agent) = agent {
            view.update(cx, |v, cx| v.take_agent(Some(agent), cx));
        }
        self._new_chat = Some(cx.subscribe_in(&view, window, |this, _, begin: &Begin, window, cx| {
            this._new_chat = None;
            window.close_dialog(cx);
            this.begin_chat(begin.clone(), window, cx);
        }));
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                view.read(cx).focus_handle(cx).focus(window, cx);
            }
            let (body, footer) = (view.clone(), NewChat::footer(&view, cx));
            let width = crate::style::el("new_session.dialog", cx).px("width");
            dialog.w(width).title("New Chat").footer(footer).content(move |c, _, _| c.child(body.clone()))
        });
    }

    /// Begin what the new chat dialog asked for: in the floating workspace,
    /// or in a folder (opened when it isn't), or in a worktree of it there
    /// is or a new one.
    fn begin_chat(&mut self, begin: Begin, window: &mut Window, cx: &mut Context<Self>) {
        let Begin { root, place, launch } = begin;
        let Some(root) = root else {
            self.show_floating(window, cx);
            if let Some(ws) = floating::workspace(cx) {
                ws.update(cx, |w, cx| w.launch(launch, window, cx));
            }
            return;
        };
        match place {
            Place::New { name, repos } => self.make_worktree_then(root, name, repos, Some(launch), window, cx),
            Place::Existing(path) => {
                self.open_folder(path.clone(), window, cx);
                self.launch_in(&path, launch, window, cx);
            },
            Place::Folder => {
                self.open_folder(root.clone(), window, cx);
                self.launch_in(&root, launch, window, cx);
            },
        }
    }

    /// `launch` in the workspace of folder `root`, shown.
    fn launch_in(&mut self, root: &Path, launch: Launch, window: &mut Window, cx: &mut Context<Self>) {
        let root = dunce::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        let Some(ix) = self.slots.iter().position(|s| s.ws.read(cx).root() == root) else { return };
        self.hide_floating(window, cx);
        self.activate(ix, window, cx);
        let ws = self.slots[ix].ws.clone();
        ws.update(cx, |w, cx| w.launch(launch, window, cx));
    }

    /// Ask for the name of a new worktree of the repository `root` is in
    /// (template `dialog.worktree`), then make it and show it.
    fn ask_new_worktree(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // A root (no repository, repositories below it): which of them, all
        // checked unless there are too many.
        let mut repos =
            self.slots.iter().find(|s| s.ws.read(cx).root() == root).map(|s| s.ws.read(cx).repos_below().to_vec()).unwrap_or_default();
        if repos.is_empty() && tern_fs::git::repo_for(&root).is_none() && tern_fs::root_worktree::is_root(&root) {
            repos = tern_fs::root_worktree::repos_of(&root);
        }
        let all = repos.len() <= tern_fs::root_worktree::MAX_DEFAULT_REPOS;
        let chosen: Rc<RefCell<Vec<(PathBuf, bool)>>> = Rc::new(RefCell::new(repos.into_iter().map(|p| (p, all)).collect()));
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("a name, or none for a made-up one"));
        let made = Rc::new({
            let chosen = chosen.clone();
            move |this: &mut Self, name: String, window: &mut Window, cx: &mut Context<Self>| {
                let chosen = chosen.borrow();
                let repos = (!chosen.is_empty())
                    .then(|| chosen.iter().filter(|(_, on)| *on).map(|(p, _)| p.to_string_lossy().into_owned()).collect::<Vec<_>>());
                if repos.as_ref().is_some_and(Vec::is_empty) {
                    return window.push_notification("Check at least one repository.", cx);
                }
                this._worktree_input = None;
                window.close_dialog(cx);
                this.make_worktree(root.clone(), name, repos, window, cx);
            }
        });
        let on_enter = made.clone();
        self._worktree_input = Some(cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                on_enter(this, input.read(cx).value().to_string(), window, cx);
            }
        }));
        let me = cx.entity().downgrade();
        let first = Cell::new(true);
        let note = if chosen.borrow().is_empty() {
            format!("Made in {}/NAME in the repository, on a new branch tern/NAME.", tern_fs::worktree::DIR)
        } else {
            format!(
                "Made in {}/NAME in this folder: a worktree of each repository checked, at its place, all on a new branch \
tern/NAME, and links to the folder's other files.",
                tern_fs::worktree::DIR
            )
        };
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let field = input.clone();
            let footer = template::render(
                "dialog.worktree.footer",
                template::Scope::new("worktree"),
                &mut |n, _, f| match (n, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let (input, me, made) = (input.clone(), me.clone(), made.clone());
                        b.on_click(move |_, window, cx| {
                            let name = input.read(cx).value().to_string();
                            let _ = me.update(cx, |this, cx| made(this, name, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            let (note, chosen) = (note.clone(), chosen.clone());
            dialog.w(crate::style::dialog_width(false, cx)).title("New Worktree").footer(footer).content(move |c, _, cx| {
                let items = chosen
                    .borrow()
                    .iter()
                    .enumerate()
                    .map(|(i, (p, on))| {
                        template::Scope::new(format!("wt-repo-{i}")).var("name", p.display().to_string()).var("checked", *on)
                    })
                    .collect();
                let scope = template::Scope::new("worktree")
                    .slot("field", Input::new(&field))
                    .var("note", note.clone())
                    .var("repo_count", chosen.borrow().len())
                    .list("repos", items);
                let chosen = chosen.clone();
                c.child(template::render(
                    "dialog.worktree",
                    scope,
                    &mut |n, ix, f| match (n, f, ix) {
                        ("repo", Framed::Box(d), Some(i)) => {
                            let chosen = chosen.clone();
                            d.id(("wt-repo", i))
                                .cursor_pointer()
                                .on_click(move |_, window, _| {
                                    if let Some((_, on)) = chosen.borrow_mut().get_mut(i) {
                                        *on = !*on;
                                    }
                                    window.refresh();
                                })
                                .into_any_element()
                        },
                        (_, f, _) => f.into_any_element(),
                    },
                    cx,
                ))
            })
        });
    }

    /// Make a worktree named `name` of the repository `root` is in, away
    /// from the window (git checks out every file), then show it here.
    fn make_worktree(&mut self, root: PathBuf, name: String, repos: Option<Vec<String>>, window: &mut Window, cx: &mut Context<Self>) {
        self.make_worktree_then(root, name, repos, None, window, cx);
    }

    /// `make_worktree`, then `then` in the new worktree.
    fn make_worktree_then(
        &mut self,
        root: PathBuf,
        name: String,
        repos: Option<Vec<String>>,
        then: Option<Launch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim().to_owned();
        let task = cx.background_spawn(async move {
            let name = (!name.is_empty()).then_some(name.as_str());
            match repos {
                // A root worktree, of the repositories checked.
                Some(repos) => crate::worktrees::make_root(&root, name, Some(&repos), None, None).map(|m| m.rw.path),
                None => crate::worktrees::make(&root, name, None, None).map(|m| m.path),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let made = task.await;
            // Every window's cards, read outside any of them being updated.
            let _ = cx.update(|_, cx| refresh_worktrees(cx));
            let _ = this.update_in(cx, |this, window, cx| match made {
                Ok(path) => {
                    this.open_folder(path.clone(), window, cx);
                    if let Some(launch) = then.clone() {
                        this.launch_in(&path, launch, window, cx);
                    }
                    this.offer_setup(path, window, cx);
                },
                Err(e) => window.push_notification(format!("Could not make the worktree: {e}"), cx),
            });
        })
        .detach();
    }

    /// Run the setup the repository of new worktree `root` names, as its
    /// service: at once when the user approved the repository's scripts as
    /// they are, else after asking them (see `worktrees`).
    fn offer_setup(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        use crate::worktrees::{SETUP_FILE, Scripts, approve, approved, run_setup, scripts_of};
        // Each repository's worktree in it: one for a repository's worktree,
        // one a repository for a root worktree.
        let targets: Vec<(String, PathBuf, PathBuf)> = match tern_fs::root_worktree::of(&root) {
            Some(rw) => rw.repos.iter().map(|(rel, _)| (rel.display().to_string(), rw.root.join(rel), rw.path.join(rel))).collect(),
            None => match tern_fs::worktree::linked(&root) {
                Some((main, _)) => vec![(String::new(), main, root.clone())],
                None => return,
            },
        };
        let mut asked: Vec<(String, Scripts, PathBuf)> = vec![];
        for (label, main, path) in targets {
            let scripts = match scripts_of(&main) {
                Ok(Some(scripts)) => scripts,
                Ok(None) => continue,
                Err(e) => {
                    window.push_notification(format!("The worktree's scripts are not run: {e}"), cx);
                    continue;
                },
            };
            if approved(&scripts) {
                run_one(&scripts, &path, window, cx);
            } else {
                asked.push((label, scripts, path));
            }
        }
        fn run_one(scripts: &Scripts, path: &Path, window: &mut Window, cx: &mut App) {
            if let Some(command) = &scripts.setup
                && let Err(e) = run_setup(path, command)
            {
                window.push_notification(format!("Could not start the worktree's setup: {e}"), cx);
            }
        }
        if asked.is_empty() {
            return;
        }
        let described: Vec<String> =
            asked.iter().map(|(label, s, _)| if label.is_empty() { s.describe() } else { format!("{label}:\n{}", s.describe()) }).collect();
        let whose = if asked.len() == 1 { "the repository's" } else { "each repository's" };
        let detail = format!(
            "{}\n\nFrom {whose} {SETUP_FILE}. Tern runs its setup in each new worktree as its service \"setup\", \
and its archive in a worktree before removing it, from now on without asking, until that file changes. Run them only \
if you trust what the repository runs.",
            described.join("\n\n")
        );
        let title = if asked.len() == 1 { "Run this repository's worktree scripts?" } else { "Run these repositories' worktree scripts?" };
        let answer = window.prompt(PromptLevel::Warning, title, Some(&detail), &["Run", "Don't Run"], cx);
        cx.spawn_in(window, async move |_, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = cx.update(|window, cx| {
                for (_, scripts, path) in &asked {
                    match approve(scripts) {
                        Ok(()) => run_one(scripts, path, window, cx),
                        Err(e) => window.push_notification(format!("Could not keep the approval: {e}"), cx),
                    }
                }
            });
        })
        .detach();
    }

    /// The × of workspace `ix` in the agents panel: a worktree's removes
    /// it, after the user confirms what that loses (`ask_remove_worktree`);
    /// any other folder's closes it.
    fn request_close_folder(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.slots.get(ix).map(|s| s.ws.clone()) else { return };
        if ws.read(cx).worktree().is_some() {
            let root = ws.read(cx).root().to_owned();
            return self.ask_remove_worktree(root, window, cx);
        }
        self.request_close(ix, window, cx);
    }

    /// Worktree `path` is being removed: its card says so.
    fn removing_started(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.remove_failed.remove(&path);
        self.removing.insert(path);
        cx.notify();
    }

    /// Removing worktree `path` ended, `failed` with why when it did:
    /// its card is gone, or back with that.
    fn removing_ended(&mut self, path: &Path, failed: Option<String>, cx: &mut Context<Self>) {
        self.removing.remove(path);
        if let Some(e) = failed {
            self.remove_failed.insert(path.to_owned(), e);
        }
        cx.notify();
    }

    /// Ask whether to remove worktree `root` (saying what that loses), then
    /// close its folder and remove it.
    fn ask_remove_worktree(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if tern_fs::root_worktree::of(&root).is_some() {
            return self.ask_remove_root_worktree(root, window, cx);
        }
        // What it has that removing loses, read away from the window.
        let found = cx.background_spawn({
            let root = root.clone();
            async move {
                let (main, w) = crate::worktrees::find(&root, &root.to_string_lossy())?;
                let changes = if w.prunable { vec![] } else { tern_fs::worktree::changes(&w.path)? };
                Ok::<_, String>((main, w, changes))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let (main, w, changes) = match found.await {
                Ok(found) => found,
                Err(e) => {
                    let _ = this.update_in(cx, |_, window, cx| window.push_notification(e, cx));
                    return;
                },
            };
            let Ok(answer) = this.update_in(cx, |this, window, cx| {
                let jobs: Vec<String> =
                    this.slots.iter().filter(|s| s.ws.read(cx).root() == w.path).flat_map(|s| s.ws.read(cx).running(cx)).collect();
                let mut detail = vec!["Its folder is deleted.".to_owned()];
                if let Some(b) = &w.branch {
                    detail.push(format!("Branch {b} goes too if it is merged; else it is kept."));
                }
                match changes.len() {
                    0 => {},
                    1 => detail.push("Its uncommitted change is lost.".into()),
                    n => detail.push(format!("Its {n} uncommitted changes are lost.")),
                }
                if !jobs.is_empty() {
                    detail.push(format!("Still running there, ended: {}.", jobs.join(", ")));
                }
                let name = w.path.file_name().map_or_else(|| w.path.display().to_string(), |n| n.to_string_lossy().into_owned());
                window.prompt(PromptLevel::Warning, &format!("Remove worktree {name}?"), Some(&detail.join(" ")), &["Remove", "Cancel"], cx)
            }) else {
                return;
            };
            if answer.await != Ok(0) {
                return;
            }
            let path = w.path.clone();
            let _ = this.update_in(cx, |this, window, cx| {
                this.removing_started(path.clone(), cx);
                if let Some(ix) = this.slots.iter().position(|s| s.ws.read(cx).root() == w.path) {
                    this.close(ix, window, cx);
                }
            });
            let force = !changes.is_empty();
            let removed = cx.background_spawn(async move { crate::worktrees::remove(&main, &w, force) }).await;
            // Every window's cards, read outside any of them being updated.
            let _ = cx.update(|_, cx| refresh_worktrees(cx));
            let _ = this.update_in(cx, |this, window, cx| {
                let failed = removed.as_ref().err().cloned();
                this.removing_ended(&path, failed, cx);
                match removed {
                    Ok(done) => window.push_notification(done, cx),
                    Err(e) => window.push_notification(format!("Could not remove the worktree: {e}"), cx),
                }
            });
        })
        .detach();
    }

    /// [`Self::ask_remove_worktree`] for root worktree `root`: what each of
    /// its repositories loses, and its own files.
    fn ask_remove_root_worktree(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let found = cx.background_spawn({
            let root = root.clone();
            async move {
                let rw = tern_fs::root_worktree::of(&root).ok_or_else(|| format!("{} is no worktree any more", root.display()))?;
                let changes = crate::worktrees::root_changes(&rw)?;
                Ok::<_, String>((rw, changes))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let (rw, changes) = match found.await {
                Ok(found) => found,
                Err(e) => {
                    let _ = this.update_in(cx, |_, window, cx| window.push_notification(e, cx));
                    return;
                },
            };
            let Ok(answer) = this.update_in(cx, |this, window, cx| {
                let jobs: Vec<String> =
                    this.slots.iter().filter(|s| s.ws.read(cx).root() == rw.path).flat_map(|s| s.ws.read(cx).running(cx)).collect();
                let repos: Vec<String> = rw.repos.iter().map(|(p, _)| p.display().to_string()).collect();
                let mut detail = vec![format!("Its folder is deleted, with the worktrees of {}.", repos.join(", "))];
                if let Some(b) = rw.branch() {
                    detail.push(format!("Branch {b} goes too where it is merged; else it is kept."));
                }
                if !changes.is_empty() {
                    let shown: Vec<&str> = changes.iter().take(6).map(String::as_str).collect();
                    let more = if changes.len() > 6 { format!(", and {} more", changes.len() - 6) } else { String::new() };
                    detail.push(format!("Lost, not committed: {}{more}.", shown.join("; ")));
                }
                if !jobs.is_empty() {
                    detail.push(format!("Still running there, ended: {}.", jobs.join(", ")));
                }
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Remove worktree {}?", rw.name()),
                    Some(&detail.join(" ")),
                    &["Remove", "Cancel"],
                    cx,
                )
            }) else {
                return;
            };
            if answer.await != Ok(0) {
                return;
            }
            let path = rw.path.clone();
            let _ = this.update_in(cx, |this, window, cx| {
                this.removing_started(path.clone(), cx);
                if let Some(ix) = this.slots.iter().position(|s| s.ws.read(cx).root() == rw.path) {
                    this.close(ix, window, cx);
                }
            });
            let force = !changes.is_empty();
            let removed = cx.background_spawn(async move { crate::worktrees::remove_root(&rw, force) }).await;
            // Every window's cards, read outside any of them being updated.
            let _ = cx.update(|_, cx| refresh_worktrees(cx));
            let _ = this.update_in(cx, |this, window, cx| {
                let failed = removed.as_ref().err().cloned();
                this.removing_ended(&path, failed, cx);
                match removed {
                    Ok(done) => window.push_notification(done, cx),
                    Err(e) => window.push_notification(format!("Could not remove the worktree: {e}"), cx),
                }
            });
        })
        .detach();
    }

    /// The page of a window with no workspace (`welcome`).
    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let shortcut = |k| crate::platform::shortcut(k).to_string();
        let recent = window_state::recent_folders();
        let items = recent
            .iter()
            .enumerate()
            .map(|(i, path)| {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
                template::Scope::new(format!("recent-{i}")).var("name", name).var("path", crate::dirs::tilde(path))
            })
            .collect();
        let scope = template::Scope::new("welcome")
            .var("recents", recent.len())
            .var("open_key", shortcut("⌘O"))
            .var("new_window_key", shortcut("⌘⇧N"))
            .var("close_key", shortcut("⌘⇧W"))
            .var("switch_key", shortcut("⌘⌥← ⌘⌥→"))
            .list("recent", items);
        let me = cx.entity().downgrade();
        template::render(
            "welcome",
            scope,
            &mut |name, ix, f| match (name, f, ix.and_then(|i| Some((i, recent.get(i)?)))) {
                ("open", Framed::Button(b), _) => {
                    b.on_click(|_, window, cx| window.dispatch_action(Box::new(OpenFolder), cx)).into_any_element()
                },
                ("recent", Framed::Box(d), Some((i, path))) => {
                    let path = path.clone();
                    d.id(("recent", i))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this, _: &ClickEvent, window, cx| this.open_folder(path.clone(), window, cx)))
                        .into_any_element()
                },
                (_, f, _) => f.into_any_element(),
            },
            cx,
        )
    }

    /// Window-level control commands, else the active workspace's (see `control`).
    #[cfg(debug_assertions)]
    fn control_query(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) -> String {
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or_default();
        let mut num = || parts.next().and_then(|s| s.parse::<f32>().ok());
        let names: Vec<String> = self.slots.iter().map(|s| s.ws.read(cx).name()).collect();
        let workspaces = format!("workspaces={names:?} active_ws={}", self.active);
        let floating_ws = floating::shown_here(self.handle, cx);
        let floating_state = match (&floating_ws, floating::workspace(cx)) {
            (Some(_), _) => "shown",
            (None, Some(_)) => "off",
            (None, None) => "none",
        };
        match cmd {
            "ws" => workspaces,
            "floating" => {
                self.toggle_floating(window, cx);
                "ok".into()
            },
            // While it shows, the rest goes to the floating workspace.
            _ if let Some(ws) = floating_ws.filter(|_| !cmd.starts_with("ws")) => {
                let out = ws.update(cx, |w, cx| w.control_query(line, window, cx));
                if cmd == "state" { format!("floating={floating_state} {workspaces} {out}") } else { out }
            },
            "ws-open" => {
                let path = line["ws-open".len()..].trim();
                self.open_folder(PathBuf::from(path), window, cx);
                "ok".into()
            },
            "ws-close" => {
                let ix = num().map_or(self.active, |n| n as usize);
                self.close(ix, window, cx);
                "ok".into()
            },
            "ws-activate" => {
                let Some(ix) = num() else { return "error: ws-activate N".into() };
                self.activate(ix as usize, window, cx);
                "ok".into()
            },
            "ws-detach" => {
                let Some(ix) = num() else { return "error: ws-detach N".into() };
                self.detach(ix as usize, None, window, cx);
                "ok".into()
            },
            "ws-move" => {
                let (Some(ix), Some(w)) = (num(), num()) else { return "error: ws-move N WINDOW".into() };
                match windows(cx).get(w as usize) {
                    Some((h, _)) => {
                        let h = *h;
                        self.move_to(ix as usize, h, window, cx);
                        "ok".into()
                    },
                    None => "error: no such window".into(),
                }
            },
            "ws-reorder" => {
                let (Some(from), Some(to)) = (num(), num()) else { return "error: ws-reorder FROM TO".into() };
                let Some(id) = self.slots.get(from as usize).map(|s| s.ws.entity_id()) else { return "error: no such workspace".into() };
                self.reorder(id, to as usize, window, cx);
                "ok".into()
            },
            // What dropping a dragged tab at window coordinates X Y does.
            "ws-dropout" => {
                let (Some(ix), Some(x), Some(y)) = (num(), num(), num()) else { return "error: ws-dropout N X Y".into() };
                let Some(id) = self.slots.get(ix as usize).map(|s| s.ws.entity_id()) else { return "error: no such workspace".into() };
                self.drop_outside(id, point(px(x), px(y)), window, cx);
                "ok".into()
            },
            _ => match self.active_ws().cloned() {
                Some(ws) => {
                    let out = ws.update(cx, |w, cx| w.control_query(line, window, cx));
                    if cmd == "state" { format!("floating={floating_state} {workspaces} {out}") } else { out }
                },
                None if cmd == "state" => format!("floating={floating_state} {workspaces} welcome"),
                None => "error: no workspace open".into(),
            },
        }
    }
}

/// Debug control: `windows` lists them; `@N CMD` sends CMD to window N
/// (default: the active window, else the first).
#[cfg(debug_assertions)]
pub fn control(line: &str, cx: &mut App) -> String {
    let all = windows(cx);
    if line.trim() == "windows" {
        let list: Vec<String> = all
            .iter()
            .enumerate()
            .map(|(i, (_, m))| {
                let names: Vec<String> = m.read(cx).slots.iter().map(|s| s.ws.read(cx).name()).collect();
                format!("{i}:{names:?}")
            })
            .collect();
        return list.join(" ");
    }
    let (target, line) = match line.strip_prefix('@').and_then(|r| r.split_once(' ')) {
        Some((n, rest)) => (n.parse::<usize>().ok().and_then(|n| all.get(n)).cloned(), rest.to_owned()),
        None => {
            let active = cx.active_window();
            (all.iter().find(|(h, _)| Some(*h) == active).or(all.first()).cloned(), line.to_owned())
        },
    };
    let Some((handle, main)) = target else { return "error: no such window".into() };
    if line.trim() == "new-window" {
        open_window(Content::Welcome, None, cx);
        return "ok".into();
    }
    // As its close button does once confirmed: its terminals end.
    if line.trim() == "close-window" {
        main.update(cx, |m, _| m.ends_terminals = true);
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        return "ok".into();
    }
    if let Some((id, text)) = line.trim().strip_prefix("settings-args ").and_then(|l| l.split_once(' ')) {
        return crate::settings_window::type_args(id, text, cx);
    }
    if let Some(cmd) = line.trim().strip_prefix("settings-input ") {
        return crate::settings_window::input(cmd, cx);
    }
    if let Some(section) = line.trim().strip_prefix("settings ") {
        return crate::settings_window::show(section.trim(), cx);
    }
    if line.trim() == "restart-background" {
        crate::restart::restart(cx);
        return "ok".into();
    }
    // Inject input outside any entity update, so handlers can update views.
    handle
        .update(cx, |_, window, cx| match crate::control::input(&line, window, cx) {
            Some(out) => out,
            None => main.update(cx, |m, cx| m.control_query(&line, window, cx)),
        })
        .unwrap_or_else(|_| "error: window closed".into())
}

impl MainWindow {
    /// The title bar, drawn by the window itself (as in T3 Code): the title,
    /// what is wrong with the background terminals or the settings, then the buttons of the workspace's panels docked on the right, then
    /// the window controls. `TitleBar` moves the window and draws those.
    fn render_title_bar(&self, ws: Option<&Entity<Workspace>>, cx: &mut Context<Self>) -> AnyElement {
        let (parts, clicks) = ws.map(|ws| ws.update(cx, |w, cx| w.title_parts(cx))).unwrap_or_default();
        let (background, settings_error) = ws.map(|ws| ws.read(cx).title_status(cx)).unwrap_or_default();
        let has_widgets = ws.is_some_and(|ws| ws.read(cx).has_widgets(cx));
        let weak_ws = ws.map(|ws| ws.downgrade());
        let scope = template::Scope::new("title_bar")
            .var("title", self.title.clone())
            .var("has_widgets", has_widgets)
            .var("background", background)
            .var("settings_error", settings_error)
            .list("parts", parts);
        let bar = template::render(
            "title_bar",
            scope,
            &mut |name, ix, f| match (name, f, ix.and_then(|i| clicks.get(i))) {
                ("part", Framed::Button(b), Some(click)) => {
                    let click = click.clone();
                    b.on_click(move |_, w, cx| click(w, cx)).into_any_element()
                },
                ("widgets", Framed::Button(b), _) => match weak_ws.clone() {
                    Some(ws) => Popover::new("widgets")
                        .anchor(Anchor::TopRight)
                        .trigger(b)
                        .content(move |_, _, cx| {
                            let pop = cx.entity().downgrade();
                            let list = Workspace::widgets_list(&ws, Some(pop), cx);
                            let scope = template::Scope::new("widgets.popover").slot("widgets", list);
                            template::render("widgets.popover", scope, &mut |_, _, f| f.into_any_element(), cx)
                        })
                        .into_any_element(),
                    None => b.into_any_element(),
                },
                // Over the bar's drag area: without this, Windows takes a click on a button for the caption's.
                ("buttons", Framed::Box(d), _) => d.occlude().into_any_element(),
                (_, f, _) => f.into_any_element(),
            },
            cx,
        );
        let controls = crate::style::el("title_bar.controls", cx).visible();
        crate::style::el("title_bar", cx).apply(gpui_kit::component::TitleBar::new().controls(controls)).child(bar).into_any_element()
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match floating::shown_here(self.handle, cx) {
            Some(f) => home_name(&f, cx),
            None => self.active_ws().map_or_else(|| "Tern".to_owned(), |ws| ws.read(cx).name()),
        };
        if title != self.title {
            window.set_window_title(&title);
            self.title = title;
        }
        crate::style::sync_backdrop_under_pages(&mut self.backdrop, window, cx);
        let ws = self.active_ws().cloned();
        // The workspaces not drawn hide their browser tabs' pages, native
        // views that stay where they were laid out until hidden.
        let hidden: Vec<_> = self.slots.iter().filter(|s| Some(&s.ws) != ws.as_ref()).map(|s| s.ws.clone()).collect();
        for other in hidden {
            other.update(cx, |w, cx| w.hide_pages(cx));
        }
        let mut parts = ws.as_ref().map(|ws| ws.read(cx).shared_values(cx)).unwrap_or_default();
        parts.push(("window_title", self.title.clone().into()));
        parts.push(("window_maximized", window.is_maximized().into()));
        parts.extend(template::dock_values(window, cx));
        template::publish_shared(parts, ws.as_ref().map(|ws| ws.downgrade()), cx);
        let merged = title_merged(cx);
        let scope = template::Scope::new("window").var("workspace", ws.is_some()).var("title_bar_shown", !merged);
        let scope = if merged {
            // No title bar to show them: the traffic lights stay unless the theme hides them.
            // Only macOS has traffic lights.
            #[cfg(target_os = "macos")]
            window.set_traffic_lights_hidden(!crate::style::el("title_bar.controls", cx).visible());
            scope
        } else {
            scope.slot("title_bar", self.render_title_bar(ws.as_ref(), cx))
        };
        // The floating workspace shows in the folder workspace's panes (it
        // draws it there); with no folder open, in its place.
        let scope = match (ws, floating::shown_here(self.handle, cx)) {
            (Some(ws), _) => scope.slot("workspace", ws),
            (None, Some(f)) => scope.var("floating_workspace", true).slot("floating_workspace", f),
            (None, None) => scope.slot("welcome", self.render_welcome(cx)),
        };
        let body = template::render("window", scope, &mut |_, _, f| f.into_any_element(), cx);
        div()
            .id("main-window")
            .key_context("MainWindow")
            .track_focus(&self.focus)
            .size_full()
            .on_action(cx.listener(|_, _: &OpenFolder, _, cx| prompt_open_folder(cx)))
            .on_action(cx.listener(|_, _: &SelectTheme, window, cx| theme_picker::open(window, cx)))
            .on_action(cx.listener(|_, _: &crate::restart::RestartBackground, window, cx| crate::restart::confirm(window, cx)))
            // A workspace opens it in a tab; without one, the system does.
            .on_action(cx.listener(|_, _: &OpenSettingsFile, _, cx| cx.open_with_system(&crate::settings::settings_path(cx))))
            .on_action(cx.listener(|this, _: &NewThreadHere, window, cx| this.new_thread_here(window, cx)))
            .on_action(cx.listener(|this, _: &NewThread, window, cx| this.ask_new_chat(None, window, cx)))
            .on_action(cx.listener(|this, ask: &NewThreadWith, window, cx| {
                this.ask_new_chat(Some(tern_agent::AgentId::new(&ask.0)), window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.go(-1, window, cx)))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| this.go(1, window, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, window, cx| {
                this.hide_floating(window, cx);
                open_window(Content::Welcome, None, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseWorkspace, window, cx| {
                // Over the folder's workspace, it is what closes.
                if floating::shown_here(this.handle, cx).is_some() {
                    return this.hide_floating(window, cx);
                }
                if !this.slots.is_empty() {
                    this.request_close(this.active, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextWorkspace, window, cx| {
                let n = this.slots.len().max(1);
                this.activate((this.active + 1) % n, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevWorkspace, window, cx| {
                let n = this.slots.len().max(1);
                this.activate((this.active + n - 1) % n, window, cx);
            }))
            // A tab dragged out of the window and released: macOS keeps
            // sending the drag's events to this window, outside its bounds.
            .capture_any_mouse_up(cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                let Some(id) = this.dragging.take() else { return };
                let inside = Bounds::new(Point::default(), window.viewport_size()).contains(&ev.position);
                if !inside {
                    this.drop_outside(id, ev.position, window, cx);
                }
            }))
            .child(body)
            // After the workspace is laid out: once more when its docks moved.
            .child(canvas(|_, window, cx| template::check_docks(window, cx), |_, _, _, _| {}).absolute().size_0())
    }
}

#[cfg(test)]
mod tests {
    use super::{RevealTarget, adoption_workspace, group_for, reveal_target};
    use crate::window_state::SavedTab;
    use std::path::PathBuf;
    use tern_mux::proto::SessionInfo;

    #[test]
    fn a_worktree_shows_in_its_repository_else_the_folder_holding_it() {
        let roots: Vec<PathBuf> = ["/ws/multi", "/ws/multi/api", "/ws/multi/api/.worktrees/a", "/ws/multi/web/.worktrees/b", "/ws"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let wt = [false, false, true, true, false];
        // Its repository is open: in its group.
        assert_eq!(group_for(&PathBuf::from("/ws/multi/api"), 2, &roots, &wt), Some(1));
        // Not open: the deepest open folder holding it, not a worktree.
        assert_eq!(group_for(&PathBuf::from("/ws/multi/web"), 3, &roots, &wt), Some(0));
        // Nothing open holds it.
        assert_eq!(group_for(&PathBuf::from("/other/repo"), 3, &roots, &wt), None);
        // Never its own workspace.
        assert_eq!(group_for(&PathBuf::from("/ws"), 0, &roots[4..], &wt[4..]), None);
    }

    #[test]
    fn shows_keeps_active_and_blocked() {
        assert_eq!(super::shows(false, false, false), Some(false));
        assert_eq!(super::shows(false, true, true), Some(false));
        assert_eq!(super::shows(true, false, false), None);
        assert_eq!(super::shows(true, true, false), Some(true));
        assert_eq!(super::shows(true, false, true), Some(true));
    }

    #[test]
    fn known_mux_ids_include_floating() {
        use crate::window_state::{SavedSession, SavedWindow, SavedWorkspace};
        let shell = |m| SavedTab::Shell { name: None, mux: Some(m) };
        let s = SavedSession {
            windows: vec![SavedWindow {
                placement: None,
                workspaces: vec![SavedWorkspace { tabs: vec![shell(1)], ..SavedWorkspace::fresh("/p".into()) }],
                active: 0,
                hidden: vec![],
            }],
            floating: Some(SavedWorkspace { tabs: vec![shell(2)], ..SavedWorkspace::fresh("/h".into()) }),
            ..Default::default()
        };
        assert_eq!(super::known_mux_ids(&s), [1, 2].into_iter().collect());
    }

    #[test]
    fn reveal_target_focuses_the_tab_showing_it() {
        let tabs = vec![vec![vec![None, Some(1)]], vec![vec![Some(2)], vec![None, None, Some(3)]]];
        assert_eq!(reveal_target(&tabs, 3, true), RevealTarget::Focus { window: 1, ws: 1, tab: 2 });
        assert_eq!(reveal_target(&tabs, 1, true), RevealTarget::Focus { window: 0, ws: 0, tab: 1 });
    }

    #[test]
    fn reveal_target_adopts_what_no_tab_shows() {
        let tabs = vec![vec![vec![Some(1)]]];
        assert_eq!(reveal_target(&tabs, 9, true), RevealTarget::AdoptIntoActive);
        assert_eq!(reveal_target(&[], 9, true), RevealTarget::NewWindow);
    }

    #[test]
    fn adoption_workspace_holds_just_the_session() {
        // No default Claude tab: the workspace opens with the session alone.
        let shell = SessionInfo { id: 7, cwd: Some("/p".into()), title: Some("vim".into()), ..Default::default() };
        let w = adoption_workspace(&shell, "/home".as_ref());
        assert_eq!(w.folder, std::path::Path::new("/p"));
        assert_eq!(w.tabs, [SavedTab::Shell { name: Some("vim".into()), mux: Some(7) }]);
        let claude = SessionInfo { id: 8, claude: true, claude_session: Some("s".into()), ..Default::default() };
        let w = adoption_workspace(&claude, "/home".as_ref());
        assert_eq!(w.folder, std::path::Path::new("/home"));
        assert_eq!(
            w.tabs,
            [SavedTab::Agent {
                agent: tern_agent::AgentId::new(tern_agent::CLAUDE),
                name: None,
                session: Some("s".into()),
                mux: Some(8),
                account: None,
                guard: None,
                handoff: None,
                works_in: None
            }]
        );
    }

    #[test]
    fn reveal_target_unknown_session_does_nothing() {
        // Ended between the menu and the click; a stale tab may still name it.
        assert_eq!(reveal_target(&[vec![vec![Some(9)]]], 9, false), RevealTarget::Nothing);
        assert_eq!(reveal_target(&[], 9, false), RevealTarget::Nothing);
    }
}
