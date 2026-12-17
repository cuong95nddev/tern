//! The user's scripts, as Orca's Quick Commands: a name for a shell command
//! (`npm run dev`) or for a prompt to an agent, shown in one project or in
//! every one. The details card runs them ([`crate::details_card`]): a command
//! as a Tern service of its name, a prompt in a new chat. Settings ▸ Scripts
//! lists them all. An agent adds them too: `tern --script` ([`answer`]).
//!
//! They are kept in Tern's data folder, never in the repository: a file of a
//! repository could run anything on the computer that opens it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tern_agent::AgentId;

use crate::new_chat::project_of;
use crate::template::{self, Framed, on_event};
use crate::{main_window, model_picker, style, window_state};

/// What a script does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Does {
    /// A shell command.
    Run(String),
    /// A prompt, to a new chat with `agent`.
    Ask { agent: String, prompt: String },
}

impl Does {
    /// The command, or the prompt.
    pub fn body(&self) -> &str {
        match self {
            Does::Run(command) => command,
            Does::Ask { prompt, .. } => prompt,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    pub id: u64,
    pub name: String,
    #[serde(flatten)]
    pub does: Does,
    /// The main checkout of the project it is for; None: every project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
}

impl Script {
    /// Whether it shows in `project`.
    fn is_in(&self, project: &Path) -> bool {
        self.project.as_deref().is_none_or(|p| p == project)
    }

    /// What it does on one line: the command, or the agent and the prompt.
    pub fn line(&self) -> String {
        let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        match &self.does {
            Does::Run(command) => one(command),
            Does::Ask { agent, prompt } => format!("{}: {}", crate::agents::agent_short_name(&AgentId::new(agent)), one(prompt)),
        }
    }

    pub fn matches(&self, query: &str) -> bool {
        let text = format!("{} {}", self.name, self.line()).to_lowercase();
        query.to_lowercase().split_whitespace().all(|w| text.contains(w))
    }
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    scripts: Vec<Script>,
    /// Per project, the script run last.
    recent: HashMap<PathBuf, u64>,
}

impl Saved {
    /// Those of `project`, its own first, then the ones of every project.
    fn of(&self, project: &Path) -> Vec<Script> {
        let (own, all): (Vec<_>, Vec<_>) = self.scripts.iter().filter(|s| s.is_in(project)).cloned().partition(|s| s.project.is_some());
        own.into_iter().chain(all).collect()
    }

    /// Adds `script`, or puts it in the place of the one with its id (0: a new one).
    fn put(&mut self, mut script: Script) {
        if script.id == 0 {
            script.id = self.scripts.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        }
        match self.scripts.iter_mut().find(|s| s.id == script.id) {
            Some(old) => *old = script,
            None => self.scripts.push(script),
        }
    }

    fn remove(&mut self, id: u64) {
        self.scripts.retain(|s| s.id != id);
        self.recent.retain(|_, r| *r != id);
    }

    /// Another script has `script`'s name where it shows: they would run as
    /// one service.
    fn taken(&self, script: &Script) -> bool {
        self.scripts.iter().any(|s| {
            let together = s.project.is_none() || script.project.is_none() || s.project == script.project;
            s.id != script.id && together && s.name.eq_ignore_ascii_case(&script.name)
        })
    }
}

/// A script an agent asks to add.
struct Ask {
    name: String,
    does: Does,
    /// In every project, not only the asker's.
    everywhere: bool,
    /// It may take the place of the one with its name.
    replace: bool,
}

impl Saved {
    /// The one called `name` that shows in `project`.
    fn named(&self, project: &Path, name: &str) -> Option<Script> {
        self.of(project).into_iter().find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Adds `ask` for `project`, or puts it in the place of the one with its
    /// name there: the script, and whether it replaced one.
    fn add(&mut self, project: &Path, ask: Ask) -> Result<(Script, bool), String> {
        let name = ask.name.trim().to_owned();
        let body = ask.does.body().trim();
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
            return Err(format!("a script's name is one line of at most {MAX_NAME} letters"));
        }
        if body.is_empty() {
            return Err("a script needs a command or a prompt".into());
        }
        let old = self.named(project, &name);
        if let Some(old) = old.as_ref().filter(|old| !ask.replace && old.does != ask.does) {
            return Err(format!("there is a script {} already: {} (--replace changes it)", old.name, old.line()));
        }
        let project = match &old {
            // It stays where it shows, unless asked for everywhere.
            Some(old) if !ask.everywhere => old.project.clone(),
            _ => (!ask.everywhere).then(|| project.to_owned()),
        };
        let script = Script { id: old.as_ref().map_or(0, |s| s.id), name, does: ask.does, project };
        if self.taken(&script) {
            return Err(format!("another project has a script {} already", script.name));
        }
        self.put(script.clone());
        Ok((script, old.is_some()))
    }
}

/// The longest name an agent may give a script.
const MAX_NAME: usize = 60;

/// Answer an agent's `tern --script`: `op` is `script_add` (`name`, `run` or
/// `agent` and `prompt`, `everywhere`, `replace`), `script_list` or
/// `script_remove` (`name`), for the project `folder` is in. The user is told
/// of what changed.
pub fn answer(op: &str, request: &Value, cx: &mut App) -> Value {
    let done = match op {
        "script_add" => add_asked(request, cx),
        "script_list" => listed(request, cx),
        "script_remove" => remove_asked(request, cx),
        _ => Err("unknown request".into()),
    };
    done.unwrap_or_else(|e| json!({ "error": e }))
}

fn text<'a>(request: &'a Value, key: &str) -> Option<&'a str> {
    request.get(key).and_then(Value::as_str)
}

