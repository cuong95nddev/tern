//! The rows a chat's timeline shows, from a transcript's entries, for any
//! front end: the app's chat tab and the web page build the same rows.
//!
//! Each turn is its user message, a bar under it ("Worked for 12s"), and its
//! work and replies; consecutive tool calls (and the thoughts between them)
//! are one run, and a finished turn folds behind its bar to what answers the
//! user. What is opened (a run, a folded turn, ...) is the front end's,
//! passed in as a set of [`Open`].

use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;

use serde_json::Value;

use crate::model::{AgentState, Answer, Ask, BackgroundTask, Entry, Subagent, Tool, Transcript};
use crate::{summary, tasks};

/// Something that opens and closes: by the entry it starts at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Open {
    Tool(usize),
    /// A run of work, by its first entry.
    Run(usize),
    Thinking(usize),
    Raw(usize),
    /// A finished turn's work, by its user message.
    Turn(usize),
    /// All of the open request's detail, by its entry.
    Prompt(usize),
    /// An answered request's detail, by its entry.
    Receipt(usize),
    /// A changed file's edits under a turn's diff: by the turn's first
    /// entry and the file's place in it.
    DiffFile(usize, usize),
    /// Every changed file of a turn's diff, past the first ones it lists.
    DiffAll(usize),
    /// A group of subagents' cards, by its first call.
    Agents(usize),
    /// All of a long message the user sent, by its entry.
    Message(usize),
    /// The pull requests a turn opened, listed, by the turn's first entry.
    PullRequests(usize),
}

/// A user message longer than this many lines (or chars) is shown folded,
/// with "Show more" (T3 Code's and Orca's).
pub const FOLD_LINES: usize = 12;
pub const FOLD_CHARS: usize = 1200;

/// A notice that marks where the conversation turned (compacted, forked
/// from another): drawn as a divider across it, as T3 Code's and Orca's.
pub fn is_divider(text: &str) -> bool {
    ["Context compacted", "Conversation compacted", "Forked from ", "Switched from "].iter().any(|p| text.starts_with(p))
}

/// The start of `text` a folded message shows, when it is long enough to fold.
pub fn folded(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= FOLD_LINES && text.chars().count() <= FOLD_CHARS {
        return None;
    }
    let head = lines[..lines.len().min(FOLD_LINES)].join("\n");
    let head: String = head.chars().take(FOLD_CHARS).collect();
    Some(format!("{}\u{2026}", head.trim_end()))
}

/// A message the user typed, as the Markdown that draws it: each line
/// break kept as they wrote it, outside code fences (Orca draws user
/// messages through remark-breaks). A line that goes on in the next gets
/// a hard break (two trailing spaces).
pub fn user_markdown(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len() + lines.len() * 2);
    // The fence open: its character and length (a closing one is as long or longer).
    let mut fence: Option<(char, usize)> = None;
    for (n, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let run = |c: char| trimmed.chars().take_while(|&x| x == c).count();
        let marker = ['`', '~'].into_iter().map(|c| (c, run(c))).find(|&(_, len)| len >= 3);
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some((c, len)), Some((mc, mlen))) if c == mc && mlen >= len && trimmed[mlen..].trim().is_empty() => fence = None,
            _ => {},
        }
        out.push_str(line);
        let inside = fence.is_some() || marker.is_some();
        let goes_on = lines.get(n + 1).is_some_and(|next| !next.trim().is_empty());
        if !inside && goes_on && !line.trim().is_empty() && !line.ends_with("  ") && !line.ends_with('\\') {
            out.push_str("  ");
        }
        if n + 1 < lines.len() {
            out.push('\n');
        }
    }
    out
}

impl Open {
    /// As a page names it: `Run:12`, `DiffFile:3:1`.
    pub fn key(&self) -> String {
        match self {
            Open::Tool(i) => format!("Tool:{i}"),
            Open::Run(i) => format!("Run:{i}"),
            Open::Thinking(i) => format!("Thinking:{i}"),
            Open::Raw(i) => format!("Raw:{i}"),
            Open::Turn(i) => format!("Turn:{i}"),
            Open::Prompt(i) => format!("Prompt:{i}"),
            Open::Receipt(i) => format!("Receipt:{i}"),
            Open::DiffFile(i, n) => format!("DiffFile:{i}:{n}"),
            Open::DiffAll(i) => format!("DiffAll:{i}"),
            Open::Agents(i) => format!("Agents:{i}"),
            Open::Message(i) => format!("Message:{i}"),
            Open::PullRequests(i) => format!("PullRequests:{i}"),
        }
    }

    /// The one [`Open::key`] names.
    pub fn parse(key: &str) -> Option<Open> {
        let mut parts = key.split(':');
        let kind = parts.next()?;
        let mut n = || parts.next()?.parse::<usize>().ok();
        let i = n()?;
        let open = match kind {
            "Tool" => Open::Tool(i),
            "Run" => Open::Run(i),
            "Thinking" => Open::Thinking(i),
            "Raw" => Open::Raw(i),
            "Turn" => Open::Turn(i),
            "Prompt" => Open::Prompt(i),
            "Receipt" => Open::Receipt(i),
            "DiffFile" => Open::DiffFile(i, n()?),
            "DiffAll" => Open::DiffAll(i),
            "Agents" => Open::Agents(i),
            "Message" => Open::Message(i),
            "PullRequests" => Open::PullRequests(i),
            _ => return None,
        };
        parts.next().is_none().then_some(open)
    }
}

/// A file a turn changed: its edits summed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// The tool calls that changed it, in order.
    pub edits: Vec<usize>,
    /// Its diff from the turn's snapshots, for a file no edit call changed
    /// (a command did).
    pub patch: Option<String>,
}

/// The file that `entry`, a tool call that ran, changed.
pub fn edited(entry: &Entry) -> Option<&str> {
    let Entry::Tool(t) = entry else { return None };
    if !t.done() || t.error || !matches!(t.name.as_str(), "Edit" | "MultiEdit" | "Write") {
        return None;
    }
    t.input.get("file_path").and_then(Value::as_str).filter(|p| !p.is_empty())
}

/// How a turn's bar, under its user message, reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bar {
    Working,
    /// It finished; `foldable` when it has work to fold behind the bar.
    Worked {
        ms: u64,
        foldable: bool,
    },
    /// The user stopped it.
    Interrupted {
        ms: u64,
    },
    Failed {
        ms: u64,
    },
}

/// Which reply of a turn holds the reply's controls (copy).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Holder {
    No,
    /// A finished turn's last reply: its controls show under the pointer.
    Older,
    /// The latest finished turn's: they always show.
    Latest,
}

/// A line of the timeline.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    User(usize),
    /// A turn's bar: by its user message.
    Bar {
        user: usize,
        bar: Bar,
    },
    Text {
        ix: usize,
        holder: Holder,
    },
    /// Thinking on a line of its own; `nested` in an opened run.
    Reasoning {
        ix: usize,
        nested: bool,
    },
    /// A run of work (tool calls and the thoughts between them) as one line.
    Run(Vec<usize>),
    /// A tool call of an opened run.
    Line(usize),
    /// A task list call of an opened run: what it changed in the list.
    Tasks(usize),
    /// An answered request, as a line ("You allowed Bash"); the one waiting
    /// shows in the message box's place.
    Receipt(usize),
    /// An MCP server's form, or how it was answered.
    Elicit(usize),
    Notice(usize),
    /// Something the agent sent that has no look of its own, as it came.
    Raw(usize),
    /// Why a turn failed.
    Ended(usize),
    /// What the running turn does now, at the end: its thinking, or that it
    /// waits for the user.
    Activity,
    /// The files a finished turn changed, by the turn's first entry.
    Diff(usize),
    /// The pull requests a finished turn's commands opened
    /// ([`crate::pull_requests`]), by the turn's first entry: Orca's
    /// "Opened tern#12" line. [`Look::row`] gives it no template: the front
    /// end reads their state and draws it.
    PullRequests(usize),
    /// A message waiting for the running turn to end, by its place in the
    /// queue: a dashed bubble at the end, as T3 Code shows it. [`build`]
    /// makes none: the front end that keeps a queue appends them.
    Queued(usize),
    /// Under the waiting messages, when some are left out: Show all.
    QueueMore,
    /// A subagent's card, by the call that started it or its news
    /// ([`Entry::AgentNews`]); `nested` in an opened group.
    Agent {
        ix: usize,
        nested: bool,
    },
    /// Subagents started together, as one line: by their calls.
    Agents(Vec<usize>),
}

