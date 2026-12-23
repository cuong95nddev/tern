//! Messages between the UI and the daemon, and their framing.
//!
//! A frame is a little-endian `u32` length followed by a msgpack message
//! (struct fields by name, so fields can be added). The first message each
//! way is `Hello`; a client says whether it is a UI or an observer (the menu
//! bar agent). A message of a kind the receiver doesn't know is skipped,
//! so a minor version can add kinds; the major is part of the socket name,
//! so incompatible versions never talk. Byte buffers (output, input, hook
//! bodies, snapshots) are msgpack `bin`, not arrays of numbers (MAJOR 2).
//!
//! A daemon hands its sessions to a daemon of a newer build over a private
//! socket with [`HandoffMsg`] (Unix only; see `server::hand_off`).

#[cfg(unix)]
use std::collections::VecDeque;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tern_term::agent_status::AgentStatus;
use tern_term::claude_status::ClaudeTracker;
use tern_term::codex_status::CodexTracker;
use tern_term::mirror::Marker;
use tern_term::opencode_status::OpenCodeTracker;
use tern_term::snapshot::Snapshot;
use tern_term::status::ActivityStatus;
use tern_term::{SpawnConfig, TermSize};

use crate::UnixStream;
#[cfg(unix)]
use crate::fdpass;

pub const MAJOR: u32 = 2;
pub const MINOR: u32 = 23;
/// The first MINOR whose daemon takes `HandOff` (and `Spawn`'s `seed`).
pub const HANDOFF_MINOR: u32 = 3;
/// The first MINOR whose daemon takes `ContextGuard`.
pub const GUARD_MINOR: u32 = 5;
// MINOR 6: the daemon sends `Image` and `ImagesGone` (older clients skip them).
// MINOR 7: the daemon sends `Control` and takes `Drive`.
/// The first MINOR whose daemon takes `Spawn`'s `agent`.
pub const AGENT_SPAWN_MINOR: u32 = 18;
/// The first MINOR whose daemon takes `AskHandoff` and `ResumeHandoff`.
pub const ASK_HANDOFF_MINOR: u32 = 8;
/// The first MINOR whose daemon takes `Mute`.
pub const MUTE_MINOR: u32 = 9;
/// The first MINOR whose daemon takes `Seen`.
pub const SEEN_MINOR: u32 = 20;
/// The first MINOR whose daemon takes `RunService` and `ReadText`.
pub const SERVICES_MINOR: u32 = 10;
// MINOR 11: the daemon sends `AgentStatus` (older clients skip it).
/// The first MINOR whose daemon runs chats (`SpawnChat` and the rest).
pub const CHAT_MINOR: u32 = 12;
/// The first MINOR whose daemon takes `ListChats`.
pub const LIST_CHATS_MINOR: u32 = 13;
/// The first MINOR whose daemon takes `PaletteChanged` and `AskUi` (and
/// sends `UiAsk`, which older UIs skip).
pub const PALETTE_MINOR: u32 = 14;
/// The first MINOR whose daemon gives a chat hooks (`{tern-settings}` in its
/// arguments) and takes `ContextGuard`, `AskHandoff` and `ResumeHandoff` for it.
pub const CHAT_GUARD_MINOR: u32 = 15;
// MINOR 16: `SessionInfo.agent` and `agent_session` (older clients read
// `claude` and `claude_session`, still filled).
// MINOR 19: `HandedSession.opencode` (older daemons drop it).
// MINOR 17: `ChatSpec.agent`, `ChatInfo.agent` and `HandedChat.agent` (none
// means Claude, the only agent older builds chat with).
// MINOR 21: the daemon sends `ChatWork` (older clients skip it).
// MINOR 23: `ChatInfo.pid` (none from older daemons).
/// The first MINOR whose daemon takes `ViewChat`, `UnviewChat` and
/// `WatchNotices`.
pub const VIEW_CHAT_MINOR: u32 = 22;
/// The handoff messages' layout; a daemon adopts from every version up to
/// its own.
pub const HANDOFF_VERSION: u32 = 5;

/// What a client is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// Tern's UI (a MINOR 0 client is one).
    #[default]
    Ui,
    /// The menu bar agent: watches and asks, doesn't keep the daemon alive.
    Observer,
}