/// The project `request`'s folder is in: that of a folder open in Tern, or
/// else its repository.
fn project_asked(request: &Value, cx: &mut App) -> Result<PathBuf, String> {
    let folder = PathBuf::from(text(request, "folder").ok_or("`folder` is required")?);
    let folder = dunce::canonicalize(&folder).unwrap_or(folder);
    let open: Vec<PathBuf> = main_window::workspaces(cx).into_iter().map(|(_, ws)| project_of(ws.read(cx).root().to_owned()).0).collect();
    let inside = open.into_iter().filter(|p| folder.starts_with(p)).max_by_key(|p| p.as_os_str().len());
    Ok(inside.unwrap_or_else(|| {
        let repo = folder.ancestors().find(|d| d.join(".git").exists()).unwrap_or(&folder).to_owned();
        project_of(repo).0
    }))
}

fn described(s: &Script) -> Value {
    json!({ "name": s.name, "line": s.line(), "everywhere": s.project.is_none() })
}

fn add_asked(request: &Value, cx: &mut App) -> Result<Value, String> {
    let project = project_asked(request, cx)?;
    let name = text(request, "name").ok_or("`name` is required")?.to_owned();
    let does = match (text(request, "agent"), text(request, "run"), text(request, "prompt")) {
        (Some(agent), _, Some(prompt)) => {
            let can = model_picker::chat_agents();
            if !can.iter().any(|a| a.as_str() == agent) {
                let can: Vec<&str> = can.iter().map(|a| a.as_str()).collect();
                return Err(format!("no agent {agent} to prompt (Tern chats with: {})", can.join(", ")));
            }
            Does::Ask { agent: agent.to_owned(), prompt: prompt.trim().to_owned() }
        },
        (None, Some(run), _) => Does::Run(run.trim().to_owned()),
        _ => return Err("a script needs a command or a prompt".into()),
    };
    let flag = |k: &str| request.get(k).and_then(Value::as_bool).unwrap_or(false);
    let ask = Ask { name, does, everywhere: flag("everywhere"), replace: flag("replace") };
    let store = store(cx);
    let (script, replaced) = store.update(cx, |s, cx| {
        let added = s.saved.add(&project, ask)?;
        s.changed(cx);
        Ok::<_, String>(added)
    })?;
    // A script runs when the user clicks it: they see what it is now.
    let title = if replaced { format!("Script {} changed", script.name) } else { format!("Script {} added", script.name) };
    tell(&project, title, script.line(), cx);
    let mut answer = described(&script);
    answer["replaced"] = replaced.into();
    answer["project"] = project.display().to_string().into();
    Ok(answer)
}