impl Row {
    /// A one-line row of work: these sit closer to each other.
    pub fn activity(&self) -> bool {
        matches!(
            self,
            Row::Bar { .. }
                | Row::Reasoning { .. }
                | Row::Run(_)
                | Row::Line(_)
                | Row::Tasks(_)
                | Row::Receipt(_)
                | Row::Activity
                | Row::Agent { .. }
                | Row::Agents(_)
        )
    }

    /// Inside an opened run.
    pub fn member(&self) -> bool {
        matches!(self, Row::Line(_) | Row::Tasks(_) | Row::Reasoning { nested: true, .. } | Row::Agent { nested: true, .. })
    }
}

/// The timeline's rows, from the entries, with what is `open` opened.
pub fn build(t: &Transcript, open: &HashSet<Open>) -> Vec<Row> {
    let entries = &t.entries;
    let mut rows = Vec::new();
    // Each turn starts at a user message.
    let mut starts: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| matches!(e, Entry::User { .. })).map(|(i, _)| i).collect();
    if starts.first() != Some(&0) {
        starts.insert(0, 0);
    }
    let mut latest_holder = None;
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(entries.len());
        let user = matches!(entries.get(start), Some(Entry::User { .. }));
        let body = if user { start + 1 } else { start };
        let ended = entries[body..end].iter().rev().find_map(|e| match e {
            Entry::TurnEnd(t) => Some(t),
            _ => None,
        });
        let running = n + 1 == starts.len() && t.busy && ended.is_none();
        let settled = matches!(ended, Some(t) if !t.interrupted && t.error.is_none());
        let kept = kept(t, body..end);
        let foldable = settled && (body..end).any(|i| !kept.contains(&i) && drawn(t, i));
        let fold = foldable && !open.contains(&Open::Turn(start));
        if user {
            rows.push(Row::User(start));
            let bar = match ended {
                _ if running => Some(Bar::Working),
                Some(t) if t.interrupted => Some(Bar::Interrupted { ms: t.ms }),
                Some(t) if t.error.is_some() => Some(Bar::Failed { ms: t.ms }),
                Some(t) => Some(Bar::Worked { ms: t.ms, foldable }),
                None => None,
            };
            if let Some(bar) = bar {
                rows.push(Row::Bar { user: start, bar });
            }
        }
        let from = rows.len();
        body_rows(t, open, body..end, &|i| !fold || kept.contains(&i), &mut rows);
        let diff = !running && ended.is_some() && !turn_files(t, body..end).is_empty();
        // The turn's last reply holds its controls, once it is over.
        if !running
            && ended.is_some()
            && let Some(at) = rows[from..].iter().rposition(|r| matches!(r, Row::Text { .. }))
        {
            if let Row::Text { holder, .. } = &mut rows[from + at] {
                *holder = Holder::Older;
            }
            latest_holder = Some(from + at);
        }
        if !running && ended.is_some() && !crate::pull_requests::turn_prs(t, body..end).is_empty() {
            rows.push(Row::PullRequests(body));
        }
        if diff {
            rows.push(Row::Diff(body));
        }
    }
    if let Some(at) = latest_holder
        && let Row::Text { holder, .. } = &mut rows[at]
    {
        *holder = Holder::Latest;
    }
    if t.busy {
        let working_bar = rows.iter().any(|r| matches!(r, Row::Bar { bar: Bar::Working, .. }));
        // Its own subagents it waits for show at the end, as T3 Code tells it.
        let held = t.agents.iter().any(|a| !a.background && a.state.live());
        if live_thought(t).is_some() || t.waiting() || held || !working_bar {
            rows.push(Row::Activity);
        }
    }
    rows
}

/// The files the tool calls in `range` changed (done, not failed), in the
/// order first changed.
pub fn turn_files(t: &Transcript, range: Range<usize>) -> Vec<TurnFile> {
    let mut files: Vec<TurnFile> = Vec::new();
    for i in range.clone() {
        let Some(entry @ Entry::Tool(tool)) = t.entries.get(i) else { continue };
        let Some(path) = edited(entry) else { continue };
        let Some(patch) = summary::patch(tool) else { continue };
        let (added, removed) = summary::patch_counts(&patch);
        match files.iter_mut().find(|f| f.path == path) {
            Some(f) => {
                f.added += added;
                f.removed += removed;
                f.edits.push(i);
            },
            None => files.push(TurnFile { path: path.to_owned(), added, removed, edits: vec![i], patch: None }),
        }
    }
    // The files the snapshots saw change that no edit call did.
    let id = t.entries[..range.start.min(t.entries.len())].iter().rev().find_map(|e| match e {
        Entry::User { id, .. } => Some(id.clone()),
        _ => None,
    });
    for d in id.flatten().and_then(|id| t.disk.get(&id)).into_iter().flatten() {
        let same = |f: &TurnFile| d.path == f.path || d.path.ends_with(&format!("/{}", f.path.trim_start_matches("./")));
        if !files.iter().any(same) {
            files.push(TurnFile {
                path: d.path.clone(),
                added: d.added,
                removed: d.removed,
                edits: Vec::new(),
                patch: Some(d.patch.clone()),
            });
        }
    }
    files
}

/// The entries of the turn whose body starts at `body`.
pub fn turn_range(t: &Transcript, body: usize) -> Range<usize> {
    let end = t.entries.iter().enumerate().skip(body).find(|(_, e)| matches!(e, Entry::User { .. })).map_or(t.entries.len(), |(i, _)| i);
    body..end
}

/// The thinking still streaming at the end of the running turn: the
/// activity line shows it rather than a row of its own.
pub fn live_thought(t: &Transcript) -> Option<usize> {
    let last = t.entries.len().checked_sub(1)?;
    (t.busy && matches!(t.entries[last], Entry::Thinking { streaming: true, .. })).then_some(last)
}

/// The entries of a finished turn's body that stay when it folds: the
/// replies after its last work, and what isn't work (notices, forms).
pub fn kept(t: &Transcript, range: Range<usize>) -> HashSet<usize> {
    let entries = &t.entries;
    let last_work = range.clone().rev().find(|&i| matches!(entries[i], Entry::Tool(_) | Entry::Thinking { .. }));
    range
        .filter(|&i| match &entries[i] {
            Entry::Text { .. } => last_work.is_none_or(|w| i > w),
            // A subagent that runs on stays in sight.
            Entry::Tool(c) if summary::is_agent_tool(&c.name) => t.agent(&c.id).is_some_and(|a| a.state.live()),
            Entry::Tool(_) | Entry::Thinking { .. } | Entry::Raw { .. } => false,
            _ => true,
        })
        .collect()
}

/// Entry `i` draws something when it isn't folded away.
pub fn drawn(t: &Transcript, i: usize) -> bool {
    match &t.entries[i] {
        Entry::Tool(_) | Entry::Raw { .. } | Entry::AgentNews { .. } => true,
        Entry::Text { text, .. } | Entry::Thinking { text, .. } => !text.trim().is_empty(),
        _ => false,
    }
}

