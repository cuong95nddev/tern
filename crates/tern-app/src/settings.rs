//! Settings and themes from files the user (or an agent) edits: the
//! config folder ([`crate::dirs::config`]) holds `settings.json` and a
//! `themes` folder. Saving either applies it at once; a file that can't be
//! read keeps what was applied and puts the reason in the status bar.
//!
//! Tern writes `settings.schema.json` (every key, with its meaning),
//! `theme.schema.json` and `README.md` there on each start, and the built-in
//! themes under `reference/`. The built-in themes ship with Tern and can't be
//! changed: the look is a theme's, and a theme of the user's starts from one
//! with `"base"`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{ActiveTheme, Theme, ThemeColor, ThemeConfig, try_parse_color};
use gpui_kit::*;
use schemars::JsonSchema;
use serde::Deserialize;
use tern_fs::FsWatcher;
use tern_term::palette::{Palette, parse_hex};
use tern_term::vt::vte::ansi::Rgb;

use crate::style::{self, Overrides};
use crate::terminal_view::TerminalLook;

const SETTINGS: &str = "settings.json";
const SCHEMA: &str = "settings.schema.json";
/// The schema of a theme file in `themes/`.
const THEME_SCHEMA: &str = "theme.schema.json";
const README: &str = "README.md";
const THEMES: &str = "themes";
const REFERENCE: &str = "reference";
const ELEMENTS_DOC: &str = "elements.md";
pub const DEFAULT_THEME: &str = "Dark";
const LIGHT_THEME: &str = "Light";

/// `settings.json`. Every key is optional; a missing one keeps Tern's default.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsFile {
    /// The schema this file follows (`./settings.schema.json`).
    #[serde(rename = "$schema")]
    pub schema: Option<String>,
    /// The theme: "Dark", "Light", or the `name` of a theme in a
    /// `themes/*.json` file; or `{"light": …, "dark": …}`, one for each of
    /// the system's light and dark appearance, following it as it changes
    /// (the default: Light and Dark).
    pub theme: Option<ThemeSetting>,
    /// The window's own text: panels, tabs, menus, dialogs.
    pub ui: UiSettings,
    /// The file editor and code blocks.
    pub editor: EditorSettings,
    /// Terminal tabs.
    pub terminal: TerminalSettings,
    /// Where the side panels sit.
    pub layout: LayoutSettings,
    /// The look of a theme, which this file once took too: read only to
    /// say they are no longer applied here (see `moved_look`). They go in a
    /// theme of your own in `themes/` now.
    #[schemars(skip)]
    pub tokens: serde_json::Value,
    #[schemars(skip)]
    pub elements: serde_json::Value,
    #[schemars(skip)]
    pub templates: serde_json::Value,
    #[schemars(skip)]
    pub animations: serde_json::Value,
    #[schemars(skip)]
    pub actors: serde_json::Value,
    #[schemars(skip)]
    pub html: serde_json::Value,
    #[schemars(skip)]
    pub css: serde_json::Value,
    #[schemars(skip)]
    pub icons: serde_json::Value,
    #[schemars(skip)]
    pub file_icons: serde_json::Value,
    #[schemars(skip)]
    pub texts: serde_json::Value,
    #[schemars(skip)]
    pub colors: serde_json::Value,
    /// Language servers for file tabs (go to definition, implementations,
    /// super method, gutter icons).
    pub lsp: LspSettings,
    /// The agents panel.
    pub agents: AgentsSettings,
    /// The floating workspace: tabs at no folder, first in the agents panel.
    pub floating: FloatingSettings,
    /// Browser tabs: where web links open.
    pub browser: crate::browser::BrowserConfig,
    /// What Tern asks before doing.
    pub confirm: ConfirmSettings,
    /// Tern's git worktrees.
    pub worktrees: WorktreesSettings,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorktreesSettings {
    /// Worktrees deleted by themselves, as Orca's and T3 Code's rules
    /// (Settings ▸ Cleanup). Never one open in Tern, with something
    /// running, with uncommitted changes or with commits only it has that
    /// aren't merged. A project can pause them or have its own.
    pub cleanup: CleanupSettings,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CleanupSettings {
    /// Delete a worktree once its branch is merged into its repository's
    /// (default false); the merged branch goes too.
    pub merged: Option<bool>,
    /// Delete a worktree not used for `inactive_days` (default false); its
    /// branch stays when not merged.
    pub inactive: Option<bool>,
    /// How long a worktree goes unused before it is inactive (default 30).
    pub inactive_days: Option<u32>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ConfirmSettings {
    /// Ask before closing a chat whose agent still works, or a terminal
    /// that still runs an agent or a command: closing stops it (default
    /// true). The dialog's "Don't ask again" turns it off.
    pub close_running: Option<bool>,
}

/// `confirm.close_running`, as the settings make it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmCloseRunning(pub bool);

impl Global for ConfirmCloseRunning {}

impl ConfirmCloseRunning {
    /// Whether closing what still runs asks first.
    pub fn on(cx: &App) -> bool {
        cx.try_global::<Self>().is_none_or(|c| c.0)
    }

    /// Stop asking: saved in `settings.json` (the dialog's "Don't ask again").
    pub fn turn_off(cx: &mut App) {
        cx.set_global(Self(false));
        set_value(&["confirm", "close_running"], Some(false.into()), cx);
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FloatingSettings {
    /// The folder the floating workspace's new terminals start in (default:
    /// `~/Tern`, made with a starter CLAUDE.md the first time; `~` is your
    /// home folder, `~/…` works).
    pub cwd: Option<String>,
}

/// The floating workspace's folder, as the settings make it.
#[derive(Clone, Debug, PartialEq)]
pub struct FloatingConfig {
    pub cwd: PathBuf,
}

impl Global for FloatingConfig {}

/// The floating workspace's folder when `floating.cwd` is unset, in home.
const FLOATING_DIR: &str = "Tern";

/// What the default folder starts with: the context its agents read.
const FLOATING_CLAUDE_MD: &str = "# Tern home

This folder is where Tern's sessions not tied to a project run (the + at the
top of the agents panel). Agents started here read this file: keep here what
any of them should know about your machine and your work.

## Projects

<!-- Your repositories and what each is, e.g.:
- ~/ws/app: the web app (Next.js)
-->

## Notes

<!-- Conventions, accounts, hosts, anything an agent here should know. -->
";

/// The folder `floating.cwd` names: `~/Tern` when it is unset or empty,
/// `home` when it names no folder; a leading `~` stands for `home`, and a
/// relative path is in it.
pub fn floating_root(setting: Option<&str>, home: &Path) -> PathBuf {
    let Some(s) = setting.map(str::trim).filter(|s| !s.is_empty()) else { return home.join(FLOATING_DIR) };
    let path = match s.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with('/') || rest.starts_with('\\') => home.join(&rest[1..]),
        _ => home.join(s),
    };
    if path.is_dir() { path } else { home.to_owned() }
}

/// Make the default floating folder, with its starter CLAUDE.md.
fn make_floating_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let md = dir.join("CLAUDE.md");
    if !md.exists() {
        std::fs::write(md, FLOATING_CLAUDE_MD)?;
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsSettings {
    /// Lines of each agent's latest reply under its name, so you can follow
    /// it without opening its tab (default 1; 0 hides it). Longer text wraps,
    /// then is cut.
    pub reply_lines: Option<u32>,
    /// The tool call it made after that reply, under it (default true).
    pub show_tool: Option<bool>,
    /// What a new tab (Cmd-T) opens: an agent's id (`tern --agents` lists
    /// them) or "shell" for a plain terminal (default "claude").
    pub default: Option<String>,
    /// Arguments of your own for an agent's tabs, by its id, as typed in a
    /// shell: `{ "codex": "--search" }`. Claude's are kept with its Flags
    /// menu, so this has no effect on it; a chat doesn't take them.
    pub args: Option<std::collections::BTreeMap<String, String>>,
    /// The context limit every agent tab starts with, in percent of its
    /// context window (5 to 100; none or 0: off). A tab can still set its
    /// own from its context ring.
    pub context_limit: Option<u8>,
    /// Over that limit, the agent writes a handoff and goes on in a fresh
    /// conversation by itself (default true); else it only stops.
    pub context_auto_switch: Option<bool>,
    /// A new agent tab opens as Tern's own chat instead of the agent in a
    /// terminal, for agents that have one (default false).
    pub open_as_chat: Option<bool>,
    /// A chat's message box sends with ⌘Enter (Ctrl+Enter off macOS), Enter
    /// adding a line, as T3 Code's `sendShortcut` mod-enter (default false:
    /// Enter sends).
    pub send_with_cmd_enter: Option<bool>,
    /// Under a turn, the pull requests its commands opened, with their
    /// titles and line counts (default true; Orca's
    /// `nativeChatOpenedPullRequests`).
    pub show_opened_prs: Option<bool>,
    /// Hovering a link in a chat shows a card of what it is: a GitHub pull
    /// request or issue, or what a web page says about itself, fetched from
    /// it (default true; Orca's `nativeChatLinkPreviews`).
    pub link_previews: Option<bool>,
    /// Coming back to a chat, a "New" line marks where what came while away
    /// starts (default true; Orca's `nativeChatMarkNewMessages`).
    pub mark_new_messages: Option<bool>,
    /// Settle a thread by itself once idle this many days (default 7; 0:
    /// never). Pinned ones stay.
    pub auto_settle_days: Option<u32>,
    /// How wide a chat's column is: "comfortable" (the default, the
    /// `chat.lane` element's `max_width`), "wide", or "full" (the whole tab).
    pub chat_width: Option<ChatWidth>,
    /// The size of a chat's text in pixels, 12 to 28 (default: the theme's,
    /// the `chat.reply` element's `font_size`). Its buttons and labels follow,
    /// up to 20.
    pub chat_font_size: Option<f32>,
}

/// How wide a chat's column is (`agents.chat_width`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ChatWidth {
    #[default]
    Comfortable,
    Wide,
    Full,
}

impl ChatWidth {
    pub const ALL: [ChatWidth; 3] = [ChatWidth::Comfortable, ChatWidth::Wide, ChatWidth::Full];

    pub fn label(self) -> &'static str {
        match self {
            ChatWidth::Comfortable => "Comfortable",
            ChatWidth::Wide => "Wide",
            ChatWidth::Full => "Full",
        }
    }

    /// Its name in `settings.json`.
    pub fn key(self) -> &'static str {
        match self {
            ChatWidth::Comfortable => "comfortable",
            ChatWidth::Wide => "wide",
            ChatWidth::Full => "full",
        }
    }

    /// The `chat.lane` `max_width` it sets over the theme's; Comfortable
    /// keeps the theme's own.
    fn lane_max_width(self) -> Option<&'static str> {
        match self {
            ChatWidth::Comfortable => None,
            ChatWidth::Wide => Some("1152"),
            // No window is this wide: the column fills the tab.
            ChatWidth::Full => Some("100000"),
        }
    }

    /// Saves it in `settings.json` (the default leaves the key out).
    pub fn save(self, cx: &mut App) {
        let value = (self != ChatWidth::default()).then(|| self.key().into());
        set_value(&["agents", "chat_width"], value, cx);
    }
}

/// What the agents panel shows under each agent, as the settings make it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentsConfig {
    pub reply_lines: u32,
    pub show_tool: bool,
    /// `agents.default`, as `settings.json` has it.
    pub default: Option<String>,
    /// `agents.args`: an agent's id to the arguments of its tabs.
    pub args: std::collections::BTreeMap<String, String>,
    /// The context guard a new agent tab starts with.
    pub guard: crate::agents::ContextGuard,
    /// `agents.open_as_chat`: a new agent tab opens as a chat.
    pub open_as_chat: bool,
    /// `agents.auto_settle_days`: 0 never settles a thread by itself.
    pub auto_settle_days: u32,
    /// `agents.chat_width`.
    pub chat_width: ChatWidth,
    /// `agents.chat_font_size`, when one is picked.
    pub chat_font_size: Option<f32>,
    /// `agents.send_with_cmd_enter`.
    pub send_with_cmd_enter: bool,
    /// `agents.show_opened_prs`.
    pub show_opened_prs: bool,
    /// `agents.link_previews`.
    pub link_previews: bool,
    /// `agents.mark_new_messages`.
    pub mark_new_messages: bool,
}

impl Global for AgentsConfig {}

impl Default for AgentsConfig {
    fn default() -> Self {
        agents_config(&AgentsSettings::default())
    }
}

/// The most lines of a reply the panel shows.
pub const MAX_REPLY_LINES: u32 = 10;