fn listed(request: &Value, cx: &mut App) -> Result<Value, String> {
    let project = project_asked(request, cx)?;
    let all: Vec<Value> = store(cx).read(cx).of(&project).iter().map(described).collect();
    Ok(json!({ "project": project, "scripts": all }))
}

fn remove_asked(request: &Value, cx: &mut App) -> Result<Value, String> {
    let project = project_asked(request, cx)?;
    let name = text(request, "name").ok_or("`name` is required")?;
    let store = store(cx);
    let script = store.read(cx).saved.named(&project, name).ok_or_else(|| format!("no script {name} (tern --script ls lists them)"))?;
    store.update(cx, |s, cx| s.remove(script.id, cx));
    tell(&project, format!("Script {} removed", script.name), script.line(), cx);
    Ok(described(&script))
}

/// Tell the user, in a window with a folder of `project`, what an agent did.
fn tell(project: &Path, title: String, line: String, cx: &mut App) {
    let found = main_window::workspaces(cx).into_iter().find(|(_, ws)| project_of(ws.read(cx).root().to_owned()).0 == project);
    if let Some((window, _)) = found {
        let _ = window.update(cx, |_, window, cx| window.push_notification(Notification::info(line).title(title), cx));
    }
}

fn file() -> PathBuf {
    crate::dirs::data().join("scripts.json")
}

pub struct Store {
    saved: Saved,
}

struct Shared(Entity<Store>);
impl Global for Shared {}

/// The scripts, read at first use.
pub fn store(cx: &mut App) -> Entity<Store> {
    if let Some(s) = cx.try_global::<Shared>() {
        return s.0.clone();
    }
    let saved = match std::fs::read_to_string(file()).map(|t| serde_json::from_str(&t)) {
        Ok(Ok(saved)) => saved,
        Ok(Err(e)) => {
            // Not written over: the user may have edited it.
            log::warn!("scripts: {e}");
            let _ = std::fs::rename(file(), file().with_extension("json.bad"));
            Saved::default()
        },
        Err(_) => Saved::default(),
    };
    let store = cx.new(|_| Store { saved });
    cx.set_global(Shared(store.clone()));
    store
}

impl Store {
    pub fn of(&self, project: &Path) -> Vec<Script> {
        self.saved.of(project)
    }

    pub fn all(&self) -> &[Script] {
        &self.saved.scripts
    }

    /// The script of `project` run last.
    pub fn recent(&self, project: &Path) -> Option<u64> {
        self.saved.recent.get(project).copied()
    }

    pub fn ran(&mut self, project: &Path, id: u64, cx: &mut Context<Self>) {
        self.saved.recent.insert(project.to_owned(), id);
        self.changed(cx);
    }

    fn put(&mut self, script: Script, cx: &mut Context<Self>) {
        self.saved.put(script);
        self.changed(cx);
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        self.saved.remove(id);
        self.changed(cx);
    }

    fn changed(&self, cx: &mut Context<Self>) {
        if let Ok(text) = serde_json::to_string_pretty(&self.saved) {
            window_state::write(&file(), &(text + "\n"));
        }
        cx.notify();
    }
}

/// Ask, then remove `script`.
pub fn confirm_remove(script: Script, window: &mut Window, cx: &mut App) {
    let answer = window.prompt(
        PromptLevel::Warning,
        &format!("Remove script {}?", script.name),
        Some("What it started goes on running."),
        &["Remove", "Cancel"],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            cx.update(|cx| store(cx).update(cx, |s, cx| s.remove(script.id, cx)));
        }
    })
    .detach();
}

