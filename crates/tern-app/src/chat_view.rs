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
use gpui_kit::component::diff::{Diff, DiffAnnotation, DiffFile, DiffHunkSeparator, DiffLinePosition, DiffLineRange, DiffSide, DiffState};
use gpui_kit::component::input::{
    DeleteToBeginningOfLine, Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MovePageDown, MovePageUp, MoveRight,
    MoveUp, OutdentInline, Paste, Position, Textarea, TextareaState,
};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::scroll::{ScrollableMask, Scrollbar, ScrollbarMode};
use gpui_kit::component::speech::{SpeechError, SpeechEvent, SpeechState, SpeechStatus, SpeechWaveform};
use gpui_kit::component::text::{RangeHighlight, TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _};
use gpui_kit::*;
use serde_json::{Value, json};
use tern_agent::{AgentId, Capability};
use tern_chat::claude::task_tail::TaskTail;
use tern_chat::prompt::{self, web_url};
use tern_chat::pull_requests::{self, OpenedPr};

use crate::link_peek;
use tern_chat::timeline::{self, Open, Row, TurnFile, edited};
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
use crate::usage_view::{ContextShown, UsageEvent, UsageView};

/// How often the output files of Claude's running commands are read.
const TAIL_EVERY: Duration = Duration::from_millis(250);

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

/// How long "No speech heard" stays, as in T3 Code.
const NO_SPEECH_NOTE: Duration = Duration::from_millis(2500);

/// An image going with the next message.
struct Attachment {
    name: String,
    image: Arc<Image>,
}

actions!(chat, [FindInChat, PickModel, NextEffort, NextMode, EditQueued, PageUp, PageDown, ToStart, ToEnd, StashPrompt, Dictate]);

