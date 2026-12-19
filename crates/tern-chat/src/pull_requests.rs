//! The pull requests a turn's own commands opened (Orca's
//! `native-chat-opened-pull-requests.ts`): a command that runs `gh pr create`
//! or `glab mr create`, and a change request's URL on a line of its own in
//! what it printed. Quoted text, comments and heredoc bodies are text a
//! command carries, not commands it runs, so `echo "gh pr create"` opens
//! nothing.

use std::ops::Range;

use regex::Regex;
use serde_json::Value;

use crate::model::{Entry, Transcript};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Host {
    GitHub,
    GitLab,
}

/// A pull request (a merge request on GitLab) a command opened.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OpenedPr {
    pub host: Host,
    /// As printed.
    pub url: String,
    /// The server, with its port when it has one: `github.com`.
    pub server: String,
    /// `owner/repo` on GitHub, the project's path on GitLab.
    pub repo: String,
    pub number: u64,
}

impl OpenedPr {
    /// One pull request however its URL was printed (`/pull/12`,
    /// `/pull/12/files`).
    pub fn key(&self) -> String {
        format!("{:?}:{}/{}#{}", self.host, self.server, self.repo, self.number).to_lowercase()
    }

    /// `tern#3`, or `tern!3` on GitLab: the repository's own name.
    pub fn name(&self) -> String {
        let repo = self.repo.rsplit('/').next().unwrap_or(&self.repo);
        match self.host {
            Host::GitHub => format!("{repo}#{}", self.number),
            Host::GitLab => format!("{repo}!{}", self.number),
        }
    }
}

/// A change request's URL: `https://HOST/OWNER/REPO/pull/N[/…]` or
/// `https://HOST/GROUP/…/PROJECT/-/merge_requests/N[/…]`.
pub fn parse_url(url: &str) -> Option<OpenedPr> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let rest = rest.split(['?', '#']).next()?;
    let (server, path) = rest.split_once('/')?;
    if server.is_empty() || server.contains('@') {
        return None;
    }
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let number = |s: &str| s.parse::<u64>().ok().filter(|n| *n > 0 && s.bytes().all(|b| b.is_ascii_digit()));
    let pr = |host, repo: String, n| OpenedPr { host, url: url.to_owned(), server: server.to_owned(), repo, number: n };
    if let Some(dash) = segs.iter().position(|s| *s == "-") {
        // A GitLab project is group/project at the least.
        if dash >= 2 && segs.get(dash + 1).is_some_and(|s| s.eq_ignore_ascii_case("merge_requests")) {
            return Some(pr(Host::GitLab, segs[..dash].join("/"), number(segs.get(dash + 2)?)?));
        }
        return None;
    }
    if segs.len() >= 4 && segs[2].eq_ignore_ascii_case("pull") {
        return Some(pr(Host::GitHub, format!("{}/{}", segs[0], segs[1]), number(segs[3])?));
    }
    None
}

/// A command of a script, between separators outside quotes.
#[derive(Debug, Default, Clone, PartialEq)]
struct Segment {
    /// As written, without heredoc bodies.
    raw: String,
    /// Its commands without the text they carry: quoted text is `''`,
    /// comments and escapes gone.
    code: String,
    /// The heredoc bodies it declared.
    bodies: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Code,
    /// Inside double quotes.
    Quoted,
    /// Inside `$(` within double quotes, with its open parentheses.
    Sub(usize),
}

