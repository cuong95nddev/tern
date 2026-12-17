//! A Claude chat tab: Claude Code run headless (see [`tern_chat`]), its
//! conversation drawn as a timeline instead of a terminal.
//!
//! The timeline follows T3 Code: the user's messages in bubbles, Claude's
//! replies as prose, tool calls as one-line rows (a run of them folded into
//! a summary line), a finished turn's work folded behind "Worked for 12s"
//! above its final reply, and permission requests as cards with buttons.
//!
//! Claude runs in Tern's daemon ([`tern_mux::client::RemoteChat`]), so it
//! goes on while Tern is closed; a tab that comes back attaches to it again
//! and replays what it said over the history Claude saved before it started.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::button::Button;
use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::diff::{Diff, DiffFile, DiffHunkSeparator, DiffState};
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveRight, MoveUp, Paste, Position, Textarea, TextareaState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::scroll::{ScrollableMask, Scrollbar, ScrollbarMode};
use gpui_kit::component::text::{RangeHighlight, TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _};
use gpui_kit::*;
use serde_json::{Value, json};
use tern_agent::{AgentId, Capability};
use tern_chat::claude::task_tail::TaskTail;
use tern_chat::{Answer, Ask, ChatDriver, Elicit, ElicitAnswer, Entry, FieldKind, PermissionMode, Transcript, UserImage, summary, tasks};
use tern_mux::client::{ChatEvent as MuxChatEvent, ChatSink, Connector, OpenChat, RemoteChat};
use tern_mux::proto::{ChatExit, ChatSpec};

use crate::accounts;
use crate::agents::{ContextGuard, ContextUse, Handoff};
use crate::chat_output;
use crate::chat_settings;
use crate::details_card;
use crate::image_viewer::Shown;
use crate::model_picker::{self, ModelPicker, PickerEvent};
use crate::template::{self, Framed, on_event};
use crate::terminal_view::ActivityStatus;
use crate::usage_view::{ContextAsk, ContextCard, ContextShown, UsageEvent, UsageView};

/// The lines an opened tool call shows of its command and of its output.
const DETAIL_LINES: usize = 40;

/// How often the output files of Claude's running commands are read.
const TAIL_EVERY: Duration = Duration::from_millis(250);

/// A question card's pick of the words typed for a question, in [`ChatView::picks`].
const TYPED: &str = "\u{0}typed";

/// The slash commands listed at once over the message box.
const SLASH_ROWS: usize = 6;

/// The files read for `@` mentions, at most.
const MENTION_FILES: usize = 50_000;

/// The files an `@` mention offers, at most.
const MENTION_HITS: usize = 50;

/// The largest image Claude takes in a message.
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// The branches a draft's new worktree offers to start from.
const MAX_BRANCHES: usize = 200;

/// An image going with the next message.
struct Attachment {
    name: String,
    image: Arc<Image>,
}

actions!(chat, [FindInChat]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([crate::platform::bind("cmd-f", FindInChat, Some("ChatView"))]);
}

/// Find in chat (⌘F): the bar's box, and what it found.
struct Find {
    input: Entity<InputState>,
    _sub: Subscription,
    hits: Vec<Hit>,
    /// The current one among `hits`.
    at: usize,
    /// What `hits` were found for (Enter reports a change too).
    query: String,
}

/// How much of a reply the agent is given to name a conversation after, in characters.
const TITLE_ABOUT: usize = 2000;

/// A place find found: in a reply (a range of its rendered text) or a
/// message the user sent.
#[derive(Clone, Debug, PartialEq)]
struct Hit {
    entry: usize,
    /// In a reply's rendered text; None for a message (marked whole).
    range: Option<std::ops::Range<usize>>,
}

/// What the empty message box says.
const PLACEHOLDER: &str = "Ask anything. @ files, / commands";

/// The waiting messages the timeline shows before Show all, as T3 Code:
/// a longer queue shows one less, and the Show all line.
const QUEUE_SHOWN: usize = 3;

/// A message sent while the agent works: it waits for the turn to end, as
/// Orca's queue does, unless the user steers it in now.
struct Queued {
    text: String,
    attachments: Vec<Attachment>,
    /// Being edited in place: the box that holds the new text. It waits
    /// (isn't sent) until saved.
    editor: Option<(Entity<TextareaState>, Subscription)>,
}

/// What the tab tells the workspace.
#[derive(Debug, Clone)]
pub enum ChatEvent {
    /// The title changed (the first message gives it).
    Title,
    /// Its chat in the daemon changed (started, attached, ended): the
    /// session should be saved, to attach to it after a restart.
    Chat,
    /// Its status changed (working, waiting for the user, done).
    Status,
    /// How full its context window is changed.
    Context,
    /// Its handoff changed, or the conversation it is in: the session
    /// should be saved.
    Conversation,
    /// What its context card asks.
    AskContext(ContextAsk),
    /// What its usage card asks.
    Usage(UsageEvent),
    /// Open this file in a tab (a changed file of a turn's diff).
    OpenFile(PathBuf),
    /// Its agent went to folder `cwd` (None: it stays), or wrote `paths`.
    Work { cwd: Option<PathBuf>, paths: Vec<PathBuf> },
    /// Nothing is sent yet, and it should begin elsewhere.
    Draft(DraftAsk),
    /// Open a chat beside it that starts as `fork` of its conversation,
    /// asking `question` (`/fork`, `/side`); its cut was saved at `at` (ms
    /// since the Unix epoch).
    Fork { fork: tern_chat::Fork, at: Option<u64>, question: Option<String> },
}

/// Where a chat with nothing sent yet should begin instead.
#[derive(Debug, Clone)]
pub enum DraftAsk {
    /// In this folder.
    Project(PathBuf),
    /// With this agent, running this model of its (None: its own).
    Agent(AgentId, Option<String>),
    /// In a new worktree of its project, from branch `base` (None: the one
    /// checked out), sent once that is there.
    Worktree { base: Option<String> },
}

/// What a chat with nothing sent yet holds, to go on in another tab.
pub struct Draft {
    text: String,
    attachments: Vec<Attachment>,
    new_worktree: bool,
    /// The agent it was for, and what the user picked of that one's.
    agent: AgentId,
    mode: Option<PermissionMode>,
    model: Option<String>,
    effort: Option<String>,
    fast: bool,
    ultracode: bool,
    /// Its model picker was open: it opens again.
    picking: bool,
}

impl Draft {
    /// An empty one that begins with what `choice` picks of `agent`.
    pub fn begin(agent: AgentId, choice: &model_picker::Choice) -> Self {
        Self {
            text: String::new(),
            attachments: vec![],
            new_worktree: false,
            agent,
            mode: None,
            model: choice.model.clone(),
            effort: choice.effort.clone(),
            fast: choice.fast,
            ultracode: choice.ultracode,
            picking: false,
        }
    }

    /// It goes on with `agent`, running `model`: what was picked of another's goes.
    pub fn with(self, agent: AgentId, model: Option<String>) -> Self {
        Self { agent, model, mode: None, effort: None, fast: false, ultracode: false, ..self }
    }

    /// It begins where it goes, not in another new worktree.
    pub fn here(self) -> Self {
        Self { new_worktree: false, ..self }
    }
}

/// What the user asked of a Claude that doesn't run yet: done once it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    HandOff,
    Resume,
}

/// Something that opens and closes: by the entry it starts at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Open {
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
    /// Every changed file of a turn's diff, past the first [`DIFF_FILES`].
    DiffAll(usize),
}

/// The changed files a turn's diff lists before "Show N more".
const DIFF_FILES: usize = 20;

/// A file a turn changed: its edits summed.
struct TurnFile {
    path: String,
    added: usize,
    removed: usize,
    /// The tool calls that changed it, in order.
    edits: Vec<usize>,
}

/// The file that `entry`, a tool call that ran, changed.
fn edited(entry: &Entry) -> Option<&str> {
    let Entry::Tool(t) = entry else { return None };
    if !t.done() || t.error || !matches!(t.name.as_str(), "Edit" | "MultiEdit" | "Write") {
        return None;
    }
    t.input.get("file_path").and_then(Value::as_str).filter(|p| !p.is_empty())
}

/// A file change drawn as a diff.
struct ShownDiff {
    patch: String,
    state: Entity<DiffState>,
    /// The lines it draws (changes, context), and its hunks.
    lines: usize,
    hunks: usize,
    /// Its line numbers are the file's (it ran), not counted from the replaced text.
    numbered: bool,
    /// `state` is drawn as an element inside this cached view, so its own
    /// notifies (highlighting done, ...) mark nothing dirty: passed on as
    /// this view's.
    _changed: Subscription,
}

/// How a turn's bar, under its user message, reads.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Bar {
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
enum Holder {
    No,
    /// A finished turn's last reply: its controls show under the pointer.
    Older,
    /// The latest finished turn's: they always show.
    Latest,
}

/// A line of the timeline.
#[derive(Debug, Clone, PartialEq)]
enum Row {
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
    /// Something Claude sent that has no look of its own, as it came.
    Raw(usize),
    /// Why a turn failed.
    Ended(usize),
    /// What the running turn does now, at the end: its thinking, or that it
    /// waits for the user.
    Activity,
    /// The files a finished turn changed, by the turn's first entry.
    Diff(usize),
    /// A message waiting for the running turn to end, by its place in the
    /// queue: a dashed bubble at the end, as T3 Code shows it.
    Queued(usize),
    /// Under the waiting messages, when some are left out: Show all.
    QueueMore,
}

impl Row {
    /// A one-line row of work: these sit closer to each other.
    fn activity(&self) -> bool {
        matches!(
            self,
            Row::Bar { .. } | Row::Reasoning { .. } | Row::Run(_) | Row::Line(_) | Row::Tasks(_) | Row::Receipt(_) | Row::Activity
        )
    }

    /// Inside an opened run.
    fn member(&self) -> bool {
        matches!(self, Row::Line(_) | Row::Tasks(_) | Row::Reasoning { nested: true, .. })
    }
}

/// How the timeline's list changes from `old` rows to `new` (with their
/// signatures): the rows in the first range are the same rows drawn anew,
/// to measure again where they are; the old rows in the second range are
/// replaced by the given count of new ones. A reply streaming in is the same
/// row: replacing it would put a reader scrolled into it back at its top.
fn row_changes(old: &[Row], old_sigs: &[u64], new: &[Row], new_sigs: &[u64]) -> (std::ops::Range<usize>, std::ops::Range<usize>, usize) {
    let same = old_sigs.iter().zip(new_sigs).take_while(|(a, b)| a == b).count();
    let kept = same + old[same..].iter().zip(&new[same..]).take_while(|(a, b)| a == b).count();
    let redrawn = (same..kept).rev().find(|&i| old_sigs[i] != new_sigs[i]).map_or(same, |i| i + 1);
    (same..redrawn, kept..old.len(), new.len() - kept)
}