/// The chat's keys, T3 Code's (`packages/shared/src/keybindings.ts`): ⌘⇧M
/// the model picker, ⌘⇧E the next effort level, ⌘⇧A the next permission
/// mode, ⌥↑ edits the last queued message.
pub fn bind_keys(cx: &mut App) {
    use crate::platform::bind;
    cx.bind_keys([
        bind("cmd-f", FindInChat, Some("ChatView")),
        bind("cmd-shift-m", PickModel, Some("ChatView")),
        bind("cmd-shift-e", NextEffort, Some("ChatView")),
        bind("cmd-shift-a", NextMode, Some("ChatView")),
        bind("alt-up", EditQueued, Some("ChatView")),
        // T3 Code's composer stash.
        bind("cmd-s", StashPrompt, Some("ChatView")),
        // T3 Code's voice input.
        bind("cmd-shift-d", Dictate, Some("ChatView")),
        // Orca's reader keys: the transcript moves, whatever has the focus.
        bind("pageup", PageUp, Some("ChatView")),
        bind("pagedown", PageDown, Some("ChatView")),
        bind("cmd-home", ToStart, Some("ChatView")),
        bind("cmd-end", ToEnd, Some("ChatView")),
    ]);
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

/// The longest code block colored in the message box, and the longest
/// colored as it is typed (longer ones wait for a pause), T3 Code's.
const CODE_COLOR_MAX: usize = 20_000;
const CODE_COLOR_DEFER: usize = 2_000;

/// A message sent while the agent works: it waits for the turn to end, as
/// Orca's queue does, unless the user steers it in now.
struct Queued {
    text: String,
    attachments: Vec<Attachment>,
    /// The user's own words, not a message Tern gives the agent (a task's
    /// end): sent while a turn runs, it goes in as a steer.
    own: bool,
    /// Being edited in place: the box that holds the new text. It waits
    /// (isn't sent) until saved.
    editor: Option<(Entity<TextareaState>, Subscription)>,
}

/// What the tab tells the workspace.
#[derive(Debug, Clone)]
pub enum ChatEvent {
    /// The title changed (the first message gives it).
    Title,
    /// A side chat's "Add to chat": attach chat `id` (called `title`) to
    /// the next message of chat `parent`, its main thread (T3 Code's).
    AddToChat { parent: String, id: String, title: String },
    /// Open `agent`'s conversation `id` in a chat tab (the one a fork came
    /// from), or bring forward the tab that shows it.
    OpenSession { agent: String, id: String },
    /// Its chat in the daemon changed (started, attached, ended): the
    /// session should be saved, to attach to it after a restart.
    Chat,
    /// Its status changed (working, waiting for the user, done).
    Status,
    /// How full its context window is changed.
    Context,
    /// How many subagents or background commands it runs changed.
    Background,
    /// Its handoff changed, or the conversation it is in: the session
    /// should be saved.
    Conversation,
    /// What its usage card asks.
    Usage(UsageEvent),
    /// Open this file in a tab.
    OpenFile(PathBuf),
    /// Show what changed in this file (one of a turn's changed files).
    OpenChange(PathBuf),
    /// Its agent went to folder `cwd` (None: it stays), or wrote `paths`.
    Work { cwd: Option<PathBuf>, paths: Vec<PathBuf> },
    /// Nothing is sent yet, and it should begin elsewhere.
    Draft(DraftAsk),
    /// Open a chat beside it that starts as `fork` of its conversation,
    /// with `then` in its message box (`/fork`, `/side`, Ask in side chat);
    /// its cut was saved at `at` (ms since the Unix epoch).
    Fork { fork: tern_chat::Fork, at: Option<u64>, then: ForkThen },
}

/// What a fork's message box gets as it opens.
#[derive(Clone, Debug, Default)]
pub enum ForkThen {
    /// Nothing: the user writes there (`/fork`).
    #[default]
    Empty,
    /// A question, sent at once (`/side`, `/btw`).
    Send(String),
    /// A draft to finish: selected text quoted (Ask in side chat).
    Draft(String),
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

/// A file change drawn as a diff.
/// A comment on lines of a turn's diff, sent with the next message (T3
/// Code's review comments).
struct DiffComment {
    id: u64,
    /// The diff it is on ([`ChatView::diffs`]' key) and its lines there.
    diff: usize,
    range: DiffLineRange,
    /// The lines as the message names them (`L3`, `-L2 to -L4`) and as they read.
    label: String,
    excerpt: String,
    text: String,
}

/// A comment being written under lines of a diff.
struct CommentDraft {
    diff: usize,
    range: DiffLineRange,
    input: Entity<TextareaState>,
    _sub: Subscription,
}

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

/// A link the mouse is on, and its card (see [`ChatView::link_hovered`]).
struct Peek {
    url: String,
    target: link_peek::Target,
    /// The link's line box, in the window.
    at: Bounds<Pixels>,
    /// Past its wait: the card is drawn.
    shown: bool,
    /// None while it is read; Some(None): nothing to show.
    found: Option<Option<link_peek::Found>>,
    image: Option<Arc<Image>>,
    icon: Option<Arc<Image>>,
}

impl Peek {
    fn set(&mut self, found: Option<link_peek::Found>) {
        let picture = |p: &Option<link_peek::Picture>| {
            p.as_ref().map(|p| {
                use link_peek::PictureFormat as F;
                let format = match p.format {
                    F::Png => ImageFormat::Png,
                    F::Jpeg => ImageFormat::Jpeg,
                    F::Gif => ImageFormat::Gif,
                    F::Webp => ImageFormat::Webp,
                    F::Ico => ImageFormat::Ico,
                    F::Svg => ImageFormat::Svg,
                };
                Arc::new(Image::from_bytes(format, (*p.bytes).clone()))
            })
        };
        (self.image, self.icon) = match &found {
            Some(link_peek::Found::Web(w)) => (picture(&w.image), picture(&w.icon)),
            _ => (None, None),
        };
        self.found = Some(found);
    }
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
    /// For an agent that saves no conversation Tern reads (OpenCode): the
    /// lines its replay is made of, read and written, since the transcript
    /// was last loaded. Kept on a switch to another agent, so that part
    /// shows again (see [`Self::prior_entries`]).
    lines: Vec<String>,
    /// The snapshot of the files taken as a message is sent (see
    /// `tern_fs::checkpoint`): until it is done, what goes to the agent
    /// waits in `held`, so the agent changes nothing before it.
    snapshot: Option<Task<()>>,
    held: Vec<String>,
    /// The usage-limit card (Orca's): the chat continues by itself at the
    /// reset when `limit_auto`; `limit_timer` wakes it then.
    limit_auto: bool,
    limit_timer: Option<(u64, Task<()>)>,
    /// The limit hit whose card the user closed.
    limit_closed: Option<tern_chat::LimitHit>,
    /// The limit hit that the chat moved away from to another account
    /// (Orca's account switch): it can go on before the reset.
    limit_moved: Option<tern_chat::LimitHit>,
    /// The goal banner shows its whole objective.
    goal_open: bool,
    /// Comments on diff lines waiting for the next message, the one being
    /// written, the next one's id, and a count of what was typed in it (its
    /// row is drawn again).
    diff_comments: Vec<DiffComment>,
    comment_draft: Option<CommentDraft>,
    next_comment: u64,
    comment_typed: u64,
    /// Writes what is typed and not sent to the conversation's draft file a
    /// moment after the typing stops (T3 Code's `composerDraftStore`).
    draft_save: Option<Task<()>>,
    /// Stop was asked and the turn goes on: `stuck` once it went on for
    /// [`STOP_PATIENCE`], when Force stop is offered.
    stop_wait: Option<Task<()>>,
    stuck: bool,
    /// Long texts pasted into the box, shown there as `[Pasted text #N +L
    /// lines]` (as Claude Code and Orca do) and put back when sent.
    pasted: Vec<String>,
    /// The open approval card is folded to a strip (Esc, as Orca's).
    ask_folded: bool,
    /// The row at the top of the transcript when last drawn (the rail's mark).
    rail_top: Option<usize>,
    /// The rail's message the user went to, marked while the transcript
    /// rests where that took it.
    rail_went: Option<RailWent>,
    /// The reply being read aloud (T3 Code's Read aloud), by entry, and the
    /// system's speech program reading it.
    speaking: Option<(usize, std::process::Child)>,
    /// Dictation (T3 Code's voice input): the microphone and the system's
    /// recognizer, on this machine only; what it says over the mic.
    speech: Entity<SpeechState>,
    voice_note: Option<(String, bool)>,
    _voice_note: Option<Task<()>>,
    /// The chat being opened is attached to (not started): what it said is
    /// replayed over the saved history.
    replay: bool,
    rows: Vec<Row>,
    /// The space under each row (see [`timeline::row_gaps`]).
    gaps: Vec<f32>,
    /// Each row's look when last drawn, to measure again only those that changed.
    sigs: Vec<u64>,
    open: HashSet<Open>,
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
    /// The transcript's, once clicked: keys typed then go to the message box.
    reading_focus: FocusHandle,
    /// Where the transcript was laid out last: a selection bar shows over
    /// text selected inside it.
    transcript_at: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Re-renders as the window's text selection is made, moves or goes away.
    _selection_sub: Subscription,
    /// The question card's state: the question shown, the picks and words
    /// typed for each, and whether it is folded to a line.
    q: prompt::Question,
    /// The message box shows a suggested prompt, not its placeholder.
    offering: bool,
    /// A pick that moves on to the next question in a moment.
    _advance: Option<Task<()>>,
    /// The images going with the next message.
    attachments: Vec<Attachment>,
    /// The text boxes of MCP forms (see [`Elicit`]): by entry and field.
    form_inputs: HashMap<(usize, usize), Entity<InputState>>,
    /// The picks on MCP forms' yes/no and choice fields: by entry and field.
    form_picks: HashMap<usize, prompt::FormPicks>,
    /// The images of sent messages, ready to draw, by where their bytes are
    /// (see [`thumb_key`]).
    thumbs: HashMap<usize, (Arc<[u8]>, Arc<Image>)>,
    /// The diffs drawn: of opened file changes and of requests to make one, by entry.
    diffs: HashMap<usize, ShownDiff>,
    /// Why the last Enter didn't send: the message is over the length limit
    /// (T3 Code's); checked again as it changes, until it is under.
    too_long: Option<String>,
    /// The stash's list shows over the message box, with entry `stash_at`
    /// marked (T3 Code's stash menu).
    stash_open: bool,
    stash_at: usize,
    /// The colors of the message box's code blocks, waiting out a pause
    /// while a long one is typed in (see [`Self::color_code`]).
    _code_colors: Option<Task<()>>,
    /// Bumped per prompt stashed: each new value replays the stash count's
    /// pulse (T3 Code's pulseKey); 0 is never pulsed.
    stash_pulse: u64,
    /// The chats attached to the next message, by session and title (T3
    /// Code's thread contexts; read with `tern --chat read`).
    chats: Vec<(String, String)>,
    /// Passages of the replies cited in the next message (T3 Code's
    /// citations), and the one whose comment is being written, with its box.
    citations: Vec<tern_chat::citations::Citation>,
    cite_edit: Option<(usize, Entity<TextareaState>, Subscription)>,
    /// This chat is a side chat of that one (Ask in side chat, `/side`):
    /// its "Add to chat" attaches it there. Kept in `data/chats/<session>.side`.
    side_of: Option<String>,
    /// Orca's "New" marker: what the reader had seen (entries, and the size
    /// of the last one, which may still grow), whether the window was
    /// active when last drawn, when the transcript changed and went undrawn,
    /// and the first entry that came while the reader was away, with the
    /// row the marker draws above.
    seen: (usize, usize),
    was_active: bool,
    changed_at: Option<Instant>,
    new_from: Option<usize>,
    new_row: Option<usize>,
    /// Orca's rail panel: the mouse is over the rail, its filter box, and
    /// the result marked (by ↑/↓ or the mouse).
    rail_hover: bool,
    rail_filter: Option<(Entity<InputState>, Subscription)>,
    rail_pick: Option<usize>,
    /// The rail panel's list, scrolled to the result marked when it
    /// changes (else it opens on the first messages, the marked one out of
    /// sight).
    rail_scroll: ScrollHandle,
    rail_scrolled: std::cell::Cell<Option<usize>>,
    mode: PermissionMode,
    /// The user picked `mode`; else Claude starts in its own (the user's
    /// settings and arguments) and says which.
    mode_picked: bool,
    /// Each reply's text view, by entry, with its text and what it was
    /// given (its code spans naming files made links): find marks its
    /// matches in it.
    texts: HashMap<usize, (Entity<TextViewState>, String, String)>,
    /// The files code spans' paths were found to name (see `update_texts`).
    code_paths: HashMap<String, PathBuf>,
    /// Find in chat, while its bar is open.
    find: Option<Find>,
    /// Its account's limits, in the message box; None for an agent with none.
    usage: Option<Entity<UsageView>>,
    /// The workspace's files, for `@` mentions: read once, as one is first typed.
    files: Arc<Vec<String>>,
    _files: Option<Task<()>>,
    /// The chats saved in this folder, by session and title, for `@`
    /// mentions of chats (T3 Code's thread mentions).
    chat_list: Arc<Vec<(String, String)>>,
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
    /// What the "Opened tern#12" lines know of their pull requests, by
    /// [`tern_chat::pull_requests::OpenedPr::key`].
    prs: HashMap<String, crate::pr_card::Look>,
    /// [`tern_chat::pull_requests::changes`] when last looked: more, and
    /// the cards read theirs again.
    pr_changes: usize,
    /// A card is due to be read again: done when the chat is drawn next, so
    /// a hidden tab asks nothing.
    pr_due: bool,
    _pr_wake: Option<Task<()>>,
    /// The card hovering a link shows (Orca's link peek), with what was
    /// read of it.
    peek: Option<Peek>,
    /// The mouse is over the card: it stays open.
    peek_hovered: bool,
    /// The window the chat is in: a hovered link elsewhere isn't its own.
    peek_window: AnyWindowHandle,
    _peek_sub: Subscription,
    _peek_wait: Option<Task<()>>,
    _peek_load: Option<Task<()>>,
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
    /// The models this chat last told the catalog of: told once, not on
    /// every update (two chats saying different lists took turns).
    told: Option<(Vec<tern_chat::Model>, Option<tern_chat::Settings>)>,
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
    /// The agent picked for the next message, with its model (Orca's
    /// harness switch): the chat goes on with it once that is sent.
    switch_to: Option<(AgentId, Option<String>)>,
    /// The entries before this one came of the chat's earlier agents.
    prior: usize,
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
    /// The foot's height: it lies over the timeline, whose last row stays
    /// clear of it.
    foot_h: Pixels,
    /// Whether rows go on under the message box (it takes its shadow).
    lifted: bool,
    /// Entries from here on came in while the chat was open, a few at a
    /// time: their rows rise in as they show. Ones read back at once don't.
    live_from: usize,
    entries_seen: usize,
    /// Where the reader was in this conversation when its tab last closed,
    /// to go back to once its rows are built (T3 Code's remembered
    /// timeline position): the entry at the top and how far into its row.
    restore: Option<(usize, Pixels)>,
    input: Entity<TextareaState>,
    title: String,
    _input_sub: Subscription,
    _events: Option<Task<()>>,
    _ticker: Option<Task<()>>,
    /// The outputs of the tool calls opened, as drawn: by entry.
    outputs: HashMap<usize, chat_output::Output>,
    /// The results of those with a look of their own (a file read, a
    /// search, a web search), read and highlighted: by entry, with what
    /// they were made from.
    results: RefCell<HashMap<usize, (u64, Rc<ResultView>)>>,
    /// The output files of Claude's running commands, read as they grow:
    /// by tool call id.
    tails: HashMap<String, TaskTail>,
    _tailer: Option<Task<()>>,
    /// How full its context window is, as last told.
    context: Option<ContextUse>,
    /// The subagent whose conversation shows in the conversation's place,
    /// by the call that started it, as T3 Code opens a subagent's thread;
    /// and what was opened in the conversation, for when it comes back.
    viewing: Option<String>,
    main_open: HashSet<Open>,
    /// The tasks told to stop, until they have.
    stopping: HashSet<String>,
    /// The work running in the background is listed over the message box.
    background_open: bool,
    /// Redraws each second while a subagent or background work runs after
    /// its turn: their times go on.
    _bg_ticker: Option<Task<()>>,
    /// The subagents and background commands it ran when last told.
    told_background: (usize, usize),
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
        // The message rail marks the message at the top as it scrolls.
        cx.observe(&scroller, |this: &mut Self, s, cx| {
            let top = s.read(cx).visible_top().item_ix;
            let lifted = s.read(cx).is_scrolled_up();
            if this.rail_top != Some(top) || this.lifted != lifted {
                this.rail_top = Some(top);
                this.lifted = lifted;
                cx.notify();
            }
        })
        .detach();
        // The window coming back to the front is a return to the chat.
        cx.observe_window_activation(window, |_, _, cx| cx.notify()).detach();
        // The chat's own settings (opened pull requests, link previews) lay
        // the timeline out again.
        let mut flags = chat_flags(cx);
        cx.observe_global::<crate::settings::AgentsConfig>(move |this: &mut Self, cx| {
            let now = chat_flags(cx);
            if std::mem::replace(&mut flags, now) != now {
                this.refresh(cx);
            }
        })
        .detach();
        // Where the reader was, kept as the tab closes for it opened again.
        cx.on_release(|this: &mut Self, cx| this.note_reading_place(cx)).detach();
        let session = session.unwrap_or_else(tern_chat::new_session_id);
        let side_of = read_side(&session);
        let trusted = crate::folder_trust::trusted(&account, &root);
        let agent = AgentId::new(driver.agent());
        let usage = tern_agent::registry().has(agent.as_str(), tern_agent::Capability::Usage).then(|| {
            let usage = cx.new(|cx| UsageView::for_chat(&agent, account.clone(), cx));
            cx.subscribe(&usage, |_, _, ev: &UsageEvent, cx| cx.emit(ChatEvent::Usage(ev.clone()))).detach();
            usage
        });
        let offered = crate::model_catalog::store(cx);
        cx.observe(&offered, |_, _, cx| cx.notify()).detach();
        // On this machine only, as T3 Code's: Windows' recognizer sends the
        // audio to Microsoft, so there is none there.
        let speech = cx.new(|cx| SpeechState::new(cx).system_fallback(cfg!(target_os = "macos")));
        cx.observe(&speech, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&speech, window, |this, _, ev: &SpeechEvent, window, cx| this.on_speech(ev, window, cx)).detach();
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
            lines: Vec::new(),
            snapshot: None,
            held: Vec::new(),
            limit_auto: false,
            limit_timer: None,
            limit_closed: None,
            limit_moved: None,
            goal_open: false,
            diff_comments: Vec::new(),
            comment_draft: None,
            next_comment: 0,
            comment_typed: 0,
            draft_save: None,
            stop_wait: None,
            stuck: false,
            pasted: Vec::new(),
            ask_folded: false,
            rail_top: None,
            rail_went: None,
            speaking: None,
            speech,
            voice_note: None,
            _voice_note: None,
            replay: false,
            rows: Vec::new(),
            gaps: Vec::new(),
            sigs: Vec::new(),
            open: HashSet::new(),
            prompt_for: None,
            reply,
            _reply_sub: reply_sub,
            answer_box,
            _answer_sub: answer_sub,
            card_focus: cx.focus_handle(),
            reading_focus: cx.focus_handle(),
            transcript_at: Rc::default(),
            _selection_sub: {
                let me = cx.entity().downgrade();
                gpui_kit::base::TextSelection::observe(window, cx, move |cx| {
                    let _ = me.update(cx, |_, cx| cx.notify());
                })
            },
            q: prompt::Question::default(),
            offering: false,
            _advance: None,
            form_inputs: HashMap::new(),
            form_picks: HashMap::new(),
            attachments: Vec::new(),
            thumbs: HashMap::new(),
            diffs: HashMap::new(),
            too_long: None,
            stash_open: false,
            stash_at: 0,
            stash_pulse: 0,
            _code_colors: None,
            chats: Vec::new(),
            citations: Vec::new(),
            cite_edit: None,
            side_of,
            seen: (0, 0),
            was_active: false,
            changed_at: None,
            new_from: None,
            new_row: None,
            rail_hover: false,
            rail_filter: None,
            rail_pick: None,
            rail_scroll: ScrollHandle::new(),
            rail_scrolled: std::cell::Cell::new(None),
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
            prs: HashMap::new(),
            pr_changes: 0,
            pr_due: false,
            _pr_wake: None,
            peek: None,
            peek_hovered: false,
            peek_window: window.window_handle(),
            _peek_sub: gpui_kit::component::text::observe_hovered_link(cx, |this: &mut Self, cx| this.link_hovered(cx)),
            _peek_wait: None,
            _peek_load: None,
            files: Arc::new(Vec::new()),
            _files: None,
            chat_list: Arc::new(Vec::new()),
            _history: None,
            tray: None,
            _tray_poll: None,
            texts: HashMap::new(),
            code_paths: HashMap::new(),
            find: None,
            offered,
            mention: 0,
            mention_dismissed: None,
            model_picked: None,
            effort_picked: None,
            picker: None,
            picker_shut: None,
            settings: None,
            settings_asked: false,
            told: None,
            fast: false,
            ultracode: false,
            fast_blocked: None,
            fork: None,
            switch_to: None,
            prior: 0,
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
            foot_h: Pixels::ZERO,
            lifted: false,
            live_from: 0,
            entries_seen: 0,
            restore: None,
            input,
            title: format!("{short} Chat"),
            _input_sub: input_sub,
            _events: None,
            _ticker: None,
            outputs: HashMap::new(),
            results: RefCell::default(),
            tails: HashMap::new(),
            _tailer: None,
            context: None,
            viewing: None,
            main_open: HashSet::new(),
            stopping: HashSet::new(),
            background_open: false,
            _bg_ticker: None,
            told_background: (0, 0),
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
        // What was typed in it and not sent, before Tern quit.
        if let Some(text) = draft_path(&this.session).and_then(|p| std::fs::read_to_string(p).ok()).filter(|t| !t.trim().is_empty()) {
            this.input.update(cx, |i, cx| i.set_value(text, window, cx));
        }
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

    /// Put `text` in the message box as a quote, after what is typed there
    /// (Orca's "Add to chat"): nothing is sent.
    pub fn quote(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let quote = quote_of(text);
        if quote.is_empty() {
            return;
        }
        self.input.update(cx, |i, cx| {
            let kept = i.value().trim_end().to_owned();
            let value = if kept.is_empty() { quote } else { format!("{kept}\n\n{quote}") };
            i.set_value(value, window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    /// Ask about `text` in a side chat: a fork beside this one, the text
    /// quoted in its message box for the question to follow.
    fn ask_aside(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let quote = quote_of(text);
        if quote.is_empty() {
            return;
        }
        self.fork_out(ForkThen::Draft(quote), window, cx);
    }

    /// Cite `quote`, selected in a reply, in the next message (T3 Code's
    /// "Cite"): a chip over the message box, the reply's words around it
    /// kept with it.
    fn cite(&mut self, quote: &str, window: &mut Window, cx: &mut Context<Self>) {
        if tern_chat::citations::too_long(quote) {
            return;
        }
        let wanted: String = quote.split_whitespace().collect::<Vec<_>>().join(" ");
        let reply = self.shown().entries.iter().rev().find_map(|e| match e {
            Entry::Text { text, .. } if text.split_whitespace().collect::<Vec<_>>().join(" ").contains(&wanted) => Some(text.clone()),
            _ => None,
        });
        let Some(c) = tern_chat::citations::cite(&self.session, reply.as_deref(), quote) else { return };
        if !self.citations.contains(&c) {
            self.citations.push(c);
        }
        self.input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    /// Write the comment on citation `at` (T3 Code's pencil on its chip):
    /// a box over the message box, Enter saves, Esc cancels.
    fn edit_citation(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.citations.get(at) else { return };
        let comment = c.comment.clone().unwrap_or_default();
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).submit_on_enter(true).placeholder("Comment on this quote"));
        input.update(cx, |i, cx| {
            i.set_value(comment, window, cx);
            i.focus(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                this.end_citation_edit(true, window, cx);
            }
        });
        self.cite_edit = Some((at, input, sub));
        cx.notify();
    }

    /// Close the comment box, keeping what it says (`save`) or not.
    fn end_citation_edit(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((at, input, _)) = self.cite_edit.take() else { return };
        if save && let Some(c) = self.citations.get_mut(at) {
            let comment: String = input.read(cx).value().chars().take(tern_chat::citations::MAX_COMMENT).collect();
            *c = tern_chat::citations::with_comment(c, &comment);
        }
        self.input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    /// The reply cited passage `quote` is from, as the row showing it: the
    /// last one before message `before` holding its words.
    fn cited_row(&self, before: usize, quote: &str) -> Option<usize> {
        let wanted: String = quote.split_whitespace().collect::<Vec<_>>().join(" ");
        let entries = &self.shown().entries;
        let ix = (0..before.min(entries.len())).rev().find(
            |&k| matches!(&entries[k], Entry::Text { text, .. } if text.split_whitespace().collect::<Vec<_>>().join(" ").contains(&wanted)),
        )?;
        self.rows.iter().position(|r| matches!(r, Row::Text { ix: e, .. } if *e == ix))
    }

    /// The bar over text selected in the transcript (Codex's): Add to chat
    /// quotes it in the message box, Ask in side chat in a fork's. Shown
    /// once the drag that selects ends, above the selection's start (below
    /// its end when the start is scrolled away).
    fn selection_bar(&self, can_side: bool, me: &WeakEntity<Self>, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        use gpui_kit::base::TextSelection;
        let ends = TextSelection::ends(window, cx).filter(|e| !e.selecting)?;
        let transcript = self.transcript_at.get();
        let gap = px(6.);
        let (at, anchor) = if ends.start_visible && transcript.contains(&ends.start.origin) {
            (point(ends.start.left(), ends.start.top() - gap), Anchor::BottomLeft)
        } else if ends.end_visible && transcript.contains(&ends.end.origin) {
            (point(ends.end.left(), ends.end.bottom() + gap), Anchor::TopLeft)
        } else {
            return None;
        };
        let cite_long = tern_chat::citations::too_long(&TextSelection::selected_text(window, cx));
        let bar = template::render(
            "chat.selection",
            template::Scope::default().var("can_side", can_side).var("cite_long", cite_long),
            &mut |name, _, f| match (name, f) {
                // A press on the bar must not clear the selection it acts on.
                ("bar", Framed::Box(d)) => d
                    .id("chat-selection-bar")
                    .occlude()
                    .child(
                        canvas(|_, _, _| {}, |bounds, _, window, cx| TextSelection::register_touch_ui(bounds, window, cx))
                            .absolute()
                            .size_full(),
                    )
                    .into_any_element(),
                ("quote", Framed::Button(b)) => b
                    .on_click(on_event(me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        let text = TextSelection::selected_text(window, cx);
                        TextSelection::clear(window, cx);
                        this.quote(&text, window, cx);
                    }))
                    .into_any_element(),
                ("cite", Framed::Button(b)) => b
                    .on_click(on_event(me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        let text = TextSelection::selected_text(window, cx);
                        if tern_chat::citations::too_long(&text) {
                            return;
                        }
                        TextSelection::clear(window, cx);
                        this.cite(&text, window, cx);
                    }))
                    .into_any_element(),
                ("side", Framed::Button(b)) => b
                    .on_click(on_event(me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        let text = TextSelection::selected_text(window, cx);
                        TextSelection::clear(window, cx);
                        this.ask_aside(&text, window, cx);
                    }))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        let at = anchored().position(at).anchor(anchor).snap_to_window_with_margin(px(8.));
        Some(deferred(at.child(bar)).with_priority(1).into_any_element())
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

    /// Enter (`tab` None) or Tab (Some(out)) in the message box as Markdown
    /// would have it (see [`crate::composer_md`]); false when the key keeps
    /// its own meaning.
    fn markdown_key(&mut self, tab: Option<bool>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (text, range) = {
            let i = self.input.read(cx);
            (i.value().to_string(), i.selected_range())
        };
        if !range.is_empty() || range.end > text.len() {
            return false;
        }
        let edit = match tab {
            None => crate::composer_md::enter(&text, range.end),
            Some(out) => crate::composer_md::tab(&text, range.end, out),
        };
        let Some(edit) = edit else { return false };
        self.input.update(cx, |i, cx| {
            if !(edit.range.is_empty() && edit.text.is_empty()) {
                i.set_selected_range(edit.range.clone(), cx);
                i.replace(edit.text.clone(), window, cx);
            }
            i.set_selected_range(edit.cursor..edit.cursor, cx);
        });
        true
    }

    /// Color the code in the message box's fenced blocks by their language
    /// (T3 Code's `composerCodeBlockHighlight`): at once, or after a pause
    /// while a long block is typed in, its colors sliding with the words
    /// meanwhile.
    fn color_code(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value();
        let long = crate::composer_md::code_blocks(&text).iter().any(|(r, _)| r.len() > CODE_COLOR_DEFER);
        if !long {
            self._code_colors = None;
            self.paint_code(cx);
            return;
        }
        self._code_colors = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |this, cx| this.paint_code(cx));
        }));
    }

    fn paint_code(&mut self, cx: &mut Context<Self>) {
        use gpui_kit::component::highlighter::{Language, SyntaxHighlighter};
        use gpui_kit::component::input::TextDecoration;
        let text = self.input.read(cx).value();
        let theme = cx.theme().highlight_theme.clone();
        let mut colors = Vec::new();
        for (range, lang) in crate::composer_md::code_blocks(&text) {
            // Tokenizing a bigger block stalls typing (T3 Code's limit).
            if lang.is_empty() || range.len() > CODE_COLOR_MAX {
                continue;
            }
            let language = Language::from_str(lang);
            if language == Language::Plain {
                continue;
            }
            let code = &text[range.clone()];
            let mut h = SyntaxHighlighter::new(language.name());
            h.update(None, &gpui_kit::component::input::Rope::from(code), None);
            colors.extend(
                h.styles(&(0..code.len()), &*theme)
                    .into_iter()
                    .filter(|(r, style)| !r.is_empty() && *style != HighlightStyle::default())
                    .map(|(r, style)| TextDecoration::new(range.start + r.start..range.start + r.end, style)),
            );
        }
        self.input.update(cx, |i, cx| i.set_decorations(colors, cx));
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
            // With `agents.send_with_cmd_enter`, Enter adds a line and ⌘↩ sends.
            InputEvent::PressEnter { secondary: false, shift: false } if cmd_enter(cx) => {
                this.input.update(cx, |i, cx| i.insert("\n", window, cx));
            },
            InputEvent::PressEnter { secondary: false, shift: false } => this.send(false, window, cx),
            InputEvent::PressEnter { secondary: true, .. } if cmd_enter(cx) => this.send(false, window, cx),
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
                // The stash's list closes as the words change (T3 Code's).
                this.stash_open = false;
                // Answering the chat: nothing in it is news any more (Orca's).
                if this.new_from.take().is_some() {
                    this.refresh(cx);
                }
                // Once over the limit, it says by how much until it is under.
                if this.too_long.is_some() {
                    let typed = text.trim().to_owned();
                    this.too_long = too_long(&this.outgoing(&typed, cx));
                }
                // It starts while the user types, so its commands and models are there.
                this.warm(cx);
                this.save_draft(cx);
                this.color_code(cx);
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
    /// The subagents it started that still run, at any depth.
    pub fn running_subagents(&self) -> usize {
        self.t.running_agents()
    }

    /// The commands (shells, monitors) it runs in the background.
    pub fn background_commands(&self) -> usize {
        self.t.background.iter().filter(|b| !b.is_agent()).count()
    }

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
            self.snap_turn_end(cx);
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
            self.send_next(next, cx);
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
            self.send_next(q, cx);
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
            self.send_next(next, cx);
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
    fn load_history(&mut self, before: Option<u64>, cx: &mut Context<Self>) {
        let record = record_path(&self.session).map(|p| tern_chat::read_record(&p)).unwrap_or_default();
        // Whatever was folded before goes with the transcript it was folded into.
        self.driver.reset();
        self.lines.clear();
        let mut t = Transcript::default();
        if let Some(path) = saved_path(self.driver.agent(), &self.account, &self.root, &self.session)
            && let Err(e) = self.driver.load(&mut t, &path, before, record)
        {
            log::warn!("chat: read {}: {e}", path.display());
            t = Transcript::default();
        }
        // What the chat's earlier agents said, before (see `commit_switch`).
        let prior = self.prior_entries();
        self.prior = prior.len();
        if !prior.is_empty() {
            t.entries.splice(0..0, prior);
            self.driver.shift(self.prior);
        }
        self.t = t;
        self.forget_rows();
        self.restore = cx.try_global::<ReadingPlaces>().and_then(|r| r.get(&self.session));
        // What is read back was seen: nothing in it is new.
        self.seen = self.seen_mark();
        self.new_from = None;
        self.title_from_history();
        self.history_turn_diffs(cx);
    }

    /// What each turn of the conversation read back changed on disk: the
    /// snapshots taken as it ran (its message's and `-end`), compared again
    /// (T3 Code's checkpoint diffs outlive the app).
    fn history_turn_diffs(&mut self, cx: &mut Context<Self>) {
        if !self.driver.caps().rewind {
            return;
        }
        let ids: Vec<String> = self
            .t
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::User { id: Some(id), .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        if ids.is_empty() {
            return;
        }
        let root = self.root.clone();
        let session = self.session.clone();
        let task = cx.background_spawn(async move {
            let mut found = Vec::new();
            for id in ids {
                let end = format!("{id}-end");
                if tern_fs::checkpoint::exists(&root, &id) && tern_fs::checkpoint::exists(&root, &end) {
                    let files = disk_files(tern_fs::checkpoint::changes(&root, &id, &end));
                    if !files.is_empty() {
                        found.push((id, files));
                    }
                }
            }
            found
        });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                // Another conversation came meanwhile: not for it.
                if found.is_empty() || this.session != session {
                    return;
                }
                this.t.disk.extend(found);
                this.t.version += 1;
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Forget what was held of the rows shown: the transcript was replaced.
    fn forget_rows(&mut self) {
        self.edit_told = None;
        if self.viewing.take().is_some() {
            self.forget_drawn();
        }
        self.main_open.clear();
        self.open.clear();
        self.outputs.clear();
        self.q = prompt::Question::default();
        self.form_inputs.clear();
        self.form_picks.clear();
    }

    /// Show the conversation as it was saved: an agent that keeps it to
    /// itself has to run for that. Nobody asked it to run, and it reads the
    /// folder's config, so only in a folder the user trusts: elsewhere it
    /// waits for them to come to the chat.
    fn show_saved(&mut self, cx: &mut Context<Self>) {
        self.load_history(None, cx);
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
            let from = std::mem::replace(&mut self.session, tern_chat::new_session_id());
            if let Some(parent) = &self.side_of {
                write_side(&self.session, parent);
            }
            // The copy goes on after the same earlier agents.
            let chain = read_chain(&from);
            if !chain.is_empty()
                && let Err(e) = write_chain(&self.session, &chain)
            {
                log::warn!("chat: can't keep the agents before {}: {e}", self.session);
            }
            cx.emit(ChatEvent::Conversation);
        }
        let resume = fork.is_none()
            && (saved_path(self.driver.agent(), &self.account, &self.root, &self.session).is_some() || self.driver.resumes(&self.session));
        // Its load tells the whole conversation: what is on screen would show twice.
        if self.driver.resumes(&self.session) {
            self.load_history(None, cx);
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
        let mut first = match fork.as_ref().and_then(|f| self.driver.fork_lines(f, &self.root)) {
            Some(lines) => lines,
            None => self.driver.start_lines(&self.session, resume, &self.root),
        };
        first.extend(self.effort_picked.as_deref().and_then(|e| self.driver.effort_line(e)));
        first.extend(self.fast.then(|| self.driver.fast_line(true)).flatten());
        first.extend(self.ultracode.then(|| self.driver.ultracode_line(true)).flatten());
        self.driver.choose(self.model_picked.as_deref(), self.effort_picked.as_deref());
        if self.mode_picked {
            self.driver.choose_mode(self.mode);
        }
        if self.fast {
            self.driver.choose_fast(true);
        }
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
        if self.keeps_lines() && tern_chat::kept_written(self.driver.agent(), &line) {
            self.lines.push(line.clone());
        }
        if self.snapshot.is_some() {
            return self.held.push(line);
        }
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
                        // Written before it was reached: not among what it kept.
                        let written = std::mem::take(&mut self.lines);
                        // The history Claude saved before this program, then what it said.
                        self.load_history(Some(started), cx);
                        if self.keeps_lines() {
                            self.lines.extend(lines.iter().cloned());
                            self.lines.extend(written);
                        }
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
                    if self.keeps_lines() {
                        self.lines.push(line.clone());
                    }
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
        self.follow_background(cx);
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
            // The level may be one the user picked.
            let settings = self.settings.clone().map(|s| tern_chat::Settings { effort: None, ..s });
            let told = Some((self.t.models.clone(), settings));
            if self.told != told {
                self.told = told;
                let (models, settings) = self.told.as_ref().map(|(m, s)| (m.as_slice(), s.as_ref())).unwrap_or_default();
                let (agent, account) = (self.agent(), self.account.clone());
                crate::model_catalog::store(cx).update(cx, |c, cx| c.learn(&agent, &account, models, settings, cx));
            }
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
        if let Some(new) = &session {
            self.chain_follows(new);
        }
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
        if (text.is_empty()
            && self.attachments.is_empty()
            && self.diff_comments.is_empty()
            && self.chats.is_empty()
            && self.citations.is_empty())
            || self.preparing
        {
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
        let text = self.outgoing(&text, cx);
        // Too long for the agent: it stays, with why (T3 Code's limit).
        self.too_long = too_long(&text);
        if self.too_long.is_some() {
            cx.notify();
            return;
        }
        let attachments = std::mem::take(&mut self.attachments);
        self.pasted.clear();
        self.diff_comments.clear();
        self.chats.clear();
        self.citations.clear();
        self.cite_edit = None;
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        // While it works, Enter sends into the turn as the agent's own CLI
        // does (Claude Code's); else it queues for the turn's end, ⌘Enter
        // sends now.
        let steer = self.driver.caps().steer && (now || self.driver.steers_on_enter());
        if self.t.busy && !steer {
            self.queue.push(Queued { text, attachments, own: true, editor: None });
            self.refresh(cx);
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
            return;
        }
        self.send_message(text, attachments, true, cx);
    }

    /// What the reader has seen of the transcript, as [`Self::seen`] holds it.
    fn seen_mark(&self) -> (usize, usize) {
        let e = &self.t.entries;
        (e.len(), e.last().map_or(0, entry_size))
    }

    /// The first entry that came (or grew) after `seen`; never one the user
    /// sent.
    fn first_missed(&self, (len, size): (usize, usize)) -> Option<usize> {
        let e = &self.t.entries;
        let grew = len > 0 && len <= e.len() && entry_size(&e[len - 1]) != size && !matches!(e[len - 1], Entry::User { .. });
        let start = if grew { len - 1 } else { len };
        (start..e.len()).find(|&i| !matches!(e[i], Entry::User { .. }))
    }

    /// Orca's new-rows marker: drawn with the window active, the chat looks
    /// at what came while the reader was away (the window behind, or the tab
    /// not drawn for a while after it changed) and marks the first of it.
    fn track_reading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        if active && self.viewing.is_none() {
            let mark = self.seen_mark();
            let away = !self.was_active || self.changed_at.is_some_and(|t| t.elapsed() > Duration::from_secs(1));
            if mark != self.seen {
                if away
                    && cx.try_global::<crate::settings::AgentsConfig>().is_none_or(|a| a.mark_new_messages)
                    && self.new_from.is_none()
                    && mark.0 >= self.seen.0
                    && let Some(first) = self.first_missed(self.seen)
                {
                    self.new_from = Some(first);
                    cx.defer_in(window, |this, _, cx| this.refresh(cx));
                }
                self.seen = mark;
            }
            self.changed_at = None;
        }
        self.was_active = active;
    }

    /// The row the "New" marker draws above: the first row of what came
    /// while the reader was away, or the bar of the turn it is in.
    fn new_row_of(&self, rows: &[Row]) -> Option<usize> {
        let from = self.new_from.filter(|_| self.viewing.is_none())?;
        let e = &self.t.entries;
        let turn_end = |user: usize| (user + 1..e.len()).find(|&i| matches!(e[i], Entry::User { .. })).unwrap_or(e.len());
        rows.iter().position(|r| match r {
            Row::Bar { user, .. } => *user < from && from < turn_end(*user),
            r => row_entry(r).is_some_and(|i| i >= from),
        })
    }

    /// Remember where the reader is, for this conversation opened again in
    /// a new tab (none while a subagent's is shown: the main one opens).
    fn note_reading_place(&mut self, cx: &mut App) {
        if self.rows.is_empty() || !file_id(&self.session) {
            return;
        }
        let s = self.scroller.read(cx);
        let top = s.visible_top();
        let at = (self.viewing.is_none() && s.is_scrolled_up())
            .then(|| {
                self.rows
                    .iter()
                    .enumerate()
                    .skip(top.item_ix)
                    .find_map(|(i, r)| Some((row_entry(r)?, if i == top.item_ix { top.offset_in_item } else { px(0.) })))
            })
            .flatten()
            // A place not reached yet (its rows not built) stays as it was.
            .or_else(|| self.restore.filter(|_| self.viewing.is_none()));
        cx.default_global::<ReadingPlaces>().set(&self.session, at);
    }

    /// ⌘S: put what the message box holds away; with nothing in it, bring
    /// back the only stashed prompt, or show the list (T3 Code's stash).
    fn stash_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // In a queued message's editor, that message moves to the stash
        // (T3 Code's queued edit).
        if let Some(at) = self.queue.iter().position(|q| q.editor.as_ref().is_some_and(|(e, _)| e.focus_handle(cx).is_focused(window))) {
            self.stash_queued(at, window, cx);
            return;
        }
        let text = self.input.read(cx).value().trim_end().to_owned();
        if self.prompt().is_some()
            || (text.trim().is_empty() && self.attachments.is_empty() && self.chats.is_empty() && self.citations.is_empty())
        {
            let list = crate::chat_stash::entries();
            if self.prompt().is_none() && list.len() == 1 && !self.stash_open {
                let id = list[0].id.clone();
                self.unstash(&id, window, cx);
            } else {
                self.stash_open = !self.stash_open;
                self.stash_at = 0;
                cx.notify();
            }
            return;
        }
        let images: Vec<(String, Arc<Image>)> = self.attachments.iter().map(|a| (a.name.clone(), a.image.clone())).collect();
        match crate::chat_stash::add(text, self.pasted.clone(), &images, self.chats.clone(), self.citations.clone()) {
            Ok(()) => {
                self.attachments.clear();
                self.pasted.clear();
                self.chats.clear();
                self.citations.clear();
                self.cite_edit = None;
                self.too_long = None;
                self.input.update(cx, |i, cx| i.set_value("", window, cx));
                self.stash_pulse += 1;
                cx.refresh_windows();
            },
            Err(crate::chat_stash::StashError::Full) => window.push_notification(
                format!(
                    "Stash is full. The stash holds {} prompts. Restore or delete one to make room; the composer was left as-is.",
                    crate::chat_stash::MAX
                ),
                cx,
            ),
            Err(crate::chat_stash::StashError::Io(e)) => {
                log::warn!("chat stash: {e}");
                window.push_notification("Could not stash this prompt", cx);
            },
        }
    }

    /// Queued message `at`, as its editor holds it now, goes to the stash
    /// and leaves the queue; nothing is sent.
    fn stash_queued(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = self.queue.get(at) else { return };
        let typed = q.editor.as_ref().map_or_else(|| q.text.clone(), |(e, _)| e.read(cx).value().to_string());
        let (words, chats) = tern_chat::attached::split(typed.trim_end());
        let (words, citations) = tern_chat::citations::split(words);
        let images: Vec<(String, Arc<Image>)> = q.attachments.iter().map(|a| (a.name.clone(), a.image.clone())).collect();
        if words.trim().is_empty() && images.is_empty() && chats.is_empty() && citations.is_empty() {
            self.queue.remove(at);
            self.refresh(cx);
            return;
        }
        match crate::chat_stash::add(words, Vec::new(), &images, chats, citations) {
            Ok(()) => {
                self.queue.remove(at);
                self.stash_pulse += 1;
                self.input.update(cx, |i, cx| i.focus(window, cx));
                self.refresh(cx);
                cx.refresh_windows();
            },
            Err(crate::chat_stash::StashError::Full) => window.push_notification(
                format!("Stash is full. The stash holds {} prompts. The message is still queued.", crate::chat_stash::MAX),
                cx,
            ),
            Err(crate::chat_stash::StashError::Io(e)) => {
                log::warn!("chat stash: {e}");
                window.push_notification("Could not move the queued message to the stash", cx);
            },
        }
    }

    /// Bring stashed prompt `id` back into the message box, after what is
    /// there; it leaves the stash.
    fn unstash(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt().is_some() {
            window.push_notification("Restore this prompt after the agent's question is answered.", cx);
            return;
        }
        let Some((entry, images)) = crate::chat_stash::take(id) else { return };
        let text = crate::chat_stash::merged(&self.input.read(cx).value(), self.pasted.len(), &entry);
        self.pasted.extend(entry.pasted.iter().cloned());
        for (name, image) in images {
            self.attachments.push(Attachment { name, image: Arc::new(image) });
        }
        for c in &entry.citations {
            if !self.citations.contains(c) {
                self.citations.push(c.clone());
            }
        }
        for (id, title) in &entry.chats {
            if *id != self.session && !self.chats.iter().any(|(c, _)| c == id) {
                self.chats.push((id.clone(), title.clone()));
            }
        }
        if entry.images.len() > self.attachments.len() {
            window.push_notification("Some attachments were not restored", cx);
        }
        let line = text.matches('\n').count() as u32;
        let col = text.rsplit('\n').next().map_or(0, str::len) as u32;
        self.input.update(cx, |i, cx| {
            i.set_value(text, window, cx);
            i.set_cursor_position(Position::new(line, col), window, cx);
            i.focus(window, cx);
        });
        self.stash_open = false;
        cx.refresh_windows();
    }

    /// Delete stashed prompt `id`; the list closes with the last.
    fn drop_stashed(&mut self, id: &str, cx: &mut Context<Self>) {
        crate::chat_stash::remove(id);
        let left = crate::chat_stash::entries().len();
        if left == 0 {
            self.stash_open = false;
        }
        self.stash_at = self.stash_at.min(left.saturating_sub(1));
        cx.refresh_windows();
    }

    /// Up/Down in the stash's list, when it shows.
    fn stash_step(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let n = crate::chat_stash::entries().len();
        if !self.stash_open || n == 0 {
            return false;
        }
        self.stash_at = (self.stash_at as isize + by).rem_euclid(n as isize) as usize;
        cx.notify();
        true
    }

    /// The entry marked in the stash's list, when it shows.
    fn stash_marked(&self) -> Option<String> {
        self.stash_open.then(|| crate::chat_stash::entries().get(self.stash_at).map(|e| e.id.clone())).flatten()
    }

    /// The message `typed` sends: its pasted texts put back, the diff
    /// comments after its words (T3 Code's).
    fn outgoing(&self, typed: &str, cx: &App) -> String {
        let comments = self
            .diff_comments
            .iter()
            .filter_map(|c| Some(review_comment(self.diffs.get(&c.diff)?.state.read(cx).files().first()?.path().as_ref(), c)));
        let text = [self.unpaste(typed)].into_iter().chain(comments).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
        // The cited passages: their marks and block (T3 Code's).
        let text = tern_chat::citations::append(&text, &self.citations);
        // The attached chats go after it all, T3 Code's envelope.
        let tern = tern_bridge::statusline::quote(&std::env::current_exe().unwrap_or_else(|_| "tern".into()).to_string_lossy());
        let entries: Vec<String> = self.chats.iter().map(|(id, title)| tern_chat::attached::entry(&tern, id, title)).collect();
        tern_chat::attached::append(&text, &entries)
    }

    /// Attach chat `id` (called `title`) to the next message.
    pub fn attach_chat(&mut self, id: &str, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        if id != self.session && !self.chats.iter().any(|(c, _)| c == id) {
            self.chats.push((id.to_owned(), title.to_owned()));
        }
        self.input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    /// Whether user message `ix` offers "Rewind to here": an agent that can,
    /// a message it saved (its id) with no images (they wouldn't come back).
    fn rewindable(&self, ix: usize) -> bool {
        self.viewing.is_none()
            && self.driver.caps().rewind
            && ix >= self.prior
            && matches!(self.t.entries.get(ix), Some(Entry::User { id: Some(_), images, .. }) if images.is_empty())
    }

    /// Ask before rewinding to user message `ix` (Orca's "Rewind to here?").
    fn ask_rewind(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.t.busy || !self.rewindable(ix) {
            return;
        }
        let me = cx.entity().downgrade();
        let width = crate::style::el("dialog", cx).px("width");
        // T3 Code's "Edit from here?": the files go back too when a snapshot
        // of them was taken as the message was sent.
        let files = match self.t.entries.get(ix) {
            Some(Entry::User { id: Some(id), .. }) => tern_fs::checkpoint::exists(&self.root, id),
            _ => false,
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let scope = move || template::Scope::new("rewind").var("files", files);
            let footer = template::render(
                "dialog.rewind.footer",
                scope(),
                &mut |name, _, f| match (name, f) {
                    ("cancel", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                    (name @ ("ok" | "files"), Framed::Button(b)) => {
                        let (me, restore) = (me.clone(), name == "files");
                        b.on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = me.update(cx, |this, cx| this.rewind(ix, restore, window, cx));
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            );
            dialog
                .w(width)
                .title("Edit from here?")
                .content(move |c, _, cx| c.child(template::render_plain("dialog.rewind", scope(), cx)))
                .footer(footer)
        });
    }

    /// Go back to before user message `ix`: it and all after it leave the
    /// chat, its words return to the message box, and the agent next starts
    /// from a copy of the conversation cut there. With `restore`, the files
    /// go back to the snapshot taken as it was sent; else they are kept.
    fn rewind(&mut self, ix: usize, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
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
        // The files first: if they can't go back, the chat stays as it is.
        if restore && let Err(e) = tern_fs::checkpoint::restore(&self.root, &id) {
            window.push_notification(format!("The files couldn't be put back ({e}). Nothing was changed."), cx);
            return;
        }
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
        self.q = prompt::Question::default();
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
            self.queue.push(Queued { text, attachments: vec![], own: false, editor: None });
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

    /// Send queued message `q` now: the user's own words go in as a steer
    /// while a turn runs.
    fn send_next(&mut self, q: Queued, cx: &mut Context<Self>) {
        self.send_message(q.text, q.attachments, q.own, cx);
    }

    /// Give the agent `text` and `attachments` now, as a message in the
    /// user's place (one Tern gives it, as a task's end): one sent while a
    /// turn runs waits for its tool calls, as Claude Code's own do.
    fn dispatch(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        self.send_message(text, attachments, false, cx);
    }

    /// Give the agent `text` and `attachments` now; the user's own words
    /// (`own`) sent while a turn runs go in as its CLI sends what is typed
    /// then (see [`tern_chat::ChatDriver::steer_lines`]).
    fn send_message(&mut self, text: String, attachments: Vec<Attachment>, own: bool, cx: &mut Context<Self>) {
        // A new turn goes to the agent picked for it, told what was said.
        let carried = if self.t.busy { None } else { self.commit_switch(cx) };
        let sent = carried.as_deref().map(|c| tern_chat::carry::with_context(c, &text));
        let sent = sent.as_deref().unwrap_or(&text);
        self.start_asked(cx);
        (self.stuck, self.stop_wait) = (false, None);
        let images: Vec<(&str, &[u8])> = attachments.iter().map(|a| (a.image.format().mime_type(), a.image.bytes())).collect();
        let (id, lines) = if own && self.t.busy && self.driver.caps().steer {
            let running = self.t.running_calls();
            self.driver.steer_lines(&self.session, sent, &images, &running)
        } else {
            let (id, line) = self.driver.user_line(&self.session, sent, &images);
            (id, vec![line])
        };
        // The files as they are before this message, for a rewind to put back.
        let lines: Vec<String> = lines.into_iter().filter(|l| !l.is_empty()).collect();
        if self.driver.caps().rewind && !id.is_empty() && !lines.is_empty() && self.snapshot.is_none() {
            self.snap_files(id.clone(), cx);
        }
        for line in lines {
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

    /// Keep what is typed in the conversation's draft file (none when empty),
    /// half a second after the last key.
    fn save_draft(&mut self, cx: &mut Context<Self>) {
        let Some(path) = draft_path(&self.session) else { return };
        let text = self.input.read(cx).value().to_string();
        self.draft_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            cx.background_spawn(async move {
                let _ = if text.trim().is_empty() {
                    std::fs::remove_file(&path)
                } else {
                    path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, text))
                };
            })
            .await;
        }));
    }

    /// The usage limit the card shows: the one hit, unless its card was closed.
    fn limit(&self) -> Option<&tern_chat::LimitHit> {
        self.t.limit.as_ref().filter(|l| self.limit_closed.as_ref() != Some(*l) && self.viewing.is_none())
    }

    /// Wake at the limit's reset: the card then says the chat can go on, and
    /// it goes on by itself when `limit_auto`.
    fn sync_limit(&mut self, cx: &mut Context<Self>) {
        let at = self.limit().and_then(|l| l.resets_at).filter(|at| *at > tern_chat::now_ms());
        let Some(at) = at else {
            self.limit_timer = None;
            return;
        };
        if self.limit_timer.as_ref().is_some_and(|(t, _)| *t == at) {
            return;
        }
        let wait = Duration::from_millis(at - tern_chat::now_ms());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.limit_timer = None;
                if this.limit_auto && this.limit().is_some_and(|_| this.limit_waits()) && !this.t.busy {
                    this.limit_continue(cx);
                }
                cx.notify();
            });
        });
        self.limit_timer = Some((at, task));
    }

    /// Ask the agent to go on where the limit stopped it.
    fn limit_continue(&mut self, cx: &mut Context<Self>) {
        self.limit_auto = false;
        self.dispatch("Continue where you left off.".to_owned(), vec![], cx);
    }

    /// The goal banner's values (Orca's `NativeChatThreadGoalBanner`): the
    /// conversation's goal, its state, the time spent, what it offers.
    fn goal_scope(&self, scope: template::Scope) -> template::Scope {
        let shown = self.t.goal.as_ref().filter(|_| self.viewing.is_none()).and_then(|g| Some((g, g.label(self.t.busy)?)));
        let Some((g, label)) = shown else { return scope.var("goaled", false) };
        let turn = self.started.map(|s| tern_chat::now_ms().saturating_sub(s.elapsed().as_millis() as u64));
        let time = tern_chat::goal_time(g.elapsed_s(tern_chat::now_ms(), turn.filter(|_| self.t.busy)));
        scope
            .var("goaled", true)
            .var("goal_label", label)
            .var("goal_objective", g.objective.as_str())
            .var("goal_time", time)
            .var("goal_open", self.goal_open)
            .var("goal_pause", g.status == "active")
            .var("goal_resume", matches!(g.status.as_str(), "paused" | "blocked" | "usageLimited"))
    }

    /// The limit still keeps this chat from going on: not once it moved to
    /// another account, nor with another agent picked for the next message.
    fn limit_waits(&self) -> bool {
        self.switch_to.is_none() && self.limit_moved.as_ref() != self.t.limit.as_ref()
    }

    /// The Claude accounts the card offers to go on as (Orca's switcher):
    /// none unless there are several.
    fn limit_accounts(&self, cx: &App) -> Vec<(String, String)> {
        let all = if self.agent().is(tern_agent::CLAUDE) { accounts::all(cx) } else { vec![] };
        if all.len() > 1 { all } else { vec![] }
    }

    /// The card's values: whether it shows, what it says, what it offers.
    fn limit_scope(&self, scope: template::Scope, cx: &App) -> template::Scope {
        let Some(l) = self.limit() else { return scope.var("limited", false) };
        let now = tern_chat::now_ms();
        let time = l.resets_at.map(|at| timeline::message_time(Some(at)).0).unwrap_or_default();
        let waiting = l.resets_at.is_some_and(|at| at > now) && self.limit_waits();
        let accounts = self.limit_accounts(cx);
        let account = accounts.iter().find(|(id, _)| *id == self.account).map(|(_, name)| name.clone()).unwrap_or_default();
        let detail = match (&self.switch_to, l.resets_at) {
            (Some((to, _)), _) => format!("{} can continue now", crate::agents::agent_short_name(to)),
            _ if !self.limit_waits() => format!("{account} can continue now"),
            (None, Some(_)) if waiting => format!("Back at {time}"),
            (None, Some(_)) => "You can continue now".to_owned(),
            (None, None) => "Reset time unknown".to_owned(),
        };
        scope
            .var("limited", true)
            .var("limit_detail", detail)
            .var("limit_time", time)
            .var("limit_waiting", waiting)
            .var("limit_auto", self.limit_auto)
            .var("limit_can_continue", !self.t.busy)
            .var("limit_accounts", !accounts.is_empty())
            .var("limit_account", account)
    }

    /// Go on as Claude account `id` (Orca's account switch at a limit): the
    /// agent ends and starts again as it on the same conversation, which
    /// every account shares (see [`accounts`]).
    fn switch_account(&mut self, id: String, cx: &mut Context<Self>) {
        if id == self.account || self.t.busy || self.viewing.is_some() {
            return;
        }
        self._events = None;
        self.close();
        self.driver.ended(&mut self.t, None);
        self.account = id;
        self.limit_moved = self.t.limit.clone();
        self.limit_auto = false;
        self.trusted = crate::folder_trust::trusted(&self.account, &self.root);
        self.usage = self.usage_view(cx);
        self.settings_asked = false;
        cx.emit(ChatEvent::Conversation);
        cx.emit(ChatEvent::Context);
        self.warm(cx);
        self.refresh(cx);
    }

    /// The usage view of the chat's agent as its account, when the agent has usage.
    fn usage_view(&self, cx: &mut Context<Self>) -> Option<Entity<UsageView>> {
        let agent = self.agent();
        tern_agent::registry().has(agent.as_str(), tern_agent::Capability::Usage).then(|| {
            let usage = cx.new(|cx| UsageView::for_chat(&agent, self.account.clone(), cx));
            cx.subscribe(&usage, |_, _, ev: &UsageEvent, cx| cx.emit(ChatEvent::Usage(ev.clone()))).detach();
            usage
        })
    }

    /// The turn that ended had a snapshot of the files taken as its message
    /// went: take one of them now, and put what changed between the two in
    /// its diff (T3 Code's checkpoint diffs: a command's changes count too).
    fn snap_turn_end(&mut self, cx: &mut Context<Self>) {
        let id = self.t.entries.iter().rev().find_map(|e| match e {
            Entry::User { id, .. } => Some(id.clone()),
            _ => None,
        });
        let Some(id) = id.flatten().filter(|_| self.driver.caps().rewind && self.viewing.is_none()) else { return };
        let root = self.root.clone();
        let key = id.clone();
        let task = cx.background_spawn(async move {
            if !tern_fs::checkpoint::exists(&root, &id) {
                return Vec::new();
            }
            let end = format!("{id}-end");
            if tern_fs::checkpoint::capture(&root, &end).is_err() {
                return Vec::new();
            }
            tern_fs::checkpoint::changes(&root, &id, &end)
        });
        cx.spawn(async move |this, cx| {
            let changes = task.await;
            let _ = this.update(cx, |this, cx| {
                let files = disk_files(changes);
                if !files.is_empty() {
                    this.t.disk.insert(key, files);
                    this.t.version += 1;
                    this.refresh(cx);
                }
            });
        })
        .detach();
    }

    /// Snapshot the folder's files as checkpoint `id`; what is written to
    /// the agent meanwhile is held, and sent once it is done.
    fn snap_files(&mut self, id: String, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let snap = cx.background_spawn(async move { tern_fs::checkpoint::capture(&root, &id) });
        self.snapshot = Some(cx.spawn(async move |this, cx| {
            if let Err(e) = snap.await {
                log::info!("no snapshot of the files for this message: {e}");
            }
            let _ = this.update(cx, |this, _| {
                this.snapshot = None;
                for line in std::mem::take(&mut this.held) {
                    this.write(line);
                }
            });
        }));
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

    /// A sent image, `shown`, goes with the next message too.
    fn attach_image(&mut self, shown: Shown, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt().is_some() {
            window.push_notification("Add it after the agent's question is answered.", cx);
            return;
        }
        self.attachments.push(Attachment { name: shown.name.to_string(), image: shown.image });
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

    /// A long text on the clipboard goes into the box as a short reference
    /// to it, which sending puts it back in place of. False for a short one.
    fn paste_long(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else { return false };
        // Orca's: characters that hide words from the person reading them
        // (tags, bidi overrides, zero-width runs) don't go in, and it says so.
        let (text, hidden) = strip_hidden(&raw);
        if hidden > 0 {
            let s = if hidden == 1 { "" } else { "s" };
            window.push_notification(format!("Removed {hidden} hidden character{s} from what was pasted."), cx);
        }
        let lines = text.lines().count();
        if lines <= PASTE_LINES && text.chars().count() <= PASTE_CHARS {
            if hidden > 0 {
                self.input.update(cx, |i, cx| i.insert(text, window, cx));
            }
            return hidden > 0;
        }
        self.pasted.push(text);
        let token = format!("[Pasted text #{} +{lines} lines]", self.pasted.len());
        self.input.update(cx, |i, cx| i.insert(token, window, cx));
        true
    }

    /// `text` with the pasted texts back in place of their references.
    fn unpaste(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (n, pasted) in self.pasted.iter().enumerate() {
            let token = format!("[Pasted text #{} +{} lines]", n + 1, pasted.lines().count());
            text = text.replace(&token, pasted);
        }
        text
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
            // T3 Code's "Agent not responding to Stop": still working a while
            // after, it offers to end the agent.
            self.stop_wait = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(STOP_PATIENCE).await;
                let _ = this.update(cx, |this, cx| {
                    this.stuck = this.t.busy;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// End the agent that doesn't stop: the turn ends here, and the next
    /// message starts it again on the conversation.
    fn force_stop(&mut self, cx: &mut Context<Self>) {
        self.stuck = false;
        self.stop_wait = None;
        self._events = None;
        self.close();
        self.driver.ended(&mut self.t, Some("Force stopped".into()));
        self.t.busy = false;
        self.t.version += 1;
        self.update_status(cx);
        self.refresh(cx);
    }

    fn set_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.mode_picked = true;
        self.driver.choose_mode(mode);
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
        self.driver.choose_fast(on);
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
        if self.t.models.is_empty() { self.offered.read(cx).offer(&self.agent(), &self.account).models } else { self.t.models.clone() }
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
            None => self.offered.read(cx).offer(&self.agent(), &self.account).effort,
        }
    }

    /// The permission modes to pick from: full access only when the agent
    /// was started in it, it can't be switched to.
    fn modes(&self) -> Vec<PermissionMode> {
        let mut modes = self.driver.modes();
        if self.mode == PermissionMode::Bypass && !modes.contains(&PermissionMode::Bypass) {
            modes.push(PermissionMode::Bypass);
        }
        modes
    }

    /// What the model picker shows of this chat.
    fn picker_shown(&self, cx: &App) -> model_picker::Shown {
        let agent = self.agent();
        // A chat begun goes on with another agent (Orca's harness switch);
        // not one of a subagent's, nor a draft that stays where it is.
        let locked = self.viewing.is_some() || (self.is_draft() && !self.movable);
        let mut agents = model_picker::chat_agents();
        if let Some(there) = self.offered.read(cx).installed() {
            agents.retain(|a| there.contains(a) || *a == agent);
        }
        if let Some((to, model)) = &self.switch_to {
            return model_picker::Shown {
                choice: model_picker::Choice { agent: Some(to.clone()), model: model.clone(), ..Default::default() },
                agents: agents.into_iter().map(Some).collect(),
                locked,
                account: self.account.clone(),
                ..Default::default()
            };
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
            own_models: self.t.models.clone(),
            fast_blocked: self.fast_blocked.clone(),
            modes: self.driver.caps().permission_modes.then(|| (self.mode, self.modes())),
            open_in: None,
            account: self.account.clone(),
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
                // Back to the chat's own agent: no switch.
                if self.switch_to.take().is_some() {
                    self.sync_picker(cx);
                }
                if let Some(model) = model
                    && self.model(cx).is_none_or(|m| m.value != *model)
                {
                    self.set_model(model.clone(), cx);
                }
            },
            PickerEvent::Model { agent: Some(agent), model } => {
                if self.is_draft() && self.movable && !self.preparing {
                    cx.emit(ChatEvent::Draft(DraftAsk::Agent(agent.clone(), model.clone())));
                } else if !self.is_draft() && self.viewing.is_none() {
                    // It goes on with that agent from the next message.
                    self.switch_to = Some((agent.clone(), model.clone()));
                    self.sync_picker(cx);
                    cx.notify();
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
    /// The model button's words while another agent is picked for the next
    /// message: its model, else the agent.
    fn switch_label(&self, cx: &App) -> Option<String> {
        let (agent, model) = self.switch_to.as_ref()?;
        let models = self.offered.read(cx).offer(agent, &self.account).models;
        let name = model_picker::in_use(&models, model.as_deref(), None).map(|m| m.name.replace(" (recommended)", ""));
        Some(name.unwrap_or_else(|| crate::agents::agent_short_name(agent)))
    }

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
        if let Some((query, _)) = self.skill_query(cx) {
            let skills: Vec<(String, String)> = self.t.skills.iter().map(|s| (s.name.clone(), s.description.clone())).collect();
            return Some(command_matches(&skills, &query));
        }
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

    /// The `$skill` the cursor ends, when the agent has skills (Codex's
    /// `$` mentions, as Orca offers them): what follows its `$`, and its
    /// byte range from the `$`. The list over the message box offers the
    /// skills it matches.
    fn skill_query(&self, cx: &App) -> Option<(String, std::ops::Range<usize>)> {
        if self.t.skills.is_empty() {
            return None;
        }
        let input = self.input.read(cx);
        let text = input.value();
        if self.slash_dismissed.as_deref() == Some(text.as_ref()) {
            return None;
        }
        word_at(&text, input.cursor(), '$')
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
            "fork" => self.fork_out(ForkThen::Empty, window, cx),
            "side" | "btw" => {
                let then = if rest.is_empty() { ForkThen::Empty } else { ForkThen::Send(rest) };
                self.fork_out(then, window, cx)
            },
            "mcp" => self.open_tray(TrayKind::Mcp, cx),
            "usage" => self.open_tray(TrayKind::Usage, cx),
            "new" => self.new_conversation(window, cx),
            _ => {},
        }
        cx.notify();
    }

    /// Fork this chat from its latest response into a new tab beside it,
    /// with `then` in its message box (`/side`, `/btw`, Ask in side chat);
    /// this one goes on as it is.
    fn fork_out(&mut self, then: ForkThen, window: &mut Window, cx: &mut Context<Self>) {
        let point =
            saved_path(self.driver.agent(), &self.account, &self.root, &self.session).and_then(|saved| self.driver.fork_point(&saved));
        let Some((through, at)) = point else {
            window.push_notification("There is nothing to fork yet: the chat has no answer saved.", cx);
            return;
        };
        let fork = tern_chat::Fork { from: self.session.clone(), through: Some(through) };
        cx.emit(ChatEvent::Fork { fork, at, then });
    }

    /// The mic (⌘⇧D): start dictating, or stop and have what was said put
    /// in the message box (T3 Code's voice input).
    fn toggle_dictation(&mut self, cx: &mut Context<Self>) {
        if self.viewing.is_some() {
            return;
        }
        self.voice_note = None;
        self.speech.update(cx, |s, cx| match s.status() {
            SpeechStatus::Idle => s.start(cx),
            SpeechStatus::Connecting | SpeechStatus::Recording => s.stop(cx),
            // The transcript is on its way.
            SpeechStatus::Stopping => {},
        });
        cx.notify();
    }

    /// Esc while dictating: the recording goes, nothing is put in; or the
    /// note over the mic goes.
    fn discard_dictation(&mut self, cx: &mut Context<Self>) -> bool {
        if self.speech.read(cx).status().is_active() {
            self.speech.update(cx, |s, cx| s.cancel(cx));
        } else if self.voice_note.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    fn on_speech(&mut self, ev: &SpeechEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            SpeechEvent::Final(text) if text.trim().is_empty() => self.say_voice("No speech heard".into(), false, cx),
            SpeechEvent::Final(text) => self.put_dictated(text.trim(), window, cx),
            SpeechEvent::Error(e) => {
                let why = match e {
                    SpeechError::PermissionDenied => {
                        "Tern can't use the microphone or speech recognition. Allow them in System Settings ▸ Privacy & Security."
                            .to_owned()
                    },
                    SpeechError::NoInputDevice => "There is no microphone to record from.".to_owned(),
                    SpeechError::Unsupported => {
                        "Dictation is off on this Mac. Turn it on in System Settings ▸ Keyboard ▸ Dictation.".to_owned()
                    },
                    SpeechError::Input(e) => format!("The microphone failed: {e}"),
                    SpeechError::Recognizer(e) => format!("Speech recognition failed: {e}"),
                };
                self.say_voice(why, true, cx);
            },
            SpeechEvent::Started | SpeechEvent::Partial(_) | SpeechEvent::Cancelled => {},
        }
        cx.notify();
    }

    /// Put what was said at the cursor, a space between it and a word before.
    fn put_dictated(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| {
            let at = i.cursor();
            let value = i.value();
            let spaced = value[..at.min(value.len())].chars().next_back().is_some_and(|c| !c.is_whitespace());
            let text = if spaced { format!(" {text}") } else { text.to_owned() };
            i.insert(text, window, cx);
            i.focus(window, cx);
        });
    }

    /// Say `text` over the mic; "No speech heard" goes by itself.
    fn say_voice(&mut self, text: String, error: bool, cx: &mut Context<Self>) {
        self.voice_note = Some((text.clone(), error));
        self._voice_note = (!error).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NO_SPEECH_NOTE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.voice_note.as_ref().is_some_and(|(t, _)| *t == text) {
                        this.voice_note = None;
                        cx.notify();
                    }
                });
            })
        });
    }

    /// The mic's values: whether it shows, what it does now, its note.
    fn voice_scope(&self, scope: template::Scope, cx: &App) -> template::Scope {
        let speech = self.speech.read(cx);
        let status = speech.status();
        let (note, error) = self.voice_note.as_ref().map_or((None, false), |(t, e)| (Some(t.as_str()), *e));
        scope
            .var("can_dictate", speech.has_recognizer() && self.viewing.is_none())
            .var("dictating", status.is_capturing())
            .var("transcribing", status == SpeechStatus::Stopping)
            .var("voice_note", note.is_some() && !status.is_active())
            .var("voice_note_text", note.unwrap_or_default())
            .var("voice_error", error)
            .slot("voice_wave", SpeechWaveform::new(&self.speech).w(px(120.)).with_size(px(16.)).into_any_element())
    }

    /// Read reply `at` aloud with the system's voice, or stop reading it.
    fn read_aloud(&mut self, at: usize, markdown: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A click on the one reading stops it; on another, that one reads.
        if let Some((was, mut child)) = self.speaking.take() {
            let _ = child.kill();
            let _ = child.wait();
            if was == at {
                return cx.notify();
            }
        }
        let text = spoken(markdown);
        match speak(&text) {
            Ok(child) => {
                self.speaking = Some((at, child));
                // Wake when it is done, so the button shows Read aloud again.
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(500)).await;
                        let done = this
                            .update(cx, |this, cx| match &mut this.speaking {
                                Some((a, child)) if *a == at => {
                                    let over = child.try_wait().ok().flatten().is_some();
                                    if over {
                                        this.speaking = None;
                                        cx.notify();
                                    }
                                    over
                                },
                                _ => true,
                            })
                            .unwrap_or(true);
                        if done {
                            break;
                        }
                    }
                })
                .detach();
            },
            Err(e) => window.push_notification(format!("Couldn't read it aloud: {e}"), cx),
        }
        cx.notify();
    }

    /// Fork the conversation from the reply at entry `ix` (T3 Code's "Fork
    /// from this response"): a chat beside it goes on from a copy cut after
    /// that reply's turn.
    /// Go on with the agent picked for the next message (Orca's harness
    /// switch): the one running ends, the picked one starts a conversation
    /// of its own under a new id, after a "Switched from" divider. What the
    /// earlier agents said stays on screen, and their conversations are
    /// kept with the new one's (see [`chain_path`]) to show again. Returns
    /// what the new agent is told of it before the message.
    fn commit_switch(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let (agent, model) = self.switch_to.take()?;
        let driver = tern_chat::chat_driver(agent.as_str())?;
        let from = self.agent();
        let carried = tern_chat::carry::context(&self.t.entries);
        // What shows of this part, where nothing else keeps it.
        if self.keeps_lines()
            && !self.lines.is_empty()
            && let Err(e) = write_lines(&self.session, &std::mem::take(&mut self.lines))
        {
            log::warn!("chat: can't keep what {} said: {e}", self.session);
        }
        self._events = None;
        self.close();
        self.driver.ended(&mut self.t, None);
        let mut chain = read_chain(&self.session);
        chain.push((from.clone(), self.session.clone()));
        let session = tern_chat::new_session_id();
        if let Err(e) = write_chain(&session, &chain) {
            log::warn!("chat: can't keep the agents before {session}: {e}");
        }
        if let Some(path) = draft_path(&self.session) {
            let _ = std::fs::remove_file(path);
        }
        // The old agent's news (its models, commands, limits) isn't the new one's.
        let mut entries = std::mem::take(&mut self.t.entries);
        entries.push(switch_divider(&from, &agent));
        let (disk, title, version) = (std::mem::take(&mut self.t.disk), self.t.title.take(), self.t.version);
        self.t = Transcript { entries, disk, title, version: version + 1, ..Default::default() };
        self.prior = self.t.entries.len();
        self.forget_rows();
        self.driver = driver;
        self.session = session;
        (self.model_picked, self.effort_picked, self.settings, self.settings_asked) = (model, None, None, false);
        (self.fast, self.ultracode, self.fast_blocked) = (false, false, None);
        if !self.driver.modes().contains(&self.mode) {
            (self.mode, self.mode_picked, self.build_mode) = (PermissionMode::Default, false, PermissionMode::Default);
        }
        (self.context, self.handoff, self.limit_closed) = (None, Handoff::default(), None);
        self.trusted = crate::folder_trust::trusted(&self.account, &self.root);
        self.usage = self.usage_view(cx);
        cx.emit(ChatEvent::Conversation);
        cx.emit(ChatEvent::Context);
        carried
    }

    /// The agent named its own id `new` for the conversation started under
    /// Tern's (OpenCode's, Codex's): the agents before it go with it. Not
    /// for one it saved under the old id (Claude's `/clear`, a handoff:
    /// another conversation).
    fn chain_follows(&self, new: &str) {
        if let (Some(from), Some(to)) = (side_path(&self.session), side_path(new))
            && from.exists()
        {
            let _ = std::fs::rename(&from, &to);
        }
        let (Some(from), Some(to)) = (chain_path(&self.session), chain_path(new)) else { return };
        if from.exists()
            && saved_path(self.driver.agent(), &self.account, &self.root, &self.session).is_none()
            && let Err(e) = std::fs::rename(&from, &to)
        {
            log::warn!("chat: can't keep the agents before {new}: {e}");
        }
    }

    /// The agent saves no conversation Tern reads: its lines are kept.
    fn keeps_lines(&self) -> bool {
        !tern_chat::sessions::saves_transcripts(self.driver.agent())
    }

    /// What the chat's earlier agents said, each part after its
    /// conversation saved (else as its lines were kept), with the divider
    /// of its switch.
    fn prior_entries(&self) -> Vec<Entry> {
        let chain = read_chain(&self.session);
        let mut out = Vec::new();
        for (i, (agent, session)) in chain.iter().enumerate() {
            let saved = saved_path(agent.as_str(), &self.account, &self.root, session);
            match (tern_chat::chat_driver(agent.as_str()), saved) {
                (Some(mut driver), Some(path)) => {
                    let record = record_path(session).map(|p| tern_chat::read_record(&p)).unwrap_or_default();
                    let mut t = Transcript::default();
                    match driver.load(&mut t, &path, None, record) {
                        Ok(()) => out.extend(t.entries),
                        Err(e) => log::warn!("chat: read {}: {e}", path.display()),
                    }
                },
                // One that saves nothing Tern reads: the lines kept as it left.
                (Some(mut driver), None) => {
                    let mut t = Transcript::default();
                    tern_chat::replay(driver.as_mut(), &mut t, &read_lines(session));
                    driver.ended(&mut t, None);
                    out.extend(t.entries);
                },
                (None, _) => {},
            }
            let next = chain.get(i + 1).map_or_else(|| self.agent(), |(a, _)| a.clone());
            out.push(switch_divider(agent, &next));
        }
        out
    }

    fn fork_from(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.t.entries.iter().skip(ix + 1).find_map(|e| match e {
            Entry::User { id: Some(id), at, .. } => Some((id.clone(), *at)),
            _ => None,
        });
        // The latest turn's reply: as `/fork`.
        let Some((next, at)) = next else { return self.fork_out(ForkThen::Empty, window, cx) };
        let point = saved_path(self.driver.agent(), &self.account, &self.root, &self.session)
            .and_then(|saved| self.driver.rewind_point(&saved, &next));
        let Some(through) = point else {
            window.push_notification("The conversation can't be forked from this response.", cx);
            return;
        };
        let fork = tern_chat::Fork { from: self.session.clone(), through };
        cx.emit(ChatEvent::Fork { fork, at: at.map(|a| a.saturating_sub(1)), then: ForkThen::Empty });
    }

    /// Begin as a copy of another conversation (see [`Self::fork_out`]): its
    /// history shows, the agent starts on the copy, and `question` is sent.
    pub fn begin_fork(&mut self, fork: tern_chat::Fork, at: Option<u64>, then: ForkThen, window: &mut Window, cx: &mut Context<Self>) {
        self.session = fork.from.clone();
        // Up to the cut (saved at `at`): what came after isn't in the copy.
        self.load_history(at.map(|ms| ms + 1), cx);
        // T3 Code's "Forked from conversation" divider, after the copy.
        if !self.t.entries.is_empty() {
            self.t.entries.push(Entry::Notice { error: false, text: "Forked from the conversation above".into() });
        }
        self.t.history = self.t.entries.len();
        self.t.busy = false;
        self.side_of = matches!(then, ForkThen::Send(_) | ForkThen::Draft(_)).then(|| fork.from.clone());
        self.fork = Some(fork);
        cx.emit(ChatEvent::Title);
        match then {
            ForkThen::Empty => {},
            ForkThen::Send(question) => {
                self.input.update(cx, |i, cx| i.set_value(question, window, cx));
                self.send(false, window, cx);
            },
            ForkThen::Draft(draft) => self.input.update(cx, |i, cx| i.set_value(draft, window, cx)),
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
                    Control::Title { .. }
                    | Control::TitleFor { .. }
                    | Control::Rename { .. }
                    | Control::Settings
                    | Control::StopTask { .. }
                    | Control::ContextUsage
                    | Control::GoalClear
                    | Control::GoalStatus { .. } => {},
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
    /// The rail panel's filter box (Orca's "Filter your messages").
    fn ensure_rail_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rail_filter.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter your messages"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.rail_pick = None;
                cx.notify();
            },
            InputEvent::PressEnter { .. } => this.rail_choose(None, window, cx),
            InputEvent::Blur => cx.notify(),
            _ => {},
        });
        self.rail_filter = Some((input, sub));
    }

    /// The rail's messages: the row, the words (as filtered and shown, on
    /// one line) and the time.
    fn rail_items(&self) -> Vec<(usize, String, String)> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(r, row)| match row {
                Row::User(i) => match self.shown().entries.get(*i) {
                    Some(Entry::User { text, images, at, .. }) => Some((r, rail_label(text, images.len()), timeline::message_time(*at).0)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// Which of the messages at `rows` is being read.
    fn rail_current(&self, rows: &[usize], cx: &App) -> Option<usize> {
        let s = self.scroller.read(cx);
        let top = s.visible_top();
        let went = self.rail_went.as_ref().filter(|w| w.rests(top)).and_then(|w| rows.iter().position(|r| *r == w.row));
        went.or_else(|| rail_at(rows, top.item_ix, !s.is_scrolled_up()))
    }

    /// Go to the rail's message at `row` and mark it, also when it is too
    /// near the end to get to the top (as Orca).
    fn rail_go(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.rail_went = Some(RailWent { row, top: None });
        self.scroller.update(cx, |s, cx| s.scroll_to_item(row, cx));
        // Where it comes to rest is known once the next frame is laid out.
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |this, _, cx| {
                let top = this.scroller.read(cx).visible_top();
                if let Some(w) = this.rail_went.as_mut().filter(|w| w.row == row) {
                    w.top = Some(top);
                }
            });
        });
        // The panel would lie over the message it went to; it opens again
        // once the pointer comes back to the rail.
        self.rail_close(window, cx);
    }

    /// The rail panel's values: open while the mouse is over the rail or
    /// its filter has the keys; the messages matching the filter.
    fn rail_panel_scope(
        &self,
        scope: template::Scope,
        items: &[(usize, String, String)],
        current: Option<usize>,
        window: &Window,
        cx: &App,
    ) -> template::Scope {
        let Some((input, _)) = &self.rail_filter else { return scope.var("rail_open", false) };
        let open = self.rail_hover || input.read(cx).focus_handle(cx).is_focused(window);
        if !open {
            self.rail_scrolled.set(None);
            return scope.var("rail_open", false);
        }
        let query = self.rail_query(cx);
        let results = rail_filter(items, &query);
        let now = current.and_then(|c| results.iter().position(|(k, _)| *k == c));
        let marked = self.rail_marked(results.len(), now, !query.is_empty());
        if self.rail_scrolled.get() != marked {
            let opens = self.rail_scrolled.replace(marked).is_none();
            match marked {
                // Its first frame doesn't know yet that it scrolls, and would
                // drop a scroll only as far as needed.
                Some(m) if opens => self.rail_scroll.scroll_to_top_of_item(m),
                Some(m) => self.rail_scroll.scroll_to_item(m),
                None => {},
            }
        }
        let count = if query.is_empty() { String::new() } else { format!("{} of {}", results.len(), items.len()) };
        let rows = results
            .iter()
            .enumerate()
            .map(|(j, (k, at))| {
                let (_, words, time) = &items[*k];
                // A match further in shows from it, after an ellipsis (Orca's).
                let label = match at {
                    Some(at) if *at > 0 => format!("…{}", words.chars().skip(*at).collect::<String>()),
                    _ => words.clone(),
                };
                template::Scope::default()
                    .var("label", label)
                    .var("time", time.as_str())
                    .var("on", Some(j) == marked)
                    .var("current", Some(*k) == current)
            })
            .collect();
        scope
            .var("rail_open", true)
            .var("rail_count", count)
            .var("rail_none", results.is_empty())
            .list("rail_results", rows)
            .slot("rail_filter", Input::new(input).appearance(false).small().w_full())
    }

    fn rail_query(&self, cx: &App) -> String {
        self.rail_filter.as_ref().map(|(i, _)| i.read(cx).value().trim().to_owned()).unwrap_or_default()
    }

    /// The marked result: by ↑/↓, else the message at the top (no filter)
    /// or the first match.
    fn rail_marked(&self, results: usize, current: Option<usize>, filtered: bool) -> Option<usize> {
        if results == 0 {
            return None;
        }
        Some(self.rail_pick.unwrap_or(if filtered { 0 } else { current.unwrap_or(results - 1) }).min(results - 1))
    }

    /// Go to result `at` (the marked one when None) and close the panel.
    fn rail_choose(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.rail_items();
        let query = self.rail_query(cx);
        let results = rail_filter(&items, &query);
        let rows: Vec<usize> = items.iter().map(|(r, ..)| *r).collect();
        let now = self.rail_current(&rows, cx);
        let current = now.and_then(|c| results.iter().position(|(k, _)| *k == c));
        let Some(pick) = at.or_else(|| self.rail_marked(results.len(), current, !query.is_empty())) else { return };
        let Some(&(k, _)) = results.get(pick) else { return };
        let row = items[k].0;
        self.rail_go(row, window, cx);
    }

    fn rail_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rail_hover = false;
        self.rail_pick = None;
        if let Some((input, _)) = &self.rail_filter {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        self.input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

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
        self.load_history(None, cx);
        cx.emit(ChatEvent::Title);
        cx.emit(ChatEvent::Conversation);
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    /// The files the `@word` the cursor ends matches, best first; None when
    /// the cursor ends none (or the list was dismissed for this text).
    fn mention_matches(&self, cx: &App) -> Option<Vec<Mention>> {
        let input = self.input.read(cx);
        let text = input.value();
        if self.mention_dismissed.as_deref() == Some(text.as_ref()) {
            return None;
        }
        let (query, _) = mention_at(&text, input.cursor())?;
        let files = mention_hits(&query, &self.files).into_iter().map(Mention::File);
        let chats = chat_hits(&query, &self.chat_list, &self.session).into_iter().map(|(id, title)| Mention::Chat(id, title));
        // The chats after the best few files, so the list shows them too.
        let mut files: Vec<Mention> = files.collect();
        let rest = files.split_off(files.len().min(3));
        Some(files.into_iter().chain(chats).chain(rest).collect())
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
        let account = self.account.clone();
        let chats_root = root.clone();
        let chats = cx.background_spawn(async move {
            let mut chats: Vec<(std::time::SystemTime, String, String)> = Vec::new();
            for agent in [tern_agent::CLAUDE, tern_agent::CODEX] {
                if let Some(config) = agent_config(agent, &account) {
                    chats.extend(tern_chat::sessions::saved(agent, &config, &chats_root).into_iter().map(|s| (s.modified, s.id, s.title)));
                }
            }
            chats.sort_by_key(|c| std::cmp::Reverse(c.0));
            chats.into_iter().map(|(_, id, title)| (id, title)).collect::<Vec<_>>()
        });
        self._files = Some(cx.spawn(async move |this, cx| {
            let chats = chats.await;
            let _ = this.update(cx, |this, _| this.chat_list = Arc::new(chats));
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
        let mention = match &matches[pick] {
            Mention::File(path) if path.contains(' ') => format!("@\"{path}\" "),
            Mention::File(path) => format!("@{path} "),
            // A chat is attached, its chip over the box; the `@word` goes.
            Mention::Chat(id, title) => {
                let (id, title) = (id.clone(), title.clone());
                let next = format!("{}{}", &text[..range.start], &text[range.end..]);
                let col = text[..range.start].rsplit('\n').next().map_or(0, str::len) as u32;
                let line = text[..range.start].matches('\n').count() as u32;
                self.input.update(cx, |i, cx| {
                    i.set_value(next, window, cx);
                    i.set_cursor_position(Position::new(line, col), window, cx);
                });
                self.mention = 0;
                self.attach_chat(&id, &title, window, cx);
                return true;
            },
        };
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
        // A skill goes in place of the `$word`, where it is typed.
        if let Some((_, range)) = self.skill_query(cx) {
            let text = self.input.read(cx).value().to_string();
            let before = format!("{}${name} ", &text[..range.start]);
            let line = before.matches('\n').count() as u32;
            let col = before.rsplit('\n').next().map_or(0, str::len) as u32;
            let next = format!("{before}{}", &text[range.end..]);
            self.input.update(cx, |i, cx| {
                i.set_value(next, window, cx);
                i.set_cursor_position(Position::new(line, col), window, cx);
            });
            self.slash = 0;
            cx.notify();
            return true;
        }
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
        self.q = prompt::Question::default();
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
        self.q = prompt::Question::default();
        self.ask_folded = false;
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
            // Orca's: the card folds to a strip; Deny is on the card.
            self.ask_folded = true;
            self.card_focus.focus(window, cx);
            cx.notify();
        }
        true
    }

    /// Pick option `label` of the question shown: one that takes a single
    /// answer moves on a moment later (picking it again takes it back).
    fn q_pick(&mut self, label: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, ask)) = self.question() else { return };
        let ask = ask.clone();
        let moves_on = self.q.pick(&ask, &label);
        self._advance = moves_on.then(|| {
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
        let Some((ix, ask)) = self.question().map(|(ix, a)| (ix, a.clone())) else { return };
        match self.q.advance(&ask) {
            None => self.q_go(self.q.step, window, cx),
            Some(Some(answers)) => self.answer(ix, Answer::Answered(answers), cx),
            Some(None) => self.answer(ix, Answer::Deny, cx),
        }
    }

    /// Enter on the card or its answer box: on, once the question has an answer.
    fn q_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.q_typed_changed(cx);
        if self.question().is_some() && self.q.answered(self.q.step) {
            self.q_advance(window, cx);
        }
    }

    /// Show question `step` of the card, with the words typed for it.
    fn q_go(&mut self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, ask)) = self.question() else { return };
        let ask = ask.clone();
        self._advance = None;
        self.q.go(&ask, step);
        let text = self.q.typed(self.q.step).to_owned();
        self.answer_box.update(cx, |i, cx| i.set_value(text, window, cx));
        cx.notify();
    }

    /// Fold the question card to a line (or open it again), keeping the keys on it.
    fn q_fold(&mut self, fold: bool, window: &mut Window, cx: &mut Context<Self>) {
        self._advance = None;
        self.q.folded = fold;
        self.card_focus.focus(window, cx);
        cx.notify();
    }

    /// The answer box changed: words typed answer the question shown
    /// (instead of its option, when it takes one).
    fn q_typed_changed(&mut self, cx: &mut Context<Self>) {
        let Some((_, ask)) = self.question() else { return };
        let ask = ask.clone();
        let text = self.answer_box.read(cx).value().to_string();
        if self.q.set_typed(&ask, &text) {
            self._advance = None;
            cx.notify();
        }
    }

    /// The question card's keys, when its answer box hasn't them: a digit
    /// picks that option, ←/→ step through the questions, Enter goes on.
    fn q_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if self.answer_box.focus_handle(cx).is_focused(window) || k.modifiers.modified() || e.is_held {
            return;
        }
        let Some(labels) = self.question().map(|(_, a)| a.questions().get(self.q.step).map(|q| q.2.clone()).unwrap_or_default()) else {
            return;
        };
        match k.key.as_str() {
            "left" if self.q.step > 0 => self.q_go(self.q.step - 1, window, cx),
            "right" => self.q_go(self.q.step + 1, window, cx),
            "enter" if self.q.answered(self.q.step) => self.q_advance(window, cx),
            "escape" => self.q_fold(true, window, cx),
            d => match d.parse::<usize>().ok().filter(|n| (1..=9).contains(n)).and_then(|n| labels.get(n - 1)) {
                Some(label) => self.q_pick(label.clone(), window, cx),
                None => return,
            },
        }
        cx.stop_propagation();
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
        self.sync_limit(cx);
        // A session read back (or cut short) comes in many entries at once.
        let n = self.t.entries.len();
        if n < self.entries_seen || n - self.entries_seen > LIVE_BURST {
            self.live_from = n;
        }
        self.entries_seen = n;
        self.update_thumbs();
        let rows = self.build(cx);
        self.update_texts(&rows, cx);
        self.update_diffs(&rows, cx);
        self.update_outputs(&rows);
        self.update_prs(&rows, cx);
        let gaps = timeline::row_gaps(&rows);
        if self.changed_at.is_none() && self.seen_mark() != self.seen {
            self.changed_at = Some(Instant::now());
        }
        self.new_row = self.new_row_of(&rows);
        let marked = self.new_row;
        // The marker makes its row taller: a row of its own to measure.
        let sigs: Vec<u64> = rows
            .iter()
            .zip(&gaps)
            .enumerate()
            .map(|(i, (r, g))| self.sig(r, *g) ^ if Some(i) == marked { 0x9e37_79b9_7f4a_7c15 } else { 0 })
            .collect();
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
        if let Some((entry, offset)) = self.restore.take_if(|_| !self.rows.is_empty())
            && let Some(item_ix) = self.rows.iter().position(|r| row_entry(r).is_some_and(|e| e >= entry))
        {
            self.scroller.update(cx, |s, cx| s.hold(gpui_kit::ListOffset { item_ix, offset_in_item: offset }, cx));
        }
        self.update_status(cx);
        cx.notify();
    }

    /// Keep a text view for each reply `rows` show, given its latest text.
    fn update_texts(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        for row in rows {
            let Row::Text { ix, .. } = row else { continue };
            let Some(Entry::Text { text, .. }) = shown_of(&self.t, self.viewing.as_deref()).entries.get(*ix) else { continue };
            if self.texts.get(ix).is_some_and(|(_, had, _)| had == text) {
                continue;
            }
            // A path in a code span opens with a click, as T3 Code's do.
            let (cache, root) = (&mut self.code_paths, &self.root);
            // Only files found are kept: one named before it is written is
            // looked for again as the text grows.
            let given = crate::links::link_code_paths(text, |p| {
                if let Some(found) = cache.get(p) {
                    return Some(found.clone());
                }
                let found = crate::links::resolve_here(p, std::slice::from_ref(root))?;
                cache.insert(p.to_owned(), found.clone());
                Some(found)
            })
            .into_owned();
            match self.texts.get_mut(ix) {
                Some((state, had, was)) => {
                    // Streamed text grows at its end; anything else is new text.
                    match given.strip_prefix(was.as_str()) {
                        Some(more) => state.update(cx, |s, cx| s.push_str(more, cx)),
                        None => state.update(cx, |s, cx| s.set_text(&given, cx)),
                    }
                    *had = text.clone();
                    *was = given;
                },
                None => {
                    let state = cx.new(|cx| TextViewState::markdown(&given, cx).selectable(true));
                    self.texts.insert(*ix, (state, text.clone(), given));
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
        for (state, ..) in self.texts.values() {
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
                        if let Some((state, ..)) = self.texts.get(ix) {
                            let text = state.read(cx).rendered_text();
                            hits.extend(find_in(text.as_str(), &query).into_iter().map(|r| Hit { entry: *ix, range: Some(r) }));
                        }
                    },
                    Row::User(ix) => {
                        if let Some(Entry::User { text, .. }) = self.shown().entries.get(*ix)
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
        for (ix, (state, ..)) in &self.texts {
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
            if let (Some(r), Some((state, ..))) = (hit.range, self.texts.get(&hit.entry)) {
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
        (0..images.len()).map(|at| template::Scope::default().slot("thumb", thumb(&images, at, me, false))).collect()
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
                Row::Line(ix) if self.open.contains(&Open::Tool(*ix)) => match self.shown().entries.get(*ix) {
                    Some(Entry::Tool(t)) => (*ix, t.clone()),
                    _ => continue,
                },
                Row::Diff(body) => {
                    for (n, file) in self.turn_files(*body).iter().enumerate() {
                        if !self.open.contains(&Open::DiffFile(*body, n)) {
                            continue;
                        }
                        if let Some(patch) = file.patch.clone().filter(|p| !p.is_empty()) {
                            want.insert(disk_key(*body, n), (patch, file.path.clone(), false));
                        }
                        for &ix in &file.edits {
                            if let Some(Entry::Tool(t)) = self.shown().entries.get(ix)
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
            let Some(Entry::Tool(tool)) = shown_of(&self.t, self.viewing.as_deref()).entries.get(ix) else { continue };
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

    /// Start a comment on `range` of diff `diff` (T3 Code's add-comment
    /// button beside a line): a box opens under its last line.
    fn open_comment(&mut self, diff: usize, range: DiffLineRange, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8).submit_on_enter(true).placeholder("Comment on these lines"));
        input.update(cx, |i, cx| i.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { secondary: false, shift: false } => this.save_comment(cx),
            InputEvent::Change => {
                this.comment_typed = this.comment_typed.wrapping_add(1);
                this.refresh(cx);
            },
            _ => {},
        });
        self.comment_draft = Some(CommentDraft { diff, range, input, _sub: sub });
        self.refresh(cx);
    }

    /// Keep the comment being written, for the next message; an empty one
    /// is left.
    fn save_comment(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.comment_draft.take() else { return };
        let text = draft.input.read(cx).value().trim().to_owned();
        if let Some(d) = self.diffs.get(&draft.diff).filter(|_| !text.is_empty()) {
            let excerpt = d.state.read(cx).range_text(&draft.range);
            self.next_comment += 1;
            self.diff_comments.push(DiffComment {
                id: self.next_comment,
                diff: draft.diff,
                label: range_label(&draft.range),
                range: draft.range,
                excerpt,
                text,
            });
        }
        self.refresh(cx);
    }

    /// The comments on diff `ix` and the one being written there, as the
    /// diff annotates its lines, with the height they add where 1rem is `rem`.
    fn comment_annotations(&self, ix: usize, rem: f32) -> (Vec<DiffAnnotation>, f32) {
        let at = |r: &DiffLineRange| DiffLinePosition::new(r.path().clone(), r.end_side(), r.end());
        let mut notes: Vec<DiffAnnotation> = self
            .diff_comments
            .iter()
            .filter(|c| c.diff == ix)
            .map(|c| DiffAnnotation::line(SharedString::from(format!("comment-{}", c.id)), at(&c.range)))
            .collect();
        // A comment: the annotation's padding and border, its own, its
        // head line and its words (a line each 1.6rem, at most 3 before it scrolls).
        let mut height: f32 =
            self.diff_comments.iter().filter(|c| c.diff == ix).map(|c| rem * (5. + 1.6 * c.text.lines().count().clamp(1, 3) as f32)).sum();
        if let Some(d) = self.comment_draft.as_ref().filter(|d| d.diff == ix) {
            notes.push(DiffAnnotation::line("comment-draft", at(&d.range)));
            height += rem * 11.;
        }
        (notes, height)
    }

    /// `diff` (diff `ix`) with its lines open to comments: the add button
    /// beside each, the comments under theirs (template `chat.diff.comment`).
    fn commentable(&self, diff: Diff, ix: usize, me: &WeakEntity<Self>) -> Diff {
        let (notes, _) = self.comment_annotations(ix, 0.);
        let comments: HashMap<String, (String, String)> =
            self.diff_comments.iter().map(|c| (format!("comment-{}", c.id), (c.label.clone(), c.text.clone()))).collect();
        let draft = self.comment_draft.as_ref().filter(|d| d.diff == ix).map(|d| (d.input.clone(), range_label(&d.range)));
        let (add, me) = (me.clone(), me.clone());
        diff.annotations(notes)
            .on_add_annotation(move |range, window, cx| {
                let range = range.clone();
                let _ = add.update(cx, |this, cx| this.open_comment(ix, range, window, cx));
            })
            .render_annotation(move |note, _, cx| {
                let id = note.id().to_string();
                let scope = match (&draft, comments.get(&id)) {
                    (Some((input, label)), _) if id == "comment-draft" => template::Scope::new("comment")
                        .var("draft", true)
                        .var("label", label.as_str())
                        .slot("input", Textarea::new(input).appearance(false).w_full()),
                    (_, Some((label, text))) => {
                        template::Scope::new("comment").var("draft", false).var("label", label.as_str()).var("text", text.as_str())
                    },
                    _ => return div().into_any_element(),
                };
                let me = me.clone();
                template::render(
                    "chat.diff.comment",
                    scope,
                    &mut |name, _, f| match (name, f) {
                        ("comment_cancel", Framed::Button(b)) => b
                            .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.comment_draft = None;
                                this.refresh(cx);
                            }))
                            .into_any_element(),
                        ("comment_save", Framed::Button(b)) => {
                            b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.save_comment(cx))).into_any_element()
                        },
                        ("comment_delete", Framed::Button(b)) => {
                            let id = id.clone();
                            b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.diff_comments.retain(|c| format!("comment-{}", c.id) != id);
                                this.refresh(cx);
                            }))
                            .into_any_element()
                        },
                        (_, f) => f.into_any_element(),
                    },
                    cx,
                )
            })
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
        let e = |ix: usize| self.shown().entries.get(ix);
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
                for (n, file) in self.turn_files(*body).iter().enumerate() {
                    (&file.path, file.added, file.removed, self.open.contains(&Open::DiffFile(*body, n))).hash(&mut h);
                    for ix in &file.edits {
                        self.diffs.get(ix).map(|d| d.lines).hash(&mut h);
                    }
                }
                self.open.contains(&Open::DiffAll(*body)).hash(&mut h);
                // Its comments, and the one being written.
                for c in &self.diff_comments {
                    (c.id, c.diff).hash(&mut h);
                }
                self.comment_draft.as_ref().map(|d| (d.diff, format!("{:?}", d.range), self.comment_typed)).hash(&mut h);
            },
            Row::Run(ixs) => {
                self.shown().busy.hash(&mut h);
                for ix in ixs {
                    tool(*ix, &mut h);
                }
            },
            Row::Activity => {
                format!("{:?}", self.shown().entries.last()).hash(&mut h);
                self.waiting().hash(&mut h);
            },
            Row::Queued(at) => {
                if let Some(q) = self.queue.get(*at) {
                    (&q.text, q.attachments.len(), q.editor.as_ref().map(|(e, _)| (e.entity_id(), self.queue_typed))).hash(&mut h);
                }
                (self.t.busy, self.stopped(), self.queue.len()).hash(&mut h);
            },
            Row::QueueMore => (self.queue.len(), self.queue_all).hash(&mut h),
            Row::PullRequests(body) => {
                for pr in self.turn_prs(*body) {
                    let look = self.prs.get(&pr.key());
                    (pr.key(), look.map(|l| (&l.info, l.settled))).hash(&mut h);
                }
                self.open.contains(&Open::PullRequests(*body)).hash(&mut h);
            },
            Row::Bar { .. } => {},
            // A subagent's card: as it stands, its time by the second.
            Row::Agent { .. } | Row::Agents(_) => {
                let look = timeline::Look { t: self.shown(), open: &self.open, root: &self.root, working_ms: 0 };
                format!("{:?}", look.row(row)).hash(&mut h);
            },
        }
        for o in &self.open {
            let start = match row {
                Row::Line(ix) | Row::Tasks(ix) | Row::Reasoning { ix, .. } | Row::Raw(ix) | Row::Receipt(ix) | Row::User(ix) => Some(*ix),
                Row::Run(ixs) | Row::Agents(ixs) => ixs.first().copied(),
                Row::Bar { user, .. } => Some(*user),
                Row::Activity => self.shown().entries.len().checked_sub(1),
                _ => None,
            };
            if Some(match o {
                Open::Tool(i)
                | Open::Run(i)
                | Open::Thinking(i)
                | Open::Raw(i)
                | Open::Turn(i)
                | Open::Prompt(i)
                | Open::Receipt(i)
                | Open::Agents(i)
                | Open::Message(i) => *i,
                // The diff and pull request rows hash their own opens.
                Open::DiffFile(..) | Open::DiffAll(_) | Open::PullRequests(_) => continue,
            }) == start
            {
                format!("{o:?}").hash(&mut h);
            }
        }
        h.finish()
    }

    /// The timeline's rows, from the entries, then the waiting messages,
    /// where they will land; a long queue shows its first ones (and the one
    /// being edited) until Show all.
    fn build(&self, cx: &App) -> Vec<Row> {
        let mut rows = timeline::build(self.shown(), &self.open);
        if !chat_flags(cx).0 {
            rows.retain(|r| !matches!(r, Row::PullRequests(_)));
        }
        if self.viewing.is_some() {
            return rows;
        }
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

    /// The files the turn whose body starts at `body` changed.
    fn turn_files(&self, body: usize) -> Vec<TurnFile> {
        timeline::turn_files(self.shown(), timeline::turn_range(self.shown(), body))
    }

    /// The pull requests the turn at `body` opened.
    fn turn_prs(&self, body: usize) -> Vec<OpenedPr> {
        pull_requests::turn_prs(self.shown(), timeline::turn_range(self.shown(), body))
    }

    /// Ask `gh` of the cards' pull requests that are due, and wake when the
    /// next one is (see [`crate::pr_card::Look::wait`]).
    fn update_prs(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let changes = pull_requests::changes(self.shown());
        let changed = std::mem::replace(&mut self.pr_changes, changes) != changes;
        let now = Instant::now();
        let mut next: Option<Duration> = None;
        for row in rows {
            let Row::PullRequests(body) = row else { continue };
            for pr in self.turn_prs(*body) {
                // Only GitHub's are read; a GitLab one shows its name.
                let look = self.prs.entry(pr.key()).or_default();
                if pr.host != pull_requests::Host::GitHub {
                    look.settled = true;
                    continue;
                }
                if look.asking {
                    continue;
                }
                match look.wait(now, changed) {
                    Some(d) if d.is_zero() => {
                        look.asking = true;
                        let (key, url, dir) = (pr.key(), pr.url.clone(), self.root.clone());
                        cx.spawn(async move |this, cx| {
                            let info = cx.background_spawn(async move { crate::pr_card::read(&url, &dir) }).await;
                            let _ = this.update(cx, |this, cx| {
                                this.prs.entry(key).or_default().got(info, Instant::now());
                                this.refresh(cx);
                            });
                        })
                        .detach();
                    },
                    Some(d) => next = Some(next.map_or(d, |n| n.min(d))),
                    None => {},
                }
            }
        }
        self._pr_wake = next.map(|d| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(d).await;
                let _ = this.update(cx, |this, cx| {
                    this.pr_due = true;
                    cx.notify();
                });
            })
        });
    }

    /// The mouse entered or left a link: a card for it opens after a moment
    /// on it (350 ms, as Orca's), and closes a moment after the mouse left
    /// both the link and the card.
    fn link_hovered(&mut self, cx: &mut Context<Self>) {
        let here = self.transcript_at.get();
        let hover =
            gpui_kit::component::text::hovered_link(cx).filter(|h| h.window == self.peek_window && here.contains(&h.bounds.center()));
        let Some((h, target)) = hover.and_then(|h| link_peek::target(&h.url).map(|t| (h, t))) else {
            match &self.peek {
                None => {},
                Some(p) if !p.shown => {
                    self.peek = None;
                    self._peek_wait = None;
                },
                Some(_) => self.close_peek_soon(cx),
            }
            return;
        };
        if let Some(p) = &mut self.peek
            && p.url == h.url.as_ref()
        {
            p.at = h.bounds;
            if p.shown {
                self._peek_wait = None;
            }
            return;
        }
        let was_shown = self.peek.as_ref().is_some_and(|p| p.shown);
        self.peek = Some(Peek { url: h.url.to_string(), target, at: h.bounds, shown: false, found: None, image: None, icon: None });
        self._peek_load = None;
        if was_shown {
            cx.notify();
        }
        self._peek_wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(350)).await;
            let _ = this.update(cx, |this, cx| this.show_peek(cx));
        }));
    }

    /// Close the card in a moment, unless the mouse comes back to it.
    fn close_peek_soon(&mut self, cx: &mut Context<Self>) {
        self._peek_wait = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let _ = this.update(cx, |this, cx| {
                let on_link = gpui_kit::component::text::hovered_link(cx)
                    .is_some_and(|h| this.peek.as_ref().is_some_and(|p| p.url == h.url.as_ref()));
                if !this.peek_hovered && !on_link {
                    this.close_peek(cx);
                }
            });
        }));
    }

    fn close_peek(&mut self, cx: &mut Context<Self>) {
        if self.peek.take().is_some_and(|p| p.shown) {
            cx.notify();
        }
        (self._peek_wait, self._peek_load, self.peek_hovered) = (None, None, false);
    }

    /// Open the card, and read what it shows: kept from a moment ago, or
    /// asked of `gh` / the page now.
    fn show_peek(&mut self, cx: &mut Context<Self>) {
        let web = chat_flags(cx).1;
        let Some(p) = &mut self.peek else { return };
        p.shown = true;
        cx.notify();
        if let Some(found) = link_peek::cached(&p.url) {
            p.set(found);
            return;
        }
        p.found = None;
        let (url, target, dir) = (p.url.clone(), p.target.clone(), self.root.clone());
        self._peek_load = Some(cx.spawn(async move |this, cx| {
            let key = url.clone();
            let found = cx.background_spawn(async move { link_peek::load(&url, &target, &dir, web) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(p) = this.peek.as_mut().filter(|p| p.url == key) {
                    p.set(found);
                    cx.notify();
                }
            });
        }));
    }

    /// The card's Retry: ask again.
    fn retry_peek(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.peek {
            link_peek::forget(&p.url);
            self.show_peek(cx);
        }
    }

    /// The open link card, over the transcript beside its link.
    fn render_peek(&self, me: &WeakEntity<Self>, cx: &App) -> Option<AnyElement> {
        let p = self.peek.as_ref().filter(|p| p.shown)?;
        let mut scope = template::Scope::new("chat-peek").var("mono", crate::platform::terminal_font(cx).to_string());
        let web = |scope: template::Scope, w: Option<&link_peek::WebPreview>| {
            let host = p.url.split("://").nth(1).and_then(|r| r.split(['/', '?', ':']).next()).unwrap_or_default();
            let host = host.strip_prefix("www.").unwrap_or(host).to_owned();
            scope
                .var("site", w.and_then(|w| w.site_name.clone()).unwrap_or(host))
                .var("globe", p.icon.is_none())
                .var("title", w.and_then(|w| w.title.clone()).unwrap_or_default())
                .var("description", w.and_then(|w| w.description.clone()).unwrap_or_default())
        };
        scope = match (&p.target, &p.found) {
            (link_peek::Target::GitHub(link), found) if !matches!(found, Some(Some(link_peek::Found::Web(_)))) => {
                scope = scope
                    .var("github", true)
                    .var("site", format!("{}/{}", link.owner, link.repo))
                    .var("number", format!("#{}", link.number));
                match found {
                    Some(Some(link_peek::Found::GitHub(item))) => {
                        let mut foot: Vec<String> = item.author.iter().cloned().collect();
                        foot.extend(item.updated.as_deref().and_then(|u| link_peek::updated_label(u, std::time::SystemTime::now())));
                        if let Some(n) = item.comments {
                            foot.push(if n == 1 { "1 comment".to_owned() } else { format!("{n} comments") });
                        }
                        let counts = link.pr && (item.added > 0 || item.removed > 0);
                        if counts && !foot.is_empty() {
                            foot.push(String::new());
                        }
                        let checks = item.checks.filter(|_| matches!(item.state, link_peek::ItemState::Open | link_peek::ItemState::Draft));
                        let labels = item.labels.iter().map(|l| template::Scope::default().var("name", l.as_str())).collect();
                        let mut s = scope
                            .var("state", item.state.label())
                            .var(item.state.flag(), true)
                            .var("title", item.title.as_str())
                            .var("labels", !item.labels.is_empty())
                            .list("labels", labels)
                            .var("foot", foot.join(" \u{b7} "))
                            .var("adds", if counts && item.added > 0 { format!("+{}", item.added) } else { String::new() })
                            .var("dels", if counts && item.removed > 0 { format!("\u{2212}{}", item.removed) } else { String::new() });
                        if let Some((c, passed, total)) = checks {
                            s = s.var("checks", format!("{passed}/{total}")).var(c.flag(), true);
                        }
                        s
                    },
                    Some(_) => scope.var("unavailable", "Preview unavailable.").var("retry", true),
                    None => scope.var("loading", true),
                }
            },
            (_, Some(Some(link_peek::Found::Web(w)))) => {
                web(scope, Some(w)).var("has_image", p.image.is_some()).var("has_icon", p.icon.is_some())
            },
            (_, Some(_)) => web(scope, None).var("unavailable", "No preview for this page."),
            (_, None) => web(scope, None).var("loading", true),
        };
        if let Some(image) = &p.image {
            scope = scope.slot("image", img(ImageSource::Image(image.clone())).object_fit(ObjectFit::Cover).size_full());
        }
        if let Some(icon) = &p.icon {
            scope = scope.slot("icon", img(ImageSource::Image(icon.clone())).size(px(14.)).rounded_sm());
        }
        let url = p.url.clone();
        let me = me.clone();
        let card = template::render(
            "chat.peek",
            scope,
            &mut |name, _, f| match (name, f) {
                ("peek", Framed::Box(d)) => {
                    let url = url.clone();
                    d.id("chat-peek")
                        .occlude()
                        .cursor_pointer()
                        .on_hover(on_event(&me, |this: &mut Self, hovered: &bool, _, cx| {
                            this.peek_hovered = *hovered;
                            if !*hovered {
                                this.close_peek_soon(cx);
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, ev: &ClickEvent, window, cx| {
                            this.close_peek(cx);
                            crate::browser::open(&url, crate::browser::system_held(&ev.modifiers()), window, cx);
                        }))
                        .into_any_element()
                },
                ("peek_retry", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.retry_peek(cx);
                    }))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        );
        // Above the link, or below it when there is no room above (Orca's
        // side "top"): never over it. How tall it is, roughly: its image
        // and three lines, or two to five lines.
        let tall = px(if p.image.is_some() { 340. } else { 150. });
        let (y, anchor) = if p.at.top() - px(12.) >= tall {
            (p.at.top() - px(4.), Anchor::BottomLeft)
        } else {
            (p.at.bottom() + px(4.), Anchor::TopLeft)
        };
        let at = anchored().position(point(p.at.left(), y)).anchor(anchor).snap_to_window_with_margin(px(8.));
        Some(deferred(at.child(card)).with_priority(2).into_any_element())
    }

    /// Orca's "Opened tern#12 · title" line under a turn: one pull request,
    /// or "Opened N pull requests" opening into their list. A click opens
    /// one in the browser.
    fn render_prs(&self, body: usize, scope: template::Scope, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let prs = self.turn_prs(body);
        let one = prs.len() == 1;
        let open = self.open.contains(&Open::PullRequests(body));
        let items: Vec<template::Scope> = prs
            .iter()
            .map(|pr| {
                let look = self.prs.get(&pr.key());
                let info = look.and_then(|l| l.info.as_ref());
                let (icon, state) = crate::pr_card::icon(info);
                let name = if one { format!("Opened {}", pr.name()) } else { pr.name() };
                let (adds, dels) = info.map_or((0, 0), |i| (i.added, i.removed));
                template::Scope::default()
                    .var("icon", icon)
                    .var(state, true)
                    .var("name", name.as_str())
                    .var("title", info.map_or("", |i| i.title.as_str()))
                    .var("has_title", info.is_some())
                    .var("loading", info.is_none() && !look.is_some_and(|l| l.settled))
                    .var("adds", if adds > 0 { format!("+{adds}") } else { String::new() })
                    .var("dels", if dels > 0 { format!("−{dels}") } else { String::new() })
            })
            .collect();
        let heading = format!("Opened {} pull requests", prs.len());
        let scope =
            scope.var("one", one).var("open", open).var("many_open", !one && open).var("heading", heading.as_str()).list("prs", items);
        let urls: Vec<String> = prs.iter().map(|pr| pr.url.clone()).collect();
        let me = me.clone();
        template::render(
            "chat.prs",
            scope,
            &mut |name, item, f| match (name, f) {
                ("pr_open", Framed::Box(d)) => {
                    let Some(url) = item.and_then(|n| urls.get(n)).cloned() else { return d.into_any_element() };
                    d.id(SharedString::from(format!("chat-pr-{body}-{}", item.unwrap_or(0))))
                        .cursor_pointer()
                        .on_click(move |ev: &ClickEvent, window, cx| {
                            crate::browser::open(&url, crate::browser::system_held(&ev.modifiers()), window, cx)
                        })
                        .into_any_element()
                },
                ("prs_hide", Framed::Button(b)) => b
                    .on_click(|_: &ClickEvent, window, cx| {
                        crate::settings::set_value(&["agents", "show_opened_prs"], Some(false.into()), cx);
                        window.push_notification(
                            "Tern won't show opened pull requests anymore. Settings \u{25B8} Agents brings them back.",
                            cx,
                        );
                    })
                    .into_any_element(),
                ("prs_toggle", Framed::Box(d)) => d
                    .id(SharedString::from(format!("chat-prs-toggle-{body}")))
                    .cursor_pointer()
                    .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| this.toggle(Open::PullRequests(body), cx)))
                    .into_any_element(),
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }

    /// The files the turn at `body` changed, as a card: each file's name,
    /// folder and counts; opened, its edits' diffs.
    fn render_diff(&self, body: usize, vars: timeline::Vars, scope: template::Scope, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let files = self.turn_files(body);
        // Each file's icon, and the diffs of its edits once opened.
        let scope = scope.vars_each(vars, &mut |list, n, item| {
            let Some(f) = files.get(n).filter(|_| list == "files") else { return item };
            let patches = if self.open.contains(&Open::DiffFile(body, n)) {
                f.edits
                    .iter()
                    .copied()
                    .chain(f.patch.as_ref().map(|_| disk_key(body, n)))
                    .filter_map(|ix| {
                        let rem = chat_settings::scale(cx).text;
                        let (diff, height) = self.diff_view(ix, rem, cx)?;
                        let (_, more) = self.comment_annotations(ix, f32::from(rem));
                        Some((self.commentable(diff, ix, me), height + f64::from(more)))
                    })
                    .map(|(diff, height)| template::Scope::default().var("diff_height", height).slot("diff", diff))
                    .collect()
            } else {
                Vec::new()
            };
            let name = f.path.rsplit('/').next().unwrap_or(&f.path);
            let (icon, color) = crate::file_icons::file_icon(name, cx.theme());
            item.slot("icon", icon.small().text_color(color)).list("patches", patches)
        });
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
                        .on_click(on_event(&me, move |_: &mut Self, _: &ClickEvent, _, cx| cx.emit(ChatEvent::OpenChange(path.clone()))))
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
        // A diagram is drawn once the reply has its whole source.
        let streaming = matches!(self.t.entries.get(at), Some(Entry::Text { streaming: true, .. }));
        markdown_extras(view, cx)
            .code_block_body(move |block, window, cx| mermaid_body(block, !streaming, window, cx))
            .code_block_wrap(move |block, _| wrapped.contains(&block.span.map_or(0, |s| s.start)))
            .code_block_actions(move |block, _, cx| {
                let code = block.code();
                let start = block.span.map_or(0, |s| s.start);
                let lang = block.lang().unwrap_or_default();
                let sans = cx.theme().font_family.to_string();
                let scope = template::Scope::default()
                    .var("lang", lang.as_ref())
                    .var("sans", sans)
                    .var("wrapped", wraps.contains(&start))
                    // A diagram has no lines to wrap.
                    .var("can_wrap", !crate::mermaid::is_mermaid(&lang))
                    .var("runs", shell_lang(&lang))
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
                        ("run_code", Framed::Button(b)) => {
                            let code = code.clone();
                            b.on_click(move |_, window, cx| window.dispatch_action(Box::new(RunInTerminal(code.to_string().into())), cx))
                                .into_any_element()
                        },
                        (_, f) => f.into_any_element(),
                    },
                    cx,
                )
            })
    }

    /// The look of call `ix`'s result (`tern_chat::tool_view`), read once
    /// for what it is now and the theme's colors.
    fn result_view(&self, ix: usize, tool: &tern_chat::Tool, cx: &App) -> Option<Rc<ResultView>> {
        let theme = cx.theme().highlight_theme.clone();
        let mut h = DefaultHasher::new();
        (tool.result.as_ref().map(String::len), tool.error, Arc::as_ptr(&theme) as usize).hash(&mut h);
        let key = h.finish();
        if let Some((k, v)) = self.results.borrow().get(&ix)
            && *k == key
        {
            return Some(v.clone());
        }
        let view = tern_chat::tool_view::view(tool)?;
        let shown = Rc::new(ResultView::new(view, cx));
        self.results.borrow_mut().insert(ix, (key, shown.clone()));
        Some(shown)
    }

    /// The vars and slots of a call's result look; with none, says so.
    fn result_scope(&self, scope: template::Scope, ix: usize, result: Option<&ResultView>, cx: &App) -> template::Scope {
        use tern_chat::tool_view::ToolView;
        let scope = scope.var("read", false).var("search", false).var("web", false);
        let Some(r) = result else { return scope };
        let root = Rc::<[PathBuf]>::from([self.root.clone()]);
        let lines = |id: String, l: &Lines| -> AnyElement {
            let code = div()
                .whitespace_nowrap()
                .child(crate::link_text::link_text(id, l.text.clone(), root.clone()).with_highlights(l.marks.clone()));
            template::render_plain("chat.result.lines", template::Scope::default().var("numbers", l.numbers.clone()).slot("code", code), cx)
        };
        match &r.view {
            ToolView::Read(read) => scope
                .var("read", true)
                .var("read_path", self.shown_path(&read.path))
                .var("read_range", read.range_label().unwrap_or_default())
                .var("read_note", read.note.clone().unwrap_or_default())
                .slot("read_lines", lines(format!("chat-read-{ix}"), &r.lines[0])),
            ToolView::Search(search) => {
                let groups = search
                    .groups
                    .iter()
                    .zip(&r.lines)
                    .enumerate()
                    .map(|(g, (group, l))| {
                        let n = group.count.or_else(|| (group.lines.len() > 1).then_some(group.lines.len() as u32));
                        let count = n.map(|n| if n == 1 { "1 match".to_owned() } else { format!("{n} matches") }).unwrap_or_default();
                        let item = template::Scope::default().var("path", self.shown_path(&group.path)).var("count", count);
                        let item = item.var("has_lines", !group.lines.is_empty());
                        if group.lines.is_empty() { item } else { item.slot("hit_lines", lines(format!("chat-hits-{ix}-{g}"), l)) }
                    })
                    .collect();
                scope.var("search", true).list("search_groups", groups).var("search_note", search.note.clone().unwrap_or_default())
            },
            ToolView::Web(links) => {
                let items =
                    links.iter().map(|l| template::Scope::default().var("title", l.title.as_str()).var("url", l.url.as_str())).collect();
                scope.var("web", true).list("web_links", items)
            },
        }
    }

    /// What a result's file names and links do when clicked: open the file
    /// at its line, or the page.
    fn result_frame(
        name: &str,
        item: Option<usize>,
        d: Div,
        result: Option<Rc<ResultView>>,
        root: &std::path::Path,
        at: usize,
    ) -> AnyElement {
        use tern_chat::tool_view::ToolView;
        let Some(result) = result else { return d.into_any_element() };
        let open = |path: &str, line: Option<u32>| crate::link_text::OpenPath { path: root.join(path), line, col: None };
        let (id, target): (SharedString, Option<Result<crate::link_text::OpenPath, String>>) = match (&result.view, name, item) {
            (ToolView::Read(r), "open_read", _) => (format!("chat-read-file-{at}").into(), Some(Ok(open(&r.path, r.start)))),
            (ToolView::Search(s), "open_hit", Some(g)) => {
                let group = s.groups.get(g);
                (format!("chat-hit-file-{at}-{g}").into(), group.map(|g| Ok(open(&g.path, g.lines.first().and_then(|l| l.0)))))
            },
            (ToolView::Web(links), "web_link", Some(l)) => {
                (format!("chat-web-link-{at}-{l}").into(), links.get(l).map(|l| Err(l.url.clone())))
            },
            _ => return d.into_any_element(),
        };
        let Some(target) = target else { return d.into_any_element() };
        d.id(id)
            .cursor_pointer()
            .on_click(move |ev, window, cx| {
                cx.stop_propagation();
                match &target {
                    Ok(path) => window.dispatch_action(Box::new(path.clone()), cx),
                    Err(url) => crate::browser::open(url, crate::browser::system_held(&ev.modifiers()), window, cx),
                }
            })
            .into_any_element()
    }

    /// `path` as the chat shows it: from its folder when inside it.
    fn shown_path(&self, path: &str) -> String {
        std::path::Path::new(path).strip_prefix(&self.root).map_or_else(|_| path.to_owned(), |p| p.to_string_lossy().into_owned())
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
        let thumbs = (0..images.len()).map(|i| template::Scope::default().slot("thumb", thumb(&images, i, me, false))).collect();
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
        let row = self.render_row_inner(ix, me, cx);
        if self.new_row != Some(ix) {
            return row;
        }
        // Orca's "New" line, over the first row that came while away.
        div().flex().flex_col().child(template::render_plain("chat.new", template::Scope::default(), cx)).child(row).into_any_element()
    }

    fn render_row_inner(&self, ix: usize, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let Some(row) = self.rows.get(ix) else { return div().into_any_element() };
        let gap = self.gaps.get(ix).copied().unwrap_or(16.);
        // The first row keeps clear of the top, as the timeline starts.
        let top: f32 = if ix == 0 { 28. } else { 0. };
        let id = me.entity_id();
        let mono = crate::platform::terminal_font(cx);
        let entry = |i: usize| self.shown().entries.get(i);
        let link_root = self.root.to_string_lossy().into_owned();
        // A row new to the chat rises in: its own scope, so it does once.
        let fresh = self.viewing.is_none().then(|| row_entry(row)).flatten().filter(|e| *e >= self.live_from);
        let scope = |name: &str| {
            let key = fresh.map_or_else(|| name.to_owned(), |e| format!("{name}#{id}-{e}"));
            template::Scope::new(key)
                .var("fresh", fresh.is_some())
                .var("gap", f64::from(gap))
                .var("top", f64::from(top))
                .var("link_root", link_root.as_str())
        };
        // The row's template and the values the transcript gives it.
        let look = timeline::Look { t: self.shown(), open: &self.open, root: &self.root, working_ms: self.working_ms() };
        let Some((name, vars)) = look.row(row) else {
            return match row {
                Row::Queued(at) => self.render_queued(*at, scope("chat.queued"), me, cx),
                Row::QueueMore => self.render_queue_more(scope("chat.queue_more"), me, cx),
                Row::PullRequests(body) => self.render_prs(*body, scope("chat.prs"), me, cx),
                Row::Elicit(i) => match entry(*i) {
                    Some(Entry::Elicit(e)) => self.render_elicit(*i, e, me, mono, cx),
                    _ => div().into_any_element(),
                },
                _ => div().into_any_element(),
            };
        };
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
        if let Row::Diff(body) = row {
            return self.render_diff(*body, vars, scope(name), me, cx);
        }
        let scope = scope(name).vars(vars);
        match row {
            Row::User(i) => {
                let Some(Entry::User { text, images, at, .. }) = entry(*i) else { return div().into_any_element() };
                // The chats it attached show as their titles beside it.
                let (words, chats, citations) = tern_chat::attached::shown(text);
                let text = &words;
                let thumbs = self.thumbs_of(images, "Image", me);
                let (_, full) = timeline::message_time(*at);
                let shown = match timeline::folded(text) {
                    Some(head) if !self.open.contains(&Open::Message(*i)) => head,
                    _ => text.clone(),
                };
                let md = markdown_selected(
                    SharedString::from(format!("chat-user-{id}-{i}")),
                    timeline::user_markdown(&shown),
                    Some(crate::style::el("chat.user", cx).color("selection")),
                    cx,
                )
                .selectable(true);
                let scope = scope
                    .slot("markdown", md)
                    .var("rewind", self.rewindable(*i))
                    .var("copied", self.copied == Some(copy_key(text)))
                    .var("found", self.found_message(*i))
                    .var("has_chats", !chats.is_empty())
                    .list("chats", chats.iter().map(|t| template::Scope::default().var("title", t.as_str())).collect())
                    .list("images", thumbs);
                let mut base = frames(None, Some(text.clone()));
                template::render(
                    name,
                    scope,
                    &mut |name, s, f| match (name, f) {
                        ("time", Framed::Box(d)) => time_tip(d, ix, &full),
                        ("rewind", Framed::Button(b)) => {
                            let i = *i;
                            b.on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, window, cx| this.ask_rewind(i, window, cx)))
                                .into_any_element()
                        },
                        ("fold", Framed::Button(b)) => {
                            let i = *i;
                            b.on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, _, cx| this.toggle(Open::Message(i), cx)))
                                .into_any_element()
                        },
                        // A cited passage: to the reply it is from (T3 Code's
                        // "Go to quoted response").
                        ("cite_card", Framed::Box(d)) => {
                            let (i, k) = (*i, s.unwrap_or(0));
                            let quote = citations.get(k).map(|c| c.text.clone()).unwrap_or_default();
                            d.id(SharedString::from(format!("chat-cite-{i}-{k}")))
                                .cursor_pointer()
                                .on_click(on_event(me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                                    if let Some(row) = this.cited_row(i, &quote) {
                                        this.scroller.update(cx, |s, cx| s.scroll_to_item(row, cx));
                                    }
                                }))
                                .into_any_element()
                        },
                        (_, f) => base(name, s, f),
                    },
                    cx,
                )
            },
            Row::Bar { .. } => template::render(name, scope, &mut *frames(look.toggle(row), None), cx),
            Row::Text { ix: i, .. } => {
                let Some(Entry::Text { text, streaming, at }) = entry(*i) else { return div().into_any_element() };
                let (_, full) = timeline::message_time(*at);
                let md = match self.texts.get(i) {
                    Some((state, ..)) => self.code_blocks(TextView::new(state), *i, me, cx),
                    None => markdown(SharedString::from(format!("chat-{id}-{i}")), text.clone(), cx),
                }
                .selectable(true)
                .stream_fade(*streaming);
                let can_fork = self.driver.caps().rewind && self.viewing.is_none() && !*streaming;
                let speaking = self.speaking.as_ref().is_some_and(|(at, _)| at == i);
                let scope = scope
                    .var("copied", self.copied == Some(copy_key(text)))
                    .var("can_fork", can_fork)
                    .var("can_speak", SPEAKS && !*streaming)
                    .var("speaking", speaking)
                    .slot("markdown", md);
                let mut base = frames(None, Some(text.clone()));
                let said = text.clone();
                let me = me.clone();
                template::render(
                    name,
                    scope,
                    &mut |name, s, f| match (name, f) {
                        ("time", Framed::Box(d)) => time_tip(d, ix, &full),
                        ("speak", Framed::Button(b)) => {
                            let (at, said) = (*i, said.clone());
                            b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                                this.read_aloud(at, &said, window, cx)
                            }))
                            .into_any_element()
                        },
                        ("fork", Framed::Button(b)) => {
                            let at = *i;
                            b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.fork_from(at, window, cx)))
                                .into_any_element()
                        },
                        // Orca's Reply: the response, quoted in the message box.
                        ("reply", Framed::Button(b)) => {
                            let said = said.clone();
                            b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.quote(&said, window, cx)))
                                .into_any_element()
                        },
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
            Row::Reasoning { .. } | Row::Run(_) | Row::Tasks(_) | Row::Activity => {
                template::render(name, scope, &mut *frames(look.toggle(row), None), cx)
            },
            Row::Line(i) => {
                let Some(Entry::Tool(t)) = entry(*i) else { return div().into_any_element() };
                let open = self.open.contains(&Open::Tool(*i));
                let diff = if open { self.diff_view(*i, chat_settings::scale(cx).text, cx) } else { None };
                // A result with a look of its own shows so, not as text (T3 Code's inspector).
                let result = if open && diff.is_none() { self.result_view(*i, t, cx) } else { None };
                let output = self.outputs.get(i).filter(|_| open && (diff.is_none() || t.error) && result.is_none());
                let file = t.input.get("file_path").and_then(Value::as_str).and_then(|p| p.rsplit('/').next()).unwrap_or("Image");
                let thumbs = if open { self.thumbs_of(&t.images, file, me) } else { Vec::new() };
                // The images drawn stand for their "[image]" lines.
                let output = output.filter(|o| {
                    !o.text.trim().is_empty()
                        && !(!thumbs.is_empty() && o.text.lines().all(|l| l.trim().is_empty() || l.trim() == "[image]"))
                });
                // A command and its output look as in a terminal tab.
                let term = chat_output::colors(cx);
                let scope = scope
                    .var("mono", mono)
                    .var("term_bg", term.0)
                    .var("term_fg", term.1)
                    .var("term_prompt", term.2)
                    .var("output", output.is_some())
                    .var("truncated", output.is_some_and(|o| o.truncated))
                    .var("has_images", !thumbs.is_empty())
                    .list("images", thumbs)
                    .var("has_diff", diff.is_some())
                    .var("exit", tern_chat::tool_view::exit_code(t).map(|(code, _)| format!("exit {code}")).unwrap_or_default());
                let scope = self.result_scope(scope, *i, result.as_deref(), cx);
                // An edit is a card: its file opens from its name, its diff
                // copies from the right.
                let edit = summary::category(&t.name) == summary::Category::Edit;
                let patch = if edit { summary::patch(t) } else { None };
                let mut scope = scope.var("copied", patch.as_deref().is_some_and(|p| self.copied == Some(copy_key(p))));
                if let Some((diff, height)) = diff {
                    scope = scope.var("diff_height", height).slot("diff", diff);
                }
                // A running command's output follows its end, unless scrolled up.
                let follow = output.is_some_and(|o| o.live());
                if let Some(o) = output {
                    let id = SharedString::from(format!("chat-output-{id}-{i}"));
                    scope = scope.slot("output", chat_output::element(o, id, Rc::from([self.root.clone()]), cx).into_any_element());
                }
                let path = t.input.get("file_path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(|p| self.root.join(p));
                let mut inner = frames(look.toggle(row), patch);
                let scrolls = self.scrolls.clone();
                let me = me.clone();
                let at = *i;
                template::render(
                    name,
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
                        ("open_read" | "open_hit" | "web_link", Framed::Box(d)) => {
                            Self::result_frame(name, item, d, result.clone(), &self.root, at)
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
            // "Forked from the conversation above": a click opens that conversation.
            Row::Notice(i) => {
                let from = match (entry(*i), &self.fork) {
                    (Some(Entry::Notice { text, .. }), Some(fork)) if text.starts_with("Forked from") => Some(fork.from.clone()),
                    _ => None,
                };
                let Some(from) = from else { return template::render_plain(name, scope, cx) };
                let agent = self.driver.agent().to_owned();
                template::render(
                    name,
                    scope.var("source", true),
                    &mut |frame, _, f| match (frame, f) {
                        ("notice_open", Framed::Box(d)) => {
                            let (from, agent) = (from.clone(), agent.clone());
                            d.id("chat-fork-source")
                                .cursor_pointer()
                                .on_click(on_event(me, move |_: &mut Self, _: &ClickEvent, _, cx| {
                                    cx.emit(ChatEvent::OpenSession { agent: agent.clone(), id: from.clone() })
                                }))
                                .into_any_element()
                        },
                        (_, f) => f.into_any_element(),
                    },
                    cx,
                )
            },
            // The last turn failed: Retry sends its message again (T3 Code's).
            Row::Ended(i) => {
                let last = !self.t.busy
                    && self.viewing.is_none()
                    && self.rows.iter().skip(ix + 1).all(|r| !matches!(r, Row::User(_) | Row::Text { .. }));
                let asked = self.shown().entries[..*i].iter().rev().find_map(|e| match e {
                    Entry::User { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                    _ => None,
                });
                let retry = asked.filter(|_| last && matches!(entry(*i), Some(Entry::TurnEnd(tern_chat::TurnEnd { error: Some(_), .. }))));
                let me = me.clone();
                template::render(
                    name,
                    scope.var("retry", retry.is_some()),
                    &mut |name, _, f| match (name, f, retry.clone()) {
                        ("retry", Framed::Button(b), Some(text)) => b
                            .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.send_message(text.clone(), vec![], true, cx)
                            }))
                            .into_any_element(),
                        (_, f, _) => f.into_any_element(),
                    },
                    cx,
                )
            },
            Row::Raw(_) => template::render(name, scope.var("mono", mono), &mut *frames(look.toggle(row), None), cx),
            Row::Receipt(i) => {
                let Some(Entry::Ask(ask)) = entry(*i) else { return div().into_any_element() };
                let mut scope = scope.var("mono", mono);
                if self.open.contains(&Open::Receipt(*i)) && ask.tool_name == "ExitPlanMode" {
                    let plan = ask.input.get("plan").and_then(Value::as_str).unwrap_or_default().to_owned();
                    scope = scope
                        .slot("markdown", markdown(SharedString::from(format!("chat-receipt-plan-{id}-{i}")), plan, cx).selectable(true));
                }
                template::render(name, scope, &mut *frames(look.toggle(row), None), cx)
            },
            Row::Agent { ix: i, .. } => {
                let tool_id = match entry(*i) {
                    Some(Entry::Tool(c)) => c.id.clone(),
                    Some(Entry::AgentNews { tool_id, .. }) => tool_id.clone(),
                    _ => return div().into_any_element(),
                };
                let opens = self.shown().agent(&tool_id).is_some();
                let mut base = frames(None, None);
                let me = me.clone();
                template::render(
                    name,
                    scope,
                    &mut |name, item, f| match (name, f) {
                        ("open_agent", Framed::Box(d)) if opens => {
                            let tool_id = tool_id.clone();
                            d.id(SharedString::from(format!("chat-agent-{ix}")))
                                .cursor_pointer()
                                .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                                    this.view_agent(Some(tool_id.clone()), cx)
                                }))
                                .into_any_element()
                        },
                        (name, f) => base(name, item, f),
                    },
                    cx,
                )
            },
            Row::Agents(_) => template::render(name, scope, &mut *frames(look.toggle(row), None), cx),
            Row::Elicit(_) | Row::Diff(_) | Row::Queued(_) | Row::QueueMore | Row::PullRequests(_) => div().into_any_element(),
        }
    }

    /// The conversation drawn: the chat's own, or the subagent's it shows.
    fn shown(&self) -> &Transcript {
        shown_of(&self.t, self.viewing.as_deref())
    }

    /// The subagent shown, if one is.
    fn viewed(&self) -> Option<&tern_chat::Subagent> {
        self.t.agent(self.viewing.as_deref()?)
    }

    /// How long the running turn of the conversation drawn has worked.
    fn working_ms(&self) -> u64 {
        match self.viewed() {
            Some(a) => a.elapsed(tern_chat::now_ms()).unwrap_or(0),
            None => self.started.map_or(0, |s| s.elapsed().as_millis() as u64),
        }
    }

    /// Show subagent `tool_id`'s conversation in the conversation's place,
    /// or (`None`) the conversation again.
    fn view_agent(&mut self, tool_id: Option<String>, cx: &mut Context<Self>) {
        let tool_id = tool_id.filter(|id| self.t.agent(id).is_some());
        if tool_id == self.viewing {
            return;
        }
        match (&self.viewing, &tool_id) {
            (None, Some(_)) => self.main_open = std::mem::take(&mut self.open),
            (Some(_), None) => self.open = std::mem::take(&mut self.main_open),
            _ => self.open.clear(),
        }
        self.viewing = tool_id;
        self.rail_went = None;
        self.forget_drawn();
        self.refresh(cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
    }

    /// Forget what was drawn of the rows, by entry: another conversation shows.
    fn forget_drawn(&mut self) {
        self.texts.clear();
        self.outputs.clear();
        self.diffs.clear();
        self.wraps.clear();
        self.find = None;
    }

    /// The conversation a subagent's view goes back to: the subagent that
    /// started it, or the chat's own.
    fn view_parent(&self) -> Option<String> {
        Some(self.t.agent_parent(self.viewing.as_deref()?)?.tool_id.clone())
    }

    /// Keep up with the subagents and background work: their times tick
    /// while they run, a stop is over once its task is gone, a subagent's
    /// view closes once it is gone.
    fn follow_background(&mut self, cx: &mut Context<Self>) {
        if self.viewing.as_deref().is_some_and(|id| self.t.agent(id).is_none()) {
            self.view_agent(None, cx);
        }
        let t = &self.t;
        self.stopping.retain(|id| t.background.iter().any(|b| b.task_id == *id) || t.agent_by_task(id).is_some_and(|a| a.state.live()));
        let running = !self.t.background.is_empty() || self.t.running_agents() > 0;
        if running && !self.t.busy {
            if self._bg_ticker.is_none() {
                self._bg_ticker = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }));
            }
        } else {
            self._bg_ticker = None;
        }
        if self.background_open && self.t.background.is_empty() {
            self.background_open = false;
        }
        let now = (self.running_subagents(), self.background_commands());
        if now != self.told_background {
            self.told_background = now;
            cx.emit(ChatEvent::Background);
        }
    }

    /// Tell the agent to stop the work running as these tasks.
    fn stop_tasks(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        if !self.live {
            return;
        }
        for task_id in ids {
            if self.stopping.contains(&task_id) {
                continue;
            }
            if let Some(line) = self.driver.control_line(&tern_chat::Control::StopTask { task_id: task_id.clone() }) {
                self.write(line);
                self.stopping.insert(task_id);
            }
        }
        cx.notify();
    }

    /// The values of the subagent shown (its header, the note in the
    /// message box's place) and of the work running in the background.
    fn agent_scope(&self, scope: template::Scope) -> template::Scope {
        let mut scope = scope.var("viewing", false);
        if let Some(id) = self.viewing.as_deref()
            && let Some(vars) = timeline::agent_view_vars(&self.t, id, self.live)
        {
            let stopping = self.viewed().and_then(|a| a.task_id.as_ref()).is_some_and(|id| self.stopping.contains(id));
            scope = scope.vars(vars).var("agent_stopping", stopping);
        }
        let shown = !self.t.background.is_empty() && self.viewing.is_none();
        let scope = scope.var("background", shown);
        if !shown {
            return scope;
        }
        scope.vars(timeline::background_vars(&self.t, &|id| self.stopping.contains(id))).var("background_open", self.background_open)
    }

    /// The line under the waiting messages, when some are left out: Show all.
    fn render_queue_more(&self, scope: template::Scope, me: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let more = self.queue.len().saturating_sub(QUEUE_SHOWN - 1);
        let scope = scope
            .var("more_label", if self.queue_all { "Show fewer".to_owned() } else { format!("Show all {} queued", self.queue.len()) })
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
        let picks = self.form_picks.get(&ix).cloned().unwrap_or_default();
        prompt::form_content(e, &picks, &|fi| self.form_inputs.get(&(ix, fi)).map(|i| i.read(cx).value().to_string()).unwrap_or_default())
    }

    /// Pick `value` for field `fi` of form `ix`.
    fn form_pick(&mut self, ix: usize, fi: usize, value: Value, cx: &mut Context<Self>) {
        let Some(Entry::Elicit(e)) = self.t.entries.get(ix) else { return };
        prompt::form_pick(e, self.form_picks.entry(ix).or_default(), fi, value);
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
        self.form_picks.remove(&ix);
        self.refresh(cx);
    }

    fn render_elicit(&self, ix: usize, e: &Elicit, me: &WeakEntity<Self>, mono: SharedString, cx: &App) -> AnyElement {
        let picks = self.form_picks.get(&ix).cloned().unwrap_or_default();
        let text = |fi: usize| self.form_inputs.get(&(ix, fi)).map(|i| i.read(cx).value().to_string()).unwrap_or_default();
        let (name, vars, items) = prompt::elicit_vars(e, &picks, &text);
        let scope = template::Scope::new(format!("chat-elicit-{ix}")).var("mono", mono);
        if name == "chat.receipt" {
            return template::render_plain(name, scope.vars(vars), cx);
        }
        // A field's box is the code's; an option picks its value.
        let scope = scope.vars_each(vars, &mut |list, n, item| match items.get(n).filter(|_| list == "fields") {
            Some(prompt::FormItem::Input(fi)) => {
                let input = self.form_inputs.get(&(ix, *fi)).map(|i| Input::new(i).small().into_any_element());
                item.var("input", input.is_some()).slot_opt("input", input)
            },
            _ => item,
        });
        let options: Vec<Option<(usize, Value)>> = items
            .iter()
            .map(|i| match i {
                prompt::FormItem::Option(fi, v) => Some((*fi, v.clone())),
                prompt::FormItem::Input(_) => None,
            })
            .collect();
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

    /// The open request's card, in the message box's place: the approval
    /// card's or the question card's variables and slots in `scope`.
    fn prompt_scope(&self, scope: template::Scope, cx: &App) -> template::Scope {
        let Some(ix) = self.prompt() else { return scope.var("asking", false).var("questioning", false) };
        let Some(Entry::Ask(ask)) = self.t.entries.get(ix) else { return scope.var("asking", false).var("questioning", false) };
        let look = timeline::ask_look(ask, &self.root);
        if ask.tool_name == "AskUserQuestion" {
            return scope.vars(self.q.vars(ask)).slot("answer", Textarea::new(&self.answer_box).appearance(false).w_full());
        }
        let open = self.open.contains(&Open::Prompt(ix));
        let diff = self.diff_view(ix, chat_settings::scale(cx).ui, cx);
        let words = !self.reply.read(cx).value().trim().is_empty();
        // A subagent's request says whose it is, as Orca's does.
        let from =
            ask.agent.as_deref().and_then(|id| self.t.agent_by_task(id)).map(|a| format!("{} asks", timeline::display_title(&a.title)));
        let mut scope = scope
            .vars(prompt::approval_vars(ask, &self.root, open, words, diff.is_some()))
            .var("ask_folded", self.ask_folded)
            .var("ask_from", from.unwrap_or_default())
            .slot("reply", Textarea::new(&self.reply).appearance(false).w_full());
        if let Some((diff, height)) = diff {
            scope = scope.var("diff_height", height).slot("diff", diff);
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
    /// Show the conversation of the subagent at place `n` (0 the first,
    /// at any depth), or `back` to the one it came from.
    pub fn debug_agent(&mut self, n: &str, cx: &mut Context<Self>) -> String {
        if n.trim() == "back" {
            let parent = self.view_parent();
            self.view_agent(parent, cx);
            return "ok".into();
        }
        fn all(t: &Transcript, out: &mut Vec<String>) {
            for a in &t.agents {
                out.push(a.tool_id.clone());
                all(&a.transcript, out);
            }
        }
        let mut ids = Vec::new();
        all(&self.t, &mut ids);
        let Some(id) = n.trim().parse::<usize>().ok().and_then(|n| ids.get(n).cloned()) else {
            return format!("error: {} subagents", ids.len());
        };
        self.view_agent(Some(id), cx);
        "ok".into()
    }

    /// Send `text` from the message box: Enter, or ⌘Enter (`now`: into the
    /// running turn).
    pub fn debug_send(&mut self, text: &str, now: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
        self.send(now, window, cx);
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
    /// Pick agent `agent` for the next message, as the model menu does.
    pub fn debug_switch(&mut self, agent: &str, window: &mut Window, cx: &mut Context<Self>) -> String {
        let agent = AgentId::new(agent.trim());
        if !model_picker::chat_agents().contains(&agent) {
            return format!("error: no chat agent {:?}", agent.as_str());
        }
        self.on_picker(&PickerEvent::Model { agent: Some(agent), model: None }, window, cx);
        match &self.switch_to {
            Some((a, _)) => format!("ok: switches to {}", a.as_str()),
            None => "ok: no switch".into(),
        }
    }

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

    /// Show the usage-limit card as a limit hit `minutes` from its reset does.
    pub fn debug_limit(&mut self, minutes: &str, cx: &mut Context<Self>) -> String {
        let Ok(m) = minutes.trim().parse::<u64>() else { return "error: chat-limit MINUTES".into() };
        let resets_at = Some(tern_chat::now_ms() + m * 60_000);
        self.t.limit = Some(tern_chat::LimitHit { resets_at, text: "You've hit your session limit".into() });
        self.sync_limit(cx);
        self.refresh(cx);
        "ok".into()
    }

    /// Go on as account `id`, as the limit card's account menu does.
    pub fn debug_account(&mut self, id: &str, cx: &mut Context<Self>) -> String {
        self.switch_account(id.trim().to_owned(), cx);
        format!("account {}", self.account)
    }

    pub fn debug_trust(&mut self, cx: &mut Context<Self>) {
        self.trust_folder(cx);
    }

    pub fn debug_state(&self, cx: &App) -> String {
        let rows: Vec<String> = self.rows.iter().map(|r| format!("{r:?}")).collect();
        let slash = self.slash_matches(cx).map(|m| m.iter().take(SLASH_ROWS).map(|c| c.0.clone()).collect::<Vec<_>>());
        format!(
            "agent={} prior={} switch={:?} fork={:?} queue={:?} trusted={} busy={} live={} chat={:?} mode={} model={:?} picked={:?} effort={:?} commands={} models={} slash={:?}@{} session={} entries={} open={:?} scrolls={:?} rows=[{}]",
            self.driver.agent(),
            self.prior,
            self.switch_to.as_ref().map(|(a, _)| a.as_str()),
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

/// Image `at` of `images` filling its box: a click shows it large (see
/// [`crate::image_viewer`]), from where chat `me` opens it in a tab.
/// An image's thumbnail, which shows it large; `drawable` (one going with
/// the next message) can be drawn on there, the drawing taking its place.
fn thumb(images: &Rc<Vec<Shown>>, at: usize, me: &WeakEntity<ChatView>, drawable: bool) -> AnyElement {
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
            let opener = me.clone();
            let open = Rc::new(move |path: PathBuf, _: &mut Window, cx: &mut App| {
                let _ = opener.update(cx, |_, cx| cx.emit(ChatEvent::OpenFile(path)));
            });
            let me = me.clone();
            let offer = if drawable {
                crate::image_viewer::Offer::Draw(Rc::new(move |at: usize, drawn: Shown, _: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |this, cx| {
                        if let Some(a) = this.attachments.get_mut(at) {
                            a.name = drawn.name.to_string();
                            a.image = drawn.image;
                        }
                        cx.notify();
                    });
                }))
            } else {
                // A sent image goes with the next message; the viewer stays
                // open (T3 Code's "Add to chat").
                crate::image_viewer::Offer::Attach(Rc::new(move |shown: Shown, window: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |this, cx| this.attach_image(shown, window, cx));
                }))
            };
            crate::image_viewer::show(images.clone(), at, open, Some(offer), window, cx);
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

/// A diff comment's lines as its message names them (T3 Code's range
/// labels): `L3`, `L3 to L5`; a removed line's (the old side) with `-`.
fn range_label(r: &DiffLineRange) -> String {
    let mark = |s: DiffSide| if s == DiffSide::Original { "-L" } else { "L" };
    let (a, b) = if r.side() == r.end_side() { (r.start().min(r.end()), r.start().max(r.end())) } else { (r.start(), r.end()) };
    if a == b && r.side() == r.end_side() {
        format!("{}{a}", mark(r.side()))
    } else {
        format!("{}{a} to {}{b}", mark(r.side()), mark(r.end_side()))
    }
}

/// A diff comment as the message carries it (T3 Code's `review_comment`
/// block): the file, the lines, the words, and the lines quoted.
/// The most a message may hold, in UTF-16 units as T3 Code counts
/// (`PROVIDER_SEND_TURN_MAX_INPUT_CHARS`).
const MAX_MESSAGE_CHARS: usize = 120_000;

/// What to say of a message over [`MAX_MESSAGE_CHARS`], T3 Code's words.
fn too_long(text: &str) -> Option<String> {
    let over = text.trim().encode_utf16().count().checked_sub(MAX_MESSAGE_CHARS).filter(|&n| n > 0)?;
    let unit = if over == 1 { "character" } else { "characters" };
    Some(format!(
        "Prompt is {} {unit} over the {}-character limit. Shorten or split it before sending.",
        thousands(over),
        thousands(MAX_MESSAGE_CHARS)
    ))
}

/// `n` with a comma between thousands, as `toLocaleString` writes it in English.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn review_comment(path: &str, c: &DiffComment) -> String {
    let attr = |v: &str| v.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;");
    let fence = if c.excerpt.contains("```") { "````" } else { "```" };
    format!(
        "<review_comment filePath=\"{}\" rangeLabel=\"{}\">\n{}\n\n{fence}\n{}\n{fence}\n</review_comment>",
        attr(path),
        attr(&c.label),
        c.text,
        c.excerpt.trim_end_matches('\n')
    )
}

/// What a turn changed on disk, as the transcript keeps it.
fn disk_files(changes: Vec<tern_fs::checkpoint::FileChange>) -> Vec<tern_chat::DiskFile> {
    changes
        .into_iter()
        .map(|c| tern_chat::DiskFile { path: c.path.to_string_lossy().into_owned(), added: c.added, removed: c.removed, patch: c.patch })
        .collect()
}

/// The `@word` that ends at byte `cursor` of `text`: what follows its `@`,
/// and its byte range from the `@`.
fn mention_at(text: &str, cursor: usize) -> Option<(String, std::ops::Range<usize>)> {
    word_at(text, cursor, '@')
}

/// The word that `sigil` starts and byte `cursor` of `text` ends: what
/// follows the sigil, and its byte range from it.
fn word_at(text: &str, cursor: usize, sigil: char) -> Option<(String, std::ops::Range<usize>)> {
    let before = text.get(..cursor)?;
    let start = before.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
    let query = before[start..].strip_prefix(sigil)?;
    (!query.starts_with('"')).then(|| (query.to_owned(), start..cursor))
}

/// The paths of `files` (shortest first) that `query` fuzzy matches, best
/// first, at most [`MENTION_HITS`].
/// How many characters of a message the rail filters and shows (Orca's
/// outline preview).
const RAIL_CHARS: usize = 200;

/// A message of the rail the user went to: its row, and the transcript's top
/// once it came to rest there (None: it is still on its way).
struct RailWent {
    row: usize,
    top: Option<gpui_kit::ListOffset>,
}

impl RailWent {
    /// The transcript, its top at `top`, is still where going there took it.
    fn rests(&self, top: gpui_kit::ListOffset) -> bool {
        self.top.is_none_or(|t| t.item_ix == top.item_ix && (t.offset_in_item - top.offset_in_item).abs() <= px(1.))
    }
}

/// The message, of those at `rows`, whose turn is being read with row `top`
/// at the top: at the end the last one, which may never get up there (as Orca).
fn rail_at(rows: &[usize], top: usize, at_end: bool) -> Option<usize> {
    let last = rows.len().checked_sub(1)?;
    Some(if at_end { last } else { rows.iter().rposition(|r| *r <= top).unwrap_or(0) })
}

/// What the rail calls message `text` with `images` pictures: its words on
/// one line, else what it holds instead of any.
fn rail_label(text: &str, images: usize) -> String {
    let (words, chats, citations) = tern_chat::attached::shown(text);
    let line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(RAIL_CHARS).collect::<String>();
    let words = line(&words);
    if !words.is_empty() {
        return words;
    }
    match (images, citations.first(), chats.first()) {
        (0, Some(c), _) => line(&c.text),
        (0, None, Some(title)) => line(title),
        (0, None, None) => "Empty message".to_owned(),
        (1, ..) => "Image".to_owned(),
        (n, ..) => format!("{n} images"),
    }
}

/// The rail's messages matching `query` (case aside), with where the match
/// starts, in chars; all of them when it is empty.
fn rail_filter(items: &[(usize, String, String)], query: &str) -> Vec<(usize, Option<usize>)> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let needle: Vec<char> = query.trim().chars().map(fold).collect();
    if needle.is_empty() {
        return (0..items.len()).map(|k| (k, None)).collect();
    }
    items
        .iter()
        .enumerate()
        .filter_map(|(k, (_, words, _))| {
            let hay: Vec<char> = words.chars().map(fold).collect();
            let at = hay.windows(needle.len()).position(|w| w == needle.as_slice())?;
            Some((k, Some(at)))
        })
        .collect()
}

/// How much there is of an entry, to tell one still growing.
fn entry_size(e: &Entry) -> usize {
    match e {
        Entry::Text { text, .. } | Entry::Thinking { text, .. } => text.len(),
        Entry::Tool(t) => t.result.as_ref().map_or(0, String::len) + t.streamed as usize,
        _ => 0,
    }
}

/// What an `@` mention names: a file of the folder, or a chat saved in it.
#[derive(Clone, Debug, PartialEq)]
enum Mention {
    File(String),
    Chat(String, String),
}

/// The chats an `@` mention could name: their titles matching `query`,
/// latest first, this chat itself left out.
fn chat_hits(query: &str, chats: &[(String, String)], own: &str) -> Vec<(String, String)> {
    const CHAT_HITS: usize = 5;
    let others = chats.iter().filter(|(id, title)| id != own && !title.trim().is_empty());
    if query.is_empty() {
        return others.take(CHAT_HITS).cloned().collect();
    }
    let mut found: Vec<(i32, usize, &(String, String))> =
        others.enumerate().filter_map(|(i, c)| tern_fs::fuzzy::score(query, &c.1).map(|(s, _)| (s, i, c))).collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found.into_iter().take(CHAT_HITS).map(|(_, _, c)| c.clone()).collect()
}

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
    markdown_selected(id, text, None, cx)
}

