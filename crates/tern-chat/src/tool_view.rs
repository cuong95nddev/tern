//! What a tool call's result is, read for the look T3 Code gives each kind
//! (`V2ItemInspector`): a file read as its numbered lines
//! (`FileReadResult`, from `itemDetail.fileReadExcerpt`), a search as its
//! files with their matched lines (`FileSearchResults`), a web search as
//! its links, and a failed command's exit code (`ShellCommandBlock`).

use std::ops::Range;

use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::model::Tool;

/// The most lines a read shows (T3's `MAX_FILE_READ_LINES`).
const MAX_READ_LINES: usize = 2_000;
/// The most matches marked in a line, and the longest line marked (T3's).
const MAX_MARKS: usize = 20;
const MAX_MARKED_LINE: usize = 1_000;

/// A result's own look; None: shown as text.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolView {
    Read(ReadExcerpt),
    Search(Search),
    Web(Vec<WebLink>),
}

/// The lines a file read gave: numbered from `start` when it is part of
/// the file, else the whole file (no numbers, as T3 shows it).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadExcerpt {
    pub path: String,
    pub start: Option<u32>,
    pub lines: Vec<String>,
    /// What follows the lines ("… more lines in file").
    pub note: Option<String>,
}

impl ReadExcerpt {
    /// `L12` or `L12-40`, for a part of the file.
    pub fn range_label(&self) -> Option<String> {
        let start = self.start?;
        let end = start + self.lines.len().saturating_sub(1) as u32;
        Some(if end == start { format!("L{start}") } else { format!("L{start}-{end}") })
    }
}

/// A search's results by file, in the order they came.
#[derive(Debug, Clone, PartialEq)]
pub struct Search {
    /// The pattern searched for (a regex), to mark the matches.
    pub pattern: Option<String>,
    pub groups: Vec<SearchGroup>,
    /// What the tool said besides ("Found 3 files", a count).
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchGroup {
    pub path: String,
    /// The matched lines: their number, when told, and text.
    pub lines: Vec<(Option<u32>, String)>,
    /// A count of matches the tool gave instead of lines.
    pub count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WebLink {
    pub title: String,
    pub url: String,
}

/// The look of `tool`'s result, when it has one of its own: it ran, and
/// didn't fail.
pub fn view(tool: &Tool) -> Option<ToolView> {
    let result = tool.result.as_deref().filter(|_| !tool.error)?;
    match tool.name.as_str() {
        "Read" => read(&tool.input, result).map(ToolView::Read),
        "Grep" => grep(&tool.input, result).map(ToolView::Search),
        "Glob" => glob(result).map(ToolView::Search),
        "WebSearch" => web(result).map(ToolView::Web),
        _ => None,
    }
}

/// A failed command's exit code, and its output without the line telling
/// it (Claude's Bash result begins `Exit code N`).
pub fn exit_code(tool: &Tool) -> Option<(i32, &str)> {
    let result = tool.result.as_deref().filter(|_| tool.error)?;
    let rest = result.strip_prefix("Exit code ")?;
    let (code, rest) = rest.split_once('\n').unwrap_or((rest, ""));
    Some((code.trim().parse().ok()?, rest))
}

fn positive(v: Option<&Value>) -> Option<u32> {
    v.and_then(Value::as_u64).filter(|n| *n > 0).and_then(|n| u32::try_from(n).ok())
}

/// Claude's Read: each line `N\t…` (`cat -n`), numbered on from the first.
fn read(input: &Value, result: &str) -> Option<ReadExcerpt> {
    let path = input.get("file_path").and_then(Value::as_str).filter(|p| !p.is_empty())?;
    let bounded = positive(input.get("offset")).is_some_and(|o| o > 1) || positive(input.get("limit")).is_some();
    let mut lines = Vec::new();
    let mut note = None;
    let mut first = None;
    let all: Vec<&str> = result.strip_suffix('\n').unwrap_or(result).split('\n').collect();
    if all.len() > MAX_READ_LINES {
        return None;
    }
    for (i, line) in all.iter().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let numbered = line.trim_start().split_once('\t').and_then(|(n, text)| Some((n.trim().parse::<u32>().ok()?, text)));
        match numbered {
            Some((n, text)) if first.is_none_or(|f: u32| n == f + lines.len() as u32) => {
                first.get_or_insert(n);
                lines.push(text.to_owned());
            },
            // What the tool adds after the lines (a reminder, "… more lines").
            _ if first.is_some() && lines.len() == i => {
                let rest = all[i..].join("\n");
                note = Some(rest.trim().to_owned()).filter(|r| !r.is_empty() && !r.starts_with("<system-reminder>"));
                break;
            },
            _ => return None,
        }
    }
    let first = first?;
    let start = (first > 1 || bounded || note.is_some()).then_some(first);
    Some(ReadExcerpt { path: path.to_owned(), start, lines, note })
}

/// Claude's Grep, in any of its output modes: files (`Found N files` and a
/// path a line), lines (`path:N:text`; `N:text` searching one file) or counts
/// (`path:N`).
fn grep(input: &Value, result: &str) -> Option<Search> {
    let pattern = input.get("pattern").and_then(Value::as_str).map(str::to_owned);
    let mode = input.get("output_mode").and_then(Value::as_str).unwrap_or("files_with_matches");
    let one = input.get("path").and_then(Value::as_str).filter(|p| std::path::Path::new(p).extension().is_some());
    let mut groups: Vec<SearchGroup> = Vec::new();
    let mut notes = Vec::new();
    let mut group = |path: &str| -> usize {
        if groups.last().is_none_or(|g| g.path != path) {
            groups.push(SearchGroup { path: path.to_owned(), lines: Vec::new(), count: None });
        }
        groups.len() - 1
    };
    let mut gs = Vec::new();
    for line in result.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() || line == "--" {
            continue;
        }
        if is_note(line) {
            notes.push(line.trim().to_owned());
            continue;
        }
        match mode {
            "content" => {
                let (path, rest) = match one {
                    Some(p) if line.split_once(':').is_some_and(|(n, _)| n.parse::<u32>().is_ok()) => (p, line),
                    _ => split_path(line)?,
                };
                let (n, text) = match rest.split_once(':') {
                    Some((n, text)) if n.parse::<u32>().is_ok() => (n.parse().ok(), text),
                    _ => (None, rest),
                };
                let at = group(path);
                gs.push((at, n, text.to_owned()));
            },
            "count" => {
                let (path, n) = split_path(line)?;
                let at = group(path);
                gs.push((at, n.trim().parse().ok(), String::from("\0count")));
            },
            _ => {
                group(line.trim());
            },
        }
    }
    for (at, n, text) in gs {
        if text == "\0count" {
            groups[at].count = n;
        } else {
            groups[at].lines.push((n, text));
        }
    }
    (!groups.is_empty() || !notes.is_empty()).then(|| Search { pattern, groups, note: (!notes.is_empty()).then(|| notes.join("\n")) })
}