/// The rows of the entries in `range` that `keep` keeps: consecutive tool
/// calls (and the thoughts between them) as one run.
pub fn body_rows(t: &Transcript, open: &HashSet<Open>, range: Range<usize>, keep: &dyn Fn(usize) -> bool, rows: &mut Vec<Row>) {
    let entries = &t.entries;
    let live_thought = live_thought(t);
    let mut run: Vec<usize> = Vec::new();
    // Subagents started one after another: one group.
    let mut group: Vec<usize> = Vec::new();
    let flush_group = |group: &mut Vec<usize>, rows: &mut Vec<Row>| {
        let group = std::mem::take(group);
        match group[..] {
            [] => {},
            [ix] => rows.push(Row::Agent { ix, nested: false }),
            _ => {
                rows.push(Row::Agents(group.clone()));
                if open.contains(&Open::Agents(group[0])) {
                    rows.extend(group.iter().map(|&ix| Row::Agent { ix, nested: true }));
                }
            },
        }
    };
    let flush = |run: &mut Vec<usize>, rows: &mut Vec<Row>| {
        let run = std::mem::take(run);
        if !run.iter().any(|&i| matches!(entries[i], Entry::Tool(_))) {
            rows.extend(run.iter().map(|&ix| Row::Reasoning { ix, nested: false }));
            return;
        }
        rows.push(Row::Run(run.clone()));
        if open.contains(&Open::Run(run[0])) {
            rows.extend(run.iter().map(|&ix| match &entries[ix] {
                Entry::Tool(t) if tasks::is_task_tool(&t.name) && tasks::list_at(entries, ix).is_some() => Row::Tasks(ix),
                Entry::Tool(_) => Row::Line(ix),
                _ => Row::Reasoning { ix, nested: true },
            }));
        }
    };
    for i in range {
        if !keep(i) {
            continue;
        }
        if matches!(&entries[i], Entry::Tool(c) if summary::is_agent_tool(&c.name)) {
            flush(&mut run, rows);
            group.push(i);
            continue;
        }
        flush_group(&mut group, rows);
        match &entries[i] {
            Entry::Tool(_) => run.push(i),
            Entry::AgentNews { .. } => {
                flush(&mut run, rows);
                rows.push(Row::Agent { ix: i, nested: false });
            },
            Entry::Thinking { text, streaming: false } if !text.trim().is_empty() => run.push(i),
            Entry::Thinking { text, streaming: false } if text.trim().is_empty() => {},
            Entry::Thinking { .. } if Some(i) == live_thought => {},
            // The one waiting shows in the message box's place.
            Entry::Ask(a) if a.answer.is_none() => {},
            // The turn's bar tells how it ended, unless it failed.
            Entry::TurnEnd(t) if t.error.is_none() => {},
            Entry::Text { text, .. } if text.trim().is_empty() => {},
            e => {
                flush(&mut run, rows);
                rows.push(match e {
                    Entry::User { .. } => Row::User(i),
                    Entry::Text { .. } => Row::Text { ix: i, holder: Holder::No },
                    Entry::Thinking { .. } => Row::Reasoning { ix: i, nested: false },
                    Entry::Ask(_) => Row::Receipt(i),
                    Entry::Elicit(_) => Row::Elicit(i),
                    Entry::Notice { .. } => Row::Notice(i),
                    Entry::Raw { .. } => Row::Raw(i),
                    _ => Row::Ended(i),
                });
            },
        }
    }
    flush_group(&mut group, rows);
    flush(&mut run, rows);
}

/// The space under each of `rows`, as the chat spaces them: 16 between
/// blocks, 8 from a reply or a bar to the work under it, 6 between lines of
/// work, none inside an opened run, 32 under the last.
pub fn row_gaps(rows: &[Row]) -> Vec<f32> {
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let Some(next) = rows.get(i + 1) else { return 32. };
            match (row, next) {
                // Cards in an opened group stand apart a little.
                (Row::Agent { nested: true, .. }, Row::Agent { nested: true, .. }) => 4.,
                _ if row.member() && next.member() => 0.,
                (Row::Queued(_), Row::Queued(_) | Row::QueueMore) => 12.,
                (Row::Bar { .. }, n) if n.activity() => 8.,
                (Row::Text { .. }, n) if n.activity() && !matches!(n, Row::Bar { .. }) => 8.,
                (r, n) if r.activity() && n.activity() && !matches!(n, Row::Bar { .. }) => 6.,
                _ => 16.,
            }
        })
        .collect()
}

/// A value a row's template reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Var {
    Bool(bool),
    Num(f64),
    Text(String),
    /// A list, for the template's `each`: each entry's values.
    List(Vec<Vars>),
}

impl From<bool> for Var {
    fn from(b: bool) -> Self {
        Var::Bool(b)
    }
}

impl From<f64> for Var {
    fn from(n: f64) -> Self {
        Var::Num(n)
    }
}

impl From<String> for Var {
    fn from(t: String) -> Self {
        Var::Text(t)
    }
}

impl From<&str> for Var {
    fn from(t: &str) -> Self {
        Var::Text(t.to_owned())
    }
}

/// The values a row's template reads, by name, in the order given.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Vars(pub Vec<(&'static str, Var)>);

/// A cited passage as its card shows it (T3 Code's `AssistantCitationEmbed`):
/// the passage on its lines, the comment under it.
fn citation_vars(c: &crate::citations::Citation) -> Vars {
    let comment = c.comment.clone().unwrap_or_default();
    Vars::default()
        .var("quote", c.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .var("has_comment", !comment.is_empty())
        .var("comment", comment)
}

impl Vars {
    pub fn var(mut self, name: &'static str, v: impl Into<Var>) -> Self {
        self.0.push((name, v.into()));
        self
    }

    pub fn list(mut self, name: &'static str, items: Vec<Vars>) -> Self {
        self.0.push((name, Var::List(items)));
        self
    }

    /// Value `name`, the last one given of that name.
    pub fn get(&self, name: &str) -> Option<&Var> {
        self.0.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| v)
    }
}

/// What a chat's rows are drawn from, beside the rows: the transcript, what
/// is opened, the folder its paths are shown under, and how long the running
/// turn has worked.
pub struct Look<'a> {
    pub t: &'a Transcript,
    pub open: &'a HashSet<Open>,
    pub root: &'a Path,
    pub working_ms: u64,
}

