//! How a chat starts Claude Code headless, and the lines it writes to it.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::driver::Fork;
use crate::model::PermissionMode;

/// What a chat starts Claude with.
#[derive(Debug, Clone)]
pub struct Launch {
    /// The conversation: resumed when it was saved, else started under this id.
    pub session: String,
    pub resume: bool,
    pub model: Option<String>,
    pub mode: Option<PermissionMode>,
    /// It starts as a copy of another conversation, up to an entry of it
    /// (a rewind): under `session`, a new id.
    pub fork: Option<Fork>,
}

impl Launch {
    /// Claude's arguments (after the program name).
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> =
            ["--output-format", "stream-json", "--input-format", "stream-json", "--verbose", "--include-partial-messages"]
                .map(str::to_owned)
                .into();
        // Permission requests come to the chat (as `can_use_tool`).
        a.extend(["--permission-prompt-tool".into(), "stdio".into()]);
        // The user's messages come back once received.
        a.push("--replay-user-messages".into());
        if let Some(Fork { from, through: Some(through) }) = &self.fork {
            a.extend(["--resume".into(), from.clone(), "--resume-session-at".into(), through.clone(), "--fork-session".into()]);
            a.extend(["--session-id".into(), self.session.clone()]);
        } else if self.resume && self.fork.is_none() {
            a.extend(["--resume".into(), self.session.clone()]);
        } else {
            a.extend(["--session-id".into(), self.session.clone()]);
        }
        if let Some(m) = &self.model {
            a.extend(["--model".into(), m.clone()]);
        }
        if let Some(m) = self.mode {
            a.extend(["--permission-mode".into(), m.as_str().into()]);
        }
        a
    }
}

/// Where a rewind to before user message `prompt` (its `uuid`) cuts the
/// saved conversation `text` (JSONL): the entry before it, by its
/// `parentUuid`, past the caveat Claude writes before a slash command's
/// line, so the next message isn't read as that command. `Some(None)` for
/// the first message; `None` when it isn't there.
pub fn rewind_point(text: &str, prompt: &str) -> Option<Option<String>> {
    let parent = |v: &Value| v.get("parentUuid").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_owned);
    let mut caveats: std::collections::HashMap<String, Option<String>> = std::collections::HashMap::new();
    for line in text.lines() {
        let caveat = line.contains("<local-command-caveat>");
        if !caveat && !line.contains(prompt) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(uuid) = v.get("uuid").and_then(Value::as_str) else { continue };
        if uuid == prompt {
            let p = parent(&v);
            return Some(match p.as_ref().and_then(|p| caveats.get(p)) {
                Some(before) => before.clone(),
                None => p,
            });
        }
        let meta = v.get("isMeta").and_then(Value::as_bool) == Some(true);
        let content = v.pointer("/message/content").and_then(Value::as_str).unwrap_or_default();
        if caveat && meta && content.starts_with("<local-command-caveat>") {
            caveats.insert(uuid.to_owned(), parent(&v));
        }
    }
    None
}

/// Where a fork of saved conversation `text` (JSONL) from its latest
/// response cuts: the last line of Claude's main thread that calls no tool
/// (one cut after a call would leave it without its result), and when it
/// was saved (ms since the Unix epoch). None when Claude hasn't answered yet.
pub fn fork_point(text: &str) -> Option<(String, Option<u64>)> {
    text.lines().rev().filter(|l| l.contains("\"assistant\"")).find_map(|line| {
        let v = serde_json::from_str::<Value>(line).ok()?;
        if v.get("type").and_then(Value::as_str) != Some("assistant") || v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let blocks = v.pointer("/message/content")?.as_array()?;
        if blocks.is_empty() || blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use")) {
            return None;
        }
        let at = v.get("timestamp").and_then(Value::as_str).and_then(crate::claude::fold::timestamp_ms);
        v.get("uuid").and_then(Value::as_str).map(|u| (u.to_owned(), at))
    })
}

