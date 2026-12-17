//! The application menus. macOS shows them in the system menu bar; on
//! Windows and Linux GPUI only keeps them, and windows draw no menu bar (as
//! in T3 Code: Settings sits under the agents panel). Rebuilt when the
//! menu bar icon setting may have changed (toggled here, or hidden from the
//! menu bar agent's own menu) and when the recent folders change.

use std::path::PathBuf;

use gpui_kit::*;

use crate::settings::{AgentsConfig, ChatWidth};
use crate::theme_picker::{OpenSettings, SelectTheme};
use crate::{OpenFolder, Quit, ToggleMenuBarIcon, main_window, restart, terminal_view, update, window_state, workspace};

/// Open a folder from File ▸ Open Recent.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = tern, no_json)]
pub struct OpenRecent(pub PathBuf);

actions!(tern, [ClearRecent]);

/// Set how wide chats are, from View ▸ Chat Width.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = tern, no_json)]
pub struct SetChatWidth(pub ChatWidth);

/// Handle the Open Recent items.
pub fn init(cx: &mut App) {
    cx.on_action(|a: &OpenRecent, cx| main_window::open_folder(a.0.clone(), cx));
    cx.on_action(|a: &SetChatWidth, cx| a.0.save(cx));
    cx.on_action(|_: &ClearRecent, cx| {
        window_state::clear_recent();
        install(cx);
        // The welcome screen lists them too.
        cx.refresh_windows();
    });
}

pub fn install(cx: &mut App) {
    let width = cx.try_global::<AgentsConfig>().map(|a| a.chat_width).unwrap_or_default();
    cx.set_menus(menus(width));
}

/// View ▸ Chat Width: each width, the one in effect checked.
fn chat_width(current: ChatWidth) -> MenuItem {
    let items: Vec<MenuItem> =
        ChatWidth::ALL.into_iter().map(|w| MenuItem::action(w.label(), SetChatWidth(w)).checked(w == current)).collect();
    MenuItem::submenu(Menu::new("Chat Width").items(items))
}