/// The space under each of `rows`, as the chat spaces them: 16 between
/// blocks, 8 from a reply or a bar to the work under it, 6 between lines of
/// work, none inside an opened run, 32 under the last.
fn row_gaps(rows: &[Row]) -> Vec<f32> {
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let Some(next) = rows.get(i + 1) else { return 32. };
            match (row, next) {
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

pub struct ChatView {
    root: PathBuf,
    account: String,
    /// The conversation's id: resumed with it after a restart.
    session: String,
    t: Transcript,
    /// The agent's chat protocol: folds its lines into `t`, makes the lines
    /// written to it.
    driver: Box<dyn ChatDriver>,
    mux: Arc<Connector>,
    /// Its chat in the daemon, while the tab holds it.
    chat: Option<RemoteChat>,
    /// That chat's id: attached to again after a restart.
    chat_id: Option<u64>,
    /// The call whose changed file was told of last (see [`Self::follow_edits`]).
    edit_told: Option<usize>,
    /// Claude was started or attached to and hasn't ended: what the user
    /// sends goes to it rather than starting another.
    live: bool,
    /// Lines written before the daemon was reached.
    outbox: Vec<String>,
    /// The chat being opened is attached to (not started): what it said is
    /// replayed over the saved history.
    replay: bool,
    rows: Vec<Row>,
    /// The space under each row (see [`row_gaps`]).
    gaps: Vec<f32>,
    /// Each row's look when last drawn, to measure again only those that changed.
    sigs: Vec<u64>,
    open: HashSet<Open>,
    /// The picks made so far on a question card: entry, question, label
    /// ([`TYPED`] for the answer typed for it).
    picks: Vec<(usize, usize, String)>,
    /// The request the message box's place shows, by its id: each starts afresh.
    prompt_for: Option<String>,
    /// What the user tells the agent on the open request instead (sent with a denial).
    reply: Entity<TextareaState>,
    _reply_sub: Subscription,
    /// The answer typed on the open question card, for its question shown.
    answer_box: Entity<TextareaState>,
    _answer_sub: Subscription,
    /// The question card's keys (digits pick, arrows step) when no box has them.
    card_focus: FocusHandle,
    /// The question shown on the card, the words typed for each, and whether
    /// it is folded to a line.
    q_step: usize,
    q_typed: HashMap<usize, String>,
    q_folded: bool,
    /// The message box shows a suggested prompt, not its placeholder.
    offering: bool,
    /// A pick that moves on to the next question in a moment.
    _advance: Option<Task<()>>,
    /// The images going with the next message.
    attachments: Vec<Attachment>,
    /// The text boxes of MCP forms (see [`Elicit`]): by entry and field.
    form_inputs: HashMap<(usize, usize), Entity<InputState>>,
    /// The picks on MCP forms' yes/no and choice fields: by entry and field.
    form_picks: HashMap<(usize, usize), Value>,
    /// The images of sent messages, ready to draw, by where their bytes are
    /// (see [`thumb_key`]).
    thumbs: HashMap<usize, (Arc<[u8]>, Arc<Image>)>,
    /// The diffs drawn: of opened file changes and of requests to make one, by entry.
    diffs: HashMap<usize, ShownDiff>,
    mode: PermissionMode,
    /// The user picked `mode`; else Claude starts in its own (the user's
    /// settings and arguments) and says which.
    mode_picked: bool,
    /// Each reply's text view, by entry, with the text it was given: find
    /// marks its matches in it.
    texts: HashMap<usize, (Entity<TextViewState>, String)>,
    /// Find in chat, while its bar is open.
    find: Option<Find>,
    /// The context ring's card: how full, the limit and the handoff.
    context_card: Entity<ContextCard>,
    /// Its account's limits, in the message box; None for an agent with none.
    usage: Option<Entity<UsageView>>,
    /// It shows: the pointer is on the ring or on it, or was a moment ago.
    context_open: bool,
    /// The pointer is on the ring, on the card.
    context_hover: (bool, bool),
    _context_close: Option<Task<()>>,
    /// The workspace's files, for `@` mentions: read once, as one is first typed.
    files: Arc<Vec<String>>,
    _files: Option<Task<()>>,
    /// Reading the saved conversations for Session History (`/resume`).
    _history: Option<Task<()>>,
    /// The tray `/mcp` or `/usage` opened over the message box.
    tray: Option<Tray>,
    /// Reads the MCP servers again while one still connects.
    _tray_poll: Option<Task<()>>,
    /// The file picked in the `@` mention list.
    mention: usize,
    /// The text the mention list was dismissed for (Escape).
    mention_dismissed: Option<String>,
    /// The messages waiting for the running turn to end, the next first.
    queue: Vec<Queued>,
    /// Every waiting message shows, not only the first ones.
    queue_all: bool,
    /// Counts the edits typed into a waiting message's box: its row is
    /// measured again as it grows.
    queue_typed: u64,
    /// The task list docked in the tray shows all its tasks.
    tasks_open: bool,
    /// The code blocks whose long lines wrap: by reply entry and the
    /// block's place in its Markdown. Others scroll sideways, as Orca's.
    wraps: HashSet<(usize, usize)>,
    /// Where the long texts opened in the chat are scrolled to, by their box.
    scrolls: Rc<RefCell<HashMap<String, ScrollHandle>>>,
    /// What was copied a moment ago (`copy_key`): its button shows a check.
    copied: Option<u64>,
    _copied: Option<Task<()>>,
    /// The last mode other than Plan: an approved plan goes back to it, as
    /// Claude stays in Plan until told.
    build_mode: PermissionMode,
    /// The model the user picked (`set_model`'s value): Claude runs it
    /// again when started anew.
    model_picked: Option<String>,
    /// The effort level the user picked; else the model's own default.
    effort_picked: Option<String>,
    /// What the agents offer.
    offered: Entity<crate::model_catalog::Catalog>,
    /// What the agent says it runs at, the user's picks aside.
    settings: Option<tern_chat::Settings>,
    /// It was asked so since it started.
    settings_asked: bool,
    /// Run in the fast mode, and with Ultracode.
    fast: bool,
    ultracode: bool,
    /// Why the fast mode can't be had, once the agent said.
    fast_blocked: Option<String>,
    /// The model picker, while open.
    picker: Option<(Entity<ModelPicker>, Subscription)>,
    /// When a click outside last closed it, so the click on its button
    /// that did doesn't open it again.
    picker_shut: Option<Instant>,
    /// A rewind is done on screen: the agent starts from this copy of the
    /// conversation, under a new id, when the user sends again.
    fork: Option<tern_chat::Fork>,
    /// The slash command picked in the list over the message box.
    slash: usize,
    /// The text the list was dismissed for (Escape); it shows again once the text changes.
    slash_dismissed: Option<String>,
    /// The sent prompt ↑ brought back into the message box: its place among
    /// [`Self::sent_prompts`], and its text (typing over it lets it go).
    recalled: Option<(usize, String)>,
    /// When the running turn started.
    started: Option<Instant>,
    /// What the agents panel shows of it, and since when.
    status: ActivityStatus,
    status_since: Instant,
    /// A turn ended, and the user hasn't been in the tab since.
    done_unseen: bool,
    /// A turn ended while it was open.
    turned: bool,
    /// The turn ran at the last look (to see one end).
    was_busy: bool,
    scroller: Entity<MessageScrollerState>,
    /// The rem the rows were measured at (see [`chat_settings::Scale`]).
    text_rem: Pixels,
    /// How wide it was drawn last.
    width: Option<Pixels>,
    /// What it keeps free on its right for the details card beside it, and
    /// how far that moves the conversation (see [`details_card::inset`]).
    room: Pixels,
    inset: Pixels,
    /// Where that card ends, and where the message box begins: an empty
    /// chat has nothing above it for the card to lie over.
    card_end: Pixels,
    foot: Option<Pixels>,
    input: Entity<TextareaState>,
    title: String,
    _input_sub: Subscription,
    _events: Option<Task<()>>,
    _ticker: Option<Task<()>>,
    /// The outputs of the tool calls opened, as drawn: by entry.
    outputs: HashMap<usize, chat_output::Output>,
    /// The output files of Claude's running commands, read as they grow:
    /// by tool call id.
    tails: HashMap<String, TaskTail>,
    _tailer: Option<Task<()>>,
    /// How full its context window is, as last told.
    context: Option<ContextUse>,
    /// The limit it keeps.
    guard: ContextGuard,
    /// The handoff it can go on from.
    handoff: Handoff,
    waiting_for_start: Option<Waiting>,
    /// The agent was asked to name the conversation.
    title_asked: bool,
    /// The conversation's own name (not one made of its first message), and
    /// the one a conversation that goes on from a handoff takes over.
    named: Option<String>,
    carried: Option<String>,
    /// The name it thinks of isn't saved with the conversation yet.
    title_unsaved: bool,
    /// Its handoff is written and a fresh conversation is about to go on.
    switching: bool,
    /// The user cleared the conversation: what comes next is something new.
    clearing: bool,
    /// The folder is trusted (see [`crate::folder_trust`]): the agent may
    /// start unasked. Elsewhere see [`may_start_asked`].
    trusted: bool,
    /// It may begin in another project (not in the floating workspace).
    movable: bool,
    /// The branch its folder has checked out, and whether worktrees can be
    /// made of it: for the draft's place row.
    branch: Option<String>,
    can_worktree: bool,
    /// Its folder is a worktree itself.
    in_worktree: bool,
    /// The folder's project: itself, or what it is a worktree of.
    project: PathBuf,
    /// The draft begins in a new worktree, made from `base` (None: the
    /// branch checked out).
    new_worktree: bool,
    base: Option<String>,
    /// That worktree is being made: the draft is sent once it is there.
    preparing: bool,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some((picker, _)) = &self.picker {
            return picker.focus_handle(cx);
        }
        match self.prompt().and_then(|ix| self.t.entries.get(ix)) {
            Some(Entry::Ask(a)) if a.tool_name == "AskUserQuestion" => self.card_focus.clone(),
            Some(_) => self.reply.focus_handle(cx),
            None => self.input.focus_handle(cx),
        }
    }
}

impl ChatView {
    /// A chat with the agent `driver` talks to, in `root` running as
    /// `account`: conversation `session` when given (its history shown,
    /// resumed at the first message), else a new one; attached to the
    /// daemon's chat `chat_id` when that still runs.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        driver: Box<dyn ChatDriver>,
        root: PathBuf,
        account: String,
        session: Option<String>,
        chat_id: Option<u64>,
        mux: Arc<Connector>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let short = crate::agents::agent_short_name(&AgentId::new(driver.agent()));
        let (input, input_sub) = Self::make_input(&AgentId::new(driver.agent()), window, cx);
        let (reply, reply_sub) = Self::make_reply(window, cx);
        let (answer_box, answer_sub) = Self::make_answer_box(window, cx);
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let session = session.unwrap_or_else(tern_chat::new_session_id);
        let trusted = crate::folder_trust::trusted(&account, &root);
        let me = cx.entity().downgrade();
        let context_card = cx.new(|_| {
            ContextCard::new("chat.context.card", move |ask, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(ChatEvent::AskContext(ask)));
            })
        });
        let agent = AgentId::new(driver.agent());
        let usage = tern_agent::registry().has(agent.as_str(), tern_agent::Capability::Usage).then(|| {
            let usage = cx.new(|cx| UsageView::for_chat(&agent, account.clone(), cx));
            cx.subscribe(&usage, |_, _, ev: &UsageEvent, cx| cx.emit(ChatEvent::Usage(ev.clone()))).detach();
            usage
        });
        let offered = crate::model_catalog::store(cx);
        cx.observe(&offered, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            root,
            usage,
            account,
            session,
            t: Transcript::default(),
            driver,
            mux,
            chat: None,
            chat_id: None,
            edit_told: None,
            live: false,
            outbox: Vec::new(),
            replay: false,
            rows: Vec::new(),
            gaps: Vec::new(),
            sigs: Vec::new(),
            open: HashSet::new(),
            picks: Vec::new(),
            prompt_for: None,
            reply,
            _reply_sub: reply_sub,
            answer_box,
            _answer_sub: answer_sub,
            card_focus: cx.focus_handle(),
            q_step: 0,
            q_typed: HashMap::new(),
            q_folded: false,
            offering: false,
            _advance: None,
            form_inputs: HashMap::new(),
            form_picks: HashMap::new(),
            attachments: Vec::new(),
            thumbs: HashMap::new(),
            diffs: HashMap::new(),
            mode: PermissionMode::Default,
            mode_picked: false,
            build_mode: PermissionMode::Default,
            queue: Vec::new(),
            queue_all: false,
            queue_typed: 0,
            tasks_open: false,
            wraps: HashSet::new(),
            scrolls: Rc::default(),
            copied: None,
            _copied: None,
            files: Arc::new(Vec::new()),
            _files: None,
            _history: None,
            tray: None,
            _tray_poll: None,
            texts: HashMap::new(),
            find: None,
            context_card,
            offered,
            context_open: false,
            context_hover: (false, false),
            _context_close: None,
            mention: 0,
            mention_dismissed: None,
            model_picked: None,
            effort_picked: None,
            picker: None,
            picker_shut: None,
            settings: None,
            settings_asked: false,
            fast: false,
            ultracode: false,
            fast_blocked: None,
            fork: None,
            slash: 0,
            slash_dismissed: None,
            recalled: None,
            started: None,
            status: ActivityStatus::None,
            status_since: Instant::now(),
            done_unseen: false,
            turned: false,
            was_busy: false,
            scroller,
            text_rem: Pixels::ZERO,
            width: None,
            room: Pixels::ZERO,
            inset: Pixels::ZERO,
            card_end: Pixels::ZERO,
            foot: None,
            input,
            title: format!("{short} Chat"),
            _input_sub: input_sub,
            _events: None,
            _ticker: None,
            outputs: HashMap::new(),
            tails: HashMap::new(),
            _tailer: None,
            context: None,
            guard: ContextGuard::new_tab(cx),
            handoff: Handoff::default(),
            waiting_for_start: None,
            title_asked: false,
            named: None,
            carried: None,
            title_unsaved: false,
            clearing: false,
            switching: false,
            trusted,
            movable: true,
            branch: None,
            can_worktree: false,
            in_worktree: false,
            project: PathBuf::new(),
            new_worktree: false,
            base: None,
            preparing: false,
        };
        this.read_place();
        match chat_id {
            Some(id) => {
                this.chat_id = Some(id);
                this.connect(OpenChat::Attach { id }, cx);
            },
            None => this.show_saved(cx),
        }
        this.refresh(cx);
        this
    }

    /// Read which branch its folder is on, for the draft's place row.
    fn read_place(&mut self) {
        self.can_worktree = tern_fs::git::repo_for(&self.root).is_some() || tern_fs::root_worktree::is_root(&self.root);
        let (project, worktree) = crate::new_chat::project_of(self.root.clone());
        (self.project, self.in_worktree) = (project, worktree.is_some());
        self.branch = tern_fs::worktree::branch_of(&self.root);
    }

    pub fn set_movable(&mut self, on: bool) {
        self.movable = on;
    }

    /// Nothing is sent yet (T3 Code's draft thread).
    pub fn is_draft(&self) -> bool {
        self.rows.is_empty() && self.t.entries.is_empty() && !self.t.busy && !self.replay
    }

    /// The message box holds something.
    pub fn typed(&self, cx: &App) -> bool {
        !self.input.read(cx).value().trim().is_empty() || !self.attachments.is_empty()
    }

    /// What the agents panel calls a draft: its first words.
    pub fn draft_title(&self, cx: &App) -> String {
        let text = summary::first_line(self.input.read(cx).value().trim(), 40);
        if text.is_empty() { "New thread".to_owned() } else { text }
    }

    /// Take what the draft holds, leaving it empty.
    pub fn take_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Draft {
        let text = self.input.read(cx).value().to_string();
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        Draft {
            text,
            attachments: std::mem::take(&mut self.attachments),
            new_worktree: self.new_worktree,
            agent: self.agent(),
            mode: self.mode_picked.then_some(self.mode),
            model: self.model_picked.clone(),
            effort: self.effort_picked.clone(),
            fast: self.fast,
            ultracode: self.ultracode,
            picking: self.picker.take().is_some(),
        }
    }

    /// Go on with `draft` (from another tab).
    pub fn set_draft(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.new_worktree = draft.new_worktree && self.can_worktree;
        self.attachments = draft.attachments;
        // Before its words, which start the agent. Another agent has its own.
        if draft.agent == self.agent() {
            if let Some(mode) = draft.mode {
                self.set_mode(mode, cx);
            }
            (self.model_picked, self.effort_picked) = (draft.model, draft.effort);
            (self.fast, self.ultracode) = (draft.fast, draft.ultracode);
        }
        if !draft.text.is_empty() {
            self.input.update(cx, |i, cx| i.set_value(draft.text, window, cx));
        }
        if draft.picking && self.picker.is_none() {
            self.toggle_picker(window, cx);
        }
        cx.notify();
    }

    /// The worktree the draft waited for could not be made.
    pub fn not_prepared(&mut self, cx: &mut Context<Self>) {
        self.preparing = false;
        cx.notify();
    }

    /// Send what the message box holds.
    pub fn send_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send(false, window, cx);
    }

    /// Send `text` as a message of the user's.
    pub fn ask(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| i.set_value(text, window, cx));
        self.send(false, window, cx);
    }

    /// How wide it was drawn last.
    pub fn width(&self) -> Option<Pixels> {
        self.width
    }

    /// Keep `room` free on the right, for the details card, which ends at
    /// `card_end` in the window.
    pub fn set_room(&mut self, room: Pixels, card_end: Pixels, cx: &mut Context<Self>) {
        if (self.room, self.card_end) != (room, card_end) {
            (self.room, self.card_end) = (room, card_end);
            cx.notify();
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// What it is called before its first message.
    fn untitled(&self) -> String {
        format!("{} Chat", crate::agents::agent_short_name(&AgentId::new(self.driver.agent())))
    }

    /// The message box and what its events do, in `window`.
    fn make_input(agent: &AgentId, window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, Subscription) {
        let short = crate::agents::agent_short_name(agent);
        let _ = short;
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 12).submit_on_enter(true).placeholder(PLACEHOLDER));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => this.send(false, window, cx),
            // ⌘↩: into the running turn.
            InputEvent::PressEnter { secondary: true, .. } => this.send(true, window, cx),
            InputEvent::Change => {
                this.slash = 0;
                this.mention = 0;
                this.load_files(cx);
                let text = this.input.read(cx).value();
                if this.recalled.as_ref().is_some_and(|(_, r)| r.as_str() != text.as_ref()) {
                    this.recalled = None;
                }
                // It starts while the user types, so its commands and models are there.
                this.warm(cx);
                cx.notify();
            },
            InputEvent::Focus => {
                this.check_trust(cx);
                this.read_place();
                this.warm(cx);
                this.looked(cx);
            },
            _ => {},
        });
        (input, sub)
    }

    /// The box on a request to tell the agent what to do instead.
    fn make_reply(window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, Subscription) {
        let reply = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).submit_on_enter(true));
        let sub = cx.subscribe_in(&reply, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => this.deny_with_words(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {},
        });
        (reply, sub)
    }

    /// The box on a question card for an answer of one's own.
    fn make_answer_box(window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, Subscription) {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).submit_on_enter(true).placeholder("Type your answer"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => this.q_confirm(window, cx),
            InputEvent::Change => this.q_typed_changed(cx),
            _ => {},
        });
        (input, sub)
    }

    /// Its workspace moved to `window`: the text boxes, made in the window it
    /// left (which may close), are made again here with what they hold.
    pub fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let (input, sub) = Self::make_input(&self.agent(), window, cx);
        input.update(cx, |i, cx| i.set_value(text, window, cx));
        (self.input, self._input_sub) = (input, sub);
        self.offering = false;
        let reply = self.reply.read(cx).value().to_string();
        let answer = self.answer_box.read(cx).value().to_string();
        (self.reply, self._reply_sub) = Self::make_reply(window, cx);
        (self.answer_box, self._answer_sub) = Self::make_answer_box(window, cx);
        self.reply.update(cx, |i, cx| i.set_value(reply, window, cx));
        self.answer_box.update(cx, |i, cx| i.set_value(answer, window, cx));
        // Made again as it draws, empty.
        self.form_inputs.clear();
        cx.notify();
    }

    pub fn agent(&self) -> AgentId {
        AgentId::new(self.driver.agent())
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn account(&self) -> &str {
        &self.account
    }

    /// Its chat in the daemon, to attach to after a restart.
    pub fn chat_id(&self) -> Option<u64> {
        self.chat_id
    }

    pub fn guard(&self) -> ContextGuard {
        self.guard
    }

    pub fn set_guard(&mut self, guard: ContextGuard) {
        self.guard = guard;
    }

    pub fn handoff(&self) -> &Handoff {
        &self.handoff
    }

    pub fn set_handoff(&mut self, handoff: Handoff) {
        self.handoff = handoff;
    }

    /// What the context ring and its card show; None for an agent that
    /// doesn't tell how full its window is.
    pub fn context_shown(&self) -> Option<ContextShown> {
        let agent = self.agent();
        tern_agent::registry().has(agent.as_str(), Capability::Context).then(|| ContextShown {
            agent: crate::agents::agent_short_name(&agent),
            usage: self.context,
            guard: self.guard,
            handoff: self.handoff.clone(),
            guards: crate::agents::guard_shown(agent.as_str()),
            // Before Claude runs there may be no daemon to tell: asking starts it.
            takes_handoffs: self.chat_id.is_none() || self.mux.takes_chat_handoffs(),
        })
    }

    /// The pointer came on or left the context ring (or its card): the card
    /// shows, and goes a moment after it left both, time enough to reach the
    /// card, and not while the limit is typed.
    fn hover_context(&mut self, on: bool, card: bool, window: &mut Window, cx: &mut Context<Self>) {
        if card {
            self.context_hover.1 = on;
        } else {
            self.context_hover.0 = on;
        }
        self._context_close = None;
        if on {
            self.context_open = true;
        } else if self.context_hover == (false, false) {
            self._context_close = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    let gone = this.update_in(cx, |this, window, cx| {
                        let typing = this.context_card.read(cx).typing(window, cx);
                        if !typing {
                            this.context_open = false;
                            cx.notify();
                        }
                        !typing
                    });
                    if gone.unwrap_or(true) {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    /// Start Claude, to do `what` once it runs (see [`Self::take_waiting`]).
    pub fn start_for(&mut self, what: Waiting, cx: &mut Context<Self>) {
        self.waiting_for_start = Some(what);
        self.start_asked(cx);
    }

    pub fn take_waiting(&mut self) -> Option<Waiting> {
        self.waiting_for_start.take()
    }

    /// What the agents panel shows: waiting for the user, working, done and
    /// not looked at, or idle.
    pub fn status(&self) -> ActivityStatus {
        self.status
    }

    /// What the conversation is doing now: Claude's latest sentence and
    /// tool call, for the agents panel.
    pub fn recent(&self) -> tern_chat::Recent {
        tern_chat::recent(&self.t.entries, Some(self.root.as_path()))
    }

    pub fn status_since(&self) -> Instant {
        self.status_since
    }

    /// A turn ended and the user has looked since.
    pub fn seen_done(&self) -> bool {
        self.turned && !self.done_unseen
    }

    /// Work out the status again; tell the workspace when it changed.
    fn update_status(&mut self, cx: &mut Context<Self>) {
        let ended = self.was_busy && !self.t.busy;
        self.was_busy = self.t.busy;
        if ended {
            self.ask_title();
        }
        // The next queued message goes as the turn ends; one the user
        // stopped pauses the queue (Resume, or a row's Send).
        // One being edited waits; the next one goes instead.
        // While the conversation is switched for a fresh one they wait: sent
        // now, they would run in the old one and go with it.
        if ended
            && !self.stopped()
            && !self.switching
            && let Some(at) = self.queue.iter().position(|q| q.editor.is_none())
        {
            let next = self.queue.remove(at);
            self.dispatch(next.text, next.attachments, cx);
            return;
        }
        if ended {
            self.done_unseen = true;
            self.turned = true;
        }
        let status = if self.waiting() {
            ActivityStatus::Blocked
        } else if self.t.busy {
            ActivityStatus::Working
        } else if self.done_unseen {
            ActivityStatus::Done
        } else {
            ActivityStatus::None
        };
        if status != self.status {
            // Seeing a finished turn keeps when it finished.
            if !(self.status == ActivityStatus::Done && status == ActivityStatus::None) {
                self.status_since = Instant::now();
            }
            self.status = status;
            cx.emit(ChatEvent::Status);
        }
    }

    /// The user is in the tab: a finished turn is seen.
    fn looked(&mut self, cx: &mut Context<Self>) {
        if self.done_unseen {
            self.done_unseen = false;
            self.update_status(cx);
        }
    }

    pub fn waiting(&self) -> bool {
        self.t.waiting()
    }

    /// The last turn was stopped by the user.
    fn stopped(&self) -> bool {
        self.t.entries.iter().rev().find_map(|e| match e {
            Entry::TurnEnd(t) => Some(t.interrupted),
            Entry::User { .. } => Some(false),
            _ => None,
        }) == Some(true)
    }

    /// Send queued message `at` now: into the running turn (Steer), or as
    /// the next turn.
    fn send_queued(&mut self, at: usize, cx: &mut Context<Self>) {
        if at < self.queue.len() {
            let q = self.queue.remove(at);
            self.dispatch(q.text, q.attachments, cx);
        }
    }

    /// Edit queued message `at` in place, as Orca does: its row turns into
    /// a box with its text (Enter saves, Esc cancels). One at a time.
    fn edit_queued(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if at >= self.queue.len() {
            return;
        }
        for q in &mut self.queue {
            q.editor = None;
        }
        let text = self.queue[at].text.clone();
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true));
        input.update(cx, |i, cx| {
            i.set_value(text, window, cx);
            i.focus(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => this.end_queue_edit(true, cx),
            // Its bubble grows with what is typed.
            InputEvent::Change => {
                this.queue_typed = this.queue_typed.wrapping_add(1);
                this.refresh(cx);
            },
            _ => {},
        });
        self.queue[at].editor = Some((input, sub));
        self.refresh(cx);
    }

    /// Close the queued message being edited, keeping what it says now
    /// (`save`; emptied, it goes) or what it said.
    fn end_queue_edit(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(at) = self.queue.iter().position(|q| q.editor.is_some()) else { return };
        let Some((input, _)) = self.queue[at].editor.take() else { return };
        if save {
            let text = input.read(cx).value().trim().to_owned();
            if text.is_empty() && self.queue[at].attachments.is_empty() {
                self.queue.remove(at);
            } else {
                self.queue[at].text = text;
            }
        }
        // A turn that ended while it was edited left it waiting.
        if !self.t.busy && !self.stopped() && at == 0 && save && !self.queue.is_empty() {
            let next = self.queue.remove(0);
            self.dispatch(next.text, next.attachments, cx);
            return;
        }
        self.refresh(cx);
    }

    /// The tab closes: its Claude ends.
    pub fn close(&mut self) {
        if let Some(chat) = self.chat.take() {
            chat.close();
        }
        self.chat_id = None;
        self.live = false;
    }

    /// Show the conversation the agent saved, up to `before` (see
    /// [`ChatDriver::load`]).
    fn load_history(&mut self, before: Option<u64>) {
        let record = record_path(&self.session).map(|p| tern_chat::read_record(&p)).unwrap_or_default();
        // Whatever was folded before goes with the transcript it was folded into.
        self.driver.reset();
        let mut t = Transcript::default();
        if let Some(path) = saved_path(self.driver.agent(), &self.account, &self.root, &self.session)
            && let Err(e) = self.driver.load(&mut t, &path, before, record)
        {
            log::warn!("chat: read {}: {e}", path.display());
            t = Transcript::default();
        }
        self.t = t;
        self.forget_rows();
        self.title_from_history();
    }

    /// Forget what was held of the rows shown: the transcript was replaced.
    fn forget_rows(&mut self) {
        self.edit_told = None;
        self.open.clear();
        self.outputs.clear();
        self.picks.clear();
        self.form_inputs.clear();
        self.form_picks.clear();
    }

    /// Show the conversation as it was saved: an agent that keeps it to
    /// itself has to run for that. Nobody asked it to run, and it reads the
    /// folder's config, so only in a folder the user trusts: elsewhere it
    /// waits for them to come to the chat.
    fn show_saved(&mut self, cx: &mut Context<Self>) {
        self.load_history(None);
        if self.driver.resumes(&self.session) && crate::folder_trust::trusted(&self.account, &self.root) {
            self.warm(cx);
        }
    }

    /// Title the tab as the conversation was named, else after its first
    /// message (not the one that goes on from a handoff, which says
    /// nothing); true when that changed it.
    fn title_from_history(&mut self) -> bool {
        let first = || self.prompts().find(|t| *t != tern_bridge::context::CONTINUE_PROMPT).map(|t| summary::first_line(t, 40));
        // One restored that only goes on from a handoff: what it answered.
        let answered = || self.last_reply().filter(|_| self.title == self.untitled()).map(|t| summary::first_line(&t, 40));
        let Some(title) = self.t.title.clone().or_else(first).or_else(answered) else { return false };
        let changed = title != self.title;
        self.title = title;
        changed
    }

    /// What the user asked, oldest first, without the `/clear` a handoff
    /// begins with.
    fn prompts(&self) -> impl Iterator<Item = &str> {
        self.t.entries.iter().filter_map(|e| match e {
            Entry::User { text, .. } if text.trim() != "/clear" => Some(text.as_str()),
            _ => None,
        })
    }

    /// Ask the agent to name the conversation, unless it has a name: as it
    /// starts. One that goes on from a handoff keeps the name the work had;
    /// without one, it is named once a reply tells what it is about (its
    /// first message doesn't).
    fn ask_title(&mut self) {
        use tern_chat::Control;
        if self.t.title.is_some() || self.title_asked || !self.live {
            return;
        }
        let Some(first) = self.prompts().next() else { return };
        let control = if first != tern_bridge::context::CONTINUE_PROMPT {
            Control::Title { about: first.to_owned() }
        } else if let Some(title) = self.carried.take() {
            Control::Rename { title }
        } else {
            let Some(reply) = self.last_reply() else { return };
            Control::TitleFor { about: reply.chars().take(TITLE_ABOUT).collect() }
        };
        self.title_unsaved = matches!(control, Control::TitleFor { .. });
        if let Some(line) = self.driver.control_line(&control) {
            self.title_asked = true;
            self.write(line);
        }
    }

    /// Start Claude in the daemon: resuming the conversation when Claude saved it.
    fn start(&mut self, cx: &mut Context<Self>) {
        // After a rewind, a new conversation copied from the old one.
        let fork = self.fork.take();
        if fork.is_some() {
            self.session = tern_chat::new_session_id();
            cx.emit(ChatEvent::Conversation);
        }
        let resume = fork.is_none()
            && (saved_path(self.driver.agent(), &self.account, &self.root, &self.session).is_some() || self.driver.resumes(&self.session));
        // Its load tells the whole conversation: what is on screen would show twice.
        if self.driver.resumes(&self.session) {
            self.load_history(None);
        }
        // The flags the user picked are Claude's.
        let user_args = if self.agent().is(tern_agent::CLAUDE) { crate::window_state::claude_args() } else { String::new() };
        let start = tern_chat::Start {
            session: &self.session,
            resume,
            model: self.model_picked.as_deref(),
            mode: self.mode_picked.then_some(self.mode),
            fork: fork.as_ref(),
        };
        let line = self.driver.command(&user_args, &start, crate::workspace::shell_quote);
        let (_, env) = crate::workspace::claude_env(&self.account, cx);
        let spec = ChatSpec {
            program: crate::platform::shell(),
            args: crate::platform::shell_command_args(&line),
            cwd: self.root.clone(),
            env: env.into_iter().collect(),
            session: self.session.clone(),
            account: self.account.clone(),
            record: record_path(&self.session),
            agent: Some(self.driver.agent().to_owned()),
        };
        // Before anything the user sends.
        let mut first = self.driver.start_lines(&self.session, resume, &self.root);
        first.extend(self.effort_picked.as_deref().and_then(|e| self.driver.effort_line(e)));
        first.extend(self.fast.then(|| self.driver.fast_line(true)).flatten());
        first.extend(self.ultracode.then(|| self.driver.ultracode_line(true)).flatten());
        self.driver.choose(self.model_picked.as_deref(), self.effort_picked.as_deref());
        self.settings_asked = false;
        self.outbox.splice(0..0, first);
        self.connect(OpenChat::Spawn(Box::new(spec)), cx);
    }

    /// Start the agent unasked unless it runs: it then says which commands
    /// and models it has. Not in a folder the user hasn't trusted: it would
    /// read the folder's config and run its hooks.
    fn warm(&mut self, cx: &mut Context<Self>) {
        // A rewound conversation is copied once the user sends: until then
        // the tab keeps the old one, whole, should Tern close.
        if !self.live && self.trusted && self.fork.is_none() {
            self.start(cx);
        }
    }

    /// Start the agent unless it runs, the user having asked for something of it.
    fn start_asked(&mut self, cx: &mut Context<Self>) {
        if !self.live && may_start_asked(self.driver.agent(), self.trusted) {
            self.start(cx);
        }
    }

    /// See whether the folder was trusted meanwhile (in a terminal, another chat).
    fn check_trust(&mut self, cx: &mut Context<Self>) {
        if !self.trusted && crate::folder_trust::trusted(&self.account, &self.root) {
            self.trusted = true;
            cx.notify();
        }
    }

    /// The user trusts the folder: the agent starts.
    fn trust_folder(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = crate::folder_trust::trust(&self.root) {
            // It holds for this tab all the same.
            log::warn!("chat: can't keep {} as trusted: {e}", self.root.display());
        }
        self.trusted = true;
        self.warm(cx);
        cx.notify();
    }

    /// Reach the daemon (off the UI thread: it may have to start) and open
    /// the chat there; then follow what it says.
    fn connect(&mut self, open: OpenChat, cx: &mut Context<Self>) {
        self.replay = matches!(open, OpenChat::Attach { .. });
        self.live = true;
        let mux = self.mux.clone();
        let (tx, rx) = flume::unbounded::<MuxChatEvent>();
        let sink: ChatSink = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        self._events = Some(cx.spawn(async move |this, cx| {
            let client = cx
                .background_spawn(async move {
                    let client = mux.get()?;
                    if client.runs_chats() {
                        return Ok(client);
                    }
                    // A daemon of an older build: this build's takes its
                    // sessions over (their programs run on), then runs the chat.
                    drop(client);
                    mux.hand_off()?;
                    mux.get()
                })
                .await;
            let opened = this.update(cx, |this, cx| match client {
                Ok(client) => {
                    let chat = client.open_chat(open, sink);
                    for line in this.outbox.drain(..) {
                        chat.send(line);
                    }
                    this.chat = Some(chat);
                    true
                },
                Err(e) => {
                    this.outbox.clear();
                    this.live = false;
                    this.driver.ended(&mut this.t, Some(format!("Cannot reach Tern's background daemon: {e}")));
                    this.refresh(cx);
                    false
                },
            });
            if !matches!(opened, Ok(true)) {
                return;
            }
            while let Ok(first) = rx.recv_async().await {
                // A burst of deltas is drawn once.
                let mut batch = vec![first];
                batch.extend(rx.try_iter());
                if this.update(cx, |this, cx| this.on_events(batch, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Write `line` to Claude (kept until the daemon is reached).
    fn write(&mut self, line: String) {
        match &self.chat {
            Some(chat) => chat.send(line),
            None => self.outbox.push(line),
        }
    }

    fn on_events(&mut self, events: Vec<MuxChatEvent>, cx: &mut Context<Self>) {
        let chat_id = self.chat_id;
        // Attached again keeps the id, but maybe to a new daemon.
        let attached = events.iter().any(|e| matches!(e, MuxChatEvent::Attached { .. }));
        self.apply_events(events, cx);
        if attached || self.chat_id != chat_id {
            cx.emit(ChatEvent::Chat);
        }
    }

    fn apply_events(&mut self, events: Vec<MuxChatEvent>, cx: &mut Context<Self>) {
        for e in events {
            match e {
                MuxChatEvent::Attached { id, started, lines, exited } => {
                    self.chat_id = Some(id);
                    // It runs already: what asking would have kept from happening did.
                    self.trusted = true;
                    if self.replay {
                        // The history Claude saved before this program, then what it said.
                        self.load_history(Some(started));
                        for reply in tern_chat::replay(self.driver.as_mut(), &mut self.t, &lines) {
                            self.write(reply);
                        }
                        self.t.resume_busy(exited.is_none());
                        // The first message may be among the replayed lines.
                        if self.title_from_history() {
                            cx.emit(ChatEvent::Title);
                        }
                        if self.t.busy {
                            self.start_ticker(cx);
                        } else if exited.is_none() {
                            self.ask_title();
                        }
                    }
                    self.follow_mode();
                    if let Some(exit) = exited {
                        self.ended(exit);
                    }
                },
                MuxChatEvent::Line(line) => {
                    if let Some(reply) = self.driver.fold_line(&mut self.t, &line) {
                        self.write(reply);
                    }
                    self.follow_mode();
                },
                MuxChatEvent::Exited(exit) => self.ended(exit),
                MuxChatEvent::Work { cwd, paths } => cx.emit(ChatEvent::Work { cwd, paths }),
                // The daemon was restarted: the next message resumes the conversation.
                MuxChatEvent::NotFound => {
                    self.chat = None;
                    self.chat_id = None;
                    self.live = false;
                    self.show_saved(cx);
                },
                MuxChatEvent::Error(e) => {
                    self.chat = None;
                    self.chat_id = None;
                    self.live = false;
                    self.driver.ended(&mut self.t, Some(e));
                },
                // The daemon handed off or quit: attach again.
                MuxChatEvent::Lost => {
                    self.chat = None;
                    if let Some(id) = self.chat_id {
                        self.connect(OpenChat::Attach { id }, cx);
                        return;
                    }
                },
            }
        }
        for reply in std::mem::take(&mut self.t.replies) {
            self.on_reply(reply, cx);
        }
        self.watch_tasks(cx);
        // `/clear`: what was held of the old conversation's rows goes with them.
        if std::mem::take(&mut self.t.cleared) {
            self.forget_rows();
            self.title_asked = false;
            // Cleared by the user, it is named again by its next message, as
            // a new chat is. A handoff goes on with the same work: it keeps
            // its name until it has one of its own.
            self.carried = self.named.take();
            if std::mem::take(&mut self.clearing) {
                self.carried = None;
                self.title = self.untitled();
                cx.emit(ChatEvent::Title);
            }
        }
        if self.t.busy {
            // Also a turn the chat didn't start.
            self.start_ticker(cx);
        } else {
            self.started = None;
            self._ticker = None;
        }
        if self.t.title.is_some() {
            self.named = self.t.title.clone();
        }
        if self.carried.is_some() {
            self.ask_title();
        }
        self.follow_edits(cx);
        self.follow_conversation(cx);
        self.follow_settings(cx);
        self.refresh(cx);
    }

    /// What the agent said of its models and what it runs at.
    fn follow_settings(&mut self, cx: &mut Context<Self>) {
        if !self.t.models.is_empty() {
            let (agent, models) = (self.agent(), self.t.models.clone());
            // The level may be one the user picked.
            let settings = self.settings.clone().map(|s| tern_chat::Settings { effort: None, ..s });
            crate::model_catalog::store(cx).update(cx, |c, cx| c.learn(&agent, &models, settings.as_ref(), cx));
            if self.live && !self.settings_asked {
                self.settings_asked = true;
                self.ask_settings();
            }
        }
        if let Some(fast) = self.t.fast.take() {
            if self.fast
                && !fast.on
                && let Some(why) = fast.blocked
            {
                self.set_fast(false, cx);
                self.t.entries.push(Entry::Notice { text: why.clone(), error: false });
                self.t.version += 1;
                self.fast_blocked = Some(why);
            } else {
                self.fast = fast.on;
            }
        }
        self.sync_picker(cx);
    }

    /// Ask the agent what it runs at.
    fn ask_settings(&mut self) {
        if let Some(line) = self.driver.control_line(&tern_chat::Control::Settings) {
            self.write(line);
        }
    }

    /// Tell of the file this turn changed last, for an agent whose hooks
    /// don't (only Claude's chats have hooks).
    fn follow_edits(&mut self, cx: &mut Context<Self>) {
        if self.agent().is(tern_agent::CLAUDE) {
            return;
        }
        let turn = self.t.entries.iter().enumerate().rev().take_while(|(_, e)| !matches!(e, Entry::User { .. }));
        let last = turn.filter_map(|(i, e)| Some((i, edited(e)?))).next().map(|(i, path)| (i, self.root.join(path)));
        if let Some((i, path)) = last
            && self.edit_told != Some(i)
        {
            self.edit_told = Some(i);
            cx.emit(ChatEvent::Work { cwd: None, paths: vec![path] });
        }
    }

    /// What Claude's lines said of the conversation: how full it is, its
    /// handoff, and the one `/clear` started in its place.
    fn follow_conversation(&mut self, cx: &mut Context<Self>) {
        let context = self.t.context.map(ContextUse::from);
        if context != self.context {
            self.context = context;
            cx.emit(ChatEvent::Context);
        }
        let handoff = self.t.handoff.take().map(|news| news.map_or(Handoff::None, Handoff::Written));
        if let Some(news) = &handoff {
            // The limit's handoff is written: the daemon clears the
            // conversation next. One the user asked for waits for them.
            let goes_on = self.guard.on && self.guard.auto_switch && self.handoff != Handoff::Asked;
            self.switching = goes_on && matches!(news, Handoff::Written(_));
        }
        let handoff = handoff.filter(|h| *h != self.handoff);
        let session = self.t.session_id.clone().filter(|s| *s != self.session);
        if handoff.is_some() || session.is_some() {
            self.handoff = handoff.unwrap_or_else(|| std::mem::take(&mut self.handoff));
            self.session = session.unwrap_or_else(|| std::mem::take(&mut self.session));
            cx.emit(ChatEvent::Conversation);
        }
    }

    /// The mode Claude says it is in, unless the user picked one.
    fn follow_mode(&mut self) {
        if let Some(m) = self.t.permission_mode.as_deref().and_then(PermissionMode::parse)
            && !self.mode_picked
        {
            self.mode = m;
            if m != PermissionMode::Plan {
                self.build_mode = m;
            }
        }
    }

    /// Its program ended: the daemon forgets it; the next message starts
    /// another that resumes the conversation.
    fn ended(&mut self, exit: ChatExit) {
        let why = match (exit.code, exit.stderr.is_empty()) {
            (Some(0), _) | (None, true) => None,
            (code, _) => {
                let code = code.map_or_else(String::new, |c| format!(" ({c})"));
                let sep = if exit.stderr.is_empty() { "" } else { ": " };
                let name = crate::agents::agent_short_name(&AgentId::new(self.driver.agent()));
                Some(format!("{name} exited{code}{sep}{}", exit.stderr))
            },
        };
        self.driver.ended(&mut self.t, why);
        if let Some(chat) = self.chat.take() {
            chat.close();
        }
        self.chat_id = None;
        self.live = false;
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.started.is_some() {
            return;
        }
        self.started = Some(Instant::now());
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    /// Send what the message box holds. While a turn runs it is queued until
    /// that turn ends; `now` puts it into the turn, when the agent can take
    /// it.
    fn send(&mut self, now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        if (text.is_empty() && self.attachments.is_empty()) || self.preparing {
            return;
        }
        // Orca's own commands (`/resume`, `/fork`, ...) never reach the
        // agent; attachments stay for the next message.
        if let Some((name, rest)) = own_command(&text).filter(|(name, _)| self.offers(name)) {
            let rest = rest.to_owned();
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            self.run_own(name, rest, window, cx);
            return;
        }
        self.check_trust(cx);
        if !may_start_asked(self.driver.agent(), self.trusted) {
            // What was typed stays, for once it is.
            return;
        }
        // The worktree first; what was typed goes there with the chat.
        if self.new_worktree && self.movable && self.is_draft() {
            self.preparing = true;
            cx.emit(ChatEvent::Draft(DraftAsk::Worktree { base: self.base.clone() }));
            cx.notify();
            return;
        }
        let attachments = std::mem::take(&mut self.attachments);
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        if self.t.busy && !(now && self.driver.caps().steer) {
            self.queue.push(Queued { text, attachments, editor: None });
            self.refresh(cx);
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
            return;
        }
        self.dispatch(text, attachments, cx);
    }

    /// Whether user message `ix` offers "Rewind to here": an agent that can,
    /// a message it saved (its id) with no images (they wouldn't come back).
    fn rewindable(&self, ix: usize) -> bool {
        self.driver.caps().rewind && matches!(self.t.entries.get(ix), Some(Entry::User { id: Some(_), images, .. }) if images.is_empty())
    }

    /// Ask before rewinding to user message `ix` (Orca's "Rewind to here?").
    fn ask_rewind(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.t.busy || !self.rewindable(ix) {
            return;
        }
        let me = cx.entity().downgrade();
        let width = crate::style::el("dialog", cx).px("width");
        window.open_dialog(cx, move |dialog, _, cx| {
            let footer = template::render(
                "dialog.rewind.footer",
                template::Scope::new("rewind"),
                &mut |name, _, f| match (name, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    ("ok", Framed::Button(b)) => {
                        let me = me.clone();
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = me.update(cx, |this, cx| this.rewind(ix, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            dialog
                .w(width)
                .title("Rewind to here?")
                .content(move |c, _, cx| c.child(template::render_plain("dialog.rewind", template::Scope::new("rewind"), cx)))
                .footer(footer)
        });
    }

    /// Go back to before user message `ix`: it and all after it leave the
    /// chat, its words return to the message box, and the agent next starts
    /// from a copy of the conversation cut there (files on disk are kept).
    fn rewind(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.t.busy || !self.rewindable(ix) {
            return;
        }
        let Some(Entry::User { text, id: Some(id), .. }) = self.t.entries.get(ix).cloned() else { return };
        let point = saved_path(self.driver.agent(), &self.account, &self.root, &self.session)
            .and_then(|saved| self.driver.rewind_point(&saved, &id));
        let Some(through) = point else {
            window.push_notification("The conversation can't go back to this message. Nothing was changed.", cx);
            return;
        };
        // The agent of the old conversation ends; nothing it says is shown now.
        self._events = None;
        self.close();
        let from = std::mem::take(&mut self.session);
        self.session = from.clone();
        self.fork = Some(tern_chat::Fork { from, through });
        self.t.entries.truncate(ix);
        self.t.history = self.t.history.min(ix);
        self.t.busy = false;
        self.t.suggestion = None;
        self.t.version += 1;
        self.open.clear();
        self.picks.clear();
        self.form_inputs.clear();
        self.form_picks.clear();
        // After whatever is typed there.
        self.input.update(cx, |i, cx| {
            let typed = i.value().to_string();
            let back = if typed.trim().is_empty() { text.clone() } else { format!("{text}\n{typed}") };
            i.set_value(back, window, cx);
            i.focus(window, cx);
        });
        if self.title_from_history() {
            cx.emit(ChatEvent::Title);
        }
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
    }

    /// Tell the agent `text` that the user didn't write (a task it gave is
    /// done): now, or once its turn ends when it can't be steered. What the
    /// user is typing stays. False while it waits for the user to answer.
    pub fn tell(&mut self, text: String, cx: &mut Context<Self>) -> bool {
        if self.status == ActivityStatus::Blocked {
            return false;
        }
        if self.t.busy && !self.driver.caps().steer {
            self.queue.push(Queued { text, attachments: vec![], editor: None });
            self.refresh(cx);
        } else {
            self.dispatch(text, vec![], cx);
        }
        true
    }

    /// The agent's latest reply, whole.
    pub fn last_reply(&self) -> Option<String> {
        self.t.entries.iter().rev().find_map(|e| match e {
            Entry::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
    }

    /// Give the agent `text` and `attachments` now, as the user's message.
    fn dispatch(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        self.start_asked(cx);
        let images: Vec<(&str, &[u8])> = attachments.iter().map(|a| (a.image.format().mime_type(), a.image.bytes())).collect();
        let (id, line) = self.driver.user_line(&self.session, &text, &images);
        if !line.is_empty() {
            self.write(line);
        }
        self.clearing |= text.trim() == "/clear";
        self.switching = false;
        let first = self.t.entries.iter().all(|e| !matches!(e, Entry::User { .. }));
        if first {
            let title = if text.is_empty() { attachments.first().map_or("", |a| a.name.as_str()) } else { text.as_str() };
            self.title = summary::first_line(title, 40);
            cx.emit(ChatEvent::Title);
        }
        let sent = attachments
            .iter()
            .map(|a| {
                let image = UserImage { media_type: a.image.format().mime_type().to_owned(), bytes: a.image.bytes().into() };
                self.thumbs.insert(thumb_key(&image), (image.bytes.clone(), a.image.clone()));
                image
            })
            .collect();
        self.t.push_user(&text, sent, Some(id).filter(|id| !id.is_empty()));
        if first && !text.starts_with('/') {
            self.ask_title();
        }
        self.start_ticker(cx);
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
    }

    /// Send `image` (called `name`) with the next message: one of the
    /// formats Claude reads, at most [`MAX_IMAGE_BYTES`].
    fn attach(&mut self, name: String, image: Image, window: &mut Window, cx: &mut Context<Self>) {
        let problem = if !matches!(image.format(), ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::Webp) {
            Some(format!("Claude can't read {name}: only PNG, JPEG, GIF and WebP images"))
        } else if image.bytes().len() > MAX_IMAGE_BYTES {
            Some(format!("{name} is over 5 MB, more than Claude takes"))
        } else {
            None
        };
        match problem {
            Some(p) => window.push_notification(p, cx),
            None => self.attachments.push(Attachment { name, image: Arc::new(image) }),
        }
        cx.notify();
    }

    /// Attach the image files among `paths`; the others are mentioned in the
    /// message (`@path`), as Claude Code does. False when none was taken.
    fn attach_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut mentions = Vec::new();
        for p in paths {
            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            match crate::viewer::image_format(p).filter(|_| p.is_file()) {
                Some(format) => match std::fs::read(p) {
                    Ok(bytes) => self.attach(name, Image::from_bytes(format, bytes), window, cx),
                    Err(e) => window.push_notification(format!("Could not read {name}: {e}"), cx),
                },
                None => {
                    let shown = p.strip_prefix(&self.root).unwrap_or(p).display().to_string();
                    mentions.push(format!("@{}", if shown.contains(' ') { format!("\"{shown}\"") } else { shown }));
                },
            }
        }
        if !mentions.is_empty() {
            let text = mentions.join(" ") + " ";
            self.input.update(cx, |i, cx| {
                i.insert(text, window, cx);
                i.focus(window, cx);
            });
        }
        !paths.is_empty()
    }

    /// Take the images on the clipboard (copied, or copied files); false
    /// when it holds none, for the text box to paste its text.
    fn paste_images(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else { return false };
        let mut took = false;
        let mut n = self.attachments.len();
        for entry in item.into_entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    n += 1;
                    let ext = image.format().mime_type().rsplit('/').next().unwrap_or("png").to_owned();
                    self.attach(format!("image-{n}.{ext}"), image, window, cx);
                    took = true;
                },
                ClipboardEntry::ExternalPaths(paths) => {
                    let images: Vec<PathBuf> = paths.paths().iter().filter(|p| crate::viewer::image_format(p).is_some()).cloned().collect();
                    took |= self.attach_paths(&images, window, cx);
                },
                ClipboardEntry::String(_) => {},
            }
        }
        took
    }

    /// Ask for image files to attach.
    fn pick_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("Attach".into()) });
        cx.spawn_in(window, async move |this, cx| {
            let Some(paths) = rx.await.ok().and_then(Result::ok).flatten() else { return };
            let _ = this.update_in(cx, |this, window, cx| this.attach_paths(&paths, window, cx));
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.chat.is_some()
            && let Some(line) = self.driver.interrupt_line()
        {
            self.write(line);
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.mode_picked = true;
        if mode != PermissionMode::Plan {
            self.build_mode = mode;
        }
        if self.chat.is_some()
            && let Some(line) = self.driver.mode_line(mode)
        {
            self.write(line);
        }
        cx.notify();
    }

    /// Run `model` (a value of [`Transcript::models`]) from the next turn on.
    fn set_model(&mut self, model: String, cx: &mut Context<Self>) {
        if self.live
            && let Some(line) = self.driver.model_line(&model)
        {
            self.write(line);
            // Another model may run at another level.
            self.ask_settings();
        }
        self.model_picked = Some(model);
        self.picked(cx);
    }

    /// Run at effort `level` from now on (and when started anew); None: the
    /// model's own, which one that runs goes back to once started anew.
    fn set_effort(&mut self, level: Option<String>, cx: &mut Context<Self>) {
        if self.live
            && let Some(line) = level.as_deref().and_then(|l| self.driver.effort_line(l))
        {
            self.write(line);
        }
        self.effort_picked = level;
        self.picked(cx);
    }

    /// Run in the fast mode from now on, or not.
    fn set_fast(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.live
            && let Some(line) = self.driver.fast_line(on)
        {
            self.write(line);
        }
        self.fast = on;
        self.picked(cx);
    }

    /// Turn Ultracode on or off from now on.
    fn set_ultracode(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.live
            && let Some(line) = self.driver.ultracode_line(on)
        {
            self.write(line);
        }
        self.ultracode = on;
        self.picked(cx);
    }

    /// The user picked something of what it runs at.
    fn picked(&mut self, cx: &mut Context<Self>) {
        self.driver.choose(self.model_picked.as_deref(), self.effort_picked.as_deref());
        self.sync_picker(cx);
        cx.notify();
    }

    /// The models to pick from: the agent's, else those it offered last.
    fn models(&self, cx: &App) -> Vec<tern_chat::Model> {
        if self.t.models.is_empty() { self.offered.read(cx).offer(&self.agent()).models } else { self.t.models.clone() }
    }

    /// The model in use.
    fn model(&self, cx: &App) -> Option<tern_chat::Model> {
        model_picker::in_use(&self.models(cx), self.model_picked.as_deref(), self.t.model.as_deref()).cloned()
    }

    /// The effort level it runs at: the one picked, else the agent's word, else the model's own.
    fn effort(&self, cx: &App) -> Option<String> {
        let m = self.model(cx)?;
        self.effort_picked.clone().or(m.default_effort).or_else(|| self.said_effort(cx)).filter(|e| m.efforts.contains(e))
    }

    /// The level the agent says it runs at; before it started, the one it
    /// ran at when last asked.
    fn said_effort(&self, cx: &App) -> Option<String> {
        match &self.settings {
            Some(s) => s.effort.clone(),
            None => self.offered.read(cx).offer(&self.agent()).effort,
        }
    }

    /// The permission modes to pick from: full access only when the agent
    /// was started in it, it can't be switched to.
    fn modes(&self) -> Vec<PermissionMode> {
        let full = (self.mode == PermissionMode::Bypass).then_some(PermissionMode::Bypass);
        PermissionMode::ALL.into_iter().chain(full).collect()
    }

    /// What the model picker shows of this chat.
    fn picker_shown(&self, cx: &App) -> model_picker::Shown {
        let agent = self.agent();
        let locked = !(self.is_draft() && self.movable);
        let mut agents = model_picker::chat_agents();
        if let Some(there) = self.offered.read(cx).installed() {
            agents.retain(|a| there.contains(a) || *a == agent);
        }
        model_picker::Shown {
            choice: model_picker::Choice {
                agent: Some(agent),
                model: self.model_picked.clone(),
                effort: self.effort_picked.clone(),
                fast: self.fast,
                ultracode: self.ultracode,
            },
            agents: agents.into_iter().map(Some).collect(),
            locked,
            running: self.t.model.clone(),
            running_effort: self.said_effort(cx),
            fast_blocked: self.fast_blocked.clone(),
            modes: self.driver.caps().permission_modes.then(|| (self.mode, self.modes())),
            open_in: None,
        }
    }

    fn sync_picker(&self, cx: &mut Context<Self>) {
        if let Some((picker, _)) = &self.picker {
            let shown = self.picker_shown(cx);
            picker.update(cx, |p, cx| p.show(shown, cx));
        }
    }

    /// Open the model picker, or close it when open.
    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return self.close_picker(window, cx);
        }
        // The press outside that closed it was on this button.
        if self.picker_shut.take().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        let shown = self.picker_shown(cx);
        if !self.live {
            let account = self.account.clone();
            let agents: Vec<AgentId> = shown.agents.iter().flatten().filter(|a| !shown.locked || **a == self.agent()).cloned().collect();
            self.offered.update(cx, |c, cx| {
                c.look_installed(cx);
                agents.iter().for_each(|a| c.ask(a, &account, cx));
            });
        }
        let picker = cx.new(|cx| ModelPicker::new(shown, window, cx));
        let sub = cx.subscribe_in(&picker, window, |this, _, ev: &PickerEvent, window, cx| this.on_picker(ev, window, cx));
        picker.focus_handle(cx).focus(window, cx);
        self.picker = Some((picker, sub));
        cx.notify();
    }

    /// Close the model picker; the keys go back to the message box.
    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_none() {
            return;
        }
        let focus = self.input.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    fn on_picker(&mut self, ev: &PickerEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            PickerEvent::Model { agent: Some(agent), model } if *agent == self.agent() => {
                if let Some(model) = model
                    && self.model(cx).is_none_or(|m| m.value != *model)
                {
                    self.set_model(model.clone(), cx);
                }
            },
            PickerEvent::Model { agent: Some(agent), model } => {
                if self.is_draft() && self.movable && !self.preparing {
                    cx.emit(ChatEvent::Draft(DraftAsk::Agent(agent.clone(), model.clone())));
                }
            },
            PickerEvent::Effort(level) => self.set_effort(level.clone(), cx),
            PickerEvent::Fast(on) => self.set_fast(*on, cx),
            PickerEvent::Ultracode(on) => self.set_ultracode(*on, cx),
            PickerEvent::Mode(mode) => self.set_mode(*mode, cx),
            PickerEvent::Close => self.close_picker(window, cx),
            // A chat is one already.
            PickerEvent::Model { agent: None, .. } | PickerEvent::OpenIn { .. } => {},
        }
    }

    /// Where the draft begins: the folder as it is, a new worktree of it, or
    /// the one worked in last.
    fn place_menu(b: Button, root: &std::path::Path, new_worktree: bool, me: &WeakEntity<Self>) -> AnyElement {
        let (root, me) = (root.to_owned(), me.clone());
        b.dropdown_caret(true)
            .dropdown_menu(move |m, window, cx| {
                let me = me.clone();
                let previous = crate::worktrees::previous(&root);
                let label = match &previous {
                    Some((_, Some(branch))) => format!("Previous worktree ({branch})"),
                    _ => "Previous worktree".to_owned(),
                };
                let scope = template::Scope::new("chat-place")
                    .var("new_worktree", new_worktree)
                    .var("in_worktree", tern_fs::worktree::linked(&root).is_some())
                    .var("has_previous", previous.is_some())
                    .var("previous", label);
                let items: template::MenuItems = Rc::new(move |name, _| {
                    if name == "previous" {
                        let (me, (path, _)) = (me.clone(), previous.clone()?);
                        return Some(Rc::new(move |_, _, cx| {
                            let _ = me.update(cx, |this, cx| {
                                if !this.preparing {
                                    this.new_worktree = false;
                                    cx.emit(ChatEvent::Draft(DraftAsk::Project(path.clone())));
                                }
                            });
                        }));
                    }
                    let (me, on) = (me.clone(), name == "worktree");
                    Some(Rc::new(move |_, _, cx| {
                        let _ = me.update(cx, |this, cx| {
                            if !this.preparing {
                                this.new_worktree = on;
                                cx.notify();
                            }
                        });
                    }))
                });
                template::menu("menu.chat_place", scope, m, items, window, cx)
            })
            .into_any_element()
    }

    /// The branch the draft's new worktree is made from.
    fn base_menu(b: Button, root: &std::path::Path, base: Option<String>, me: &WeakEntity<Self>) -> AnyElement {
        let (root, me) = (root.to_owned(), me.clone());
        b.dropdown_caret(true)
            .dropdown_menu(move |m, window, cx| {
                let now = tern_fs::worktree::branch_of(&root);
                let branches: Vec<String> = tern_fs::git_log::branches(&root).into_iter().take(MAX_BRANCHES).collect();
                let rows = branches
                    .iter()
                    .map(|b| template::Scope::default().var("label", b.as_str()).var("on", base.as_ref().or(now.as_ref()) == Some(b)))
                    .collect();
                let me = me.clone();
                let items: template::MenuItems = Rc::new(move |name, entry| {
                    let branch = branches.get(entry.filter(|_| name == "pick")?)?.clone();
                    let me = me.clone();
                    Some(Rc::new(move |_, _, cx| {
                        let _ = me.update(cx, |this, cx| {
                            if !this.preparing {
                                this.base = Some(branch.clone());
                                cx.notify();
                            }
                        });
                    }))
                });
                let scope = template::Scope::new("chat-base").list("branches", rows);
                template::menu("menu.chat_base", scope, m.scrollable(true), items, window, cx)
            })
            .into_any_element()
    }

    /// The model shown on its button: the one picked, else the one Claude
    /// says it runs, else (before its first turn) its default.
    fn model_label(&self, cx: &App) -> String {
        let name = match (self.model(cx), &self.model_picked) {
            (Some(m), _) => m.name,
            (None, Some(v)) => v.clone(),
            (None, None) => self.t.model.as_deref().map_or_else(|| crate::agents::agent_short_name(&self.agent()), model_name),
        };
        name.replace(" (recommended)", "")
    }

    /// The slash commands matching the typed text, when it is a command
    /// being typed (`/` and no space yet): those starting with it first.
    /// None hides the list.
    fn slash_matches(&self, cx: &App) -> Option<Vec<(String, String)>> {
        let text = self.input.read(cx).value();
        let query = text.strip_prefix('/')?;
        if query.contains(char::is_whitespace) || self.slash_dismissed.as_deref() == Some(text.as_ref()) {
            return None;
        }
        // Orca's own first, in place of the agent's of the same name.
        let own = OWN_COMMANDS.iter().filter(|c| c.listed && self.offers(c.name));
        let mut commands: Vec<(String, String)> = own.map(|c| (c.name.to_owned(), c.about.to_owned())).collect();
        let theirs = self.t.commands.iter().filter(|c| !OWN_COMMANDS.iter().any(|o| o.name == c.0 && self.offers(o.name)));
        commands.extend(theirs.cloned());
        Some(command_matches(&commands, query))
    }

    /// Whether this chat runs Orca's command `name` (see [`OWN_COMMANDS`]).
    fn offers(&self, name: &str) -> bool {
        let caps = self.driver.caps();
        match name {
            "resume" | "sessions" => tern_chat::sessions::lists_saved(self.driver.agent()),
            "model" | "effort" => caps.models,
            "plan" => caps.permission_modes,
            "fork" | "side" | "btw" => caps.rewind,
            "mcp" | "usage" | "new" => self.driver.agent() == tern_agent::CLAUDE,
            _ => false,
        }
    }

    /// Run Orca's command `name`, `rest` typed after it.
    fn run_own(&mut self, name: &str, rest: String, window: &mut Window, cx: &mut Context<Self>) {
        match name {
            "resume" | "sessions" => self.open_history(rest, window, cx),
            "model" => match self.models(cx).iter().find(|m| m.value.eq_ignore_ascii_case(&rest) || m.name.eq_ignore_ascii_case(&rest)) {
                Some(m) => {
                    let value = m.value.clone();
                    self.set_model(value, cx);
                },
                None if self.picker.is_none() => self.toggle_picker(window, cx),
                None => {},
            },
            "effort" => match self.model(cx).and_then(|m| m.efforts.into_iter().find(|l| l.eq_ignore_ascii_case(&rest))) {
                Some(level) => self.set_effort(Some(level), cx),
                None if self.picker.is_none() => self.toggle_picker(window, cx),
                None => {},
            },
            // Claude's own `/plan [task]`: plan mode, then the task if given.
            "plan" => {
                self.set_mode(PermissionMode::Plan, cx);
                if !rest.is_empty() {
                    self.input.update(cx, |i, cx| i.set_value(rest, window, cx));
                    self.send(false, window, cx);
                }
            },
            // A message after /fork has nowhere to go yet: dropping it would lose it.
            "fork" if !rest.is_empty() => {
                self.input.update(cx, |i, cx| i.set_value(format!("/fork {rest}"), window, cx));
                window.push_notification("Send /fork on its own, then write in the new chat.", cx);
            },
            "fork" => self.fork_out(None, window, cx),
            "side" | "btw" => self.fork_out(Some(rest).filter(|q| !q.is_empty()), window, cx),
            "mcp" => self.open_tray(TrayKind::Mcp, cx),
            "usage" => self.open_tray(TrayKind::Usage, cx),
            "new" => self.new_conversation(window, cx),
            _ => {},
        }
        cx.notify();
    }

    /// Fork this chat from its latest response into a new tab beside it,
    /// asking `question` there when given (`/side`, `/btw`); this one goes
    /// on as it is.
    fn fork_out(&mut self, question: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let point =
            saved_path(self.driver.agent(), &self.account, &self.root, &self.session).and_then(|saved| self.driver.fork_point(&saved));
        let Some((through, at)) = point else {
            window.push_notification("There is nothing to fork yet: the chat has no answer saved.", cx);
            return;
        };
        let fork = tern_chat::Fork { from: self.session.clone(), through: Some(through) };
        cx.emit(ChatEvent::Fork { fork, at, question });
    }

    /// Begin as a copy of another conversation (see [`Self::fork_out`]): its
    /// history shows, the agent starts on the copy, and `question` is sent.
    pub fn begin_fork(
        &mut self,
        fork: tern_chat::Fork,
        at: Option<u64>,
        question: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session = fork.from.clone();
        // Up to the cut (saved at `at`): what came after isn't in the copy.
        self.load_history(at.map(|ms| ms + 1));
        self.t.history = self.t.entries.len();
        self.t.busy = false;
        self.fork = Some(fork);
        cx.emit(ChatEvent::Title);
        if let Some(question) = question {
            self.input.update(cx, |i, cx| i.set_value(question, window, cx));
            self.send(false, window, cx);
        }
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    /// Read the conversations saved in this folder, then show them in
    /// Session History, searching for `query`.
    fn open_history(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.driver.agent().to_owned();
        let Some(config) = agent_config(&agent, &self.account) else {
            window.push_notification("There are no saved sessions to resume.", cx);
            return;
        };
        let root = self.root.clone();
        self._history = Some(cx.spawn_in(window, async move |this, cx| {
            let saved = cx.background_spawn(async move { tern_chat::sessions::saved(&agent, &config, &root) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this._history = None;
                this.show_history(saved, query, window, cx);
            });
        }));
    }

    /// Session History (Orca's `/resume`): the conversations saved in this
    /// folder, newest first, searchable; the one picked goes on in this tab.
    fn show_history(&mut self, saved: Vec<tern_chat::sessions::Saved>, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let me = cx.entity().downgrade();
        let current = self.session.clone();
        let saved = Rc::new(saved);
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |s, cx| s.set_query(query, window, cx));
        window.open_dialog(cx, {
            let state = state.clone();
            move |dialog, _, cx| {
                let (state, saved, current, me) = (state.clone(), saved.clone(), current.clone(), me.clone());
                dialog.w(crate::style::dialog_width(true, cx)).title("Session History").content(move |c, _, cx| {
                    let now = std::time::SystemTime::now();
                    let items = saved.iter().map(|s| {
                        let age = crate::agents::ago_label(now.duration_since(s.modified).unwrap_or_default());
                        let (title, on) = (s.title.clone(), s.id == current);
                        CommandItem::new().label(s.title.clone()).keywords([s.id.clone()]).child(move |_, cx| {
                            let scope = template::Scope::new("session").var("title", title.as_str()).var("age", age.as_str()).var("on", on);
                            template::render_plain("dialog.session_history.row", scope, cx)
                        })
                    });
                    let (saved, me) = (saved.clone(), me.clone());
                    let list = Command::new(&state)
                        .bordered(false)
                        .placeholder("Search sessions")
                        .items(items)
                        .empty(|_, _, cx| {
                            let scope = template::Scope::new("session").var("empty", "No saved sessions match.");
                            template::render_plain("dialog.session_history.empty", scope, cx)
                        })
                        .on_confirm(move |ix, window, cx| {
                            window.close_dialog(cx);
                            if let Some(s) = saved.get(ix.row) {
                                let id = s.id.clone();
                                let _ = me.update(cx, |this, cx| this.resume(id, window, cx));
                            }
                        });
                    c.child(template::render_plain("dialog.session_history", template::Scope::new("session").slot("list", list), cx))
                })
            }
        });
        state.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Ask the running agent `control` (starting it if it may start); false
    /// when it can't be asked.
    fn control(&mut self, control: tern_chat::Control, cx: &mut Context<Self>) -> bool {
        if !may_start_asked(self.driver.agent(), self.trusted) {
            return false;
        }
        self.start_asked(cx);
        let Some(line) = self.driver.control_line(&control) else { return false };
        self.write(line);
        true
    }

    /// Open the tray over the message box showing `kind`, asking the agent for it.
    fn open_tray(&mut self, kind: TrayKind, cx: &mut Context<Self>) {
        self.tray = Some(Tray::new(kind));
        self.ask_tray(cx);
    }

    /// Ask the agent again what the tray shows.
    fn ask_tray(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.tray.as_ref().map(|t| t.kind) else { return };
        let control = match kind {
            TrayKind::Mcp => tern_chat::Control::McpStatus,
            TrayKind::Usage => tern_chat::Control::Usage,
        };
        let asked = self.control(control, cx);
        if let Some(t) = self.tray.as_mut() {
            t.loading = asked;
            t.error = (!asked).then(|| "Trust this folder first: the agent starts once it is.".to_owned());
        }
        cx.notify();
    }

    /// The agent answered one of the chat's questions.
    fn on_reply(&mut self, reply: tern_chat::ControlReply, cx: &mut Context<Self>) {
        use tern_chat::{Control, ControlReply};
        let mut again = false;
        match reply {
            ControlReply::Settings(s) => {
                self.ultracode = s.ultracode;
                self.settings = Some(s);
                return;
            },
            ControlReply::Failed { control: Control::Settings, error } => return log::debug!("chat: no settings: {error}"),
            ControlReply::Title(Some(title)) => {
                if std::mem::take(&mut self.title_unsaved)
                    && let Some(line) = self.driver.control_line(&Control::Rename { title: title.clone() })
                {
                    self.write(line);
                }
                self.t.title = Some(title);
                if self.title_from_history() {
                    cx.emit(ChatEvent::Title);
                }
                return;
            },
            // Asked again as the next turn ends.
            ControlReply::Title(None) => return self.title_asked = false,
            ControlReply::Failed { control: Control::Title { .. } | Control::TitleFor { .. } | Control::Rename { .. }, error } => {
                log::debug!("chat: no title: {error}");
                return self.title_asked = false;
            },
            _ => {},
        }
        let Some(t) = self.tray.as_mut() else { return };
        match reply {
            ControlReply::Mcp(servers) if t.kind == TrayKind::Mcp => {
                let connecting = servers.iter().any(|s| s.status == tern_chat::McpStatus::Pending);
                t.servers = servers;
                t.loading = false;
                t.error = None;
                // Servers still connecting: look again shortly, as Orca's tray does.
                if connecting {
                    self._tray_poll = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = this.update(cx, |this, cx| {
                            if this.tray.as_ref().is_some_and(|t| t.kind == TrayKind::Mcp) {
                                this.ask_mcp_status();
                                cx.notify();
                            }
                        });
                    }));
                }
            },
            ControlReply::McpDone { server } => {
                t.pending.remove(&server);
                if t.callback.as_ref().is_some_and(|c| c.server == server) {
                    t.callback = None;
                }
                again = t.kind == TrayKind::Mcp;
            },
            ControlReply::McpSignIn { server, url, callback } => {
                t.pending.remove(&server);
                if callback {
                    t.callback = Some(Callback { server, input: None, _sub: None });
                } else {
                    again = true;
                }
                // Signing in belongs in the user's browser, where their accounts
                // are. The address is the MCP server's: only a web page opens,
                // never a file or another app's link.
                match url {
                    Some(url) if web_url(&url) => cx.open_url(&url),
                    Some(url) => log::warn!("chat: an MCP sign-in address isn't a web page: {url}"),
                    None => {},
                }
            },
            ControlReply::Usage(usage) if t.kind == TrayKind::Usage => {
                t.usage = Some(usage);
                t.loading = false;
                t.error = None;
            },
            ControlReply::Failed { control, error } => {
                match control {
                    Control::McpToggle { server, .. }
                    | Control::McpReconnect { server }
                    | Control::McpSignIn { server }
                    | Control::McpCallback { server, .. } => {
                        t.pending.remove(&server);
                    },
                    Control::McpStatus | Control::Usage => t.loading = false,
                    Control::Title { .. } | Control::TitleFor { .. } | Control::Rename { .. } | Control::Settings => {},
                }
                t.error = Some(error);
            },
            _ => {},
        }
        if again {
            self.ask_mcp_status();
        }
    }

    /// Read the MCP servers again, after an order on one.
    fn ask_mcp_status(&mut self) {
        if let Some(line) = self.driver.control_line(&tern_chat::Control::McpStatus) {
            self.write(line);
        }
    }

    /// Run `order` on the tray's MCP server `ix` (`toggle`, `reconnect`, `sign_in`).
    fn mcp_order(&mut self, ix: usize, order: &str, cx: &mut Context<Self>) {
        use tern_chat::{Control, McpStatus};
        let Some(server) = self.tray.as_ref().and_then(|t| t.servers.get(ix)).cloned() else { return };
        let name = server.name.clone();
        let control = match order {
            "toggle" => Control::McpToggle { server: name.clone(), enabled: server.status == McpStatus::Disabled },
            "reconnect" => Control::McpReconnect { server: name.clone() },
            _ => Control::McpSignIn { server: name.clone() },
        };
        if self.control(control, cx)
            && let Some(t) = self.tray.as_mut()
        {
            t.pending.insert(name);
            t.error = None;
        }
        cx.notify();
    }

    /// Finish the sign-in waiting in the tray with the address typed.
    fn mcp_callback_send(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.tray.as_ref().and_then(|t| t.callback.as_ref()) else { return };
        let url = c.input.as_ref().map(|i| i.read(cx).value().trim().to_owned()).unwrap_or_default();
        if url.is_empty() {
            return;
        }
        let server = c.server.clone();
        if self.control(tern_chat::Control::McpCallback { server: server.clone(), url }, cx)
            && let Some(t) = self.tray.as_mut()
        {
            t.pending.insert(server);
        }
        cx.notify();
    }

    /// Make the box of a sign-in waiting for its address, once there is a window.
    fn ensure_tray_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.tray.as_mut().and_then(|t| t.callback.as_mut()).filter(|c| c.input.is_none()) else { return };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Paste the address the browser ended on"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.mcp_callback_send(cx);
            }
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        c.input = Some(input);
        c._sub = Some(sub);
    }

    /// The tray's values (`chat.tray`), onto `scope`.
    fn tray_scope(&self, scope: template::Scope) -> template::Scope {
        use tern_chat::McpStatus;
        let Some(t) = &self.tray else { return scope.var("tray", false) };
        let mcp = t.kind == TrayKind::Mcp;
        let summary = if t.loading {
            "Reading…".to_owned()
        } else if mcp {
            let on = t.servers.iter().filter(|s| s.status == McpStatus::Connected).count();
            match t.servers.len() {
                0 => String::new(),
                n => format!("{n} server{} · {on} connected", if n == 1 { "" } else { "s" }),
            }
        } else {
            t.usage.as_ref().and_then(|u| u.plan.as_deref()).map(|p| format!("{} plan", capitalized(p))).unwrap_or_default()
        };
        let servers = t
            .servers
            .iter()
            .map(|s| {
                let pending = t.pending.contains(&s.name);
                let off = s.status == McpStatus::Disabled;
                let detail = match (&s.host, s.status) {
                    (Some(host), McpStatus::NeedsAuth | McpStatus::Pending) => format!("{} · {host}", s.status_line()),
                    _ => s.status_line(),
                };
                template::Scope::default()
                    .var("name", s.display_name())
                    .var("source", s.source_label())
                    .var("detail", detail)
                    .var("connected", s.status == McpStatus::Connected)
                    .var("warn", matches!(s.status, McpStatus::NeedsAuth | McpStatus::Pending))
                    .var("failed", s.status == McpStatus::Failed)
                    .var("can_sign_in", s.status == McpStatus::NeedsAuth)
                    .var("can_reconnect", matches!(s.status, McpStatus::Failed | McpStatus::Connected))
                    .var("pending", pending)
                    .var("toggle_label", if off { "Enable" } else { "Disable" })
                    .var(
                        "toggle_tip",
                        if off {
                            "Turn this server on for Claude in this folder"
                        } else {
                            "Turn this server off for Claude in this folder"
                        },
                    )
                    .var("callback", t.callback.as_ref().is_some_and(|c| c.server == s.name))
                    .slot_opt(
                        "mcp_callback",
                        t.callback
                            .as_ref()
                            .filter(|c| c.server == s.name)
                            .and_then(|c| c.input.as_ref())
                            .map(|i| Input::new(i).appearance(false).small()),
                    )
            })
            .collect();
        let now = SystemTime::now();
        let limits: Vec<template::Scope> =
            t.usage.iter().flat_map(|u| u.limits.iter()).map(|l| crate::usage_view::limit_scope(&panel_limit(l), now)).collect();
        let note = t.usage.as_ref().filter(|_| !mcp).map(|u| {
            let mut parts = Vec::new();
            if u.cost_usd > 0. {
                parts.push(format!("This chat: ${:.2}", u.cost_usd));
            }
            if u.lines_added + u.lines_removed > 0 {
                parts.push(format!("+{} −{} lines", u.lines_added, u.lines_removed));
            }
            if u.limits.is_empty() {
                parts.insert(0, "No plan limits to show (an API key has none).".to_owned());
            }
            parts.join(" · ")
        });
        scope
            .var("tray", true)
            .var("tray_mcp", mcp)
            .var("tray_usage", !mcp)
            .var("tray_title", if mcp { "MCP servers" } else { "Usage" })
            .var("tray_summary", summary)
            .var("tray_loading", t.loading)
            .var("tray_error", t.error.clone().unwrap_or_default())
            .var("mcp_any", !t.servers.is_empty())
            .list("mcp_servers", servers)
            .var("usage_any", !limits.is_empty())
            .list("usage_limits", limits)
            .var("usage_note", note.unwrap_or_default())
    }

    /// `/new`: a fresh conversation in this tab. A running agent clears its
    /// own (`/clear`); else the next message starts one.
    fn new_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.t.busy {
            window.push_notification("Wait for the turn to end, or stop it, before starting a new chat.", cx);
            return;
        }
        if self.live {
            self.dispatch("/clear".to_owned(), Vec::new(), cx);
            return;
        }
        self._events = None;
        self.close();
        self.fork = None;
        self.session = tern_chat::new_session_id();
        self.driver.reset();
        self.t = Transcript::default();
        self.forget_rows();
        self.title = self.untitled();
        self.title_asked = false;
        self.named = None;
        cx.emit(ChatEvent::Title);
        cx.emit(ChatEvent::Conversation);
        self.refresh(cx);
    }

    /// Go on with saved conversation `id` in this tab: what is shown now
    /// goes, its history shows, and the next message resumes it.
    fn resume(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.session {
            return;
        }
        if self.t.busy {
            window.push_notification("Wait for the turn to end, or stop it, before resuming another session.", cx);
            return;
        }
        // The agent of this conversation ends; nothing it says is shown now.
        self._events = None;
        self.close();
        self.fork = None;
        self.session = id;
        self.named = None;
        self.title_asked = false;
        self.title = self.untitled();
        self.load_history(None);
        cx.emit(ChatEvent::Title);
        cx.emit(ChatEvent::Conversation);
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    /// The files the `@word` the cursor ends matches, best first; None when
    /// the cursor ends none (or the list was dismissed for this text).
    fn mention_matches(&self, cx: &App) -> Option<Vec<String>> {
        let input = self.input.read(cx);
        let text = input.value();
        if self.mention_dismissed.as_deref() == Some(text.as_ref()) {
            return None;
        }
        let (query, _) = mention_at(&text, input.cursor())?;
        Some(mention_hits(&query, &self.files))
    }

    /// Read the workspace's files for `@` mentions, once one is typed.
    fn load_files(&mut self, cx: &mut Context<Self>) {
        if self._files.is_some() {
            return;
        }
        let input = self.input.read(cx);
        if mention_at(&input.value(), input.cursor()).is_none() {
            return;
        }
        let root = self.root.clone();
        self._files = Some(cx.spawn(async move |this, cx| {
            let files = cx
                .background_spawn(async move {
                    let files = tern_fs::search::files(&root, MENTION_FILES, &std::sync::atomic::AtomicBool::new(false));
                    let mut files: Vec<String> =
                        files.into_iter().map(|p| p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().replace('\\', "/")).collect();
                    files.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
                    files
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.files = Arc::new(files);
                cx.notify();
            });
        }));
    }

    /// Move the pick in the `@` mention list by `by`; false when it isn't shown.
    fn mention_step(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let Some(n) = self.mention_matches(cx).map(|m| m.len()).filter(|&n| n > 0) else { return false };
        self.mention = (self.mention as isize + by).rem_euclid(n as isize) as usize;
        cx.notify();
        true
    }

    /// Put the picked file in place of the `@word` (`@path `, quoted when
    /// it has a space); false when the list isn't shown or matches nothing.
    fn mention_complete(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(matches) = self.mention_matches(cx).filter(|m| !m.is_empty()) else { return false };
        let pick = at.unwrap_or(self.mention).min(matches.len() - 1);
        let input = self.input.read(cx);
        let text = input.value().to_string();
        let Some((_, range)) = mention_at(&text, input.cursor()) else { return false };
        let path = &matches[pick];
        let mention = if path.contains(' ') { format!("@\"{path}\" ") } else { format!("@{path} ") };
        let before = format!("{}{mention}", &text[..range.start]);
        let line = before.matches('\n').count() as u32;
        let col = before.rsplit('\n').next().map_or(0, str::len) as u32;
        let next = format!("{before}{}", &text[range.end..]);
        self.input.update(cx, |i, cx| {
            i.set_value(next, window, cx);
            i.set_cursor_position(Position::new(line, col), window, cx);
            i.focus(window, cx);
        });
        self.mention = 0;
        cx.notify();
        true
    }

    /// Move the pick in the slash command list by `by`; false when it isn't shown.
    fn slash_step(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let Some(n) = self.slash_matches(cx).map(|m| m.len()).filter(|&n| n > 0) else { return false };
        self.slash = (self.slash as isize + by).rem_euclid(n as isize) as usize;
        cx.notify();
        true
    }

    /// Put the picked slash command in the message box; false when the list
    /// isn't shown. `send` sends it instead when it is typed out already.
    fn slash_complete(&mut self, send: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(matches) = self.slash_matches(cx) else { return false };
        let Some((name, _)) = matches.get(self.slash.min(matches.len().saturating_sub(1))) else { return false };
        let text = format!("/{name}");
        if send && self.input.read(cx).value().as_ref() == text {
            return false;
        }
        let text = format!("{text} ");
        let end = text.len() as u32;
        self.input.update(cx, |i, cx| {
            i.set_value(text, window, cx);
            i.set_cursor_position(Position::new(0, end), window, cx);
        });
        self.slash = 0;
        cx.notify();
        true
    }

    /// The agent's guess at the user's next message, while the empty message
    /// box offers it (T3 Code's rule: where its placeholder would show).
    fn suggestion(&self, cx: &App) -> Option<&str> {
        let free = !self.t.busy && !self.preparing && self.queue.is_empty() && self.attachments.is_empty() && self.prompt().is_none();
        self.t.suggestion.as_deref().filter(|_| free && self.input.read(cx).value().is_empty())
    }

    /// Put the suggested prompt in the message box, to edit or send. False
    /// when none is offered.
    fn take_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.suggestion(cx).map(str::to_owned) else { return false };
        let line = text.matches('\n').count() as u32;
        let col = text.rsplit('\n').next().map_or(0, str::len) as u32;
        self.input.update(cx, |i, cx| {
            i.set_value(text, window, cx);
            i.set_cursor_position(Position::new(line, col), window, cx);
            i.focus(window, cx);
        });
        cx.notify();
        true
    }

    /// The same for a key: only one pressed in the message box, not in
    /// another box of the chat (find, an answer).
    fn take_suggestion_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.input.focus_handle(cx).is_focused(window) && self.take_suggestion(window, cx)
    }

    /// Escape in the message box: the suggestion goes, until the next one.
    fn drop_suggestion(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if !self.input.focus_handle(cx).is_focused(window) || self.suggestion(cx).is_none() {
            return false;
        }
        self.t.suggestion = None;
        cx.notify();
        true
    }

    /// The prompts sent in this chat, newest first, a prompt sent twice in a
    /// row once: what ↑ in an empty message box brings back.
    fn sent_prompts(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in self.t.entries.iter().rev() {
            if let Entry::User { text, .. } = e
                && !text.trim().is_empty()
                && out.last() != Some(text)
            {
                out.push(text.clone());
            }
        }
        out
    }

    /// Bring back an older (↑) or newer (↓) sent prompt into the message box,
    /// when it is empty or holds the one brought back; false when it isn't
    /// the box's to move (the key moves its cursor then).
    fn recall_step(&mut self, older: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = self.input.read(cx).value().to_string();
        let at = match &self.recalled {
            Some((i, t)) if *t == text => Some(*i),
            _ if text.is_empty() && older => None,
            _ => return false,
        };
        let next = match (at, older) {
            (None, true) => 0,
            (Some(i), true) => i + 1,
            // Past the newest: the box is empty again.
            (Some(0), false) => {
                self.recalled = None;
                self.input.update(cx, |i, cx| i.set_value("", window, cx));
                return true;
            },
            (Some(i), false) => i - 1,
            (None, false) => return false,
        };
        let Some(prompt) = self.sent_prompts().into_iter().nth(next) else { return at.is_some() };
        let line = prompt.matches('\n').count() as u32;
        let col = prompt.rsplit('\n').next().map_or(0, str::len) as u32;
        self.recalled = Some((next, prompt.clone()));
        self.input.update(cx, |i, cx| {
            i.set_value(prompt, window, cx);
            i.set_cursor_position(Position::new(line, col), window, cx);
        });
        cx.notify();
        true
    }

    fn answer(&mut self, ix: usize, answer: Answer, cx: &mut Context<Self>) {
        let Some(Entry::Ask(ask)) = self.t.entries.get(ix).cloned() else { return };
        // Claude stays in Plan after an approved plan until told: it goes back
        // to the mode it built in, told before the approval so it builds in it.
        let approved = matches!(answer, Answer::Allow | Answer::AllowSession | Answer::Answered(_));
        if ask.tool_name == "ExitPlanMode" && approved && self.mode == PermissionMode::Plan {
            let mode = self.build_mode;
            self.mode = mode;
            self.mode_picked = true;
            if let Some(line) = self.driver.mode_line(mode) {
                self.write(line);
            }
        }
        if let Some(line) = self.driver.answer_line(&ask, &answer) {
            self.write(line);
        }
        self.t.set_answer(&ask.request_id, answer);
        self.picks.retain(|p| p.0 != ix);
        self.refresh(cx);
    }

    /// The request waiting for the user, by entry: it shows in the message
    /// box's place while the agent runs.
    fn prompt(&self) -> Option<usize> {
        if !self.live {
            return None;
        }
        self.t.entries.iter().position(|e| matches!(e, Entry::Ask(a) if a.answer.is_none()))
    }

    /// The open request when it is a question card: its entry and request.
    fn question(&self) -> Option<(usize, &Ask)> {
        let ix = self.prompt()?;
        match self.t.entries.get(ix) {
            Some(Entry::Ask(a)) if a.tool_name == "AskUserQuestion" => Some((ix, a)),
            _ => None,
        }
    }

    /// Start each request afresh, and take the keys to it (and back to the
    /// message box once it is answered) when they were in the chat.
    fn sync_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ask = self.prompt().and_then(|ix| match self.t.entries.get(ix) {
            Some(Entry::Ask(a)) => Some(a.clone()),
            _ => None,
        });
        let id = ask.as_ref().map(|a| a.request_id.clone());
        if id == self.prompt_for {
            return;
        }
        let ours = [self.input.focus_handle(cx), self.reply.focus_handle(cx), self.answer_box.focus_handle(cx), self.card_focus.clone()];
        let in_chat = window.focused(cx).is_none_or(|f| ours.contains(&f));
        self.prompt_for = id;
        self.q_step = 0;
        self.q_typed.clear();
        self.q_folded = false;
        self._advance = None;
        let short = crate::agents::agent_short_name(&self.agent());
        let placeholder = match ask {
            Some(a) if a.tool_name == "ExitPlanMode" => format!("Or tell {short} what to change…"),
            _ => format!("Or tell {short} what to do instead…"),
        };
        self.reply.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.set_placeholder(placeholder, window, cx);
        });
        self.answer_box.update(cx, |i, cx| i.set_value("", window, cx));
        if in_chat {
            self.focus_handle(cx).focus(window, cx);
        }
    }

    /// Deny the open request with the words typed on it: Claude takes them
    /// with the denial; another agent's go back in the message box.
    fn deny_with_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.prompt() else { return };
        let words = self.reply.read(cx).value().trim().to_owned();
        if words.is_empty() {
            return;
        }
        self.reply.update(cx, |i, cx| i.set_value("", window, cx));
        if self.driver.agent() == tern_agent::CLAUDE {
            self.answer(ix, Answer::DenyWith(words), cx);
        } else {
            self.answer(ix, Answer::Deny, cx);
            self.input.update(cx, |i, cx| i.set_value(words, window, cx));
        }
    }

    /// Cancel the open request: denied, and the turn stopped.
    fn cancel_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.prompt() else { return };
        self.answer(ix, Answer::Deny, cx);
        if self.t.busy && self.driver.caps().interrupt {
            self.stop(cx);
        }
    }

    /// Escape over the open request: clears the words typed on it, else
    /// cancels it; a question folds to a line. False when none shows.
    fn prompt_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.prompt().is_none() {
            return false;
        }
        if self.question().is_some() {
            self.q_fold(true, window, cx);
        } else if !self.reply.read(cx).value().is_empty() {
            self.reply.update(cx, |i, cx| i.set_value("", window, cx));
        } else {
            self.cancel_prompt(cx);
        }
        true
    }

    /// Question `q` of card `ix` has an answer: an option, or words typed.
    fn q_answered(&self, ix: usize, q: usize) -> bool {
        self.picks.iter().any(|p| p.0 == ix && p.1 == q && (p.2 != TYPED || self.q_typed.get(&q).is_some_and(|t| !t.trim().is_empty())))
    }

    /// Pick option `label` of the question shown: one that takes a single
    /// answer moves on a moment later (picking it again takes it back).
    fn q_pick(&mut self, label: String, window: &mut Window, cx: &mut Context<Self>) {
        let q = self.q_step;
        let Some((ix, multi)) = self.question().map(|(ix, a)| (ix, a.questions().get(q).is_some_and(|q| q.3))) else { return };
        let had = self.picks.iter().any(|p| p.0 == ix && p.1 == q && p.2 == label);
        if multi {
            self.picks.retain(|p| !(p.0 == ix && p.1 == q && p.2 == label));
        } else {
            self.picks.retain(|p| !(p.0 == ix && p.1 == q));
        }
        if !had {
            self.picks.push((ix, q, label));
        }
        self._advance = (!multi && !had).then(|| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let _ = this.update_in(cx, |this, window, cx| this.q_advance(window, cx));
            })
        });
        cx.notify();
    }

    /// On from the question shown: to the next, or from the last the answers
    /// go (the questions are dismissed when none has one).
    fn q_advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._advance = None;
        self.q_typed_changed(cx);
        let Some((ix, total)) = self.question().map(|(ix, a)| (ix, a.questions().len())) else { return };
        if self.q_step + 1 < total {
            self.q_go(self.q_step + 1, window, cx);
            return;
        }
        match self.question_answers(ix) {
            Some(answers) => self.answer(ix, Answer::Answered(answers), cx),
            None => self.answer(ix, Answer::Deny, cx),
        }
    }

    /// Enter on the card or its answer box: on, once the question has an answer.
    fn q_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.q_typed_changed(cx);
        if self.question().is_some_and(|(ix, _)| self.q_answered(ix, self.q_step)) {
            self.q_advance(window, cx);
        }
    }

    /// Show question `step` of the card, with the words typed for it.
    fn q_go(&mut self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(total) = self.question().map(|(_, a)| a.questions().len()) else { return };
        self._advance = None;
        self.q_step = step.min(total.saturating_sub(1));
        let text = self.q_typed.get(&self.q_step).cloned().unwrap_or_default();
        self.answer_box.update(cx, |i, cx| i.set_value(text, window, cx));
        cx.notify();
    }

    /// Fold the question card to a line (or open it again), keeping the keys on it.
    fn q_fold(&mut self, fold: bool, window: &mut Window, cx: &mut Context<Self>) {
        self._advance = None;
        self.q_folded = fold;
        self.card_focus.focus(window, cx);
        cx.notify();
    }

    /// The answer box changed: words typed answer the question shown
    /// (instead of its option, when it takes one).
    fn q_typed_changed(&mut self, cx: &mut Context<Self>) {
        let q = self.q_step;
        let Some((ix, multi)) = self.question().map(|(ix, a)| (ix, a.questions().get(q).is_some_and(|q| q.3))) else { return };
        let text = self.answer_box.read(cx).value().to_string();
        // Put back by `q_go`, not typed.
        if self.q_typed.get(&q).map_or(text.is_empty(), |t| *t == text) {
            return;
        }
        self._advance = None;
        self.q_typed.insert(q, text.clone());
        if text.trim().is_empty() {
            self.picks.retain(|p| !(p.0 == ix && p.1 == q && p.2 == TYPED));
        } else if !self.picks.iter().any(|p| p.0 == ix && p.1 == q && p.2 == TYPED) {
            if !multi {
                self.picks.retain(|p| !(p.0 == ix && p.1 == q));
            }
            self.picks.push((ix, q, TYPED.to_owned()));
        }
        cx.notify();
    }

    /// The question card's keys, when its answer box hasn't them: a digit
    /// picks that option, ←/→ step through the questions, Enter goes on.
    fn q_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if self.answer_box.focus_handle(cx).is_focused(window) || k.modifiers.modified() || e.is_held {
            return;
        }
        let Some((ix, labels)) =
            self.question().map(|(ix, a)| (ix, a.questions().get(self.q_step).map(|q| q.2.clone()).unwrap_or_default()))
        else {
            return;
        };
        match k.key.as_str() {
            "left" if self.q_step > 0 => self.q_go(self.q_step - 1, window, cx),
            "right" => self.q_go(self.q_step + 1, window, cx),
            "enter" if self.q_answered(ix, self.q_step) => self.q_advance(window, cx),
            "escape" => self.q_fold(true, window, cx),
            d => match d.parse::<usize>().ok().filter(|n| (1..=9).contains(n)).and_then(|n| labels.get(n - 1)) {
                Some(label) => self.q_pick(label.clone(), window, cx),
                None => return,
            },
        }
        cx.stop_propagation();
    }

    /// Card `ix`'s answers, by question, for those that have one: a
    /// question that takes several gets a list. None when none has one.
    fn question_answers(&self, ix: usize) -> Option<Value> {
        let Some(Entry::Ask(ask)) = self.t.entries.get(ix) else { return None };
        let mut answers = serde_json::Map::new();
        for (qi, (text, header, labels, multi)) in ask.questions().into_iter().enumerate() {
            let has = |l: &str| self.picks.iter().any(|p| p.0 == ix && p.1 == qi && p.2 == l);
            let mut picked: Vec<String> = labels.into_iter().filter(|l| has(l)).collect();
            if has(TYPED) {
                picked.extend(self.q_typed.get(&qi).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()));
            }
            let Some(first) = picked.first().cloned() else { continue };
            let key = if text.is_empty() { header } else { text };
            answers.insert(key, if multi { json!(picked) } else { json!(first) });
        }
        (!answers.is_empty()).then_some(Value::Object(answers))
    }

    fn toggle(&mut self, what: Open, cx: &mut Context<Self>) {
        if !self.open.remove(&what) {
            self.open.insert(what);
        }
        self.refresh_held(cx);
    }

    /// [`Self::refresh`] for a row the user opened or closed: the rows on
    /// screen above it stay put, so it keeps its place and grows downward.
    fn refresh_held(&mut self, cx: &mut Context<Self>) {
        let top = self.scroller.read(cx).visible_top();
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.hold(top, cx));
    }

    /// Lay the timeline out again; rows from the first that changed on are
    /// measured again.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.update_thumbs();
        let rows = self.build();
        self.update_texts(&rows, cx);
        self.update_diffs(&rows, cx);
        self.update_outputs(&rows);
        let gaps = row_gaps(&rows);
        let sigs: Vec<u64> = rows.iter().zip(&gaps).map(|(r, g)| self.sig(r, *g)).collect();
        let (redrawn, replaced, new) = row_changes(&self.rows, &self.sigs, &rows, &sigs);
        self.rows = rows;
        self.gaps = gaps;
        self.sigs = sigs;
        if !redrawn.is_empty() {
            self.scroller.update(cx, |s, cx| s.remeasure_items(redrawn, cx));
        }
        if !replaced.is_empty() || new > 0 {
            self.scroller.update(cx, |s, cx| s.splice(replaced, new, cx));
        }
        self.update_status(cx);
        cx.notify();
    }

    /// Keep a text view for each reply `rows` show, given its latest text.
    fn update_texts(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        for row in rows {
            let Row::Text { ix, .. } = row else { continue };
            let Some(Entry::Text { text, .. }) = self.t.entries.get(*ix) else { continue };
            match self.texts.get_mut(ix) {
                Some((_, had)) if had == text => {},
                Some((state, had)) => {
                    // Streamed text grows at its end; anything else is new text.
                    match text.strip_prefix(had.as_str()) {
                        Some(more) => state.update(cx, |s, cx| s.push_str(more, cx)),
                        None => state.update(cx, |s, cx| s.set_text(text, cx)),
                    }
                    *had = text.clone();
                },
                None => {
                    let state = cx.new(|cx| TextViewState::markdown(text, cx).selectable(true));
                    self.texts.insert(*ix, (state, text.clone()));
                },
            }
        }
        if self.find.is_some() {
            self.find_matches(false, cx);
        }
    }

    /// Open find in chat, or give its box the keys again.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &self.find {
            find.input.update(cx, |i, cx| {
                i.focus(window, cx);
                i.select_all(window, cx);
            });
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in chat"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => this.find_matches(true, cx),
            InputEvent::PressEnter { shift, .. } => this.find_step(if *shift { -1 } else { 1 }, cx),
            _ => {},
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.find = Some(Find { input, _sub: sub, hits: Vec::new(), at: 0, query: String::new() });
        cx.notify();
    }

    /// Open find on `text`.
    pub fn find_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(window, cx);
        if let Some(find) = &self.find {
            find.input.clone().update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
            self.find_matches(true, cx);
        }
    }

    /// Both sides' messages, for the agents panel's Search: whether the user's, and the text.
    pub fn messages(&self) -> impl DoubleEndedIterator<Item = (bool, &String)> {
        self.t.entries.iter().filter_map(|e| match e {
            Entry::User { text, .. } => Some((true, text)),
            Entry::Text { text, .. } => Some((false, text)),
            _ => None,
        })
    }

    /// Changes when [`Self::messages`] do: how many entries there are, and
    /// how long the last message is.
    pub fn messages_stamp(&self) -> (u64, u64) {
        (self.t.entries.len() as u64, self.messages().next_back().map_or(0, |(_, t)| t.len() as u64))
    }

    /// Close find: its marks go, the keys go back to the message box.
    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_none() {
            return;
        }
        for (state, _) in self.texts.values() {
            state.update(cx, |s, cx| s.clear_range_highlights(cx));
        }
        self.input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    /// Find what the box holds in the replies and the user's messages, in
    /// order; `fresh` (the query changed) goes to the latest match, else the
    /// current one stays where it was.
    fn find_matches(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let Some(find) = &self.find else { return };
        let query = find.input.read(cx).value().to_string();
        let mut hits = Vec::new();
        if !query.is_empty() {
            for row in &self.rows {
                match row {
                    Row::Text { ix, .. } => {
                        if let Some((state, _)) = self.texts.get(ix) {
                            let text = state.read(cx).rendered_text();
                            hits.extend(find_in(text.as_str(), &query).into_iter().map(|r| Hit { entry: *ix, range: Some(r) }));
                        }
                    },
                    Row::User(ix) => {
                        if let Some(Entry::User { text, .. }) = self.t.entries.get(*ix)
                            && !find_in(text, &query).is_empty()
                        {
                            hits.push(Hit { entry: *ix, range: None });
                        }
                    },
                    _ => {},
                }
            }
        }
        let Some(find) = &mut self.find else { return };
        if fresh && find.query == query {
            return;
        }
        find.query = query;
        let kept = (!fresh).then(|| find.hits.get(find.at).cloned()).flatten();
        find.at = match kept.and_then(|k| hits.iter().position(|h| *h == k)) {
            Some(at) => at,
            None => hits.len().saturating_sub(1),
        };
        let moved = fresh || find.hits.is_empty() != hits.is_empty();
        find.hits = hits;
        self.find_show(moved, cx);
    }

    /// Go to the next (1) or previous (-1) match, round.
    fn find_step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let n = find.hits.len();
        if n == 0 {
            return;
        }
        find.at = (find.at as isize + by).rem_euclid(n as isize) as usize;
        self.find_show(true, cx);
    }

    /// Mark the matches in the replies (the current one stronger), and, when
    /// `reveal`, scroll the current one into view.
    fn find_show(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let Some(find) = &self.find else { return };
        let look = crate::style::el("chat.find", cx);
        let (all, current) = (look.color("match_background"), look.color("current_background"));
        let now = find.hits.get(find.at).cloned();
        let mut marks: HashMap<usize, Vec<RangeHighlight>> = HashMap::new();
        for h in &find.hits {
            if let Some(r) = &h.range {
                let bg = if Some(h) == now.as_ref() { current } else { all };
                marks.entry(h.entry).or_default().push(RangeHighlight::new(r.clone(), bg));
            }
        }
        for (ix, (state, _)) in &self.texts {
            let mine = marks.remove(ix);
            state.update(cx, |s, cx| match mine {
                Some(m) => {
                    let _ = s.set_range_highlights(m, cx);
                },
                None => s.clear_range_highlights(cx),
            });
        }
        if reveal && let Some(hit) = now {
            let row = self.rows.iter().position(|r| matches!(r, Row::Text { ix, .. } | Row::User(ix) if *ix == hit.entry));
            if let Some(row) = row {
                self.scroller.update(cx, |s, cx| {
                    s.scroll_to_item(row, cx);
                });
            }
            if let (Some(r), Some((state, _))) = (hit.range, self.texts.get(&hit.entry)) {
                state.update(cx, |s, cx| {
                    let _ = s.reveal_range(r, cx);
                });
            }
        }
        cx.notify();
    }

    /// The user's message at `entry` is the current find match.
    fn found_message(&self, entry: usize) -> bool {
        self.find.as_ref().and_then(|f| f.hits.get(f.at)).is_some_and(|h| h.entry == entry && h.range.is_none())
    }

    /// What a row's `images` list holds: a thumbnail each.
    fn thumbs_of(&self, images: &[UserImage], name: &str, me: &WeakEntity<Self>) -> Vec<template::Scope> {
        let shown = |(_, image): &(Arc<[u8]>, Arc<Image>)| Shown { image: image.clone(), name: name.to_owned().into() };
        let images: Rc<Vec<Shown>> = Rc::new(images.iter().filter_map(|i| self.thumbs.get(&thumb_key(i))).map(shown).collect());
        (0..images.len()).map(|at| template::Scope::default().slot("thumb", thumb(&images, at, me))).collect()
    }

    /// Keep an image to draw for each one sent or a tool gave, and only those.
    fn update_thumbs(&mut self) {
        let sent: Vec<&UserImage> = self
            .t
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::User { images, .. } => Some(images),
                Entry::Tool(t) => Some(&t.images),
                _ => None,
            })
            .flatten()
            .collect();
        if sent.len() == self.thumbs.len() && sent.iter().all(|i| self.thumbs.contains_key(&thumb_key(i))) {
            return;
        }
        let mut thumbs = HashMap::new();
        for i in sent {
            let key = thumb_key(i);
            let image = self.thumbs.remove(&key).unwrap_or_else(|| {
                let format = ImageFormat::from_mime_type(&i.media_type).unwrap_or(ImageFormat::Png);
                (i.bytes.clone(), Arc::new(Image::from_bytes(format, i.bytes.to_vec())))
            });
            thumbs.insert(key, image);
        }
        self.thumbs = thumbs;
    }

    /// Keep a diff for each of `rows` that shows one: an opened file change,
    /// a request to make one.
    fn update_diffs(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let mut want: HashMap<usize, (String, String, bool)> = HashMap::new();
        if let Some(ix) = self.prompt()
            && let Some(Entry::Ask(a)) = self.t.entries.get(ix)
            && let Some(patch) = summary::patch(&tool_for(a))
        {
            let path = a.input.get("file_path").and_then(Value::as_str).unwrap_or_default().to_owned();
            want.insert(ix, (patch, path, false));
        }
        for row in rows {
            let (ix, tool) = match row {
                Row::Line(ix) if self.open.contains(&Open::Tool(*ix)) => match self.t.entries.get(*ix) {
                    Some(Entry::Tool(t)) => (*ix, t.clone()),
                    _ => continue,
                },
                Row::Diff(body) => {
                    for (n, file) in self.turn_files(self.turn_range(*body)).iter().enumerate() {
                        if !self.open.contains(&Open::DiffFile(*body, n)) {
                            continue;
                        }
                        for &ix in &file.edits {
                            if let Some(Entry::Tool(t)) = self.t.entries.get(ix)
                                && let Some(patch) = summary::patch(t)
                            {
                                want.insert(ix, (patch, file.path.clone(), t.patch.is_some()));
                            }
                        }
                    }
                    continue;
                },
                _ => continue,
            };
            if let Some(patch) = summary::patch(&tool) {
                let path = tool.input.get("file_path").and_then(Value::as_str).unwrap_or_default().to_owned();
                want.insert(ix, (patch, path, tool.patch.is_some()));
            }
        }
        self.diffs.retain(|ix, _| want.contains_key(ix));
        for (ix, (patch, path, numbered)) in want {
            if self.diffs.get(&ix).is_some_and(|d| d.patch == patch) {
                continue;
            }
            let lang = crate::diff_pane::language_for(std::path::Path::new(&path));
            let files: Vec<DiffFile> =
                DiffFile::parse(&patch).unwrap_or_default().into_iter().map(|f| f.with_language(lang.clone())).collect();
            if files.is_empty() {
                self.diffs.remove(&ix);
                continue;
            }
            let body: Vec<&str> = patch.lines().skip_while(|l| !l.starts_with("@@")).collect();
            let hunks = body.iter().filter(|l| l.starts_with("@@")).count();
            let lines = body.iter().filter(|l| l.starts_with([' ', '+', '-']) || l.is_empty()).count();
            let (state, changed) = match self.diffs.remove(&ix) {
                Some(d) => {
                    d.state.update(cx, |s, cx| s.set_files(files, cx));
                    (d.state, d._changed)
                },
                None => {
                    let state = cx.new(|cx| DiffState::new(files, cx));
                    let changed = cx.observe(&state, |_, _, cx| cx.notify());
                    (state, changed)
                },
            };
            self.diffs.insert(ix, ShownDiff { patch, state, lines, hunks, numbered, _changed: changed });
        }
    }

    /// Keep the output of each tool call `rows` show opened, fed what it
    /// printed since.
    fn update_outputs(&mut self, rows: &[Row]) {
        let open: HashSet<usize> = rows
            .iter()
            .filter_map(|r| if let Row::Line(ix) = r { Some(*ix) } else { None })
            .filter(|ix| self.open.contains(&Open::Tool(*ix)))
            .collect();
        self.outputs.retain(|ix, _| open.contains(ix));
        for ix in open {
            let Some(Entry::Tool(tool)) = self.t.entries.get(ix) else { continue };
            let mut held = self.outputs.remove(&ix);
            chat_output::update(&mut held, tool);
            if let Some(o) = held {
                self.outputs.insert(ix, o);
            }
        }
    }

    /// Read the output files of Claude's running commands while there are
    /// any: what they print shows as it comes.
    fn watch_tasks(&mut self, cx: &mut Context<Self>) {
        let running: HashMap<&str, &(String, String)> = self
            .t
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Tool(t) if !t.done() => t.task.as_ref().map(|task| (t.id.as_str(), task)),
                _ => None,
            })
            .collect();
        self.tails.retain(|id, _| running.contains_key(id.as_str()));
        let root = || tern_chat::claude::task_tail::task_output_root(|k| std::env::var(k).ok(), &self.root);
        for (id, (session, task)) in running {
            if !self.tails.contains_key(id)
                && let Some(root) = root()
            {
                self.tails.insert(id.to_owned(), TaskTail::new(root, session, task));
            }
        }
        if self.tails.is_empty() || self._tailer.is_some() {
            return;
        }
        self._tailer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TAIL_EVERY).await;
                let Ok(tails) = this.update(cx, |v, _| std::mem::take(&mut v.tails)) else { break };
                if tails.is_empty() {
                    let _ = this.update(cx, |v, _| v._tailer = None);
                    break;
                }
                let (tails, read) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut tails = tails;
                        let read: Vec<(String, Vec<u8>)> = tails
                            .iter_mut()
                            .filter_map(|(id, tail)| tail.read().ok().filter(|b| !b.is_empty()).map(|b| (id.clone(), b)))
                            .collect();
                        tails.retain(|_, tail| !tail.gave_up());
                        (tails, read)
                    })
                    .await;
                let gone = this.update(cx, |v, cx| {
                    // Calls that ended meanwhile are left out.
                    for (id, tail) in tails {
                        if v.t.entries.iter().any(|e| matches!(e, Entry::Tool(t) if t.id == id && !t.done())) {
                            v.tails.insert(id, tail);
                        }
                    }
                    let mut more = false;
                    for (id, bytes) in read {
                        if let Some(Entry::Tool(t)) =
                            v.t.entries.iter_mut().find(|e| matches!(e, Entry::Tool(t) if t.id == id && !t.done()))
                        {
                            t.push_output(&bytes);
                            more = true;
                        }
                    }
                    if more {
                        v.refresh(cx);
                    }
                });
                if gone.is_err() {
                    break;
                }
            }
        }));
    }

    /// Diff `ix`'s element and its height where 1rem is `rem`, if it has one.
    fn diff_view(&self, ix: usize, rem: Pixels, cx: &App) -> Option<(Diff, f64)> {
        let d = self.diffs.get(&ix)?;
        let el = crate::style::el("chat.diff", cx);
        // As the diff draws them: its code font is the mono size scaled by
        // the rem it is in over 16, a line 1.6 of
        // that, the line between hunks a quarter rem (a `Simple`
        // separator); and a border around.
        let rem = f32::from(rem);
        let row = rem * f32::from(cx.theme().mono_font_size) / 16. * 1.6;
        let lines = d.lines.min(el.num("max_rows").max(1.) as usize);
        let height = f64::from(lines as f32 * row + d.hunks as f32 * rem / 4. + 2.);
        let diff = crate::diff_pane::styled(Diff::new(&d.state), cx)
            .line_number(d.numbered)
            .header_visible(false)
            .hunk_separator(DiffHunkSeparator::Simple);
        Some((diff, height))
    }

    /// What a row looks like (and the space under it), as a number that
    /// changes when it does.
    fn sig(&self, row: &Row, gap: f32) -> u64 {
        let mut h = DefaultHasher::new();
        format!("{row:?}").hash(&mut h);
        gap.to_bits().hash(&mut h);
        let e = |ix: usize| self.t.entries.get(ix);
        let tool = |ix: usize, h: &mut DefaultHasher| {
            if let Some(Entry::Tool(t)) = e(ix) {
                (
                    t.done(),
                    t.error,
                    t.input.to_string().len(),
                    t.result.as_ref().map(String::len),
                    self.open.contains(&Open::Tool(ix)).then_some(t.streamed),
                )
                    .hash(h);
            }
        };
        match row {
            Row::User(ix)
            | Row::Text { ix, .. }
            | Row::Reasoning { ix, .. }
            | Row::Receipt(ix)
            | Row::Elicit(ix)
            | Row::Notice(ix)
            | Row::Raw(ix)
            | Row::Tasks(ix)
            | Row::Ended(ix) => {
                format!("{:?}", e(*ix)).hash(&mut h);
                if matches!(row, Row::Text { .. } | Row::User(_)) {
                    self.copied.hash(&mut h);
                    let mut wraps: Vec<usize> = self.wraps.iter().filter(|(a, _)| a == ix).map(|(_, b)| *b).collect();
                    wraps.sort_unstable();
                    wraps.hash(&mut h);
                }
            },
            Row::Line(ix) => {
                tool(*ix, &mut h);
                self.copied.hash(&mut h);
            },
            Row::Diff(body) => {
                for (n, file) in self.turn_files(self.turn_range(*body)).iter().enumerate() {
                    (&file.path, file.added, file.removed, self.open.contains(&Open::DiffFile(*body, n))).hash(&mut h);
                    for ix in &file.edits {
                        self.diffs.get(ix).map(|d| d.lines).hash(&mut h);
                    }
                }
                self.open.contains(&Open::DiffAll(*body)).hash(&mut h);
            },
            Row::Run(ixs) => {
                self.t.busy.hash(&mut h);
                for ix in ixs {
                    tool(*ix, &mut h);
                }
            },
            Row::Activity => {
                format!("{:?}", self.t.entries.last()).hash(&mut h);
                self.waiting().hash(&mut h);
            },
            Row::Queued(at) => {
                if let Some(q) = self.queue.get(*at) {
                    (&q.text, q.attachments.len(), q.editor.as_ref().map(|(e, _)| (e.entity_id(), self.queue_typed))).hash(&mut h);
                }
                (self.t.busy, self.stopped(), self.queue.len()).hash(&mut h);
            },
            Row::QueueMore => (self.queue.len(), self.queue_all).hash(&mut h),
            Row::Bar { .. } => {},
        }
        for o in &self.open {
            let start = match row {
                Row::Line(ix) | Row::Tasks(ix) | Row::Reasoning { ix, .. } | Row::Raw(ix) | Row::Receipt(ix) => Some(*ix),
                Row::Run(ixs) => ixs.first().copied(),
                Row::Bar { user, .. } => Some(*user),
                Row::Activity => self.t.entries.len().checked_sub(1),
                _ => None,
            };
            if Some(match o {
                Open::Tool(i) | Open::Run(i) | Open::Thinking(i) | Open::Raw(i) | Open::Turn(i) | Open::Prompt(i) | Open::Receipt(i) => *i,
                // The diff row hashes its own opens.
                Open::DiffFile(..) | Open::DiffAll(_) => continue,
            }) == start
            {
                format!("{o:?}").hash(&mut h);
            }
        }
        h.finish()
    }

    /// The timeline's rows, from the entries. Each turn is its user message,
    /// a bar under it ("Worked for 12s"), and its work and replies; a
    /// finished turn folds behind its bar to what answers the user.
    fn build(&self) -> Vec<Row> {
        let entries = &self.t.entries;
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
            let running = n + 1 == starts.len() && self.t.busy && ended.is_none();
            let settled = matches!(ended, Some(t) if !t.interrupted && t.error.is_none());
            let kept = self.kept(body..end);
            let foldable = settled && (body..end).any(|i| !kept.contains(&i) && self.drawn(i));
            let fold = foldable && !self.open.contains(&Open::Turn(start));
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
            self.body_rows(body..end, &|i| !fold || kept.contains(&i), &mut rows);
            let diff = !running && ended.is_some() && !self.turn_files(body..end).is_empty();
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
            if diff {
                rows.push(Row::Diff(body));
            }
        }
        if let Some(at) = latest_holder
            && let Row::Text { holder, .. } = &mut rows[at]
        {
            *holder = Holder::Latest;
        }
        if self.t.busy {
            let working_bar = rows.iter().any(|r| matches!(r, Row::Bar { bar: Bar::Working, .. }));
            if self.live_thought().is_some() || self.waiting() || !working_bar {
                rows.push(Row::Activity);
            }
        }
        // The waiting messages, where they will land; a long queue shows its
        // first ones (and the one being edited) until Show all.
        let shown = if self.queue.len() > QUEUE_SHOWN && !self.queue_all { QUEUE_SHOWN - 1 } else { self.queue.len() };
        for (at, q) in self.queue.iter().enumerate() {
            if at < shown || q.editor.is_some() {
                rows.push(Row::Queued(at));
            }
        }
        if self.queue.len() > QUEUE_SHOWN {
            rows.push(Row::QueueMore);
        }
        rows
    }

    /// The files the tool calls in `range` changed (done, not failed), in
    /// the order first changed.
    fn turn_files(&self, range: std::ops::Range<usize>) -> Vec<TurnFile> {
        let mut files: Vec<TurnFile> = Vec::new();
        for i in range {
            let Some(entry @ Entry::Tool(t)) = self.t.entries.get(i) else { continue };
            let Some(path) = edited(entry) else { continue };
            let Some(patch) = summary::patch(t) else { continue };
            let (added, removed) = summary::patch_counts(&patch);
            match files.iter_mut().find(|f| f.path == path) {
                Some(f) => {
                    f.added += added;
                    f.removed += removed;
                    f.edits.push(i);
                },
                None => files.push(TurnFile { path: path.to_owned(), added, removed, edits: vec![i] }),
            }
        }
        files
    }

    /// The entries of the turn whose body starts at `body`.
    fn turn_range(&self, body: usize) -> std::ops::Range<usize> {
        let end = self
            .t
            .entries
            .iter()
            .enumerate()
            .skip(body)
            .find(|(_, e)| matches!(e, Entry::User { .. }))
            .map_or(self.t.entries.len(), |(i, _)| i);
        body..end
    }

    /// The thinking still streaming at the end of the running turn: the
    /// activity line shows it rather than a row of its own.
    fn live_thought(&self) -> Option<usize> {
        let last = self.t.entries.len().checked_sub(1)?;
        (self.t.busy && matches!(self.t.entries[last], Entry::Thinking { streaming: true, .. })).then_some(last)
    }

    /// The entries of a finished turn's body that stay when it folds: the
    /// replies after its last work, and what isn't work (notices, forms).
    fn kept(&self, range: std::ops::Range<usize>) -> HashSet<usize> {
        let entries = &self.t.entries;
        let last_work = range.clone().rev().find(|&i| matches!(entries[i], Entry::Tool(_) | Entry::Thinking { .. }));
        range
            .filter(|&i| match &entries[i] {
                Entry::Text { .. } => last_work.is_none_or(|w| i > w),
                Entry::Tool(_) | Entry::Thinking { .. } | Entry::Raw { .. } => false,
                _ => true,
            })
            .collect()
    }

    /// Entry `i` draws something when it isn't folded away.
    fn drawn(&self, i: usize) -> bool {
        match &self.t.entries[i] {
            Entry::Tool(_) | Entry::Raw { .. } => true,
            Entry::Text { text, .. } | Entry::Thinking { text, .. } => !text.trim().is_empty(),
            _ => false,
        }
    }

    /// The rows of the entries in `range` that `keep` keeps: consecutive tool
    /// calls (and the thoughts between them) as one run.
    fn body_rows(&self, range: std::ops::Range<usize>, keep: &dyn Fn(usize) -> bool, rows: &mut Vec<Row>) {
        let entries = &self.t.entries;
        let live_thought = self.live_thought();
        let mut run: Vec<usize> = Vec::new();
        let flush = |run: &mut Vec<usize>, rows: &mut Vec<Row>| {
            let run = std::mem::take(run);
            if !run.iter().any(|&i| matches!(entries[i], Entry::Tool(_))) {
                rows.extend(run.iter().map(|&ix| Row::Reasoning { ix, nested: false }));
                return;
            }
            rows.push(Row::Run(run.clone()));
            if self.open.contains(&Open::Run(run[0])) {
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
            match &entries[i] {
                Entry::Tool(_) => run.push(i),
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
        flush(&mut run, rows);
    }

    /// The files the turn at `body` changed, as a card: each file's name,
    /// folder and counts; opened, its edits' diffs.
    fn render_diff(&self, body: usize, scope: template::Scope, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let files = self.turn_files(self.turn_range(body));
        let (added, removed) = files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
        let all = self.open.contains(&Open::DiffAll(body));
        let shown = if all { files.len() } else { files.len().min(DIFF_FILES) };
        let counts = |n: usize, sign: char| if n > 0 { format!("{sign}{n}") } else { String::new() };
        let items: Vec<template::Scope> = files
            .iter()
            .take(shown)
            .enumerate()
            .map(|(n, f)| {
                let shown_path = std::path::Path::new(&f.path).strip_prefix(&self.root).map_or(f.path.clone(), |p| p.display().to_string());
                let (dir, name) = shown_path.rsplit_once('/').unwrap_or(("", shown_path.as_str()));
                let open = self.open.contains(&Open::DiffFile(body, n));
                let patches = if open {
                    f.edits
                        .iter()
                        .filter_map(|ix| self.diff_view(*ix, chat_settings::scale(cx).text, cx))
                        .map(|(diff, height)| template::Scope::default().var("diff_height", height).slot("diff", diff))
                        .collect()
                } else {
                    Vec::new()
                };
                let (icon, color) = crate::file_icons::file_icon(name, cx.theme());
                template::Scope::default()
                    .var("name", name)
                    .var("dir", dir)
                    .var("adds", counts(f.added, '+'))
                    .var("dels", counts(f.removed, '-'))
                    .var("open", open)
                    .slot("icon", icon.small().text_color(color))
                    .list("patches", patches)
            })
            .collect();
        let title = if files.len() == 1 { "1 changed file".to_owned() } else { format!("{} changed files", files.len()) };
        let more = files.len() - shown;
        let scope = scope
            .var("title", title)
            .var("adds", counts(added, '+'))
            .var("dels", counts(removed, '-'))
            .var("more", if more > 0 { format!("Show {more} more") } else { String::new() })
            .list("files", items);
        let paths: Vec<PathBuf> = files.iter().map(|f| self.root.join(&f.path)).collect();
        let me = me.clone();
        template::render(
            "chat.diffs",
            scope,
            &mut |name, item, f| match (name, f) {
                ("diff_file", Framed::Box(d)) => {
                    let Some(path) = item.and_then(|n| paths.get(n)).cloned() else { return d.into_any_element() };
                    d.id(SharedString::from(format!("chat-diff-file-{body}-{}", item.unwrap_or(0))))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |_: &mut Self, _: &ClickEvent, _, cx| cx.emit(ChatEvent::OpenFile(path.clone()))))
                        .into_any_element()
                },
                ("diff_toggle", Framed::Button(b)) => {
                    let n = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.toggle(Open::DiffFile(body, n), cx)))
                        .into_any_element()
                },
                ("diff_more", Framed::Button(b)) => b
                    .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.toggle(Open::DiffAll(body), cx)))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }

    /// Copy `text` to the clipboard.
    fn copy(&mut self, key: u64, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(key);
        self._copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied == Some(key) {
                    this.copied = None;
                    this.refresh(cx);
                }
            });
        }));
        self.refresh(cx);
    }

    /// Reply `at`'s Markdown with its code blocks' corner (`chat.code`):
    /// the language, Wrap lines and Copy (a check once copied). A block
    /// keeps its lines whole and scrolls sideways until wrapped.
    fn code_blocks(&self, view: TextView, at: usize, me: &WeakEntity<Self>, cx: &App) -> TextView {
        let wraps: Arc<HashSet<usize>> = Arc::new(self.wraps.iter().filter(|(a, _)| *a == at).map(|(_, b)| *b).collect());
        let copied = self.copied;
        let me = me.clone();
        let wrapped = wraps.clone();
        markdown_extras(view, cx).code_block_wrap(move |block, _| wrapped.contains(&block.span.map_or(0, |s| s.start))).code_block_actions(
            move |block, _, cx| {
                let code = block.code();
                let start = block.span.map_or(0, |s| s.start);
                let lang = block.lang().unwrap_or_default();
                let sans = cx.theme().font_family.to_string();
                let scope = template::Scope::default()
                    .var("lang", lang.as_ref())
                    .var("sans", sans)
                    .var("wrapped", wraps.contains(&start))
                    .var("can_wrap", true)
                    .var("copied", copied == Some(code_key(at, start)));
                template::render(
                    "chat.code",
                    scope,
                    &mut |name, _, f| match (name, f) {
                        ("copy_code", Framed::Button(b)) => {
                            let code = code.clone();
                            b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.copy(code_key(at, start), code.to_string(), cx)
                            }))
                            .into_any_element()
                        },
                        ("wrap_code", Framed::Button(b)) => b
                            .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.toggle_wrap(at, start, cx)))
                            .into_any_element(),
                        (_, f) => f.into_any_element(),
                    },
                    cx,
                )
            },
        )
    }

    /// Wrap code block `block` of reply `at`, or stop wrapping it.
    fn toggle_wrap(&mut self, at: usize, block: usize, cx: &mut Context<Self>) {
        if !self.wraps.remove(&(at, block)) {
            self.wraps.insert((at, block));
        }
        self.refresh_held(cx);
    }

    /// Waiting message `at`: a dashed bubble with Steer (Send once the
    /// agent stopped), Edit and Remove under it; the first says the queue's
    /// state over it. Edited, it is a box with Cancel and Save.
    fn render_queued(&self, at: usize, scope: template::Scope, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let Some(q) = self.queue.get(at) else { return div().into_any_element() };
        let images: Rc<Vec<Shown>> =
            Rc::new(q.attachments.iter().map(|a| Shown { image: a.image.clone(), name: a.name.clone().into() }).collect());
        let thumbs = (0..images.len()).map(|i| template::Scope::default().slot("thumb", thumb(&images, i, me))).collect();
        let (steer_icon, steer_label, steer_tip) = if self.t.busy {
            ("corner-down-right", "Steer", "Send now, while the agent keeps working")
        } else {
            ("send", "Send", "Send this message now")
        };
        let (label, label_icon) = match (at, self.t.busy) {
            (0, true) => ("Queued · sends after this turn", "list-end"),
            (0, false) => ("Paused · not sent", "circle-stop"),
            _ => ("", ""),
        };
        let image_count = match q.attachments.len() {
            0 => String::new(),
            1 => "1 image".to_owned(),
            n => format!("{n} images"),
        };
        let scope = scope
            .var("label", label)
            .var("label_icon", label_icon)
            .var("text", q.text.as_str())
            .var("has_text", !q.text.trim().is_empty())
            .var("has_images", !q.attachments.is_empty())
            .var("images", image_count)
            .list("images", thumbs)
            .var("editing", q.editor.is_some())
            .slot_opt("queue_editor", q.editor.as_ref().map(|(e, _)| Textarea::new(e).appearance(false).w_full()))
            .var("steer_icon", steer_icon)
            .var("steer_label", steer_label)
            .var("steer_tip", steer_tip);
        template::render(
            "chat.queued",
            scope,
            &mut |name, _, f| match (name, f) {
                ("queue_steer", Framed::Button(b)) => {
                    b.on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, _, cx| this.send_queued(at, cx))).into_any_element()
                },
                ("queue_edit", Framed::Button(b)) => b
                    .on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, window, cx| this.edit_queued(at, window, cx)))
                    .into_any_element(),
                ("queue_delete", Framed::Button(b)) => b
                    .on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        if at < this.queue.len() {
                            this.queue.remove(at);
                        }
                        this.refresh(cx);
                    }))
                    .into_any_element(),
                ("queue_edit_cancel", Framed::Button(b)) => {
                    b.on_click(on_event(me, |this: &mut Self, _: &ClickEvent, _, cx| this.end_queue_edit(false, cx))).into_any_element()
                },
                ("queue_edit_save", Framed::Button(b)) => {
                    b.on_click(on_event(me, |this: &mut Self, _: &ClickEvent, _, cx| this.end_queue_edit(true, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }

    fn render_row(&self, ix: usize, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let Some(row) = self.rows.get(ix) else { return div().into_any_element() };
        let gap = self.gaps.get(ix).copied().unwrap_or(16.);
        // The first row keeps clear of the top, as the timeline starts.
        let top: f32 = if ix == 0 { 28. } else { 0. };
        let id = me.entity_id();
        let mono = crate::platform::terminal_font(cx);
        let cwd = Some(self.root.as_path());
        let entry = |i: usize| self.t.entries.get(i);
        let scope = |name: &str| template::Scope::new(name.to_owned()).var("gap", f64::from(gap)).var("top", f64::from(top));
        // What a row's frames do: `toggle` opens or closes `what`, `copy` copies `text`.
        let frames = |what: Option<Open>, text: Option<String>| -> Box<template::Frames> {
            let (me, scrolls) = (me.clone(), self.scrolls.clone());
            Box::new(move |name, _, f| match (name, f) {
                ("toggle", Framed::Box(d)) => match what {
                    Some(what) => d
                        .id(SharedString::from(format!("chat-toggle-{what:?}")))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.toggle(what, cx)))
                        .into_any_element(),
                    None => d.into_any_element(),
                },
                // A long text in a box of limited height.
                (name, Framed::Box(d)) if name.starts_with("scroll_") => {
                    let key = format!("chat-{name}-{what:?}-{ix}");
                    let handle = scrolls.borrow_mut().entry(key.clone()).or_default().clone();
                    scroll_box(d, key, handle)
                },
                ("copy", Framed::Button(b)) => {
                    let text = text.clone().unwrap_or_default();
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.copy(copy_key(&text), text.clone(), cx)))
                        .into_any_element()
                },
                (_, f) => f.into_any_element(),
            })
        };
        match row {
            Row::Diff(body) => self.render_diff(*body, scope("chat.diffs"), me, cx),
            Row::Queued(at) => self.render_queued(*at, scope("chat.queued"), me, cx),
            Row::QueueMore => {
                let more = self.queue.len().saturating_sub(QUEUE_SHOWN - 1);
                let scope = scope("chat.queue_more")
                    .var(
                        "more_label",
                        if self.queue_all { "Show fewer".to_owned() } else { format!("Show all {} queued", self.queue.len()) },
                    )
                    .var("more_icon", if self.queue_all { "chevron-up" } else { "chevron-down" })
                    .var("more", more as f64);
                template::render(
                    "chat.queue_more",
                    scope,
                    &mut |name, _, f| match (name, f) {
                        ("queue_more", Framed::Button(b)) => b
                            .on_click(on_event(me, |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.queue_all = !this.queue_all;
                                this.refresh_held(cx);
                            }))
                            .into_any_element(),
                        (_, f) => f.into_any_element(),
                    },
                    cx,
                )
            },
            Row::User(i) => {
                let Some(Entry::User { text, images, at, .. }) = entry(*i) else { return div().into_any_element() };
                let thumbs = self.thumbs_of(images, "Image", me);
                let (time, full) = message_time(*at);
                let scope = scope("chat.user")
                    .var("time", time)
                    .var("rewind", self.rewindable(*i))
                    .var("busy", self.t.busy)
                    .var("copied", self.copied == Some(copy_key(text)))
                    .var("found", self.found_message(*i))
                    .var("text", text.as_str())
                    .var("has_text", !text.trim().is_empty())
                    .var("has_images", !images.is_empty())
                    .list("images", thumbs);
                let mut base = frames(None, Some(text.clone()));
                template::render(
                    "chat.user",
                    scope,
                    &mut |name, s, f| match (name, f) {
                        ("time", Framed::Box(d)) => time_tip(d, ix, &full),
                        ("rewind", Framed::Button(b)) => {
                            let i = *i;
                            b.on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, window, cx| this.ask_rewind(i, window, cx)))
                                .into_any_element()
                        },
                        (_, f) => base(name, s, f),
                    },
                    cx,
                )
            },
            Row::Bar { user, bar } => {
                let open = self.open.contains(&Open::Turn(*user));
                let (label, foldable) = match bar {
                    Bar::Working => {
                        let ms = self.started.map_or(0, |s| s.elapsed().as_millis() as u64);
                        (format!("Working for {}", turn_time(ms)), false)
                    },
                    Bar::Worked { ms, foldable } => (format!("Worked for {}", turn_time(*ms)), *foldable),
                    Bar::Interrupted { ms } => (format!("Interrupted after {}", turn_time(*ms)), false),
                    Bar::Failed { ms } => (format!("Failed after {}", turn_time(*ms)), false),
                };
                let scope = scope("chat.bar").var("label", label).var("foldable", foldable).var("open", open);
                template::render("chat.bar", scope, &mut *frames(foldable.then_some(Open::Turn(*user)), None), cx)
            },
            Row::Text { ix: i, holder } => {
                let Some(Entry::Text { text, streaming, at }) = entry(*i) else { return div().into_any_element() };
                let (time, full) = message_time(*at);
                let md = match self.texts.get(i) {
                    Some((state, _)) => self.code_blocks(TextView::new(state), *i, me, cx),
                    None => markdown(SharedString::from(format!("chat-{id}-{i}")), text.clone(), cx),
                }
                .selectable(true)
                .stream_fade(*streaming);
                let scope = scope("chat.text")
                    .var("time", time)
                    .var("copied", self.copied == Some(copy_key(text)))
                    .var("controls", *holder != Holder::No)
                    .var("latest", *holder == Holder::Latest)
                    .slot("markdown", md);
                let mut base = frames(None, Some(text.clone()));
                let me = me.clone();
                template::render(
                    "chat.text",
                    scope,
                    &mut |name, s, f| match (name, f) {
                        ("time", Framed::Box(d)) => time_tip(d, ix, &full),
                        // Orca's "Scroll this message to top": the reply's row at the top.
                        ("to_top", Framed::Button(b)) => b
                            .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.scroller.update(cx, |s, cx| {
                                    s.scroll_to_item(ix, cx);
                                });
                            }))
                            .into_any_element(),
                        (_, f) => base(name, s, f),
                    },
                    cx,
                )
            },
            Row::Reasoning { ix: i, nested } => {
                let Some(Entry::Thinking { text, streaming }) = entry(*i) else { return div().into_any_element() };
                let open = self.open.contains(&Open::Thinking(*i));
                let scope = scope("chat.reasoning")
                    .var("label", if *streaming { "Reasoning" } else { "Thought" })
                    .var("streaming", *streaming && self.t.busy)
                    .var("open", open)
                    .var("nested", *nested)
                    .var("text", text.trim());
                template::render("chat.reasoning", scope, &mut *frames(Some(Open::Thinking(*i)), None), cx)
            },
            Row::Run(ixs) => {
                let tools: Vec<&tern_chat::Tool> = ixs
                    .iter()
                    .filter_map(|&i| match entry(i) {
                        Some(Entry::Tool(t)) => Some(t),
                        _ => None,
                    })
                    .collect();
                let last_entry = self.t.entries.len().saturating_sub(1);
                let live = self.t.busy && (tools.iter().any(|t| !t.done()) || ixs.last() == Some(&last_entry));
                let failed = tools.iter().filter(|t| t.error).count();
                let latest = tools.last().filter(|_| live).map(|t| {
                    let (verb, target) = summary::line(t, cwd);
                    [verb, target].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
                });
                let first = ixs.first().copied().unwrap_or(0);
                let scope = scope("chat.run")
                    .var("icon", summary::run_icon(&tools))
                    .var("sentence", summary::run_sentence(&tools, live))
                    .var("live", live)
                    .var("failed", if failed > 0 { format!("· {failed} failed") } else { String::new() })
                    .var("ok", !live && failed == 0)
                    .var("latest", latest.unwrap_or_default())
                    .var("open", self.open.contains(&Open::Run(first)));
                template::render("chat.run", scope, &mut *frames(Some(Open::Run(first)), None), cx)
            },
            Row::Line(i) => {
                let Some(Entry::Tool(t)) = entry(*i) else { return div().into_any_element() };
                let open = self.open.contains(&Open::Tool(*i));
                let edit = summary::category(&t.name) == summary::Category::Edit;
                let (verb, target) = summary::line(t, cwd);
                let (adds, dels) = summary::patch(t).map_or((0, 0), |p| summary::patch_counts(&p));
                let added = t.name == "Write" && t.patch.as_deref().is_none_or(|p| p.contains("--- /dev/null"));
                let diff = if open { self.diff_view(*i, chat_settings::scale(cx).text, cx) } else { None };
                let command = match t.name.as_str() {
                    _ if !open || diff.is_some() => String::new(),
                    "Bash" => t.input.get("command").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    "Task" | "Agent" => t.input.get("prompt").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    _ => String::new(),
                };
                let output = self.outputs.get(i).filter(|_| open && (diff.is_none() || t.error));
                let file = t.input.get("file_path").and_then(Value::as_str).and_then(|p| p.rsplit('/').next()).unwrap_or("Image");
                let thumbs = if open { self.thumbs_of(&t.images, file, me) } else { Vec::new() };
                // The images drawn stand for their "[image]" lines.
                let output = output.filter(|o| {
                    !o.text.trim().is_empty()
                        && !(!thumbs.is_empty() && o.text.lines().all(|l| l.trim().is_empty() || l.trim() == "[image]"))
                });
                let has_detail = edit
                    || t.result.as_deref().is_some_and(|r| !r.trim().is_empty())
                    || (!t.done() && t.streamed > 0)
                    || !t.images.is_empty();
                let icon = match (edit, added) {
                    (true, true) => "file-plus-corner",
                    (true, false) => "file-pen",
                    _ => summary::category_icon(summary::category(&t.name)),
                };
                let verb = if edit && added && t.done() && !t.error { "Added".to_owned() } else { verb };
                // A command and its output look as in a terminal tab.
                let term = chat_output::colors(cx);
                let scope = scope("chat.line")
                    .var("icon", icon)
                    .var("verb", verb)
                    .var("target", target)
                    .var("running", !t.done() && self.t.busy)
                    .var("error", t.error)
                    .var("edit", edit)
                    .var("adds", if adds > 0 { format!("+{adds}") } else { String::new() })
                    .var("dels", if dels > 0 { format!("-{dels}") } else { String::new() })
                    .var("expandable", has_detail)
                    .var("open", open)
                    .var("mono", mono)
                    .var("command", command)
                    .var("shell", t.name == "Bash")
                    .var("term_bg", term.0)
                    .var("term_fg", term.1)
                    .var("term_prompt", term.2)
                    .var("output", output.is_some())
                    .var("truncated", output.is_some_and(|o| o.truncated))
                    .var("has_images", !thumbs.is_empty())
                    .list("images", thumbs)
                    .var("has_diff", diff.is_some());
                // An edit is a card: its file opens from its name, its diff
                // copies from the right.
                let patch = if edit { summary::patch(t) } else { None };
                let mut scope =
                    scope.var("patch", patch.is_some()).var("copied", patch.as_deref().is_some_and(|p| self.copied == Some(copy_key(p))));
                if let Some((diff, height)) = diff {
                    scope = scope.var("diff_height", height).slot("diff", diff);
                }
                // A running command's output follows its end, unless scrolled up.
                let follow = output.is_some_and(|o| o.live());
                if let Some(o) = output {
                    scope = scope.slot("output", chat_output::element(o, cx).into_any_element());
                }
                let path = t.input.get("file_path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(|p| self.root.join(p));
                let mut inner = frames(has_detail.then_some(Open::Tool(*i)), patch);
                let scrolls = self.scrolls.clone();
                let me = me.clone();
                let at = *i;
                template::render(
                    "chat.line",
                    scope,
                    &mut |name, item, f| match (name, f) {
                        ("open_file", Framed::Box(d)) => match path.clone() {
                            Some(path) => d
                                .id(SharedString::from(format!("chat-line-file-{at}")))
                                .cursor_pointer()
                                .on_click(on_event(&me, move |_: &mut Self, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(ChatEvent::OpenFile(path.clone()));
                                }))
                                .into_any_element(),
                            None => d.into_any_element(),
                        },
                        ("scroll_output", Framed::Box(d)) if follow => {
                            let key = format!("chat-scroll_output-{:?}-{ix}", Some(Open::Tool(at)));
                            let handle = scrolls.borrow_mut().entry(key.clone()).or_default().clone();
                            // At its end (as last drawn): it stays there as more comes.
                            if (handle.offset().y + handle.max_offset().y).abs() <= px(8.) {
                                handle.scroll_to_bottom();
                            }
                            scroll_box(d, key, handle)
                        },
                        (name, f) => inner(name, item, f),
                    },
                    cx,
                )
            },
            Row::Tasks(i) => {
                let Some(list) = tasks::list_at(&self.t.entries, *i) else { return div().into_any_element() };
                let previous = tasks::previous(&self.t.entries, *i);
                let open = self.open.contains(&Open::Tool(*i));
                let changes: Vec<template::Scope> = previous
                    .as_ref()
                    .map(|p| tasks::diff(p, &list).iter().map(|c| task_scope(&c.task, Some(c.sentence()))).collect())
                    .unwrap_or_default();
                let full = previous.is_none() || open;
                let scope = scope("chat.tasks")
                    .var("progress", format!("{}/{}", list.completed(), list.tasks.len()))
                    .var("diffed", previous.is_some())
                    .var("changed", !changes.is_empty())
                    .var("unchanged", previous.is_some() && changes.is_empty())
                    .var("open", open)
                    .var("full", full)
                    .var("explanation", list.explanation.clone().unwrap_or_default())
                    .list("changes", changes)
                    .list("tasks", if full { list.tasks.iter().map(|t| task_scope(t, None)).collect() } else { Vec::new() });
                template::render("chat.tasks", scope, &mut *frames(Some(Open::Tool(*i)), None), cx)
            },
            Row::Activity => {
                let thought = self.live_thought();
                let open = thought.is_some_and(|i| self.open.contains(&Open::Thinking(i)));
                let text = thought.and_then(|i| match entry(i) {
                    Some(Entry::Thinking { text, .. }) => Some(text.trim().to_owned()),
                    _ => None,
                });
                let (label, waiting) = if self.waiting() {
                    ("Awaiting user input", true)
                } else if thought.is_some() {
                    ("Thinking", false)
                } else {
                    ("Working…", false)
                };
                let scope = scope("chat.activity")
                    .var("label", label)
                    .var("waiting", waiting)
                    .var("thought", thought.is_some())
                    .var("open", open)
                    .var("text", text.unwrap_or_default());
                template::render("chat.activity", scope, &mut *frames(thought.map(Open::Thinking), None), cx)
            },
            Row::Notice(i) => {
                let Some(Entry::Notice { text, error }) = entry(*i) else { return div().into_any_element() };
                // Plain text: the CLI marks names up (`haiku`).
                let scope = scope("chat.notice").var("text", text.replace('`', "")).var("error", *error);
                template::render_plain("chat.notice", scope, cx)
            },
            Row::Raw(i) => {
                let Some(Entry::Raw { title, body }) = entry(*i) else { return div().into_any_element() };
                let scope = scope("chat.raw")
                    .var("title", title.as_str())
                    .var("body", body.as_str())
                    .var("mono", mono.clone())
                    .var("open", self.open.contains(&Open::Raw(*i)));
                template::render("chat.raw", scope, &mut *frames(Some(Open::Raw(*i)), None), cx)
            },
            Row::Ended(i) => {
                let Some(Entry::TurnEnd(t)) = entry(*i) else { return div().into_any_element() };
                let scope = scope("chat.notice").var("text", t.error.clone().unwrap_or_default()).var("error", true);
                template::render_plain("chat.notice", scope, cx)
            },
            Row::Receipt(i) => {
                let Some(Entry::Ask(ask)) = entry(*i) else { return div().into_any_element() };
                let open = self.open.contains(&Open::Receipt(*i));
                let mut scope = self.receipt_scope(ask, scope("chat.receipt")).var("mono", mono).var("open", open);
                if open && ask.tool_name == "ExitPlanMode" {
                    let plan = ask.input.get("plan").and_then(Value::as_str).unwrap_or_default().to_owned();
                    scope = scope
                        .slot("markdown", markdown(SharedString::from(format!("chat-receipt-plan-{id}-{i}")), plan, cx).selectable(true));
                }
                template::render("chat.receipt", scope, &mut *frames(Some(Open::Receipt(*i)), None), cx)
            },
            Row::Elicit(i) => {
                let Some(Entry::Elicit(e)) = entry(*i) else { return div().into_any_element() };
                self.render_elicit(*i, e, me, mono, cx)
            },
        }
    }

    /// Make the text boxes of the forms waiting for the user.
    fn ensure_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut wanted = Vec::new();
        for (ix, e) in self.t.entries.iter().enumerate() {
            let Entry::Elicit(e @ Elicit { answer: None, url: None, .. }) = e else { continue };
            for (fi, f) in e.fields.iter().enumerate() {
                if matches!(f.kind, FieldKind::Text | FieldKind::Number { .. }) && !self.form_inputs.contains_key(&(ix, fi)) {
                    let default = f.default.as_ref().map(|d| d.as_str().map_or_else(|| d.to_string(), str::to_owned));
                    wanted.push(((ix, fi), f.description.clone(), default));
                }
            }
        }
        for (key, placeholder, default) in wanted {
            let input = cx.new(|cx| {
                let state = InputState::new(window, cx).placeholder(placeholder);
                match default {
                    Some(d) => state.default_value(d),
                    None => state,
                }
            });
            // Submit is enabled once the required fields hold something.
            cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify()).detach();
            self.form_inputs.insert(key, input);
        }
    }

    /// The values of form `ix` as its answer, or the fields still wanting
    /// one (empty, or not a number).
    fn form_content(&self, ix: usize, cx: &App) -> Result<Value, Vec<String>> {
        let Some(Entry::Elicit(e)) = self.t.entries.get(ix) else { return Err(Vec::new()) };
        let mut content = serde_json::Map::new();
        let mut wanting = Vec::new();
        for (fi, f) in e.fields.iter().enumerate() {
            let value = match &f.kind {
                FieldKind::Text | FieldKind::Number { .. } => {
                    let text = self.form_inputs.get(&(ix, fi)).map(|i| i.read(cx).value().trim().to_owned()).unwrap_or_default();
                    match (&f.kind, text.is_empty()) {
                        (_, true) => None,
                        (FieldKind::Number { integer: true }, _) => match text.parse::<i64>() {
                            Ok(n) => Some(json!(n)),
                            Err(_) => {
                                wanting.push(f.title.clone());
                                continue;
                            },
                        },
                        (FieldKind::Number { .. }, _) => match text.parse::<f64>() {
                            Ok(n) => Some(json!(n)),
                            Err(_) => {
                                wanting.push(f.title.clone());
                                continue;
                            },
                        },
                        _ => Some(Value::String(text)),
                    }
                },
                FieldKind::Bool => self.form_picks.get(&(ix, fi)).cloned().or_else(|| f.default.clone()),
                FieldKind::Choice { many, .. } => match self.form_picks.get(&(ix, fi)).cloned().or_else(|| f.default.clone()) {
                    Some(Value::Array(a)) if *many && a.is_empty() => None,
                    v => v,
                },
            };
            match value {
                Some(v) => {
                    content.insert(f.name.clone(), v);
                },
                None if f.required => wanting.push(f.title.clone()),
                None => {},
            }
        }
        if wanting.is_empty() { Ok(Value::Object(content)) } else { Err(wanting) }
    }

    /// Pick `value` on field `fi` of form `ix` (a choice that takes several
    /// toggles it).
    fn form_pick(&mut self, ix: usize, fi: usize, value: Value, cx: &mut Context<Self>) {
        let many = matches!(
            self.t.entries.get(ix),
            Some(Entry::Elicit(e)) if matches!(e.fields.get(fi).map(|f| &f.kind), Some(FieldKind::Choice { many: true, .. }))
        );
        if many {
            let slot = self.form_picks.entry((ix, fi)).or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(list) = slot {
                match list.iter().position(|v| *v == value) {
                    Some(at) => {
                        list.remove(at);
                    },
                    None => list.push(value),
                }
            }
        } else {
            self.form_picks.insert((ix, fi), value);
        }
        cx.notify();
    }

    /// Answer form `ix`: send it (`accept`), or decline.
    fn answer_form(&mut self, ix: usize, accept: bool, cx: &mut Context<Self>) {
        let Some(Entry::Elicit(e)) = self.t.entries.get(ix).cloned() else { return };
        let answer = match (accept, &e.url) {
            (false, _) => ElicitAnswer::Decline,
            (true, Some(_)) => ElicitAnswer::Accept(json!({})),
            (true, None) => match self.form_content(ix, cx) {
                Ok(content) => ElicitAnswer::Accept(content),
                Err(_) => return,
            },
        };
        if let Some(line) = self.driver.elicit_line(&e, &answer) {
            self.write(line);
        }
        self.t.set_elicit_answer(&e.request_id, answer);
        self.form_inputs.retain(|k, _| k.0 != ix);
        self.form_picks.retain(|k, _| k.0 != ix);
        self.refresh(cx);
    }

    fn render_elicit(&self, ix: usize, e: &Elicit, me: &WeakEntity<Self>, mono: SharedString, cx: &App) -> AnyElement {
        let server = if e.server.is_empty() { "An MCP server" } else { e.server.as_str() };
        if let Some(answer) = &e.answer {
            // A line as an answered request's: "You allowed Bash".
            let (icon, text) = match answer {
                ElicitAnswer::Accept(_) if e.url.is_some() => ("shield-check", format!("You opened {server}'s page")),
                ElicitAnswer::Accept(_) => ("shield-check", format!("You sent {server}'s form")),
                ElicitAnswer::Decline => ("shield-x", format!("You declined {server}'s form")),
                ElicitAnswer::Withdrawn => ("shield-minus", format!("{server} withdrew its form")),
            };
            let scope = template::Scope::new(format!("chat-elicit-{ix}")).var("icon", icon).var("before", text).var("mono", mono);
            return template::render_plain("chat.receipt", scope, cx);
        }
        // Each field flat: its title and box, or its options (the first carries the title).
        let mut fields = Vec::new();
        // What each of `fields` picks when clicked: field and value.
        let mut options: Vec<Option<(usize, Value)>> = Vec::new();
        for (fi, f) in e.fields.iter().enumerate() {
            let title = if f.required { format!("{} *", f.title) } else { f.title.clone() };
            let head = |item: template::Scope| item.var("label", title.as_str()).var("description", f.description.as_str());
            let choices: Vec<(Value, String)> = match &f.kind {
                FieldKind::Bool => vec![(json!(true), "Yes".into()), (json!(false), "No".into())],
                FieldKind::Choice { options, .. } => options.clone(),
                FieldKind::Text | FieldKind::Number { .. } => {
                    let input = self.form_inputs.get(&(ix, fi)).map(|i| Input::new(i).small().into_any_element());
                    fields.push(head(template::Scope::default()).var("input", input.is_some()).slot_opt("input", input));
                    options.push(None);
                    continue;
                },
            };
            let picked = self.form_picks.get(&(ix, fi)).or(f.default.as_ref());
            for (oi, (value, label)) in choices.into_iter().enumerate() {
                let on = match picked {
                    Some(Value::Array(list)) => list.contains(&value),
                    Some(v) => *v == value,
                    None => false,
                };
                let mut item = template::Scope::default().var("option", label).var("picked", on);
                if oi == 0 {
                    item = head(item);
                }
                options.push(Some((fi, value)));
                fields.push(item);
            }
        }
        let wanting = match (&e.url, self.form_content(ix, cx)) {
            (Some(_), _) | (_, Ok(_)) => String::new(),
            (None, Err(w)) => format!("Still wanted: {}", w.join(", ")),
        };
        let scope = template::Scope::new(format!("chat-elicit-{ix}"))
            .var("title", format!("{server} asks for your input"))
            .var("message", e.message.as_str())
            .var("url", e.url.clone().unwrap_or_default())
            .var("openable", e.url.as_deref().is_some_and(web_url))
            .var("mono", mono)
            .var("wanting", wanting.clone())
            .var("complete", wanting.is_empty())
            .var("has_fields", !fields.is_empty())
            .list("fields", fields);
        let me = me.clone();
        let url = e.url.clone();
        template::render(
            "chat.elicit",
            scope,
            &mut |name, item, f| match (name, f) {
                ("submit", Framed::Button(b)) => b
                    .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.answer_form(ix, true, cx)))
                    .into_any_element(),
                ("decline", Framed::Button(b)) => b
                    .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.answer_form(ix, false, cx)))
                    .into_any_element(),
                // Only a web page: the server chose the URL.
                ("open_url", Framed::Button(b)) => match url.clone().filter(|u| web_url(u)) {
                    Some(url) => b
                        .on_click(move |ev, window, cx| {
                            crate::browser::open(&url, crate::browser::system_held(&ev.modifiers()), window, cx)
                        })
                        .into_any_element(),
                    None => b.into_any_element(),
                },
                ("option", Framed::Button(b)) => {
                    let Some((fi, value)) = item.and_then(|i| options.get(i)).cloned().flatten() else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.form_pick(ix, fi, value.clone(), cx)))
                        .into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }

    /// How request `ask` reads: its title, what it is about, its command or
    /// input, the tool it is for, and the plan it asks to approve.
    fn ask_look(&self, ask: &Ask) -> AskLook {
        let input = &ask.input;
        let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let path = || {
            summary::short_path(
                [s("file_path"), s("notebook_path"), s("path")].into_iter().find(|p| !p.is_empty()).unwrap_or_default().as_str(),
                Some(&self.root),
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

    /// An answered request's line, as Orca words it: "You allowed Bash",
    /// "You denied Bash" with what the user said, "Asked: …" with the answers.
    fn receipt_scope(&self, ask: &Ask, scope: template::Scope) -> template::Scope {
        let look = self.ask_look(ask);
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
                    answers.push(template::Scope::default().var("question", key).var("answer", said));
                }
                ("message-square-more", format!("Asked: {}", look.title), String::new(), String::new(), String::new())
            },
            "ExitPlanMode" => match answer {
                Answer::Allow | Answer::AllowSession | Answer::Answered(_) => {
                    ("shield-check", "You approved the plan".to_owned(), String::new(), String::new(), String::new())
                },
                Answer::Deny | Answer::DenyWith(_) => {
                    ("shield-x", "You kept planning".to_owned(), String::new(), String::new(), String::new())
                },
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
        // A plan opens to the plan, as Markdown (see `render_row`).
        let plan = look.plan.filter(|p| !p.trim().is_empty());
        scope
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

    /// The open request's card, in the message box's place: the approval
    /// card's or the question card's variables and slots in `scope`.
    fn prompt_scope(&self, scope: template::Scope, cx: &App) -> template::Scope {
        let Some(ix) = self.prompt() else { return scope.var("asking", false).var("questioning", false) };
        let Some(Entry::Ask(ask)) = self.t.entries.get(ix) else { return scope.var("asking", false).var("questioning", false) };
        let look = self.ask_look(ask);
        if ask.tool_name == "AskUserQuestion" {
            let questions = ask.questions();
            let total = questions.len();
            let step = self.q_step.min(total.saturating_sub(1));
            let (text, header, labels, _) = questions.get(step).cloned().unwrap_or_default();
            let options = labels
                .iter()
                .enumerate()
                .map(|(i, label)| {
                    let (shown, recommended) = match label.strip_suffix("(Recommended)") {
                        Some(l) => (l.trim_end().to_owned(), true),
                        None => (label.clone(), false),
                    };
                    let about = option_about(ask, step, i);
                    template::Scope::default()
                        .var("n", (i + 1).to_string())
                        .var("label", shown)
                        .var("recommended", recommended)
                        .var("about", about)
                        .var("on", self.picks.iter().any(|p| p.0 == ix && p.1 == step && p.2 == *label))
                })
                .collect();
            let current = self.q_answered(ix, step);
            let any = (0..total).any(|q| self.q_answered(ix, q));
            let last = step + 1 >= total;
            let confirm = match (last, current, any) {
                (false, true, _) => "Next",
                (false, false, _) => "Skip",
                (true, true, _) => "Submit",
                (true, false, true) => "Skip and submit",
                (true, false, false) => "Skip",
            };
            let typed_on = self.picks.iter().any(|p| p.0 == ix && p.1 == step && p.2 == TYPED) && current;
            return scope
                .var("asking", false)
                .var("questioning", true)
                .var("q_folded", self.q_folded)
                .var("q_text", if text.is_empty() { header } else { text })
                .var("q_many", total > 1)
                .var("q_pos", (step + 1).to_string())
                .var("q_total", total.to_string())
                .var("q_answered", current)
                .var("q_has_prev", step > 0)
                .var("q_has_next", !last)
                .var("q_has_options", !labels.is_empty())
                .list("q_options", options)
                .var("q_typed_on", typed_on)
                .var("q_filled", current)
                .var("q_confirm", confirm)
                .slot("answer", Textarea::new(&self.answer_box).appearance(false).w_full());
        }
        let plan = look.plan.is_some();
        let open = self.open.contains(&Open::Prompt(ix));
        let diff = self.diff_view(ix, chat_settings::scale(cx).ui, cx);
        let long = look.detail.lines().count() > 3 || look.detail.len() > 240;
        let words = !self.reply.read(cx).value().trim().is_empty();
        let mut scope = scope
            .var("asking", true)
            .var("questioning", false)
            // A plan's card is the full one: roomier, its title bolder.
            .var("ask_pad_x", if plan { 16. } else { 10. })
            .var("ask_pad_top", if plan { 12. } else { 6. })
            .var("ask_pad_bottom", if plan { 12. } else { 8. })
            .var("ask_gap", if plan { 8. } else { 6. })
            .var("ask_weight", if plan { 600. } else { 500. })
            .var("ask_icon", if plan { 16. } else { 14. })
            .var("ask_icon_top", if plan { 2. } else { 5. })
            // Past it the detail scrolls: a plan gets more room.
            .var("ask_content_max", if plan { 420. } else { 288. })
            .var("ask_footer_x", if plan { -16. } else { -10. })
            .var("ask_footer_bottom", if plan { -12. } else { -8. })
            // The reply's text lines up with the title (the box pads it by 8).
            .var("ask_footer_left", if plan { 8. } else { 22. })
            .var("ask_title", look.title)
            .var("ask_about", look.about.clone())
            .var("ask_detail", look.detail.clone())
            .var("ask_body", plan || !look.about.is_empty() || !look.detail.is_empty())
            .var("ask_open", open)
            .var("ask_more", long || diff.is_some())
            .var("ask_plan", plan)
            .var("ask_words", words)
            .var("ask_session", !plan && ask.suggestions.as_array().is_some_and(|s| !s.is_empty()))
            .var("ask_allow", if plan { "Approve plan" } else { "Allow" })
            .var("ask_deny", if plan { "Keep planning" } else { "Deny" })
            .var("ask_send", if plan { "Send and keep planning" } else { "Deny and send" })
            .slot("reply", Textarea::new(&self.reply).appearance(false).w_full());
        if let Some((diff, height)) = diff {
            scope = scope.var("ask_diff", true).var("diff_height", height).slot("diff", diff);
        }
        if let Some(plan) = look.plan {
            let id = SharedString::from(format!("chat-plan-{}", ask.request_id));
            scope = scope.slot("plan", markdown(id, plan, cx).selectable(true));
        }
        scope
    }
}

#[cfg(debug_assertions)]
// Debug-build control (see `crate::control`).
impl ChatView {
    pub fn debug_send(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
        self.send(false, window, cx);
    }

    /// Put `text` in the message box (the open request's reply box, the
    /// question card's answer box), as typing it does, without sending it.
    pub fn debug_type(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let editing = self.queue.iter().find_map(|q| q.editor.as_ref().map(|(e, _)| e.clone()));
        let target = match (self.prompt(), &editing) {
            (Some(_), _) if self.question().is_some() => &self.answer_box,
            (Some(_), _) => &self.reply,
            (None, Some(e)) => e,
            (None, None) => &self.input,
        };
        // As typed: the cursor ends up after it, and the box says it changed.
        target.clone().update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.insert(text.to_owned(), window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    /// Pick effort `level`, as the model menu does; an error when the model takes no such level.
    pub fn debug_effort(&mut self, level: &str, cx: &mut Context<Self>) -> String {
        let levels = self.model(cx).map(|m| m.efforts).unwrap_or_default();
        if !levels.iter().any(|l| l == level.trim()) {
            return format!("error: the model takes {levels:?}");
        }
        self.set_effort(Some(level.trim().to_owned()), cx);
        "ok".into()
    }

    /// Ask to rewind to the `n`th message the user sent (from 1), as its button does.
    pub fn debug_rewind(&mut self, n: &str, window: &mut Window, cx: &mut Context<Self>) -> String {
        let Ok(n) = n.trim().parse::<usize>() else { return "error: chat-rewind N".into() };
        let users: Vec<usize> =
            self.t.entries.iter().enumerate().filter(|(_, e)| matches!(e, Entry::User { .. })).map(|(i, _)| i).collect();
        let Some(&ix) = n.checked_sub(1).and_then(|k| users.get(k)) else { return format!("error: {} messages", users.len()) };
        if !self.rewindable(ix) {
            return "error: not rewindable".into();
        }
        self.ask_rewind(ix, window, cx);
        "ok".into()
    }

    pub fn debug_trust(&mut self, cx: &mut Context<Self>) {
        self.trust_folder(cx);
    }

    pub fn debug_state(&self, cx: &App) -> String {
        let rows: Vec<String> = self.rows.iter().map(|r| format!("{r:?}")).collect();
        let slash = self.slash_matches(cx).map(|m| m.iter().take(SLASH_ROWS).map(|c| c.0.clone()).collect::<Vec<_>>());
        format!(
            "fork={:?} queue={:?} trusted={} busy={} live={} chat={:?} mode={} model={:?} picked={:?} effort={:?} commands={} models={} slash={:?}@{} session={} entries={} open={:?} scrolls={:?} rows=[{}]",
            self.fork,
            self.queue.iter().map(|q| format!("{}{}", if q.editor.is_some() { "*" } else { "" }, q.text)).collect::<Vec<_>>(),
            self.trusted,
            self.t.busy,
            self.live,
            self.chat_id,
            self.mode.as_str(),
            self.t.model,
            self.model_picked,
            self.effort_picked,
            self.t.commands.len(),
            self.t.models.len(),
            slash,
            self.slash,
            self.session,
            self.t.entries.len(),
            self.open,
            self.scrolls.borrow().iter().map(|(k, h)| format!("{k} {}/{}", h.offset().y, h.max_offset().y)).collect::<Vec<_>>(),
            rows.join(", ")
        )
    }

    pub fn debug_mode(&mut self, mode: &str, cx: &mut Context<Self>) -> String {
        match PermissionMode::parse(mode.trim()) {
            Some(m) => {
                self.set_mode(m, cx);
                "ok".into()
            },
            None => format!("error: unknown mode {mode:?}"),
        }
    }

    pub fn debug_answer(&mut self, how: &str, cx: &mut Context<Self>) -> String {
        let Some(ix) = self.t.entries.iter().rposition(|e| matches!(e, Entry::Ask(a) if a.answer.is_none())) else {
            return "error: no open request".into();
        };
        let answer = match how.trim() {
            "allow" => Answer::Allow,
            "session" => Answer::AllowSession,
            "deny" => Answer::Deny,
            other => match other.strip_prefix("words ") {
                Some(words) => Answer::DenyWith(words.to_owned()),
                None => return format!("error: unknown answer {other:?}"),
            },
        };
        self.answer(ix, answer, cx);
        "ok".into()
    }
}

/// The `commands` (name, description) whose name holds `query`, ignoring
/// case: those it starts first.
/// A command the chat runs itself, as Orca's native chat does, in place of
/// the agent's of the same name.
struct OwnCommand {
    name: &'static str,
    about: &'static str,
    /// Shown in the slash list (an alias only works typed).
    listed: bool,
}

const OWN_COMMANDS: &[OwnCommand] = &[
    OwnCommand { name: "resume", about: "Open Session History", listed: true },
    OwnCommand { name: "sessions", about: "Open Session History", listed: false },
    OwnCommand { name: "model", about: "Choose the model", listed: true },
    OwnCommand { name: "effort", about: "Choose reasoning effort", listed: true },
    OwnCommand { name: "plan", about: "Switch to Plan mode", listed: true },
    OwnCommand { name: "fork", about: "Fork this chat from its latest response", listed: true },
    OwnCommand { name: "side", about: "Ask a side question in a fork beside this chat", listed: true },
    OwnCommand { name: "btw", about: "Ask a side question in a fork beside this chat", listed: true },
    OwnCommand { name: "mcp", about: "Manage MCP servers", listed: true },
    OwnCommand { name: "usage", about: "Show plan usage limits", listed: true },
    OwnCommand { name: "new", about: "Start a new chat", listed: true },
];

/// What the tray over the message box shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayKind {
    /// The agent's MCP servers (`/mcp`).
    Mcp,
    /// The plan's usage limits (`/usage`).
    Usage,
}

/// The tray `/mcp` and `/usage` open over the message box, as Orca's.
struct Tray {
    kind: TrayKind,
    /// Its question waits for the agent's answer.
    loading: bool,
    servers: Vec<tern_chat::McpServer>,
    /// The servers an order (toggle, reconnect, sign in) runs on.
    pending: HashSet<String>,
    usage: Option<tern_chat::Usage>,
    error: Option<String>,
    /// A sign-in waiting for the address the browser ended on.
    callback: Option<Callback>,
}

struct Callback {
    server: String,
    /// Made once drawn (it needs the window).
    input: Option<Entity<InputState>>,
    _sub: Option<Subscription>,
}

impl Tray {
    fn new(kind: TrayKind) -> Self {
        Self { kind, loading: true, servers: Vec::new(), pending: HashSet::new(), usage: None, error: None, callback: None }
    }
}

/// `max` as `Max`.
fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// A usage limit as Tern's usage panel holds one, to draw it the same way.
fn panel_limit(l: &tern_chat::UsageLimit) -> crate::usage::Limit {
    let (short, length) = match l.label.as_str() {
        "Session" => ("5h".to_owned(), Duration::from_secs(5 * 3600)),
        "Weekly" => ("W".to_owned(), Duration::from_secs(7 * 24 * 3600)),
        other => (other.rsplit(" · ").next().unwrap_or(other).to_owned(), Duration::from_secs(7 * 24 * 3600)),
    };
    crate::usage::Limit {
        name: l.label.clone(),
        short,
        used: l.percent as f32,
        resets_at: l.resets_at.map(|ms| std::time::UNIX_EPOCH + Duration::from_millis(ms)),
        length,
    }
}

fn command_matches(commands: &[(String, String)], query: &str) -> Vec<(String, String)> {
    let query = query.to_lowercase();
    let (mut first, mut then): (Vec<_>, Vec<_>) = (Vec::new(), Vec::new());
    for c in commands {
        let name = c.0.to_lowercase();
        if name.starts_with(&query) {
            first.push(c.clone());
        } else if name.contains(&query) {
            then.push(c.clone());
        }
    }
    first.extend(then);
    first
}

/// How a request reads (see [`ChatView::ask_look`]).
struct AskLook {
    title: String,
    about: String,
    detail: String,
    tool: String,
    plan: Option<String>,
}

/// What option `o` of question `q` of `AskUserQuestion` request `ask` means.
fn option_about(ask: &Ask, q: usize, o: usize) -> String {
    ask.input.pointer(&format!("/questions/{q}/options/{o}/description")).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// A tool call made of a permission request, to word it.
fn tool_for(ask: &Ask) -> tern_chat::Tool {
    tern_chat::Tool::new(ask.tool_name.clone(), ask.input.clone())
}

/// Where `account`'s Claude saved conversation `id` started in `root`.
/// Claude's Markdown, whose links open only when they are web pages (a
/// reply can carry links from pages Claude read).
/// A permission mode's icon, name and what it does, as the chat shows them.
pub fn mode_look(mode: PermissionMode) -> (&'static str, &'static str, &'static str) {
    match mode {
        PermissionMode::Default => ("hand", "Ask for approval", "Asks before edits and commands your settings don't allow"),
        PermissionMode::AcceptEdits => ("file-pen-line", "Accept edits", "Approves file edits and file commands; asks for the rest"),
        PermissionMode::Auto => ("shield-check", "Approve for me", "Reviews approval requests for you"),
        PermissionMode::Plan => ("pencil-ruler", "Plan", "Plans first, and changes nothing until you approve the plan"),
        PermissionMode::Bypass => ("shield-alert", "Full access", "Never asks before edits or commands"),
    }
}

/// The menu of permission modes `modes`, `current` checked: one picked goes to `set`.
pub fn mode_menu(
    m: PopupMenu,
    current: PermissionMode,
    modes: &[PermissionMode],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    set: impl Fn(PermissionMode, &mut App) + Clone + 'static,
) -> PopupMenu {
    let entries = modes
        .iter()
        .map(|&mode| {
            let (icon, label, detail) = mode_look(mode);
            template::Scope::default()
                .var("icon", icon)
                .var("label", label)
                .var("detail", detail)
                .var("on", mode == current)
                .var("warn", mode == PermissionMode::Bypass)
        })
        .collect();
    let modes = modes.to_vec();
    let items: template::MenuItems = Rc::new(move |name, entry| {
        let mode = *modes.get(entry.filter(|_| name == "pick")?)?;
        let set = set.clone();
        Some(Rc::new(move |_, _, cx| set(mode, cx)))
    });
    template::menu("menu.chat_mode", template::Scope::new("chat-mode").list("modes", entries), m, items, window, cx)
}

/// How long a turn took, as its bar says it: "12s", "3m 4s", "1h 2m 3s".
/// A task's line in a list: its status icon and name, or `label` (what
/// changed) for an update's line.
fn task_scope(task: &tasks::Task, label: Option<String>) -> template::Scope {
    let struck = label.is_none() && matches!(task.status, tasks::TaskStatus::Completed | tasks::TaskStatus::Skipped);
    template::Scope::default()
        .var("icon", task.icon())
        .var("label", label.unwrap_or_else(|| task.label().to_owned()))
        .var("active", task.status == tasks::TaskStatus::InProgress)
        .var("failed", task.status == tasks::TaskStatus::Failed)
        .var("struck", struck)
}

/// A message's time as Orca shows it: today's time, "Yesterday 10:04 AM",
/// the day this year, else the day and year; and the whole date for its
/// tooltip. Empty for a message with no time.
fn message_time(at: Option<u64>) -> (String, String) {
    let Some(when) = at.and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64)) else { return Default::default() };
    let when = when.with_timezone(&chrono::Local).naive_local();
    let today = chrono::Local::now().date_naive();
    (time_label(when, today), when.format("%A, %B %-d, %Y at %-I:%M:%S %p").to_string())
}

fn time_label(when: chrono::NaiveDateTime, today: chrono::NaiveDate) -> String {
    use chrono::Datelike as _;
    let time = when.format("%-I:%M %p");
    let day = when.date();
    if day == today {
        time.to_string()
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday {time}")
    } else if day.year() == today.year() {
        when.format("%b %-d, %-I:%M %p").to_string()
    } else {
        when.format("%b %-d, %Y, %-I:%M %p").to_string()
    }
}

/// A message's time (frame `time`) with its whole date as a tooltip.
fn time_tip(d: Div, row: usize, full: &str) -> AnyElement {
    if full.is_empty() {
        return d.into_any_element();
    }
    let full = SharedString::from(full.to_owned());
    d.id(("chat-time", row))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx))
        .into_any_element()
}