/// A script split into its commands.
fn segments(script: &str) -> Vec<Segment> {
    let s: Vec<char> = script.chars().collect();
    let mut segs = vec![Segment::default()];
    let mut stack = vec![Ctx::Code];
    // Heredocs declared on this line: delimiter, tabs stripped, segment.
    let mut pending: Vec<(String, bool, usize)> = Vec::new();
    let mut i = 0;
    let top = |stack: &[Ctx]| stack.len() == 1;
    while i < s.len() {
        let c = s[i];
        let ctx = *stack.last().unwrap_or(&Ctx::Code);
        let cur = segs.len() - 1;
        let next = s.get(i + 1).copied();
        if c == '\n' && !pending.is_empty() {
            // The bodies start on the next line.
            if top(&stack) {
                segs.push(Segment::default());
            } else {
                segs[cur].raw.push(c);
            }
            i += 1;
            for (delim, tabs, at) in std::mem::take(&mut pending) {
                let mut body = String::new();
                loop {
                    if i >= s.len() {
                        break;
                    }
                    let end = s[i..].iter().position(|&ch| ch == '\n').map_or(s.len(), |p| i + p);
                    let line: String = s[i..end].iter().collect();
                    let line = line.trim_end_matches('\r');
                    i = (end + 1).min(s.len());
                    if (if tabs { line.trim_start_matches('\t') } else { line }) == delim {
                        break;
                    }
                    body.push_str(line);
                    body.push('\n');
                }
                segs[at].bodies.push(body);
            }
            continue;
        }
        match ctx {
            Ctx::Quoted => {
                segs[cur].raw.push(c);
                match c {
                    '\\' => {
                        if let Some(n) = next {
                            segs[cur].raw.push(n);
                        }
                        i += 2;
                        continue;
                    },
                    '"' => {
                        stack.pop();
                        if top(&stack) {
                            segs[cur].code.push_str("''");
                        }
                    },
                    '$' if next == Some('(') && s.get(i + 2) != Some(&'(') => {
                        segs[cur].raw.push('(');
                        stack.push(Ctx::Sub(0));
                        i += 2;
                        continue;
                    },
                    _ => {},
                }
                i += 1;
            },
            Ctx::Code | Ctx::Sub(_) => {
                let at_top = top(&stack);
                let word_start = i == 0 || matches!(s[i - 1], ' ' | '\t' | '\n' | ';' | '&' | '|' | '(');
                // A separator ends the command, at the top only.
                let sep = match (c, next) {
                    ('&', Some('&')) | ('|', Some('|')) => Some(2),
                    (';' | '\n', _) => Some(1),
                    ('|', _) if i == 0 || s[i - 1] != '>' => Some(1),
                    ('&', n) if n != Some('>') && (i == 0 || !matches!(s[i - 1], '>' | '<')) => Some(1),
                    _ => None,
                };
                if let Some(n) = sep
                    && at_top
                {
                    segs.push(Segment::default());
                    i += n;
                    continue;
                }
                let push = |segs: &mut Vec<Segment>, raw: &[char], code: &str| {
                    segs[cur].raw.extend(raw);
                    if at_top {
                        segs[cur].code.push_str(code);
                    }
                };
                match c {
                    '\'' => {
                        let end = s[i + 1..].iter().position(|&ch| ch == '\'').map_or(s.len(), |p| i + 1 + p + 1);
                        push(&mut segs, &s[i..end], "''");
                        i = end;
                    },
                    '"' => {
                        segs[cur].raw.push(c);
                        stack.push(Ctx::Quoted);
                        i += 1;
                    },
                    '\\' => {
                        match next {
                            // A line continuation joins the lines.
                            Some('\n') => segs[cur].raw.extend(['\\', '\n']),
                            Some(n) => push(&mut segs, &[c, n], "''"),
                            None => push(&mut segs, &[c], ""),
                        }
                        i += 2;
                    },
                    '#' if word_start => {
                        let end = s[i..].iter().position(|&ch| ch == '\n').map_or(s.len(), |p| i + p);
                        segs[cur].raw.extend(&s[i..end]);
                        i = end;
                    },
                    // Arithmetic, whose `<<` is a shift.
                    '(' if next == Some('(') => {
                        let mut depth = 0usize;
                        let mut end = s.len();
                        for (j, &ch) in s.iter().enumerate().skip(i) {
                            match ch {
                                '(' => depth += 1,
                                ')' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        end = j + 1;
                                        break;
                                    }
                                },
                                _ => {},
                            }
                        }
                        let text: String = s[i..end].iter().collect();
                        push(&mut segs, &s[i..end], &text);
                        i = end;
                    },
                    '<' if next == Some('<') && s.get(i + 2) != Some(&'<') && (i == 0 || s[i - 1] != '<') => {
                        let mut j = i + 2;
                        let tabs = s.get(j) == Some(&'-');
                        if tabs {
                            j += 1;
                        }
                        while matches!(s.get(j), Some(' ' | '\t')) {
                            j += 1;
                        }
                        let mut delim = String::new();
                        while let Some(&ch) = s.get(j) {
                            match ch {
                                '\'' | '"' => {
                                    let end = s[j + 1..].iter().position(|&q| q == ch).map_or(s.len(), |p| j + 1 + p);
                                    delim.extend(&s[j + 1..end]);
                                    j = (end + 1).min(s.len());
                                },
                                '\\' => {
                                    if let Some(&n) = s.get(j + 1) {
                                        delim.push(n);
                                    }
                                    j += 2;
                                },
                                ch if ch.is_whitespace() || ";&|<>()`".contains(ch) => break,
                                ch => {
                                    delim.push(ch);
                                    j += 1;
                                },
                            }
                        }
                        let j = j.min(s.len());
                        let text: String = s[i..j].iter().collect();
                        push(&mut segs, &s[i..j], &text);
                        if !delim.is_empty() {
                            pending.push((delim, tabs, cur));
                        }
                        i = j;
                    },
                    '(' => {
                        if let Some(Ctx::Sub(d)) = stack.last_mut() {
                            *d += 1;
                        }
                        push(&mut segs, &[c], "(");
                        i += 1;
                    },
                    ')' => {
                        segs[cur].raw.push(c);
                        match stack.last_mut() {
                            Some(Ctx::Sub(0)) => {
                                stack.pop();
                            },
                            Some(Ctx::Sub(d)) => *d -= 1,
                            _ => segs[cur].code.push(c),
                        }
                        i += 1;
                    },
                    c => {
                        push(&mut segs, &[c], &c.to_string());
                        i += 1;
                    },
                }
            },
        }
    }
    segs
}