fn menus(width: ChatWidth) -> Vec<Menu> {
    let registry = tern_agent::registry();
    let claude = registry.get(tern_agent::CLAUDE).map_or("Claude", |d| d.short_name.as_str());
    let mut file = vec![
        MenuItem::action("New Thread", main_window::NewThread),
        MenuItem::action("New Tab", workspace::NewDefaultTab),
        MenuItem::action(format!("New {claude} Tab"), workspace::NewClaudeTab),
    ];
    if registry.has(tern_agent::CLAUDE, tern_agent::Capability::Chat) {
        file.push(MenuItem::action(format!("New {claude} Chat"), workspace::NewClaudeChat));
    }
    for d in registry.all().filter(|d| !d.id.is(tern_agent::CLAUDE) && registry.has(d.id.as_str(), tern_agent::Capability::Chat)) {
        file.push(MenuItem::action(format!("New {} Chat", d.short_name), workspace::NewAgentChat(d.id.to_string().into())));
    }
    file.push(MenuItem::action("New Shell Tab", workspace::NewShellTab));
    // The other agents: a shell that starts each (with Tern wired in once it can).
    let others = registry.all().filter(|d| !d.id.is(tern_agent::CLAUDE));
    let others: Vec<MenuItem> =
        others.map(|d| MenuItem::action(format!("New {} Tab", d.short_name), workspace::NewAgentTab(d.id.to_string().into()))).collect();
    if !others.is_empty() {
        file.push(MenuItem::submenu(Menu::new("New Agent Tab").items(others)));
    }
    file.extend([
        MenuItem::action("New Scratch File", workspace::NewScratch),
        MenuItem::separator(),
        MenuItem::action("New Window", main_window::NewWindow),
        MenuItem::action("Open Folder…", OpenFolder),
        open_recent(),
        MenuItem::separator(),
        MenuItem::action("Close Tab", workspace::CloseTab),
        MenuItem::action("Close Workspace", main_window::CloseWorkspace),
    ]);
    let edit = Menu::new("Edit").items([
        MenuItem::action("Copy", terminal_view::Copy),
        MenuItem::action("Paste", terminal_view::Paste),
        MenuItem::action("Select All", terminal_view::SelectAll),
        MenuItem::separator(),
        MenuItem::action("Clear Terminal", terminal_view::Clear),
    ]);
    let view = Menu::new("View").items([
        MenuItem::action("Command Palette…", workspace::CommandPalette),
        MenuItem::action("Go to File…", workspace::GoToFile),
        MenuItem::action("Search in Files", workspace::SearchInFiles),
        MenuItem::separator(),
        MenuItem::action("Explorer", workspace::ToggleExplorer),
        MenuItem::action("Changes", workspace::ToggleChanges),
        MenuItem::action("Git Log", workspace::OpenGitLog),
        MenuItem::action("Scratches", workspace::ToggleScratches),
        MenuItem::action("System", workspace::ToggleSystem),
        MenuItem::action("Usage", workspace::ToggleUsage),
        MenuItem::action("Workspace Status", workspace::ToggleWorkspaceStatus),
        MenuItem::action("Agents", workspace::ToggleAgents),
        MenuItem::action("Right Panel", workspace::ToggleRightPanel),
        MenuItem::action("Thread Details", workspace::ToggleDetails),
        MenuItem::action("Edit Layout", workspace::ToggleEditLayout),
        MenuItem::action("New Panel", workspace::NewPanel),
        MenuItem::action("Reset Layout", workspace::ResetLayout),
        MenuItem::action("Focus Terminal", workspace::FocusTerminal),
        MenuItem::action("Word Wrap", crate::viewer::ToggleWordWrap),
        chat_width(width),
        MenuItem::action("Go to Implementation(s)", crate::viewer::GoToImplementation),
        MenuItem::action("Go to Super Method", crate::viewer::GoToSuper),
        MenuItem::separator(),
        MenuItem::action("Split Right", workspace::SplitRight),
        MenuItem::action("Split Down", workspace::SplitDown),
        MenuItem::action("Maximize Pane", workspace::ToggleZoomPane),
        MenuItem::separator(),
        MenuItem::action("Next Tab", workspace::NextTab),
        MenuItem::action("Previous Tab", workspace::PrevTab),
        MenuItem::action("Next Workspace", main_window::NextWorkspace),
        MenuItem::action("Previous Workspace", main_window::PrevWorkspace),
    ]);
    if cfg!(target_os = "macos") {
        let shown = tern_menubar::setting::enabled(&tern_menubar::setting::file());
        let mut items = vec![
            MenuItem::action("Check for Updates…", update::CheckForUpdates),
            MenuItem::action("Restart Background Terminals…", restart::RestartBackground),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Theme…", SelectTheme),
            MenuItem::action(menu_bar_toggle_label(shown), ToggleMenuBarIcon),
            MenuItem::separator(),
        ];
        items.extend([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit Tern", Quit),
        ]);
        let app = Menu::new("Tern").items(items);
        vec![app, Menu::new("File").items(file), edit, view]
    } else {
        file.extend([
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Theme…", SelectTheme),
            MenuItem::separator(),
            MenuItem::action("Quit", Quit),
        ]);
        let file = Menu::new("File").items(file);
        let help = Menu::new("Help").items([
            MenuItem::action("Check for Updates…", update::CheckForUpdates),
            MenuItem::action("Restart Background Terminals…", restart::RestartBackground),
        ]);
        vec![file, edit, view, help]
    }
}

/// The recent folders, most recent first, then a way to forget them.
fn open_recent() -> MenuItem {
    let recent = window_state::recent_folders();
    let mut items: Vec<MenuItem> = recent.iter().map(|p| MenuItem::action(crate::dirs::tilde(p), OpenRecent(p.clone()))).collect();
    if !items.is_empty() {
        items.push(MenuItem::separator());
    }
    items.push(MenuItem::Action {
        name: "Clear Recent".into(),
        action: Box::new(ClearRecent),
        os_action: None,
        checked: false,
        disabled: recent.is_empty(),
    });
    MenuItem::submenu(Menu::new("Open Recent").items(items))
}

fn menu_bar_toggle_label(shown: bool) -> &'static str {
    if shown { "Hide Menu Bar Icon" } else { "Show Menu Bar Icon" }
}

#[cfg(test)]
mod tests {
    #[test]
    fn menu_bar_toggle_label_follows_the_setting() {
        assert_eq!(super::menu_bar_toggle_label(true), "Hide Menu Bar Icon");
        assert_eq!(super::menu_bar_toggle_label(false), "Show Menu Bar Icon");
    }
}
