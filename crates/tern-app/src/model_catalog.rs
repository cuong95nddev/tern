//! The models each agent offers, known without a chat of it running: what
//! its chats said last, kept on disk, and asked of the agent itself (it runs
//! for a moment, says what it offers and goes) when that is missing or old.
//! And the models the user starred.
//!
//! As Orca does, Claude's are kept per account: an account may be offered
//! models another isn't yet. And an answer is asked for again, however new,
//! once what it came from changed: the agent's command (an update), or the
//! account's settings or sign-in.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gpui_kit::*;
use serde_json::{Value, json};
use tern_agent::AgentId;
use tern_chat::{ControlReply, Model, Settings, Transcript};

use crate::model_picker::Choice;

/// How long an agent may take to say what it offers.
const LIMIT: Duration = Duration::from_secs(30);
/// An answer this old is asked for again.
const FRESH: Duration = Duration::from_secs(60 * 60);

/// What an agent offers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offer {
    pub models: Vec<Model>,
    /// It has Ultracode (see [`tern_chat::Settings::ultracode`]).
    pub ultracode: bool,
    /// The effort level it runs at by itself, when it says.
    pub effort: Option<String>,
    /// What it was said from (see [`Stamp`]).
    pub stamp: Stamp,
}

/// What an agent's answer depends on: its command as installed (empty
/// while not looked for yet) and the account's files it reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stamp {
    pub command: String,
    pub files: String,
}

impl Stamp {
    /// An answer from `self` no longer holds now: `now`. A command not
    /// known on one side is no change.
    fn outdated_by(&self, now: &Stamp) -> bool {
        self.files != now.files || (!self.command.is_empty() && !now.command.is_empty() && self.command != now.command)
    }
}

/// Where a file is and when it changed last, or nothing when it isn't there.
fn file_stamp(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else { return String::new() };
    let at = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
    format!("{}@{}:{}", path.display(), at.as_millis(), meta.len())
}

/// The key `agent`'s offer is kept under: Claude's per account.
fn key(agent: &AgentId, account: &str) -> String {
    if agent.is(tern_agent::CLAUDE) {
        let account = if account.is_empty() { crate::accounts::DEFAULT } else { account };
        format!("{agent}@{account}")
    } else {
        agent.to_string()
    }
}

/// A model the user starred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Favorite {
    pub agent: AgentId,
    pub value: String,
    pub name: String,
}

#[derive(Default)]
pub struct Catalog {
    offers: BTreeMap<String, Offer>,
    favorites: Vec<Favorite>,
    /// When each agent was last asked, by [`key`]; being asked now: `asking`.
    asked: HashMap<String, Instant>,
    asking: HashMap<String, Task<()>>,
    /// What the last new chat began with, and whether as a chat.
    last: Option<(Choice, bool)>,
    /// The Claude account the last new Claude chat ran as.
    last_account: Option<String>,
    /// The agents there are on this computer, once looked for, and where
    /// their commands are.
    installed: Option<Vec<AgentId>>,
    commands: HashMap<AgentId, PathBuf>,
    looking: Option<Task<()>>,
}

struct Shared(Entity<Catalog>);

impl Global for Shared {}

/// The one catalog, read from disk on first use.
pub fn store(cx: &mut App) -> Entity<Catalog> {
    if let Some(s) = cx.try_global::<Shared>() {
        return s.0.clone();
    }
    let offers = std::fs::read_to_string(offers_file()).ok().map(|t| read_offers(&t)).unwrap_or_default();
    let favorites = std::fs::read_to_string(favorites_file()).map(|t| read_favorites(&t)).unwrap_or_default();
    let saved = std::fs::read_to_string(last_file()).ok();
    let last = saved.as_deref().and_then(read_last);
    let last_account = saved.as_deref().and_then(read_last_account);
    let entity = cx.new(|_| Catalog { offers, favorites, last, last_account, ..Default::default() });
    cx.set_global(Shared(entity.clone()));
    entity
}

fn offers_file() -> PathBuf {
    crate::dirs::data().join("models.json")
}

fn favorites_file() -> PathBuf {
    crate::dirs::data().join("favorite-models")
}

fn last_file() -> PathBuf {
    crate::dirs::data().join("last-new-chat")
}

fn last_text(choice: &Choice, chat: bool, account: Option<&str>) -> String {
    let agent = choice.agent.as_ref().map(AgentId::as_str);
    json!({
        "agent": agent, "model": choice.model, "effort": choice.effort, "ultracode": choice.ultracode, "chat": chat,
        "account": account,
    })
    .to_string()
}