/// How descriptor `d` starts its agent: its command, then its args, each
/// quoted with `quote` for the shell that runs the line.
pub fn start(d: &tern_agent::Descriptor, quote: fn(&str) -> String) -> String {
    std::iter::once(d.command.clone()).chain(d.args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ")
}

/// The shell line that starts Claude: `start` (see [`start`]), `user`'s own
/// arguments, as typed (shell syntax), and `args`, each quoted with `quote`
/// for the shell that runs the line. The daemon puts the hook settings
/// file's path in place of the placeholder (or drops the flag without hooks).
pub fn claude_line(start: &str, user: &str, args: &[String], quote: fn(&str) -> String) -> String {
    let mut line = start.to_owned();
    if !user.is_empty() {
        line.push(' ');
        line.push_str(user);
    }
    line.push_str(" --settings {tern-settings}");
    for a in args {
        line.push(' ');
        line.push_str(&quote(a));
    }
    line
}

/// The lines a chat writes to Claude's stdin (one JSON message each).
pub mod wire {
    use serde_json::{Value, json};

    use super::{SAID, deny_message, new_session_id};
    use crate::claude::fold::success;
    use crate::model::{Answer, Ask, Elicit, ElicitAnswer, PermissionMode};

    fn control(request: Value) -> String {
        json!({ "type": "control_request", "request_id": new_session_id(), "request": request }).to_string()
    }

    /// The request asking `c`: its id and the line; none for what Claude
    /// can't be asked (a goal: Claude has none).
    pub fn control_request(c: &crate::Control) -> Option<(String, String)> {
        use crate::Control;
        let request = match c {
            Control::McpStatus => json!({ "subtype": "mcp_status" }),
            Control::McpToggle { server, enabled } => json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": enabled }),
            Control::McpReconnect { server } => json!({ "subtype": "mcp_reconnect", "serverName": server }),
            Control::McpSignIn { server } => json!({ "subtype": "mcp_authenticate", "serverName": server }),
            Control::McpCallback { server, url } => {
                json!({ "subtype": "mcp_oauth_callback_url", "serverName": server, "callbackUrl": url })
            },
            Control::Usage => json!({ "subtype": "get_usage" }),
            Control::Title { about } => json!({ "subtype": "generate_session_title", "description": about, "persist": true }),
            Control::TitleFor { about } => json!({ "subtype": "generate_session_title", "description": about, "persist": false }),
            Control::Settings => json!({ "subtype": "get_settings" }),
            Control::Rename { title } => json!({ "subtype": "rename_session", "title": title, "source": "host" }),
            Control::StopTask { task_id } => json!({ "subtype": "stop_task", "task_id": task_id }),
            Control::ContextUsage => json!({ "subtype": "get_context_usage", "detail": "summary" }),
            Control::GoalClear | Control::GoalStatus { .. } => return None,
        };
        let id = new_session_id();
        Some((id.clone(), json!({ "type": "control_request", "request_id": id, "request": request }).to_string()))
    }

    /// The first line: Claude answers with its commands, models and the rest.
    /// Asked here, not with its `--prompt-suggestions`, which a version that
    /// doesn't know it wouldn't start with. The user's own setting still
    /// turns the suggestions off.
    pub fn initialize() -> String {
        control(json!({ "subtype": "initialize", "hooks": null, "promptSuggestions": true }))
    }

    /// A user message in conversation `session`: `images` (media type,
    /// bytes) then `text`. Gives its id and the line. Sent while a turn runs,
    /// Claude queues it.
    pub fn user(session: &str, text: &str, images: &[(&str, &[u8])]) -> (String, String) {
        use base64::Engine as _;
        let uuid = new_session_id();
        let mut content: Vec<Value> = images
            .iter()
            .map(|(media, bytes)| {
                let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                json!({ "type": "image", "source": { "type": "base64", "media_type": media, "data": data } })
            })
            .collect();
        if !text.is_empty() || content.is_empty() {
            content.push(json!({ "type": "text", "text": text }));
        }
        let line = json!({
            "type": "user",
            "uuid": uuid,
            "session_id": session,
            "parent_tool_use_id": null,
            "message": { "role": "user", "content": content },
        })
        .to_string();
        (uuid, line)
    }

    /// Move tool call `tool_use_id` (a command, a subagent) that runs in the
    /// foreground to the background, as Ctrl+B does in Claude Code: it goes
    /// on, and the turn no longer waits for it.
    pub fn background_task(tool_use_id: &str) -> String {
        control(json!({ "subtype": "background_tasks", "tool_use_id": tool_use_id }))
    }

    /// The answer to permission request `ask`.
    pub fn answer(ask: &Ask, answer: &Answer) -> String {
        let id = ask.tool_use_id.clone();
        let response = match answer {
            Answer::Allow => json!({ "behavior": "allow", "updatedInput": ask.input, "toolUseID": id }),
            Answer::AllowSession if ask.suggestions.is_array() => {
                json!({ "behavior": "allow", "updatedInput": ask.input, "updatedPermissions": ask.suggestions, "toolUseID": id })
            },
            Answer::AllowSession => json!({ "behavior": "allow", "updatedInput": ask.input, "toolUseID": id }),
            Answer::Answered(answers) => {
                let mut input = ask.input.clone();
                if let Some(o) = input.as_object_mut() {
                    o.insert("answers".into(), answers.clone());
                }
                json!({ "behavior": "allow", "updatedInput": input, "toolUseID": id })
            },
            Answer::Deny | Answer::Withdrawn => json!({ "behavior": "deny", "message": deny_message(&ask.tool_name), "toolUseID": id }),
            Answer::DenyWith(words) => {
                json!({ "behavior": "deny", "message": format!("{} {SAID}{words}", deny_message(&ask.tool_name)), "toolUseID": id })
            },
        };
        success(&ask.request_id, response).to_string()
    }

    /// The answer to elicitation `e`: accept with `content` (the form's
    /// values), or decline.
    pub fn elicit(e: &Elicit, answer: &ElicitAnswer) -> String {
        let response = match answer {
            ElicitAnswer::Accept(content) => json!({ "action": "accept", "content": content }),
            ElicitAnswer::Decline | ElicitAnswer::Withdrawn => json!({ "action": "decline" }),
        };
        success(&e.request_id, response).to_string()
    }

    /// Stop the running turn.
    pub fn interrupt() -> String {
        control(json!({ "subtype": "interrupt" }))
    }

    pub fn set_permission_mode(mode: PermissionMode) -> String {
        control(json!({ "subtype": "set_permission_mode", "mode": mode.as_str() }))
    }

    pub fn set_model(model: &str) -> String {
        control(json!({ "subtype": "set_model", "model": model }))
    }

    /// The effort level from now on, as Claude Code's `/effort` sets it.
    pub fn set_effort(effort: &str) -> String {
        control(json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } }))
    }

    /// Fast mode from now on, or the user's own setting again.
    pub fn set_fast(on: bool) -> String {
        control(json!({ "subtype": "apply_flag_settings", "settings": { "fastMode": on.then_some(true) } }))
    }

    /// Ultracode from now on, or not.
    pub fn set_ultracode(on: bool) -> String {
        control(json!({ "subtype": "apply_flag_settings", "settings": { "ultracode": on } }))
    }
}