/// What the editor dialog holds (template `dialog.script`).
pub struct ScriptForm {
    id: u64,
    name: Entity<InputState>,
    command: Entity<TextareaState>,
    prompt: Entity<TextareaState>,
    /// It is a prompt to `agent`, not a command.
    asks: bool,
    agent: AgentId,
    /// The project it can be kept to, and whether it is.
    project: Option<PathBuf>,
    own: bool,
    _subs: Vec<Subscription>,
}

impl ScriptForm {
    fn new(script: Option<Script>, project: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (asks, agent) = match script.as_ref().map(|s| &s.does) {
            Some(Does::Ask { agent, .. }) => (true, AgentId::new(agent)),
            _ => (false, AgentId::new(tern_agent::CLAUDE)),
        };
        let body = |of: bool| script.as_ref().filter(|_| asks == of).map(|s| s.does.body().to_owned()).unwrap_or_default();
        let name = script.as_ref().map(|s| s.name.clone()).unwrap_or_default();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("dev").default_value(name));
        let area = |placeholder: &'static str, text: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10).placeholder(placeholder).default_value(text))
        };
        let command = area("npm run dev", body(false), window, cx);
        let prompt = area("Review the changes on this branch", body(true), window, cx);
        // ⌘↩ saves from any field, ↩ from the name.
        let area_keys = |ev: &InputEvent| matches!(ev, InputEvent::PressEnter { secondary: true, .. });
        let subs = vec![
            cx.subscribe_in(&name, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.save(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {},
            }),
            cx.subscribe_in(&command, window, move |this, _, ev: &InputEvent, window, cx| {
                if area_keys(ev) {
                    this.save(window, cx);
                }
                cx.notify();
            }),
            cx.subscribe_in(&prompt, window, move |this, _, ev: &InputEvent, window, cx| {
                if area_keys(ev) {
                    this.save(window, cx);
                }
                cx.notify();
            }),
        ];
        Self {
            id: script.as_ref().map_or(0, |s| s.id),
            name,
            command,
            prompt,
            asks,
            agent,
            own: script.as_ref().map_or(project.is_some(), |s| s.project.is_some()),
            project: script.and_then(|s| s.project).or(project),
            _subs: subs,
        }
    }

    /// The script as typed; None while something is missing.
    fn script(&self, cx: &App) -> Option<Script> {
        let name = self.name.read(cx).value().trim().to_owned();
        let body = if self.asks { &self.prompt } else { &self.command }.read(cx).value().trim().to_owned();
        if name.is_empty() || body.is_empty() {
            return None;
        }
        let does = if self.asks { Does::Ask { agent: self.agent.to_string(), prompt: body } } else { Does::Run(body) };
        Some(Script { id: self.id, name, does, project: self.project.clone().filter(|_| self.own) })
    }

    fn taken(&self, cx: &mut App) -> bool {
        self.script(cx).is_some_and(|s| store(cx).read(cx).saved.taken(&s))
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(script) = self.script(cx) else { return };
        if self.taken(cx) {
            return;
        }
        store(cx).update(cx, |s, cx| s.put(script, cx));
        window.close_dialog(cx);
    }
}