impl Look<'_> {
    /// The template that draws `row`, and the values of it that come from the
    /// transcript: a front end adds its own (what was copied, a found
    /// message) and the slots (Markdown, a diff, a command's output). `None`
    /// for a row no transcript values draw (a queued message), or whose entry
    /// isn't there.
    pub fn row(&self, row: &Row) -> Option<(&'static str, Vars)> {
        let entries = &self.t.entries;
        let open = |o: Open| self.open.contains(&o);
        let cwd = Some(self.root);
        Some(match row {
            Row::User(i) => {
                let Entry::User { text, images, at, .. } = entries.get(*i)? else { return None };
                // The chats it attached show by their titles, not their
                // envelope; the passages it cites as cards.
                let (text, _, citations) = crate::attached::shown(text);
                let text = text.as_str();
                let (time, _) = message_time(*at);
                let folded = folded(text);
                let opened = open(Open::Message(*i));
                let shown = match &folded {
                    Some(head) if !opened => head.as_str(),
                    _ => text,
                };
                (
                    "chat.user",
                    Vars::default()
                        .var("time", time)
                        .var("busy", self.t.busy)
                        .var("text", shown)
                        .var("foldable", folded.is_some())
                        .var("open", opened)
                        .var("has_text", !text.trim().is_empty())
                        .var("has_images", !images.is_empty())
                        .var("has_citations", !citations.is_empty())
                        .list("citations", citations.iter().map(citation_vars).collect()),
                )
            },
            Row::Bar { user, bar } => {
                let (label, foldable) = match bar {
                    Bar::Working => (format!("Working for {}", turn_time(self.working_ms)), false),
                    Bar::Worked { ms, foldable } => (format!("Worked for {}", turn_time(*ms)), *foldable),
                    Bar::Interrupted { ms } => (format!("Interrupted after {}", turn_time(*ms)), false),
                    Bar::Failed { ms } => (format!("Failed after {}", turn_time(*ms)), false),
                };
                ("chat.bar", Vars::default().var("label", label).var("foldable", foldable).var("open", open(Open::Turn(*user))))
            },
            Row::Text { ix, holder } => {
                let Entry::Text { at, .. } = entries.get(*ix)? else { return None };
                let (time, _) = message_time(*at);
                (
                    "chat.text",
                    Vars::default().var("time", time).var("controls", *holder != Holder::No).var("latest", *holder == Holder::Latest),
                )
            },
            Row::Reasoning { ix, nested } => {
                let Entry::Thinking { text, streaming } = entries.get(*ix)? else { return None };
                (
                    "chat.reasoning",
                    Vars::default()
                        .var("label", if *streaming { "Reasoning" } else { "Thought" })
                        .var("streaming", *streaming && self.t.busy)
                        .var("open", open(Open::Thinking(*ix)))
                        .var("nested", *nested)
                        .var("text", text.trim()),
                )
            },
            Row::Run(ixs) => {
                let tools: Vec<&Tool> = ixs
                    .iter()
                    .filter_map(|&i| match entries.get(i) {
                        Some(Entry::Tool(t)) => Some(t),
                        _ => None,
                    })
                    .collect();
                let last_entry = entries.len().saturating_sub(1);
                let live = self.t.busy && (tools.iter().any(|t| !t.done()) || ixs.last() == Some(&last_entry));
                let failed = tools.iter().filter(|t| t.error).count();
                let latest = tools.last().filter(|_| live).map(|t| {
                    let (verb, target) = summary::line(t, cwd);
                    [verb, target].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
                });
                let first = ixs.first().copied().unwrap_or(0);
                (
                    "chat.run",
                    Vars::default()
                        .var("icon", summary::run_icon(&tools))
                        .var("sentence", summary::run_sentence(&tools, live))
                        .var("live", live)
                        .var("failed", if failed > 0 { format!("· {failed} failed") } else { String::new() })
                        .var("ok", !live && failed == 0)
                        .var("latest", latest.unwrap_or_default())
                        .var("open", open(Open::Run(first))),
                )
            },
            Row::Line(i) => {
                let Entry::Tool(t) = entries.get(*i)? else { return None };
                let is_open = open(Open::Tool(*i));
                let edit = summary::category(&t.name) == summary::Category::Edit;
                let (verb, target) = summary::line(t, cwd);
                let patch = summary::patch(t);
                let (adds, dels) = patch.as_deref().map_or((0, 0), summary::patch_counts);
                let added = t.name == "Write" && t.patch.as_deref().is_none_or(|p| p.contains("--- /dev/null"));
                let command = match t.name.as_str() {
                    _ if !is_open => "",
                    "Bash" => t.input.get("command").and_then(Value::as_str).unwrap_or_default(),
                    "Task" | "Agent" => t.input.get("prompt").and_then(Value::as_str).unwrap_or_default(),
                    _ => "",
                };
                let expandable = self.toggle(row).is_some();
                let icon = match (edit, added) {
                    (true, true) => "file-plus-corner",
                    (true, false) => "file-pen",
                    _ => summary::category_icon(summary::category(&t.name)),
                };
                let verb = if edit && added && t.done() && !t.error { "Added".to_owned() } else { verb };
                (
                    "chat.line",
                    Vars::default()
                        .var("icon", icon)
                        .var("verb", verb)
                        .var("target", target)
                        .var("running", !t.done() && self.t.busy)
                        .var("error", t.error)
                        .var("edit", edit)
                        .var("adds", if adds > 0 { format!("+{adds}") } else { String::new() })
                        .var("dels", if dels > 0 { format!("-{dels}") } else { String::new() })
                        .var("expandable", expandable)
                        .var("open", is_open)
                        .var("command", command)
                        .var("shell", t.name == "Bash")
                        .var("patch", edit && patch.is_some()),
                )
            },
            Row::Tasks(i) => {
                let list = tasks::list_at(entries, *i)?;
                let previous = tasks::previous(entries, *i);
                let is_open = open(Open::Tool(*i));
                let changes: Vec<Vars> = previous
                    .as_ref()
                    .map(|p| tasks::diff(p, &list).iter().map(|c| task_vars(&c.task, Some(c.sentence()))).collect())
                    .unwrap_or_default();
                let full = previous.is_none() || is_open;
                (
                    "chat.tasks",
                    Vars::default()
                        .var("progress", format!("{}/{}", list.completed(), list.tasks.len()))
                        .var("diffed", previous.is_some())
                        .var("changed", !changes.is_empty())
                        .var("unchanged", previous.is_some() && changes.is_empty())
                        .var("open", is_open)
                        .var("full", full)
                        .var("explanation", list.explanation.clone().unwrap_or_default())
                        .list("changes", changes)
                        .list("tasks", if full { list.tasks.iter().map(|t| task_vars(t, None)).collect() } else { Vec::new() }),
                )
            },
            Row::Activity => {
                let thought = live_thought(self.t);
                let text = thought.and_then(|i| match entries.get(i) {
                    Some(Entry::Thinking { text, .. }) => Some(text.trim().to_owned()),
                    _ => None,
                });
                // Subagents it started and waits for, as T3 Code tells it.
                let held = self.t.agents.iter().filter(|a| !a.background && a.state.live()).count();
                let (label, waiting) = if self.t.waiting() {
                    ("Awaiting user input".to_owned(), true)
                } else if thought.is_some() {
                    ("Thinking".to_owned(), false)
                } else if held == 1 {
                    ("Waiting on a subagent".to_owned(), false)
                } else if held > 1 {
                    (format!("Waiting on {held} subagents"), false)
                } else {
                    ("Working…".to_owned(), false)
                };
                (
                    "chat.activity",
                    Vars::default()
                        .var("label", label)
                        .var("waiting", waiting)
                        .var("thought", thought.is_some())
                        .var("open", thought.is_some_and(|i| open(Open::Thinking(i))))
                        .var("text", text.unwrap_or_default()),
                )
            },
            Row::Notice(i) => {
                let Entry::Notice { text, error } = entries.get(*i)? else { return None };
                // Plain text: the CLI marks names up (`haiku`).
                (
                    "chat.notice",
                    Vars::default().var("text", text.replace('`', "")).var("error", *error).var("divider", !*error && is_divider(text)),
                )
            },
            Row::Raw(i) => {
                let Entry::Raw { title, body } = entries.get(*i)? else { return None };
                ("chat.raw", Vars::default().var("title", title.as_str()).var("body", body.as_str()).var("open", open(Open::Raw(*i))))
            },
            Row::Ended(i) => {
                let Entry::TurnEnd(t) = entries.get(*i)? else { return None };
                ("chat.notice", Vars::default().var("text", t.error.clone().unwrap_or_default()).var("error", true))
            },
            Row::Receipt(i) => {
                let Entry::Ask(ask) = entries.get(*i)? else { return None };
                ("chat.receipt", receipt_vars(ask, self.root).var("open", open(Open::Receipt(*i))))
            },
            Row::Diff(body) => ("chat.diffs", self.diff_vars(*body)),
            Row::Agent { ix, nested } => {
                let (tool_id, news) = match entries.get(*ix)? {
                    Entry::Tool(c) => (c.id.as_str(), None),
                    Entry::AgentNews { tool_id, state, at } => (tool_id.as_str(), Some((*state, *at))),
                    _ => return None,
                };
                ("chat.agent", self.agent_vars(tool_id, news).var("nested", *nested))
            },
            Row::Agents(ixs) => {
                let agents: Vec<&Subagent> = ixs
                    .iter()
                    .filter_map(|&i| match entries.get(i) {
                        Some(Entry::Tool(c)) => self.t.agent(&c.id),
                        _ => None,
                    })
                    .collect();
                let now = crate::now_ms();
                let states: Vec<AgentState> = agents.iter().map(|a| self.t.agent_state(a)).collect();
                let live = states.iter().any(|s| s.live());
                let failed = states.contains(&AgentState::Failed);
                let start = agents.iter().filter_map(|a| a.started).min();
                let end = agents.iter().filter_map(|a| a.started.zip(a.elapsed(now)).map(|(s, e)| s + e)).max();
                let elapsed = start.zip(end).map(|(s, e)| agent_time(e.saturating_sub(s))).unwrap_or_default();
                let latest = agents
                    .iter()
                    .zip(&states)
                    .rev()
                    .find(|(_, s)| s.live())
                    .and_then(|(a, _)| a.progress.as_deref().map(|p| format!("{}: {}", display_title(&a.title), one_line(p))))
                    .unwrap_or_default();
                (
                    "chat.agents",
                    Vars::default()
                        .var("label", format!("{} subagents", ixs.len()))
                        .var("summary", agents_summary(&states))
                        .var("live", live)
                        .var("failed", failed)
                        .var("elapsed", elapsed)
                        .var("latest", latest)
                        .var("open", open(Open::Agents(ixs[0]))),
                )
            },
            Row::Elicit(_) | Row::Queued(_) | Row::QueueMore | Row::PullRequests(_) => return None,
        })
    }
}

