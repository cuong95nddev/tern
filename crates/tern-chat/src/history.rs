//! Session History (Orca's "Agent Session History"): every conversation the
//! agents saved, in any folder, read from their own files: Claude's
//! `<config>/projects/*/<id>.jsonl`, Codex's `<home>/sessions/**/rollout-*.jsonl`
//! (named by its `session_index.jsonl`). Only the newest files are read, and a
//! file read once is kept until it changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::Value;

/// How many files a scan reads, by default; "Show more" adds as many again.
pub const DEPTH: usize = 250;

/// The longest preview kept, in characters.
const PREVIEW_MAX: usize = 240;

/// A file bigger than this is read only at its start and its end (its
/// messages aren't counted): the newest few hundred files of a busy machine
/// are gigabytes.
const WHOLE_MAX: u64 = 8 << 20;

/// How much of each end of a big file is read.
const END: u64 = 1 << 20;

/// Where an agent keeps its conversations: one Claude account's config
/// folder, Codex's home.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Source {
    pub agent: String,
    pub config: PathBuf,
}

/// Who said a line a session shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    User,
    Agent,
}

/// A conversation an agent saved, as Session History lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub agent: String,
    /// The config folder it is saved under (a Claude account's, Codex's home).
    pub config: PathBuf,
    pub id: String,
    /// What the user or the agent named it, else its first prompt.
    pub title: String,
    /// Whether `title` is a name given to it (not its first prompt).
    pub named: bool,
    /// The folder it was started in.
    pub cwd: Option<PathBuf>,
    pub branch: Option<String>,
    pub model: Option<String>,
    /// When its first line was written (ms since the Unix epoch).
    pub created: Option<u64>,
    /// When its file last changed.
    pub updated: SystemTime,
    /// The user's prompts and the agent's answers (unknown for a big file).
    pub messages: Option<u32>,
    pub first_prompt: Option<String>,
    /// The latest thing said in it.
    pub last: Option<(Who, String)>,
    /// Its file.
    pub path: PathBuf,
}

impl Session {
    /// What deleting it removes: its file, and the folder of the same name
    /// beside it where Claude keeps its sub-agents and big tool results.
    pub fn files(&self) -> Vec<PathBuf> {
        let side = self.path.with_extension("");
        let mut files = vec![self.path.clone()];
        if side != self.path && side.is_dir() {
            files.push(side);
        }
        files
    }
}

/// What a scan found.
#[derive(Debug, Default, Clone)]
pub struct Scan {
    /// Newest first.
    pub sessions: Vec<Session>,
    /// Whether older files were left unread (the depth was reached).
    pub more: bool,
}

/// The conversations saved under `sources`, newest first: the `depth` newest
/// files, and, with `scope`, only those started in that folder or below it
/// (older ones of the folder are read too, up to `depth`).
pub fn scan(sources: &[Source], depth: usize, scope: Option<&Path>) -> Scan {
    let mut files: Vec<(SystemTime, u64, PathBuf, usize)> = Vec::new();
    for (ix, s) in sources.iter().enumerate() {
        let found = match s.agent.as_str() {
            tern_agent::CLAUDE => claude_files(&s.config, scope),
            tern_agent::CODEX => codex_files(&s.config),
            _ => Vec::new(),
        };
        files.extend(found.into_iter().map(|(m, len, p)| (m, len, p, ix)));
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let titles: HashMap<PathBuf, HashMap<String, String>> =
        sources.iter().filter(|s| s.agent == tern_agent::CODEX).map(|s| (s.config.clone(), codex_titles(&s.config))).collect();
    let mut out = Scan::default();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    // Read in batches, a file a thread at a time, until `depth` are listed.
    let mut rest = files.as_slice();
    while !rest.is_empty() {
        if out.sessions.len() >= depth {
            out.more = true;
            break;
        }
        let (batch, after) = rest.split_at(rest.len().min(threads * 8));
        rest = after;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut found: Vec<(usize, Session)> = std::thread::scope(|sc| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    sc.spawn(|| {
                        let mut got = Vec::new();
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some((modified, len, path, ix)) = batch.get(i) else { break };
                            let source = &sources[*ix];
                            if let Some(s) = cached(path, *modified, *len, || parse(source, path, *modified)) {
                                got.push((i, s));
                            }
                        }
                        got
                    })
                })
                .collect();
            workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
        });
        found.sort_by_key(|f| f.0);
        for (_, mut session) in found {
            if out.sessions.len() >= depth {
                out.more = true;
                break;
            }
            if session.agent == tern_agent::CODEX
                && let Some(name) = titles.get(&session.config).and_then(|t| t.get(&session.id))
            {
                session.title = name.clone();
                session.named = true;
            }
            if scope.is_some_and(|root| !session.cwd.as_deref().is_some_and(|c| c.starts_with(root))) {
                continue;
            }
            out.sessions.push(session);
        }
    }
    out
}