impl Render for ScriptForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let agents = model_picker::chat_agents();
        let rows = agents
            .iter()
            .map(|a| template::Scope::default().var("label", crate::agents::agent_short_name(a)).var("on", *a == self.agent))
            .collect();
        let project = self.project.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let scope = template::Scope::new("script")
            .slot("field", Input::new(&self.name))
            .slot("input", Textarea::new(if self.asks { &self.prompt } else { &self.command }))
            .var("asks", self.asks)
            .list("agents", rows)
            .var("project", project)
            .var("own", self.own)
            .var("taken", self.taken(cx));
        template::render(
            "dialog.script",
            scope,
            &mut |name, ix, f| {
                let Framed::Button(b) = f else { return f.into_any_element() };
                let set: Rc<dyn Fn(&mut Self)> = match name {
                    "command" => Rc::new(|this| this.asks = false),
                    "prompt" => Rc::new(|this| this.asks = true),
                    "project" => Rc::new(|this| this.own = true),
                    "everywhere" => Rc::new(|this| this.own = false),
                    "agent" => match ix.and_then(|i| agents.get(i)).cloned() {
                        Some(a) => Rc::new(move |this| this.agent = a.clone()),
                        None => return b.into_any_element(),
                    },
                    _ => return b.into_any_element(),
                };
                b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                    set(this);
                    cx.notify();
                }))
                .into_any_element()
            },
            cx,
        )
    }
}