/// The changed files a turn's diff lists before "Show N more".
pub const DIFF_FILES: usize = 20;

impl Look<'_> {
    /// The card of the files the turn whose body starts at `body` changed:
    /// its title and counts, and each file's name, folder and counts.
    fn diff_vars(&self, body: usize) -> Vars {
        let files = turn_files(self.t, turn_range(self.t, body));
        let (added, removed) = files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        let all = self.open.contains(&Open::DiffAll(body));
        let shown = if all { files.len() } else { files.len().min(DIFF_FILES) };
        let counts = |n: usize, sign: char| if n > 0 { format!("{sign}{n}") } else { String::new() };
        let items = files
            .iter()
            .take(shown)
            .enumerate()
            .map(|(n, f)| {
                let shown_path = Path::new(&f.path).strip_prefix(self.root).map_or(f.path.clone(), |p| p.display().to_string());
                let (dir, name) = shown_path.rsplit_once('/').unwrap_or(("", shown_path.as_str()));
                Vars::default()
                    .var("name", name)
                    .var("dir", dir)
                    .var("adds", counts(f.added, '+'))
                    .var("dels", counts(f.removed, '-'))
                    .var("open", self.open.contains(&Open::DiffFile(body, n)))
            })
            .collect();
        let title = if files.len() == 1 { "1 changed file".to_owned() } else { format!("{} changed files", files.len()) };
        let more = files.len() - shown;
        Vars::default()
            .var("title", title)
            .var("adds", counts(added, '+'))
            .var("dels", counts(removed, '-'))
            .var("more", if more > 0 { format!("Show {more} more") } else { String::new() })
            .list("files", items)
    }
}

impl Look<'_> {
    /// What clicking `row` (its `toggle` frame) opens or closes.
    pub fn toggle(&self, row: &Row) -> Option<Open> {
        match row {
            Row::Bar { user, bar: Bar::Worked { foldable: true, .. } } => Some(Open::Turn(*user)),
            Row::Reasoning { ix, .. } => Some(Open::Thinking(*ix)),
            Row::Run(ixs) => ixs.first().map(|&i| Open::Run(i)),
            Row::Line(i) => {
                let Some(Entry::Tool(t)) = self.t.entries.get(*i) else { return None };
                let expandable = summary::category(&t.name) == summary::Category::Edit
                    || t.result.as_deref().is_some_and(|r| !r.trim().is_empty())
                    || (!t.done() && t.streamed > 0)
                    || !t.images.is_empty();
                expandable.then_some(Open::Tool(*i))
            },
            Row::Tasks(i) => Some(Open::Tool(*i)),
            Row::Activity => live_thought(self.t).map(Open::Thinking),
            Row::Raw(i) => Some(Open::Raw(*i)),
            Row::Receipt(i) => Some(Open::Receipt(*i)),
            Row::Agents(ixs) => ixs.first().map(|&i| Open::Agents(i)),
            _ => None,
        }
    }
}

impl Look<'_> {
    /// A subagent's card, by the call that started it: `news` for the line
    /// that tells it ended (how, and when).
    pub fn agent_vars(&self, tool_id: &str, news: Option<(AgentState, Option<u64>)>) -> Vars {
        let a = self.t.agent(tool_id);
        let call = self.t.tool(tool_id);
        let input = |k: &str| call.and_then(|c| c.input.get(k)).and_then(Value::as_str).unwrap_or_default().to_owned();
        let title = a.map_or_else(|| input("description"), |a| a.title.clone());
        let title = if title.trim().is_empty() { "Subagent".to_owned() } else { display_title(&title) };
        let state =
            a.map_or(if call.is_some_and(Tool::done) { AgentState::Completed } else { AgentState::Running }, |a| self.t.agent_state(a));
        // A call cut off when its turn ended never ran on.
        let state = if state.live() && !self.t.busy && a.is_none_or(|a| !a.background) { AgentState::Stopped } else { state };
        let detail = a.and_then(|a| {
            let (first, second) = if state.live() { (&a.progress, &a.result) } else { (&a.result, &a.progress) };
            first.as_deref().or(second.as_deref()).map(one_line).filter(|d| !d.is_empty())
        });
        let now = crate::now_ms();
        let elapsed = a.and_then(|a| a.elapsed(now)).map(agent_time).unwrap_or_default();
        let kind = a.and_then(|a| a.kind.as_deref()).map(kind_label).unwrap_or_default();
        let model = a.and_then(|a| a.model.as_deref()).map(model_label).unwrap_or_default();
        let tokens = a.and_then(|a| a.tokens).map(tokens_label).unwrap_or_default();
        let tools = match a.and_then(|a| a.tool_uses) {
            Some(1) => "1 tool".to_owned(),
            Some(n) if n > 0 => format!("{n} tools"),
            _ => String::new(),
        };
        let (badge, time) = match news {
            Some((s, at)) => (
                match s {
                    AgentState::Completed => "Finished",
                    AgentState::Failed => "Failed",
                    AgentState::Stopped => "Stopped",
                    _ => "Updated",
                },
                message_time(at).0,
            ),
            None => ("", String::new()),
        };
        let facts: Vec<&str> =
            [kind.as_str(), model.as_str(), tokens.as_str(), tools.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
        state_vars(Vars::default(), state)
            .var("title", title)
            .var("status", state.label())
            .var("show_status", detail.is_some() && state != AgentState::Completed)
            .var("detail", detail.unwrap_or_else(|| state.label().to_owned()))
            .var("elapsed", elapsed)
            .var("facts", facts.join(" · "))
            .var("background", a.is_some_and(|a| a.background))
            .var("badge", badge)
            .var("news", news.is_some())
            .var("time", time)
            .var("opens", a.is_some())
    }
}