/// A file's session as last read, else read now (none: not a session to list).
fn cached(path: &Path, modified: SystemTime, len: u64, read: impl FnOnce() -> Option<Session>) -> Option<Session> {
    type Cache = Mutex<HashMap<PathBuf, (SystemTime, u64, Option<Session>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((m, l, s)) = cache.lock().ok()?.get(path)
        && *m == modified
        && *l == len
    {
        return s.clone();
    }
    let session = read();
    if let Ok(mut c) = cache.lock() {
        c.insert(path.to_owned(), (modified, len, session.clone()));
    }
    session
}

fn parse(source: &Source, path: &Path, modified: SystemTime) -> Option<Session> {
    let (text, whole) = read_ends(path).ok()?;
    let mut s = match source.agent.as_str() {
        tern_agent::CLAUDE => parse_claude(source, path, &text, modified),
        tern_agent::CODEX => parse_codex(source, path, &text, modified),
        _ => None,
    }?;
    if !whole {
        s.messages = None;
    }
    Some(s)
}

/// The text of the file at `path`, whole when it is small, else its first
/// and its last whole lines (and false).
fn read_ends(path: &Path) -> std::io::Result<(String, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len <= WHOLE_MAX {
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        return Ok((String::from_utf8_lossy(&buf).into_owned(), true));
    }
    let mut head = vec![0; END as usize];
    f.read_exact(&mut head)?;
    let head = String::from_utf8_lossy(&head);
    let head = head.rsplit_once('\n').map_or("", |(h, _)| h);
    f.seek(SeekFrom::Start(len - END))?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail)?;
    let tail = String::from_utf8_lossy(&tail);
    let tail = tail.split_once('\n').map_or("", |(_, t)| t);
    Ok((format!("{head}\n{tail}"), false))
}

/// A file's time and size.
fn stamp(p: &Path) -> Option<(SystemTime, u64)> {
    let m = p.metadata().ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Claude's conversation files: in every project folder, or with `scope`
/// only those of that folder and the folders under it.
fn claude_files(config: &Path, scope: Option<&Path>) -> Vec<(SystemTime, u64, PathBuf)> {
    let Ok(dirs) = std::fs::read_dir(config.join("projects")) else { return Vec::new() };
    // Long paths are cut and hashed, so a scope's slug is matched on its start.
    let slug = scope.map(crate::claude::launch::project_slug);
    let prefix = slug.as_deref().map(|s| &s[..s.len().min(150)]);
    dirs.flatten()
        .filter(|d| prefix.is_none_or(|p| d.file_name().to_string_lossy().starts_with(p)))
        .filter_map(|d| std::fs::read_dir(d.path()).ok())
        .flat_map(|files| files.flatten().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| stamp(&p).map(|(m, l)| (m, l, p)))
        .collect()
}

/// Codex's rollouts (compressed ones aren't read).
fn codex_files(home: &Path) -> Vec<(SystemTime, u64, PathBuf)> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<(SystemTime, u64, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let p = e.path();
            if depth > 0 {
                walk(&p, depth - 1, out);
            } else if p.extension().is_some_and(|x| x == "jsonl")
                && let Some((m, l)) = stamp(&p)
            {
                out.push((m, l, p));
            }
        }
    }
    let mut out = Vec::new();
    walk(&home.join("sessions"), 3, &mut out);
    out
}

/// The names Codex gave its threads, by id: the latest of each.
fn codex_titles(home: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(home.join("session_index.jsonl")) else { return HashMap::new() };
    text.lines()
        .filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            let name = v.get("thread_name")?.as_str()?.trim();
            let id = v.get("id")?.as_str()?.to_owned();
            (!name.is_empty()).then(|| (id, name.to_owned()))
        })
        .collect()
}

/// `s` on one line, cut to `max` characters.
fn one_line(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > max { joined.chars().take(max - 1).collect::<String>() + "…" } else { joined }
}