pub fn agents_config(s: &AgentsSettings) -> AgentsConfig {
    AgentsConfig {
        reply_lines: s.reply_lines.unwrap_or(1).min(MAX_REPLY_LINES),
        show_tool: s.show_tool.unwrap_or(true),
        default: s.default.clone(),
        args: s.args.clone().unwrap_or_default(),
        guard: crate::agents::ContextGuard::from_setting(s.context_limit, s.context_auto_switch),
        open_as_chat: s.open_as_chat.unwrap_or(false),
        send_with_cmd_enter: s.send_with_cmd_enter.unwrap_or(false),
        show_opened_prs: s.show_opened_prs.unwrap_or(true),
        link_previews: s.link_previews.unwrap_or(true),
        mark_new_messages: s.mark_new_messages.unwrap_or(true),
        auto_settle_days: s.auto_settle_days.unwrap_or(7),
        chat_width: s.chat_width.unwrap_or_default(),
        chat_font_size: s.chat_font_size.map(|n| n.clamp(crate::chat_settings::TEXT_SIZES.0, crate::chat_settings::TEXT_SIZES.1)),
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LspSettings {
    /// The gutter's "is implemented by" / "implements" icons (default true).
    pub gutter_icons: Option<bool>,
    /// Language servers by name over the built-in ones
    /// (`reference/language-servers.json`): an entry replaces the built-in
    /// server of its name, `null` turns it off, a new name adds one.
    /// `{"gopls": null, "zls": {"languages": ["zig"], "command": "zls"}}`.
    pub servers: BTreeMap<String, Option<tern_lsp::ServerConfig>>,
}

/// The language servers and gutter icons, as the settings make them.
#[derive(Clone, Debug, PartialEq)]
pub struct LspConfig {
    pub gutter_icons: bool,
    pub servers: Vec<tern_lsp::ServerConfig>,
}

impl Global for LspConfig {}

impl Default for LspConfig {
    fn default() -> Self {
        lsp_config(&LspSettings::default())
    }
}

pub fn lsp_config(s: &LspSettings) -> LspConfig {
    LspConfig { gutter_icons: s.gutter_icons.unwrap_or(true), servers: tern_lsp::resolve(&tern_lsp::builtin(), &s.servers) }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutSettings {
    /// Turns off moving and resizing panels.
    pub locked: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UiSettings {
    /// Font family of the UI text (default: the system font).
    pub font_family: Option<String>,
    /// Base UI font size (default 16); every UI text size scales with it.
    pub font_size: Option<f32>,
    /// Whether the actors a theme or `templates` place are shown (default true).
    pub decorations: Option<bool>,
    /// Jump animations to their end and stop the endless ones (default: the
    /// system's Reduce Motion setting on macOS, else false).
    pub reduce_motion: Option<bool>,
    /// Below 1, the desktop shows through the window (default: the theme's
    /// `window.background_opacity`, else 1).
    pub window_opacity: Option<f32>,
    /// How much the desktop behind a see-through window is blurred, in
    /// points (default: the theme's `window.background_blur`, else 20).
    pub window_blur: Option<f32>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EditorSettings {
    /// Monospace font of the editor and code blocks (default: the terminal's).
    pub font_family: Option<String>,
    /// Editor font size (default 13).
    pub font_size: Option<f32>,
    /// Diffs side by side instead of in one column.
    pub diff_split: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalSettings {
    /// Monospace font family (default: the theme's `mono_font.family`, else
    /// Menlo on macOS, Cascadia Mono or Consolas on Windows, JetBrains Mono
    /// or DejaVu Sans Mono on Linux).
    pub font_family: Option<String>,
    /// Font size (default: the theme's `mono_font.size`, else 13).
    pub font_size: Option<f32>,
    /// Line height as a multiple of the font size (default 1.25).
    pub line_height: Option<f32>,
    /// Windows: Ctrl+V pastes (default true). False sends ^V to the
    /// program instead (Vim's block selection); Ctrl+Shift+V still pastes.
    pub ctrl_v_paste: Option<bool>,
    /// Programs may read the clipboard through OSC 52 (default false);
    /// copying to it is always allowed.
    pub clipboard_read: bool,
    /// A theme's terminal colors, which this file once took too (see
    /// `SettingsFile::tokens`).
    #[schemars(skip)]
    pub colors: serde_json::Value,
}

/// A terminal palette: each color `#rrggbb`, a missing one keeps the theme's.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalColors {
    pub background: Option<String>,
    pub foreground: Option<String>,
    pub cursor: Option<String>,
    /// Behind selected text.
    pub selection: Option<String>,
    /// Faint (SGR 2) text.
    pub dim_foreground: Option<String>,
    pub black: Option<String>,
    pub red: Option<String>,
    pub green: Option<String>,
    pub yellow: Option<String>,
    pub blue: Option<String>,
    pub magenta: Option<String>,
    pub cyan: Option<String>,
    pub white: Option<String>,
    pub bright_black: Option<String>,
    pub bright_red: Option<String>,
    pub bright_green: Option<String>,
    pub bright_yellow: Option<String>,
    pub bright_blue: Option<String>,
    pub bright_magenta: Option<String>,
    pub bright_cyan: Option<String>,
    pub bright_white: Option<String>,
}

/// `settings.json`'s `theme`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ThemeSetting {
    /// One theme, by name.
    One(String),
    /// A theme for each of the system's appearances.
    Pair(ThemePair),
}

/// A theme for each of the system's appearances, by name.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThemePair {
    pub light: String,
    pub dark: String,
}

/// What the last load found wrong, shown in the status bar until fixed.
#[derive(Default)]
pub struct SettingsStatus {
    pub error: Option<SharedString>,
}

impl Global for SettingsStatus {}

/// The config folder watcher, kept alive with the app.
struct Watch(#[allow(dead_code)] FsWatcher);

impl Global for Watch {}

/// What a load needs, and what the last one found.
struct Loader {
    dir: PathBuf,
    /// The platform's terminal font, for when the settings name none.
    mono_font: SharedString,
    /// A theme shown in place of the settings' one while the theme picker
    /// moves over it.
    preview: Option<SharedString>,
    /// The themes there are, as of the last load.
    themes: Vec<ThemeChoice>,
    /// The theme `settings.json` names (or the default); of a light and dark
    /// pair, the one for the system's appearance.
    current: SharedString,
    /// `settings.json` names a light and dark pair: the window follows the
    /// system's appearance, which was dark (or not) at the last load.
    follows_system: Option<bool>,
    /// The `elements` of the theme applied, under the settings' ones.
    theme_elements: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
}

impl Global for Loader {}

/// A theme the picker offers.
#[derive(Clone)]
pub struct ThemeChoice {
    pub name: SharedString,
    pub dark: bool,
}

/// A theme: its UI part (`gpui-component`'s theme format) and the terminal
/// palette in its `terminal` key.
#[derive(Clone, Default)]
struct TernTheme {
    ui: ThemeConfig,
    terminal: TerminalColors,
    /// Its `tokens` and `elements`, under the settings' ones.
    tokens: BTreeMap<String, serde_json::Value>,
    elements: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    /// Its `templates`, under the settings' ones.
    templates: BTreeMap<String, crate::template::Spec>,
    /// Its `animations` and `actors`, under the settings' ones.
    animations: crate::template::RawAnimations,
    actors: BTreeMap<String, crate::template::ActorSpec>,
    /// Its `html` and `css` files, before the settings' ones.
    html: Vec<String>,
    css: Vec<String>,
    /// Its `icons`, `file_icons` and `texts`, under the settings' ones.
    icons: BTreeMap<String, String>,
    file_icons: BTreeMap<String, crate::file_icons::FileLook>,
    texts: BTreeMap<String, String>,
}

/// Writes the reference files, loads the settings and applies them, and
/// applies them again whenever the config folder changes. `mono_font` is
/// the platform's terminal font, for when the settings name none.
pub fn init(mono_font: SharedString, cx: &mut App) {
    let dir = crate::dirs::config();
    if let Err(e) = write_reference_files(&dir, cx) {
        log::warn!("settings: can't write {}: {e}", dir.display());
    }
    cx.set_global(SettingsStatus::default());
    cx.set_global(Loader {
        dir: dir.clone(),
        mono_font,
        preview: None,
        themes: vec![],
        current: DEFAULT_THEME.into(),
        follows_system: None,
        theme_elements: BTreeMap::new(),
    });
    load(cx);

    let (tx, rx) = flume::unbounded::<()>();
    let watched = dir.clone();
    match FsWatcher::new(&dir, Duration::from_millis(100), move |b| {
        if !b.paths.iter().all(|p| is_app_data(&watched, p)) {
            let _ = tx.send(());
        }
    }) {
        Ok(w) => cx.set_global(Watch(w)),
        Err(e) => log::warn!("settings: can't watch {}: {e}", dir.display()),
    }
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            while rx.try_recv().is_ok() {}
            cx.update(load);
        }
    })
    .detach();
}

/// Whether `p` is one of the files Tern keeps for itself in the config
/// folder `dir` (on Windows it is also `dirs::data()`): the session, window
/// places, recent folders, Claude arguments, scratches, or the temp file of
/// one being written. They change all the time and aren't settings.
fn is_app_data(dir: &Path, p: &Path) -> bool {
    let Some(first) = p.strip_prefix(dir).ok().and_then(|rel| rel.components().next()) else { return false };
    let name = first.as_os_str().to_string_lossy();
    // `write_atomic`'s temp file: `.<name>.tern-<pid>.tmp`.
    let name = name.strip_prefix('.').and_then(|n| n.split_once(".tern-")).map_or(&*name, |(n, _)| n);
    matches!(name, "session" | "window" | "recent" | "claude-args" | "scratches")
}

/// The themes there are, and the one `settings.json` names.
pub fn themes(cx: &App) -> (Vec<ThemeChoice>, SharedString) {
    let l = cx.global::<Loader>();
    (l.themes.clone(), l.current.clone())
}

/// What the theme applied gives `element`'s `prop`, if it sets it: the
/// value it has without `settings.json` setting one.
pub fn theme_element(element: &str, prop: &str, cx: &App) -> Option<serde_json::Value> {
    cx.global::<Loader>().theme_elements.get(element)?.get(prop).cloned()
}

/// The system turned light or dark (or the window's appearance changed):
/// a light and dark pair shows its other theme.
pub fn appearance_changed(cx: &mut App) {
    if let Some(dark) = cx.global::<Loader>().follows_system
        && dark != is_dark(cx.window_appearance())
    {
        load(cx);
    }
}

fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

/// Shows theme `name` without saving it, or with `None` goes back to the
/// settings' theme.
pub fn preview_theme(name: Option<SharedString>, cx: &mut App) {
    if cx.global::<Loader>().preview == name {
        return;
    }
    cx.global_mut::<Loader>().preview = name;
    load(cx);
}

/// Saves theme `name` in `settings.json`, keeping the rest of the file.
pub fn choose_theme(name: &str, cx: &mut App) {
    cx.global_mut::<Loader>().preview = None;
    set_value(&["theme"], Some(name.into()), cx);
}

/// Sets the key at `path` (`["terminal", "font_size"]`) in `settings.json`,
/// or with `None` removes it (back to the default), keeping the rest of the
/// file, and applies it.
pub fn set_value(path: &[&str], value: Option<serde_json::Value>, cx: &mut App) {
    let file = settings_path(cx);
    let old = match std::fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return set_error(Some(format!("{SETTINGS}: {e}")), cx),
    };
    match with_value(old.as_deref(), path, value).and_then(|text| std::fs::write(&file, text).map_err(|e| e.to_string())) {
        Ok(()) => load(cx),
        Err(e) => {
            load(cx);
            set_error(Some(format!("can't save {} in {SETTINGS}: {e}", path.join("."))), cx);
        },
    }
}

/// `settings.json` as written (an empty object when there is none or it
/// can't be read), for showing what it sets.
pub fn file_value(cx: &App) -> serde_json::Value {
    std::fs::read_to_string(settings_path(cx)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| serde_json::json!({}))
}

/// `settings.json`, the file to edit.
pub fn settings_path(cx: &App) -> PathBuf {
    cx.global::<Loader>().dir.join(SETTINGS)
}

/// The folder of the user's theme files.
pub fn themes_dir(cx: &App) -> PathBuf {
    cx.global::<Loader>().dir.join(THEMES)
}

/// Reads the settings and themes and applies them now, rather than when the
/// folder watcher next sees a change: what was saved just before shows.
pub fn reload(cx: &mut App) {
    load(cx);
}

/// What the last load found wrong (`None` when nothing).
pub fn problems(cx: &App) -> Option<SharedString> {
    cx.global::<SettingsStatus>().error.clone()
}

/// `text` (a settings file, `None` when there is none) with the key at
/// `path` set to `value`, or removed (with the objects that leaves empty).
/// Keys keep their order; the file's own spacing doesn't survive.
fn with_value(text: Option<&str>, path: &[&str], value: Option<serde_json::Value>) -> Result<String, String> {
    let mut root: serde_json::Value = match text {
        Some(t) if !t.trim().is_empty() => serde_json::from_str(t).map_err(|e| e.to_string())?,
        _ => serde_json::json!({ "$schema": format!("./{SCHEMA}") }),
    };
    let (last, parents) = path.split_last().ok_or("no key")?;
    let obj = root.as_object_mut().ok_or("the file isn't a JSON object")?;
    match value {
        Some(v) => {
            let mut obj = obj;
            for key in parents {
                let entry = obj.entry(key.to_string()).or_insert_with(|| serde_json::json!({}));
                obj = entry.as_object_mut().ok_or_else(|| format!("\"{key}\" isn't a JSON object"))?;
            }
            obj.insert(last.to_string(), v);
        },
        None => remove_at(obj, path),
    }
    Ok(serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?
        + "
")
}

/// `settings.json`'s `text` with what the Settings window once wrote in a
/// theme's place (the window's opacity and blur, in `elements.window`) moved
/// to its own keys (`ui.window_opacity`, `ui.window_blur`), saved so.
fn migrate(dir: &Path, text: String) -> String {
    let Some(moved) = migrated(&text) else { return text };
    if let Err(e) = std::fs::write(dir.join(SETTINGS), &moved) {
        log::warn!("settings: can't save {SETTINGS} with its window opacity moved: {e}");
    }
    moved
}

/// `text` with `elements.window`'s opacity and blur moved to `ui` (a key
/// already set there stays), or `None` when there are none.
fn migrated(text: &str) -> Option<String> {
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let window = root.get("elements")?.get("window")?.as_object()?;
    let mut out = None::<String>;
    for (old, new) in [("background_opacity", "window_opacity"), ("background_blur", "window_blur")] {
        let Some(v) = window.get(old).filter(|v| v.is_number()) else { continue };
        let mut t = out.take().unwrap_or_else(|| text.to_owned());
        if root.get("ui").and_then(|u| u.get(new)).is_none() {
            t = with_value(Some(&t), &["ui", new], Some(v.clone())).ok()?;
        }
        out = Some(with_value(Some(&t), &["elements", "window", old], None).ok()?);
    }
    out
}

/// The keys of a theme's look `settings.json` still has, which it no longer
/// applies.
fn moved_look(s: &SettingsFile) -> Vec<&'static str> {
    let set = |v: &serde_json::Value| match v {
        serde_json::Value::Null => false,
        serde_json::Value::Object(m) => !m.is_empty(),
        serde_json::Value::Array(a) => !a.is_empty(),
        _ => true,
    };
    [
        ("tokens", &s.tokens),
        ("elements", &s.elements),
        ("templates", &s.templates),
        ("animations", &s.animations),
        ("actors", &s.actors),
        ("html", &s.html),
        ("css", &s.css),
        ("icons", &s.icons),
        ("file_icons", &s.file_icons),
        ("texts", &s.texts),
        ("colors", &s.colors),
        ("terminal.colors", &s.terminal.colors),
    ]
    .into_iter()
    .filter(|(_, v)| set(v))
    .map(|(k, _)| k)
    .collect()
}

/// Removes the key at `path`, and the objects on the way that it leaves empty.
fn remove_at(obj: &mut serde_json::Map<String, serde_json::Value>, path: &[&str]) {
    match path {
        [] => {},
        [key] => {
            obj.shift_remove(*key);
        },
        [key, rest @ ..] => {
            if let Some(child) = obj.get_mut(*key).and_then(|c| c.as_object_mut()) {
                remove_at(child, rest);
                if child.is_empty() {
                    obj.shift_remove(*key);
                }
            }
        },
    }
}

/// Reads the settings and themes and applies them. On an error the
/// settings applied last stay.
fn load(cx: &mut App) {
    let l = cx.global::<Loader>();
    let (dir, mono_font, preview) = (l.dir.clone(), l.mono_font.clone(), l.preview.clone());
    let (dir, mono_font) = (dir.as_path(), &mono_font);
    let mut problems = vec![];
    let settings = match std::fs::read_to_string(dir.join(SETTINGS)) {
        Ok(text) => match serde_json::from_str::<SettingsFile>(&migrate(dir, text)) {
            Ok(s) => s,
            Err(e) => {
                set_error(Some(format!("{SETTINGS}: {e}")), cx);
                return;
            },
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SettingsFile::default(),
        Err(e) => {
            set_error(Some(format!("{SETTINGS}: {e}")), cx);
            return;
        },
    };

    let moved = moved_look(&settings);
    if !moved.is_empty() {
        problems.push(format!(
            "{SETTINGS}: {} no longer apply here, they are a theme's look: put them in a theme of yours in {THEMES}/ \
             (\"base\": \"{DEFAULT_THEME}\" starts it from {DEFAULT_THEME}; {DEFAULT_THEME} and {LIGHT_THEME} change only with Tern)",
            moved.join(", ")
        ));
    }
    let themes = all_themes(&dir.join(THEMES), &mut problems);
    let follow = |light: &str, dark: &str, cx: &mut App| -> (SharedString, Option<bool>) {
        // The system's appearance, not the one last forced on the app.
        cx.set_window_appearance(None);
        let system_dark = is_dark(cx.window_appearance());
        (if system_dark { dark } else { light }.to_owned().into(), Some(system_dark))
    };
    let (current, follows_system): (SharedString, _) = match &settings.theme {
        None => follow(LIGHT_THEME, DEFAULT_THEME, cx),
        Some(ThemeSetting::One(name)) => (name.clone().into(), None),
        Some(ThemeSetting::Pair(ThemePair { light, dark })) => follow(light, dark, cx),
    };
    let l = cx.global_mut::<Loader>();
    l.themes = themes.iter().map(|(name, t)| ThemeChoice { name: name.clone(), dark: t.ui.mode.is_dark() }).collect();
    l.current = current.clone();
    l.follows_system = follows_system;
    let wanted = preview.as_deref().unwrap_or(&current);
    let theme = match themes.iter().find(|(n, _)| n.as_ref() == wanted) {
        Some((_, t)) => t.clone(),
        None => {
            let names: Vec<&str> = themes.iter().map(|(n, _)| n.as_ref()).collect();
            problems.push(format!("no theme \"{wanted}\" (there are: {})", names.join(", ")));
            themes.into_iter().find(|(n, _)| n.as_ref() == DEFAULT_THEME).map(|(_, t)| t).expect("built-in theme")
        },
    };

    cx.global_mut::<Loader>().theme_elements = theme.elements.clone();
    let reduce_motion = settings.ui.reduce_motion.unwrap_or_else(system_reduces_motion);
    let markup = load_markup(dir, &theme, reduce_motion, &mut problems);
    let mut over = overrides(&theme, &markup.tokens, &mut problems);
    // The chat width chosen goes over the theme's column.
    if let Some(w) = settings.agents.chat_width.and_then(ChatWidth::lane_max_width) {
        over.elements.insert(("chat.lane", "max_width"), w.to_owned());
    }
    if let Some(v) = settings.ui.window_opacity {
        over.elements.insert(("window", "background_opacity"), v.clamp(0., 1.).to_string());
    }
    if let Some(v) = settings.ui.window_blur {
        over.elements.insert(("window", "background_blur"), v.max(0.).to_string());
    }
    let ui = ui_config(&theme.ui, &settings, &over);
    let palette = terminal_palette(&theme, &mut problems);
    // The daemon's directory, made as the daemon wants it: one this made
    // with the default mode would keep it from starting.
    let written = tern_mux::paths::ensure_private_dir(&tern_mux::paths::mux_dir())
        .and_then(|()| write_if_changed(&tern_mux::paths::palette_path(), &palette.to_text()));
    if let Err(e) = written {
        log::warn!("settings: can't write the daemon's palette: {e}");
    }

    let editor_font: SharedString = settings.editor.font_family.clone().map_or_else(|| mono_font.clone(), Into::into);
    let editor_size = settings.editor.font_size;
    Theme::update(cx, |t| {
        // `apply_config` keeps the highlight colors a theme leaves out: a
        // theme without `highlight` would get the last theme's editor.
        if ui.highlight.is_none() {
            t.highlight_theme = if ui.mode.is_dark() { HighlightTheme::default_dark() } else { HighlightTheme::default_light() };
        }
        t.apply_config(&Rc::new(ui.clone()));
        t.mode = ui.mode;
        // The theme's default barely shows on a black window.
        t.overlay = hsla(0., 0., 0., if ui.mode.is_dark() { 0.55 } else { 0.3 });
        if ui.mono_font_family.is_none() {
            t.mono_font_family = editor_font.clone();
        }
        if let Some(size) = editor_size {
            t.mono_font_size = px(size);
        }
    });
    // The native title bar and menus follow the theme, not the system (but
    // for a pair's own theme, which the system's appearance chose).
    if follows_system.is_none() || preview.is_some() {
        cx.set_window_appearance(Some(if ui.mode.is_dark() { WindowAppearance::Dark } else { WindowAppearance::Light }));
    }

    let (colors, rem) = (cx.theme().colors, cx.theme().font_size);
    style::check_names(&over, &colors, &mut problems);
    let mut looks = style::resolve(&over, &colors, rem, dir, &mut problems);
    let opacity = style::window_opacity(&looks);
    if opacity < 1. {
        // A see-through window: the theme's surfaces let the desktop show,
        // and so does every element drawn with them.
        Theme::update(cx, |t| see_through(&mut t.colors, opacity));
        let clear = style::resolve(&over, &cx.theme().colors, rem, dir, &mut vec![]);
        looks = style::see_through_surfaces(&looks, &clear, &colors, &cx.theme().colors);
    }
    cx.set_global(looks);
    let mut specs = crate::template::builtin();
    specs.extend(theme.templates.clone());
    specs.extend(markup.templates.clone());
    let mut animations = theme.animations.clone();
    animations.extend(markup.animations.clone());
    let actors = theme.actors.clone();
    let defs = crate::template::Defs { animations: Some(&animations), actors: Some(&actors) };
    let template_problems = problems.len();
    let templates = crate::template::compile_with(&specs, &defs, &style::Props::new(&over, &colors, dir), &mut problems);
    crate::template::set_motion(reduce_motion, settings.ui.decorations.unwrap_or(true), cx);
    templates.check_actions(cx.all_action_names(), &mut problems);
    // What the markup made reads with its file, line and column.
    for p in &mut problems[template_problems..] {
        *p = markup.locate(p);
    }
    cx.set_global(templates);
    let changed = crate::file_icons::set_overrides(&theme.icons, &theme.file_icons, dir, &mut problems);
    if !changed.is_empty() {
        bump_svg_generation();
        // The agents' logos are images, kept by the asset system.
        for path in changed.into_iter().filter(|p| !p.starts_with("icons/")) {
            ImageSource::Resource(Resource::Embedded(path.into())).remove_asset(cx);
        }
    }
    crate::template::set_texts(theme.texts.clone(), cx);
    cx.set_global(crate::dock::LayoutLock(settings.layout.locked));
    cx.set_global(crate::diff_pane::DiffSplit(settings.editor.diff_split));
    let lsp = lsp_config(&settings.lsp);
    if cx.try_global::<LspConfig>() != Some(&lsp) {
        cx.set_global(lsp);
    }
    let agents = agents_config(&settings.agents);
    let width_changed = cx.try_global::<AgentsConfig>().is_some_and(|a| a.chat_width != agents.chat_width);
    cx.set_global(agents);
    // View ▸ Chat Width checks the one in effect.
    if width_changed {
        crate::menus::install(cx);
    }
    cx.set_global(settings.browser);
    cx.set_global(ConfirmCloseRunning(settings.confirm.close_running.unwrap_or(true)));
    let home = crate::dirs::home().unwrap_or_default();
    let mut cwd = floating_root(settings.floating.cwd.as_deref(), &home);
    if !cwd.is_dir() && make_floating_dir(&cwd).is_err() {
        cwd = home.clone();
    }
    let floating = FloatingConfig { cwd };
    if cx.try_global::<FloatingConfig>() != Some(&floating) {
        cx.set_global(floating);
    }

    let t = &settings.terminal;
    let (font_family, font_size) = terminal_font(&theme.ui, t, mono_font);
    cx.set_global(TerminalLook {
        font_family,
        font_size,
        line_height: t.line_height.filter(|v| *v > 0.).unwrap_or(1.25),
        palette: Arc::new(palette),
        ctrl_v_paste: t.ctrl_v_paste.unwrap_or(true),
        clipboard_read: t.clipboard_read,
    });
    // The chat's look for the web page, which draws it with the same templates.
    let look = crate::web_look::build(cx);
    if let Err(e) = write_if_changed(&tern_mux::paths::web_look_path(), &look.to_string()) {
        log::warn!("settings: can't write the web page's chat look: {e}");
    }

    set_error((!problems.is_empty()).then(|| problems.join("; ")), cx);
    cx.refresh_windows();
}

/// Whether the system asks for less motion (macOS: Reduce Motion).
#[cfg(target_os = "macos")]
fn system_reduces_motion() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    let Some(class) = AnyClass::get(c"NSWorkspace") else { return false };
    // SAFETY: `sharedWorkspace` and `accessibilityDisplayShouldReduceMotion` take no arguments and give an object and a BOOL.
    unsafe {
        let workspace: *mut AnyObject = msg_send![class, sharedWorkspace];
        !workspace.is_null() && msg_send![workspace, accessibilityDisplayShouldReduceMotion]
    }
}