/// The words of a command, past what starts it: assignments, `env`,
/// `time`, `nohup`, `timeout N`, a subshell's `(`, `do` / `then` / `else`.
fn command_words(code: &str) -> Vec<&str> {
    let mut words: Vec<&str> = code.split_whitespace().collect();
    while let Some(first) = words.first().copied() {
        if let Some(rest) = first.strip_prefix(['(', '{', '`', '!']) {
            if rest.is_empty() {
                words.remove(0);
            } else {
                words[0] = rest;
            }
            continue;
        }
        let assign = first.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_'));
        match first {
            "env" | "time" | "nohup" | "do" | "then" | "else" | "command" | "exec" => {
                words.remove(0);
            },
            "timeout" => {
                words.drain(..words.len().min(2));
            },
            _ if assign => {
                words.remove(0);
            },
            _ => break,
        }
    }
    words
}

/// Which host's create command a command runs.
fn creates(code: &str) -> Option<Host> {
    let words = command_words(code);
    let word = |n: usize| words.get(n).map(|w| w.trim_end_matches([')', '}', '`']));
    let tool = word(0)?;
    let tool = tool.rsplit('/').next().unwrap_or(tool);
    match (tool, word(1)?, word(2)?) {
        ("gh", "pr", "create") => Some(Host::GitHub),
        ("glab", "mr", "create") => Some(Host::GitLab),
        _ => None,
    }
}

/// Commands that print other change requests' URLs, so output beside them
/// proves nothing.
fn lists_change_requests(code: &str) -> bool {
    static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b(?:gh\s+(?:pr\s+(?:list|status)|search\s+prs|api)|glab\s+(?:mr\s+list|api))\b").unwrap()
    });
    RE.is_match(code)
}