/// [`markdown`] with its own selection wash, for text on a filled surface
/// where the theme's selection doesn't show.
fn markdown_selected(id: SharedString, text: impl Into<SharedString>, selection: Option<Hsla>, cx: &App) -> TextView {
    markdown_extras_selected(TextView::markdown(id, text.into()), selection, cx)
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

/// Run this command in a new terminal tab (a code block's "Run in terminal",
/// T3 Code's).
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct RunInTerminal(pub SharedString);

/// Quote this text in a chat's message box (a terminal's "Add to chat"):
/// the shown chat, else the last chat tab.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct QuoteInChat(pub SharedString);

/// A code block in `lang` is a shell's: it runs in a terminal (T3 Code's
/// "Run in terminal").
fn shell_lang(lang: &str) -> bool {
    matches!(lang.to_ascii_lowercase().as_str(), "sh" | "bash" | "zsh" | "shell" | "console" | "fish" | "powershell" | "ps1" | "pwsh")
}

/// The message rail shows from this many messages the user sent.
const RAIL_FROM: usize = 3;
/// How far the rail sits from the transcript's right edge: past its
/// scrollbar (16 wide), with a little air.
const RAIL_RIGHT: Pixels = px(20.);
/// The rail's ticks (`xsmall` icon buttons).
const RAIL_WIDTH: Pixels = px(20.);
/// The least space between the rail and the rows' text.
const RAIL_GAP: Pixels = px(12.);

/// The right padding of rows in a chat `width` wide, whose lane is at most
/// `lane` wide with `pad` inside it on each side and centered in what the
/// padding leaves, so their text keeps `need` clear on the right: `inset`
/// when it does already, else as little more as does it.
fn rail_row_pad(width: Pixels, lane: Pixels, pad: Pixels, inset: Pixels, need: Pixels) -> Pixels {
    let margin = |p: Pixels| ((width - p - lane) / 2.).max(Pixels::ZERO);
    let short = need - (inset + margin(inset) + pad);
    if short <= Pixels::ZERO {
        inset
    } else if margin(inset) >= short {
        // Still centered: each pixel of padding moves the text half as far.
        inset + short * 2.
    } else {
        need - pad
    }
}

/// `text` without the characters that hide words from a reader (Orca's
/// `stripHiddenPromptCharacters`, its plain cases): Unicode tags (but an
/// emoji flag's), bidi overrides and isolates, zero-width spaces and the
/// like, control characters but tab and newlines. How many went.
fn strip_hidden(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut gone = 0;
    let mut flag = false;
    for c in text.chars() {
        let u = c as u32;
        let tag = (0xE0000..=0xE007F).contains(&u);
        flag = c == '\u{1F3F4}' || (flag && tag && u != 0xE007F);
        let hides = (tag && !(flag || (u == 0xE007F && out.ends_with(|p: char| (0xE0020..=0xE007E).contains(&(p as u32))))))
            || matches!(u, 0x202A..=0x202E | 0x2066..=0x2069 | 0x200B | 0x2060..=0x2064 | 0xFEFF | 0x00AD | 0x034F | 0x180E)
            || (c.is_control() && !matches!(c, '\t' | '\n' | '\r'));
        if hides {
            gone += 1;
        } else {
            out.push(c);
        }
    }
    (out, gone)
}

/// A paste longer than this many lines (or chars) goes in as a reference.
const PASTE_LINES: usize = 30;
const PASTE_CHARS: usize = 3000;

/// Where the diff of file `n` of turn `body`'s disk changes is kept among
/// the tool calls' (by entry): past any entry.
fn disk_key(body: usize, n: usize) -> usize {
    (1 << 40) + (body << 12) + n
}

/// The system has a voice to read replies with.
const SPEAKS: bool = cfg!(target_os = "macos");

/// A reply's Markdown as it is read: code blocks left out, marks dropped.
fn spoken(markdown: &str) -> String {
    let mut out = String::new();
    let mut fence = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if !fence {
            let l = line.trim_start_matches(['#', '>', '-', '*', ' ']).replace(['`', '*', '_'], "");
            out.push_str(&l);
            out.push('\n');
        }
    }
    out
}