/// The value after `needle` (`"key":"`) in a line, unparsed (a cheap look at a line
/// too big to parse for one field).
fn field<'a>(line: &'a str, needle: &str) -> Option<&'a str> {
    let start = line.find(needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(&rest[..end]).filter(|v| !v.is_empty() && !v.contains('\\'))
}

/// Milliseconds since the Unix epoch of an RFC 3339 time.
fn epoch_ms(s: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().and_then(|t| u64::try_from(t.timestamp_millis()).ok())
}

/// The words of a typed prompt: none for the tags harnesses wrap commands,
/// caveats and reminders in.
fn prompt_text(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && !text.starts_with('<')).then(|| text.to_owned())
}

fn parse_claude(source: &Source, path: &Path, text: &str, updated: SystemTime) -> Option<Session> {
    let id = path.file_stem()?.to_string_lossy().into_owned();
    let (mut named, mut titled, mut summary) = (None, None, None);
    let (mut cwd, mut created) = (None, None);
    let (mut first_prompt, mut last_user, mut last_agent): (Option<String>, Option<(usize, String)>, Option<usize>) = (None, None, None);
    let mut messages = 0u32;
    let lines: Vec<&str> = text.lines().collect();
    for (ix, line) in lines.iter().enumerate() {
        if created.is_none() {
            created = field(line, "\"timestamp\":\"").and_then(epoch_ms);
        }
        if cwd.is_none() {
            cwd = field(line, "\"cwd\":\"").map(PathBuf::from);
        }
        let kind = field(line, "\"type\":\"");
        let wanted = matches!(kind, Some("custom-title" | "ai-title" | "summary"))
            // A prompt, not a tool's result carried back.
            || (line.contains("\"type\":\"user\"") && !line.contains("\"tool_result\""))
            || line.contains("\"type\":\"assistant\"");
        if !wanted {
            continue;
        }
        if line.contains("\"type\":\"assistant\"") && !line.contains("\"isSidechain\":true") && kind != Some("user") {
            if line.contains("{\"type\":\"text\"") {
                messages += 1;
                last_agent = Some(ix);
            }
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let s = |key: &str| v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        match v.get("type").and_then(Value::as_str) {
            Some("custom-title") => named = s("customTitle").or(named),
            Some("ai-title") => titled = s("aiTitle").or(titled),
            Some("summary") => summary = s("summary").or(summary),
            Some("user") => {
                if let Some(p) = claude_prompt(&v) {
                    messages += 1;
                    first_prompt.get_or_insert_with(|| p.clone());
                    last_user = Some((ix, p));
                }
            },
            _ => {},
        }
    }
    let first = first_prompt?;
    // The branch it is on now: the last line that tells.
    let branch = lines.iter().rev().take(200).find_map(|l| field(l, "\"gitBranch\":\"").filter(|b| *b != "HEAD")).map(str::to_owned);
    let agent_line = last_agent.and_then(|ix| serde_json::from_str::<Value>(lines[ix]).ok());
    let model = agent_line.as_ref().and_then(|v| v.pointer("/message/model")?.as_str().map(str::to_owned)).filter(|m| !m.starts_with('<'));
    let agent_text = agent_line.as_ref().and_then(claude_text);
    let last = match (last_user, last_agent.zip(agent_text)) {
        (Some((u, p)), Some((a, t))) => Some(if a > u { (Who::Agent, t) } else { (Who::User, p) }),
        (Some((_, p)), None) => Some((Who::User, p)),
        (None, Some((_, t))) => Some((Who::Agent, t)),
        (None, None) => None,
    };
    let given = named.clone().or(titled).or(summary);
    Some(Session {
        agent: source.agent.clone(),
        config: source.config.clone(),
        id,
        named: given.is_some(),
        title: given.unwrap_or_else(|| one_line(&first, 100)),
        cwd,
        branch,
        model,
        created,
        updated,
        messages: Some(messages),
        first_prompt: Some(first),
        last: last.map(|(w, t)| (w, one_line(&t, PREVIEW_MAX))),
        path: path.to_owned(),
    })
}

/// The words of a Claude user line the user typed.
fn claude_prompt(v: &Value) -> Option<String> {
    if v.get("isMeta").and_then(Value::as_bool) == Some(true) || v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.as_str(),
        Value::Array(blocks) => blocks.iter().find(|b| b.get("type").and_then(Value::as_str) == Some("text"))?.get("text")?.as_str()?,
        _ => return None,
    };
    prompt_text(text)
}