/// The pull requests a shell command opened: URLs on lines of their own in
/// what it printed, of a host whose create command it ran. One its other
/// commands name (as `gh pr view 12` does) was there before; more URLs
/// than create commands means something else printed some, so none count.
pub fn opened_by(script: &str, output: &str) -> Vec<OpenedPr> {
    // Most commands are none: the cheap look first.
    if !script.contains("create") || !script.contains("gh") && !script.contains("glab") {
        return Vec::new();
    }
    let segs = segments(script);
    let hosts: Vec<Host> = segs.iter().filter_map(|s| creates(&s.code)).collect();
    if hosts.is_empty() {
        return Vec::new();
    }
    let others: Vec<&Segment> = segs.iter().filter(|s| creates(&s.code).is_none()).collect();
    if others.iter().any(|s| lists_change_requests(&s.code)) {
        return Vec::new();
    }
    // What the other commands carry: a number they name was there before.
    let other_text: String = others
        .iter()
        .flat_map(|s| std::iter::once(s.raw.as_str()).chain(s.bodies.iter().map(String::as_str)))
        .collect::<Vec<_>>()
        .join("\n");
    // Older Codex transcripts keep a command's output as JSON
    // (`{"output": "...", "metadata": ...}`).
    let unwrapped = output
        .starts_with('{')
        .then(|| serde_json::from_str::<Value>(output).ok())
        .flatten()
        .and_then(|v| v.get("output").and_then(Value::as_str).map(str::to_owned));
    let output = unwrapped.as_deref().unwrap_or(output);
    let mut opened: Vec<OpenedPr> = Vec::new();
    for line in output.lines() {
        let url = line.trim();
        if url.contains(char::is_whitespace) {
            continue;
        }
        let Some(pr) = parse_url(url) else { continue };
        if !hosts.contains(&pr.host) || names_number(&other_text, pr.number) {
            continue;
        }
        if !opened.iter().any(|o| o.key() == pr.key()) {
            opened.push(pr);
        }
    }
    if opened.len() > hosts.len() { Vec::new() } else { opened }
}

/// `n` as a word of `text`: `#12`, `/12`, `=12`, `"12"`.
fn names_number(text: &str, n: u64) -> bool {
    let n = n.to_string();
    let before = |c: char| c.is_whitespace() || "#/=(\"'".contains(c);
    let after = |c: char| c.is_whitespace() || ");&|/\"'".contains(c);
    text.match_indices(&n)
        .any(|(at, _)| text[..at].chars().next_back().is_none_or(before) && text[at + n.len()..].chars().next().is_none_or(after))
}

/// Commands after which a pull request's title, counts or state may have
/// changed: cards read it again.
pub fn changes_pr(script: &str) -> bool {
    static RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b(?:git(?:\s+-[cC]\s+\S+|\s+--?[\w-]+(?:=\S+)?)*\s+push|gh\s+pr\s+(?:merge|edit|close|reopen|ready)|glab\s+mr\s+(?:merge|update|close|reopen))\b").unwrap()
    });
    segments(script).iter().any(|s| RE.is_match(&s.code))
}

/// A shell call's command, when `tool` is one that ran.
fn script_of(e: &Entry) -> Option<(&str, &str)> {
    let Entry::Tool(t) = e else { return None };
    if t.name != "Bash" {
        return None;
    }
    Some((t.input.get("command")?.as_str()?, t.result.as_deref()?))
}

/// The pull requests the commands in `range` opened, in the order they were.
pub fn turn_prs(t: &Transcript, range: Range<usize>) -> Vec<OpenedPr> {
    let mut prs: Vec<OpenedPr> = Vec::new();
    for e in t.entries.get(range).into_iter().flatten() {
        // A failed call still opened its pull request when it printed one,
        // as `gh pr create && gh pr checks --watch` with a failing check.
        let Some((script, output)) = script_of(e) else { continue };
        for pr in opened_by(script, output) {
            if !prs.iter().any(|p| p.key() == pr.key()) {
                prs.push(pr);
            }
        }
    }
    prs
}