/// What comes before the user's own words in a denial that has them.
const SAID: &str = "The user said: ";

/// The user's own words in a denial's `message`, when it has them.
pub fn denial_words(message: &str) -> Option<String> {
    message.split_once(SAID).map(|(_, w)| w.to_owned()).filter(|w| !w.trim().is_empty())
}

/// What Claude is told when the user says no.
fn deny_message(tool: &str) -> &'static str {
    match tool {
        "AskUserQuestion" => "The user dismissed these questions without answering. End your turn and wait for them.",
        "ExitPlanMode" => "The user asked you to keep planning. Revise the plan and call ExitPlanMode again.",
        _ => "The user denied this action.",
    }
}

/// A random UUID (v4): a new conversation's id, a message's.
pub fn new_session_id() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("random bytes");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// The folder Claude keeps the conversations started in `cwd` in, under
/// `config/projects`: the path with every other character turned into `-`.
fn project_dir(config: &Path, cwd: &Path) -> PathBuf {
    config.join("projects").join(project_slug(cwd))
}

/// The name of the folder under `projects` Claude keeps `cwd`'s
/// conversations in (a long one is cut and hashed: match its start).
pub(crate) fn project_slug(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The conversations Claude saved that were started in `cwd`, under its
/// config folder `config`, newest first: those with a message of the user's.
pub fn saved_sessions(config: &Path, cwd: &Path) -> Vec<crate::sessions::Saved> {
    let Ok(dir) = std::fs::read_dir(project_dir(config, cwd)) else { return Vec::new() };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .into_iter()
        .take(crate::sessions::SAVED_MAX)
        .filter_map(|(modified, path)| {
            let id = path.file_stem()?.to_string_lossy().into_owned();
            let title = saved_title(&std::fs::read_to_string(&path).ok()?)?;
            Some(crate::sessions::Saved { id, title, modified })
        })
        .collect()
}

/// What the user, else Claude, named a saved conversation (its `.jsonl`
/// text), if either did.
pub(crate) fn given_title(text: &str) -> Option<String> {
    let last = |kind: &str, key: &str| {
        text.lines().rev().filter(|l| l.contains(kind)).find_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            let named = v.get("type").and_then(Value::as_str) == Some(kind);
            v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| named && !s.is_empty()).map(str::to_owned)
        })
    };
    last("custom-title", "customTitle").or_else(|| last("ai-title", "aiTitle"))
}

