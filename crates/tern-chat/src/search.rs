//! Finding words in what a conversation's two sides said, for the agents
//! panel's Search: T3 Code's thread search. Case and accents don't count
//! ("tim kiem" finds "Tìm kiếm"), every word must be in one message, and the
//! newest message wins, one with the words side by side first.

use std::path::Path;

use serde_json::Value;

use crate::model::{Entry, Transcript};

/// A shorter word finds too much to search messages for.
const LONG: usize = 3;
/// A word shorter than this must start one ("fts" is not in "drafts").
const MID_WORD: usize = 4;
/// What is shown before the match: little, so the match itself shows.
const LEAD: usize = 24;
/// What is shown after it; the panel cuts it to its width.
const TAIL: usize = 200;

/// A message of a conversation, ready to search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The user's, else the agent's.
    pub user: bool,
    text: String,
    folded: String,
}

impl Message {
    pub fn new(user: bool, text: &str) -> Self {
        Self { user, text: text.to_owned(), folded: fold(text) }
    }
}

/// A message the query is in: the match, and the text around it on one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub user: bool,
    pub before: String,
    pub hit: String,
    pub after: String,
}

/// What both sides said in `entries`, oldest first.
pub fn messages(entries: &[Entry]) -> Vec<Message> {
    entries
        .iter()
        .filter_map(|e| match e {
            Entry::User { text, .. } => Some(Message::new(true, text)),
            Entry::Text { text, .. } => Some(Message::new(false, text)),
            _ => None,
        })
        .collect()
}