fn turn_time(ms: u64) -> String {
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

/// Image `at` of `images` filling its box: a click shows it large (see
/// [`crate::image_viewer`]), from where chat `me` opens it in a tab.
fn thumb(images: &Rc<Vec<Shown>>, at: usize, me: &WeakEntity<ChatView>) -> AnyElement {
    let image = images[at].image.clone();
    let (images, me) = (images.clone(), me.clone());
    div()
        .id(("chat-thumb", Arc::as_ptr(&image) as usize))
        .relative()
        .size_full()
        // `Cover` draws all of the image: what is beyond the box is cut here.
        .overflow_hidden()
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let me = me.clone();
            let open = Rc::new(move |path: PathBuf, _: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |_, cx| cx.emit(ChatEvent::OpenFile(path)));
            });
            crate::image_viewer::show(images.clone(), at, open, window, cx);
        })
        // Out of the flow: its own shape (a tall image) would stretch it past the box.
        .child(img(ImageSource::Image(image)).absolute().inset_0().size_full().object_fit(ObjectFit::Cover))
        .into_any_element()
}

/// `d` scrolling up and down by itself. The chat stays still while it can
/// move, and goes on from its ends: its mask takes the wheel before the
/// chat's own (`MessageScroller`'s), as a code block's does.
pub fn scroll_box(d: Div, id: String, handle: ScrollHandle) -> AnyElement {
    let id = SharedString::from(id);
    let mask = ScrollableMask::new(Axis::Vertical, &handle).id(id.clone());
    // Always there when the text is longer than its box: it says there is more.
    let bar = Scrollbar::vertical(&handle).id(SharedString::from(format!("{id}-bar"))).mode(ScrollbarMode::Always);
    div().relative().min_w_0().child(d.id(id).overflow_y_scroll().track_scroll(&handle)).child(mask).child(bar).into_any_element()
}