/// The words of a Claude answer line.
fn claude_text(v: &Value) -> Option<String> {
    let blocks = v.pointer("/message/content")?.as_array()?;
    let text: Vec<&str> =
        blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("text")).filter_map(|b| b.get("text")?.as_str()).collect();
    let text = text.join(" ");
    (!text.trim().is_empty()).then_some(text)
}

fn parse_codex(source: &Source, path: &Path, text: &str, updated: SystemTime) -> Option<Session> {
    let mut lines = text.lines();
    let meta: Value = serde_json::from_str(lines.next()?).ok()?;
    if meta.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    let p = meta.get("payload")?;
    // A sub-agent's thread is shown in its parent's.
    if p.get("thread_source").and_then(Value::as_str) == Some("subagent") || p.get("source").is_some_and(Value::is_object) {
        return None;
    }
    let id = p.get("id").and_then(Value::as_str)?.to_owned();
    let cwd = p.get("cwd").and_then(Value::as_str).map(PathBuf::from);
    let branch = p.pointer("/git/branch").and_then(Value::as_str).map(str::to_owned);
    let created = p.get("timestamp").and_then(Value::as_str).and_then(epoch_ms);
    let (mut model, mut first_prompt, mut last, mut messages) = (None, None, None, 0u32);
    for line in lines {
        if model.is_none() && line.contains("\"turn_context\"") {
            let v: Option<Value> = serde_json::from_str(line).ok();
            model = v.and_then(|v| v.pointer("/payload/model")?.as_str().map(str::to_owned));
            continue;
        }
        if !line.contains("\"item_completed\"") || !(line.contains("\"UserMessage\"") || line.contains("\"AgentMessage\"")) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(item) = v.pointer("/payload/item") else { continue };
        let words = || {
            let parts = item.get("content")?.as_array()?;
            let t: Vec<&str> = parts.iter().filter_map(|p| p.get("text")?.as_str()).collect();
            Some(t.join("\n"))
        };
        match item.get("type").and_then(Value::as_str) {
            Some("UserMessage") => {
                if let Some(t) = words().as_deref().and_then(prompt_text) {
                    messages += 1;
                    first_prompt.get_or_insert_with(|| t.clone());
                    last = Some((Who::User, t));
                }
            },
            Some("AgentMessage") => {
                if let Some(t) = words().filter(|t| !t.trim().is_empty()) {
                    messages += 1;
                    last = Some((Who::Agent, t));
                }
            },
            _ => {},
        }
    }
    let first = first_prompt?;
    Some(Session {
        agent: source.agent.clone(),
        config: source.config.clone(),
        id,
        title: one_line(&first, 100),
        named: false,
        cwd,
        branch,
        model,
        created,
        updated,
        messages: Some(messages),
        first_prompt: Some(first),
        last: last.map(|(w, t)| (w, one_line(&t, PREVIEW_MAX))),
        path: path.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str, cwd: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-12-01T10:00:00.000Z","cwd":"{cwd}","gitBranch":"main","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    fn answer(text: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"model":"claude-x","role":"assistant","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    fn claude(dir: &Path) -> Source {
        Source { agent: tern_agent::CLAUDE.into(), config: dir.to_owned() }
    }

    #[test]
    fn a_session_s_files_take_the_folder_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abc.jsonl");
        std::fs::write(&path, user("Hi", "/a")).unwrap();
        let s = parse(&claude(dir.path()), &path, SystemTime::now()).unwrap();
        assert_eq!(s.files(), vec![path.clone()]);
        std::fs::create_dir(dir.path().join("abc")).unwrap();
        assert_eq!(s.files(), vec![path, dir.path().join("abc")]);
    }

    #[test]
    fn claude_sessions_from_every_folder_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("projects").join("-a-b");
        let c = dir.path().join("projects").join("-c");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&c).unwrap();
        let tool = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"x"}]}}"#;
        let old = [
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"meta"}}"#.to_owned(),
            user("<command-name>/clear</command-name>", "/a/b"),
            user("Fix   the\\nbuild", "/a/b"),
            tool.to_owned(),
            answer("Done, it builds."),
        ];
        std::fs::write(a.join("old.jsonl"), old.join("\n")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let new = [
            user("Add a test", "/c"),
            answer("Added."),
            user("Thanks", "/c"),
            r#"{"type":"custom-title","customTitle":"Mine"}"#.to_owned(),
        ];
        std::fs::write(c.join("new.jsonl"), new.join("\n")).unwrap();
        std::fs::write(c.join("empty.jsonl"), r#"{"type":"mode","mode":"default"}"#).unwrap();

        let got = scan(&[claude(dir.path())], DEPTH, None);
        assert!(!got.more);
        let s: Vec<_> = got.sessions.iter().map(|s| (s.id.as_str(), s.title.as_str(), s.named)).collect();
        assert_eq!(s, [("new", "Mine", true), ("old", "Fix the build", false)]);
        let old = &got.sessions[1];
        assert_eq!(old.cwd.as_deref(), Some(Path::new("/a/b")));
        assert_eq!(old.branch.as_deref(), Some("main"));
        assert_eq!(old.model.as_deref(), Some("claude-x"));
        assert_eq!(old.messages, Some(2));
        assert_eq!(old.last, Some((Who::Agent, "Done, it builds.".into())));
        assert_eq!(got.sessions[0].last, Some((Who::User, "Thanks".into())));
        assert_eq!(old.created, epoch_ms("2026-12-01T10:00:00.000Z"));

        let scoped = scan(&[claude(dir.path())], DEPTH, Some(Path::new("/a")));
        assert_eq!(scoped.sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["old"]);
        let one = scan(&[claude(dir.path())], 1, None);
        assert!(one.more);
        assert_eq!(one.sessions.len(), 1);
    }

    #[test]
    fn codex_rollouts_named_by_the_index_without_sub_agents() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/12/18");
        std::fs::create_dir_all(&day).unwrap();
        let meta = |id: &str, extra: &str| {
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/w","timestamp":"2026-12-18T00:00:00Z","git":{{"branch":"dev"}}{extra}}}}}"#
            )
        };
        let item = |kind: &str, text: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"{kind}","content":[{{"type":"text","text":"{text}"}}]}}}}}}"#
            )
        };
        let ctx = r#"{"type":"turn_context","payload":{"model":"gpt-x"}}"#;
        let main = [meta("t1", ""), ctx.to_owned(), item("UserMessage", "Make a logo"), item("AgentMessage", "Here it is")];
        std::fs::write(day.join("rollout-2026-12-18T00-00-00-t1.jsonl"), main.join("\n")).unwrap();
        let sub = [meta("t2", r#","thread_source":"subagent""#), item("UserMessage", "sub")];
        std::fs::write(day.join("rollout-2026-12-18T00-00-01-t2.jsonl"), sub.join("\n")).unwrap();
        let plain = [meta("t3", ""), item("UserMessage", "Untitled one")];
        std::fs::write(day.join("rollout-2026-12-18T00-00-02-t3.jsonl"), plain.join("\n")).unwrap();
        std::fs::write(dir.path().join("session_index.jsonl"), r#"{"id":"t1","thread_name":"Logo"}"#).unwrap();

        let got = scan(&[Source { agent: tern_agent::CODEX.into(), config: dir.path().to_owned() }], DEPTH, None);
        let mut s: Vec<_> = got.sessions.iter().map(|s| (s.id.as_str(), s.title.as_str())).collect();
        s.sort();
        assert_eq!(s, [("t1", "Logo"), ("t3", "Untitled one")]);
        let t1 = got.sessions.iter().find(|s| s.id == "t1").unwrap();
        assert_eq!((t1.model.as_deref(), t1.branch.as_deref(), t1.messages), (Some("gpt-x"), Some("dev"), Some(2)));
        assert_eq!(t1.last, Some((Who::Agent, "Here it is".into())));
    }
}

#[cfg(test)]
mod real {
    /// `cargo test -p tern-chat real_scan -- --ignored --nocapture`: time a
    /// scan of this machine's sessions.
    #[test]
    #[ignore]
    fn real_scan() {
        let home = std::env::home_dir().unwrap();
        let sources = [
            super::Source { agent: tern_agent::CLAUDE.into(), config: home.join(".claude") },
            super::Source { agent: tern_agent::CODEX.into(), config: home.join(".codex") },
        ];
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let got = super::scan(&sources, super::DEPTH, None);
            eprintln!("{} sessions, more={} in {:?}", got.sessions.len(), got.more, t.elapsed());
        }
        for s in super::scan(&sources, 8, None).sessions {
            eprintln!(
                "{} | {} | {:?} | {:?} | {} | {:?}",
                s.agent,
                s.title,
                s.cwd,
                s.model,
                s.messages.unwrap_or(0),
                s.last.map(|l| l.1.chars().take(60).collect::<String>())
            );
        }
    }
}