/// The account [`last_text`] wrote.
fn read_last_account(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    v.get("account").and_then(Value::as_str).map(str::to_owned)
}

/// What [`last_text`] wrote. The fast mode isn't kept: it costs more.
fn read_last(text: &str) -> Option<(Choice, bool)> {
    let v: Value = serde_json::from_str(text).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let is = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    let agent = s("agent").map(|a| AgentId::new(&a));
    Some((Choice { agent, model: s("model"), effort: s("effort"), fast: false, ultracode: is("ultracode") }, is("chat")))
}

fn read_favorites(text: &str) -> Vec<Favorite> {
    text.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let (agent, value, name) = (parts.next()?, parts.next()?, parts.next()?);
            Some(Favorite { agent: AgentId::new(agent), value: value.to_owned(), name: name.to_owned() })
        })
        .collect()
}

fn model_json(m: &Model) -> Value {
    json!({
        "value": m.value, "name": m.name, "description": m.description, "efforts": m.efforts,
        "default_effort": m.default_effort, "resolved": m.resolved, "default": m.is_default, "fast": m.fast,
    })
}

fn read_model(v: &Value) -> Option<Model> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let is = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    let efforts = v.get("efforts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned);
    Some(Model {
        value: Some(s("value")).filter(|v| !v.is_empty())?,
        name: s("name"),
        description: s("description"),
        efforts: efforts.collect(),
        default_effort: Some(s("default_effort")).filter(|e| !e.is_empty()),
        resolved: s("resolved"),
        is_default: is("default"),
        fast: is("fast"),
    })
}

fn offers_text(offers: &BTreeMap<String, Offer>) -> String {
    let all: serde_json::Map<String, Value> = offers
        .iter()
        .map(|(agent, o)| {
            (
                agent.clone(),
                json!({
                    "ultracode": o.ultracode, "effort": o.effort, "models": o.models.iter().map(model_json).collect::<Vec<_>>(),
                    "command": o.stamp.command, "files": o.stamp.files,
                }),
            )
        })
        .collect();
    Value::Object(all).to_string()
}

fn read_offers(text: &str) -> BTreeMap<String, Offer> {
    let Ok(Value::Object(all)) = serde_json::from_str(text) else { return BTreeMap::new() };
    all.iter()
        // Claude's from before they were kept per account: whose is unknown.
        .filter(|(agent, _)| *agent != tern_agent::CLAUDE)
        .map(|(agent, v)| {
            let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
            let models = v.get("models").and_then(Value::as_array).into_iter().flatten().filter_map(read_model).collect();
            (
                agent.clone(),
                Offer {
                    models,
                    ultracode: v.get("ultracode").and_then(Value::as_bool) == Some(true),
                    effort: v.get("effort").and_then(Value::as_str).map(str::to_owned),
                    stamp: Stamp { command: s("command"), files: s("files") },
                },
            )
        })
        .collect()
}

impl Catalog {
    /// What `agent` offers when run as Claude account `account` (any for
    /// another agent), as far as is known.
    pub fn offer(&self, agent: &AgentId, account: &str) -> Offer {
        self.offers.get(&key(agent, account)).cloned().unwrap_or_default()
    }

    /// `agent` is being asked, as `account`.
    pub fn asking(&self, agent: &AgentId, account: &str) -> bool {
        self.asking.contains_key(&key(agent, account))
    }

    /// What an answer of `agent` run as `account` would come from now.
    fn stamp(&self, agent: &AgentId, account: &str) -> Stamp {
        let command = self.commands.get(agent).map(|c| file_stamp(&std::fs::canonicalize(c).unwrap_or_else(|_| c.clone())));
        let files = if agent.is(tern_agent::CLAUDE) {
            let dir = crate::accounts::claude_dir(account);
            let files = ["settings.json", ".credentials.json"].map(|f| dir.as_ref().map(|d| file_stamp(&d.join(f))).unwrap_or_default());
            files.join("|")
        } else {
            String::new()
        };
        Stamp { command: command.unwrap_or_default(), files }
    }

    /// `agent`, run as `account`, says it offers `models`, and what it runs
    /// at (`effort` only when that is by itself).
    pub fn learn(&mut self, agent: &AgentId, account: &str, models: &[Model], settings: Option<&Settings>, cx: &mut Context<Self>) {
        let stamp = self.stamp(agent, account);
        self.keep(agent, account, models, settings, stamp, cx);
    }

