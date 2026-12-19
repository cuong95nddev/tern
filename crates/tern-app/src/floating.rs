//! The floating workspace: one workspace for the whole app, at no folder of
//! its own (`floating.cwd`, home by default). It heads the agents panel
//! (its + opens a tab in it); picked there, it shows in place of the folder
//! workspace's panes. One window shows it at a time; it moves to the window
//! it is picked in.
//!
//! Its views live in one window (its host) whether it is shown or not, so
//! its terminals' events always have a window to arrive through: it moves
//! (`Workspace::rehost`) when another window shows it or its host closes.

use std::path::PathBuf;

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

use crate::AppServices;
use crate::settings::FloatingConfig;
use crate::window_state::SavedWorkspace;
use crate::workspace::{Workspace, WorkspaceEvent};

#[derive(Default)]
struct Floating {
    ws: Option<Entity<Workspace>>,
    /// The window its views were last made in.
    host: Option<AnyWindowHandle>,
    /// The window showing it, if one does.
    shown_in: Option<AnyWindowHandle>,
    /// What the saved session had, until it is made.
    saved: Option<SavedWorkspace>,
    _subs: Vec<Subscription>,
}

impl Global for Floating {}

#[cfg(debug_assertions)]
/// What toggling does in a window.
#[derive(Debug, PartialEq, Eq)]
pub enum Toggle {
    /// Hidden: show it here.
    Show,
    /// Shown here: hide it.
    Hide,
    /// Shown in another window: show it here instead.
    Move,
}

#[cfg(debug_assertions)]
fn toggle_kind_ids(shown: Option<u64>, here: u64) -> Toggle {
    match shown {
        None => Toggle::Show,
        Some(w) if w == here => Toggle::Hide,
        Some(_) => Toggle::Move,
    }
}

fn state(cx: &App) -> Option<&Floating> {
    cx.try_global::<Floating>()
}

/// Keep the saved session's floating workspace, to make when a window opens.
pub fn restore(saved: Option<SavedWorkspace>, cx: &mut App) {
    cx.default_global::<Floating>().saved = saved;
}

/// The floating workspace, once made.
pub fn workspace(cx: &App) -> Option<Entity<Workspace>> {
    state(cx)?.ws.clone()
}

/// The floating workspace and the window it lives in.
pub fn entry(cx: &App) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
    let f = state(cx)?;
    Some((f.host?, f.ws.clone()?))
}

/// The floating workspace, when window `handle` shows it.
pub fn shown_here(handle: AnyWindowHandle, cx: &App) -> Option<Entity<Workspace>> {
    let f = state(cx)?;
    if f.shown_in == Some(handle) { f.ws.clone() } else { None }
}

/// For the session file: the workspace as it is, or as it was saved when it
/// isn't made yet.
pub fn saved(cx: &App) -> Option<SavedWorkspace> {
    let f = state(cx)?;
    match &f.ws {
        Some(ws) => Some(ws.read(cx).saved(cx)),
        None => f.saved.clone(),
    }
}

/// The folder its terminals start in.
fn root(cx: &App) -> PathBuf {
    cx.try_global::<FloatingConfig>()
        .map(|c| c.cwd.clone())
        .unwrap_or_else(|| crate::settings::floating_root(None, &crate::dirs::home().unwrap_or_default()))
}

/// The floating workspace, made in `window` (hidden) the first time.
pub fn ensure(window: &mut Window, cx: &mut App) -> Entity<Workspace> {
    if let Some(ws) = workspace(cx) {
        return ws;
    }
    let saved = cx.default_global::<Floating>().saved.take();
    // Its folder is the setting's, whatever the session had.
    let saved = SavedWorkspace { folder: root(cx), ..saved.unwrap_or_else(|| SavedWorkspace::fresh(PathBuf::new())) };
    let services = cx.global::<AppServices>().0.clone();
    let ws = cx.new(|cx| Workspace::new_floating(saved, services, window, cx));
    let subs = vec![
        cx.subscribe(&ws, |_, ev: &WorkspaceEvent, cx| match ev {
            WorkspaceEvent::TabsChanged => {
                // A closed tab may have been the last working agent.
                crate::caffeine::settle(cx);
                cx.defer(crate::main_window::save_session);
            },
            // Its chats don't offer it (`ChatView::set_movable`).
            WorkspaceEvent::Draft { .. } => {},
            WorkspaceEvent::OpenSession { root, agent, id, chat } => {
                let (root, agent, id, chat) = (root.clone(), agent.clone(), id.clone(), *chat);
                cx.defer(move |cx| crate::main_window::open_session(root, agent, id, chat, cx));
            },
        }),
        // The agents panels list its agents.
        cx.observe(&ws, |ws, cx| {
            ws.update(cx, |w, cx| w.rank_new(cx));
            crate::main_window::refresh_agents(cx)
        }),
        // No window's closing saves its scratches: quitting does.
        cx.on_app_quit(|cx| {
            if let Some(ws) = workspace(cx) {
                ws.update(cx, |w, cx| w.shutdown(cx));
            }
            async {}
        }),
        cx.observe_global::<FloatingConfig>(|cx| {
            let root = root(cx);
            if let Some(ws) = workspace(cx) {
                ws.update(cx, |w, cx| w.set_root(root, cx));
            }
        }),
    ];
    let f = cx.default_global::<Floating>();
    f.ws = Some(ws.clone());
    f.host = Some(window.window_handle());
    f._subs = subs;
    ws
}