/// The `@word` that ends at byte `cursor` of `text`: what follows its `@`,
/// and its byte range from the `@`.
fn mention_at(text: &str, cursor: usize) -> Option<(String, std::ops::Range<usize>)> {
    let before = text.get(..cursor)?;
    let start = before.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
    let query = before[start..].strip_prefix('@')?;
    (!query.starts_with('"')).then(|| (query.to_owned(), start..cursor))
}

/// The paths of `files` (shortest first) that `query` fuzzy matches, best
/// first, at most [`MENTION_HITS`].
fn mention_hits(query: &str, files: &[String]) -> Vec<String> {
    if query.is_empty() {
        return files.iter().take(MENTION_HITS).cloned().collect();
    }
    let mut found: Vec<(i32, usize)> =
        files.iter().enumerate().filter_map(|(i, p)| tern_fs::fuzzy::score(query, p).map(|(s, _)| (s, i))).collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found.into_iter().take(MENTION_HITS).map(|(_, i)| files[i].clone()).collect()
}

fn markdown(id: SharedString, text: impl Into<SharedString>, cx: &App) -> TextView {
    markdown_extras(TextView::markdown(id, text.into()), cx)
}

/// What a copy button copied, to show its check: the copied text's hash.
fn copy_key(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// A code block's copy key: its reply and place.
fn code_key(at: usize, block: usize) -> u64 {
    let mut h = DefaultHasher::new();
    ("code", at, block).hash(&mut h);
    h.finish()
}

/// A model's id as its name reads: `claude-opus-5-5` → `Opus 5.5` (a date
/// or a context size after it dropped); other makers' ids as they are.
fn model_name(id: &str) -> String {
    let Some(rest) = id.strip_prefix("claude-").filter(|r| r.is_ascii()) else { return id.to_owned() };
    let rest = rest.split('[').next().unwrap_or(rest);
    let number = |p: &&str| p.len() < 8 && p.chars().all(|c| c.is_ascii_digit());
    let version: Vec<&str> = rest.split('-').filter(number).collect();
    let words: Vec<String> = rest
        .split('-')
        .filter(|p| !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit()))
        .map(|p| p[..1].to_uppercase() + &p[1..])
        .collect();
    if words.is_empty() {
        return id.to_owned();
    }
    format!("{} {}", words.join(" "), version.join(".")).trim_end().to_owned()
}