/// Start reading `text` aloud: macOS's `say`, fed on its input.
fn speak(text: &str) -> std::io::Result<std::process::Child> {
    use std::io::Write as _;
    let mut child = std::process::Command::new("say").stdin(std::process::Stdio::piped()).spawn()?;
    if let Some(mut input) = child.stdin.take() {
        input.write_all(text.as_bytes())?;
    }
    Ok(child)
}

/// `agents.show_opened_prs` and `agents.link_previews`.
fn chat_flags(cx: &App) -> (bool, bool) {
    cx.try_global::<crate::settings::AgentsConfig>().map_or((true, true), |a| (a.show_opened_prs, a.link_previews))
}

/// The message box sends with ⌘Enter, not Enter (`agents.send_with_cmd_enter`).
fn cmd_enter(cx: &App) -> bool {
    cx.try_global::<crate::settings::AgentsConfig>().is_some_and(|a| a.send_with_cmd_enter)
}

/// How long a turn may go on after Stop before Force stop is offered.
const STOP_PATIENCE: Duration = Duration::from_secs(8);

/// `text` as a Markdown quote, each line `> `, then a blank line for the
/// words that answer it (Orca's `formatNativeChatQuote`).
fn quote_of(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = text
        .split(['\n', '\u{2028}', '\u{2029}'])
        .map(|l| l.trim_end_matches('\r'))
        .map(|l| if l.trim().is_empty() { ">".to_owned() } else { format!("> {l}") })
        .collect();
    format!("{}\n\n", lines.join("\n"))
}