/// Claude's Glob: a path a line.
fn glob(result: &str) -> Option<Search> {
    let mut groups = Vec::new();
    let mut notes = Vec::new();
    for line in result.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if is_note(line) || line.starts_with('(') {
            notes.push(line.to_owned());
        } else {
            groups.push(SearchGroup { path: line.to_owned(), lines: Vec::new(), count: None });
        }
    }
    (!groups.is_empty() || !notes.is_empty()).then(|| Search { pattern: None, groups, note: (!notes.is_empty()).then(|| notes.join("\n")) })
}

/// A line the search tool says of its results, not one of them.
fn is_note(line: &str) -> bool {
    let l = line.trim();
    l.starts_with("Found ") || l.starts_with("No files found") || l.starts_with("No matches found") || l.starts_with("[Showing")
}

/// `path:rest` of a search line; a Windows drive's colon is the path's.
fn split_path(line: &str) -> Option<(&str, &str)> {
    let skip = if line.as_bytes().get(1) == Some(&b':') && line.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) { 2 } else { 0 };
    let at = skip + line[skip..].find(':')?;
    Some((&line[..at], &line[at + 1..]))
}

/// Claude's WebSearch: `Links: [{"title", "url"}, …]` after its query line.
fn web(result: &str) -> Option<Vec<WebLink>> {
    let at = result.find("Links: [")? + "Links: ".len();
    let mut values = serde_json::Deserializer::from_str(&result[at..]).into_iter::<Value>();
    let links: Vec<WebLink> = values
        .next()?
        .ok()?
        .as_array()?
        .iter()
        .filter_map(|l| {
            let url = l.get("url").and_then(Value::as_str).filter(|u| u.starts_with("https://") || u.starts_with("http://"))?;
            let title = l.get("title").and_then(Value::as_str).filter(|t| !t.trim().is_empty()).unwrap_or(url);
            Some(WebLink { title: title.to_owned(), url: url.to_owned() })
        })
        .collect();
    (!links.is_empty()).then_some(links)
}

/// What marks `pattern`'s matches in `lines`: case-sensitive, unless some
/// line only matches without case (the search ignored it, as T3 reasons).
/// None when it isn't a pattern Rust reads.
pub fn matcher(pattern: &str, lines: &[&str]) -> Option<Regex> {
    if pattern.trim().is_empty() {
        return None;
    }
    let exact = Regex::new(pattern).ok()?;
    let loose = RegexBuilder::new(pattern).case_insensitive(true).build().ok()?;
    let ignored = lines.iter().any(|l| !exact.is_match(l) && loose.is_match(l));
    Some(if ignored { loose } else { exact })
}