/// The dialog that edits `script`, or makes one (None), for `project` when
/// it is asked for from one.
pub fn edit(script: Option<Script>, project: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let title = if script.is_some() { "Edit Script" } else { "Add Script" };
    let form = cx.new(|cx| ScriptForm::new(script, project, window, cx));
    let first = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            let name = form.read(cx).name.clone();
            name.focus_handle(cx).focus(window, cx);
        }
        let ready = form.read(cx).script(cx).is_some() && !form.update(cx, |f, cx| f.taken(cx));
        let footer = template::render(
            "dialog.script.footer",
            template::Scope::new("script").var("ready", ready),
            &mut |n, _, f| match (n, f) {
                ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                ("ok", Framed::Button(b)) => {
                    let form = form.clone();
                    b.on_click(move |_, window, cx| form.update(cx, |f, cx| f.save(window, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        let body = form.clone();
        dialog.w(style::dialog_width(false, cx)).title(title).content(move |c, _, _| c.child(body.clone())).footer(footer)
    });
}

/// Settings ▸ Scripts: every script, of every project.
pub struct ScriptsPage {
    query: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl ScriptsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search scripts"));
        let store = store(cx);
        let subs = vec![cx.observe(&query, |_, _, cx| cx.notify()), cx.observe(&store, |_, _, cx| cx.notify())];
        Self { query, _subs: subs }
    }
}

impl Render for ScriptsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query.read(cx).value().trim().to_owned();
        let store = store(cx).read(cx);
        let none = store.all().is_empty();
        let mut shown: Vec<Script> = store.all().iter().filter(|s| s.matches(&query)).cloned().collect();
        // By project, those of every project last.
        let place = |s: &Script| s.project.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        shown.sort_by_key(|s| (s.project.is_none(), place(s).unwrap_or_default().to_lowercase()));
        let rows = shown
            .iter()
            .enumerate()
            .map(|(i, s)| {
                template::Scope::default()
                    .var("first", i == 0)
                    .var("name", s.name.clone())
                    .var("detail", s.line())
                    .var("asks", matches!(s.does, Does::Ask { .. }))
                    .var("place", place(s).unwrap_or_else(|| "Every project".to_owned()))
            })
            .collect();
        let scope = template::Scope::new("settings-scripts")
            .slot("field", Input::new(&self.query))
            .var("has_rows", !shown.is_empty())
            .var("empty", if none { "No scripts yet. Add a command you run often, like npm run dev." } else { "No scripts match." })
            .list("rows", rows);
        template::render(
            "settings.scripts",
            scope,
            &mut |name, ix, f| {
                let Framed::Button(b) = f else { return f.into_any_element() };
                let script = ix.and_then(|i| shown.get(i)).cloned();
                match (name, script) {
                    ("add", _) => b.on_click(|_, window, cx| edit(None, None, window, cx)).into_any_element(),
                    ("copy", Some(s)) => b
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(s.does.body().to_owned())))
                        .into_any_element(),
                    ("edit", Some(s)) => b.on_click(move |_, window, cx| edit(Some(s.clone()), None, window, cx)).into_any_element(),
                    ("remove", Some(s)) => b.on_click(move |_, window, cx| confirm_remove(s.clone(), window, cx)).into_any_element(),
                    _ => b.into_any_element(),
                }
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Ask, Does, Saved, Script};

    fn script(name: &str, project: Option<&str>) -> Script {
        Script { id: 0, name: name.into(), does: Does::Run(format!("npm run {name}")), project: project.map(Into::into) }
    }

    #[test]
    fn a_projects_own_come_first() {
        let mut s = Saved::default();
        for x in [script("lint", None), script("dev", Some("/a")), script("web", Some("/b"))] {
            s.put(x);
        }
        let names = |p: &str| s.of(p.as_ref()).into_iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names("/a"), ["dev", "lint"]);
        assert_eq!(names("/b"), ["web", "lint"]);
        assert_eq!(names("/c"), ["lint"]);
    }

    #[test]
    fn one_name_where_they_show_together() {
        let mut s = Saved::default();
        s.put(script("dev", Some("/a")));
        assert!(s.taken(&script("Dev", Some("/a"))));
        assert!(s.taken(&script("dev", None)));
        assert!(!s.taken(&script("dev", Some("/b"))));
        // Itself, as it is edited.
        let mut same = s.scripts[0].clone();
        assert!(!s.taken(&same));
        same.does = Does::Run("make".into());
        s.put(same);
        assert_eq!((s.scripts.len(), s.scripts[0].does.body()), (1, "make"));
        s.recent.insert("/a".into(), 1);
        s.remove(1);
        assert_eq!(s, Saved::default());
    }

    #[test]
    fn an_agent_adds_its_own() {
        let mut s = Saved::default();
        let ask = |name: &str, run: &str, everywhere, replace| Ask { name: name.into(), does: Does::Run(run.into()), everywhere, replace };
        let (a, b) = ("/a".as_ref(), "/b".as_ref());
        let (dev, replaced) = s.add(a, ask(" dev ", "npm run dev", false, false)).unwrap();
        assert_eq!((dev.name.as_str(), dev.project.as_deref(), replaced), ("dev", Some(a), false));
        // The same again is no change; another command must be asked for.
        assert!(s.add(a, ask("dev", "npm run dev", false, false)).is_ok());
        assert!(s.add(a, ask("Dev", "rm x", false, false)).unwrap_err().contains("--replace"));
        assert_eq!(s.named(a, "DEV").unwrap().does.body(), "npm run dev");
        assert!(s.add(a, ask("dev", "npm start", false, true)).unwrap().1);
        assert_eq!((s.scripts.len(), s.scripts[0].does.body()), (1, "npm start"));
        // Everywhere is also where another project has one.
        assert!(s.add(b, ask("dev", "make", true, true)).unwrap_err().contains("another project"));
        s.add(b, ask("lint", "make lint", true, false)).unwrap();
        // Changed from a project, it still shows in every one.
        s.add(a, ask("lint", "make check", false, true)).unwrap();
        assert_eq!(s.named(b, "lint").unwrap().does.body(), "make check");
        for bad in [ask("", "x", false, false), ask("x", " ", false, false), ask("a\nb", "x", false, false)] {
            assert!(s.add(a, bad).is_err());
        }
    }

    #[test]
    fn saved_and_read_again() {
        let mut s = Saved::default();
        s.put(script("dev", Some("/a")));
        s.put(Script { does: Does::Ask { agent: "codex".into(), prompt: "Review\n  it".into() }, ..script("review", None) });
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains(r#"{"id":1,"name":"dev","run":"npm run dev","project":"/a"}"#), "{text}");
        assert_eq!(serde_json::from_str::<Saved>(&text).unwrap(), s);
        assert!(s.scripts[1].matches("REVIEW it"));
        assert!(!s.scripts[0].matches("build"));
    }
}