/// [`messages`] of `agent`'s conversation saved at `path`; none for an agent
/// Tern can't read.
pub fn read_messages(agent: &str, path: &Path) -> std::io::Result<Vec<Message>> {
    match agent {
        tern_agent::CLAUDE => {
            let text = String::from_utf8_lossy(&std::fs::read(path)?).into_owned();
            let mut t = Transcript::default();
            let mut fold = crate::claude::ClaudeFold::default();
            // What tools gave back is most of the file, and isn't searched.
            for line in text.lines().filter(|l| !l.contains(r#""type":"tool_result""#)) {
                let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                if matches!(v.get("type").and_then(Value::as_str), Some("user" | "assistant")) {
                    fold.apply(&mut t, &v);
                }
            }
            Ok(messages(&t.entries))
        },
        tern_agent::CODEX => Ok(messages(&crate::codex::rollout::entries(&String::from_utf8_lossy(&std::fs::read(path)?)))),
        _ => Ok(Vec::new()),
    }
}

/// Whether `query` has a word long enough to search messages for.
pub fn searchable(query: &str) -> bool {
    fold(query).split_whitespace().any(long)
}

/// Where `query` is in `messages`, the best match.
pub fn find(messages: &[Message], query: &str) -> Option<Found> {
    let query = fold(query);
    let words: Vec<&str> = query.split_whitespace().collect();
    let key = *words.iter().filter(|w| long(w)).max_by_key(|w| w.len())?;
    let phrase = words.join(" ");
    let mut apart = None;
    for m in messages.iter().rev() {
        if let Some(at) = place(&m.folded, &phrase) {
            return Some(found(m, at, phrase.len()));
        }
        if apart.is_none()
            && words.iter().all(|w| place(&m.folded, w).is_some())
            && let Some(at) = place(&m.folded, key)
        {
            apart = Some((m, at));
        }
    }
    apart.map(|(m, at)| found(m, at, key.len()))
}

/// `text` in lower case without accents.
pub fn fold(text: &str) -> String {
    text.chars().filter_map(fold_char).collect()
}

/// `c` in lower case without its accent; None for an accent on its own.
fn fold_char(c: char) -> Option<char> {
    if c.is_ascii() {
        return Some(c.to_ascii_lowercase());
    }
    if ('\u{300}'..='\u{36f}').contains(&c) {
        return None;
    }
    let c = c.to_lowercase().next().unwrap_or(c);
    const PLAIN: &[(char, &str)] = &[
        ('a', "àáâãäåāăąǎạảấầẩẫậắằẳẵặ"),
        ('c', "çćĉċč"),
        ('d', "ďđ"),
        ('e', "èéêëēĕėęěẹẻẽếềểễệ"),
        ('g', "ĝğġģ"),
        ('h', "ĥħ"),
        ('i', "ìíîïĩīĭįıǐỉị"),
        ('j', "ĵ"),
        ('k', "ķ"),
        ('l', "ĺļľł"),
        ('n', "ñńņňǹ"),
        ('o', "òóôõöøōŏőơǒọỏốồổỗộớờởỡợ"),
        ('r', "ŕŗř"),
        ('s', "śŝşšș"),
        ('t', "ţťŧț"),
        ('u', "ùúûüũūŭůűųưǔụủứừửữự"),
        ('w', "ŵẁẃẅ"),
        ('y', "ýÿŷỳỵỷỹ"),
        ('z', "źżž"),
    ];
    Some(PLAIN.iter().find(|(_, from)| from.contains(c)).map_or(c, |(to, _)| *to))
}

/// Chinese, Japanese and Korean: no spaces, and two characters make a word.
fn cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

fn long(word: &str) -> bool {
    word.chars().count() >= if word.chars().any(cjk) { 2 } else { LONG }
}

/// Where `what` is in `folded`: at a word's start if it can be, inside one
/// only when it is long enough to mean something there.
fn place(folded: &str, what: &str) -> Option<usize> {
    let starts = |at: usize| {
        let first = what.chars().next();
        first.is_some_and(|c| !c.is_alphanumeric() || cjk(c)) || !folded[..at].chars().next_back().is_some_and(char::is_alphanumeric)
    };
    let inside = || folded.find(what).filter(|_| what.chars().count() >= MID_WORD);
    folded.match_indices(what).map(|(at, _)| at).find(|at| starts(*at)).or_else(inside)
}

/// The match `len` bytes long at `at` of `m`'s folded text, in its own words.
fn found(m: &Message, at: usize, len: usize) -> Found {
    let (mut folded, mut from, mut to) = (0, m.text.len(), m.text.len());
    for (i, c) in m.text.char_indices() {
        let Some(f) = fold_char(c) else { continue };
        if folded == at {
            from = i;
        }
        if folded == at + len {
            to = i;
            break;
        }
        folded += f.len_utf8();
    }
    // Only its own paragraph.
    let before = m.text[..from].rsplit("\n\n").next().unwrap_or_default();
    let after = m.text[to..].split("\n\n").next().unwrap_or_default();
    let before = one_line(before);
    let lead = before.chars().count();
    let before = if lead > LEAD { format!("…{}", before.chars().skip(lead - LEAD).collect::<String>()) } else { before };
    let after: String = one_line(after).chars().take(TAIL).collect();
    Found { user: m.user, before: before.trim_start().to_owned(), hit: one_line(&m.text[from..to]), after }
}

/// `text` on one line, without its Markdown emphasis and code ticks; a space
/// at either end stays.
fn one_line(text: &str) -> String {
    let mut out = String::new();
    for c in text.replace("**", "").chars().filter(|c| *c != '`') {
        if !c.is_whitespace() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(texts: &[&str]) -> Vec<Message> {
        texts.iter().enumerate().map(|(i, t)| Message::new(i % 2 == 0, t)).collect()
    }

    #[test]
    fn accents_and_case_do_not_count() {
        let m = said(&["Làm phần **Tìm kiếm** cho Đúng nhé"]);
        let f = find(&m, "tim kiem").unwrap();
        assert_eq!((f.user, f.before.as_str(), f.hit.as_str(), f.after.as_str()), (true, "Làm phần ", "Tìm kiếm", " cho Đúng nhé"));
        assert_eq!(find(&m, "đúng").unwrap().hit, "Đúng");
        assert_eq!(find(&m, "dung").unwrap().hit, "Đúng");
        // Accents written apart from their letters.
        assert_eq!(find(&said(&["a ti\u{300}m b"]), "tìm").unwrap().hit, "ti\u{300}m");
    }

    #[test]
    fn the_newest_message_wins_a_phrase_first() {
        let m = said(&["fix the sidebar", "The sidebar: a fix", "sidebar again"]);
        let f = find(&m, "sidebar").unwrap();
        assert_eq!((f.user, f.after.as_str()), (true, " again"));
        // Side by side beats newer words apart.
        assert!(!find(&m, "the sidebar").unwrap().user);
        // Every word must be in the one message.
        assert!(!find(&m, "sidebar fix").unwrap().user);
        assert!(find(&m, "sidebar missing").is_none());
    }

    #[test]
    fn short_words_find_little() {
        let m = said(&["my drafts"]);
        assert!(!searchable("my"));
        assert!(find(&m, "my").is_none());
        assert!(find(&m, "fts").is_none());
        assert!(find(&m, "rafts").is_some());
        assert!(searchable("検索"));
        assert!(find(&said(&["全文検索する"]), "検索").is_some());
    }

    #[test]
    fn the_text_around_is_one_short_line_of_its_paragraph() {
        let m = said(&["Other.\n\nA rather long beginning of a line, then\nthe needle and\nmore\n\nNot this"]);
        let f = find(&m, "needle").unwrap();
        assert_eq!(f.before, "…ing of a line, then the ");
        assert_eq!(f.after, " and more");
    }

    #[test]
    fn reads_what_both_sides_said() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.jsonl");
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"Where is it"}}"#,
            r#"{"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"Right here"},{"type":"tool_use","id":"t","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"secret output"}]}}"#,
            r#"{"type":"ai-title","aiTitle":"A title"}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let m = read_messages("claude", &path).unwrap();
        assert_eq!(m, [Message::new(true, "Where is it"), Message::new(false, "Right here")]);
        assert!(read_messages("gemini", &path).unwrap().is_empty());
        std::fs::write(&path, include_str!("codex/fixtures/rollout.jsonl")).unwrap();
        assert!(find(&read_messages("codex", &path).unwrap(), "done").is_some());
    }
}