/// Largest frame the daemon accepts (a big paste fits).
pub const MAX_CLIENT_FRAME: usize = 16 << 20;
/// Largest frame the UI accepts (a snapshot with full scrollback fits).
pub const MAX_SERVER_FRAME: usize = 256 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello {
        major: u32,
        minor: u32,
        app_version: String,
        #[serde(default)]
        role: Role,
    },
    /// Start a program and attach to it. With `hook`, the daemon gives it a
    /// hook token and replaces `{tern-settings}` in its args with the path of
    /// a Claude settings file pointing at its hook server. With `seed` (a
    /// [`pack_snapshot`] of `cfg.size`), the terminal starts with that
    /// screen's lines in its scrollback (MINOR 3; older daemons ignore it).
    Spawn {
        req: u64,
        cfg: SpawnConfig,
        hook: bool,
        #[serde(default, with = "serde_bytes")]
        seed: Option<Vec<u8>>,
        /// The agent `hook` is for (MINOR 18); none is Claude.
        #[serde(default)]
        agent: Option<String>,
    },
    Attach {
        req: u64,
        id: u64,
        size: TermSize,
    },
    Detach {
        id: u64,
    },
    Input {
        id: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    Resize {
        id: u64,
        size: TermSize,
    },
    /// End the program and forget the session.
    Close {
        id: u64,
    },
    List {
        req: u64,
    },
    /// From now on send `SessionsChanged` whenever the list changes (and
    /// once now).
    Watch,
    /// Ask the UI to show session `id`; answered by `Revealed`.
    Reveal {
        req: u64,
        id: u64,
    },
    /// Watch session `id` beside whoever is attached, without taking it
    /// (MINOR 2). Answered by `Attached` (no token, no fd); output and
    /// markers follow as for an attach, until `Unview`.
    View {
        req: u64,
        id: u64,
    },
    Unview {
        id: u64,
    },
    /// Hand every session to a new daemon started from `exe` (MINOR 3).
    /// On success the daemon closes every connection and exits; on failure
    /// it answers `HandOffFailed` and goes on.
    HandOff {
        req: u64,
        exe: PathBuf,
    },
    /// How session `id`'s Claude conversation keeps its context window in
    /// bounds (see `tern_bridge::context`): past `limit` percent (0 for
    /// none) it hands off, then with `auto_switch` goes on in a fresh one
    /// (MINOR 5).
    ContextGuard {
        id: u64,
        limit: u8,
        auto_switch: bool,
    },
    /// Take session `id`: from a viewer, the PTY takes its size and the
    /// owner's typing is dropped until the owner takes it back; from the
    /// owner, that (MINOR 7).
    Drive {
        id: u64,
    },
    /// The user asks session `id`'s Claude for a handoff, to step away: it
    /// writes one and stops (MINOR 8).
    AskHandoff {
        id: u64,
    },
    /// Session `id`'s Claude goes on in a fresh conversation from the
    /// handoff at `path` (when known) (MINOR 8).
    ResumeHandoff {
        id: u64,
        path: Option<String>,
    },
    /// Session (or chat) `id`'s tab mutes (or unmutes) its notifications: the daemon
    /// doesn't post them while no UI is attached either (MINOR 9).
    Mute {
        id: u64,
        muted: bool,
    },
    /// The user saw session `id`'s finished turn: the daemon no longer
    /// reports it done, to a UI attaching later either (MINOR 20).
    Seen {
        id: u64,
    },
    /// Start `service` (a command an agent asked Tern to run, see
    /// `tern --mcp`) without attaching to it; answered by `ServiceStarted`
    /// or `Error` (MINOR 10).
    RunService {
        req: u64,
        cfg: SpawnConfig,
        service: ServiceSpec,
    },
    /// The last `lines` lines of session `id`'s screen and scrollback, as
    /// text; answered by `Text` or `NotFound` (MINOR 10).
    ReadText {
        req: u64,
        id: u64,
        lines: u32,
    },
    /// Start a chat (Claude Code run headless, its stdin and stdout JSON
    /// lines) and attach to it; answered by `ChatAttached` or `Error`
    /// (MINOR 12).
    SpawnChat {
        req: u64,
        spec: ChatSpec,
    },
    /// Attach to chat `id`: answered by `ChatAttached` (what it said so
    /// far) or `NotFound`, then its lines as they come (MINOR 12).
    AttachChat {
        req: u64,
        id: u64,
    },
    /// Write `line` (one JSON message) to chat `id`'s stdin.
    ChatInput {
        id: u64,
        line: String,
    },
    DetachChat {
        id: u64,
    },
    /// End chat `id`'s program and forget it.
    CloseChat {
        id: u64,
    },
    /// The chats it runs; answered by `Chats` (MINOR 13).
    ListChats {
        req: u64,
    },
    /// Watch chat `id` beside the UI attached to it, without taking it:
    /// answered by `ChatAttached` or `NotFound`, then its lines as they
    /// come, until `UnviewChat` (MINOR 22).
    ViewChat {
        req: u64,
        id: u64,
    },
    UnviewChat {
        id: u64,
    },
    /// From now on send `Notice` for every notification an agent's session
    /// or chat calls for, whether or not the daemon posts it (MINOR 22).
    WatchNotices,
    /// The UI wrote a new terminal palette: programs that asked for color
    /// scheme reports get one when its colors changed (MINOR 14).
    PaletteChanged,
    /// An agent (`tern --mcp`) asks the newest UI something: `request` is a
    /// JSON object (see tern-app's `agent_ui`). Answered by `UiAnswer`, or
    /// `Error` when no UI runs or it goes before answering (MINOR 14).
    AskUi {
        req: u64,
        request: String,
    },
    /// The UI's answer (a JSON object) to `UiAsk` `ask` (MINOR 14).
    UiAnswer {
        ask: u64,
        answer: String,
    },
}

/// A chat's program: run directly (a shell that runs Claude), its stdio piped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: std::collections::HashMap<String, String>,
    /// Claude's conversation, and the account it runs as: what a UI that
    /// finds the chat without a tab opens one with.
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub account: String,
    /// Where the daemon keeps the lines of MCP forms (an elicitation, its
    /// answer, taking it back), which Claude doesn't save: the UI's
    /// history of the chat reads them back.
    #[serde(default)]
    pub record: Option<PathBuf>,
    /// The agent it runs (an id of `tern_agent`); none is Claude.
    #[serde(default)]
    pub agent: Option<String>,
}

impl ChatSpec {
    /// The agent it runs.
    pub fn agent_id(&self) -> tern_agent::AgentId {
        chat_agent(self.agent.as_deref())
    }
}

/// A chat's agent: `agent`, or Claude when none was said (older builds).
fn chat_agent(agent: Option<&str>) -> tern_agent::AgentId {
    tern_agent::AgentId::new(agent.unwrap_or(tern_agent::CLAUDE))
}

/// A chat the daemon runs (`ListChats`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatInfo {
    pub id: u64,
    pub cwd: PathBuf,
    pub session: String,
    pub account: String,
    /// A UI holds it.
    pub attached: bool,
    pub exited: bool,
    /// Waiting for the user, running a turn, or neither.
    pub status: ActivityStatus,
    /// The first message the user sent.
    pub title: Option<String>,
    /// The agent it runs (see [`ChatSpec::agent`]).
    #[serde(default)]
    pub agent: Option<String>,
    /// The agent's process.
    #[serde(default)]
    pub pid: Option<u32>,
}

