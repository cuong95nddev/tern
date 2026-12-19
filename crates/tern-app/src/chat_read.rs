//! `tern --chat read ID`: an agent reads another of the user's chats, as
//! T3 Code's agents read a thread with `t3_thread_read`. The user attaches a
//! chat to a message (a side chat's "Add to chat", an `@` mention of a
//! chat), the message tells the agent of this command, and the agent reads
//! the chat from the agents' own saved sessions: Claude's under the default
//! account's `projects` (every account shares it, see `accounts::prepare`),
//! Codex's rollouts. The parts before a switch of agent (`chat_view`'s
//! chain) come first.
//!
//! As T3 Code's: the messages by default (`--activity`: the tool calls and
//! notices too), the newest page first, `--before P` for older ones,
//! `--after -1` from the start then `--after NEXT`; a long item is cut and
//! read on with `--item P --offset O`.

use std::path::PathBuf;

use tern_agent::AgentId;
use tern_chat::{Entry, Transcript};

/// Items a page shows by default, and at most (T3 Code's 100).
const PAGE: usize = 20;
const MAX_PAGE: usize = 100;
/// Characters an item shows on a page, and of one item read alone
/// (T3 Code's `maxCharsPerItem` bound).
const ITEM_CHARS: usize = 4000;
const MAX_ITEM_CHARS: usize = 20_000;

#[derive(Debug, Default, PartialEq)]
pub struct ReadArgs {
    pub id: String,
    pub activity: bool,
    pub before: Option<usize>,
    /// `-1` reads from the start.
    pub after: Option<i64>,
    pub limit: Option<usize>,
    pub item: Option<usize>,
    pub offset: usize,
}

/// One line of the conversation as it is read.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub who: &'static str,
    pub text: String,
}

/// The saved session `id` and its agent.
pub(crate) fn find(id: &str) -> Option<(AgentId, PathBuf)> {
    let safe = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !safe {
        return None;
    }
    if let Some(dir) = crate::accounts::default_dir()
        && let Ok(projects) = std::fs::read_dir(dir.join("projects"))
    {
        let name = format!("{id}.jsonl");
        if let Some(path) = projects.flatten().map(|p| p.path().join(&name)).find(|p| p.is_file()) {
            return Some((AgentId::new(tern_agent::CLAUDE), path));
        }
    }
    let codex = tern_chat::sessions::transcript_path(tern_agent::CODEX, &tern_chat::codex::rollout::codex_home(), "/".as_ref(), id)?;
    Some((AgentId::new(tern_agent::CODEX), codex))
}

/// Session `id` read as its chat shows it: its earlier agents' parts, then its own.
fn transcript(id: &str) -> Result<(AgentId, Vec<Entry>), String> {
    let mut entries = Vec::new();
    for (agent, session) in crate::chat_view::read_chain(id) {
        if let Some((_, path)) = find(&session) {
            entries.extend(load(&agent, &session, &path)?);
        }
        entries.push(Entry::Notice { text: format!("(The chat went on with another agent after {})", agent.as_str()), error: false });
    }
    let (agent, path) = find(id).ok_or_else(|| format!("no saved chat {id}: Tern reads Claude and Codex chats"))?;
    entries.extend(load(&agent, id, &path)?);
    Ok((agent, entries))
}

fn load(agent: &AgentId, session: &str, path: &std::path::Path) -> Result<Vec<Entry>, String> {
    let mut driver = tern_chat::chat_driver(agent.as_str()).ok_or_else(|| format!("Tern can't read {} chats", agent.as_str()))?;
    let record = crate::chat_view::record_path(session).map(|p| tern_chat::read_record(&p)).unwrap_or_default();
    let mut t = Transcript::default();
    driver.load(&mut t, path, None, record).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(t.entries)
}

/// The items `entries` hold: the messages, or with `activity` every call
/// and notice too.
pub fn items(entries: &[Entry], activity: bool) -> Vec<Item> {
    entries
        .iter()
        .filter_map(|e| match e {
            Entry::User { text, .. } if !text.trim().is_empty() => {
                // The chats it attached read as their titles.
                let (words, chats, citations) = tern_chat::attached::shown(text);
                let mut text = String::new();
                // The passages it cites, as quotes before its words.
                for c in &citations {
                    for line in c.text.lines() {
                        text.push_str(&format!("> {line}\n"));
                    }
                    if let Some(comment) = &c.comment {
                        text.push_str(&format!("Comment: {comment}\n"));
                    }
                    text.push('\n');
                }
                text.push_str(&words);
                if !chats.is_empty() {
                    text.push_str(&format!("\n(attached chats: {})", chats.join(", ")));
                }
                Some(Item { who: "user", text })
            },
            Entry::Text { text, .. } if !text.trim().is_empty() => Some(Item { who: "assistant", text: text.clone() }),
            Entry::Tool(t) if activity => {
                let mut text = tern_chat::summary::label(t, None);
                if t.error {
                    text.push_str(" (failed)");
                }
                Some(Item { who: "tool", text })
            },
            Entry::Notice { text, .. } if activity => Some(Item { who: "notice", text: text.clone() }),
            _ => None,
        })
        .collect()
}