    fn keep(
        &mut self,
        agent: &AgentId,
        account: &str,
        models: &[Model],
        settings: Option<&Settings>,
        stamp: Stamp,
        cx: &mut Context<Self>,
    ) {
        let k = key(agent, account);
        let mut offer = self.offer(agent, account);
        if !models.is_empty() {
            offer.models = models.to_vec();
            offer.stamp = stamp;
        }
        if let Some(s) = settings {
            offer.ultracode = s.ultracode_available;
            offer.effort = s.effort.clone().or(offer.effort);
        }
        if self.offers.get(&k) != Some(&offer) {
            self.offers.insert(k, offer);
            crate::window_state::write(&offers_file(), &offers_text(&self.offers));
            cx.notify();
        }
    }

    /// Ask `agent` run as Claude account `account` what it offers, unless
    /// it said so lately and nothing it said that from changed since.
    pub fn ask(&mut self, agent: &AgentId, account: &str, cx: &mut Context<Self>) {
        let k = key(agent, account);
        let stamp = self.stamp(agent, account);
        let outdated = self.offers.get(&k).is_some_and(|o| !o.models.is_empty() && o.stamp.outdated_by(&stamp));
        if self.asking.contains_key(&k) || (!outdated && self.asked.get(&k).is_some_and(|at| at.elapsed() < FRESH)) {
            return;
        }
        let Some(mut driver) = tern_chat::chat_driver(agent.as_str()) else { return };
        let Some((line, lines)) = driver.probe(crate::workspace::shell_quote) else { return };
        self.asked.insert(k.clone(), Instant::now());
        let (_, env) = crate::workspace::claude_env(account, cx);
        let work = cx.background_spawn(async move { ask_agent(driver.as_mut(), &line, &lines, env) });
        let (agent, account, at) = (agent.clone(), account.to_owned(), k.clone());
        let task = cx.spawn(async move |this, cx| {
            let (models, settings) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.asking.remove(&at);
                this.keep(&agent, &account, &models, settings.as_ref(), stamp, cx);
                cx.notify();
            });
        });
        self.asking.insert(k, task);
        cx.notify();
    }

    /// The agents there are on this computer; None until looked for.
    pub fn installed(&self) -> Option<&[AgentId]> {
        self.installed.as_deref()
    }

    /// See which agents there are, once.
    pub fn look_installed(&mut self, cx: &mut Context<Self>) {
        if self.looking.is_some() {
            return;
        }
        let found = cx.background_spawn(async { crate::agents::installed(&tern_agent::registry()) });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.installed = Some(found.iter().filter(|(_, at)| at.is_some()).map(|(id, _)| id.clone()).collect());
                this.commands = found.into_iter().filter_map(|(id, at)| Some((id, at?))).collect();
                cx.notify();
            });
        }));
    }

    pub fn last(&self) -> Option<(Choice, bool)> {
        self.last.clone()
    }

    /// The Claude account the last new Claude chat ran as.
    pub fn last_account(&self) -> Option<&str> {
        self.last_account.as_deref()
    }

    /// The new chat began with `choice`, as Claude account `account` if one
    /// was picked (else the account kept stays).
    pub fn set_last(&mut self, choice: &Choice, chat: bool, account: Option<&str>) {
        if let Some(a) = account {
            self.last_account = Some(a.to_owned());
        }
        crate::window_state::write(&last_file(), &last_text(choice, chat, self.last_account.as_deref()));
        self.last = Some((Choice { fast: false, ..choice.clone() }, chat));
    }

    pub fn favorites(&self) -> &[Favorite] {
        &self.favorites
    }

    pub fn is_favorite(&self, agent: &AgentId, value: &str) -> bool {
        self.favorites.iter().any(|f| f.agent == *agent && f.value == value)
    }

    /// Star model `value` of `agent`, called `name`, or take its star.
    pub fn toggle_favorite(&mut self, agent: &AgentId, value: &str, name: &str, cx: &mut Context<Self>) {
        match self.favorites.iter().position(|f| f.agent == *agent && f.value == value) {
            Some(at) => _ = self.favorites.remove(at),
            None => self.favorites.push(Favorite { agent: agent.clone(), value: value.to_owned(), name: name.to_owned() }),
        }
        let lines = self.favorites.iter().map(|f| format!("{}\t{}\t{}\n", f.agent, f.value, f.name));
        crate::window_state::write(&favorites_file(), &lines.collect::<String>());
        cx.notify();
    }
}