/// A chat's Markdown: web links open, code blocks have their Copy and go
/// with the chat's text size.
fn markdown_extras(view: TextView, cx: &App) -> TextView {
    markdown_extras_selected(view, None, cx)
}

fn markdown_extras_selected(view: TextView, selection: Option<Hsla>, cx: &App) -> TextView {
    // The theme's code size in rems: by itself it is in pixels, the same
    // whatever the rem the chat is drawn at.
    let code = rems(cx.theme().mono_font_size / cx.theme().font_size);
    let mut style = TextViewStyle::default().code_block(StyleRefinement::default().text_size(code));
    if let Some(color) = selection {
        style = style.selection(color);
    }
    view.style(style)
        .code_block_body(|block, window, cx| mermaid_body(block, true, window, cx))
        .on_link_click(|url, ev, window, cx| {
            if web_url(url) {
                crate::browser::open(url, crate::browser::system_held(&ev.modifiers()), window, cx);
            } else if url.starts_with("file://")
                && let Some(crate::links::Link::Path { path, line, col }) = crate::links::from_uri(url)
            {
                // A code span naming a file (`update_texts`).
                window.dispatch_action(Box::new(crate::link_text::OpenPath { path: path.into(), line, col }), cx);
            }
        })
        // A table's Copy menu, T3 Code's formats (`chat.table`).
        .table_actions(|table, _, cx| {
            let table = Arc::new(table.clone());
            template::render(
                "chat.table",
                template::Scope::default(),
                &mut |name, _, f| match (name, f) {
                    ("copy_table", Framed::Button(b)) => {
                        let table = table.clone();
                        b.dropdown_menu(move |m, window, cx| {
                            let table = table.clone();
                            let items: template::MenuItems = Rc::new(move |name, _| {
                                if name == "png" {
                                    let table = table.clone();
                                    return Some(Rc::new(move |_, window: &mut Window, cx: &mut App| copy_table_png(&table, window, cx)));
                                }
                                let format: fn(&gpui_kit::component::text::TableData) -> String = match name {
                                    "markdown" => crate::table_copy::markdown,
                                    "csv" => crate::table_copy::csv,
                                    "html" => crate::table_copy::html,
                                    "chat" => crate::table_copy::for_chat,
                                    _ => return None,
                                };
                                let text = format(&table);
                                Some(Rc::new(move |_, _, cx: &mut App| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))))
                            });
                            template::menu("menu.chat.table", template::Scope::new("chat-table"), m, items, window, cx)
                        })
                        .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            )
        })
        // Each code block has its language and a Copy of its own (`chat.code`);
        // a reply's blocks also wrap (`ChatView::code_blocks`).
        .code_block_actions(|block, _, cx| {
            let code = block.code();
            let lang = block.lang().unwrap_or_default();
            let sans = cx.theme().font_family.to_string();
            let scope = template::Scope::default().var("lang", lang.as_ref()).var("sans", sans).var("runs", shell_lang(&lang));
            template::render(
                "chat.code",
                scope,
                &mut |name, _, f| match (name, f) {
                    ("copy_code", Framed::Button(b)) => {
                        let code = code.clone();
                        b.on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()))).into_any_element()
                    },
                    ("run_code", Framed::Button(b)) => {
                        let code = code.clone();
                        b.on_click(move |_, window, cx| window.dispatch_action(Box::new(RunInTerminal(code.to_string().into())), cx))
                            .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                },
                cx,
            )
        })
}