/// A token count as Orca writes it: 950, 45.2k, 1M.
pub fn token_count(n: u64) -> String {
    let trim = |s: String| s.strip_suffix(".0").map(str::to_owned).unwrap_or(s);
    if (n as f64 / 100.).round() >= 10_000. {
        format!("{}M", trim(format!("{:.1}", n as f64 / 1_000_000.)))
    } else if n >= 1_000 {
        format!("{}k", trim(format!("{:.1}", n as f64 / 1_000.)))
    } else {
        n.to_string()
    }
}

/// The byte ranges where `query` is in `text`, apart; ASCII letters match
/// either case.
fn find_in(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let (t, q) = (text.as_bytes(), query.as_bytes());
    let mut out = Vec::new();
    if q.is_empty() || q.len() > t.len() {
        return out;
    }
    let mut i = 0;
    while i + q.len() <= t.len() {
        if t[i..i + q.len()].eq_ignore_ascii_case(q) && text.is_char_boundary(i) && text.is_char_boundary(i + q.len()) {
            out.push(i..i + q.len());
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

/// A chat's Markdown: web links open, code blocks have their Copy and go
/// with the chat's text size.
fn markdown_extras(view: TextView, cx: &App) -> TextView {
    // The theme's code size in rems: by itself it is in pixels, the same
    // whatever the rem the chat is drawn at.
    let code = rems(cx.theme().mono_font_size / cx.theme().font_size);
    view.style(TextViewStyle::default().code_block(StyleRefinement::default().text_size(code)))
        .on_link_click(|url, ev, window, cx| {
            if web_url(url) {
                crate::browser::open(url, crate::browser::system_held(&ev.modifiers()), window, cx);
            }
        })
        // Each code block has its language and a Copy of its own (`chat.code`);
        // a reply's blocks also wrap (`ChatView::code_blocks`).
        .code_block_actions(|block, _, cx| {
            let code = block.code();
            let lang = block.lang().unwrap_or_default();
            let sans = cx.theme().font_family.to_string();
            let scope = template::Scope::default().var("lang", lang.as_ref()).var("sans", sans);
            template::render(
                "chat.code",
                scope,
                &mut |name, _, f| match (name, f) {
                    ("copy_code", Framed::Button(b)) => {
                        let code = code.clone();
                        b.on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()))).into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            )
        })
}

/// `url` is a web page (`http` or `https`): what a chat may open from what
/// Claude or an MCP server sent, not a file or another app's scheme.
fn web_url(url: &str) -> bool {
    let scheme = url.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https")) && url[url.find(':').unwrap_or(0)..].starts_with("://")
}

/// Where the daemon keeps conversation `session`'s MCP forms, which Claude
/// doesn't save (see `ChatSpec::record`).
pub(crate) fn record_path(session: &str) -> Option<PathBuf> {
    let safe = !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    safe.then(|| crate::dirs::data().join("chats").join(format!("{session}.jsonl")))
}

pub(crate) fn saved_path(agent: &str, account: &str, root: &std::path::Path, id: &str) -> Option<PathBuf> {
    tern_chat::sessions::transcript_path(agent, &agent_config(agent, account)?, root, id)
}

/// The config folder `agent` (running as `account`) saves its conversations under.
pub fn agent_config(agent: &str, account: &str) -> Option<PathBuf> {
    if agent == tern_agent::CODEX { Some(tern_chat::codex::rollout::codex_home()) } else { accounts::claude_dir(account) }
}

/// One of [`OWN_COMMANDS`] typed as the whole message: its name and what
/// follows it (`/resume [search]`); None for any other text.
fn own_command(text: &str) -> Option<(&'static str, &str)> {
    let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let name = first.strip_prefix('/')?;
    OWN_COMMANDS.iter().find(|c| c.name.eq_ignore_ascii_case(name)).map(|c| (c.name, rest.trim()))
}

/// An unseen element over its parent that has `set` keep where that is
/// drawn, when neither its width nor its top is as it `was`.
fn tell_spot(
    me: &WeakEntity<ChatView>,
    was: (Option<Pixels>, Option<Pixels>),
    set: fn(&mut ChatView, Bounds<Pixels>),
) -> impl IntoElement + use<> {
    let me = me.clone();
    canvas(
        move |b, _, cx| {
            if was.0 != Some(b.size.width) && was.1 != Some(b.top()) {
                // A change told while drawing would not draw again.
                cx.defer(move |cx| {
                    let _ = me.update(cx, |this, cx| {
                        set(this, b);
                        cx.notify();
                    });
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_form_inputs(window, cx);
        self.ensure_tray_input(window, cx);
        self.sync_prompt(window, cx);
        // Shown with its box focused when a turn ends: seen.
        if self.done_unseen && self.input.focus_handle(cx).is_focused(window) {
            cx.defer_in(window, |this, _, cx| this.looked(cx));
        }
        let scale = chat_settings::scale(cx);
        if self.text_rem != scale.text {
            // Larger or smaller text: no row is as tall as it was.
            if self.text_rem != Pixels::ZERO {
                self.scroller.update(cx, |s, cx| s.remeasure(cx));
            }
            self.text_rem = scale.text;
        }
        let lane = crate::style::el("chat.lane", cx).px("max_width");
        // Only what the card would lie over moves.
        let clear = self.rows.is_empty() && self.foot.is_none_or(|top| top > self.card_end);
        let room = if clear { Pixels::ZERO } else { self.room };
        let inset = self.width.map_or(Pixels::ZERO, |w| details_card::inset(w, lane, room));
        if self.inset != inset {
            // Narrower or wider rows: they break elsewhere.
            self.scroller.update(cx, |s, cx| s.remeasure(cx));
            self.inset = inset;
        }
        let me = cx.entity().downgrade();
        let empty = self.rows.is_empty();
        let list = (!empty).then(|| {
            let me = me.clone();
            MessageScroller::new("chat-timeline", self.scroller.clone(), move |ix, _, cx| {
                me.upgrade().map_or_else(|| div().into_any_element(), |v| v.read(cx).render_row(ix, &me, cx))
            })
            // The rows' templates space them (`chat.row`, `chat.work`); the
            // scroller's own gap and inset would add to it.
            .with_row_style(StyleRefinement::default().pl_0().pr(inset).pb_0())
            // Centered on the conversation, not on the window.
            .with_jump_button_style(StyleRefinement::default().mr(inset))
            .size_full()
        });
        let list = list.map(|l| chat_settings::with_rem(scale.text, l));
        // The popups over the box stay at the window's size.
        let rem = cx.theme().font_size;
        let typed = !self.input.read(cx).value().trim().is_empty() || !self.attachments.is_empty();
        let images: Rc<Vec<Shown>> =
            Rc::new(self.attachments.iter().map(|a| Shown { image: a.image.clone(), name: a.name.clone().into() }).collect());
        let attachments = self
            .attachments
            .iter()
            .enumerate()
            .map(|(at, a)| template::Scope::default().var("name", a.name.as_str()).slot("thumb", thumb(&images, at, &me)))
            .collect();
        // Drawn over the empty box in its placeholder's place: it is cut to
        // the box's width, with the key that takes it after it.
        let suggestion = self.suggestion(cx).map(|s| s.replace('\n', " "));
        if self.offering != suggestion.is_some() {
            self.offering = suggestion.is_some();
            let placeholder = if self.offering { "" } else { PLACEHOLDER };
            self.input.update(cx, |i, cx| i.set_placeholder(placeholder, window, cx));
        }
        let input = Textarea::new(&self.input).appearance(false);
        let input = match &suggestion {
            Some(s) => input.aria_label(format!("Suggested: {s}")),
            None => input,
        };
        let input = chat_settings::with_rem(scale.text, input);
        let suggestion = suggestion.map(|s| {
            let me = me.clone();
            let drawn = template::render(
                "chat.suggestion",
                template::Scope::default().var("text", s),
                &mut |name, _, f| match (name, f) {
                    ("take", Framed::Box(d)) => d
                        .id("chat-suggestion-take")
                        .cursor_pointer()
                        .on_click(on_event(&me, |this, _: &ClickEvent, window, cx| {
                            this.take_suggestion(window, cx);
                        }))
                        .into_any_element(),
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            chat_settings::with_rem(scale.text, drawn)
        });
        let docked = tasks::docked(&self.t.entries);
        let mentions = self.mention_matches(cx);
        let (mention_rows, mention_first) = match &mentions {
            Some(m) => {
                let pick = self.mention.min(m.len().saturating_sub(1));
                let first = (pick + 1).saturating_sub(SLASH_ROWS);
                let rows = m
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(SLASH_ROWS)
                    .map(|(i, path)| {
                        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
                        template::Scope::default().var("name", name).var("dir", dir).var("on", i == pick)
                    })
                    .collect();
                (rows, first)
            },
            None => (Vec::new(), 0),
        };
        let slash = self.slash_matches(cx);
        // The window of matches around the picked one.
        let (commands, first) = match &slash {
            Some(m) => {
                let pick = self.slash.min(m.len().saturating_sub(1));
                let first = (pick + 1).saturating_sub(SLASH_ROWS);
                let rows = m
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(SLASH_ROWS)
                    .map(|(i, (name, about))| {
                        template::Scope::default().var("name", name.as_str()).var("description", about.as_str()).var("on", i == pick)
                    })
                    .collect();
                (rows, first)
            },
            None => (Vec::new(), 0),
        };
        let agent = AgentId::new(self.driver.agent());
        let caps = self.driver.caps();
        let mut scope = template::Scope::new("chat");
        let context = self.context_shown();
        if let Some(shown) = &context {
            scope = shown.scope(scope);
        }
        let context_open = self.context_open && context.is_some();
        if let Some(shown) = context.filter(|_| context_open) {
            self.context_card.update(cx, |c, _| c.show(shown));
        }
        let scope = scope
            .var("empty", empty)
            .var("inset", f64::from(f32::from(inset)))
            .var("busy", self.t.busy)
            .var("typed", typed)
            .var("agent", crate::agents::agent_name(&agent))
            .var("agent_short", crate::agents::agent_short_name(&agent))
            .var("project", self.project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .var("can_mode", caps.permission_modes)
            .var("can_model", caps.models || (empty && self.movable))
            .var("can_attach", caps.images)
            .var("can_stop", caps.interrupt)
            .var("mode_icon", mode_look(self.mode).0)
            .var("mode_label", mode_look(self.mode).1)
            .var("plan", caps.permission_modes && self.mode == PermissionMode::Plan)
            .var("stops", self.t.busy && !typed && caps.interrupt)
            .var(
                "send_tip",
                match (self.t.busy, caps.steer) {
                    (true, true) => format!("Queue (Enter) · send now ({})", crate::platform::shortcut("⌘↩")),
                    (true, false) => "Queue (Enter)".to_owned(),
                    (false, _) => "Send (Enter)".to_owned(),
                },
            )
            .var("context_card", context_open)
            .slot_opt("context_card", context_open.then(|| chat_settings::with_rem(rem, self.context_card.clone())))
            .slot_opt("usage", self.usage.clone())
            .var("mono", crate::platform::terminal_font(cx))
            .var("model", self.model_label(cx))
            .var("effort", self.effort(cx).as_deref().map(model_picker::effort_label).unwrap_or_default())
            .var("fast", self.fast)
            .var("ultracode", self.ultracode)
            .var("picker", self.picker.is_some())
            .slot_opt("model_picker", self.picker.as_ref().map(|(p, _)| chat_settings::with_rem(rem, p.clone())))
            .slot("agent_icon", crate::agents::agent_icon(&agent, cx.theme()))
            .var("movable", self.movable)
            .var("place", empty && self.movable && self.can_worktree)
            .var("in_worktree", self.in_worktree)
            .var("new_worktree", self.new_worktree)
            .var("preparing", self.preparing)
            .var("branch", self.branch.clone().unwrap_or_default())
            .var("base", self.base.clone().or_else(|| self.branch.clone()).unwrap_or_default())
            .var("mentioning", mentions.is_some())
            .var("mention_loading", self.files.is_empty() && self._files.is_some())
            .var("mention_matched", mentions.as_ref().is_some_and(|m| !m.is_empty()))
            .list("mentions", mention_rows)
            .var("slash", slash.is_some() && mentions.is_none())
            .var("slash_loading", self.t.commands.is_empty())
            .var("matched", slash.as_ref().is_some_and(|m| !m.is_empty()))
            .list("commands", commands)
            .var("attached", !self.attachments.is_empty())
            .list("attachments", attachments)
            .var("finding", self.find.is_some())
            .var(
                "find_count",
                match &self.find {
                    Some(f) if f.input.read(cx).value().is_empty() => String::new(),
                    Some(f) if f.hits.is_empty() => "No results".to_owned(),
                    Some(f) => format!("{}/{}", f.at + 1, f.hits.len()),
                    None => String::new(),
                },
            )
            .var("find_hits", self.find.as_ref().is_some_and(|f| !f.hits.is_empty()))
            .slot_opt("find_input", self.find.as_ref().map(|f| Input::new(&f.input).appearance(false).small()))
            .var("tasks_docked", docked.is_some())
            .var("tasks_open", self.tasks_open)
            .var("tasks_progress", docked.as_ref().map_or_else(String::new, |l| format!("{}/{}", l.completed(), l.tasks.len())))
            .var("dock_explanation", docked.as_ref().and_then(|l| l.explanation.clone()).unwrap_or_default())
            .list("dock_tasks", docked.as_ref().map_or_else(Vec::new, |l| l.tasks.iter().map(|t| task_scope(t, None)).collect()))
            .var("queue_paused", !self.queue.is_empty() && !self.t.busy)
            .var("queue_title", format!("Paused · {} waiting", self.queue.len()))
            .slot_opt("list", list)
            .var("untrusted", !may_start_asked(self.driver.agent(), self.trusted) && self.chat_id.is_none())
            .var("folder", crate::dirs::tilde(&self.root))
            .slot("input", input)
            .var("suggested", suggestion.is_some())
            .slot_opt("suggestion", suggestion);
        let scope = self.prompt_scope(scope, cx);
        let scope = self.tray_scope(scope);
        let chat = template::render(
            "chat",
            scope,
            &mut |name, item, f| match (name, f) {
                // Over the message box, the slash command list takes the keys
                // that move and pick in it while it shows.
                ("chat", Framed::Box(d)) => d
                    .key_context("ChatView")
                    .child(tell_spot(&me, (self.width, None), |this, b| {
                        this.width = Some(b.size.width);
                    }))
                    .on_action(on_event(&me, |this, _: &FindInChat, window, cx| this.open_find(window, cx)))
                    .on_drop(on_event(&me, |this, paths: &ExternalPaths, window, cx| {
                        this.attach_paths(paths.paths(), window, cx);
                    }))
                    // Images on the clipboard are attached; text goes on to the box.
                    .capture_action(on_event(&me, |this, _: &Paste, window, cx| {
                        if this.paste_images(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MoveUp, window, cx| {
                        if this.mention_step(-1, cx) || this.slash_step(-1, cx) || this.recall_step(true, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MoveDown, window, cx| {
                        if this.mention_step(1, cx) || this.slash_step(1, cx) || this.recall_step(false, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &IndentInline, window, cx| {
                        if this.mention_complete(None, window, cx)
                            || this.slash_complete(false, window, cx)
                            || this.take_suggestion_by_key(window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MoveRight, window, cx| {
                        if this.take_suggestion_by_key(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, e: &Enter, window, cx| {
                        if !e.shift && (this.mention_complete(None, window, cx) || this.slash_complete(true, window, cx)) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &Escape, window, cx| {
                        // Esc while a queued message is edited cancels the edit.
                        if this.tray.take().is_some() {
                            cx.stop_propagation();
                            cx.notify();
                        } else if this.queue.iter().any(|q| q.editor.is_some()) {
                            this.end_queue_edit(false, cx);
                            cx.stop_propagation();
                        } else if this.mention_matches(cx).is_some() {
                            this.mention_dismissed = Some(this.input.read(cx).value().to_string());
                            cx.stop_propagation();
                            cx.notify();
                        } else if this.slash_matches(cx).is_some() {
                            this.slash_dismissed = Some(this.input.read(cx).value().to_string());
                            cx.stop_propagation();
                            cx.notify();
                        } else if this.prompt_escape(window, cx) || this.drop_suggestion(window, cx) {
                            cx.stop_propagation();
                        } else if this.t.busy && this.driver.caps().interrupt {
                            // Escape stops the agent, as in its terminal.
                            this.stop(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .into_any_element(),
                ("foot", Framed::Box(d)) => d
                    .relative()
                    .child(tell_spot(&me, (None, self.foot), |this, b| {
                        this.foot = Some(b.top());
                    }))
                    .into_any_element(),
                ("context", Framed::Box(d)) => d
                    .id("chat-context")
                    .on_hover(on_event(&me, |this: &mut Self, on: &bool, window, cx| this.hover_context(*on, false, window, cx)))
                    .into_any_element(),
                ("context_card", Framed::Box(d)) => d
                    .id("chat-context-card")
                    .occlude()
                    .on_hover(on_event(&me, |this: &mut Self, on: &bool, window, cx| this.hover_context(*on, true, window, cx)))
                    .into_any_element(),
                ("find", Framed::Box(d)) => d
                    .capture_action(on_event(&me, |this, _: &Escape, window, cx| {
                        this.close_find(window, cx);
                        cx.stop_propagation();
                    }))
                    .into_any_element(),
                ("find_prev", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.find_step(-1, cx))).into_any_element()
                },
                ("find_next", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.find_step(1, cx))).into_any_element()
                },
                ("find_close", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.close_find(window, cx))).into_any_element()
                },
                ("tasks_fold", Framed::Box(d)) => d
                    .id("chat-tasks-fold")
                    .cursor_pointer()
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.tasks_open = !this.tasks_open;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("tasks_scroll", Framed::Box(d)) => d.id("chat-tasks-list").overflow_y_scroll().into_any_element(),
                ("tray_scroll", Framed::Box(d)) => d.id("chat-tray-list").overflow_y_scroll().into_any_element(),
                ("tray_refresh", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.ask_tray(cx))).into_any_element()
                },
                ("tray_close", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.tray = None;
                        cx.notify();
                    }))
                    .into_any_element(),
                (order @ ("mcp_toggle" | "mcp_reconnect" | "mcp_sign_in"), Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    let order: &'static str = match order {
                        "mcp_toggle" => "toggle",
                        "mcp_reconnect" => "reconnect",
                        _ => "sign_in",
                    };
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.mcp_order(at, order, cx)))
                        .into_any_element()
                },
                ("mcp_callback_send", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.mcp_callback_send(cx))).into_any_element()
                },
                ("queue_clear", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.queue.clear();
                        this.refresh(cx);
                    }))
                    .into_any_element(),
                ("queue_resume", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.send_queued(0, cx))).into_any_element()
                },
                ("attach", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.pick_images(window, cx))).into_any_element()
                },
                ("unattach", Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        if at < this.attachments.len() {
                            this.attachments.remove(at);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
                },
                ("mention", Framed::Box(d)) => {
                    let at = mention_first + item.unwrap_or(0);
                    d.id(SharedString::from(format!("chat-mention-{at}")))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                            this.mention_complete(Some(at), window, cx);
                        }))
                        .into_any_element()
                },
                ("command", Framed::Box(d)) => {
                    let at = first + item.unwrap_or(0);
                    d.id(SharedString::from(format!("chat-command-{at}")))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                            this.slash = at;
                            this.slash_complete(false, window, cx);
                            let focus = this.input.read(cx).focus_handle(cx);
                            focus.focus(window, cx);
                        }))
                        .into_any_element()
                },
                ("fade", Framed::Box(d)) => {
                    // T3 Code's easing, in bands: a gradient has two stops.
                    const EASE: [(f32, f32); 7] = [(0., 1.), (2., 0.9), (6., 0.7), (10., 0.42), (15., 0.18), (20., 0.04), (24., 0.)];
                    let el = crate::style::el("chat.fade", cx);
                    let (color, scale) = (el.color("color"), f32::from(el.px("height")) / 24.);
                    let bands = EASE.windows(2).map(|w| {
                        let ((from, a), (to, b)) = (w[0], w[1]);
                        let fill = linear_gradient(180., linear_color_stop(color.opacity(a), 0.), linear_color_stop(color.opacity(b), 1.));
                        div().absolute().left_0().right_0().top(px(from * scale)).h(px((to - from) * scale)).bg(fill)
                    });
                    d.children(bands).into_any_element()
                },
                ("place_where", Framed::Button(b)) => Self::place_menu(b, &self.root, self.new_worktree, &me),
                ("place_base", Framed::Button(b)) => Self::base_menu(b, &self.root, self.base.clone(), &me),
                ("model", Framed::Box(d)) => d
                    .id("chat-model")
                    .cursor_pointer()
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.toggle_picker(window, cx)))
                    .into_any_element(),
                ("picker", Framed::Box(d)) => d
                    .on_mouse_down_out(on_event(&me, |this: &mut Self, _: &MouseDownEvent, window, cx| {
                        this.close_picker(window, cx);
                        this.picker_shut = Some(Instant::now());
                    }))
                    .into_any_element(),
                ("send", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.send(false, window, cx))).into_any_element()
                },
                ("trust", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.trust_folder(cx))).into_any_element()
                },
                ("stop", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.stop(cx))).into_any_element()
                },
                ("mode", Framed::Button(b)) => {
                    let (me, current, modes) = (me.clone(), self.mode, self.modes());
                    b.dropdown_menu(move |m, window, cx| {
                        let me = me.clone();
                        mode_menu(m, current, &modes, window, cx, move |mode, cx| {
                            let _ = me.update(cx, |this, cx| this.set_mode(mode, cx));
                        })
                    })
                    .into_any_element()
                },
                ("exit_plan", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.set_mode(PermissionMode::Default, cx)))
                    .into_any_element(),
                // The open request's card.
                ("ask_allow" | "ask_allow_session" | "ask_deny", Framed::Button(b)) => {
                    let answer = match name {
                        "ask_allow" => Answer::Allow,
                        "ask_allow_session" => Answer::AllowSession,
                        _ => Answer::Deny,
                    };
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        if let Some(ix) = this.prompt() {
                            this.answer(ix, answer.clone(), cx);
                        }
                    }))
                    .into_any_element()
                },
                ("ask_deny_words", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.deny_with_words(window, cx)))
                    .into_any_element(),
                ("ask_clear", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        this.reply.update(cx, |i, cx| {
                            i.set_value("", window, cx);
                            i.focus(window, cx);
                        });
                    }))
                    .into_any_element(),
                ("ask_cancel", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.cancel_prompt(cx))).into_any_element()
                },
                ("ask_content", Framed::Box(d)) => d.id("chat-ask-content").overflow_y_scroll().into_any_element(),
                ("ask_details", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        if let Some(ix) = this.prompt() {
                            this.toggle(Open::Prompt(ix), cx);
                        }
                    }))
                    .into_any_element(),
                ("question", Framed::Box(d)) => d
                    .track_focus(&self.card_focus)
                    .on_key_down(on_event(&me, |this, e: &KeyDownEvent, window, cx| this.q_key(e, window, cx)))
                    .into_any_element(),
                ("q_option", Framed::Box(d)) => {
                    let at = item.unwrap_or(0);
                    let label = self.question().and_then(|(_, a)| a.questions().get(self.q_step).and_then(|q| q.2.get(at).cloned()));
                    d.id(SharedString::from(format!("chat-q-option-{at}")))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                            this.card_focus.focus(window, cx);
                            if let Some(label) = label.clone() {
                                this.q_pick(label, window, cx);
                            }
                        }))
                        .into_any_element()
                },
                ("q_typed", Framed::Box(d)) => d
                    .id("chat-q-typed")
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        this.answer_box.update(cx, |i, cx| i.focus(window, cx));
                    }))
                    .into_any_element(),
                ("q_prev" | "q_back", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        this.q_go(this.q_step.saturating_sub(1), window, cx)
                    }))
                    .into_any_element(),
                ("q_next", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.q_go(this.q_step + 1, window, cx)))
                    .into_any_element(),
                ("q_confirm", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.q_advance(window, cx))).into_any_element()
                },
                ("q_fold", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.q_fold(true, window, cx)))
                    .into_any_element(),
                ("q_cancel", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        if let Some(ix) = this.prompt() {
                            this.answer(ix, Answer::Deny, cx);
                        }
                    }))
                    .into_any_element(),
                ("q_strip", Framed::Box(d)) => d
                    .id("chat-q-strip")
                    .cursor_pointer()
                    .track_focus(&self.card_focus)
                    .on_key_down(on_event(&me, |this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "enter" {
                            this.q_fold(false, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.q_fold(false, window, cx)))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        chat_settings::with_rem(scale.ui, chat)
    }
}