#[cfg(not(target_os = "macos"))]
fn system_reduces_motion() -> bool {
    false
}

/// The theme colors parts of the window are filled with, at `opacity` of
/// their own. Menus, dialogs and what's drawn over a surface keep theirs.
fn see_through(c: &mut ThemeColor, opacity: f32) {
    for color in [
        &mut c.background,
        &mut c.sidebar,
        &mut c.title_bar,
        &mut c.status_bar,
        &mut c.tab_bar,
        &mut c.tab,
        &mut c.tab_active,
        &mut c.list,
        &mut c.list_even,
        &mut c.list_head,
        &mut c.table,
        &mut c.table_even,
        &mut c.table_head,
        &mut c.table_foot,
    ] {
        color.a *= opacity;
    }
}

fn set_error(error: Option<String>, cx: &mut App) {
    if let Some(e) = &error {
        log::warn!("settings: {e}");
    }
    cx.set_global(SettingsStatus { error: error.map(Into::into) });
    cx.refresh_windows();
}

/// Built-in theme sets kept as files, in the `themes/*.json` format:
/// "Dark" and "Light", Tern's own (in the Codex app's colors).
const BUILTIN_SETS: [&str; 1] = [include_str!("themes/default.json")];

/// The themes Tern comes with: those in `BUILTIN_SETS`.
fn builtin_themes() -> Vec<(SharedString, TernTheme)> {
    BUILTIN_SETS
        .into_iter()
        .flat_map(|set| raw_theme_set(set).expect("built-in theme set"))
        .map(|t| parse_theme(t).expect("built-in theme"))
        .collect()
}

/// A light palette (One Light's ANSI colors) on the light theme's white.
fn light_terminal() -> TerminalColors {
    let ansi = [
        0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x0184bc, 0xa626a4, 0x0997b3, 0xa0a1a7, //
        0x4f525e, 0xca1243, 0x3e953a, 0x986801, 0x4078f2, 0x9a3bb0, 0x0e7c8b, 0x202227,
    ]
    .map(|h| Rgb { r: (h >> 16) as u8, g: (h >> 8) as u8, b: h as u8 });
    let hex = |h: u32| Rgb { r: (h >> 16) as u8, g: (h >> 8) as u8, b: h as u8 };
    colors_of(&Palette::new(ansi, hex(0x383a42), hex(0xffffff), hex(0x526fff), hex(0xc9d7f5), hex(0x9a9ca5)))
}

/// Every color of `p`, as settings would name it.
fn colors_of(p: &Palette) -> TerminalColors {
    let h = |c: Rgb| Some(format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b));
    let a = p.ansi();
    TerminalColors {
        background: h(p.background),
        foreground: h(p.foreground),
        cursor: h(p.cursor),
        selection: h(p.selection),
        dim_foreground: h(p.dim_foreground),
        black: h(a[0]),
        red: h(a[1]),
        green: h(a[2]),
        yellow: h(a[3]),
        blue: h(a[4]),
        magenta: h(a[5]),
        cyan: h(a[6]),
        white: h(a[7]),
        bright_black: h(a[8]),
        bright_red: h(a[9]),
        bright_green: h(a[10]),
        bright_yellow: h(a[11]),
        bright_blue: h(a[12]),
        bright_magenta: h(a[13]),
        bright_cyan: h(a[14]),
        bright_white: h(a[15]),
    }
}

impl TerminalColors {
    /// The colors in palette order: the five special ones, then ANSI 0..16.
    fn slots(&self) -> [(&'static str, &Option<String>); 21] {
        [
            ("background", &self.background),
            ("foreground", &self.foreground),
            ("cursor", &self.cursor),
            ("selection", &self.selection),
            ("dim_foreground", &self.dim_foreground),
            ("black", &self.black),
            ("red", &self.red),
            ("green", &self.green),
            ("yellow", &self.yellow),
            ("blue", &self.blue),
            ("magenta", &self.magenta),
            ("cyan", &self.cyan),
            ("white", &self.white),
            ("bright_black", &self.bright_black),
            ("bright_red", &self.bright_red),
            ("bright_green", &self.bright_green),
            ("bright_yellow", &self.bright_yellow),
            ("bright_blue", &self.bright_blue),
            ("bright_magenta", &self.bright_magenta),
            ("bright_cyan", &self.bright_cyan),
            ("bright_white", &self.bright_white),
        ]
    }
}

/// The theme's terminal palette with the settings' colors over it. A theme
/// without one gets the dark or light palette on its own background and
/// text colors.
fn terminal_palette(theme: &TernTheme, problems: &mut Vec<String>) -> Palette {
    let base = if theme.ui.mode.is_dark() { colors_of(&Palette::default()) } else { light_terminal() };
    let derived = derive_from_ui(&theme.ui);
    let mut out: [Rgb; 21] = [Rgb { r: 0, g: 0, b: 0 }; 21];
    for (i, ((name, b), ((_, d), (_, t)))) in base.slots().iter().zip(derived.slots().iter().zip(theme.terminal.slots())).enumerate() {
        let pick = [t, d, b].into_iter().flatten().find_map(|v| match parse_hex(v) {
            Some(c) => Some(c),
            None => {
                problems.push(format!("terminal color {name}: \"{v}\" is not #rrggbb"));
                None
            },
        });
        // `base` names every color, so only a broken built-in gets here.
        out[i] = pick.unwrap_or(Rgb { r: 0, g: 0, b: 0 });
    }
    let mut ansi = [out[5]; 16];
    ansi.copy_from_slice(&out[5..]);
    Palette::new(ansi, out[1], out[0], out[2], out[3], out[4])
}

/// A terminal's background and text from a UI theme's, for themes that
/// give no terminal colors.
fn derive_from_ui(ui: &ThemeConfig) -> TerminalColors {
    let hex = |v: &Option<SharedString>| {
        let c = try_parse_color(v.as_deref()?).ok()?.to_rgb();
        let b = |x: f32| (x * 255.).round() as u8;
        Some(format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b)))
    };
    TerminalColors { background: hex(&ui.colors.background), foreground: hex(&ui.colors.foreground), ..Default::default() }
}

/// UI colors made from a terminal palette, for a theme that gives only
/// that (as herdr's themes do): the window takes the terminal's background
/// and text, a border and dimmed text between them, and its blue for what is
/// selected. With whether the background is dark; `None` without both a
/// background and a text color.
fn ui_from_terminal(t: &TerminalColors) -> Option<(serde_json::Map<String, serde_json::Value>, bool)> {
    let get = |c: &Option<String>| c.as_deref().and_then(parse_hex);
    let (bg, fg) = (get(&t.background)?, get(&t.foreground)?);
    let defaults = |dark: bool| if dark { colors_of(&Palette::default()) } else { light_terminal() };
    let dark = Palette { background: bg, ..Palette::default() }.is_dark();
    let d = defaults(dark);
    let or = |c: &Option<String>, def: &Option<String>| get(c).or_else(|| get(def)).unwrap_or(fg);
    let (blue, red, green, yellow, cyan) =
        (or(&t.blue, &d.blue), or(&t.red, &d.red), or(&t.green, &d.green), or(&t.yellow, &d.yellow), or(&t.cyan, &d.cyan));
    let selection = get(&t.selection).unwrap_or_else(|| mix(bg, blue, 0.3));
    let cursor = get(&t.cursor).unwrap_or(fg);
    // `amount` of the way from `a` to `b`.
    fn mix(a: Rgb, b: Rgb, amount: f32) -> Rgb {
        let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * amount).round() as u8;
        Rgb { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b) }
    }
    let hex = |c: Rgb| serde_json::Value::String(format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b));
    let (raised, bar, hover, line, muted) = (mix(bg, fg, 0.06), mix(bg, fg, 0.04), mix(bg, fg, 0.1), mix(bg, fg, 0.16), mix(bg, fg, 0.6));
    let on_blue = if dark { bg } else { Rgb { r: 0xff, g: 0xff, b: 0xff } };
    let colors = [
        ("background", bg),
        ("foreground", fg),
        ("border", line),
        ("input.border", mix(bg, fg, 0.22)),
        ("ring", blue),
        ("caret", cursor),
        ("selection.background", selection),
        ("muted.background", raised),
        ("muted.foreground", muted),
        ("accent.background", hover),
        ("accent.foreground", fg),
        ("primary.background", blue),
        ("primary.hover.background", mix(blue, fg, 0.12)),
        ("primary.active.background", mix(blue, bg, 0.12)),
        ("primary.foreground", on_blue),
        ("secondary.background", raised),
        ("secondary.hover.background", hover),
        ("secondary.active.background", line),
        ("secondary.foreground", fg),
        ("popover.background", raised),
        ("popover.foreground", fg),
        ("title_bar.background", bar),
        ("title_bar.border", line),
        ("status_bar.background", bar),
        ("status_bar.border", line),
        ("window.border", line),
        ("sidebar.background", bar),
        ("sidebar.foreground", fg),
        ("sidebar.border", line),
        ("sidebar.accent.background", hover),
        ("sidebar.accent.foreground", fg),
        ("tab_bar.background", bar),
        ("tab.background", bar),
        ("tab.foreground", muted),
        ("tab.active.background", bg),
        ("tab.active.foreground", fg),
        ("list.background", bg),
        ("list.even.background", bg),
        ("list.hover.background", raised),
        ("list.active.background", mix(bg, blue, 0.2)),
        ("list.active.border", blue),
        ("scrollbar.thumb.background", mix(bg, fg, 0.25)),
        ("scrollbar.thumb.hover.background", mix(bg, fg, 0.35)),
        ("link", blue),
        ("danger.background", red),
        ("danger.foreground", on_blue),
        ("success.background", green),
        ("success.foreground", on_blue),
        ("warning.background", yellow),
        ("warning.foreground", on_blue),
        ("info.background", cyan),
        ("info.foreground", on_blue),
        ("base.blue", blue),
        ("base.red", red),
        ("base.green", green),
        ("base.yellow", yellow),
        ("base.cyan", cyan),
    ];
    Some((colors.into_iter().map(|(k, c)| (k.to_owned(), hex(c))).collect(), dark))
}

/// `tokens` and `elements` as the style resolver takes them. A value that is
/// neither a number nor a string is reported and left out.
fn overrides<'a>(theme: &'a TernTheme, css_tokens: &'a BTreeMap<String, serde_json::Value>, problems: &mut Vec<String>) -> Overrides<'a> {
    let mut over = Overrides::default();
    // The theme's first, so its stylesheets' tokens go over them.
    static NONE: BTreeMap<String, BTreeMap<String, serde_json::Value>> = BTreeMap::new();
    for (tokens, elements) in [(&theme.tokens, &theme.elements), (css_tokens, &NONE)] {
        for (name, v) in tokens {
            match style::raw(v) {
                Some(raw) => _ = over.tokens.insert(name.as_str(), raw),
                None => problems.push(format!("tokens.{name}: a value is a number or a string")),
            }
        }
        for (el, props) in elements {
            for (prop, v) in props {
                match style::raw(v) {
                    Some(raw) => _ = over.elements.insert((el.as_str(), prop.as_str()), raw),
                    None => problems.push(format!("elements.{el}.{prop}: a value is a number or a string")),
                }
            }
        }
    }
    over
}

/// Reads the HTML and CSS files the theme names into templates, tokens and
/// keyframes.
fn load_markup(dir: &Path, theme: &TernTheme, reduce_motion: bool, problems: &mut Vec<String>) -> crate::template::Markup {
    let mut read = |names: Vec<&String>| -> Vec<crate::template::MarkupSource> {
        let mut out = vec![];
        for name in names {
            match std::fs::read_to_string(dir.join(name)) {
                Ok(text) => out.push(crate::template::MarkupSource { file: name.clone(), text }),
                Err(e) => problems.push(format!("{name}: can't read it: {e}")),
            }
        }
        out
    };
    let html = read(theme.html.iter().collect());
    let css = read(theme.css.iter().collect());
    if html.is_empty() && css.is_empty() {
        return crate::template::Markup::default();
    }
    crate::template::compile_markup(&html, &css, crate::template::Media { reduce_motion }, problems)
}

/// The terminal's font family and size: the settings', else the theme's
/// monospace font (`mono_font.family`, `mono_font.size`), else `mono_font`
/// at 13.
fn terminal_font(theme: &ThemeConfig, t: &TerminalSettings, mono_font: &str) -> (SharedString, Pixels) {
    let family = match (&t.font_family, &theme.mono_font_family) {
        (Some(f), _) => f.clone().into(),
        (None, Some(f)) => f.clone(),
        (None, None) => mono_font.to_string().into(),
    };
    let size = t.font_size.or(theme.mono_font_size).filter(|v| *v > 0.).unwrap_or(13.);
    (family, px(size))
}

/// The theme's UI config with the settings' fonts over it, and its corner
/// radii from the tokens.
fn ui_config(theme: &ThemeConfig, s: &SettingsFile, over: &Overrides) -> ThemeConfig {
    let mut config = theme.clone();
    if let Some(f) = &s.ui.font_family {
        config.font_family = Some(f.clone().into());
    }
    if let Some(size) = s.ui.font_size.filter(|v| *v > 0.) {
        config.font_size = Some(size);
    }
    if let Some(f) = &s.editor.font_family {
        config.mono_font_family = Some(f.clone().into());
    }
    if let Some(size) = s.editor.font_size.filter(|v| *v > 0.) {
        config.mono_font_size = Some(size);
    }
    // `apply_config` keeps what a config leaves out, so a theme naming no
    // font, corners or shadow would show the last theme's: name the defaults.
    let default = Theme::default();
    config.font_family.get_or_insert(default.font_family);
    config.font_size.get_or_insert(f32::from(default.font_size));
    config.mono_font_size.get_or_insert(f32::from(default.mono_font_size));
    config.radius.get_or_insert(f32::from(default.radius) as usize);
    config.radius_lg.get_or_insert(f32::from(default.radius_lg) as usize);
    config.shadow.get_or_insert(default.shadow);
    let rem = px(config.font_size.unwrap_or(16.));
    if let Some(r) = style::token_px(over, "radius", rem).filter(|v| *v >= px(0.)) {
        config.radius = Some(f32::from(r).round() as usize);
    }
    if let Some(r) = style::token_px(over, "radius_lg", rem).filter(|v| *v >= px(0.)) {
        config.radius_lg = Some(f32::from(r).round() as usize);
    }
    config
}