/// A call's result read for its own look, with its lines ready to draw:
/// a read's one block, or each search group's.
pub(crate) struct ResultView {
    view: tern_chat::tool_view::ToolView,
    lines: Vec<Lines>,
}

/// Lines of a result as drawn: their numbers (padded to one width, in a
/// column of their own), their text, and its colors or marked matches.
struct Lines {
    numbers: SharedString,
    text: SharedString,
    marks: Vec<(std::ops::Range<usize>, HighlightStyle)>,
}

/// The most lines of one result drawn.
const RESULT_LINES: usize = 2_000;

impl ResultView {
    fn new(view: tern_chat::tool_view::ToolView, cx: &App) -> Self {
        use tern_chat::tool_view::{self, ToolView};
        let numbered = |numbers: &[Option<u32>]| -> SharedString {
            let width = numbers.iter().flatten().map(|n| n.to_string().len()).max().unwrap_or(0);
            if width == 0 {
                return SharedString::default();
            }
            numbers.iter().map(|n| n.map_or_else(|| " ".repeat(width), |n| format!("{n:>width$}"))).collect::<Vec<_>>().join("\n").into()
        };
        let lines = match &view {
            ToolView::Read(r) => {
                let text = r.lines.iter().take(RESULT_LINES).cloned().collect::<Vec<_>>().join("\n");
                let nums: Vec<Option<u32>> = match r.start {
                    Some(start) => (0..r.lines.len().min(RESULT_LINES) as u32).map(|i| Some(start + i)).collect(),
                    None => Vec::new(),
                };
                let marks = highlight(&r.path, &text, cx);
                vec![Lines { numbers: numbered(&nums), text: text.into(), marks }]
            },
            ToolView::Search(s) => {
                let all: Vec<&str> = s.groups.iter().flat_map(|g| g.lines.iter().map(|l| l.1.as_str())).collect();
                let matcher = s.pattern.as_deref().and_then(|p| tool_view::matcher(p, &all));
                let mark = HighlightStyle {
                    background_color: Some(cx.theme().warning.opacity(0.25)),
                    color: Some(cx.theme().foreground),
                    ..Default::default()
                };
                s.groups
                    .iter()
                    .map(|g| {
                        let shown: Vec<&str> = g.lines.iter().take(RESULT_LINES).map(|l| l.1.trim()).collect();
                        let mut marks = Vec::new();
                        let mut at = 0;
                        for line in &shown {
                            if let Some(m) = &matcher {
                                marks.extend(tool_view::marks(m, line).into_iter().map(|r| (r.start + at..r.end + at, mark)));
                            }
                            at += line.len() + 1;
                        }
                        let nums: Vec<Option<u32>> = g.lines.iter().take(RESULT_LINES).map(|l| l.0).collect();
                        Lines { numbers: numbered(&nums), text: shown.join("\n").into(), marks }
                    })
                    .collect()
            },
            ToolView::Web(_) => Vec::new(),
        };
        Self { view, lines }
    }
}