/// Run `line`, write it `lines`, and read what it offers from its answers.
fn ask_agent(
    driver: &mut dyn tern_chat::ChatDriver,
    line: &str,
    lines: &[String],
    env: HashMap<String, String>,
) -> (Vec<Model>, Option<Settings>) {
    let mut c = Command::new(crate::platform::shell());
    c.args(crate::platform::shell_command_args(line))
        // A folder of Tern's own: the agent reads no project's settings.
        .current_dir(if crate::dirs::data().is_dir() { crate::dirs::data() } else { std::env::temp_dir() })
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match c.spawn() {
        Ok(child) => child,
        Err(e) => {
            log::warn!("models: {} did not start: {e}", driver.agent());
            return (vec![], None);
        },
    };
    let mut stdin = child.stdin.take();
    let wrote = stdin.as_mut().is_some_and(|i| lines.iter().all(|l| writeln!(i, "{l}").is_ok()) && i.flush().is_ok());
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(out) = child.stdout.take().filter(|_| wrote) {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
    } else {
        drop(tx);
    }
    let until = Instant::now() + LIMIT;
    let mut t = Transcript::default();
    let mut settings = None;
    let more = lines.iter().any(|l| l.contains("get_settings"));
    while t.models.is_empty() || (more && settings.is_none()) {
        let Ok(line) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) else { break };
        driver.fold_line(&mut t, &line);
        for reply in std::mem::take(&mut t.replies) {
            match reply {
                ControlReply::Settings(s) => settings = Some(s),
                // One too old to say has none.
                ControlReply::Failed { .. } => settings = Some(Settings::default()),
                _ => {},
            }
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    (t.models, settings)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tern_agent::AgentId;
    use tern_chat::Model;

    use super::{Offer, Stamp, key, last_text, offers_text, read_favorites, read_last, read_last_account, read_offers};
    use crate::model_picker::Choice;

    #[test]
    fn what_agents_offer_survives_the_disk() {
        let model = Model {
            value: "opus".into(),
            name: "Opus 5.5".into(),
            efforts: vec!["low".into(), "high".into()],
            default_effort: Some("high".into()),
            resolved: "claude-opus-5-5".into(),
            fast: true,
            ..Default::default()
        };
        let stamp = Stamp { command: "/bin/claude@1:2".into(), files: "a|b".into() };
        let offer = Offer { models: vec![model], ultracode: true, effort: Some("medium".into()), stamp };
        let offers = BTreeMap::from([("claude@account-3".to_owned(), offer.clone()), ("codex".to_owned(), offer.clone())]);
        assert_eq!(read_offers(&offers_text(&offers)), offers);
        // Claude's from before accounts: whose they were is not known.
        let old = BTreeMap::from([("claude".to_owned(), offer)]);
        assert!(read_offers(&offers_text(&old)).is_empty());
        assert!(read_offers("not json").is_empty());
        let choice = Choice { agent: Some(AgentId::new("codex")), effort: Some("low".into()), fast: true, ..Default::default() };
        assert_eq!(read_last(&last_text(&choice, true, None)), Some((Choice { fast: false, ..choice }, true)));
        let shell = Choice::default();
        assert_eq!(read_last(&last_text(&shell, false, Some("acc-2"))), Some((shell.clone(), false)));
        assert_eq!(read_last_account(&last_text(&shell, false, Some("acc-2"))).as_deref(), Some("acc-2"));
        assert_eq!(read_last_account(&last_text(&shell, false, None)), None);
        let stars = read_favorites("claude\topus\tOpus 5.5\nbroken\ncodex\tgpt\tGPT 6 Luna\n");
        assert_eq!(stars.len(), 2);
        assert_eq!((stars[1].agent.as_str(), stars[1].name.as_str()), ("codex", "GPT 6 Luna"));
    }

    #[test]
    fn claude_offers_are_kept_per_account() {
        let claude = AgentId::new("claude");
        assert_eq!(key(&claude, "account-3"), "claude@account-3");
        assert_eq!(key(&claude, ""), key(&claude, "default"));
        assert_eq!(key(&AgentId::new("codex"), "account-3"), "codex");
    }

    #[test]
    fn an_answer_is_outdated_by_an_update_or_a_new_sign_in() {
        let was = Stamp { command: "claude@1".into(), files: "s@1|c@1".into() };
        assert!(!was.outdated_by(&was.clone()));
        assert!(was.outdated_by(&Stamp { command: "claude@2".into(), ..was.clone() }));
        assert!(was.outdated_by(&Stamp { files: "s@1|c@2".into(), ..was.clone() }));
        // Its command not looked for yet, on either side: no change.
        assert!(!was.outdated_by(&Stamp { command: String::new(), ..was.clone() }));
        assert!(!Stamp { command: String::new(), ..was.clone() }.outdated_by(&was));
    }
}