/// The header and foot of subagent `tool_id`'s conversation, shown in the
/// place of `root`'s: back to the one that started it, its title, how it
/// stands. `stoppable` when the front end can stop it now.
pub fn agent_view_vars(root: &Transcript, tool_id: &str, stoppable: bool) -> Option<Vars> {
    let a = root.agent(tool_id)?;
    let state = root.agent_state(a);
    let elapsed = a.elapsed(crate::now_ms()).map(agent_time).unwrap_or_default();
    let status = match state {
        AgentState::Running if !elapsed.is_empty() => format!("Working {elapsed}"),
        AgentState::Completed if !elapsed.is_empty() => format!("Completed in {elapsed}"),
        s => s.label().to_owned(),
    };
    let model = a.model.as_deref().map(model_label).unwrap_or_default();
    let kind = a.kind.as_deref().map(kind_label).unwrap_or_default();
    let tokens = a.tokens.map(tokens_label).unwrap_or_default();
    let facts: Vec<&str> = [kind.as_str(), model.as_str(), tokens.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    let back = root.agent_parent(tool_id).map_or_else(|| "Main chat".to_owned(), |p| display_title(&p.title));
    Some(
        state_vars(Vars::default(), state)
            .var("viewing", true)
            .var("back", back)
            .var("agent_title", display_title(&a.title))
            .var("agent_status", status)
            .var("agent_facts", facts.join(" · "))
            .var("agent_model", model)
            .var("agent_background", a.background)
            .var("agent_stoppable", stoppable && state.live() && a.task_id.is_some()),
    )
}

/// The line over the message box of the work `t` runs in the background
/// (subagents, commands), as T3 Code words it: "Running · Sleep B",
/// "Running 2 subagents and 1 command", what the newest does now, and each
/// one listed. `stopping` tells the tasks told to stop.
pub fn background_vars(t: &Transcript, stopping: &dyn Fn(&str) -> bool) -> Vars {
    let tasks = &t.background;
    let now = crate::now_ms();
    let agents = tasks.iter().filter(|b| b.is_agent()).count();
    let commands = tasks.len() - agents;
    let label = |b: &BackgroundTask| {
        let own = t.agent_by_task(&b.task_id).map(|a| display_title(&a.title));
        // A command with no description is its own: one of many lines is one here.
        let said = || Some(b.description.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|d| !d.is_empty());
        own.or_else(said).unwrap_or_else(|| if b.is_agent() { "Subagent".to_owned() } else { "Command".to_owned() })
    };
    let title = match tasks.as_slice() {
        [one] => format!("Running · {}", label(one)),
        _ => {
            let mut parts = Vec::new();
            if agents > 0 {
                parts.push(if agents == 1 { "1 subagent".to_owned() } else { format!("{agents} subagents") });
            }
            if commands > 0 {
                parts.push(if commands == 1 { "1 command".to_owned() } else { format!("{commands} commands") });
            }
            format!("Running {}", parts.join(" and "))
        },
    };
    // What the newest subagent does now.
    let doing = tasks.iter().rev().find_map(|b| {
        let a = t.agent_by_task(&b.task_id)?;
        a.progress.as_deref().map(|p| (display_title(&a.title), one_line(p)))
    });
    let detail = match (tasks.as_slice(), doing) {
        ([_], Some((_, p))) => p,
        ([_], None) => String::new(),
        (_, Some((who, p))) => format!("{who}: {p}"),
        (_, None) => tasks.iter().map(label).collect::<Vec<_>>().join(", "),
    };
    let since = |b: &BackgroundTask| {
        b.started.or_else(|| t.agent_by_task(&b.task_id).and_then(|a| a.started)).map(|s| agent_time(now.saturating_sub(s)))
    };
    let elapsed = match tasks.as_slice() {
        [one] => since(one).unwrap_or_default(),
        _ => String::new(),
    };
    let rows = tasks
        .iter()
        .map(|b| {
            let (icon, kind) = match b.kind.as_str() {
                _ if b.is_agent() => ("bot", "Subagent"),
                "monitor" => ("clock", "Monitor"),
                _ => ("square-terminal", "Command"),
            };
            Vars::default()
                .var("icon", icon)
                .var("label", label(b))
                .var("kind", kind)
                .var("elapsed", since(b).unwrap_or_default())
                .var("opens", t.agent_by_task(&b.task_id).is_some())
        })
        .collect();
    Vars::default()
        .var("background", true)
        .var("background_title", title)
        .var("background_detail", detail)
        .var("background_elapsed", elapsed)
        .var("background_commands_only", agents == 0)
        .var("background_stopping", tasks.iter().all(|b| stopping(&b.task_id)))
        .list("background_tasks", rows)
}

/// A subagent's state, as its mark's dot reads it: `live`, `waiting`,
/// `done`, `failed`, `stopped`.
pub fn state_vars(v: Vars, state: AgentState) -> Vars {
    v.var("live", state.live())
        .var("waiting", state == AgentState::Waiting)
        .var("done", state == AgentState::Completed)
        .var("failed", state == AgentState::Failed)
        .var("stopped", state == AgentState::Stopped)
}

/// How a group of subagents stands, as T3 Code sums it: "2 working · 1 done · 1 failed".
pub fn agents_summary(states: &[AgentState]) -> String {
    let count = |f: &dyn Fn(&AgentState) -> bool| states.iter().filter(|s| f(s)).count();
    let parts = [
        (count(&|s| *s == AgentState::Waiting), "waiting"),
        (count(&|s| *s == AgentState::Running), "working"),
        (count(&|s| *s == AgentState::Completed), "done"),
        (count(&|s| *s == AgentState::Failed), "failed"),
        (count(&|s| *s == AgentState::Stopped), "stopped"),
    ];
    parts.iter().filter(|(n, _)| *n > 0).map(|(n, w)| format!("{n} {w}")).collect::<Vec<_>>().join(" · ")
}

/// A subagent's title as T3 Code shows it: without a `Subagent:` prefix, a
/// path's last part in words.
pub fn display_title(title: &str) -> String {
    let t = title.trim();
    let t = t.strip_prefix("Subagent:").map_or(t, str::trim);
    if t.starts_with('/') && !t.contains(' ') && t.matches('/').count() > 1 {
        let last = t.rsplit('/').next().unwrap_or(t);
        return last.split(['_', '-']).filter(|w| !w.is_empty()).map(capitalized).collect::<Vec<_>>().join(" ");
    }
    t.to_owned()
}

fn capitalized(w: &str) -> String {
    let mut c = w.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// A subagent's kind in words: `general-purpose` as "General purpose";
/// the default one says nothing.
pub fn kind_label(kind: &str) -> String {
    if kind.is_empty() || kind == "default" {
        return String::new();
    }
    if kind.contains('-') || kind.contains('_') {
        return capitalized(&kind.replace(['-', '_'], " "));
    }
    kind.to_owned()
}

/// A model's name as the user reads it: `claude-opus-5-5` as "Opus 5.5".
pub fn model_label(model: &str) -> String {
    let m = model.strip_prefix("claude-").unwrap_or(model);
    let m = m.split('[').next().unwrap_or(m);
    let mut parts = m.split('-');
    let Some(name) = parts.next().filter(|n| n.chars().all(char::is_alphabetic)) else { return model.to_owned() };
    let version: Vec<&str> = parts.take_while(|p| p.chars().all(|c| c.is_ascii_digit()) && p.len() <= 2).collect();
    if version.is_empty() { capitalized(name) } else { format!("{} {}", capitalized(name), version.join(".")) }
}

/// "25.7k tokens".
pub fn tokens_label(n: u64) -> String {
    match n {
        0..1000 => format!("{n} tokens"),
        1000..1_000_000 => format!("{:.1}k tokens", n as f64 / 1000.),
        _ => format!("{:.1}M tokens", n as f64 / 1_000_000.),
    }
}

/// How long a subagent ran, as T3 Code tells it: "12s", "3m 05s", "1h 02m".
pub fn agent_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// `text` as one plain line, as a card's detail shows it: no Markdown
/// links, code marks or bullets, its spaces collapsed.
pub fn one_line(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' | '*' | '#' => {},
            // `[words](link)` as its words.
            '[' => {
                let mut words = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == ']' {
                        closed = true;
                        break;
                    }
                    words.push(c);
                }
                out.push_str(&words);
                if closed && chars.peek() == Some(&'(') {
                    for c in chars.by_ref() {
                        if c == ')' {
                            break;
                        }
                    }
                }
            },
            c => out.push(c),
        }
    }
    let lines = out.lines().map(|l| l.trim_start().trim_start_matches(['-', '•']).trim());
    lines.filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A task of a task list, as `chat.tasks.task` draws it: `label` in place