/// How many finished commands may have changed a pull request: when it
/// grows, cards read theirs again.
pub fn changes(t: &Transcript) -> usize {
    t.entries
        .iter()
        .filter_map(script_of)
        .filter(|(s, _)| {
            (s.contains("push") || s.contains("pr ") || s.contains("mr "))
                && (changes_pr(s) || segments(s).iter().any(|g| creates(&g.code).is_some()))
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://github.com/acme/tern/pull/12";

    fn numbers(script: &str, output: &str) -> Vec<u64> {
        opened_by(script, output).iter().map(|p| p.number).collect()
    }

    #[test]
    fn urls_parse() {
        let p = parse_url("https://github.com/acme/tern/pull/12/files").unwrap();
        assert_eq!((p.host, p.repo.as_str(), p.number, p.name()), (Host::GitHub, "acme/tern", 12, "tern#12".to_owned()));
        let g = parse_url("https://gitlab.example.com:8443/grp/sub/proj/-/merge_requests/7").unwrap();
        assert_eq!(
            (g.host, g.server.as_str(), g.repo.as_str(), g.name()),
            (Host::GitLab, "gitlab.example.com:8443", "grp/sub/proj", "proj!7".to_owned())
        );
        assert_eq!(p.key(), parse_url("https://GitHub.com/Acme/tern/pull/12").unwrap().key());
        for bad in [
            "https://github.com/acme/tern/issues/3",
            "https://github.com/acme/tern/pull/x",
            "https://gitlab.com/proj/-/merge_requests/2",
            "ftp://github.com/a/b/pull/1",
        ] {
            assert_eq!(parse_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_create_opens_the_url_it_prints() {
        assert_eq!(numbers("gh pr create --fill", &format!("Creating pull request\n{URL}\n")), [12]);
        assert_eq!(numbers("cd x && GH_X=1 timeout 60 gh pr create --fill", URL), [12]);
        assert_eq!(numbers("git push -u origin HEAD 2>&1 && gh pr create -t T -b B", URL), [12]);
        assert_eq!(numbers("glab mr create --fill", "https://gitlab.com/g/p/-/merge_requests/4\n"), [4]);
        // The URL must stand alone on its line.
        assert!(numbers("gh pr create", &format!("see {URL}")).is_empty());
    }

    #[test]
    fn text_that_names_a_create_runs_none() {
        assert!(numbers("echo \"gh pr create\"", URL).is_empty());
        assert!(numbers("echo 'gh pr create'", URL).is_empty());
        assert!(numbers("# gh pr create\necho hi", URL).is_empty());
        assert!(numbers("printf x \\; gh pr create", URL).is_empty());
        assert!(numbers("gh pr view 12", URL).is_empty());
        // The other host's URL isn't the create's.
        assert!(numbers("glab mr create", URL).is_empty());
    }

    #[test]
    fn a_heredoc_body_is_text() {
        let script = "gh pr create --title T --body \"$(cat <<'EOF'\nSummary \"quoted\"\ngh pr create in words\nEOF\n)\"";
        assert_eq!(numbers(script, URL), [12]);
        let script = "cat <<EOF > notes.md\ngh pr create\nEOF\necho done";
        assert!(numbers(script, URL).is_empty());
    }

    #[test]
    fn lists_and_named_numbers_open_none() {
        assert!(numbers("gh pr create && gh pr list", URL).is_empty());
        assert!(numbers("gh pr create; gh pr view 12", URL).is_empty());
        let two = format!("{URL}\nhttps://github.com/acme/tern/pull/13\n");
        assert!(numbers("gh pr create", &two).is_empty());
        assert_eq!(numbers("gh pr create -B a && gh pr create -B b", &two), [12, 13]);
        // The same pull request printed twice is one.
        assert_eq!(numbers("gh pr create", &format!("{URL}\n{URL}/files\n")), [12]);
    }

    #[test]
    fn codex_json_output_is_read() {
        let out = serde_json::json!({ "output": format!("{URL}\n"), "metadata": {} }).to_string();
        assert_eq!(numbers("gh pr create", &out), [12]);
    }

    #[test]
    fn pushes_and_merges_change_a_pr() {
        assert!(changes_pr("git push"));
        assert!(changes_pr("git -C sub push origin x"));
        assert!(changes_pr("gh pr merge 12 --squash"));
        assert!(!changes_pr("echo 'git push'"));
        assert!(!changes_pr("git status"));
    }
}