/// What a saved conversation (its `.jsonl` text) is called: the name the
/// user gave it, else Claude's title for it, else its summary, else its
/// first prompt. None when the user never said anything in it.
fn saved_title(text: &str) -> Option<String> {
    let (mut named, mut titled, mut summary, mut prompt) = (None, None, None, None);
    for line in text.lines() {
        // Most lines are none of these: skip them unparsed.
        if !["\"custom-title\"", "\"ai-title\"", "\"summary\"", "\"user\""].iter().any(|t| line.contains(t)) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        match v.get("type").and_then(Value::as_str) {
            Some("custom-title") => named = text("customTitle").or(named),
            Some("ai-title") => titled = text("aiTitle").or(titled),
            Some("summary") => summary = text("summary").or(summary),
            Some("user") if prompt.is_none() => prompt = user_prompt(&v),
            _ => {},
        }
    }
    let prompt = prompt?;
    Some(named.or(titled).or(summary).unwrap_or(prompt))
}

/// The words of a user line the user typed: none for meta, side-chain and
/// tool-result lines, nor for the tags Claude wraps commands and reminders in.
fn user_prompt(v: &Value) -> Option<String> {
    if v.get("isMeta").and_then(Value::as_bool) == Some(true) || v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => s.as_str(),
        Value::Array(blocks) => blocks.iter().find(|b| b.get("type").and_then(Value::as_str) == Some("text"))?.get("text")?.as_str()?,
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty() && !text.starts_with('<')).then(|| crate::summary::first_line(text, 80))
}