impl ChatInfo {
    /// The agent it runs.
    pub fn agent_id(&self) -> tern_agent::AgentId {
        chat_agent(self.agent.as_deref())
    }
}

/// A service: a command run for an agent, in a session of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceSpec {
    /// What the agent calls it (`web`, `api`, ...).
    pub name: String,
    /// The shell command it runs.
    pub command: String,
    /// The folder it runs in.
    pub cwd: PathBuf,
    /// The session whose program asked for it (its `TERN_SESSION_ID`).
    #[serde(default)]
    pub by: Option<u64>,
    /// When it started, in seconds since the Unix epoch (set by the daemon).
    #[serde(default)]
    pub started: u64,
}

/// Who has a session, as told to one connection: whose size the PTY takes
/// and whose typing goes to the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Controller {
    /// The connection told.
    You,
    /// The UI attached to it (or no one).
    Desktop,
    /// Another viewer.
    Viewer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerMsg {
    Hello {
        major: u32,
        minor: u32,
        app_version: String,
        pid: u32,
        /// [`paths::build_id`](crate::paths::build_id) (empty from a daemon
        /// older than it).
        #[serde(default)]
        build: String,
    },
    /// Reply to `Spawn` and `Attach`. When `fd` is set, the PTY's
    /// master fd came with the frame (for foreground-process queries only).
    /// `snapshot` is [`pack_snapshot`]'s output.
    Attached {
        req: u64,
        id: u64,
        token: Option<String>,
        pid: u32,
        fd: bool,
        #[serde(with = "serde_bytes")]
        snapshot: Vec<u8>,
    },
    NotFound {
        req: u64,
        id: u64,
    },
    Error {
        req: u64,
        message: String,
    },
    Output {
        id: u64,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    Marker {
        id: u64,
        marker: Marker,
    },
    /// An image session `id`'s program sent (kitty graphics), new or
    /// changed; also every image right after `Attached` (MINOR 6).
    Image {
        id: u64,
        image: ImageData,
    },
    /// Images of session `id` that went (deleted, replaced by none, evicted).
    ImagesGone {
        id: u64,
        images: Vec<u32>,
    },
    /// A Claude Code hook request for `token` (JSON body).
    Hook {
        token: String,
        #[serde(with = "serde_bytes")]
        body: Vec<u8>,
    },
    /// Another connection attached to `id`, or (also to a viewer) its
    /// output fell behind: attach or view again for a fresh snapshot.
    Detached {
        id: u64,
    },
    Sessions {
        req: u64,
        list: Vec<SessionInfo>,
    },
    /// The session list, for a `Watch`er.
    SessionsChanged {
        list: Vec<SessionInfo>,
    },
    /// Show session `id` (asked by an observer).
    Reveal {
        id: u64,
    },
    /// `delivered`: a UI got the `Reveal`.
    Revealed {
        req: u64,
        delivered: bool,
    },
    /// To a UI: an agent's `AskUi`; answer with `ClientMsg::UiAnswer` and
    /// this `ask`.
    UiAsk {
        ask: u64,
        request: String,
    },
    /// To who sent `AskUi` `req`: the UI's answer.
    UiAnswer {
        req: u64,
        answer: String,
    },
    /// Who has session `id` now: sent to its owner and viewers when that
    /// changes, and after `Attached` (MINOR 7).
    Control {
        id: u64,
        by: Controller,
    },
    /// The `HandOff` didn't happen; the daemon serves on.
    HandOffFailed {
        req: u64,
        message: String,
    },
    /// `RunService` started session `id` (MINOR 10).
    ServiceStarted {
        req: u64,
        id: u64,
        pid: u32,
    },
    /// Answer to `ReadText` (MINOR 10).
    Text {
        req: u64,
        id: u64,
        text: String,
    },
    /// What agent tab `id` does, from its hooks: sent to its owner when
    /// that changes, and after `Attached` (MINOR 11).
    AgentStatus {
        id: u64,
        status: Box<AgentStatus>,
    },
    /// Reply to `SpawnChat` and `AttachChat`: when the program started (ms
    /// since the Unix epoch), what it wrote so far (stream deltas of
    /// finished turns dropped) and the client lines that answered it, and
    /// how it ended if it did (MINOR 12).
    ChatAttached {
        req: u64,
        id: u64,
        pid: u32,
        started: u64,
        lines: Vec<String>,
        exited: Option<ChatExit>,
    },
    /// A line chat `id`'s program wrote.
    ChatLine {
        id: u64,
        line: String,
    },
    ChatExited {
        id: u64,
        exit: ChatExit,
    },
    /// Where chat `id`'s agent works, by its hooks: the folder it went to
    /// (only when another than before), and the files it wrote.
    ChatWork {
        id: u64,
        cwd: Option<PathBuf>,
        paths: Vec<PathBuf>,
    },
    /// Reply to `ListChats`.
    Chats {
        req: u64,
        list: Vec<ChatInfo>,
    },
    /// To a watcher: the chats, whenever they change (none at first)
    /// (MINOR 13).
    ChatsChanged {
        list: Vec<ChatInfo>,
    },
    /// To a client that sent `WatchNotices`: session or chat `id` calls for
    /// a notification (MINOR 22).
    Notice {
        id: u64,
        title: String,
        body: String,
    },
}

/// How a chat's program ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatExit {
    /// Its exit status (unknown for one a previous daemon started).
    pub code: Option<i32>,
    /// The last lines it wrote to stderr.
    pub stderr: String,
}