/// of its own for a change ("Started: …").
pub fn task_vars(task: &tasks::Task, label: Option<String>) -> Vars {
    let struck = label.is_none() && matches!(task.status, tasks::TaskStatus::Completed | tasks::TaskStatus::Skipped);
    Vars::default()
        .var("icon", task.icon())
        .var("label", label.unwrap_or_else(|| task.label().to_owned()))
        .var("active", task.status == tasks::TaskStatus::InProgress)
        .var("failed", task.status == tasks::TaskStatus::Failed)
        .var("struck", struck)
}

/// The most lines of a request's detail shown.
const DETAIL_LINES: usize = 40;

/// How a request reads: its card's title and words, the detail it shows
/// (a command, a path), the tool's name as shown, and a plan to review.
pub struct AskLook {
    pub title: String,
    pub about: String,
    pub detail: String,
    pub tool: String,
    pub plan: Option<String>,
}

/// How request `ask` reads, its paths shown under `root`.
pub fn ask_look(ask: &Ask, root: &Path) -> AskLook {
    let input = &ask.input;
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let path = || {
        summary::short_path(
            [s("file_path"), s("notebook_path"), s("path")].into_iter().find(|p| !p.is_empty()).unwrap_or_default().as_str(),
            Some(root),
        )
    };
    let tool = ask.tool_name.clone();
    let look =
        |title: &str, about: String, detail: String| AskLook { title: title.to_owned(), about, detail, tool: tool.clone(), plan: None };
    match ask.tool_name.as_str() {
        "Bash" => look("Run a command?", s("description"), s("command")),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => look("Apply file changes?", String::new(), path()),
        "WebFetch" => look("Fetch a page?", s("prompt"), s("url")),
        "WebSearch" => look("Search the web?", String::new(), s("query")),
        "ExitPlanMode" => AskLook { plan: Some(s("plan")), ..look("Review proposed plan", String::new(), String::new()) },
        "AskUserQuestion" => {
            let first = ask.questions().into_iter().next().map(|(t, h, ..)| if t.is_empty() { h } else { t }).unwrap_or_default();
            look(&first, String::new(), String::new())
        },
        name => {
            let json = serde_json::to_string_pretty(input).unwrap_or_default();
            let detail = json.lines().take(DETAIL_LINES).collect::<Vec<_>>().join("\n");
            let name = match name.strip_prefix("mcp__").and_then(|r| r.split_once("__")) {
                Some((server, tool)) => format!("{server}: {}", tool.replace('_', " ")),
                None => name.to_owned(),
            };
            AskLook { tool: name.clone(), ..look(&format!("Allow {name}?"), String::new(), detail) }
        },
    }
}

/// An answered request's line, as Orca words it: "You allowed Bash", "You
/// denied Bash" with what the user said, "Asked: …" with the answers.
pub fn receipt_vars(ask: &Ask, root: &Path) -> Vars {
    let look = ask_look(ask, root);
    let answer = ask.answer.clone().unwrap_or(Answer::Withdrawn);
    let said = match &answer {
        Answer::DenyWith(words) => words.as_str(),
        _ => "",
    };
    let mut answers = Vec::new();
    let (icon, before, tool, after, detail) = match ask.tool_name.as_str() {
        "AskUserQuestion" => {
            let given = match &answer {
                Answer::Answered(v) => v.clone(),
                _ => Value::Null,
            };
            for (text, header, ..) in ask.questions() {
                let key = if text.is_empty() { header } else { text };
                let said = match given.get(&key) {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
                    _ if matches!(answer, Answer::Answered(_)) => "Skipped".to_owned(),
                    _ => "Dismissed".to_owned(),
                };
                answers.push(Vars::default().var("question", key).var("answer", said));
            }
            ("message-square-more", format!("Asked: {}", look.title), String::new(), String::new(), String::new())
        },
        "ExitPlanMode" => match answer {
            Answer::Allow | Answer::AllowSession | Answer::Answered(_) => {
                ("shield-check", "You approved the plan".to_owned(), String::new(), String::new(), String::new())
            },
            Answer::Deny | Answer::DenyWith(_) => ("shield-x", "You kept planning".to_owned(), String::new(), String::new(), String::new()),
            Answer::Withdrawn => ("shield-minus", "Plan review cancelled".to_owned(), String::new(), String::new(), String::new()),
        },
        _ => {
            let detail = look.detail.clone();
            match answer {
                Answer::Allow | Answer::Answered(_) => ("shield-check", "You allowed".to_owned(), look.tool, String::new(), detail),
                Answer::AllowSession => ("shield-check", "You allowed".to_owned(), look.tool, "for this session".to_owned(), detail),
                Answer::Deny | Answer::DenyWith(_) => ("shield-x", "You denied".to_owned(), look.tool, String::new(), detail),
                Answer::Withdrawn => ("shield-minus", "Request for".to_owned(), look.tool, "cancelled".to_owned(), detail),
            }
        },
    };
    // A plan opens to the plan, as Markdown.
    let plan = look.plan.filter(|p| !p.trim().is_empty());
    Vars::default()
        .var("plan", plan.is_some())
        .var("icon", icon)
        .var("before", before)
        .var("tool", tool)
        .var("after", after)
        .var("said", said)
        .var("detail", detail.clone())
        .var("opens", !detail.is_empty() || !answers.is_empty() || plan.is_some())
        .list("answers", answers)
}

/// A message's time as Orca shows it: today's time, "Yesterday 10:04 AM",
/// the day this year, else the day and year; and the whole date for its
/// tooltip. Empty for a message with no time.
pub fn message_time(at: Option<u64>) -> (String, String) {
    let Some(when) = at.and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64)) else { return Default::default() };
    let when = when.with_timezone(&chrono::Local).naive_local();
    let today = chrono::Local::now().date_naive();
    let full =
        if HOUR24.load(std::sync::atomic::Ordering::Relaxed) { "%A, %B %-d, %Y at %H:%M:%S" } else { "%A, %B %-d, %Y at %-I:%M:%S %p" };
    (time_label(when, today), when.format(full).to_string())
}

/// Times read on a 24-hour clock (the system's setting, as Orca's locale
/// clock): `14:06`, not `2:06 PM`.
static HOUR24: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_hour24(on: bool) {
    HOUR24.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn clock() -> &'static str {
    if HOUR24.load(std::sync::atomic::Ordering::Relaxed) { "%H:%M" } else { "%-I:%M %p" }
}

pub fn time_label(when: chrono::NaiveDateTime, today: chrono::NaiveDate) -> String {
    use chrono::Datelike as _;
    let time = when.format(clock());
    let day = when.date();
    if day == today {
        time.to_string()
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday {time}")
    } else if day.year() == today.year() {
        when.format(&format!("%b %-d, {}", clock())).to_string()
    } else {
        when.format(&format!("%b %-d, %Y, {}", clock())).to_string()
    }
}