/// The themes Tern comes with and those in `dir/*.json` (each file a theme
/// set: `{"name": …, "themes": [{"name": …, "mode": "dark", "colors": {…},
/// "terminal": {…}}]}`), with what is wrong in them. Tern's own themes ship
/// with it and stay as they are: a theme of the user's of one of their
/// names is left out. A theme with `"base"` is laid over that theme
/// (Tern's or one of the user's), so it starts from it.
fn all_themes(dir: &Path, problems: &mut Vec<String>) -> Vec<(SharedString, TernTheme)> {
    let builtin_raw: Vec<serde_json::Value> =
        BUILTIN_SETS.into_iter().flat_map(|set| raw_theme_set(set).expect("built-in theme set")).collect();
    let mut themes = builtin_themes();
    let builtin_names: Vec<SharedString> = themes.iter().map(|(n, _)| n.clone()).collect();

    // The user's, by name (a later file's over an earlier one's), in order.
    let mut user: Vec<(String, String, serde_json::Value)> = vec![];
    for (file, raw) in user_raw_themes(dir, problems) {
        let Some(name) = raw.get("name").and_then(|n| n.as_str()).map(str::to_owned) else {
            problems.push(format!("{THEMES}/{file}: a theme has no \"name\""));
            continue;
        };
        if let Some(own) = builtin_names.iter().find(|n| n.eq_ignore_ascii_case(&name)) {
            problems.push(format!(
                "{THEMES}/{file}: \"{name}\" is a theme Tern comes with, which changes only with Tern; \
                 give yours another name (with \"base\": \"{own}\" to start from it)"
            ));
            continue;
        }
        user.retain(|(n, _, _)| *n != name);
        user.push((name, file, raw));
    }

    for (name, file, _) in &user {
        let mut chain = vec![];
        match resolve_theme(name, &user, &builtin_raw, &mut chain).and_then(parse_theme) {
            Ok((name, theme)) => themes.push((name, theme)),
            Err(e) => problems.push(format!("{THEMES}/{file}: {name}: {e}")),
        }
    }
    themes
}

/// Theme `name` of the user's with its `base` laid under it, all the way
/// down. `chain` holds the themes on the way, to catch one based on itself.
fn resolve_theme(
    name: &str,
    user: &[(String, String, serde_json::Value)],
    builtin: &[serde_json::Value],
    chain: &mut Vec<String>,
) -> Result<serde_json::Value, String> {
    if chain.iter().any(|n| n == name) {
        chain.push(name.to_owned());
        return Err(format!("its \"base\" comes back to it ({})", chain.join(" → ")));
    }
    chain.push(name.to_owned());
    let named = |v: &serde_json::Value| v.get("name").and_then(|n| n.as_str()) == Some(name);
    let mut theme = match user.iter().find(|(n, _, _)| n == name) {
        Some((_, _, v)) => v.clone(),
        None => match builtin.iter().find(|v| named(v)) {
            Some(v) => return Ok(v.clone()),
            None => {
                let mut names: Vec<&str> = builtin.iter().filter_map(|v| v.get("name")?.as_str()).collect();
                names.extend(user.iter().map(|(n, _, _)| n.as_str()));
                return Err(format!("no theme \"{name}\" to start from (there are: {})", names.join(", ")));
            },
        },
    };
    let Some(base) = theme.as_object_mut().and_then(|t| t.shift_remove("base")) else { return Ok(theme) };
    let base = base.as_str().ok_or("\"base\" is a theme's name")?.to_owned();
    let under = resolve_theme(&base, user, builtin, chain)?;
    Ok(merge_theme(under, theme))
}

/// `over` laid over its base theme `under`: objects merge key by key all
/// the way down, but a template, keyframe set or actor is replaced whole,
/// and `html` and `css` add to the base's files.
fn merge_theme(under: serde_json::Value, over: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    fn deep(under: Value, over: Value) -> Value {
        match (under, over) {
            (Value::Object(mut u), Value::Object(o)) => {
                for (k, v) in o {
                    let merged = match u.shift_remove(&k) {
                        Some(old) => deep(old, v),
                        None => v,
                    };
                    u.insert(k, merged);
                }
                Value::Object(u)
            },
            (_, over) => over,
        }
    }
    let (mut u, o) = match (under, over) {
        (Value::Object(u), Value::Object(o)) => (u, o),
        (_, over) => return over,
    };
    for (k, v) in o {
        let merged = match (k.as_str(), u.shift_remove(&k)) {
            (_, None) => v,
            ("templates" | "animations" | "actors", Some(Value::Object(mut old))) => match v {
                Value::Object(new) => {
                    old.extend(new);
                    Value::Object(old)
                },
                v => v,
            },
            ("html" | "css", Some(Value::Array(mut old))) => match v {
                Value::Array(new) => {
                    old.extend(new);
                    Value::Array(old)
                },
                v => v,
            },
            (_, Some(old)) => deep(old, v),
        };
        u.insert(k, merged);
    }
    Value::Object(u)
}

/// The themes in `dir/*.json` as written, each with its file's name.
fn user_raw_themes(dir: &Path, problems: &mut Vec<String>) -> Vec<(String, serde_json::Value)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    files.sort();
    let mut out = vec![];
    for path in files {
        let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| raw_theme_set(&text)) {
            Ok(themes) => out.extend(themes.into_iter().map(|t| (file.clone(), t))),
            Err(e) => problems.push(format!("{THEMES}/{file}: {e}")),
        }
    }
    out
}

/// The themes of a theme set as written.
fn raw_theme_set(text: &str) -> Result<Vec<serde_json::Value>, String> {
    let mut set: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    match set.get_mut("themes").map(serde_json::Value::take) {
        Some(serde_json::Value::Array(themes)) => Ok(themes),
        _ => Err("no \"themes\" list".into()),
    }
}

#[cfg(test)]
fn parse_theme_set(text: &str) -> Result<Vec<(SharedString, TernTheme)>, String> {
    raw_theme_set(text)?.into_iter().map(parse_theme).collect()
}

/// A theme as written (with its base laid under it) as Tern applies it.
fn parse_theme(mut theme: serde_json::Value) -> Result<(SharedString, TernTheme), String> {
    let theme = &mut theme;
    let terminal = match theme.as_object_mut().and_then(|t| t.remove("terminal")) {
        Some(t) => serde_json::from_value::<TerminalColors>(t).map_err(|e| format!("terminal: {e}"))?,
        None => TerminalColors::default(),
    };
    let mut take = |key: &str| theme.as_object_mut().and_then(|t| t.remove(key));
    let tokens = match take("tokens") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("tokens: {e}"))?,
        None => BTreeMap::new(),
    };
    let elements = match take("elements") {
        Some(e) => serde_json::from_value(e).map_err(|e| format!("elements: {e}"))?,
        None => BTreeMap::new(),
    };
    let templates = match take("templates") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("templates: {e}"))?,
        None => BTreeMap::new(),
    };
    let animations = match take("animations") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("animations: {e}"))?,
        None => BTreeMap::new(),
    };
    let actors = match take("actors") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("actors: {e}"))?,
        None => BTreeMap::new(),
    };
    let html = match take("html") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("html: {e}"))?,
        None => vec![],
    };
    let css = match take("css") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("css: {e}"))?,
        None => vec![],
    };
    let icons = match take("icons") {
        Some(i) => serde_json::from_value(i).map_err(|e| format!("icons: {e}"))?,
        None => BTreeMap::new(),
    };
    let file_icons = match take("file_icons") {
        Some(i) => serde_json::from_value(i).map_err(|e| format!("file_icons: {e}"))?,
        None => BTreeMap::new(),
    };
    let texts = match take("texts") {
        Some(t) => serde_json::from_value(t).map_err(|e| format!("texts: {e}"))?,
        None => BTreeMap::new(),
    };
    if let Some(t) = theme.as_object_mut()
        && !t.contains_key("colors")
        && let Some((colors, dark)) = ui_from_terminal(&terminal)
    {
        t.insert("colors".into(), colors.into());
        t.entry("mode").or_insert_with(|| if dark { "dark" } else { "light" }.into());
    }
    let ui: ThemeConfig = serde_json::from_value(theme.take()).map_err(|e| e.to_string())?;
    Ok((ui.name.clone(), TernTheme { ui, terminal, tokens, elements, templates, animations, actors, html, css, icons, file_icons, texts }))
}

/// The schema, the README, a `settings.json` to start from when there is
/// none, and the built-in themes in `reference/`.
fn write_reference_files(dir: &Path, cx: &App) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.join(THEMES))?;
    std::fs::create_dir_all(dir.join(REFERENCE))?;
    let schema = serde_json::to_value(schemars::schema_for!(SettingsFile)).unwrap_or_default();
    write_if_changed(&dir.join(SCHEMA), &serde_json::to_string_pretty(&schema).unwrap_or_default())?;
    write_if_changed(&dir.join(THEME_SCHEMA), &serde_json::to_string_pretty(&theme_schema()).unwrap_or_default())?;
    write_if_changed(&dir.join(REFERENCE).join(ELEMENTS_DOC), &elements_doc())?;
    write_if_changed(&dir.join(REFERENCE).join("templates.json"), crate::template::builtin_text())?;
    let (html, css) = crate::template::builtin_markup();
    write_if_changed(&dir.join(REFERENCE).join("templates.html"), &html)?;
    write_if_changed(&dir.join(REFERENCE).join("templates.css"), &css)?;
    write_if_changed(&dir.join(REFERENCE).join("language-servers.json"), tern_lsp::builtin_text())?;
    write_if_changed(&dir.join(REFERENCE).join("actions.md"), &actions_doc(cx))?;
    write_if_changed(&dir.join(README), &readme(dir))?;
    let settings = dir.join(SETTINGS);
    if !settings.exists() {
        std::fs::write(&settings, format!("{{\n  \"$schema\": \"./{SCHEMA}\"\n}}\n"))?;
    }
    for (name, theme) in builtin_themes() {
        let mut ui = serde_json::to_value(&theme.ui).unwrap_or_default();
        if let Some(obj) = ui.as_object_mut() {
            obj.insert("name".into(), format!("My {name}").into());
            obj.insert("terminal".into(), terminal_json(&theme.terminal));
        }
        let set = serde_json::json!({ "name": format!("My {name}"), "themes": [ui] });
        let file = format!("{}.json", name.to_lowercase().replace(' ', "-"));
        write_if_changed(&dir.join(REFERENCE).join(file), &serde_json::to_string_pretty(&set).unwrap_or_default())?;
    }
    Ok(())
}

/// Every action a template's `action` may name.
fn actions_doc(cx: &App) -> String {
    let mut names: Vec<&str> = cx.all_action_names().to_vec();
    names.sort_unstable();
    let mut out = String::from(
        "# Actions\n\nWhat a menu entry's or a button's `\"action\"` may name in `templates` (see `README.md`). \
         Actions that take values (Open Recent) can't be named.\n\n",
    );
    for n in names {
        out.push_str(&format!("- `{n}`\n"));
    }
    out
}

/// `theme.schema.json`: a theme set, its themes' `base`, `name`, `mode`,
/// `tokens` and `elements` checked, the rest as the README tells.
fn theme_schema() -> serde_json::Value {
    let (tokens, elements) = style_schema();
    serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "Tern theme set",
        "type": "object",
        "required": ["themes"],
        "properties": {
            "$schema": { "type": "string" },
            "name": { "description": "The set's name.", "type": "string" },
            "themes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {
                        "name": { "description": "The theme's name, as `theme` in settings.json names it. Not one of Tern's own (Dark, Light).", "type": "string" },
                        "base": { "description": "A theme to start from (Dark, Light, or one of yours): what this one leaves out is that one's.", "type": "string" },
                        "mode": { "enum": ["dark", "light"] },
                        "tokens": tokens,
                        "elements": elements,
                    },
                },
            },
        },
    })
}

/// The schema of `tokens` and `elements`: every built-in token, element
/// and property with its default, so an editor completes and checks them.
fn style_schema() -> (serde_json::Value, serde_json::Value) {
    use serde_json::json;
    let any = json!(["number", "string"]);
    let tokens: serde_json::Map<String, serde_json::Value> = style::TOKENS
        .iter()
        .map(|(name, default, about)| (name.to_string(), json!({ "description": format!("{about}. Default: {default}"), "type": any })))
        .collect();
    let elements: serde_json::Map<String, serde_json::Value> = style::ELEMENTS
        .iter()
        .map(|e| {
            let props: serde_json::Map<String, serde_json::Value> = e
                .props()
                .map(|(name, kind, default)| {
                    let shown = if default.is_empty() { "none" } else { default };
                    let what = match kind {
                        style::Kind::Len => "A size: pixels, \"Npx\" or \"Nrem\"",
                        style::Kind::Color => "A color",
                        style::Kind::Num => "A number",
                        style::Kind::Text => "Text",
                    };
                    let ty = if *kind == style::Kind::Color || *kind == style::Kind::Text { json!("string") } else { any.clone() };
                    let gui = if style::GUI_ONLY.contains(name) { "GUI only: " } else { "" };
                    (name.to_string(), json!({ "description": format!("{gui}{what}, or \"$name\". Default: {shown}"), "type": ty }))
                })
                .collect();
            (e.name.to_string(), json!({ "description": e.about, "type": "object", "properties": props, "additionalProperties": false }))
        })
        .collect();
    (
        json!({
            "description": "Shared values that elements point at with \"$name\": the built-in ones below or new ones of your own.",
            "type": "object",
            "properties": tokens,
            "additionalProperties": any,
        }),
        json!({
            "description": "Each element's own properties over its defaults. See reference/elements.md.",
            "type": "object",
            "properties": elements,
            "additionalProperties": false,
        }),
    )
}

/// `reference/elements.md`: the tokens and every element's properties with
/// their defaults.
fn elements_doc() -> String {
    let mut out = String::from(
        "# Tokens and elements\n\n\
         Tern rewrites this file on every start. Set tokens and element properties in\n\
         `settings.json` (`tokens`, `elements`); see `../README.md`.\n\n## Tokens\n\n\
         | Token | Default | Used for |\n|---|---|---|\n",
    );
    for (name, default, about) in style::TOKENS {
        out += &format!("| `{name}` | `{default}` | {about} |\n");
    }
    out += "\n## Elements\n";
    for e in style::ELEMENTS {
        out += &format!("\n### `{}`\n\n{}.\n\n| Property | Default |\n|---|---|\n", e.name, e.about);
        for (name, _, default) in e.props() {
            let shown = if default.is_empty() { "none".to_owned() } else { format!("`{default}`") };
            let gui = if style::GUI_ONLY.contains(name) { " (GUI only)" } else { "" };
            out += &format!("| `{name}` | {shown}{gui} |\n");
        }
    }
    out
}

fn terminal_json(t: &TerminalColors) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    for (name, v) in t.slots() {
        if let Some(v) = v {
            m.insert(name.into(), v.clone().into());
        }
    }
    serde_json::Value::Object(m)
}