/// Between a daemon handing off its sessions and the one adopting them. The
/// old daemon sends `Begin`, a `Session` for each, waits for `Restored`,
/// sends `Commit` and waits for `Committed`. Fields are added with defaults;
/// `version` says which an old daemon knew.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HandoffMsg {
    /// Comes with the daemon's lock fd, then its hook listener's fd when
    /// `hook_port` is set.
    Begin {
        version: u32,
        major: u32,
        app_version: String,
        /// Where the Claude settings files of its sessions are.
        run_dir: PathBuf,
        hook_port: Option<u16>,
        sessions: u32,
        /// `Chat`s after the sessions (handoff 5).
        #[serde(default)]
        chats: u32,
    },
    /// Comes with the PTY master fd when `fd` is set (the program runs).
    Session(Box<HandedSession>),
    /// Comes with the program's stdin, stdout and stderr fds while it runs
    /// (handoff 5).
    Chat(Box<HandedChat>),
    Restored,
    Commit,
    Committed,
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandedSession {
    pub id: u64,
    pub pid: u32,
    pub fd: bool,
    /// The program's end, if it ended (`Some(None)`: code unknown).
    pub exited: Option<Option<i32>>,
    pub size: TermSize,
    pub scrollback: usize,
    pub title: Option<String>,
    pub status: ActivityStatus,
    pub token: Option<String>,
    pub claude_session: Option<String>,
    /// Hook bodies that came while no one was attached.
    pub hooks: Vec<serde_bytes::ByteBuf>,
    /// Input not written to the program yet.
    #[serde(with = "serde_bytes")]
    pub writes: Vec<u8>,
    /// The program asked for color scheme reports.
    pub scheme_reports: bool,
    /// [`pack_snapshot`]'s output.
    #[serde(with = "serde_bytes")]
    pub snapshot: Vec<u8>,
    /// Kitty graphics images its programs sent (handoff 2).
    #[serde(default)]
    pub images: Vec<HandedImage>,
    /// The service it runs (handoff 3).
    #[serde(default)]
    pub service: Option<ServiceSpec>,
    /// Its Claude's hook state (handoff 4).
    #[serde(default)]
    pub claude: Option<ClaudeTracker>,
    /// The agent its hooks are for (none: Claude, from older daemons).
    #[serde(default)]
    pub agent: Option<String>,
    /// Its Codex's hook state (a daemon older than MINOR 18 starts without it).
    #[serde(default)]
    pub codex: Option<CodexTracker>,
    /// Its OpenCode's event state (a daemon older than MINOR 19 starts without it).
    #[serde(default)]
    pub opencode: Option<OpenCodeTracker>,
}

/// A chat, as handed to the new daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandedChat {
    pub id: u64,
    pub pid: u32,
    pub started: u64,
    pub title: Option<String>,
    pub lines: Vec<String>,
    /// The start of a line not yet ended.
    #[serde(with = "serde_bytes")]
    pub partial: Vec<u8>,
    pub stderr: String,
    pub exited: Option<ChatExit>,
    #[serde(default)]
    pub cwd: PathBuf,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub record: Option<PathBuf>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
}

impl HandedChat {
    /// The agent it runs.
    pub fn agent_id(&self) -> tern_agent::AgentId {
        chat_agent(self.agent.as_deref())
    }
}

impl SessionInfo {
    /// Session `id`, started for `agent` and in its conversation `session`:
    /// with the fields older clients read filled too.
    pub fn with_agent(id: u64, agent: Option<&str>, session: Option<String>) -> Self {
        let claude = agent == Some(tern_agent::CLAUDE);
        Self {
            id,
            claude,
            claude_session: session.clone().filter(|_| claude),
            agent: agent.map(str::to_owned),
            agent_session: session,
            ..Default::default()
        }
    }

    /// The agent it was started for; from an older daemon, which tells only
    /// whether it is a Claude tab.
    pub fn agent_id(&self) -> Option<tern_agent::AgentId> {
        match &self.agent {
            Some(a) => Some(tern_agent::AgentId::new(a)),
            None => self.claude.then(|| tern_agent::AgentId::new(tern_agent::CLAUDE)),
        }
    }

    /// Its agent's conversation (see [`Self::agent_id`]).
    pub fn agent_session_id(&self) -> Option<&str> {
        self.agent_session.as_deref().or(self.claude_session.as_deref())
    }
}

/// An image a session holds, as handed to the new daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandedImage {
    pub image: u32,
    /// The number (`I=`) it goes by.
    pub number: Option<u32>,
    pub width: u32,
    pub height: u32,
    /// Virtual placements: `(placement id, cols, rows)`.
    pub placements: Vec<(u32, u32, u32)>,
    /// [`pack_pixels`]'s output.
    #[serde(with = "serde_bytes")]
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: u64,
    pub pid: u32,
    pub exited: bool,
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    #[serde(default)]
    pub status: ActivityStatus,
    /// Some UI connection shows it.
    #[serde(default)]
    pub attached: bool,
    /// The first foreground program (for a label when there is no title).
    #[serde(default)]
    pub program: Option<String>,
    /// Spawned with a hook token (a Claude tab): for clients before MINOR
    /// 16, which don't read `agent`. Read [`Self::agent_id`] instead.
    #[serde(default)]
    pub claude: bool,
    /// `session_id` of its latest Claude hook event: for clients before
    /// MINOR 16. Read [`Self::agent_session_id`] instead.
    #[serde(default)]
    pub claude_session: Option<String>,
    /// The agent it was started for (an id of `tern_agent`), MINOR 16.
    #[serde(default)]
    pub agent: Option<String>,
    /// Its agent's conversation, from its latest hook event (MINOR 16).
    #[serde(default)]
    pub agent_session: Option<String>,
    /// The service it runs (MINOR 10).
    #[serde(default)]
    pub service: Option<ServiceSpec>,
    /// Its program's exit status, once it ended with one (MINOR 10).
    #[serde(default)]
    pub exit_code: Option<i32>,
}