/// Where `matcher` matches `line` (at most [`MAX_MARKS`], none in a very long line).
pub fn marks(matcher: &Regex, line: &str) -> Vec<Range<usize>> {
    if line.len() > MAX_MARKED_LINE {
        return Vec::new();
    }
    matcher.find_iter(line).filter(|m| !m.is_empty()).take(MAX_MARKS).map(|m| m.range()).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ran(name: &str, input: Value, result: &str, error: bool) -> Tool {
        let mut t = Tool::new(name.into(), input);
        t.result = Some(result.into());
        t.error = error;
        t
    }

    #[test]
    fn a_read_part_is_numbered_from_its_first_line() {
        let t = ran("Read", json!({"file_path": "/r/a.rs", "offset": 190, "limit": 2}), "190\tfn a() {\n191\t}\n", false);
        let Some(ToolView::Read(r)) = view(&t) else { panic!() };
        assert_eq!((r.start, r.lines.as_slice()), (Some(190), ["fn a() {".to_owned(), "}".to_owned()].as_slice()));
        assert_eq!(r.range_label().as_deref(), Some("L190-191"));
    }

    #[test]
    fn a_read_ending_in_an_empty_line_is_read() {
        let t = ran("Read", json!({"file_path": "/r/notes.md", "offset": 1, "limit": 3}), "1\tnotes\n2\t", false);
        let Some(ToolView::Read(r)) = view(&t) else { panic!("{:?}", view(&t)) };
        assert_eq!(r.lines, ["notes".to_owned(), String::new()]);
    }

    #[test]
    fn a_whole_file_read_has_no_numbers() {
        let t = ran("Read", json!({"file_path": "/r/a.txt"}), "     1\thello\n     2\t\n     3\tbye", false);
        let Some(ToolView::Read(r)) = view(&t) else { panic!() };
        assert_eq!((r.start, r.lines.len()), (None, 3));
        assert_eq!(r.lines[0], "hello");
    }

    #[test]
    fn a_read_that_isnt_lines_shows_as_text() {
        assert_eq!(view(&ran("Read", json!({"file_path": "/a.png"}), "[image]", false)), None);
        assert_eq!(view(&ran("Read", json!({"file_path": "/a"}), "File does not exist.", true)), None);
    }

    #[test]
    fn grep_lines_go_by_file() {
        let t = ran(
            "Grep",
            json!({"pattern": "fn \\w+", "output_mode": "content", "-n": true}),
            "src/a.rs:3:fn one()\nsrc/a.rs:9:fn two()\nsrc/b.rs:1:fn three()",
            false,
        );
        let Some(ToolView::Search(s)) = view(&t) else { panic!() };
        assert_eq!(s.groups.len(), 2);
        assert_eq!(s.groups[0].lines, vec![(Some(3), "fn one()".to_owned()), (Some(9), "fn two()".to_owned())]);
        let m = matcher(s.pattern.as_deref().unwrap(), &["fn one()"]).unwrap();
        assert_eq!(marks(&m, "fn one()"), vec![0..6]);
    }

    #[test]
    fn grep_files_and_counts() {
        let files = view(&ran("Grep", json!({"pattern": "x"}), "Found 2 files\nsrc/a.rs\nsrc/b.rs", false));
        let Some(ToolView::Search(s)) = files else { panic!() };
        assert_eq!((s.groups.len(), s.note.as_deref()), (2, Some("Found 2 files")));
        let counts = view(&ran("Grep", json!({"pattern": "x", "output_mode": "count"}), "src/a.rs:4\nsrc/b.rs:1", false));
        let Some(ToolView::Search(s)) = counts else { panic!() };
        assert_eq!(s.groups[0].count, Some(4));
    }

    #[test]
    fn grep_in_one_file_has_no_path_on_its_lines() {
        let t = ran("Grep", json!({"pattern": "x", "path": "src/a.rs", "output_mode": "content"}), "12:let x = 1;", false);
        let Some(ToolView::Search(s)) = view(&t) else { panic!() };
        assert_eq!((s.groups[0].path.as_str(), &s.groups[0].lines[0]), ("src/a.rs", &(Some(12), "let x = 1;".to_owned())));
    }

    #[test]
    fn a_search_ignoring_case_marks_without_it() {
        let m = matcher("todo", &["TODO: x"]).unwrap();
        assert_eq!(marks(&m, "TODO: x"), vec![0..4]);
    }

    #[test]
    fn web_search_links() {
        let r = "Web search results for query: \"q\"\n\nLinks: [{\"title\":\"A\",\"url\":\"https://a.dev\"},{\"title\":\"\",\"url\":\"https://b.dev\"},{\"title\":\"x\",\"url\":\"javascript:alert(1)\"}]\n\nMore text";
        let Some(ToolView::Web(links)) = view(&ran("WebSearch", json!({"query": "q"}), r, false)) else { panic!() };
        assert_eq!(
            links,
            vec![
                WebLink { title: "A".into(), url: "https://a.dev".into() },
                WebLink { title: "https://b.dev".into(), url: "https://b.dev".into() }
            ]
        );
    }

    #[test]
    fn a_failed_command_tells_its_exit_code() {
        let t = ran("Bash", json!({"command": "false"}), "Exit code 2\nboom", true);
        assert_eq!(exit_code(&t), Some((2, "boom")));
        assert_eq!(exit_code(&ran("Bash", json!({}), "ok", false)), None);
    }
}