/// `text` from char `from`, at most `max` chars: the part and where the rest starts.
fn cut(text: &str, from: usize, max: usize) -> (String, Option<usize>) {
    let part: String = text.chars().skip(from).take(max).collect();
    let next = from + part.chars().count();
    (part, (next < text.chars().count()).then_some(next))
}

/// The page `args` asks for, as text.
pub fn page(items: &[Item], args: &ReadArgs) -> String {
    let n = items.len();
    if let Some(p) = args.item {
        let Some(item) = items.get(p) else { return format!("No item {p}: the chat has {n}.") };
        let (part, next) = cut(&item.text, args.offset, MAX_ITEM_CHARS);
        let more = match next {
            Some(o) => format!("\n[cut: read on with --item {p} --offset {o}]"),
            None => String::new(),
        };
        return format!("[{p}] {}:\n{part}{more}", item.who);
    }
    let limit = args.limit.unwrap_or(PAGE).clamp(1, MAX_PAGE);
    let range = match (args.after, args.before) {
        (Some(after), _) => {
            let start = usize::try_from(after + 1).unwrap_or(0).min(n);
            start..(start + limit).min(n)
        },
        (None, Some(before)) => {
            let end = before.min(n);
            end.saturating_sub(limit)..end
        },
        (None, None) => n.saturating_sub(limit)..n,
    };
    let mut out = Vec::new();
    let mut cut_any = false;
    for p in range.clone() {
        let (part, next) = cut(&items[p].text, 0, ITEM_CHARS);
        let mut line = format!("[{p}] {}: {part}", items[p].who);
        if let Some(o) = next {
            line.push_str(&format!(" [cut: --item {p} --offset {o}]"));
            cut_any = true;
        }
        out.push(line);
    }
    let mut foot = vec![format!("Items {}-{} of {n}.", range.start, range.end.saturating_sub(1))];
    if range.start > 0 {
        foot.push(format!("Older: --before {}.", range.start));
    }
    if range.end < n {
        foot.push(format!("Newer: --after {}.", range.end - 1));
    }
    if cut_any {
        foot.push("Cut items read on with --item P --offset O.".to_owned());
    }
    if n == 0 {
        return "The chat has no messages yet.".to_owned();
    }
    format!("{}\n\n{}", out.join("\n\n"), foot.join(" "))
}

/// Run `tern --chat read`.
pub fn read(args: &ReadArgs) -> Result<String, String> {
    let (agent, entries) = transcript(&args.id)?;
    let items = items(&entries, args.activity);
    Ok(format!("Chat {} ({}), read-only reference.\n\n{}", args.id, agent.as_str(), page(&items, args)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(who: &'static str, text: &str) -> Item {
        Item { who, text: text.into() }
    }

    #[test]
    fn the_newest_page_comes_first_and_says_how_to_page() {
        let items: Vec<Item> = (0..25).map(|i| it("user", &format!("m{i}"))).collect();
        let newest = page(&items, &ReadArgs { limit: Some(10), ..Default::default() });
        assert!(newest.starts_with("[15] user: m15"), "{newest}");
        assert!(newest.ends_with("Items 15-24 of 25. Older: --before 15."), "{newest}");
        let start = page(&items, &ReadArgs { after: Some(-1), limit: Some(10), ..Default::default() });
        assert!(start.starts_with("[0] user: m0") && start.ends_with("Items 0-9 of 25. Newer: --after 9."), "{start}");
        let older = page(&items, &ReadArgs { before: Some(15), limit: Some(10), ..Default::default() });
        assert!(older.contains("Items 5-14 of 25. Older: --before 5. Newer: --after 14."), "{older}");
    }

    #[test]
    fn a_long_item_is_cut_and_read_on() {
        let items = vec![it("assistant", &"x".repeat(ITEM_CHARS + 5))];
        let p = page(&items, &ReadArgs::default());
        assert!(p.contains(&format!("[cut: --item 0 --offset {ITEM_CHARS}]")), "{p}");
        let rest = page(&items, &ReadArgs { item: Some(0), offset: ITEM_CHARS, ..Default::default() });
        assert_eq!(rest, "[0] assistant:\nxxxxx");
    }

    #[test]
    fn messages_or_all_activity() {
        let entries = vec![
            Entry::User { text: "hi".into(), images: Vec::new(), at: None, id: None },
            Entry::Notice { text: "Compacted".into(), error: false },
            Entry::Text { text: "hello".into(), streaming: false, at: None },
        ];
        assert_eq!(items(&entries, false), vec![it("user", "hi"), it("assistant", "hello")]);
        assert_eq!(items(&entries, true).len(), 3);
    }
}