/// Live in `window` when it lives in no window (its window closed while no
/// other was open), so its terminals' events have a window to arrive through.
pub fn house(window: &mut Window, cx: &mut App) {
    let Some(f) = state(cx) else { return };
    let (Some(ws), None) = (f.ws.clone(), f.host) else { return };
    ws.update(cx, |w, cx| w.rehost(window, cx));
    cx.global_mut::<Floating>().host = Some(window.window_handle());
}

#[cfg(debug_assertions)]
/// Toggle it in `window`: show it here, hide it, or move it here.
pub fn toggle(window: &mut Window, cx: &mut App) {
    let shown = state(cx).and_then(|f| f.shown_in).map(|h| h.window_id().as_u64());
    match toggle_kind_ids(shown, window.window_handle().window_id().as_u64()) {
        Toggle::Show | Toggle::Move => show(window, cx),
        Toggle::Hide => hide(cx),
    }
}

/// Show it in `window`, moving it from where it was, and give it the keys.
pub fn show(window: &mut Window, cx: &mut App) {
    let ws = ensure(window, cx);
    let here = window.window_handle();
    let f = cx.global::<Floating>();
    let (host, before) = (f.host, f.shown_in);
    if host != Some(here) {
        // Dialogs (a rename, a palette) belong to the window it leaves.
        if let Some(host) = host {
            let _ = host.update(cx, |_, window, cx| window.close_all_dialogs(cx));
        }
        ws.update(cx, |w, cx| w.rehost(window, cx));
    }
    let f = cx.global_mut::<Floating>();
    f.host = Some(here);
    f.shown_in = Some(here);
    ws.update(cx, |w, cx| w.focus(window, cx));
    window.refresh();
    // The window it left gives its keys back to its own workspace.
    if let Some(before) = before.filter(|b| *b != here) {
        cx.defer(move |cx| crate::main_window::refocus(before, cx));
    }
}

/// Hide it; its window gives the keys back to its own workspace.
pub fn hide(cx: &mut App) {
    if !cx.has_global::<Floating>() {
        return;
    }
    if let Some(was) = cx.global_mut::<Floating>().shown_in.take() {
        // Its browser tabs' pages are native views, which stay until hidden.
        if let Some(ws) = workspace(cx) {
            ws.update(cx, |w, cx| w.hide_pages(cx));
        }
        refresh(was, cx);
    }
}

/// Window `handle` is closing: what it showed is hidden, and what lived in
/// it moves to another window (none: Tern is quitting).
pub fn window_closed(handle: AnyWindowHandle, cx: &mut App) {
    if !cx.has_global::<Floating>() {
        return;
    }
    let f = cx.global_mut::<Floating>();
    if f.shown_in == Some(handle) {
        f.shown_in = None;
    }
    if f.host != Some(handle) {
        return;
    }
    f.host = None;
    let Some(ws) = f.ws.clone() else { return };
    cx.defer(move |cx| {
        let Some(other) = cx.windows().into_iter().find(|w| *w != handle && crate::main_window::is_main(*w, cx)) else { return };
        let _ = other.update(cx, |_, window, cx| ws.update(cx, |w, cx| w.rehost(window, cx)));
        cx.global_mut::<Floating>().host = Some(other);
    });
}

/// Draw window `handle` again (after this update: it may be the one updating).
fn refresh(handle: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, _| window.refresh());
    });
}

#[cfg(test)]
mod tests {
    use super::{Toggle, toggle_kind_ids};

    #[test]
    fn toggle_kind_shows_hides_moves() {
        assert_eq!(toggle_kind_ids(None, 1), Toggle::Show);
        assert_eq!(toggle_kind_ids(Some(1), 1), Toggle::Hide);
        assert_eq!(toggle_kind_ids(Some(2), 1), Toggle::Move);
    }
}