/// Where a sent image's bytes are: the same image (`thumbs` holds the bytes, so
/// the address isn't reused while it is kept).
fn thumb_key(image: &UserImage) -> usize {
    image.bytes.as_ptr() as usize
}

/// Whether `agent` may start once the user asks something of it, in a folder
/// that is `trusted` or not. Claude Code headless runs the folder's hooks
/// with no question of its own, so a chat asks first (template `chat.trust`).
/// For the others, sending to them is the user's word.
fn may_start_asked(agent: &str, trusted: bool) -> bool {
    trusted || agent != tern_agent::CLAUDE
}

#[cfg(test)]
mod tests {
    use super::{Holder, Row, command_matches, find_in, may_start_asked, mention_at, mention_hits, row_changes, time_label, web_url};

    #[test]
    fn a_growing_reply_is_remeasured_in_place_not_replaced() {
        // The streamed reply (row 1) changed; the activity row after it stays.
        let old = [Row::User(0), Row::Text { ix: 1, holder: Holder::No }, Row::Activity];
        assert_eq!(row_changes(&old, &[1, 2, 3], &old, &[1, 9, 3]), (1..2, 3..3, 0));
    }

    #[test]
    fn rows_that_differ_are_replaced_after_the_ones_kept() {
        let old = [Row::User(0), Row::Text { ix: 1, holder: Holder::No }, Row::Activity];
        let new = [Row::User(0), Row::Text { ix: 1, holder: Holder::No }, Row::Diff(0)];
        assert_eq!(row_changes(&old, &[1, 2, 3], &new, &[1, 9, 4]), (1..2, 2..3, 1));
        // A row added at the end: nothing remeasured, one row inserted.
        let new = [Row::User(0), Row::Text { ix: 1, holder: Holder::No }, Row::Activity, Row::Diff(0)];
        assert_eq!(row_changes(&old, &[1, 2, 3], &new, &[1, 2, 3, 4]), (3..3, 3..3, 1));
        // Nothing changed.
        assert_eq!(row_changes(&old, &[1, 2, 3], &old, &[1, 2, 3]), (3..3, 3..3, 0));
    }