/// Where Claude saved conversation `id` started in `cwd`, under its config
/// folder `config` (`~/.claude`), if it did.
pub fn transcript_path(config: &Path, cwd: &Path, id: &str) -> Option<PathBuf> {
    let file = format!("{id}.jsonl");
    let projects = config.join("projects");
    let direct = project_dir(config, cwd).join(&file);
    if direct.is_file() {
        return Some(direct);
    }
    // Long paths are cut and hashed: look in every folder.
    std::fs::read_dir(&projects).ok()?.flatten().map(|e| e.path().join(&file)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_denial_carries_what_the_user_said() {
        use crate::{Answer, Ask};
        let ask = Ask {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            tool_use_id: Some("t".into()),
            input: serde_json::json!({}),
            suggestions: serde_json::Value::Null,
            answer: None,
            agent: None,
        };
        let line: serde_json::Value = serde_json::from_str(&wire::answer(&ask, &Answer::DenyWith("use y".into()))).unwrap();
        let response = &line["response"]["response"];
        assert_eq!(response["behavior"], "deny");
        let message = response["message"].as_str().unwrap();
        assert!(message.starts_with("The user denied this action."), "{message}");
        assert_eq!(denial_words(message).as_deref(), Some("use y"));
        assert_eq!(denial_words("The user denied this action."), None);
    }

    #[test]
    fn user_messages_carry_images_before_text() {
        let (uuid, line) = wire::user("s", "look", &[("image/png", b"\x89PNG")]);
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["uuid"], uuid.as_str());
        let content = v["message"]["content"].as_array().unwrap();
        assert_eq!(content[0]["source"], serde_json::json!({"type":"base64","media_type":"image/png","data":"iVBORw=="}));
        assert_eq!(content[1], serde_json::json!({"type":"text","text":"look"}));
        let (_, line) = wire::user("s", "", &[("image/png", b"x")]);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["message"]["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_steer_moves_the_running_work_to_the_background_then_goes_in() {
        let mut d = super::super::ClaudeDriver::default();
        let (uuid, lines) = crate::ChatDriver::steer_lines(&mut d, "s", "how is it going?", &[], &["tu1".into()]);
        let v: Vec<Value> = lines.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(v[0]["request"], json!({"subtype":"background_tasks","tool_use_id":"tu1"}));
        // As the CLI's own: no `priority: now`, which would end the running
        // step as a Stop does; Claude takes it in as the call moved away ends.
        assert_eq!((v[1]["uuid"].as_str(), v[1].get("priority")), (Some(uuid.as_str()), None));
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn ids_are_uuids() {
        let id = new_session_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert_ne!(id, new_session_id());
    }

    #[test]
    fn it_asks_for_suggested_prompts_as_it_starts() {
        let v: serde_json::Value = serde_json::from_str(&super::wire::initialize()).unwrap();
        assert_eq!(v["request"]["subtype"], "initialize");
        assert_eq!(v["request"]["promptSuggestions"], true);
    }

    #[test]
    fn args_resume_or_start() {
        let mut l = Launch { session: "s".into(), resume: false, model: None, mode: Some(PermissionMode::Plan), fork: None };
        let a = l.args();
        assert!(a.windows(2).any(|w| w == ["--session-id", "s"]));
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        l.resume = true;
        assert!(l.args().windows(2).any(|w| w == ["--resume", "s"]));
    }

    #[test]
    fn a_fork_cuts_after_the_latest_response_that_calls_no_tool() {
        let lines = [
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"hi"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"content":[{"type":"text","text":"Looking"}]}}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"content":[{"type":"tool_use","id":"t","name":"Read","input":{}}]}}"#,
            r#"{"type":"assistant","uuid":"s1","isSidechain":true,"message":{"content":[{"type":"text","text":"sub"}]}}"#,
        ];
        assert_eq!(fork_point(&lines.join("\n")), Some(("a1".to_owned(), None)));
        assert_eq!(fork_point(lines[0]), None);
    }

    #[test]
    fn a_rewind_forks_the_conversation_up_to_its_point() {
        let fork = |through: Option<&str>| Fork { from: "old".into(), through: through.map(str::to_owned) };
        let l = Launch { session: "new".into(), resume: false, model: None, mode: None, fork: Some(fork(Some("p"))) };
        let a = l.args().join(" ");
        assert!(a.contains("--resume old --resume-session-at p --fork-session --session-id new"), "{a}");
        // Back to before the first message: a conversation of its own.
        let l = Launch { session: "new".into(), resume: true, model: None, mode: None, fork: Some(fork(None)) };
        let a = l.args().join(" ");
        assert!(a.contains("--session-id new") && !a.contains("--resume"), "{a}");
    }

    #[test]
    fn a_rewind_cuts_before_the_message_and_its_command_caveat() {
        let lines = [
            json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"hi"}}),
            json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"content":[]}}),
            json!({"type":"user","uuid":"u2","parentUuid":"a1","message":{"role":"user","content":"next"}}),
            json!({"type":"user","uuid":"c","parentUuid":"u2","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>Caveat</local-command-caveat>"}}),
            json!({"type":"user","uuid":"u3","parentUuid":"c","message":{"role":"user","content":"<command-name>/model</command-name>"}}),
        ];
        let text: String = lines.iter().map(|l| l.to_string() + "\n").collect();
        assert_eq!(rewind_point(&text, "u1"), Some(None));
        assert_eq!(rewind_point(&text, "u2"), Some(Some("a1".into())));
        assert_eq!(rewind_point(&text, "u3"), Some(Some("u2".into())));
        assert_eq!(rewind_point(&text, "nope"), None);
    }

    #[test]
    fn finds_a_saved_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("projects").join("-a-b-c");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("x.jsonl"), "").unwrap();
        assert_eq!(transcript_path(dir.path(), Path::new("/a/b.c"), "x"), Some(folder.join("x.jsonl")));
        assert_eq!(transcript_path(dir.path(), Path::new("/a/b.c"), "y"), None);
    }

    #[test]
    fn claude_gets_the_hook_settings_placeholder_as_it_is() {
        let args = ["--verbose".to_owned()];
        let q = |s: &str| format!("<{s}>");
        assert_eq!(claude_line("claude", "", &args, q), "claude --settings {tern-settings} <--verbose>");
        assert_eq!(claude_line("claude", "--foo", &args, q), "claude --foo --settings {tern-settings} <--verbose>");
        // A user file may change its command and args.
        let mut d = tern_agent::registry().get(tern_agent::CLAUDE).unwrap().clone();
        assert_eq!(start(&d, q), "claude");
        d.command = "claude-beta".into();
        d.args = vec!["--x".into()];
        assert_eq!(claude_line(&start(&d, q), "--foo", &args, q), "claude-beta <--x> --foo --settings {tern-settings} <--verbose>");
    }

    #[test]
    fn modes_cycle() {
        assert_eq!(PermissionMode::Auto.next(), PermissionMode::Default);
        assert_eq!(PermissionMode::parse("acceptEdits"), Some(PermissionMode::AcceptEdits));
        assert_eq!(PermissionMode::parse("bypassPermissions"), Some(PermissionMode::Bypass));
        assert_eq!(PermissionMode::Bypass.next(), PermissionMode::Default);
    }
}