/// `code` of file `path` in the theme's syntax colors.
fn highlight(path: &str, code: &str, cx: &App) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    use gpui_kit::component::highlighter::SyntaxHighlighter;
    let lang = crate::diff_pane::language_for(std::path::Path::new(path));
    let mut h = SyntaxHighlighter::new(&lang);
    h.update(None, &gpui_kit::component::input::Rope::from(code), None);
    h.styles(&(0..code.len()), &*cx.theme().highlight_theme)
}

/// Table `table` as a PNG on the clipboard, drawn off the UI thread in the
/// theme's look (T3 Code's "Copy as PNG"); a notice says when it can't be.
fn copy_table_png(table: &Arc<gpui_kit::component::text::TableData>, window: &mut Window, cx: &mut App) {
    // The colors the chat's tables are drawn in (gpui-base's own theme).
    let base = cx.try_global::<gpui_kit::base::Theme>().cloned().unwrap_or_default();
    let style = gpui_kit::base::text::TextViewStyle::from_theme(&base);
    let theme = cx.theme();
    // Colors with their alpha laid over what is under them, as drawn.
    let over = |c: Hsla, under: Rgba| {
        let c = c.to_rgb();
        let mix = |v: f32, u: f32| (v * c.a + u * (1. - c.a)).clamp(0., 1.);
        Rgba { r: mix(c.r, under.r), g: mix(c.g, under.g), b: mix(c.b, under.b), a: 1. }
    };
    let hex = |c: Rgba| {
        let b = |v: f32| (v * 255.).round() as u8;
        format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
    };
    let page = over(theme.background, Rgba { r: 0., g: 0., b: 0., a: 1. });
    let surface = over(base.tokens.colors.surface, page);
    let look = crate::table_png::Look {
        font: theme.font_family.to_string(),
        size: f32::from(theme.font_size) * 0.875,
        text: hex(over(style.foreground(), surface)),
        background: hex(surface),
        head: hex(over(style.code_background(), surface)),
        border: hex(over(style.border(), surface)),
    };
    let (table, scale) = (table.clone(), window.scale_factor());
    let task = cx.background_spawn(async move { crate::table_png::png(&table, &look, scale) });
    window
        .spawn(cx, async move |cx| {
            let drawn = task.await;
            let _ = cx.update(|window, cx| match drawn {
                Ok(image) => cx.write_to_clipboard(ClipboardItem::new_image(&image)),
                Err(e) => {
                    log::warn!("table png: {e}");
                    window.push_notification("Could not copy the table as an image", cx);
                },
            });
        })
        .detach();
}

/// A `mermaid` code block as its diagram (T3 Code's `MermaidDiagram`), once
/// its source is whole (`settled`): a click opens it bigger; one that
/// can't be drawn says why over its source. None for other blocks.
fn mermaid_body(block: &gpui_kit::base::text::CodeBlock, settled: bool, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    if !settled || !block.lang().is_some_and(|l| crate::mermaid::is_mermaid(l.as_ref())) {
        return None;
    }
    let source = block.code();
    let sans = cx.theme().font_family.to_string();
    let scope = template::Scope::default().var("sans", sans).var("source", source.as_ref());
    let drawn = crate::mermaid::diagram(&source, window.scale_factor(), cx);
    let (name, scope) = match &drawn {
        Ok(d) => {
            let picture = img(ImageSource::Image(d.image.clone()))
                .w(px(d.width))
                .max_w_full()
                .aspect_ratio(d.width / d.height)
                .object_fit(ObjectFit::Contain)
                .into_any_element();
            ("chat.mermaid", scope.slot("diagram", picture))
        },
        Err(e) => ("chat.mermaid.error", scope.var("error", e.as_str())),
    };
    let element = template::render(
        name,
        scope,
        &mut |name, _, f| match (name, f, &drawn) {
            ("diagram_box", Framed::Box(d), Ok(diagram)) => {
                let image = diagram.backed.clone();
                d.id("mermaid")
                    .cursor_pointer()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let shown = Rc::new(vec![crate::image_viewer::Shown { image: image.clone(), name: "Mermaid diagram".into() }]);
                        let open = Rc::new(|path: PathBuf, window: &mut Window, cx: &mut App| {
                            window.dispatch_action(Box::new(crate::link_text::OpenPath { path, line: None, col: None }), cx);
                        });
                        crate::image_viewer::show(shown, 0, open, None, window, cx);
                    })
                    .into_any_element()
            },
            (_, f, _) => f.into_any_element(),
        },
        cx,
    );
    Some(element)
}

/// Where the daemon keeps conversation `session`'s MCP forms, which Claude
/// doesn't save (see `ChatSpec::record`).
pub(crate) fn record_path(session: &str) -> Option<PathBuf> {
    let safe = !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    safe.then(|| crate::dirs::data().join("chats").join(format!("{session}.jsonl")))
}

/// Where the agents conversation `session` went on from are kept (a line
/// each, oldest first: the agent, a tab, its conversation): the chat
/// switched agents (see `ChatView::commit_switch`).
fn side_path(session: &str) -> Option<PathBuf> {
    file_id(session).then(|| crate::dirs::data().join("chats").join(format!("{session}.side")))
}

/// The main chat side chat `session` was asked from.
fn read_side(session: &str) -> Option<String> {
    let text = std::fs::read_to_string(side_path(session)?).ok()?;
    let parent = text.trim();
    file_id(parent).then(|| parent.to_owned())
}

fn write_side(session: &str, parent: &str) {
    let Some(path) = side_path(session) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, parent) {
        log::warn!("chat: can't keep the main chat of {session}: {e}");
    }
}

fn chain_path(session: &str) -> Option<PathBuf> {
    file_id(session).then(|| crate::dirs::data().join("chats").join(format!("{session}.before")))
}

/// A conversation id that names a file of its own: Tern's and Claude's
/// (uuids), OpenCode's (`ses_…`), Codex's.
fn file_id(session: &str) -> bool {
    !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Where the lines of conversation `session` are kept, its agent saving
/// none Tern reads (see [`ChatView::lines`]).
fn lines_path(session: &str) -> Option<PathBuf> {
    file_id(session).then(|| crate::dirs::data().join("chats").join(format!("{session}.lines")))
}

fn read_lines(session: &str) -> Vec<String> {
    let Some(text) = lines_path(session).and_then(|p| std::fs::read_to_string(p).ok()) else { return Vec::new() };
    text.lines().map(str::to_owned).collect()
}

fn write_lines(session: &str, lines: &[String]) -> std::io::Result<()> {
    let path = lines_path(session).ok_or_else(|| std::io::Error::other("no place for it"))?;
    path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
    std::fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>())
}

pub(crate) fn read_chain(session: &str) -> Vec<(AgentId, String)> {
    let Some(text) = chain_path(session).and_then(|p| std::fs::read_to_string(p).ok()) else { return Vec::new() };
    text.lines().filter_map(|l| l.split_once('\t')).map(|(a, s)| (AgentId::new(a), s.to_owned())).collect()
}

fn write_chain(session: &str, chain: &[(AgentId, String)]) -> std::io::Result<()> {
    let path = chain_path(session).ok_or_else(|| std::io::Error::other("no place for it"))?;
    let text: String = chain.iter().map(|(a, s)| format!("{}\t{s}\n", a.as_str())).collect();
    path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
    std::fs::write(path, text)
}

/// The divider where the chat went on with agent `to` (Orca's "Switched from").
fn switch_divider(from: &AgentId, to: &AgentId) -> Entry {
    let name = crate::agents::agent_short_name;
    Entry::Notice { text: format!("Switched from {} to {}", name(from), name(to)), error: false }
}