    #[test]
    fn model_ids_read_as_names() {
        for (id, name) in [
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-opus-5-5[1m]", "Opus 5.5"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("claude-fable-5", "Fable 5"),
            ("gpt-5.2-codex", "gpt-5.2-codex"),
            ("claude-é", "claude-é"),
        ] {
            assert_eq!(super::model_name(id), name);
        }
    }

    #[test]
    fn message_times_read_as_orca_shows_them() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let at = |y, m, d, h, min| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, min, 5).unwrap();
        assert_eq!(time_label(at(2026, 12, 16, 10, 4), today), "10:04 AM");
        assert_eq!(time_label(at(2026, 12, 16, 15, 30), today), "3:30 PM");
        assert_eq!(time_label(at(2026, 12, 15, 0, 7), today), "Yesterday 12:07 AM");
        assert_eq!(time_label(at(2026, 3, 2, 9, 0), today), "Mar 2, 9:00 AM");
        assert_eq!(time_label(at(2025, 12, 31, 23, 59), today), "Dec 31, 2025, 11:59 PM");
    }

    #[test]
    fn find_matches_apart_either_case_on_char_edges() {
        assert_eq!(find_in("Apple an apple", "apple"), [0..5, 9..14]);
        assert_eq!(find_in("aaaa", "aa"), [0..2, 2..4]);
        assert!(find_in("pear", "").is_empty());
        assert!(find_in("ab", "abc").is_empty());
        // Other letters match as they are; ASCII ones still either case.
        assert_eq!(find_in("táo Táo tÁo", "táo"), vec![0..4, 5..9]);
    }

    #[test]
    fn only_claude_waits_for_the_folder_to_be_trusted() {
        assert!(!may_start_asked(tern_agent::CLAUDE, false));
        assert!(may_start_asked(tern_agent::CLAUDE, true));
        assert!(may_start_asked(tern_agent::OPENCODE, false));
        assert!(may_start_asked(tern_agent::CODEX, false));
    }

    #[test]
    fn a_form_opens_only_web_pages() {
        assert!(web_url("https://example.com/login") && web_url("HTTP://example.com"));
        for url in ["file:///etc/passwd", "tern://session/1", "x-apple.systempreferences:com.apple", "javascript:alert(1)", "https:/x", ""]
        {
            assert!(!web_url(url), "{url}");
        }
    }

    #[test]
    fn every_tool_icon_is_bundled() {
        use gpui_kit::AssetSource as _;
        for tool in ["Read", "Edit", "Bash", "Grep", "WebFetch", "Task", "TodoWrite", "mcp__x__y", "AskUserQuestion"] {
            let icon = tern_chat::summary::icon(tool);
            let found = crate::file_icons::AppAssets.load(&format!("icons/{icon}.svg")).ok().flatten().is_some();
            assert!(found, "{tool}'s icon {icon} isn't bundled");
        }
    }

    #[test]
    fn commands_starting_with_the_query_come_first() {
        let commands: Vec<(String, String)> =
            ["review", "compact", "code-review", "Context"].iter().map(|n| ((*n).to_owned(), String::new())).collect();
        let names = |q: &str| command_matches(&commands, q).into_iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(names("co"), ["compact", "code-review", "Context"]);
        assert_eq!(names("rev"), ["review", "code-review"]);
        assert_eq!(names(""), ["review", "compact", "code-review", "Context"]);
        assert!(names("zz").is_empty());
    }

    #[test]
    fn mention_is_the_at_word_the_cursor_ends() {
        let text = "look at @src/ma and more";
        assert_eq!(mention_at(text, 15), Some(("src/ma".to_owned(), 8..15)));
        assert_eq!(mention_at(text, 9), Some((String::new(), 8..9)));
        // Past the word, or in a word with no @.
        assert_eq!(mention_at(text, 16), None);
        assert_eq!(mention_at(text, 4), None);
        // A quoted path is typed out, not looked up.
        assert_eq!(mention_at("@\"my fi", 7), None);
        assert_eq!(mention_at("é @x", 5), Some(("x".to_owned(), 3..5)));
    }

    #[test]
    fn mention_hits_best_first_shorter_first() {
        let files: Vec<String> = ["a.rs", "src/chat_view.rs", "src/view.rs"].iter().map(|s| s.to_string()).collect();
        assert_eq!(mention_hits("", &files), files);
        assert_eq!(mention_hits("chatv", &files), ["src/chat_view.rs"]);
        assert!(mention_hits("zzz", &files).is_empty());
    }
}