/// An image as the client needs it to draw placeholder cells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageData {
    pub image: u32,
    /// Changes when the pixels do.
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// Virtual placements: `(placement id, cols, rows)`.
    pub placements: Vec<(u32, u32, u32)>,
    /// RGBA pixels, LZ4-compressed ([`pack_pixels`]); `None` when only the
    /// placements changed.
    #[serde(with = "serde_bytes")]
    pub pixels: Option<Vec<u8>>,
}

pub fn pack_pixels(rgba: &[u8]) -> Vec<u8> {
    lz4_flex::compress_prepend_size(rgba)
}

pub fn unpack_pixels(bytes: &[u8]) -> io::Result<Vec<u8>> {
    lz4_flex::decompress_size_prepended(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// A snapshot as sent: positional msgpack (cells are most of it; field names
/// would double it), LZ4-compressed. Its layout changes only with `MAJOR`.
pub fn pack_snapshot(snap: &Snapshot) -> io::Result<Vec<u8>> {
    let raw = rmp_serde::to_vec(snap).map_err(io::Error::other)?;
    Ok(lz4_flex::compress_prepend_size(&raw))
}

pub fn unpack_snapshot(bytes: &[u8]) -> io::Result<Snapshot> {
    let raw = lz4_flex::decompress_size_prepended(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    rmp_serde::from_slice(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn encode(msg: &impl Serialize) -> io::Result<Vec<u8>> {
    // The length goes in front once the body is written after it.
    let mut out = vec![0u8; 4];
    rmp_serde::encode::write_named(&mut out, msg).map_err(io::Error::other)?;
    let len = u32::try_from(out.len() - 4).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    out[..4].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}

pub fn write_frame(w: &mut impl Write, msg: &impl Serialize) -> io::Result<()> {
    w.write_all(&encode(msg)?)
}

/// Write `msg` with `fd` attached (SCM_RIGHTS) to its first bytes.
#[cfg(unix)]
pub fn write_frame_with_fd(sock: &UnixStream, msg: &impl Serialize, fd: &impl AsRawFd) -> io::Result<()> {
    let frame = encode(msg)?;
    let n = fdpass::send_with_fd(sock, &frame, fd.as_raw_fd())?;
    (&*sock).write_all(&frame[n..])
}

/// Write `msg` with `fds` attached (SCM_RIGHTS) to its first bytes.
#[cfg(unix)]
pub fn write_frame_with_fds(sock: &UnixStream, msg: &impl Serialize, fds: &[std::os::fd::RawFd]) -> io::Result<()> {
    let frame = encode(msg)?;
    let n = fdpass::send_with_fds(sock, &frame, fds)?;
    (&*sock).write_all(&frame[n..])
}

/// Decode one message; `Ok(None)` for a kind this build doesn't know.
fn decode<T: DeserializeOwned>(body: &[u8]) -> io::Result<Option<T>> {
    match rmp_serde::from_slice(body) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.to_string().contains("unknown variant") => {
            log::debug!("skipping unknown message: {e}");
            Ok(None)
        },
        Err(e) => Err(io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}

/// How much one read of the socket takes at most.
const READ_CHUNK: usize = 64 << 10;

/// Reads frames, and the fds that come with them (not on Windows), from a
/// Unix socket.
pub struct FrameReader {
    sock: UnixStream,
    /// Bytes read; those before `start` are decoded already.
    buf: Vec<u8>,
    start: usize,
    #[cfg(unix)]
    fds: VecDeque<OwnedFd>,
    max: usize,
}

impl FrameReader {
    pub fn new(sock: UnixStream, max: usize) -> Self {
        Self {
            sock,
            buf: Vec::with_capacity(READ_CHUNK),
            start: 0,
            #[cfg(unix)]
            fds: VecDeque::new(),
            max,
        }
    }

    /// The socket it reads.
    pub fn get_ref(&self) -> &UnixStream {
        &self.sock
    }

    /// Whether a whole frame is in already: [`Self::read`] won't wait.
    pub fn has_frame(&self) -> bool {
        let pending = &self.buf[self.start..];
        pending.len() >= 4 && pending.len() >= 4 + u32::from_le_bytes(pending[..4].try_into().unwrap()) as usize
    }

    /// The next message; `Ok(None)` at end of stream. Unknown kinds are
    /// skipped.
    pub fn read<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        loop {
            let pending = &self.buf[self.start..];
            if pending.len() >= 4 {
                let len = u32::from_le_bytes(pending[..4].try_into().unwrap()) as usize;
                if len > self.max {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes")));
                }
                if pending.len() >= 4 + len {
                    let msg = decode(&pending[4..4 + len]);
                    self.start += 4 + len;
                    match msg? {
                        Some(m) => return Ok(Some(m)),
                        None => continue,
                    }
                }
            }
            // Only the undecoded rest moves to the front, once per read.
            self.buf.drain(..self.start);
            self.start = 0;
            // A big frame (a snapshot, a paste) is in once: don't hold its
            // room for the life of the connection.
            if self.buf.capacity() > 16 * READ_CHUNK && self.buf.len() < READ_CHUNK {
                self.buf.shrink_to(2 * READ_CHUNK);
            }
            let filled = self.buf.len();
            self.buf.resize(filled + READ_CHUNK, 0);
            let read = {
                let chunk = &mut self.buf[filled..];
                #[cfg(unix)]
                let n = fdpass::recv_with_fds(&self.sock, chunk, &mut self.fds);
                #[cfg(windows)]
                let n = loop {
                    match (&self.sock).read(chunk) {
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        r => break r,
                    }
                };
                n
            };
            self.buf.truncate(filled + *read.as_ref().unwrap_or(&0));
            let n = read?;
            if n == 0 {
                return if self.buf.is_empty() { Ok(None) } else { Err(io::ErrorKind::UnexpectedEof.into()) };
            }
        }
    }

    /// The oldest fd received and not taken yet.
    #[cfg(unix)]
    pub fn take_fd(&mut self) -> Option<OwnedFd> {
        self.fds.pop_front()
    }
}

/// Reads plain frames from any reader (tests, and peers that pass no fds).
pub fn read_frame<T: DeserializeOwned>(r: &mut impl Read, max: usize) -> io::Result<Option<T>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes")));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    decode(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Cursor;

    const SIZE: TermSize = TermSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };

    fn cfg() -> SpawnConfig {
        SpawnConfig {
            program: Some("/bin/sh".into()),
            args: vec!["-c".into(), "echo hi".into()],
            cwd: Some("/tmp".into()),
            env: HashMap::from([("A".into(), "b".into())]),
            size: SIZE,
            scrollback: 1000,
        }
    }

    #[test]
    fn client_messages_round_trip() {
        let msgs = vec![
            ClientMsg::Hello { major: MAJOR, minor: MINOR, app_version: "0.1.2".into(), role: Role::Ui },
            ClientMsg::Spawn { req: 1, cfg: cfg(), hook: true, seed: None, agent: None },
            ClientMsg::Spawn { req: 5, cfg: cfg(), hook: false, seed: Some(vec![1, 2, 3]), agent: Some("codex".into()) },
            ClientMsg::HandOff { req: 6, exe: "/usr/bin/tern".into() },
            ClientMsg::Attach { req: 2, id: 7, size: SIZE },
            ClientMsg::Detach { id: 7 },
            ClientMsg::Input { id: 7, bytes: b"ls\r".to_vec() },
            ClientMsg::Resize { id: 7, size: SIZE },
            ClientMsg::Close { id: 7 },
            ClientMsg::List { req: 4 },
            ClientMsg::AskHandoff { id: 7 },
            ClientMsg::ResumeHandoff { id: 7, path: Some("docs/h.md".into()) },
        ];
        let mut buf = vec![];
        for m in &msgs {
            write_frame(&mut buf, m).unwrap();
        }
        let mut r = Cursor::new(buf);
        for m in &msgs {
            assert_eq!(&read_frame::<ClientMsg>(&mut r, MAX_CLIENT_FRAME).unwrap().unwrap(), m);
        }
    }

    #[test]
    fn a_spawn_from_before_agents_is_claudes() {
        #[derive(Serialize)]
        enum Old {
            Spawn {
                req: u64,
                cfg: SpawnConfig,
                hook: bool,
                #[serde(with = "serde_bytes")]
                seed: Option<Vec<u8>>,
            },
        }
        let mut buf = vec![];
        write_frame(&mut buf, &Old::Spawn { req: 1, cfg: cfg(), hook: true, seed: None }).unwrap();
        let got = read_frame::<ClientMsg>(&mut Cursor::new(buf), MAX_CLIENT_FRAME).unwrap().unwrap();
        assert!(matches!(got, ClientMsg::Spawn { hook: true, agent: None, .. }), "{got:?}");
    }

    #[test]
    fn server_messages_round_trip() {
        let mut buf = vec![];
        write_frame(&mut buf, &ServerMsg::Marker { id: 1, marker: Marker::Resized(SIZE) }).unwrap();
        write_frame(&mut buf, &ServerMsg::Output { id: 1, bytes: b"\x1b[1mhi".to_vec() }).unwrap();
        let mut r = Cursor::new(buf);
        assert!(
            matches!(read_frame(&mut r, MAX_SERVER_FRAME).unwrap(), Some(ServerMsg::Marker { id: 1, marker: Marker::Resized(s) }) if s == SIZE)
        );
        assert!(matches!(read_frame(&mut r, MAX_SERVER_FRAME).unwrap(), Some(ServerMsg::Output { bytes, .. }) if bytes == b"\x1b[1mhi"));
    }

    #[test]
    fn bytes_travel_as_bin() {
        // Box drawing: every byte is >= 0x80, which as an array of numbers
        // took two bytes each.
        let bytes = "─".repeat(1000).into_bytes();
        let frame = encode(&ServerMsg::Output { id: 1, bytes: bytes.clone() }).unwrap();
        assert!(frame.len() < bytes.len() + 64, "{} bytes for {}", frame.len(), bytes.len());
        let back = read_frame::<ServerMsg>(&mut Cursor::new(frame), MAX_SERVER_FRAME).unwrap();
        assert!(matches!(back, Some(ServerMsg::Output { bytes: b, .. }) if b == bytes));
    }

    #[test]
    fn many_frames_in_one_read() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut all = vec![];
        for i in 0..500u64 {
            all.extend(encode(&ServerMsg::Output { id: i, bytes: vec![b'x'; (i % 300) as usize] }).unwrap());
        }
        // Then one frame split across writes.
        let big = encode(&ServerMsg::Output { id: 999, bytes: vec![7; 3 * READ_CHUNK] }).unwrap();
        let writer = std::thread::spawn(move || {
            (&a).write_all(&all).unwrap();
            for part in big.chunks(1000) {
                (&a).write_all(part).unwrap();
            }
        });
        let mut r = FrameReader::new(b, MAX_SERVER_FRAME);
        for i in 0..500u64 {
            let Some(ServerMsg::Output { id, bytes }) = r.read().unwrap() else { panic!("frame {i}") };
            assert_eq!((id, bytes.len()), (i, (i % 300) as usize));
        }
        let Some(ServerMsg::Output { id, bytes }) = r.read().unwrap() else { panic!("big frame") };
        assert_eq!((id, bytes.len()), (999, 3 * READ_CHUNK));
        writer.join().unwrap();
    }

    #[test]
    fn snapshot_packs_small() {
        use tern_term::vt::event::VoidListener;
        use tern_term::vt::grid::Dimensions;
        use tern_term::vt::term::{Config, Term};
        use tern_term::vt::vte::ansi::{Processor, StdSyncHandler};
        let mut t = Term::new(Config { scrolling_history: 2000, ..Config::default() }, &SIZE, VoidListener);
        let mut p = Processor::<StdSyncHandler>::new();
        for i in 0..2000 {
            p.advance(&mut t, format!("\x1b[3{}mline {i}\r\n", i % 8).as_bytes());
        }
        let snap = tern_term::snapshot::capture(&mut t, SIZE, Some("t".into()), Default::default());
        let packed = pack_snapshot(&snap).unwrap();
        assert!(packed.len() < 1 << 20, "{} bytes", packed.len());
        let back = unpack_snapshot(&packed).unwrap();
        assert_eq!(back.title.as_deref(), Some("t"));
        assert_eq!(back.grid.grid.history_size(), snap.grid.grid.history_size());
        assert!(unpack_snapshot(b"garbage").is_err());
    }

    #[test]
    fn oversize_frame_is_refused() {
        let mut buf = vec![];
        write_frame(&mut buf, &ClientMsg::Input { id: 1, bytes: vec![0; 2000] }).unwrap();
        let err = read_frame::<ClientMsg>(&mut Cursor::new(buf), 1000).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn unknown_kind_is_skipped() {
        #[derive(Serialize)]
        enum Future {
            Teleport { to: u32 },
        }
        let (a, b) = UnixStream::pair().unwrap();
        write_frame(&mut &a, &Future::Teleport { to: 1 }).unwrap();
        write_frame(&mut &a, &ClientMsg::Close { id: 9 }).unwrap();
        let mut r = FrameReader::new(b, MAX_CLIENT_FRAME);
        assert_eq!(r.read::<ClientMsg>().unwrap(), Some(ClientMsg::Close { id: 9 }));
        drop(a);
        assert_eq!(r.read::<ClientMsg>().unwrap(), None);
    }

    #[test]
    #[cfg(unix)]
    fn fd_travels_with_its_frame() {
        let (a, b) = UnixStream::pair().unwrap();
        let (pipe_r, pipe_w) = std::io::pipe().unwrap();
        write_frame(&mut &a, &ClientMsg::List { req: 1 }).unwrap();
        write_frame_with_fd(&a, &ClientMsg::Close { id: 2 }, &pipe_w).unwrap();
        drop(pipe_w);
        let mut r = FrameReader::new(b, MAX_CLIENT_FRAME);
        assert_eq!(r.read::<ClientMsg>().unwrap(), Some(ClientMsg::List { req: 1 }));
        assert_eq!(r.read::<ClientMsg>().unwrap(), Some(ClientMsg::Close { id: 2 }));
        let fd = r.take_fd().expect("fd");
        let mut w = std::fs::File::from(fd);
        w.write_all(b"through").unwrap();
        drop(w);
        let mut got = String::new();
        let mut pipe_r = pipe_r;
        pipe_r.read_to_string(&mut got).unwrap();
        assert_eq!(got, "through");
    }

    #[test]
    fn minor_1_and_2_messages_round_trip() {
        let msgs = vec![
            ClientMsg::Hello { major: MAJOR, minor: MINOR, app_version: "0.1.2".into(), role: Role::Observer },
            ClientMsg::Watch,
            ClientMsg::Reveal { req: 3, id: 9 },
            ClientMsg::View { req: 4, id: 9 },
            ClientMsg::Unview { id: 9 },
        ];
        let mut buf = vec![];
        for m in &msgs {
            write_frame(&mut buf, m).unwrap();
        }
        let mut r = Cursor::new(buf);
        for m in &msgs {
            assert_eq!(&read_frame::<ClientMsg>(&mut r, MAX_CLIENT_FRAME).unwrap().unwrap(), m);
        }
        let info = SessionInfo {
            id: 1,
            status: ActivityStatus::Blocked,
            attached: true,
            claude: true,
            claude_session: Some("s".into()),
            ..Default::default()
        };
        let mut buf = vec![];
        write_frame(&mut buf, &ServerMsg::SessionsChanged { list: vec![info.clone()] }).unwrap();
        write_frame(&mut buf, &ServerMsg::Revealed { req: 3, delivered: true }).unwrap();
        let mut r = Cursor::new(buf);
        assert!(matches!(read_frame(&mut r, MAX_SERVER_FRAME).unwrap(), Some(ServerMsg::SessionsChanged { list }) if list == vec![info]));
        assert!(matches!(read_frame(&mut r, MAX_SERVER_FRAME).unwrap(), Some(ServerMsg::Revealed { req: 3, delivered: true })));
    }

    /// `SessionInfo` as a daemon before MINOR 16 sent and parsed it.
    #[derive(Serialize, Deserialize, Debug, Default)]
    struct SessionInfo15 {
        id: u64,
        pid: u32,
        exited: bool,
        cwd: Option<PathBuf>,
        title: Option<String>,
        claude: bool,
        claude_session: Option<String>,
    }

    fn reencode<T: Serialize, U: serde::de::DeserializeOwned>(v: &T) -> U {
        let mut buf = vec![];
        write_frame(&mut buf, v).unwrap();
        read_frame::<U>(&mut Cursor::new(buf), MAX_SERVER_FRAME).unwrap().unwrap()
    }

    #[test]
    fn old_daemon_session_reads_as_claude() {
        let old = SessionInfo15 { id: 1, claude: true, claude_session: Some("s".into()), ..Default::default() };
        let info: SessionInfo = reencode(&old);
        assert_eq!(info.agent_id().map(|a| a.to_string()).as_deref(), Some("claude"));
        assert_eq!(info.agent_session_id(), Some("s"));
        let shell: SessionInfo = reencode(&SessionInfo15 { id: 2, ..Default::default() });
        assert_eq!(shell.agent_id(), None);
    }

    #[test]
    fn new_daemon_session_still_tells_old_clients_claude() {
        let info = SessionInfo::with_agent(3, Some("claude"), Some("s".into()));
        let old: SessionInfo15 = reencode(&info);
        assert!(old.claude);
        assert_eq!(old.claude_session.as_deref(), Some("s"));
    }

    /// `ChatInfo` as a daemon before MINOR 17 sent it.
    #[derive(Serialize, Deserialize, Debug, Default)]
    struct ChatInfo16 {
        id: u64,
        cwd: PathBuf,
        session: String,
        account: String,
        attached: bool,
        exited: bool,
        status: ActivityStatus,
        title: Option<String>,
    }

    #[test]
    fn an_old_daemons_chat_is_claudes() {
        let info: ChatInfo = reencode(&ChatInfo16 { id: 1, ..Default::default() });
        assert_eq!(info.agent_id().as_str(), "claude");
        let codex = ChatInfo { id: 2, agent: Some("codex".into()), ..Default::default() };
        assert_eq!(reencode::<_, ChatInfo>(&codex).agent_id().as_str(), "codex");
    }

    #[test]
    fn an_opencode_lane_is_handed_over() {
        use serde::{Deserialize, Serialize};
        #[derive(Serialize, Deserialize)]
        struct Old {
            codex: Option<CodexTracker>,
        }
        #[derive(Serialize, Deserialize)]
        struct New {
            codex: Option<CodexTracker>,
            #[serde(default)]
            opencode: Option<OpenCodeTracker>,
        }
        let new = New { codex: None, opencode: Some(OpenCodeTracker::default()) };
        assert!(reencode::<_, New>(&new).opencode.is_some());
        assert!(reencode::<_, New>(&Old { codex: None }).opencode.is_none());
    }

    #[test]
    fn a_codex_session_is_not_claude() {
        let info = SessionInfo::with_agent(4, Some("codex"), None);
        assert!(!info.claude);
        assert_eq!(info.agent_id().map(|a| a.to_string()).as_deref(), Some("codex"));
    }

    /// What a MINOR 0 peer sent and parsed.
    mod v0 {
        use serde::{Deserialize, Serialize};
        use std::path::PathBuf;
        #[derive(Serialize)]
        pub enum ClientMsg {
            Hello { major: u32, minor: u32, app_version: String },
        }
        #[derive(Serialize, Deserialize, Debug)]
        pub struct SessionInfo {
            pub id: u64,
            pub pid: u32,
            pub exited: bool,
            pub cwd: Option<PathBuf>,
            pub title: Option<String>,
        }
        #[derive(Deserialize, Debug)]
        pub enum ServerMsg {
            Sessions { req: u64, list: Vec<SessionInfo> },
        }
        /// `ServerMsg::Sessions` as a MINOR 0 daemon encoded it.
        #[derive(Serialize)]
        pub enum ServerMsgOut {
            Sessions { req: u64, list: Vec<SessionInfo> },
        }
    }

    #[test]
    fn minor_0_peers_still_talk() {
        // An old UI's Hello reads as a UI.
        let mut buf = vec![];
        write_frame(&mut buf, &v0::ClientMsg::Hello { major: 1, minor: 0, app_version: "0.1.1".into() }).unwrap();
        let got = read_frame::<ClientMsg>(&mut Cursor::new(buf), MAX_CLIENT_FRAME).unwrap().unwrap();
        assert!(matches!(got, ClientMsg::Hello { role: Role::Ui, .. }));
        // An old daemon's list reads with defaults.
        let mut buf = vec![];
        let old = v0::SessionInfo { id: 4, pid: 5, exited: false, cwd: None, title: Some("t".into()) };
        write_frame(&mut buf, &v0::ServerMsgOut::Sessions { req: 1, list: vec![old] }).unwrap();
        let got = read_frame::<ServerMsg>(&mut Cursor::new(buf), MAX_SERVER_FRAME).unwrap().unwrap();
        let ServerMsg::Sessions { list, .. } = got else { panic!("{got:?}") };
        assert_eq!(list[0].id, 4);
        assert_eq!(list[0].status, ActivityStatus::None);
        assert!(!list[0].claude);
        // A new list reads on an old peer (extra fields ignored).
        let mut buf = vec![];
        write_frame(&mut buf, &ServerMsg::Sessions { req: 2, list: vec![SessionInfo { id: 6, claude: true, ..Default::default() }] })
            .unwrap();
        let got = read_frame::<v0::ServerMsg>(&mut Cursor::new(buf), MAX_SERVER_FRAME).unwrap().unwrap();
        let v0::ServerMsg::Sessions { list, .. } = got;
        assert_eq!(list[0].id, 6);
        // New kinds are skipped by an old peer.
        let (a, b) = UnixStream::pair().unwrap();
        write_frame(&mut &a, &ServerMsg::Reveal { id: 1 }).unwrap();
        write_frame(&mut &a, &ServerMsg::Sessions { req: 3, list: vec![] }).unwrap();
        let mut r = FrameReader::new(b, MAX_SERVER_FRAME);
        assert!(matches!(r.read::<v0::ServerMsg>().unwrap(), Some(v0::ServerMsg::Sessions { req: 3, .. })));
    }
}