/// Where conversation `session`'s unsent text is kept between runs.
fn draft_path(session: &str) -> Option<PathBuf> {
    file_id(session).then(|| crate::dirs::data().join("chats").join(format!("{session}.draft")))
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
/// Entries that come in together, at most, and still count as live (rise in).
const LIVE_BURST: usize = 3;

/// Where the reader is in each conversation, by session, for its tab opened
/// again: T3 Code's remembered timeline positions (in memory, the latest 100).
#[derive(Default)]
struct ReadingPlaces(Vec<(String, Option<(usize, Pixels)>)>);

impl Global for ReadingPlaces {}

impl ReadingPlaces {
    /// None when the reader was at the end (it opens there anyway).
    fn get(&self, session: &str) -> Option<(usize, Pixels)> {
        self.0.iter().find(|(s, _)| s == session).and_then(|(_, at)| *at)
    }

    fn set(&mut self, session: &str, at: Option<(usize, Pixels)>) {
        self.0.retain(|(s, _)| s != session);
        self.0.push((session.to_owned(), at));
        if self.0.len() > 100 {
            self.0.remove(0);
        }
    }
}

/// The entry a row shows, when it is one of the rows that rise in.
fn row_entry(row: &Row) -> Option<usize> {
    match row {
        Row::User(i) | Row::Text { ix: i, .. } | Row::Reasoning { ix: i, .. } => Some(*i),
        Row::Run(entries) => entries.first().copied(),
        _ => None,
    }
}

/// Where the conversation fades out under the tab bar: into element
/// `name`'s `color` over its `height`, in T3 Code's easing, by bands (a
/// gradient has two stops).
fn fade_bands(name: &'static str, cx: &App) -> Div {
    const EASE: [(f32, f32); 7] = [(0., 1.), (2., 0.9), (6., 0.7), (10., 0.42), (15., 0.18), (20., 0.04), (24., 0.)];
    let el = crate::style::el(name, cx);
    let (color, height) = (el.color("color"), f32::from(el.px("height")));
    let scale = height / 24.;
    let bands = EASE.windows(2).map(|w| {
        let ((from, a), (to, b)) = (w[0], w[1]);
        let fill = linear_gradient(180., linear_color_stop(color.opacity(a), 0.), linear_color_stop(color.opacity(b), 1.));
        div().absolute().left_0().right_0().top(px(from * scale)).h(px((to - from) * scale)).bg(fill)
    });
    div().absolute().left_0().right_0().h(px(height)).children(bands)
}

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

/// The conversation drawn: `t`, or its subagent `viewing`'s.
fn shown_of<'a>(t: &'a Transcript, viewing: Option<&str>) -> &'a Transcript {
    viewing.and_then(|id| t.agent(id)).map_or(t, |a| &a.transcript)
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.track_reading(window, cx);
        if std::mem::take(&mut self.pr_due) {
            let rows = std::mem::take(&mut self.rows);
            self.update_prs(&rows, cx);
            self.rows = rows;
        }
        self.ensure_rail_filter(window, cx);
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
        let rail_room = if self.width.is_some_and(|w| details_card::fits(w, self.room)) { self.room } else { Pixels::ZERO };
        let me = cx.entity().downgrade();
        let empty = self.rows.is_empty();
        // Orca's message rail: a tick per message the user sent, marked in
        // the list on hover, a click goes to it.
        let rail_all = self.rail_items();
        // The rows keep clear of the rail (a full-width lane would run under it).
        let row_pad = match self.width {
            Some(w) if rail_all.len() >= RAIL_FROM => {
                let pad = crate::style::el("chat.lane", cx).px("padding_x");
                rail_row_pad(w, lane, pad, inset, rail_room + RAIL_RIGHT + RAIL_WIDTH + RAIL_GAP)
            },
            _ => inset,
        };
        if self.inset != row_pad {
            // Narrower or wider rows: they break elsewhere.
            self.scroller.update(cx, |s, cx| s.remeasure(cx));
            self.inset = row_pad;
        }
        let rail_rows: Vec<usize> = rail_all.iter().map(|(r, ..)| *r).collect();
        // Scrolled off since, it stays unmarked when scrolled back. Here, as
        // the scroller's observers don't hear of every scroll.
        let top = self.scroller.read(cx).visible_top();
        self.rail_went.take_if(|w| !w.rests(top));
        let rail_now = self.rail_current(&rail_rows, cx);
        let list = (!empty).then(|| {
            let me = me.clone();
            MessageScroller::new("chat-timeline", self.scroller.clone(), move |ix, _, cx| {
                me.upgrade().map_or_else(|| div().into_any_element(), |v| v.read(cx).render_row(ix, &me, cx))
            })
            // The rows' templates space them (`chat.row`, `chat.work`); the
            // scroller's own gap and inset would add to it.
            .with_row_style(StyleRefinement::default().pl_0().pr(row_pad).pb_0())
            // The foot lies over the bottom: the last row ends above it.
            .with_list_style(StyleRefinement::default().pb(self.foot_h + px(8.)))
            // Centered on the conversation, not on the window.
            .with_jump_button_style(StyleRefinement::default().mr(inset).mb(self.foot_h))
            .size_full()
        });
        // Right-click on selected text: copy it, quote it in the message box,
        // or ask about it in a side chat.
        let can_side = self.offers("side");
        let selection_bar = self.selection_bar(can_side, &me, window, cx);
        let peek = self.render_peek(&me, cx);
        let list = list.map(|l| {
            let me = me.clone();
            let reading = self.reading_focus.clone();
            let at = self.transcript_at.clone();
            div()
                .id("chat-transcript")
                .size_full()
                .track_focus(&reading)
                .child(chat_settings::with_rem(scale.text, l))
                .child(canvas(move |bounds, _, _| at.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .children(selection_bar)
                .children(peek)
                // A press or a scroll puts the link card away (a click opens its link).
                .on_mouse_down(MouseButton::Left, on_event(&me, |this: &mut Self, _: &MouseDownEvent, _, cx| this.close_peek(cx)))
                .on_scroll_wheel(on_event(&me, |this: &mut Self, _: &ScrollWheelEvent, _, cx| this.close_peek(cx)))
                .context_menu(move |menu, window, cx| {
                    use crate::link_text::Target;
                    let text = gpui_kit::base::TextSelection::selected_text(window, cx);
                    // A link under the mouse gets Orca's rows: open it each
                    // way, reveal it, copy it.
                    let link = crate::link_text::right_clicked(window, cx);
                    if text.trim().is_empty() && link.is_none() {
                        return menu;
                    }
                    let folder = matches!(&link, Some(Target::Path { path, .. }) if path.is_dir());
                    let scope = template::Scope::new("chat-selection")
                        .var("can_side", can_side)
                        .var("selected", !text.trim().is_empty())
                        .var("url", matches!(link, Some(Target::Url(_))))
                        .var("path", matches!(link, Some(Target::Path { .. })))
                        .var("folder", folder)
                        .var("reveal", crate::platform::REVEAL);
                    let me = me.clone();
                    let items: template::MenuItems = Rc::new(move |name, _| {
                        let (me, text) = (me.clone(), text.clone());
                        match (name, link.clone()) {
                            ("open_tern", Some(Target::Url(url))) => {
                                return Some(Rc::new(move |_, window: &mut Window, cx: &mut App| {
                                    crate::browser::open(&url, false, window, cx)
                                }));
                            },
                            ("open_system", Some(Target::Url(url))) => {
                                return Some(Rc::new(move |_, window: &mut Window, cx: &mut App| {
                                    crate::browser::open(&url, true, window, cx)
                                }));
                            },
                            ("copy_link", Some(Target::Url(url))) => {
                                return Some(Rc::new(move |_, _, cx: &mut App| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))
                                }));
                            },
                            ("open_file", Some(Target::Path { path, line, col })) => {
                                return Some(Rc::new(move |_, window: &mut Window, cx: &mut App| {
                                    window.dispatch_action(Box::new(crate::link_text::OpenPath { path: path.clone(), line, col }), cx)
                                }));
                            },
                            ("open_default", Some(Target::Path { path, .. })) => {
                                return Some(Rc::new(move |_, _, cx: &mut App| cx.open_with_system(&path)));
                            },
                            ("reveal", Some(Target::Path { path, .. })) => {
                                return Some(Rc::new(move |_, _, cx: &mut App| cx.reveal_path(&path)));
                            },
                            ("copy_path", Some(Target::Path { path, .. })) => {
                                let path = path.to_string_lossy().into_owned();
                                return Some(Rc::new(move |_, _, cx: &mut App| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                                }));
                            },
                            _ => {},
                        }
                        match name {
                            "copy" => {
                                Some(Rc::new(move |_, _, cx: &mut App| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))))
                            },
                            "quote" => Some(Rc::new(move |_, window: &mut Window, cx: &mut App| {
                                let _ = me.update(cx, |this, cx| this.quote(&text, window, cx));
                            })),
                            "side" => Some(Rc::new(move |_, window: &mut Window, cx: &mut App| {
                                let _ = me.update(cx, |this, cx| this.ask_aside(&text, window, cx));
                            })),
                            _ => None,
                        }
                    });
                    template::menu("menu.chat.selection", scope, menu, items, window, cx)
                })
        });
        // The popups over the box stay at the window's size.
        let rem = cx.theme().font_size;
        let typed = !self.input.read(cx).value().trim().is_empty()
            || !self.attachments.is_empty()
            || !self.diff_comments.is_empty()
            || !self.chats.is_empty();
        let images: Rc<Vec<Shown>> =
            Rc::new(self.attachments.iter().map(|a| Shown { image: a.image.clone(), name: a.name.clone().into() }).collect());
        let attachments = self
            .attachments
            .iter()
            .enumerate()
            .map(|(at, a)| template::Scope::default().var("name", a.name.as_str()).slot("thumb", thumb(&images, at, &me, true)))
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
        let stash = crate::chat_stash::entries();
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
                    .map(|(i, m)| match m {
                        Mention::File(path) => {
                            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
                            template::Scope::default().var("name", name).var("dir", dir).var("on", i == pick).var("chat", false)
                        },
                        Mention::Chat(_, title) => {
                            template::Scope::default().var("name", title.as_str()).var("dir", "Chat").var("on", i == pick).var("chat", true)
                        },
                    })
                    .collect();
                (rows, first)
            },
            None => (Vec::new(), 0),
        };
        let slash = self.slash_matches(cx);
        let skilling = self.skill_query(cx).is_some();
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
        // Its own motion: another chat in the window eases its own box.
        let mut scope = template::Scope::new(format!("chat-{}", me.entity_id()));
        let context = self.context_shown();
        if let Some(shown) = &context {
            scope = shown.scope(scope);
        }
        let scope = scope
            .var("empty", empty)
            .var("lifted", self.lifted && !empty)
            .var("inset", f64::from(f32::from(inset)))
            // The rail sits beside the details card, never under it, and
            // left of the transcript's scrollbar.
            .var("rail_right", f64::from(f32::from(rail_room + RAIL_RIGHT)))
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
                match (self.t.busy, caps.steer, self.driver.steers_on_enter()) {
                    (true, true, true) => "Send now, while it works (Enter)".to_owned(),
                    (true, true, false) => format!("Queue (Enter) · send now ({})", crate::platform::shortcut("⌘↩")),
                    (true, false, _) => "Queue (Enter)".to_owned(),
                    (false, ..) => "Send (Enter)".to_owned(),
                },
            )
            .slot_opt("usage", self.usage.clone())
            .var("mono", crate::platform::terminal_font(cx))
            .var("model", self.switch_label(cx).unwrap_or_else(|| self.model_label(cx)))
            // Another agent picked: its own level, not this one's.
            .var(
                "effort",
                self.effort(cx).filter(|_| self.switch_to.is_none()).as_deref().map(model_picker::effort_label).unwrap_or_default(),
            )
            .var("fast", self.fast)
            .var("ultracode", self.ultracode)
            .var("picker", self.picker.is_some())
            .slot_opt("model_picker", self.picker.as_ref().map(|(p, _)| chat_settings::with_rem(rem, p.clone())))
            .slot("agent_icon", crate::agents::agent_icon(self.switch_to.as_ref().map_or(&agent, |(a, _)| a), cx.theme()))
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
            .var("skills", skilling)
            .var("sigil", if skilling { "$" } else { "/" })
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
            .list(
                "dock_tasks",
                docked.as_ref().map_or_else(Vec::new, |l| {
                    l.tasks.iter().map(|t| template::Scope::default().vars(timeline::task_vars(t, None))).collect()
                }),
            )
            .var("queue_paused", !self.queue.is_empty() && !self.t.busy)
            .var("queue_title", format!("Paused · {} waiting", self.queue.len()))
            .slot_opt("list", list)
            .var("rail", rail_all.len() >= RAIL_FROM)
            .list(
                "rail",
                rail_all
                    .iter()
                    .enumerate()
                    .map(|(k, (_, label, _))| template::Scope::default().var("label", label.as_str()).var("current", Some(k) == rail_now))
                    .collect(),
            )
            .var("untrusted", !may_start_asked(self.driver.agent(), self.trusted) && self.chat_id.is_none())
            .var("folder", crate::dirs::tilde(&self.root))
            .var("link_root", self.root.to_string_lossy().into_owned())
            .slot("input", input)
            .var("suggested", suggestion.is_some())
            .var("too_long", self.too_long.clone().unwrap_or_default())
            .var("stashed", !stash.is_empty())
            .var("stash_count", stash.len().to_string())
            .var("stash_pulse", self.stash_pulse.to_string())
            .var("stash_pulsed", self.stash_pulse > 0)
            .var("stash_open", self.stash_open && self.prompt().is_none())
            .var("stash_key", if cfg!(target_os = "macos") { "⌘S" } else { "Ctrl+S" })
            .list(
                "stash",
                stash
                    .iter()
                    .enumerate()
                    .map(|(k, e)| {
                        let images = match e.images.len() {
                            0 => String::new(),
                            1 => "1 image".to_owned(),
                            n => format!("{n} images"),
                        };
                        template::Scope::default()
                            .var("snippet", crate::chat_stash::snippet(e))
                            .var("images", images)
                            .var("age", crate::chat_stash::age(e))
                            .var("on", k == self.stash_at)
                    })
                    .collect(),
            )
            .slot_opt("suggestion", suggestion);
        let scope = self.prompt_scope(scope, cx);
        let scope = self.rail_panel_scope(scope, &rail_all, rail_now, window, cx);
        let comments: Vec<template::Scope> = self
            .diff_comments
            .iter()
            .map(|c| {
                let path = self.diffs.get(&c.diff).and_then(|d| d.state.read(cx).files().first().map(|f| f.path().to_string()));
                let file = path.as_deref().map_or("", |p| p.rsplit('/').next().unwrap_or(p)).to_owned();
                template::Scope::default().var("file", file).var("label", c.label.as_str()).var("text", c.text.as_str())
            })
            .collect();
        let scope = self
            .goal_scope(self.limit_scope(self.voice_scope(scope, cx), cx))
            .var("has_comments", !comments.is_empty())
            .list("review_comments", comments)
            .var("has_cites", !self.citations.is_empty())
            .list(
                "cites",
                self.citations
                    .iter()
                    .map(|c| {
                        template::Scope::default()
                            .var("label", tern_chat::citations::label(c))
                            .var("comment_tip", if c.comment.is_some() { "Edit citation comment" } else { "Add comment to citation" })
                    })
                    .collect(),
            )
            .var("cite_editing", self.cite_edit.is_some())
            .var(
                "cite_editing_quote",
                self.cite_edit
                    .as_ref()
                    .and_then(|(at, _, _)| self.citations.get(*at))
                    .map(|c| format!("“{}”", tern_chat::citations::label(&tern_chat::citations::with_comment(c, ""))))
                    .unwrap_or_default(),
            )
            .slot_opt("cite_editor", self.cite_edit.as_ref().map(|(_, e, _)| Textarea::new(e).w_full()))
            .var("has_chats", !self.chats.is_empty())
            .list("attached_chats", self.chats.iter().map(|(_, t)| template::Scope::default().var("title", t.as_str())).collect())
            .var("side_chat", self.side_of.is_some() && self.viewing.is_none())
            .var("side_ready", self.t.entries[self.t.history.min(self.t.entries.len())..].iter().any(|e| matches!(e, Entry::User { .. })))
            .var("stuck", self.stuck && self.t.busy);
        let scope = match &self.switch_to {
            Some((to, _)) if self.viewing.is_none() => scope
                .var("switch_pending", true)
                .var("switch_agent", crate::agents::agent_short_name(to))
                .var("switch_from", crate::agents::agent_short_name(&self.agent()))
                .slot("switch_icon", crate::agents::agent_icon_sized(to, 14., cx.theme())),
            _ => scope.var("switch_pending", false),
        };
        let scope = self.tray_scope(scope);
        let scope = self.agent_scope(scope);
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
                    .on_action(on_event(&me, |this, _: &Dictate, _, cx| this.toggle_dictation(cx)))
                    // Orca's typing redirect: a letter typed with the chat
                    // itself focused (after a click in the transcript) goes
                    // into the message box.
                    .on_key_down(on_event(&me, |this, e: &KeyDownEvent, window, cx| {
                        let k = &e.keystroke;
                        let plain = !(k.modifiers.platform || k.modifiers.control || k.modifiers.function);
                        let Some(ch) = k.key_char.as_deref().filter(|c| plain && !c.is_empty() && c.chars().all(|c| !c.is_control()))
                        else {
                            return;
                        };
                        // Only when the transcript itself has the keys: any box
                        // in the chat (a reply, find, a queued message or a diff
                        // comment being edited, a card) keeps its own.
                        if !this.reading_focus.is_focused(window) || this.prompt().is_some() || this.viewing.is_some() {
                            return;
                        }
                        let ch = ch.to_owned();
                        this.input.update(cx, |i, cx| {
                            i.focus(window, cx);
                            i.insert(ch, window, cx);
                        });
                        cx.stop_propagation();
                    }))
                    .on_action(on_event(&me, |this, _: &PickModel, window, cx| {
                        if this.driver.caps().models {
                            this.toggle_picker(window, cx);
                        }
                    }))
                    .on_action(on_event(&me, |this, _: &NextEffort, _, cx| {
                        let levels = this.model(cx).map(|m| m.efforts).unwrap_or_default();
                        if !levels.is_empty() {
                            let at = this.effort(cx).and_then(|e| levels.iter().position(|l| *l == e));
                            let next = levels[at.map_or(0, |i| (i + 1) % levels.len())].clone();
                            this.set_effort(Some(next), cx);
                        }
                    }))
                    .on_action(on_event(&me, |this, _: &NextMode, _, cx| {
                        let modes = this.modes();
                        if this.driver.caps().permission_modes && !modes.is_empty() {
                            let at = modes.iter().position(|m| *m == this.mode);
                            this.set_mode(modes[at.map_or(0, |i| (i + 1) % modes.len())], cx);
                        }
                    }))
                    // In a message box short enough to need no paging, the
                    // keys page the transcript.
                    .capture_action(on_event(&me, |this, _: &MovePageUp, _, cx| {
                        if this.input.read(cx).value().lines().count() <= 12 {
                            this.scroller.update(cx, |s, cx| s.scroll_pages(-1., cx));
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MovePageDown, _, cx| {
                        if this.input.read(cx).value().lines().count() <= 12 {
                            this.scroller.update(cx, |s, cx| s.scroll_pages(1., cx));
                            cx.stop_propagation();
                        }
                    }))
                    .on_action(on_event(&me, |this, _: &PageUp, _, cx| this.scroller.update(cx, |s, cx| s.scroll_pages(-1., cx))))
                    .on_action(on_event(&me, |this, _: &PageDown, _, cx| this.scroller.update(cx, |s, cx| s.scroll_pages(1., cx))))
                    .on_action(on_event(&me, |this, _: &ToStart, _, cx| this.scroller.update(cx, |s, cx| s.scroll_to_start(cx))))
                    .on_action(on_event(&me, |this, _: &ToEnd, _, cx| this.scroller.update(cx, |s, cx| s.scroll_to_end(cx))))
                    .on_action(on_event(&me, |this, _: &StashPrompt, window, cx| this.stash_key(window, cx)))
                    // ⌘⌫ deletes the marked stashed prompt (T3 Code's).
                    .capture_action(on_event(&me, |this, _: &DeleteToBeginningOfLine, _, cx| {
                        if let Some(id) = this.stash_marked() {
                            this.drop_stashed(&id, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_action(on_event(&me, |this, _: &EditQueued, window, cx| match this.queue.len() {
                        0 => cx.propagate(),
                        n => this.edit_queued(n - 1, window, cx),
                    }))
                    .on_drop(on_event(&me, |this, paths: &ExternalPaths, window, cx| {
                        this.attach_paths(paths.paths(), window, cx);
                    }))
                    // Images on the clipboard are attached; text goes on to the box.
                    .capture_action(on_event(&me, |this, _: &Paste, window, cx| {
                        if this.paste_images(window, cx) || this.paste_long(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MoveUp, window, cx| {
                        if this.stash_step(-1, cx)
                            || this.mention_step(-1, cx)
                            || this.slash_step(-1, cx)
                            || this.recall_step(true, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MoveDown, window, cx| {
                        if this.stash_step(1, cx)
                            || this.mention_step(1, cx)
                            || this.slash_step(1, cx)
                            || this.recall_step(false, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &IndentInline, window, cx| {
                        if this.mention_complete(None, window, cx)
                            || this.slash_complete(false, window, cx)
                            || this.take_suggestion_by_key(window, cx)
                            || this.markdown_key(Some(false), window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &OutdentInline, window, cx| {
                        if this.markdown_key(Some(true), window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &MoveRight, window, cx| {
                        if this.take_suggestion_by_key(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, e: &Enter, window, cx| {
                        if let Some(id) = this.stash_marked().filter(|_| !e.shift) {
                            this.unstash(&id, window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if !e.shift && (this.mention_complete(None, window, cx) || this.slash_complete(true, window, cx)) {
                            cx.stop_propagation();
                        } else if !e.shift && !e.secondary && this.markdown_key(None, window, cx) {
                            // In a list, a quote or a code block, Enter goes on
                            // with it (T3 Code's rich composer); ⌘↩ still sends.
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(on_event(&me, |this, _: &Escape, window, cx| {
                        // Esc while a queued message is edited cancels the edit.
                        if this.discard_dictation(cx) {
                            cx.stop_propagation();
                        } else if this.stash_open {
                            this.stash_open = false;
                            cx.stop_propagation();
                            cx.notify();
                        } else if this.tray.take().is_some() {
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
                        } else if this.viewing.is_some() {
                            // Escape in a subagent's view goes back, as its Back button.
                            let parent = this.view_parent();
                            this.view_agent(parent, cx);
                            cx.stop_propagation();
                        } else if this.t.busy && this.driver.caps().interrupt {
                            // Escape stops the agent, as in its terminal.
                            this.stop(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .into_any_element(),
                // The foot floats over the timeline: its cards and message
                // box keep clicks from the rows under them (a changed
                // files card opened its file), the space beside them doesn't.
                ("foot_lane", Framed::Box(d)) => d.occlude().into_any_element(),
                ("foot", Framed::Box(d)) => d
                    .child(tell_spot(&me, (None, self.foot), |this, b| {
                        this.foot = Some(b.top());
                        this.foot_h = b.size.height;
                    }))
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
                // A subagent's view, and the work running in the background.
                ("agent_back", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        let parent = this.view_parent();
                        this.view_agent(parent, cx);
                    }))
                    .into_any_element(),
                ("agent_stop", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        let id = this.viewed().and_then(|a| a.task_id.clone());
                        this.stop_tasks(id.into_iter().collect(), cx);
                    }))
                    .into_any_element(),
                ("background_details", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.background_open = !this.background_open;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("background_stop", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        let ids = this.t.background.iter().map(|b| b.task_id.clone()).collect();
                        this.stop_tasks(ids, cx);
                    }))
                    .into_any_element(),
                ("background_stop_one", Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let id = this.t.background.get(at).map(|b| b.task_id.clone());
                        this.stop_tasks(id.into_iter().collect(), cx);
                    }))
                    .into_any_element()
                },
                ("background_open", Framed::Box(d)) => {
                    let at = item.unwrap_or(0);
                    d.id(SharedString::from(format!("chat-background-{at}")))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                            let tool = this.t.background.get(at).and_then(|b| this.t.agent_by_task(&b.task_id)).map(|a| a.tool_id.clone());
                            if tool.is_some() {
                                this.view_agent(tool, cx);
                            }
                        }))
                        .into_any_element()
                },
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
                ("rail_box", Framed::Box(d)) => d
                    .id("chat-rail")
                    .on_hover(on_event(&me, |this: &mut Self, on: &bool, _, cx| {
                        if this.rail_hover != *on {
                            this.rail_hover = *on;
                            // Next time it opens at the message being read
                            // (coming in, the tick under the pointer marked its own).
                            if !*on {
                                this.rail_pick = None;
                            }
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
                // ↑/↓ mark, Enter goes, Esc clears the filter, then closes.
                ("rail_panel", Framed::Box(d)) => d
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveUp, _, cx| {
                        this.rail_pick = Some(this.rail_pick.unwrap_or(0).saturating_sub(1));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &MoveDown, _, cx| {
                        this.rail_pick = Some(this.rail_pick.map_or(0, |p| p + 1));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &Escape, window, cx| {
                        cx.stop_propagation();
                        match &this.rail_filter {
                            Some((input, _)) if !input.read(cx).value().is_empty() => {
                                input.update(cx, |i, cx| i.set_value("", window, cx));
                                this.rail_pick = None;
                            },
                            _ => this.rail_close(window, cx),
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                ("rail_list", Framed::Box(d)) => {
                    d.id("chat-rail-list").overflow_y_scroll().track_scroll(&self.rail_scroll).max_h(px(360.)).into_any_element()
                },
                ("rail_row", Framed::Box(d)) => {
                    let at = item.unwrap_or(0);
                    d.id(SharedString::from(format!("chat-rail-row-{at}")))
                        .cursor_pointer()
                        .on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                            if *on && this.rail_pick != Some(at) {
                                this.rail_pick = Some(at);
                                cx.notify();
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.rail_choose(Some(at), window, cx)))
                        .into_any_element()
                },
                ("rail_tick", Framed::Button(b)) => {
                    let tick = item.unwrap_or(0);
                    let row = rail_rows.get(tick).copied().unwrap_or(0);
                    // The list beside it marks its message, scrolled to it.
                    b.on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                        if *on {
                            let found = rail_filter(&this.rail_items(), &this.rail_query(cx));
                            this.rail_pick = found.iter().position(|(k, _)| *k == tick);
                            cx.notify();
                        }
                    }))
                    .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.rail_go(row, window, cx)))
                    .into_any_element()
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
                // T3 Code's plan card: Copy, and Save to the workspace.
                (name @ ("plan_copy" | "plan_save"), Framed::Button(b)) => {
                    let save = name == "plan_save";
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| {
                        let Some(plan) = this.prompt().and_then(|ix| match this.t.entries.get(ix) {
                            Some(Entry::Ask(a)) => a.input.get("plan").and_then(Value::as_str).map(str::to_owned),
                            _ => None,
                        }) else {
                            return;
                        };
                        if !save {
                            return cx.write_to_clipboard(ClipboardItem::new_string(plan));
                        }
                        let name = format!("plan-{}.md", chrono::Local::now().format("%Y%m%d-%H%M%S"));
                        let path = this.root.join(&name);
                        match std::fs::write(&path, plan) {
                            Ok(()) => {
                                window.push_notification(format!("Saved {name}"), cx);
                                cx.emit(ChatEvent::OpenFile(path));
                            },
                            Err(e) => window.push_notification(format!("Couldn't save the plan: {e}"), cx),
                        }
                    }))
                    .into_any_element()
                },
                ("switch_cancel", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.switch_to = None;
                        this.sync_picker(cx);
                        cx.notify();
                    }))
                    .into_any_element(),
                ("force_stop", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.force_stop(cx))).into_any_element()
                },
                ("dictate", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.toggle_dictation(cx))).into_any_element()
                },
                ("voice_dismiss", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.discard_dictation(cx);
                    }))
                    .into_any_element(),
                ("limit_continue", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.limit_continue(cx))).into_any_element()
                },
                ("limit_auto", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.limit_auto = !this.limit_auto;
                        cx.notify();
                    }))
                    .into_any_element(),
                // Orca's More menu: hand off to another agent, copy the error.
                ("limit_more", Framed::Button(b)) => {
                    let (me, text) = (me.clone(), self.limit().map(|l| l.text.clone()).unwrap_or_default());
                    let can_hand_off = self.viewing.is_none() && !self.t.busy;
                    b.dropdown_menu(move |m, window, cx| {
                        let (me, text) = (me.clone(), text.clone());
                        let items: template::MenuItems = Rc::new(move |name, _| match name {
                            "hand_off" => {
                                let me = me.clone();
                                Some(Rc::new(move |_, window: &mut Window, cx: &mut App| {
                                    let _ = me.update(cx, |this, cx| {
                                        if this.picker.is_none() {
                                            this.toggle_picker(window, cx);
                                        }
                                    });
                                }))
                            },
                            "copy" => {
                                let text = text.clone();
                                Some(Rc::new(move |_, _, cx: &mut App| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))))
                            },
                            _ => None,
                        });
                        let scope = template::Scope::new("chat-limit").var("can_hand_off", can_hand_off);
                        template::menu("menu.chat.limit", scope, m, items, window, cx)
                    })
                    .anchor(Anchor::BottomRight)
                    .into_any_element()
                },
                // Orca's account switcher: the chat goes on as another Claude account.
                ("limit_account", Framed::Button(b)) => {
                    let me = me.clone();
                    let (accounts, current) = (self.limit_accounts(cx), self.account.clone());
                    b.dropdown_menu(move |m, window, cx| {
                        let list = accounts
                            .iter()
                            .map(|(id, name)| template::Scope::default().var("name", name.as_str()).var("on", *id == current))
                            .collect();
                        let (me, ids) = (me.clone(), accounts.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
                        let items: template::MenuItems = Rc::new(move |name, entry| {
                            let id = ids.get(entry?).filter(|_| name == "account")?.clone();
                            let me = me.clone();
                            Some(Rc::new(move |_, _, cx: &mut App| {
                                let _ = me.update(cx, |this, cx| this.switch_account(id.clone(), cx));
                            }))
                        });
                        let scope = template::Scope::new("chat-accounts").list("accounts", list);
                        template::menu("menu.chat.accounts", scope, m, items, window, cx)
                    })
                    .anchor(Anchor::BottomRight)
                    .into_any_element()
                },
                ("cite_remove", Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        if at < this.citations.len() {
                            this.citations.remove(at);
                        }
                        this.cite_edit = None;
                        cx.notify();
                    }))
                    .into_any_element()
                },
                ("cite_comment", Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.edit_citation(at, window, cx)))
                        .into_any_element()
                },
                ("cite_cancel", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.end_citation_edit(false, window, cx)))
                    .into_any_element(),
                ("cite_save", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.end_citation_edit(true, window, cx)))
                    .into_any_element(),
                ("chat_remove", Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        if at < this.chats.len() {
                            this.chats.remove(at);
                        }
                        cx.notify();
                    }))
                    .into_any_element()
                },
                ("side_add", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        let Some(parent) = this.side_of.clone() else { return };
                        let ready =
                            this.t.entries[this.t.history.min(this.t.entries.len())..].iter().any(|e| matches!(e, Entry::User { .. }));
                        if ready {
                            cx.emit(ChatEvent::AddToChat {
                                parent,
                                id: this.session.clone(),
                                title: format!("Side chat: {}", this.title()),
                            });
                        }
                    }))
                    .into_any_element(),
                ("comment_remove", Framed::Button(b)) => {
                    let at = item.unwrap_or(0);
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        if at < this.diff_comments.len() {
                            this.diff_comments.remove(at);
                        }
                        this.refresh(cx);
                    }))
                    .into_any_element()
                },
                ("goal_clear", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.control(tern_chat::Control::GoalClear, cx);
                    }))
                    .into_any_element(),
                (name @ ("goal_pause" | "goal_resume"), Framed::Button(b)) => {
                    let status = if name == "goal_pause" { "paused" } else { "active" };
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.control(tern_chat::Control::GoalStatus { status: status.to_owned() }, cx);
                    }))
                    .into_any_element()
                },
                ("goal_expand", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.goal_open = !this.goal_open;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("limit_close", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.limit_closed = this.t.limit.clone();
                        this.limit_auto = false;
                        this.refresh(cx);
                    }))
                    .into_any_element(),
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
                ("fade", Framed::Box(d)) => d.child(fade_bands("chat.fade", cx).top_0()).into_any_element(),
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
                ("stash_toggle", Framed::Box(d)) => d
                    .id("chat-stash-toggle")
                    .cursor_pointer()
                    // The message box keeps the keys (T3 Code's tab takes no
                    // focus): Up/Down/Enter move and pick in the list.
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        this.stash_open = !this.stash_open;
                        this.stash_at = 0;
                        this.input.update(cx, |i, cx| i.focus(window, cx));
                        cx.notify();
                    }))
                    .into_any_element(),
                ("stash_menu", Framed::Box(d)) => d
                    .on_mouse_down_out(on_event(&me, |this: &mut Self, _: &MouseDownEvent, _, cx| {
                        this.stash_open = false;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("stash_close", Framed::Box(d)) => d
                    .id("chat-stash-close")
                    .cursor_pointer()
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.stash_open = false;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("stash_row", Framed::Box(d)) => {
                    let Some(id) = item.and_then(|k| stash.get(k)).map(|e| e.id.clone()) else { return d.into_any_element() };
                    let k = item.unwrap_or_default();
                    d.id(SharedString::from(format!("chat-stash-{id}")))
                        .cursor_pointer()
                        .on_hover(on_event(&me, move |this: &mut Self, on: &bool, _, cx| {
                            if *on && this.stash_at != k {
                                this.stash_at = k;
                                cx.notify();
                            }
                        }))
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.unstash(&id, window, cx)))
                        .into_any_element()
                },
                ("stash_delete", Framed::Button(b)) => {
                    let Some(id) = item.and_then(|k| stash.get(k)).map(|e| e.id.clone()) else { return b.into_any_element() };
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.drop_stashed(&id, cx);
                    }))
                    .into_any_element()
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
                    let label = self.question().and_then(|(_, a)| self.q.option(a, at));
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
                        this.q_go(this.q.step.saturating_sub(1), window, cx)
                    }))
                    .into_any_element(),
                ("q_next", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.q_go(this.q.step + 1, window, cx)))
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
                ("ask_strip", Framed::Box(d)) => d
                    .id("chat-ask-strip")
                    .cursor_pointer()
                    .track_focus(&self.card_focus)
                    .on_key_down(on_event(&me, |this, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "enter" {
                            this.ask_folded = false;
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.ask_folded = false;
                        cx.notify();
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
    use super::{
        DiffComment, DiffLineRange, DiffSide, MAX_MESSAGE_CHARS, Row, command_matches, find_in, may_start_asked, mention_at, mention_hits,
        quote_of, rail_row_pad, range_label, review_comment, row_changes, strip_hidden, thousands, too_long,
    };
    use gpui::px;
    use tern_chat::prompt::web_url;
    use tern_chat::timeline::{Holder, time_label};

    #[test]
    fn rows_keep_clear_of_the_rail() {
        // A narrow lane in a wide chat leaves room already.
        assert_eq!(rail_row_pad(px(1400.), px(784.), px(24.), px(0.), px(52.)), px(0.));
        // A full-width lane: the rows' padding makes the room.
        assert_eq!(rail_row_pad(px(1000.), px(100_000.), px(24.), px(0.), px(52.)), px(28.));
        // Beside the details card: past the card too.
        assert_eq!(rail_row_pad(px(1000.), px(100_000.), px(24.), px(300.), px(352.)), px(328.));
        // A lane centered with a little margin: as much as moves the text far enough.
        let pad = rail_row_pad(px(900.), px(800.), px(24.), px(0.), px(84.));
        assert_eq!(pad + ((px(900.) - pad - px(800.)) / 2.).max(px(0.)) + px(24.), px(84.));
    }

    #[test]
    fn a_message_over_the_limit_says_by_how_much() {
        assert_eq!(too_long(&"a".repeat(MAX_MESSAGE_CHARS)), None);
        assert_eq!(
            too_long(&"a".repeat(MAX_MESSAGE_CHARS + 1)).as_deref(),
            Some("Prompt is 1 character over the 120,000-character limit. Shorten or split it before sending.")
        );
        // UTF-16 units, as T3 Code counts: an emoji is two.
        assert!(too_long(&"😀".repeat(MAX_MESSAGE_CHARS / 2 + 1)).is_some_and(|m| m.starts_with("Prompt is 2 characters")));
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(999), "999");
    }

    #[test]
    fn a_diff_comment_names_its_lines_and_quotes_them() {
        let range = |side, a, b| DiffLineRange::new("kept.txt", side, a, b);
        assert_eq!(range_label(&range(DiffSide::Modified, 3, 3)), "L3");
        assert_eq!(range_label(&range(DiffSide::Modified, 5, 3)), "L3 to L5");
        assert_eq!(range_label(&range(DiffSide::Original, 2, 2)), "-L2");
        let c = DiffComment {
            id: 1,
            diff: 0,
            range: range(DiffSide::Modified, 1, 1),
            label: "L1".into(),
            excerpt: "ONE\n".into(),
            text: "keep it".into(),
        };
        assert_eq!(
            review_comment("src/\"a\".txt", &c),
            "<review_comment filePath=\"src/&quot;a&quot;.txt\" rangeLabel=\"L1\">\nkeep it\n\n```\nONE\n```\n</review_comment>"
        );
    }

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
    fn pastes_lose_hidden_characters_and_quotes_read_as_orca_writes_them() {
        assert_eq!(strip_hidden("a\u{200B}b\u{202E}c\u{E0041}\u{E0042}d\te"), ("abcd\te".to_owned(), 4));
        // A flag's tags draw it; a joiner in an emoji stays.
        let wales = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0077}\u{E006C}\u{E0073}\u{E007F}";
        assert_eq!(strip_hidden(wales), (wales.to_owned(), 0));
        assert_eq!(strip_hidden("\u{1F468}\u{200D}\u{1F469} Tiếng Việt").1, 0);
        assert_eq!(quote_of("  one\n\ntwo  "), "> one\n>\n> two\n\n");
        assert_eq!(quote_of("  "), "");
    }

    #[test]
    fn chat_mentions_match_titles_and_leave_out_this_chat() {
        let chats: Vec<(String, String)> = [("a", "Ping reply"), ("b", "Mermaid diagram"), ("me", "Ping me"), ("c", " ")]
            .iter()
            .map(|(i, t)| (i.to_string(), t.to_string()))
            .collect();
        assert_eq!(super::chat_hits("", &chats, "me").len(), 2);
        assert_eq!(super::chat_hits("ping", &chats, "me"), vec![("a".to_owned(), "Ping reply".to_owned())]);
    }

    #[test]
    fn the_rail_marks_the_last_message_at_the_end() {
        let rows = [0, 4, 9];
        assert_eq!(super::rail_at(&rows, 5, false), Some(1));
        assert_eq!(super::rail_at(&rows, 5, true), Some(2));
        assert_eq!(super::rail_at(&[3], 0, false), Some(0));
        assert_eq!(super::rail_at(&[], 0, true), None);
    }

    #[test]
    fn the_rail_keeps_the_message_gone_to_until_scrolled() {
        let at = |item_ix, y| gpui_kit::ListOffset { item_ix, offset_in_item: px(y) };
        let mut went = super::RailWent { row: 9, top: None };
        assert!(went.rests(at(9, 0.)));
        went.top = Some(at(7, 30.));
        assert!(went.rests(at(7, 30.5)));
        assert!(!went.rests(at(7, 60.)));
        assert!(!went.rests(at(8, 30.)));
    }

    #[test]
    fn the_rail_names_a_message_with_no_words() {
        assert_eq!(super::rail_label("fix\n  it", 1), "fix it");
        assert_eq!(super::rail_label("", 1), "Image");
        assert_eq!(super::rail_label(" ", 3), "3 images");
        let cited = tern_chat::citations::Citation { text: "the\nreply".into(), ..Default::default() };
        assert_eq!(super::rail_label(&tern_chat::citations::append("", &[cited]), 0), "the reply");
    }

    #[test]
    fn mention_hits_best_first_shorter_first() {
        let files: Vec<String> = ["a.rs", "src/chat_view.rs", "src/view.rs"].iter().map(|s| s.to_string()).collect();
        assert_eq!(mention_hits("", &files), files);
        assert_eq!(mention_hits("chatv", &files), ["src/chat_view.rs"]);
        assert!(mention_hits("zzz", &files).is_empty());
    }
}