fn write_if_changed(path: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

fn readme(dir: &Path) -> String {
    format!(
        "# Tern settings

This folder ({dir}) configures Tern. Saving a file here applies it at once;
if it can't be read, Tern keeps what it applied last and shows why in the
status bar. Tern rewrites `README.md`, `{SCHEMA}`, `{THEME_SCHEMA}` and `reference/`
on every start: edit `{SETTINGS}` and `themes/` only.

`{SETTINGS}` holds your preferences (theme, fonts, sizes, agents); how the
window looks (colors, sizes, templates, icons, texts, motion) is a theme's, in
`themes/` (see \"Themes\"). \"{DEFAULT_THEME}\" and \"{LIGHT_THEME}\" come with Tern
and change only with it: to change how Tern looks, make a theme of your own
that starts from one of them with `\"base\"`.

## {SETTINGS}

Every key is optional. `{SCHEMA}` lists them all with their meaning.

```json
{{
  \"$schema\": \"./{SCHEMA}\",
  \"theme\": \"{DEFAULT_THEME}\",
  \"ui\": {{ \"font_size\": 15 }},
  \"editor\": {{ \"font_family\": \"JetBrains Mono\", \"font_size\": 13 }},
  \"terminal\": {{
    \"font_family\": \"JetBrains Mono\",
    \"font_size\": 13,
    \"line_height\": 1.3
  }}
}}
```

- `theme`: \"{DEFAULT_THEME}\", \"{LIGHT_THEME}\", or the `name` of a theme in `themes/`
  (left out: \"{LIGHT_THEME}\" or \"{DEFAULT_THEME}\" as the system's appearance is).
  Tern's theme picker (Cmd-K Cmd-T, Ctrl-Shift-K Ctrl-Shift-T on Windows and
  Linux) writes this key and leaves the rest of the file as it is.
- `ui.window_opacity`, `ui.window_blur`: a see-through window (see
  \"See-through window\"), over the theme's.

## A theme's look

A theme in `themes/` (see \"Themes\") takes these keys besides its name:

- `base`: the theme it starts from (\"{DEFAULT_THEME}\", \"{LIGHT_THEME}\" or one of
  yours): what it leaves out is that one's, and changes when that one does
  (with a new Tern, for Tern's own).
- `mode`: `dark` or `light`.
- `colors`: UI colors, by theme key. The keys are the
  properties of `colors` in the built-in themes in `reference/`; the common ones: `background` (panels,
  editor, terminal area), `foreground`, `muted.foreground` (secondary text),
  `border`, `title_bar.background` (window chrome, title bar, tool strips),
  `tab_bar.background`, `tab.active.background`, `sidebar.background`,
  `list.hover.background`, `list.active.background`, `primary.background`,
  `success.background` / `warning.background` / `danger.background` (git
  added / modified / deleted).
- `tokens` and `elements`: see \"Elements\" below.
- `terminal`: the terminal's colors: `background`, `foreground`, `cursor`, `selection`,
  `dim_foreground` and the 16 ANSI colors (`black` … `white`,
  `bright_black` … `bright_white`), each `#rrggbb`.
- `templates`, `html`, `css`, `animations`, `actors`, `icons`, `file_icons`,
  `texts`: see below.

Every example below is of keys in such a theme.

## Elements

Every part of the window Tern draws is an element with its own properties:
`explorer.row` has `height`, `padding_left`, `font_size`, `text`,
`hover_background`, …; `title_bar` has `height`, `background`, `error_text`,
…. `reference/{ELEMENTS_DOC}` lists them all with their defaults.

Out of the box most properties point at a shared token, so the window stays
consistent: `explorer.row`, `changes.row` and `scratches.row` all have
`\"height\": \"$row_height\"`. So there are two ways to change things:

- Change a token, and every element that points at it follows:
  `\"tokens\": {{ \"row_height\": 24 }}`.
- Give one element its own value, and only it changes:
  `\"elements\": {{ \"changes.row\": {{ \"height\": 28 }} }}`.

To keep some elements alike, make a token of your own and point them at it:

```json
\"tokens\": {{ \"list_text\": \"#d0d0d0\" }},
\"elements\": {{
  \"explorer.row\": {{ \"text\": \"$list_text\" }},
  \"scratches.row\": {{ \"text\": \"$list_text\" }}
}}
```

Every element also takes the full set of box properties, unset until you
give them: `visible` (0 hides it), `width`, `height`, `min_*` / `max_*`,
`padding` (and `padding_x`, `padding_y`, `padding_top` … by side), `margin`
(same), `gap`, `radius` (and `radius_top_left` … by corner), `border_width`
(and `border_top_width` … by side), `border` (its color), `background`,
`text`, `font_family`, `font_size`, `font_weight`, `italic`, `line_height`,
`opacity`, `shadow` (`sm`, `md`, `lg`, `xl`, `none`), `text_transform`
(`uppercase`, `lowercase`, `capitalize`, `none`, for the labels Tern writes)
and `line_clamp` (wraps text, cut with an ellipsis after that many lines).
A size can be `\"auto\"`: the content's, also where the element sets one.
Panel headers have `title` to replace their text. `pane` has `focused_border`;
`pane.title` (`visible: 1`) puts the tab's name on the pane's top edge.

A theme's `tokens` and `elements` change sizes and shapes, not only colors.

A value is a number (pixels), `\"Npx\"`, `\"Nrem\"` (scales with
`ui.font_size`), a color (`#rrggbb`, `#rrggbbaa`, `blue-500/50`,
`transparent`), text, or `\"$name\"`: a token, another element's property
(`\"$explorer.row.height\"`), or a theme color by its key
(`\"$muted.foreground\"`, `\"$tab_bar.background\"`). A color `\"$name/NN\"` is
that color at NN% of its opacity (`\"$primary/15\"`).

## Templates

Templates and elements describe structure and look for any front end. The
properties only a GUI can draw (`radius`, `shadow`, `opacity`, background
images) are marked \"GUI only\" in `{SCHEMA}` and `reference/{ELEMENTS_DOC}`;
other front ends ignore them.

Where things go is in a theme's `templates`: the window's
parts as trees of boxes. `reference/templates.json` holds the built-in ones;
copy one into `templates` under its name and change it. A box takes an element's
properties (`\"element\"`) and its own (`\"style\"`), lines up its `children`
(`\"layout\"`: `column`, `row`, `wrap`, or `fit`: one row of the children that
fit whole, the others hidden from the end; `align`, `justify`, `grow`, `fill`), can
sit over its parent (`\"position\": {{\"top\": 0, \"right\": 8}}`, or a
number the code gives, `\"top\": \"{{bar_top}}\"`; `z`, `overlay`), show only when a condition holds (`\"when\": \"focused && tabs > 1\"`),
change while one does (`\"states\": {{\"focused\": {{\"border\": \"$accent\"}}}}`),
or split into panels you resize (`\"split\": \"row\"`, with `size`, `min`, `max`,
`fixed` on the panels). Leaves are text (`\"text\": \"{{title}}\"`), another
template (`\"use\"`), an icon (`\"icon\": \"folder-open\"`, a Lucide
name Tern bundles; one it doesn't bundle is a problem), a button (`\"button\"`, with `icon`, `label`, `tooltip`, `variant`, `size`,
`selected`, `disabled`, `loading`), or a piece Tern draws (`\"slot\"`). A list
the code gives is drawn with `\"each\"` and `\"item\"`; the `children` of an
`each` come after its entries.

| Template | Values | Slots |
|---|---|---|
| `window` | `workspace`, `title_bar_border` (a line runs under the title bar: its button shows while the layout is edited) | `welcome`, `workspace` |
| `workspace` | `explorer`, `scratches`, `changes`, `shells`, `history`, `system`, `usage`, `path` | `left_strip`, `agents`, `explorer`, `scratches`, `center`, `changes`, `shells`, `history`, `system`, `usage` |
| `title_bar` | `title`, `background`, `settings_error`, `settings_key`, `caffeine_icon`, `caffeine_tooltip`, `caffeine_on` (the keep-awake cup, lit unless Off; its menu is `menu.caffeine`), `update` (the offer's label, when a new version is offered), `editing_layout` (the layout is edited: its Done button and the title bar line's button show), `title_bar_border` (a line runs under the title bar), `has_widgets` (its `widgets` button opens `widgets.popover`); list `parts` (`part`, `icon`, `on`, `tooltip`) | |
| `workspace_status` | `has_repo`, `files`, `clean`, `added`, `removed`, `services`, `services_on`; list `ports` (`port`); frames `changes` (shows the Changes panel), `services` (the Services panel), `port` (opens it in the browser) | |
| `widgets.list` | list `widgets` (`part`, `icon`, `label`, `on`; frame `widget`: a click shows the widget or puts it away, a drag drops it in the layout) | |
| `widgets.popover` | | `widgets` (`widgets.list`) |
| `pane` | `focused`, `focus_line`, `vertical`, `title`, `tabs`, `borders` (drawn with its borders: not in a panel group without them; its splits' lines follow it) | `tab_bar`, `vertical_tabs`, `content`, `drop_overlay` |
| `pane.body` | as `pane` | as `pane` |
| `panel_header` | `part`, `title`, `count`, `tabbed` (a tab already says its name) | `buttons`, `search` (the explorer's, when tabbed) |
| `explorer.header`, `changes.header`, `scratches.header`, `shells.header` | as `panel_header` | as `panel_header` |
| `explorer.header.buttons`, `changes.header.buttons`, `scratches.header.buttons` | `hide_key`; `refreshing` (changes) | |
| `explorer.row` | `indent`, `folder`, `open`, `selected`, `cursor`, `cut`, `editing`, `name`, `name_color`, `agent_edited` (an agent changed it; `claude` is its old name), `git` | `icon`, `field` |
| `changes.repo` | `indent`, `folder`, `open`, `name`, `branch`, `detail`, `error`, `files`, `check_icon`, `check_tooltip` | |
| `changes.file` | `indent`, `selected`, `name`, `name_color`, `dir`, `status`, `check_icon` | `icon` |
| `scratches.row` | `indent`, `selected`, `name`, `age` | `icon` |
| `shells.row` | `indent`, `selected`, `command`, `agent` (with several agents), `age` | `icon` |
| `file_header` | `name`, `dirty`, `markdown`, `image`, `preview`, `diff`, `preview_key`, `open_external_key` | |
| `terminal` | `background` (the palette's, with `terminal.background_opacity`), `find` (the find bar is open), `remote` (a phone has it) | `grid` |
| `terminal.find` | `count`, `error`, `case`, `word`, `regex` | `input` |
| `viewer` | as `file_header`; `message` | `diff`, `image`, `preview`, `editor` (the one it shows) |
| `diff_pane` | `message` | `diff` |
| `diff_pane.mode` (after the file name in its header) | `split` | |
| `scratch` | `message` | `editor` |
| `explorer` | `tabbed`, `no_match` (its search finds nothing) | `header`, `list`, `search` (when not tabbed) |
| `explorer.search` | frame `search_box` (a click goes in the field) | `field` |
| `changes`, `changes.empty` | `empty`, `refreshing`; as `changes.commit` | `header`, `list`, `input` |
| `changes.commit` | `amend_icon`, `count_text`, `can_commit`, `committing`, `commit_key`, `done`, `error` | `input` (the message) |
| `git_log`, `git_log.toolbar` | `message`, `loading`, `repos`, `repo`, `branch`, `user`, `count_text`; as `git_log.details` | `input` (the search), `list`, `files` |
| `git_log.row` | `selected`, `subject`, `author`, `date`; list `refs` (`name`, `head`, `remote`, `tag`) | `graph` |
| `git_log.details` | `selected`, `subject`, `body`, `hash`, `short`, `author`, `email`, `date`, `committer` (when not the author), `commit_date`, `files_text`; list `refs` | `files` |
| `git_log.file` | `selected`, `name`, `name_color`, `dir`, `status` | `icon` |
| `scratches`, `scratches.empty` | `empty`, `new_key` | `header`, `list` |
| `shells`, `shells.empty` | `empty` | `header`, `list` |
| `history`, `history.empty` | `empty`, `empty_text` | `header`, `crumb`, `search`, `list` |
| `history.header.buttons` | `filtered` (some agents are hidden), `reading`; frames `view` (its menu is `menu.history_view`), `refresh`, `hide` | |
| `history.crumb` | `inside` (a folder is listed, not all of them), `label`, `worktree`, `path`; frame `back` (out to every folder) | |
| `history.folder` | `label`, `count`, `age`, `worktree` (under its repository), `current` (where the active tab works), `indent`; frame `row` (lists its sessions) | |
| `history.group` | `label`, `tip`, `count`, `open`; frame `row` (a click folds it) | |
| `history.row` | `title`, `age`, `who`, `preview`, `agent`, `msgs`, `model`, `folder`, `branch`, `meta` (those joined), `path`, `first_prompt`, `selected` (it shows `history.details`); frames `row` (a click opens it, a double click resumes it in a chat), `resume_chat`, `resume_term`, `open_log`; its menu is `menu.history_session` | `icon` |
| `history.more` | `label`; frame `row` (reads older sessions) | |
| `panel_group` | `empty`, `edit` (the layout is edited; the header shows then, or while the group is empty so it can be closed) | `header`, `content` |
| `widget.chrome` | `part`, `title`; frame `close` (puts the widget away), a `handle` box drags it | `content` |
| `panel_group.header` | `part` (the group's name, `group-<n>`), `title` | `buttons` |
| `panel_group.seam` | | |
| `panel.edit` | `part`, `title` (the panel under it) | |
| `panel_group.header.buttons` | `grid`, `tabs`, `stack` (the layout it has), `border` (it has its borders); buttons `grid`, `tabs`, `stack`, `border`, `close` | |
| `panel_group.empty` | | |
| `split.cell` (a part at a line of a split: the panels side by side or one under another) | `left`, `top` (a line is wanted on that side), `left_border`, `top_border` (what is across that line is bordered), `border` (the part is: not a panel group without borders) | `content` |
| `usage`, `usage.item` | `name`, `note`, `open`; list `limits` (as `usage.item.limit`): the account the shown Claude tab runs as, else the first one turned on | `icon` |
| `usage.item.limit`, `usage.card.limit`, `usage.bar` | `name`, `short`, `used` (0 to 100), `rest`, `used_text`, `left`, `resets`, `warning`, `critical`, `has_pace`, `pace`, `pace_rest`, `pace_text` | |
| `usage.card` | `title`, `updated`, `plan`, `email`, `error`, `extra`, `reading`; list `limits` (as `usage.card.limit`); list `accounts` (as `usage.card.account`: `name`, `detail`, `shown`, `active`, `last`, `removable`, `switch_tip`) | `icon` |
| `system`, `system.empty` | `ready`, `cpu_text`, `cpu_critical`; the memory's `used` (0 to 100), `rest`, `text`, `warning`, `critical`, `mem_detail` (`12.3 GB of 32.0 GB`); list `cpu` (one per sample, oldest first: `used`, `rest`, `text`, `warning`, `critical`) | |
| `tool_strip`, `tool_strip.left`, `tool_strip.right` | list `parts` (`part`, `icon`, `on`, `tooltip`) | |
| `drag_chip` | `label`, `icon` | |
| `drag_group` | `text`, `group_color` | |
| `pane_tab_bar` | `wrap`, `overflows`, `panes`, `zoomed`, `corner`, `borders` (as `pane`); list `items` | `scrollbar` |
| `pane_tab_bar.tab`, `vertical_tabs.tab` | `label`, `active`, `preview`, `grouped`, `badge`, `group_color`, `lone_draft` (the only tab, an empty new thread: closing it does nothing) | `icon` |
| `vertical_tabs` | as `pane_tab_bar` | |
| `agents` | list `items` | `header`, `footer` |
| `agents.footer` | | |
| `agents.header.buttons` | `new_session_key`, `filtering`, `pick_count`, `pick_alert`, `home` (the floating workspace's folder) | |
| `agents.folder` | `folder`, `name`, `wt_name` (a worktree's), `active`, `open`, `buttons`, `close_key` | |
| `agents.tab` | `label`, `active`, `shown`, `working`, `status`, `status_icon`, `status_color`, `buttons`, `close_key`, `recent` (it has `say` or `doing`), `say` (the last paragraph of its latest reply), `say_lines` (how many lines of it to show, `agents.reply_lines`), `doing` (its tool call after it) | `icon` |
| `welcome` | `recents`, `open_key`, `new_window_key`, `close_key`, `switch_key`; list `recent` | |
| `welcome.recent` | `name`, `path` | |
| `settings` | `title`, `subtitle`; lists `sections`, `rows` | `extra` |
| `settings.nav_item` | `label`, `icon`, `active` | |
| `settings.row` (slots `icon`: an agent's logo, `field`: its arguments) | `title`, `description`, `problem`, `value`, `default`, `switch`, `on`, `stepper`, `changed`, `at_min`, `at_max`, `action`, `busy` | |
| `settings.remote` | `link`, `dns_link`, `copy_label`, `copy_icon`, `busy` | `qr` |
| `dialog.trash` | `question` | |
| `dialog.restart` | `message` | |
| `dialog.restart.footer` | `at_launch` | |
| `dialog.delete_scratch` | `name` | |
| `dialog.remove_account` | `name` | |
| `dialog.diff_preview` | `height` | `diff` |
| `dialog.chat_image` | `height`, `many`, `name`, `zoom` | `image` |
| `dialog.image_preview` | `height` | `image` |
| `dialog.name`, `dialog.claude_args` | | `field` |
| `dialog.theme` | | `list` |
| `dialog.pick_account` | `note`; list `accounts` (as `dialog.pick_account.item`: `key`, `name`, `detail`, `usage`) | |
| `palette` | `search`, `case`, `word`, `regex`, `status`, `error`, `empty`, `enter_label`, `escape_label` | `input`, `list` |
| `palette.command` | `selected`, `title`, `key` | |
| `palette.file` | `name`, `dir`, `count` | `icon` |
| `palette.match` | `selected`, `line`, `mono`; list `parts` (`text`, `hit`) | |
| `palette.path` | `selected`; lists `name`, `dir` (`text`, `hit`) | `icon` |
| `menu.explorer` | `on_entry`, `can_paste`, `reveal` | |
| `menu.scratch` | `reveal` | |
| `menu.new_scratch` | list `kinds` (`label`, `ext`) | |
| `menu.workspace_tab` | `single`, `reveal`; list `windows` (`label`) | |
| `menu.pane_layout` | `panes`; list `presets` (`label`, `on`) | |
| `menu.tab_layout` | list `layouts` (`label`, `on`) | |
| `right_panel` | the dock that is a row of tabs (`tabbed`): `empty`; list `tabs` (as `right_panel.tab`); buttons `add` (opens `menu.right_panel`), `to_editor` (the shown panel becomes a tab of the editor); frame `end` (its empty space moves the window) | `content` |
| `right_panel.tab` | `label`, `icon`, `part`, `active`; button `close` | |
| `right_panel.empty` | list `parts` (`label`, `icon`, `on`, `key`: the letter that opens it; frame `open`) | |
| `new_tab` | the menu of the tabs' +: `searching`, `gear_on`, `note`; lists `tools` (`icon`, `cursor`; frame `tool`), `agents` (`name`, `key`, `cursor`, slot `icon`; frame `agent`), `hits` (`label`, `detail`, `cursor`, slot `icon`; frame `hit`); frames `menu`, `main`, `gear` | `input`, `side` |
| `new_tab.agent` | the menu beside an agent: list `ways` (`icon`, `label`, `cursor`, `line`; frame `way`) | |
| `new_tab.tools` | the menu beside the gear: `none_hidden`; lists `shown` (frame `tool`), `hidden` (frame `hidden_tool`), as `new_tab.tools.row`; frame `hide` | |
| `new_tab.tools.row` | `icon`, `label`, `key`, `on`, `locked`, `cursor` | |
| `details` | the details card: `name`, `place_icon`, `place_detail`, `reveal`; lists `git`, `scripts` (as `details.row`), `services` (`name`, `port`); frames `card`, `place`, `load` (the machine's lines: a click opens the Resources card) | |
| `details.row` | `icon`, `label`, `detail`, `note`, `ahead`, `files`, `added`, `removed`, `quiet`, `busy`, `can`, `more`, `open`; frames `split`, `go`, `more` (opens `details.menu`) | |
| `details.menu` | `wide`, `searches`, `none`, `empty`; list `items` (`icon`, `label`, `note`, `line`, `off`, `cursor`, `script`; frame `item`) | `input` |
| `menu.right_panel` | list `parts` (`label`, `icon`, `on`; button `open`) | |
| `menu.tab` | `others`, `right`, `file_tabs`, `grouped`, `renamable`, `mutable`, `muted`, `to_chat`, `to_terminal`, `diff_file`, `has_path`, `reveal`; lists `groups` (`title`, `color`), `layouts` | |
| `menu.tab_group` | `collapsed`, `all`; list `colors` (`label`, `color`, `on`) | |
| `menu.tab_bar` | as `menu.pane_layout` and `menu.tab_layout`; `has_widgets`; lists `widgets` (`label`, `on`), `flags` (`label`, `flag`, `on`) | |
| `menu.caffeine` | `status`; list `modes` (`label`, `detail`, `on`) | |
| `menu.tabs` | list `tabs` (`label`, `on`) | |
| `menu.git_log_filter` | list `options` (`label`, `on`) | |
| `menu.part` | `part`, `floating`, `popped`, `can_float`, `can_window` | |
| `part_window` | | `part` |

`\"element\"` on a `\"use\"` gives the used template's root that element, and
`$element` inside it names it (`\"$element.count_gap\"`): the three panel
headers are `panel_header` used with their own element (see Moving panels).

The side panels draw each row they show with a row template (`explorer.row`,
`changes.repo`, `changes.file`, `scratches.row`). A row's `indent` is its
element's `padding_left` plus its `indent` for each level it is nested; its
`name_color` is the git status color (unset in the explorer for a file git
doesn't report, so the row's text color shows). A header's buttons are the
`<header>.buttons` template, put in the header's `buttons` slot.

A dialog's message is template `dialog.<name>` and its buttons
`dialog.<name>.footer` (its title and frame are Tern's). A `\"wrap\": true` box
wraps its text at its width. A menu is template `menu.<name>`; its root's
children are the entries: `{{\"separator\": true}}`, `{{\"action\":
\"file_tree::NewFile\", \"label\": \"New File…\"}}` (runs that action and shows
its key), `{{\"button\": \"close\", \"label\": \"Close\"}}` (Tern attaches what it
does by name), both with `icon`, `selected` (a check) and `disabled`; `\"text\"`
(a line that can't be clicked), a box with a `label` and `children` (a
submenu), `each` and `use` (another menu's entries). A `button` with
`children` draws them as its item. A `button` with an `action` runs it when
clicked, in any template; one with `\"menu\": \"file\"` opens menu template
`menu.file` under it instead, a menu of your own (a menu bar is a row of them).

A slot you leave out is not drawn. Mistakes show in the status bar.

### In any template

Some values and buttons belong to the app, so every template has them, in any
bar or panel. The values: `caffeine_icon`, `caffeine_tooltip`, `caffeine_on`,
`settings_key`, `open_key`, `update`,
`editing_layout`, `title_bar_border`, `window_title`, `window_maximized`,
`background_status`, `settings_error`, and `explorer_on`, `changes_on`, `scratches_on`,
`shells_on`, `services_on`, `system_on`, `usage_on`, `agents_on` (that panel shows).
The buttons, by name: `caffeine` (opens `menu.caffeine`), `settings`,
`update`, `edit_done`, `title_bar_border`,
`new_tab_menu` and `pane_layout_menu` (the focused pane's), `window_minimize`,
`window_maximize` and `window_close`. With `\"title_bar.controls\": {{ \"visible\": 0 }}`
in `elements`, the window's own three are left out (on macOS, its traffic lights),
so a template can put these buttons anywhere. Menus read the values too.

```json
{{ \"button\": \"caffeine\", \"size\": \"small\", \"icon\": \"{{caffeine_icon}}\", \"selected\": \"caffeine_on\", \"tooltip\": \"{{caffeine_tooltip}}\" }}
```

Each dock of the `workspace` template that shows gives where it is, in pixels
from the window's top left corner: `dock_<name>_left`, `_right`, `_top`,
`_bottom`, `_width` and `_height` (`dock_start_right`); a hidden dock gives
none. So a part of `window` or `title_bar` lines up with a dock, and follows it
as it is resized:

```json
{{ \"when\": \"dock_start_width\", \"position\": {{ \"top\": 0, \"left\": 0 }}, \"style\": {{ \"width\": \"{{dock_start_right}}\", \"height\": \"$title_bar.height\", \"background\": \"$sidebar.background\" }} }}
```

A button with an `action` goes anywhere too, and acts on the focused pane or
the workspace: `workspace::ToggleExplorer` (with `\"selected\": \"explorer_on\"`),
`workspace::SplitRight`, `workspace::ClosePane`, `workspace::NewShellTab`,
`workspace::RefreshChanges`, `file_tree::NewFile`, `file_tree::Refresh`. `reference/actions.md` lists them all.

### Icons

A theme's `icons` replaces an icon everywhere it is drawn:
in templates, the ones Tern picks (file types, the tool strips, tabs) and the
window's own buttons. A key is an icon's name, or a path for an agent's logo
(`agents/claude.svg`); a value is another bundled icon or a `.svg` file (absolute,
`~/…`, or relative to this folder). An icon takes the color of where it is drawn;
an agent's logo is drawn as an image, so its SVG sets its own colors.

```json
\"icons\": {{ \"folder\": \"folder-open\", \"agents/claude.svg\": \"icons/my-claude.svg\" }}
```

### Inside the editor and diffs

The code itself is drawn line by line, not from a template, so it is set with
elements. `editor` takes box properties (`padding`, `font_size`, `line_height`) and
`line_numbers`, `folding`, `whitespace`, `gutter_padding`, `cursor` (`bar`, `block`,
`underline`), `cursor_width`, `cursor_blink`, `tab_size`, `hard_tabs`, `indent_guides`.
`diff` takes `line_numbers`,
`syntax_highlight`, `change_background`, `hover`, `hunk_separator`, `change_indicator`,
the colors `added` and `removed`, and `context_lines`.

```json
\"elements\": {{
  \"editor\": {{ \"line_numbers\": 0, \"whitespace\": 1, \"line_height\": 24, \"padding_left\": 12 }},
  \"diff\": {{ \"change_indicator\": \"bars\", \"hover\": \"line\", \"added\": \"#2ea04380\" }}
}}
```

`file_icons` sets a kind of file's icon and color: by its whole name, by `.ext`,
by a folder's `name/`, or `/` for every folder.

```json
\"file_icons\": {{ \".rs\": {{ \"icon\": \"icons/rust.svg\", \"color\": \"#dea584\" }}, \"/\": {{ \"color\": \"#e5b95c\" }} }}
```

`texts` writes something else in place of a text Tern shows, in templates,
tooltips and menus, by the whole text as shown:
`\"texts\": {{ \"No agents running\": \"Chưa có agent\" }}`.

To change one place only, use a template. A condition compares text too:
`\"when\": \"part == \\\"explorer\\\"\"`. In `tool_strip` and `title_bar`, each of `parts`
has `part`; `agents.tab`, `pane_tab_bar.tab` and `vertical_tabs.tab` have `kind`
(`agent`, `shell`, `file`, `scratch`, `diff`, `log`, `chat`) to put in place of the
`icon` slot.

### Moving panels

The explorer, scratches, changes, shells, system and usage panels sit in docks and can be dragged
between them by their headers at any time (unless `layout.locked`), or from anywhere on them
while the layout is edited (View ▸ Edit Layout draws `panel.edit` over each). Adding panel groups
(their seams' + buttons) and dropping on a group's sides, which makes a new one, wait for Edit
Layout. In a template:

- `\"part\": \"explorer\"` draws a movable view where it sits by default
  (`explorer`, `scratches`, `changes`, `shells`, `system`, `usage`, `workspace_status`). Give it `\"drag\": false` (or a
  condition on the values its `when` reads) to pin it. `\"widget\": true` makes it a widget: a small
  part the Widgets list (window menu, or the title bar's Widgets button) shows, hides and drags into
  any panel group, drawn in `widget.chrome` (a grip and a close button over its right end on hover),
  never stacked as a tab.
- `\"dock\": \"left\"` with a `split` is an area that holds parts; its
  children are the parts it starts with. `accepts` lists the part names or
  kinds it takes (`[\"panel\"]`; none listed: nothing can be dropped in).
  `zones` say where a dropped part goes: `before` / `after` (next to the
  parts there, along the dock), `edges` (on a part's side: it splits, across
  the dock too) and `stack` (onto a part: they share one area, with a
  `dock_tabs` row of tabs to pick the one shown). With `edges` or `stack`,
  the zone under the pointer lights up; else a part's halves do. `empty`
  is `hide` (an empty dock takes no room and shows a thin drop strip only
  while a part it takes is dragged) or `keep`. `strip` (`left` or
  `right`) is the tool strip whose buttons show this dock's parts; a dock
  needs one. Its children are `part`s only.
  `part_size` is the size a part gets when it arrives from another dock.
- `\"handle\": true` on a box inside a part makes it the grip (a stack's
  tabs are grips too). The built-in headers use `panel_header`. Dragging shows each zone as the `drop_zone`
  element (`drop_zone.hover` under the pointer). Colors take `$name/NN`: the
  color at NN% of its opacity.
- `\"dock\": \"center\"` is the dock of the panes (no children, `split` or
  `strip`): `zones` `edges` lets a dragged tab split a pane, `stack` lets it
  join one; with `\"accepts\": [\"pane\"]`, a whole pane drags by its tab
  bar's empty space, to another pane's side or onto it (its tabs join).
  Part names or kinds in its `accepts` (`[\"pane\", \"panel\"]`) put those
  panels among the panes: dropped on a pane's side (with `edges`) a panel
  splits it, and tabs, panes and panels go on its own sides. Its strip
  button stays with the dock it came from; Dock in its header menu, or
  dragging it onto a dock, sends it back.
- A panel let go outside every drop zone floats over the workspace, where
  it was let go (its header's right-click menu, `menu.part`, has Float and
  Dock too). It moves by its header, resizes from its sides and corners, and
  docks again when dropped on a zone or with Dock (back to the dock it came
  from, whose tool strip keeps its button). It is drawn as the `floating`
  element: `width` and `height` are its size when it starts floating,
  `min_width` and `min_height` the least it resizes to, `grip` how wide its
  resizing edges are. `\"float\": false` (or a condition) on a `part` keeps it
  in the docks.
- **Move to New Window** in a panel's header menu, or letting its header go
  outside the main window, puts it in an OS window of
  its own (GUI only), drawn with the `part_window` template (the `part`
  slot; element `part_window`). Its window's place and size are kept; closing
  the window, or Dock in its header menu, docks the panel again, Float
  floats it over the workspace again. Hiding the panel (its strip button)
  closes the window until it shows again. `\"window\": false` (or a
  condition) on a `part` keeps it in the main window.
- **View > New Panel** adds an empty panel (a panel group) floating over
  the workspace. Like any panel it moves by its header, floats, docks, goes
  among the panes or into a window of its own, and resizes; panels dragged
  onto it go in it. Its header's buttons say how it lays them out: `grid`
  (dropped on a panel's side it splits it, onto it they stack as tabs, as in
  the editor's panes), `tabs` (all of them as tabs) or `stack` (one under
  another). Groups go into groups. Closing it puts its panels back: in its
  place when it sits in a dock's split, else in their default docks. Drawn
  with the `panel_group` templates.
- `\"attach\": false` (or a condition) on a `part` keeps other panels from
  being dropped onto it to stack with it (they still go on its sides). The
  built-in explorer and changes panels take nothing onto them.
- `\"layout\": {{\"locked\": true}}` in `{SETTINGS}` turns off moving and
  resizing the panels in docks, floating or in their own windows, and dragging whole panes. Tab
  drags aren't locked.

Where the panels are is kept per workspace and per template (the `workspace`
template and the names of its docks), so another theme with other docks has its
own arrangement and switching back restores the first. Only an arrangement you
changed is kept: until then the template's defaults and start sizes apply, and
a template you edit changes the layout. A panel a template no longer places is
put back in the first dock that takes it, with a note in the status bar.
**View > Reset Layout** drops the arrangement of the current template and goes
back to its defaults.

A `workspace` template copied from an older build that has `\"use\":
\"workspace.left\"` must be updated: that template is gone, the docks replaced
it. Copy the new `workspace` from `reference/templates.json`.

### Motion

Any box can move and change as an HTML element does with CSS. A theme's
`animations` names keyframe sets; a box runs one with
`\"animation\"`:

```json
\"animations\": {{
  \"pulse\": {{ \"0%\": {{ \"opacity\": 1, \"scale\": 1 }}, \"50%\": {{ \"opacity\": 0.6, \"scale\": 1.08 }}, \"100%\": {{ \"opacity\": 1, \"scale\": 1 }} }}
}}
{{ \"when\": \"working\", \"icon\": \"bot\", \"animation\": \"pulse 1.2s infinite ease-in-out\" }}
```

- A stop is `from`, `to`, a percent (`\"40%\"`, or `\"20%, 60%\"`). Its properties are any
  box property that is a color, a length or a number (`background`, `text`,
  `border`, `width`, `padding_left`, `radius`, `opacity`, …) and the transform
  channels `translate_x`, `translate_y` (pixels), `scale`, `rotate` (degrees).
  A property a set leaves out at 0% or 100% starts or ends at the box's own.
- `animation` is a shorthand (`\"name 1.2s 0.5s infinite alternate both ease-in-out\"`:
  the first time is the duration, the second the delay), an object
  (`name`, `duration` seconds, `delay`, `iteration` a count or `\"infinite\"`,
  `direction` `normal`/`reverse`/`alternate`/`alternate-reverse`, `easing`,
  `fill` `none`/`forwards`/`backwards`/`both`, `play`: a condition, the
  animation runs only while it holds and waits otherwise; `hover` is the pointer
  over the box), or a list of them. The duration is 1 s unless given. An
  easing is `linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`,
  `steps(N)` or `cubic-bezier(a,b,c,d)`, applied over each run of the set.
- It starts when the box first shows: when its `when` starts to hold, as an
  element entering the page does.
- `\"transition\"` eases a property to its new value when a `states` entry
  starts or stops to hold (`hover` too) or a `\"{{name}}\"` changes, instead of
  jumping: `\"background 0.15s ease-out, opacity 0.2s\"`, `\"all 0.2s\"`, or objects
  (`property`, `duration`, `delay`, `easing`). Default 0.2 s.
- `\"on\": {{\"click\": \"pop 0.3s\", \"hover\": \"…\", \"appear\": \"…\"}}` runs a
  keyframe set once on that event; a value is an `animation`'s. A box with a
  `frame` takes `click` as well; `hover` needs no frame.
- What moves where: every box takes the properties and `translate_x/y`
  (the box moves without moving what is around it). `scale` resizes a box
  around its middle when it has a `width` and `height`; an icon scales and
  rotates itself; a box, text and a ring don't rotate (gpui can't turn them).
  Buttons, switches and a bare slot take no motion.
- One clock serves all windows; a box that moves asks for a frame after each
  one, and nothing asks while nothing moves. `ui.reduce_motion: true` (or
  macOS's Reduce Motion setting) jumps animations to their end and stops the
  endless ones. What a box is doing is kept per window, so redraws don't
  restart it; it starts again when the theme or settings change.

### Pictures and actors

`\"image\": \"images/grass.png\"` draws a PNG, SVG or GIF (an animated GIF plays
by itself) fitted in the box (give it a `width` and `height` in `style`); a
path is absolute, `~/…` or relative to this folder.

A theme's `actors` are small figures that move over a
stage: the box an `\"actor\": \"rabbit\"` leaf is in (give that box `position`
edges to size it, e.g. all four 0 to cover its parent). A stage and its
figure take no mouse event but a click on the figure itself.

```json
\"actors\": {{ \"rabbit\": {{
  \"size\": [40, 40],
  \"looks\": {{
    \"sit\": {{ \"image\": \"images/rabbit-sit.gif\" }},
    \"run\": {{ \"sprite\": \"images/rabbit-run.png\", \"frames\": 6, \"fps\": 12 }}
  }},
  \"faces\": \"right\",
  \"moves\": [
    {{ \"do\": \"rest\", \"look\": \"sit\", \"at\": [0.1, 1], \"for\": [20, 60] }},
    {{ \"do\": \"wander\", \"look\": \"run\", \"rest_look\": \"sit\", \"speed\": 120, \"pause\": [2, 6], \"times\": [2, 5] }},
    {{ \"do\": \"visit\", \"look\": \"run\", \"path\": \"across\", \"speed\": 220 }}
  ],
  \"order\": \"random\",
  \"click\": {{ \"do\": \"flee\", \"look\": \"run\", \"speed\": 400, \"then\": \"rest\" }}
}} }}
```

- `looks` are what it shows: `image` (PNG, SVG, GIF) or `sprite` (a PNG sheet
  of `frames` equal frames side by side, at `fps`; `\"loop\": false` plays it
  once). A look is drawn mirrored when the figure moves against the way it
  `faces` (`left` or `right`); an SVG isn't mirrored.
- `moves` run one after another, forever (`order`: `list` or `random`):
  `rest` stays at `at` for `for` seconds (a number or `[min, max]`);
  `wander` runs to random points, pausing `pause` seconds, `times` times;
  `patrol` runs `from` to `to` and back, `times` times; `visit` leaves its
  place along `path` (`\"across\"`: out one side of the stage and in from the
  other; or a list of points) and comes back; `hop` jumps on an arc to `to`,
  `height` pixels high. Points are `[x, y]` in the stage: 0 to 1 is a
  fraction of it, more (or `\"40px\"`, `\"50%\"`) pixels; `y` is where the feet
  are. `speed` is pixels per second. `look` shows while it moves, `rest_look`
  while it stands (default the first look). Walking to a place uses the look
  of the first moving move.
- `click` is what a click on the figure does: any move, or `flee` (a `wander`
  once, away from the pointer), then `then`: `rest` (back to its place, then
  its moves go on from the first `rest`) or `continue`. A click while it
  reacts starts the reaction again.
- A stage that changes size keeps the figure's place in it. After a sleep
  or a long gap the moves missed aren't replayed: it goes on from the next one.
- `\"ui\": {{\"decorations\": false}}` hides every actor. A missing file, an
  unknown look or a bad point is a problem in the status bar; the rest draws.

### Templates in HTML and CSS

A theme can write templates as HTML with a CSS stylesheet
instead of JSON: `\"html\": [\"ui/agents.html\"]` and `\"css\": [\"ui/theme.css\"]`
(paths relative to this folder; saving one reloads like any config file).
They become the same templates, so docks, slots, frames, `{{name}}` holes,
conditions, themes and motion work the same. It is a syntax, not a browser:
what the template engine has no place for is a problem in the status bar with
its file, line and column (`ui/agents.html:12:5: …`), never silently dropped.
`reference/templates.html` and `reference/templates.css` are the built-in
templates written this way, to copy from.

A theme's `templates` are over the built-in ones, and its HTML over those
(its base's files first). Every stylesheet applies to every HTML file (a
`<style>` in an HTML file last); a `<template>` of a name given twice is a
problem.

Each top-level `<template name=\"agents.tab\">…</template>` holds one element,
the template's root. Elements:

| HTML | Template node |
|---|---|
| `<div>`, `<span>`, `<section>`, `<header>`, `<footer>`, `<main>`, `<nav>`, `<aside>`, `<article>`, `<ul>`, `<ol>`, `<li>`, `<p>`, `<h1>`–`<h6>` | a box. An element with only text is a `text` node; text beside elements is a text node of its own |
| `<img src=\"images/x.png\"/>` | `image` |
| `<icon name=\"folder-open\"/>` | `icon` (`{{name}}` for one the code gives) |
| `<button name=\"close\" icon=\"x\" variant=\"ghost\" size=\"xsmall\" tooltip=\"…\" action=\"workspace::X\" menu=\"file\" selected disabled=\"busy\" loading>label</button>` | `button` (the label is its text, or `label=\"…\"` when it has child elements) |
| `<switch name=\"x\" selected=\"on\" disabled tooltip=\"…\"/>` | `switch` |
| `<slot name=\"icon\"/>` | `slot` |
| `<use template=\"pane.body\" element=\"agents.tab\"/>` | `use` |
| `<actor name=\"rabbit\"/>` | `actor` |
| `<ring value=\"{{pct}}\"/>` | `ring` |
| `<each list=\"items\"><div>…</div><after>…</after></each>` | `each` with the first element as its `item`; what is in `<after>` is `children` |
| `<separator/>`, `<menu-item action=\"file_tree::NewFile\" label=\"…\" icon=\"…\">` | menu entries; `<menu-item label=\"Sub\">` with children is a submenu |

`class` and `id` pick CSS rules. `selected`, `disabled`, `loading` and the `data-*` flags
below are on with no value (or `\"true\"`), off with `\"false\"`, or a condition.
Attributes of template behavior: `data-when`, `data-frame`, `data-element`,
`data-part`, `data-kind`, `data-dock` with `data-accepts` and `data-zones`
(names separated by spaces), `data-strip`, `data-empty`, `data-split`,
`data-size`, `data-min`, `data-max`, `data-part-size`, `data-fixed`,
`data-handle`, `data-drag`, `data-float`, `data-window`, `data-attach`,
`data-group`, `data-shimmer`, `data-grouped`, `data-tabbed`, `data-widget`, `data-overlay`, `data-border-under`,
`data-layout=\"fit\"`, and `data-on-click`, `data-on-hover`, `data-on-appear`
(an animation: `data-on-click=\"pop 0.3s\"`). The `style=\"…\"` attribute is not
supported; give the element a class.

CSS:

- Selectors: type, `.class`, `#id`, `[attr]`, `[attr=value]`, descendant and
  child (`>`) combinators, `:not(.x)`, with the specificity and source order of
  CSS. Pseudo-classes are on the last part of a selector and become the
  template's conditions: `:hover` is `hover`, `:active` is `active`, `:focus` is
  `focused`, `:checked` is `selected`, and `:state(a && !b)` is any condition
  of the template (`:state(hover:stab)`, `:state(tabs > 1)`). `:hover:not(:active)`
  is `hover && !active`. The rules of one condition make one `states` entry.
  `!important`, sibling combinators, pseudo-elements and other pseudo-classes are problems.
- Box properties: `display: flex|none`, `flex-direction` (`row`, `column`),
  `flex-wrap: wrap` (with `row`: `layout: wrap`), `align-items`,
  `justify-content`, `flex-grow`, `flex-shrink`, `width`/`height` (both
  `100%` is `fill`; other `%` is a problem), `min-*`, `max-*`, `padding`,
  `margin` (one to four values; `-inline` and `-block` are `padding_x`/`_y`),
  `gap`, `position: absolute` with `top`, `right`, `bottom`, `left` (a number
  of px, rem, or `{{name}}`), `z-index`, `overflow: hidden` (`clip`), `white-space:
  nowrap` (`nowrap`) or `normal` (`wrap`), `text-overflow: ellipsis` (`truncate`).
- Look: `background` and `background-color`, `background-image: url(…)`,
  `background-size`, `color`, `border` (width, `solid`, color) and
  `border-width`, `border-color`, `border-<side>-width`, `border-radius`
  (and per corner), `box-shadow` (`none`, `sm`, `md`, `lg`, `xl`, or a CSS
  shadow whose blur picks the size), `opacity`, `font-family` (one name),
  `font-size`, `font-weight`, `font-style`, `line-height`, `text-transform`,
  `-webkit-line-clamp`. A style property CSS has no name for is
  `-tern-<name>` (`-tern-track`, `-tern-spin`, `-tern-visible`,
  `-tern-background-image-opacity`); `-tern-element: \"pane_tab_bar.tab_active\"`
  takes an element's properties (in a rule or a state).
- Values: `12px`, `0.5rem` (zero needs no unit), `auto`, `#rrggbb`,
  `#rrggbbaa`, `rgb()`/`rgba()`, `transparent`, `{{name}}` (a value the code gives),
  `var(--name)` (a token or theme value: `.` is written `--` and `_` is `-`, so
  `$row_height` is `var(--row-height)`, `$agents.tab.gap` is
  `var(--agents--tab--gap)`, `$muted.foreground` is `var(--muted--foreground)`),
  or a string, which is read as written (`\"$primary/15\"`). Units `s`, `ms`
  and `deg` are for motion. `cursor`, `float`, `grid`, `calc()`, `color-mix()` and
  `hsl()` are problems.
- Tokens: `:root {{ --row-height: 28px; --text-muted: #8b8d93 }}` defines
  `tokens` (over the theme's own `tokens`).
- Motion: `@keyframes pulse {{ from {{ opacity: 1 }} 50% {{ opacity: 0.5; transform:
  scale(1.1) }} }}` is an entry of `animations` (a stop takes the properties
  above, and `transform` with `translate()`, `translateX()`, `translateY()`,
  `scale(n)`, `rotate(Ndeg)`); `animation: pulse 1.2s infinite ease-in-out`
  and `transition: background-color 0.15s ease-out, opacity 0.2s` are the
  shorthands of `animation` and `transition` (a list with commas;
  `-tern-animation-play: hover` makes the animation play only while that holds).
  `transform` outside `@keyframes` is a problem. `@media (prefers-reduced-motion:
  reduce)` (or `no-preference`) holds rules for when `ui.reduce_motion` (or the
  system's setting) is on (or off). Other at-rules are problems.

```html
<template name=\"agents.tab\">
  <div class=\"tab\" data-frame=\"tab\" data-element=\"agents.tab\" data-group=\"stab\">
    <slot name=\"icon\"/>
    <span class=\"label\">{{label}}</span>
  </div>
</template>
```
```css
.tab {{ flex-direction: row; align-items: center; transition: background-color 0.18s ease-out }}
.tab:hover:not(:active) {{ background: var(--agents--tab--hover-background) }}
.label {{ flex-grow: 1; white-space: nowrap; text-overflow: ellipsis }}
```

### Background images

`window`, `agents`, `workspace`, `explorer`, `changes`, `scratches`, `shells`, `vertical_tabs`,
`welcome` and `terminal` can show an image behind their content (so can any
box of a template, through its `style`): `background_image` (a path:
absolute, `~/…`, or relative to this folder), `background_image_fit` (`cover`,
`contain`, `fill`, `scale_down`, `none`) and `background_image_opacity` (0 to
1). An image shows only where what's in front of it is see-through: to see a
`workspace` image through the explorer, set the explorer's `background` to
`transparent` or a color with alpha (`#00000080`); in a terminal, set
`terminal.background_opacity` below 1.

### See-through window

`window.background_opacity` below 1 (`ui.window_opacity` in `{SETTINGS}`, or a theme's
`elements`) lets the desktop show through the window, blurred by
`window.background_blur` points (`ui.window_blur`; default 20; 0 doesn't blur). On macOS the
radius is used as given; Windows and Linux blur as the system does, for any
radius but 0.

```json
\"elements\": {{ \"window\": {{ \"background_opacity\": 0.85, \"background_blur\": 30 }} }}
```

Every part painted with the theme's surfaces (`background`, `sidebar`,
`title_bar`, `tab_bar`, `status_bar`, tabs, lists, tables) and every terminal
takes that opacity, as one layer: a part the color of the window's
background doesn't paint it a second time. A part a theme fills with an
opaque color of its own (`\"#1a1a1a\"`, not one of its surfaces) takes the
window's background then, so the window stays one layer; one with alpha of
its own (`\"#00000080\"`) stays as given. A part of another surface color
(the title bar, a tab bar in some themes) is laid over the window's, so it
shows a little more solid. Menus, dialogs and popovers stay opaque.
`terminal.background_opacity` goes over it, but a terminal can't be more
see-through than the window under it.

### Light and dark in terminal programs

Terminal programs learn the theme's background the ways terminals tell them:
`COLORFGBG` when they start, OSC 10 / 11 / 4 color queries, `CSI ? 996 n`, and
`CSI ? 2031 h` reports when the theme turns light or dark or its terminal
background, text or cursor color changes (the program then asks for the new
colors). So programs with an
automatic theme follow Tern's: Claude Code with `/theme` set to auto, OpenCode
with its `system` theme. A program set to a fixed dark theme stays dark.

## Themes

\"{DEFAULT_THEME}\" and \"{LIGHT_THEME}\" come with Tern: they change only with Tern, a new
version bringing its own, and a theme file can't replace them (one of their
names is left out, with a note in the status bar). A theme of your own goes in
a file in `themes/`, which holds one or more themes. The simplest starts
from one of Tern's with `base` and changes only what it names:

```json
{{
  \"$schema\": \"../{THEME_SCHEMA}\",
  \"name\": \"My Themes\",
  \"themes\": [
    {{
      \"name\": \"My Dark\",
      \"base\": \"{DEFAULT_THEME}\",
      \"colors\": {{ \"background\": \"#0b1020\" }},
      \"tokens\": {{ \"row_height\": 24 }},
      \"elements\": {{ \"explorer.row\": {{ \"height\": 26 }} }}
    }}
  ]
}}
```

Then set `\"theme\": \"My Dark\"` in `{SETTINGS}` (or pick it in the theme picker).
Over a `base`, objects (`colors`, `terminal`, `tokens`, `elements`, `icons`,
`texts`, …) merge key by key; a template, keyframe set or actor of the same
name is replaced whole; `html` and `css` add to the base's files. A base can
be a theme of yours too.

A theme without a `base` starts from nothing. A color it leaves out
takes the default of its `mode`; a font, size, corner radius or shadow it
leaves out (`font.family`, `font.size`, `mono_font.family`, `mono_font.size`,
`radius`, `radius.lg`, `shadow`) takes Tern's default, never the last theme's.
`mono_font.family` and `mono_font.size` are the editor's and the terminal's
font unless `{SETTINGS}` names theirs. `reference/` has the built-in themes in full,
to read what they set (copied into `themes/` as they are, they are themes of
their own named \"My …\", which no longer follow Tern's). The UI part is
the theme format of gpui-component, so its themes work here too.

A theme with only `terminal` colors (no `colors`) is enough: the window's
colors are made from them (its background and text, borders and dimmed text
between the two, its blue for what is selected), and its `mode` from how dark
the background is. A terminal theme from elsewhere becomes a whole theme so:

```json
{{ \"name\": \"Ink\", \"terminal\": {{ \"background\": \"#101018\", \"foreground\": \"#e0e0f0\", \"blue\": \"#5080ff\" }} }}
```

`\"theme\": {{ \"light\": \"{LIGHT_THEME}\", \"dark\": \"Ink\" }}` in `{SETTINGS}` shows the one
for the system's light or dark appearance, and switches when the system does.
Choosing a theme in the theme picker sets one theme in its place.

## Agents (`agents/*.json`)

Tern knows the coding agents it shows (Claude Code, Codex, OpenCode, Gemini,
Cursor, Grok, Pi) from descriptors. A file `agents/<id>.json` here changes
one or adds another; `tern --agents` lists every agent Tern knows, what Tern
does with each, and what is wrong in the files.

A descriptor's fields:

- `id`: the agent's id, the file's name without `.json`.
- `name`, `short_name`: what Tern calls it (`Claude Code`, `Claude`).
- `command`, `args`: what a new tab of it runs.
- `processes`: the program names that tell Tern a terminal runs it.
- `resume`: the command that resumes a conversation, `{{session}}` standing
  for its id (`[\"codex\", \"resume\", \"{{session}}\"]`), for the agents
  whose conversations Tern follows (today Claude Code, Codex and OpenCode).
- `skills_dir`: where its skill files go, under the home folder.
- `screen`: how its screen says what it does, for agents that don't report
  it: `blocked` and `working`, each a list of rules; any rule of a list
  matching is enough. A rule matches when everything it gives holds: the
  terminal's title holds `title_contains`, the bottom lines (lowercased) hold
  `bottom_contains` (a text, or a list that must all be there), the title holds
  one of the characters of `title_any_char`, it starts with a character in one
  of the `title_lead` ranges (code points, inclusive) then a space. Without
  `working` rules, its screen can't tell working from waiting.

Settings > Agents shows which agents' commands are on your `PATH` and picks
what a new tab (Cmd-T) opens: `agents.default` in `{SETTINGS}`, an agent's id or
`\"shell\"`. Its arguments field adds to what that agent's tabs run, as typed in
a shell, and saves when you press Return or leave it: `agents.args` in
`{SETTINGS}`, by id (`{{ \"codex\": \"--search\" }}`), and Claude's are the ones of
its Flags menu. A chat doesn't take them, except Claude's.

A file with a built-in agent's id changes only the fields it has. Codex with
a flag of your own:

```json
{{ \"id\": \"codex\", \"args\": [\"--search\"] }}
```

A file with a new id adds an agent: it needs `name` and `command`. Tern then
detects it in terminals, offers \"New <name> Tab\" (File > New Agent Tab and the
command palette), runs it as that tab's program (the tab goes on as a shell
when it ends) and reads its status from its screen:

```json
{{ \"id\": \"amp\", \"name\": \"Amp\", \"command\": \"amp\", \"processes\": [\"amp\"] }}
```

Tern's deeper integration (status from the agent's own events, its chat, the
context ring and handoff, usage) is built in per agent: today Claude Code's,
Codex's and OpenCode's. Codex needs version 0.166 or later; an older one runs
with its status read from its screen. Tern gives it its hooks on the command
line (`-c`), so nothing is written to `~/.codex`, and its conversations stay
there. OpenCode needs version 2.0.30 or later, and an older one runs the same
way. Tern adds its plugin through `OPENCODE_CONFIG_CONTENT`, so nothing is
written to OpenCode's folders and your own config and plugins stay in use. Each
OpenCode tab runs its own server (`--standalone`), which takes a few hundred MB
of memory. OpenCode has no usage card: it brings its own providers.

### For agents

Tern has commands to check what you change here: `tern --theme` applies the
files as saved and says which theme shows and what is wrong in them,
`tern --theme NAME` switches themes, and `tern --shot` saves a picture of the
window as Tern drew it and prints its path. Look at the picture before saying a
change looks right. `tern --skill` tells all an agent can run.
",
        dir = dir.display()
    )
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::component::{Theme, ThemeColor, ThemeConfig, ThemeMode};
    use tern_term::palette::DARK_ANSI;
    use tern_term::vt::vte::ansi::Rgb;

    // Not `super::*`: GPUI's glob brings its own `test` macro.
    use super::{
        BUILTIN_SETS, LspSettings, SettingsFile, TerminalColors, TerminalSettings, TernTheme, ThemePair, ThemeSetting, all_themes,
        elements_doc, floating_root, is_app_data, lsp_config, migrated, moved_look, overrides, parse_theme_set, see_through, terminal_font,
        terminal_palette, ui_config, with_value,
    };

    #[test]
    fn floating_root_resolves() {
        let home = std::env::temp_dir();
        let sub = home.join(format!("tern-floating-{}", std::process::id()));
        std::fs::create_dir_all(&sub).unwrap();
        let name = sub.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(floating_root(None, &home), home.join("Tern"));
        assert_eq!(floating_root(Some("  "), &home), home.join("Tern"));
        assert_eq!(floating_root(Some("~"), &home), home);
        assert_eq!(floating_root(Some(&format!("~/{name}")), &home), sub);
        assert_eq!(floating_root(Some(sub.to_str().unwrap()), &home), sub);
        // Relative: inside home, not the folder Tern runs in.
        assert_eq!(floating_root(Some(&name), &home), sub);
        assert_eq!(floating_root(Some("/no/such/dir/tern"), &home), home);
        let _ = std::fs::remove_dir_all(&sub);
    }

    #[test]
    fn floating_dir_starts_with_claude_md_and_keeps_yours() {
        let dir = std::env::temp_dir().join(format!("tern-floating-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        super::make_floating_dir(&dir).unwrap();
        let md = dir.join("CLAUDE.md");
        assert!(std::fs::read_to_string(&md).unwrap().starts_with("# Tern home"));
        std::fs::write(&md, "mine").unwrap();
        super::make_floating_dir(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&md).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The session and window places live next to the settings on Windows:
    /// saving them (every few seconds while a tab's status changes) must not
    /// reload the theme, which repaints the terminals.
    #[test]
    fn own_data_files_dont_reload() {
        let dir = std::path::Path::new("/cfg/Tern");
        for own in ["session", "window", "recent", "claude-args", ".session.tern-42.tmp", "scratches/a.md"] {
            assert!(is_app_data(dir, &dir.join(own)), "{own}");
        }
        for setting in ["settings.json", "themes/x.json", "bg.png", "sessions.json"] {
            assert!(!is_app_data(dir, &dir.join(setting)), "{setting}");
        }
        assert!(!is_app_data(dir, std::path::Path::new("/elsewhere/session")));
    }

    /// A built-in set names only colors the theme knows, each readable, and
    /// a full terminal palette.
    #[test]
    fn builtin_sets_read_cleanly() {
        let known = match serde_json::to_value(gpui_kit::component::ThemeConfigColors::default()) {
            Ok(serde_json::Value::Object(m)) => m.into_iter().map(|(k, _)| k).collect::<std::collections::HashSet<_>>(),
            _ => panic!("colors are an object"),
        };
        for text in BUILTIN_SETS {
            let raw: serde_json::Value = serde_json::from_str(text).unwrap();
            for theme in raw["themes"].as_array().unwrap() {
                for (key, color) in theme["colors"].as_object().unwrap() {
                    assert!(known.contains(key), "no color \"{key}\"");
                    assert!(gpui_kit::component::try_parse_color(color.as_str().unwrap()).is_ok(), "{key}: {color}");
                }
            }
            for (name, theme) in parse_theme_set(text).unwrap() {
                assert!(theme.terminal.slots().iter().all(|(_, v)| v.is_some()), "{name}: terminal colors missing");
                let mut problems = vec![];
                terminal_palette(&theme, &mut problems);
                assert!(problems.is_empty(), "{name}: {problems:?}");
            }
        }
    }

    /// A theme with its own fonts, sizes, corners and shadow, then one that
    /// names none of them.
    fn pixel_then_plain() -> [TernTheme; 2] {
        let set = r#"{"name": "T", "themes": [
            {"name": "Pixel", "mode": "dark", "font.family": "VT323", "font.size": 20, "mono_font.family": "Unifont",
             "mono_font.size": 16, "radius": 0, "radius.lg": 0, "shadow": false, "colors": {}},
            {"name": "Plain", "mode": "dark", "colors": {}}]}"#;
        let mut themes = parse_theme_set(set).unwrap().into_iter().map(|(_, t)| t);
        [themes.next().unwrap(), themes.next().unwrap()]
    }

    /// Switching to a theme that names no fonts, corners or shadow goes
    /// back to the defaults, not to what the theme before it set.
    #[test]
    fn a_theme_without_fonts_drops_the_last_themes() {
        let s = SettingsFile::default();
        let mut problems = vec![];
        let mut theme = Theme::default();
        for t in pixel_then_plain() {
            let none = std::collections::BTreeMap::new();
            let over = overrides(&t, &none, &mut problems);
            theme.apply_config(&Rc::new(ui_config(&t.ui, &s, &over)));
        }
        assert!(problems.is_empty(), "{problems:?}");
        let default = Theme::default();
        assert_eq!(theme.font_family, default.font_family);
        assert_eq!(theme.font_size, default.font_size);
        assert_eq!(theme.mono_font_size, default.mono_font_size);
        assert_eq!(theme.radius, default.radius);
        assert_eq!(theme.radius_lg, default.radius_lg);
        assert_eq!(theme.shadow, default.shadow);
    }

    /// The terminal takes the theme's monospace font and size unless the
    /// settings name their own.
    #[test]
    fn the_terminal_follows_the_themes_mono_font() {
        let [pixel, plain] = pixel_then_plain();
        let none = TerminalSettings::default();
        let (family, size) = terminal_font(&pixel.ui, &none, "Menlo");
        assert_eq!((family.as_ref(), size), ("Unifont", gpui::px(16.)));
        let (family, size) = terminal_font(&plain.ui, &none, "Menlo");
        assert_eq!((family.as_ref(), size), ("Menlo", gpui::px(13.)));
        let own = TerminalSettings { font_family: Some("Iosevka".into()), font_size: Some(14.), ..Default::default() };
        let (family, size) = terminal_font(&pixel.ui, &own, "Menlo");
        assert_eq!((family.as_ref(), size), ("Iosevka", gpui::px(14.)));
    }

    #[test]
    fn see_through_leaves_menus_opaque() {
        let mut c = ThemeColor::default();
        c.background.a = 1.;
        c.popover.a = 1.;
        see_through(&mut c, 0.8);
        assert_eq!(c.background.a, 0.8);
        assert_eq!(c.popover.a, 1.);
    }

    #[test]
    fn gui_only_props_are_marked() {
        let doc = elements_doc();
        assert!(doc.contains("`shadow`") && doc.contains("GUI only"));
        for p in crate::style::GUI_ONLY {
            assert!(crate::style::ELEMENTS.iter().any(|e| e.prop(p).is_some()), "{p} is not a property");
        }
    }

    #[test]
    fn choosing_a_theme_keeps_the_rest_of_the_file() {
        let old = r#"{"$schema": "./settings.schema.json", "theme": "Dark", "ui": {"font_size": 15}, "colors": {}}"#;
        let new = with_value(Some(old), &["theme"], Some("Light".into())).unwrap();
        let v: serde_json::Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["theme"], "Light");
        assert_eq!(v["ui"]["font_size"], 15);
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["$schema", "theme", "ui", "colors"]);

        let fresh: serde_json::Value = serde_json::from_str(&with_value(None, &["theme"], Some("X".into())).unwrap()).unwrap();
        assert_eq!(fresh["theme"], "X");
        assert!(with_value(Some("[1]"), &["theme"], Some("X".into())).is_err());
        assert!(with_value(Some("{oops"), &["theme"], Some("X".into())).is_err());
    }

    #[test]
    fn setting_a_nested_value_makes_and_keeps_its_objects() {
        let old = r#"{"theme": "Dark", "terminal": {"font_family": "Menlo"}}"#;
        let new = with_value(Some(old), &["terminal", "font_size"], Some(14.into())).unwrap();
        let v: serde_json::Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["terminal"]["font_size"], 14);
        assert_eq!(v["terminal"]["font_family"], "Menlo");
        let new = with_value(Some(&new), &["ui", "font_size"], Some(15.into())).unwrap();
        let v: serde_json::Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["ui"]["font_size"], 15);
        let new = with_value(Some(&new), &["terminal", "font_family"], None).unwrap();
        let v: serde_json::Value = serde_json::from_str(&new).unwrap();
        assert!(v["terminal"].get("font_family").is_none());
        // Back to the default leaves no empty object behind.
        let new = with_value(Some(&new), &["ui", "font_size"], None).unwrap();
        let v: serde_json::Value = serde_json::from_str(&new).unwrap();
        assert!(v.get("ui").is_none());
        assert!(with_value(Some(&new), &["editor", "font_size"], None).is_ok());
        assert!(with_value(Some(r#"{"ui": 3}"#), &["ui", "font_size"], Some(1.into())).is_err());
    }

    #[test]
    fn settings_reject_unknown_keys() {
        assert!(serde_json::from_str::<SettingsFile>(r#"{"theme": "x", "terminal": {"font_size": 12}}"#).is_ok());
        assert!(serde_json::from_str::<SettingsFile>(r#"{"them": "x"}"#).is_err());
        assert!(serde_json::from_str::<SettingsFile>(r#"{"terminal": {"colours": {}}}"#).is_err());
    }

    #[test]
    fn lsp_servers_override_by_name() {
        let s: SettingsFile = serde_json::from_str(
            r#"{"lsp": {"gutter_icons": false, "servers": {"gopls": null, "zls": {"languages": ["zig"], "command": "zls"}}}}"#,
        )
        .unwrap();
        let config = lsp_config(&s.lsp);
        assert!(!config.gutter_icons);
        assert!(!config.servers.iter().any(|c| c.name == "gopls"));
        assert!(config.servers.iter().any(|c| c.name == "rust-analyzer"));
        assert_eq!(config.servers.last().unwrap().name, "zls");
        assert!(lsp_config(&LspSettings::default()).gutter_icons, "on by default");
        assert!(
            serde_json::from_str::<SettingsFile>(r#"{"lsp": {"servers": {"x": {"command": "x"}}}}"#).is_err(),
            "languages are required"
        );
    }

    #[test]
    fn terminal_colors_layer() {
        let theme = TernTheme {
            ui: ThemeConfig { mode: ThemeMode::Dark, ..Default::default() },
            terminal: TerminalColors {
                background: Some("#000001".into()),
                red: Some("#110000".into()),
                green: Some("bad".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut problems = vec![];
        let p = terminal_palette(&theme, &mut problems);
        assert_eq!(p.background, Rgb { r: 0, g: 0, b: 1 });
        assert_eq!(p.indexed[1], Rgb { r: 0x11, g: 0, b: 0 });
        assert_eq!(p.indexed[2], DARK_ANSI[2]);
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn theme_sets_carry_terminal_colors() {
        let set = r##"{"name": "S", "themes": [{"name": "Night", "mode": "dark", "colors": {"background": "#000000"}, "terminal": {"red": "#ff0000"}, "tokens": {"row_height": 26}, "elements": {"pane": {"border_width": 1}}}]}"##;
        let themes = parse_theme_set(set).unwrap();
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].0.as_ref(), "Night");
        assert_eq!(themes[0].1.terminal.red.as_deref(), Some("#ff0000"));
        assert_eq!(themes[0].1.tokens["row_height"], 26);
        assert_eq!(themes[0].1.elements["pane"]["border_width"], 1);
    }

    /// The user's theme files in a folder of their own, and the themes
    /// there are with what is wrong in them.
    fn themes_from(files: &[(&str, &str)]) -> (Vec<(String, TernTheme)>, Vec<String>) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tern-themes-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let mut problems = vec![];
        let themes = all_themes(&dir, &mut problems);
        std::fs::remove_dir_all(&dir).ok();
        (themes.into_iter().map(|(n, t)| (n.to_string(), t)).collect(), problems)
    }

    /// Dark and Light ship with Tern: a theme file can't replace them,
    /// whatever case it writes their name in.
    #[test]
    fn tern_s_own_themes_cant_be_replaced() {
        let builtin = parse_theme_set(BUILTIN_SETS[0]).unwrap();
        let (themes, problems) = themes_from(&[(
            "mine.json",
            r##"{"name": "S", "themes": [
                {"name": "Dark", "mode": "dark", "colors": {"background": "#ff0000"}},
                {"name": "light", "mode": "light", "colors": {"background": "#00ff00"}},
                {"name": "Mine", "mode": "dark", "colors": {"background": "#0000ff"}}
            ]}"##,
        )]);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("\"Dark\" is a theme Tern comes with"), "{problems:?}");
        let names: Vec<&str> = themes.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Dark", "Light", "Mine"]);
        for ((_, t), (_, own)) in themes.iter().zip(&builtin) {
            assert_eq!(t.ui.colors.background, own.ui.colors.background);
        }
    }

    /// A theme with `base` starts from it: objects merge all the way down,
    /// templates are replaced whole, its own keys win.
    #[test]
    fn a_theme_starts_from_its_base() {
        let builtin = parse_theme_set(BUILTIN_SETS[0]).unwrap();
        let dark = &builtin[0].1;
        let (themes, problems) = themes_from(&[
            (
                "a.json",
                r##"{"name": "A", "themes": [{"name": "Mine", "base": "Dark",
                    "colors": {"background": "#010203"},
                    "terminal": {"red": "#ff0000"},
                    "elements": {"pane": {"border_width": 3}},
                    "templates": {"x": {"children": []}}}]}"##,
            ),
            ("b.json", r##"{"name": "B", "themes": [{"name": "Mine Too", "base": "Mine", "mode": "light"}]}"##),
        ]);
        assert!(problems.is_empty(), "{problems:?}");
        let mine = &themes.iter().find(|(n, _)| n == "Mine").unwrap().1;
        assert_eq!(mine.ui.mode, ThemeMode::Dark);
        assert_eq!(mine.ui.colors.background.as_deref(), Some("#010203"));
        assert_eq!(mine.ui.colors.foreground, dark.ui.colors.foreground);
        assert_eq!(mine.terminal.red.as_deref(), Some("#ff0000"));
        assert_eq!(mine.terminal.green, dark.terminal.green);
        assert_eq!(mine.elements["pane"]["border_width"], 3);
        for (el, props) in &dark.elements {
            for (prop, v) in props {
                if (el.as_str(), prop.as_str()) != ("pane", "border_width") {
                    assert_eq!(&mine.elements[el][prop], v, "{el}.{prop}");
                }
            }
        }
        assert!(mine.templates.contains_key("x"));
        let too = &themes.iter().find(|(n, _)| n == "Mine Too").unwrap().1;
        assert_eq!(too.ui.mode, ThemeMode::Light);
        assert_eq!(too.ui.colors.background.as_deref(), Some("#010203"));
    }

    #[test]
    fn a_base_that_is_missing_or_comes_back_is_a_problem() {
        let (themes, problems) = themes_from(&[(
            "a.json",
            r##"{"name": "A", "themes": [
                {"name": "P", "base": "Q"}, {"name": "Q", "base": "P"}, {"name": "R", "base": "Nope"}
            ]}"##,
        )]);
        assert_eq!(themes.len(), 2, "only Tern's own");
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("P → Q → P"), "{problems:?}");
        assert!(problems[2].contains("no theme \"Nope\""), "{problems:?}");
    }

    /// The look in `settings.json` no longer applies: it is named so the
    /// user can move it, and the Settings window's opacity moves by itself.
    #[test]
    fn settings_look_moves_to_themes() {
        let s: SettingsFile = serde_json::from_str(
            r##"{"tokens": {"row_height": 24}, "elements": {}, "terminal": {"colors": {"red": "#ff0000"}}, "texts": {"A": "B"}}"##,
        )
        .unwrap();
        assert_eq!(moved_look(&s), ["tokens", "texts", "terminal.colors"]);
        assert!(moved_look(&SettingsFile::default()).is_empty());

        let old = r#"{"theme": "Dark", "elements": {"window": {"background_opacity": 0.8, "background_blur": 30}}}"#;
        let new: serde_json::Value = serde_json::from_str(&migrated(old).unwrap()).unwrap();
        assert_eq!(new, serde_json::json!({"theme": "Dark", "ui": {"window_opacity": 0.8, "window_blur": 30}}));
        // What `ui` already has stays; other elements stay to be reported.
        let old = r#"{"ui": {"window_opacity": 0.5}, "elements": {"window": {"background_opacity": 0.8}, "pane": {"x": 1}}}"#;
        let new: serde_json::Value = serde_json::from_str(&migrated(old).unwrap()).unwrap();
        assert_eq!(new, serde_json::json!({"ui": {"window_opacity": 0.5}, "elements": {"pane": {"x": 1}}}));
        assert!(migrated(r#"{"theme": "Dark"}"#).is_none());
    }

    #[test]
    fn a_terminal_only_theme_gets_ui_colors_from_it() {
        let set = r##"{"name": "S", "themes": [
            {"name": "Ink", "terminal": {"background": "#101018", "foreground": "#e0e0f0", "blue": "#5080ff"}},
            {"name": "Paper", "terminal": {"background": "#fafaf8", "foreground": "#202020"}},
            {"name": "Own", "colors": {"background": "#000000"}, "terminal": {"background": "#ffffff", "foreground": "#000000"}}
        ]}"##;
        let themes = parse_theme_set(set).unwrap();
        let (ink, paper, own) = (&themes[0].1.ui, &themes[1].1.ui, &themes[2].1.ui);
        assert_eq!(ink.mode, ThemeMode::Dark);
        assert_eq!(ink.colors.background.as_deref(), Some("#101018"));
        assert_eq!(ink.colors.foreground.as_deref(), Some("#e0e0f0"));
        assert_eq!(ink.colors.primary.as_deref(), Some("#5080ff"));
        assert_eq!(ink.colors.list_active_border.as_deref(), Some("#5080ff"));
        assert_eq!(paper.mode, ThemeMode::Light);
        assert_eq!(paper.colors.background.as_deref(), Some("#fafaf8"));
        // A theme with colors of its own keeps them as they are.
        assert_eq!(own.colors.background.as_deref(), Some("#000000"));
        assert_eq!(own.colors.foreground, None);
    }

    #[test]
    fn a_theme_is_one_name_or_a_light_and_dark_pair() {
        let s: SettingsFile = serde_json::from_str(r#"{"theme": "Dark"}"#).unwrap();
        assert!(matches!(s.theme, Some(ThemeSetting::One(n)) if n == "Dark"));
        let s: SettingsFile = serde_json::from_str(r#"{"theme": {"light": "Light", "dark": "Ink"}}"#).unwrap();
        assert!(matches!(s.theme, Some(ThemeSetting::Pair(ThemePair { light, dark })) if light == "Light" && dark == "Ink"));
        assert!(serde_json::from_str::<SettingsFile>(r#"{"theme": {"light": "Light"}}"#).is_err());
        assert!(serde_json::from_str::<SettingsFile>(r#"{"theme": {"light": "a", "dark": "b", "dim": "c"}}"#).is_err());
    }
}