/// How long a turn took: "12s", "3m 4s", "1h 2m 3s".
pub fn turn_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}h {m}m {s}s")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::TurnEnd;

    fn user(text: &str) -> Entry {
        Entry::User { text: text.into(), images: Vec::new(), at: None, id: None }
    }

    #[test]
    fn a_user_message_keeps_its_line_breaks_but_in_code() {
        assert_eq!(user_markdown("one\ntwo\n\nthree"), "one  \ntwo\n\nthree");
        assert_eq!(user_markdown("say\n```\na\nb\n```\nend"), "say  \n```\na\nb\n```\nend");
        assert_eq!(user_markdown("~~~~\nx\n~~~\ny\n~~~~"), "~~~~\nx\n~~~\ny\n~~~~");
        assert_eq!(user_markdown("kept  \nback\\\nslash"), "kept  \nback\\\nslash");
        assert_eq!(user_markdown("- a\n- b"), "- a  \n- b");
    }

    fn text(text: &str) -> Entry {
        Entry::Text { text: text.into(), streaming: false, at: None }
    }

    fn ran(name: &str, input: serde_json::Value) -> Entry {
        let mut t = Tool::new(name.into(), input);
        t.result = Some("ok".into());
        Entry::Tool(t)
    }

    fn end(ms: u64) -> Entry {
        Entry::TurnEnd(TurnEnd { ms, interrupted: false, error: None })
    }

    fn transcript(entries: Vec<Entry>, busy: bool) -> Transcript {
        Transcript { entries, busy, ..Transcript::default() }
    }

    #[test]
    fn a_finished_turn_folds_to_its_reply_until_opened() {
        let t = transcript(
            vec![user("hi"), ran("Read", json!({"file_path": "a"})), ran("Read", json!({"file_path": "b"})), text("done"), end(1200)],
            false,
        );
        let folded = build(&t, &HashSet::new());
        assert_eq!(
            folded,
            vec![
                Row::User(0),
                Row::Bar { user: 0, bar: Bar::Worked { ms: 1200, foldable: true } },
                Row::Text { ix: 3, holder: Holder::Latest },
            ]
        );
        let opened = build(&t, &HashSet::from([Open::Turn(0)]));
        assert_eq!(opened[2], Row::Run(vec![1, 2]));
        let run_opened = build(&t, &HashSet::from([Open::Turn(0), Open::Run(1)]));
        assert_eq!(&run_opened[2..5], &[Row::Run(vec![1, 2]), Row::Line(1), Row::Line(2)]);
    }

    fn agent_call(id: &str, title: &str) -> Entry {
        let mut t = Tool::new("Agent".into(), json!({"description": title, "prompt": "go"}));
        t.id = id.into();
        t.result = Some("ok".into());
        Entry::Tool(t)
    }

    fn subagent(id: &str, title: &str, state: AgentState, background: bool) -> Subagent {
        Subagent { tool_id: id.into(), title: title.into(), state, background, ..Default::default() }
    }

    #[test]
    fn subagents_started_together_are_one_line_until_opened() {
        let mut t = transcript(vec![user("go"), agent_call("a", "Audit"), agent_call("b", "Tests"), text("done"), end(10)], false);
        t.agents = vec![subagent("a", "Audit", AgentState::Completed, false), subagent("b", "Tests", AgentState::Failed, false)];
        let opened = HashSet::from([Open::Turn(0)]);
        assert_eq!(build(&t, &opened)[2], Row::Agents(vec![1, 2]));
        let both = build(&t, &HashSet::from([Open::Turn(0), Open::Agents(1)]));
        assert_eq!(&both[2..5], &[Row::Agents(vec![1, 2]), Row::Agent { ix: 1, nested: true }, Row::Agent { ix: 2, nested: true }]);
        let look = Look { t: &t, open: &opened, root: Path::new("/"), working_ms: 0 };
        let (name, vars) = look.row(&Row::Agents(vec![1, 2])).unwrap();
        assert_eq!(name, "chat.agents");
        assert_eq!(vars.get("summary"), Some(&Var::Text("1 done · 1 failed".into())));
        assert_eq!(Open::parse(&Open::Agents(1).key()), Some(Open::Agents(1)));
    }

    #[test]
    fn a_subagent_running_on_stays_when_its_turn_folds() {
        let mut t = transcript(vec![user("go"), agent_call("a", "Watch"), text("started"), end(10)], false);
        t.agents = vec![subagent("a", "Watch", AgentState::Running, true)];
        let rows = build(&t, &HashSet::new());
        assert!(rows.contains(&Row::Agent { ix: 1, nested: false }), "{rows:?}");
        let look = Look { t: &t, open: &HashSet::new(), root: Path::new("/"), working_ms: 0 };
        let (_, vars) = look.row(&Row::Agent { ix: 1, nested: false }).unwrap();
        assert_eq!(vars.get("live"), Some(&Var::Bool(true)));
        assert_eq!(vars.get("background"), Some(&Var::Bool(true)));
        // Done, it folds with the rest.
        t.agents[0].state = AgentState::Completed;
        assert!(!build(&t, &HashSet::new()).iter().any(|r| matches!(r, Row::Agent { .. })));
    }

    #[test]
    fn names_read_as_words() {
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("claude-haiku-5-5[1m]"), "Haiku 5.5");
        assert_eq!(kind_label("general-purpose"), "General purpose");
        assert_eq!(kind_label("Explore"), "Explore");
        assert_eq!(display_title("Subagent: /root/a/fix_tests"), "Fix Tests");
        assert_eq!(one_line("- **Done**: see [the file](http://x) `a.rs`\n- next"), "Done: see the file a.rs next");
        assert_eq!(agent_time(185_000), "3m 05s");
        assert_eq!(tokens_label(25_688), "25.7k tokens");
    }

    #[test]
    fn opens_go_by_their_keys_and_back() {
        for o in [Open::Run(3), Open::DiffFile(4, 2), Open::Turn(0), Open::Receipt(9)] {
            assert_eq!(Open::parse(&o.key()), Some(o));
        }
        assert_eq!(Open::parse("Run"), None);
        assert_eq!(Open::parse("Run:1:2"), None);
        assert_eq!(Open::parse("Nope:1"), None);
    }

    #[test]
    fn a_running_turn_shows_its_work_and_a_working_bar() {
        let t = transcript(vec![user("hi"), ran("Bash", json!({"command": "ls"}))], true);
        assert_eq!(build(&t, &HashSet::new()), vec![Row::User(0), Row::Bar { user: 0, bar: Bar::Working }, Row::Run(vec![1])]);
    }

    #[test]
    fn a_turn_that_opened_a_pull_request_shows_it_before_its_diff() {
        let mut edit = Tool::new("Write".into(), json!({"file_path": "src/a.rs", "content": "x\n"}));
        edit.result = Some("ok".into());
        let mut create = Tool::new("Bash".into(), json!({"command": "git push -u origin HEAD && gh pr create --fill"}));
        create.result = Some("https://github.com/acme/tern/pull/12\n".into());
        let t = transcript(vec![user("open a pr"), Entry::Tool(edit), Entry::Tool(create), text("opened"), end(10)], false);
        let rows = build(&t, &HashSet::new());
        assert_eq!(&rows[rows.len() - 2..], [Row::PullRequests(1), Row::Diff(1)]);
        // Not while the turn runs.
        let t = transcript(t.entries[..3].to_vec(), true);
        assert!(!build(&t, &HashSet::new()).contains(&Row::PullRequests(1)));
        assert_eq!(Open::parse(&Open::PullRequests(3).key()), Some(Open::PullRequests(3)));
    }

    #[test]
    fn a_command_of_many_lines_is_one_over_the_message_box() {
        let description = "python3 - <<'EOF'\ndef edit(p):\n    pass".to_owned();
        let task = crate::BackgroundTask { task_id: "k".into(), kind: "local_bash".into(), description, started: None };
        let t = Transcript { background: vec![task], ..Default::default() };
        let vars = background_vars(&t, &|_| false);
        let title = vars.0.iter().find(|(k, _)| *k == "background_title").map(|(_, v)| format!("{v:?}")).unwrap();
        assert!(title.contains("Running · python3 - <<'EOF' def edit(p): pass"), "{title}");
    }

    #[test]
    fn a_turn_that_edited_files_ends_with_its_diff() {
        let mut edit = Tool::new("Write".into(), json!({"file_path": "src/a.rs", "content": "x\ny\n"}));
        edit.result = Some("ok".into());
        let t = transcript(vec![user("write"), Entry::Tool(edit), text("wrote it"), end(10)], false);
        assert_eq!(build(&t, &HashSet::new()).last(), Some(&Row::Diff(1)));
        let files = turn_files(&t, turn_range(&t, 1));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!(files[0].edits, vec![1]);
    }
}
