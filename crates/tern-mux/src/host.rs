//! One program in the daemon: its PTY, the terminal that parses its output,
//! and the thread that drives both.
//!
//! The thread reads from the PTY, parses under the terminal lock and hands
//! the same bytes to the attached client before unlocking. Attaching takes
//! that lock to capture the snapshot and set the subscriber, so the client
//! gets every byte after its snapshot exactly once. Resizes, the end of a
//! synchronized update and the exit are sent the same way, as markers.
//! (alacritty's own event loop reads before it locks, so it can't do this.)
//! Viewers (remote browsers) get the same stream; they never own the session.
//!
//! For a handoff the thread can be paused: it hands back its driver, which
//! is resumed (the handoff failed) or forgotten (the new daemon took the
//! PTY; dropping alacritty's `Pty` would end the program). The new daemon
//! drives an adopted PTY: not its child, so it polls for the program's end.

use std::borrow::Cow;
use std::collections::VecDeque;
#[cfg(unix)]
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroUsize;
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use polling::{Event as PollEvent, Events, PollMode, Poller};
use tern_term::agent_lane::AgentLane;
use tern_term::agent_status::{AgentStatus, TurnState};
use tern_term::mirror::Marker;
use tern_term::osc::{OscScanner, OscSignal, PROGRAM_STATUS_PROBE_REPLY, color_scheme_report, version_report};
use tern_term::palette::{Palette, PaletteFile};
use tern_term::snapshot::{self, Snapshot};
use tern_term::status::{ActivityStatus, next_status};
use tern_term::vt::event::{Event, EventListener, OnResize, WindowSize};
use tern_term::vt::sync::FairMutex;
use tern_term::vt::term::{Config, Osc52, Term};
#[cfg(unix)]
use tern_term::vt::tty::EventedReadWrite;
use tern_term::vt::tty::{self, ChildEvent, EventedPty, Options, Shell};
#[cfg(windows)]
use tern_term::vt::tty::{PTY_CHILD_EVENT_TOKEN, PTY_READ_WRITE_TOKEN};
use tern_term::vt::vte::ansi::{Processor, Rgb, StdSyncHandler};
use tern_term::{SpawnConfig, TermSize};

use crate::Locked;
use crate::proto::{ServerMsg, SessionInfo};

/// alacritty's poll keys for the PTY and its child-exit pipe: crate-private
/// on Unix, public (and other values) on Windows.
#[cfg(unix)]
const PTY_READ_WRITE_TOKEN: usize = 0;
#[cfg(unix)]
const PTY_CHILD_EVENT_TOKEN: usize = 1;
/// What is read before it is parsed and sent on as one message.
const READ_BUFFER: usize = 256 << 10;
/// The most bytes parsed in one go under the lock before letting an attach in.
const MAX_LOCKED_READ: usize = 1 << 20;
const PROBE_REPLY_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// How long the rows+1 size of an attach "jiggle" lasts.
const JIGGLE: Duration = Duration::from_millis(50);
/// How long a closed program has to exit after SIGHUP (on Windows, after
/// its pseudoconsole is closed) before it is killed.
const KILL_GRACE: Duration = Duration::from_secs(3);
/// How often Claude Code's session file is read while a turn it called
/// done is held as working (its session file still says busy).
const CLAUDE_CHECK: Duration = Duration::from_secs(1);
/// How often an adopted program (not our child) is checked for its end.
const EXIT_POLL: Duration = Duration::from_millis(500);
/// How long a pause waits for the driver to stop.
#[cfg(unix)]
const PAUSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Where an attached client gets its bytes. Called with the terminal locked:
/// must not block (queue and return).
pub trait Subscriber: Send + Sync {
    fn output(&self, id: u64, bytes: &[u8]);
    fn marker(&self, id: u64, marker: &Marker);
    /// An image changed or went (`ServerMsg::Image` / `ImagesGone`).
    fn images(&self, _id: u64, _msg: &ServerMsg) {}
}

/// What the daemon wants to know about a program, attached or not.
pub trait Observer: Send + Sync {
    fn status(&self, id: u64, old: ActivityStatus, new: ActivityStatus);
    fn notify(&self, id: u64, title: Option<String>, body: String);
    fn exited(&self, id: u64, code: Option<i32>);
    /// A Claude tab's status from its hooks changed.
    fn agent_status(&self, _id: u64, _status: &AgentStatus) {}
    /// A Claude tab's main agent ended its turn while child work keeps the
    /// tab working: the turn is finished, once (its later drain to done is
    /// not news).
    fn turn_finished(&self, _id: u64) {}
}

/// Milliseconds since the Unix epoch: a hook lane's clock.
fn epoch_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// When `ms` (epoch milliseconds) is, as an instant.
fn instant_at(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms.saturating_sub(epoch_ms()))
}

/// An agent tab's hooks and what they told (see
/// [`tern_term::agent_lane`]).
#[derive(Default)]
struct AgentHooks {
    /// None until its first hook came (or a daemon handed it over).
    lane: Option<AgentLane>,
    status: Option<AgentStatus>,
    /// The turn end last told as finished.
    announced: Option<u64>,
    /// The user has seen its last turn end (see [`Host::seen`]): its Done
    /// is no longer news, until a turn starts.
    seen: bool,
    /// A hook came since its session file was last read.
    hooked: bool,
    /// Reads of its session file in a row that found it at its prompt while
    /// the main agent was in a turn.
    idle_reads: u8,
    /// When to read its session file again, while the main agent is in a turn.
    next_read: Option<Instant>,
}

impl AgentHooks {
    /// A hook came.
    fn knows(&self) -> bool {
        self.lane.as_ref().is_some_and(AgentLane::knows)
    }

    fn main_agent_busy(&self) -> bool {
        self.lane.as_ref().is_some_and(AgentLane::main_agent_busy)
    }

    fn asking(&self) -> bool {
        self.lane.as_ref().is_some_and(AgentLane::asking)
    }

    /// Claude Code also tells its state in a file per process, which a
    /// Claude lane reads to notice what no hook says.
    fn reads_session_file(&self) -> bool {
        matches!(self.lane, Some(AgentLane::Claude(_)))
    }

    /// Take `st` as the tab's status: `status` is set and `observer` told,
    /// announcing a turn that ended while child work goes on once, and not
    /// again when that work drains.
    fn apply(&mut self, id: u64, st: AgentStatus, status: &Mutex<ActivityStatus>, observer: &dyn Observer) {
        if st.held_open()
            && let Some(at) = st.turn_completed_at
            && self.announced != Some(at)
        {
            self.announced = Some(at);
            observer.turn_finished(id);
        }
        let new = match st.state {
            TurnState::Working => ActivityStatus::Working,
            TurnState::Waiting => ActivityStatus::Blocked,
            // Started, resumed, cleared: no turn finished.
            TurnState::Done if st.session_boundary => ActivityStatus::None,
            TurnState::Done => ActivityStatus::Done,
        };
        // A turn the user has seen stays seen; the next one is news.
        self.seen &= new != ActivityStatus::Working && new != ActivityStatus::Blocked;
        let new = if new == ActivityStatus::Done && self.seen { ActivityStatus::None } else { new };
        let told = new == ActivityStatus::Done && st.turn_completed_at.is_some() && st.turn_completed_at == self.announced;
        let old = std::mem::replace(&mut *status.lock().unwrap(), new);
        if old != new && !told {
            observer.status(id, old, new);
        }
        if self.status.as_ref() != Some(&st) {
            observer.agent_status(id, &st);
            self.status = Some(st);
        }
    }
}

/// A driver not running yet (an adopted PTY), or stopped for a handoff.
pub type ParkedDriver = Box<dyn Paused>;

/// A driver stopped for a handoff, its PTY still open.
pub trait Paused: Send {
    /// Input it had not written yet.
    fn writes(&self) -> Vec<u8>;
    /// The program asked for color scheme reports.
    fn scheme_reports(&self) -> bool;
    /// Drive the PTY again.
    fn resume(self: Box<Self>);
    /// Let go without ending the program (another daemon drives it now).
    fn forget(self: Box<Self>);
}

enum Msg {
    Input(Cow<'static, [u8]>),
    Resize(TermSize),
    Jiggle(TermSize),
    Shutdown,
    /// The UI wrote a new palette.
    Palette,
    /// Stop and send the driver back (see [`Host::pause`]).
    #[cfg(unix)]
    Pause(Sender<Box<dyn Paused>>),
}

struct Shared {
    tx: Mutex<Sender<Msg>>,
    poller: Arc<Poller>,
    size: Mutex<TermSize>,
    title: Mutex<Option<String>>,
    status: Mutex<ActivityStatus>,
    /// Its agent's hooks, for an agent tab (once one came).
    hooks: Mutex<AgentHooks>,
    exited: Mutex<Option<Option<i32>>>,
    subscriber: Mutex<Option<Arc<dyn Subscriber>>>,
    /// Watch alongside the subscriber, without owning the session.
    viewers: Mutex<Vec<Arc<dyn Subscriber>>>,
    /// Images its programs sent (kitty graphics).
    #[cfg(unix)]
    images: crate::images::ImageSync,
}

impl Shared {
    fn new(tx: Sender<Msg>, poller: Arc<Poller>, size: TermSize) -> Arc<Self> {
        Arc::new(Self {
            tx: Mutex::new(tx),
            poller,
            size: Mutex::new(size),
            title: Mutex::new(None),
            status: Mutex::new(ActivityStatus::None),
            hooks: Mutex::default(),
            exited: Mutex::new(None),
            subscriber: Mutex::new(None),
            viewers: Mutex::new(Vec::new()),
            #[cfg(unix)]
            images: Default::default(),
        })
    }

    fn send(&self, msg: Msg) {
        let _ = self.tx.lock().unwrap().send(msg);
        let _ = self.poller.notify();
    }

    fn subscriber(&self) -> Option<Arc<dyn Subscriber>> {
        self.subscriber.lock().unwrap().clone()
    }

    /// Call `f` for the subscriber and every viewer (with the terminal locked).
    fn each(&self, mut f: impl FnMut(&dyn Subscriber)) {
        if let Some(sub) = self.subscriber() {
            f(&*sub);
        }
        let viewers = self.viewers.lock().unwrap();
        for v in viewers.iter() {
            f(&**v);
        }
    }
}

fn same(a: &Arc<dyn Subscriber>, b: &Arc<dyn Subscriber>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

#[derive(Clone)]
struct Listener {
    shared: Arc<Shared>,
    term: Arc<OnceLock<Arc<FairMutex<HostTerm>>>>,
}

type HostTerm = Term<Listener>;
type HostParser = Arc<Mutex<Processor<StdSyncHandler>>>;

/// The app's terminal palette, shared by every session.
fn theme_palette() -> &'static PaletteFile {
    static FILE: OnceLock<PaletteFile> = OnceLock::new();
    FILE.get_or_init(|| PaletteFile::new(crate::paths::palette_path()))
}

/// What a color scheme report stands for: whether the palette is dark, and
/// the default colors a program asks for after one.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Scheme {
    dark: bool,
    foreground: Rgb,
    background: Rgb,
    cursor: Rgb,
}

impl Scheme {
    fn of(p: &Palette) -> Self {
        Self { dark: p.is_dark(), foreground: p.foreground, background: p.background, cursor: p.cursor }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let sh = &self.shared;
        match event {
            Event::PtyWrite(text) => sh.send(Msg::Input(text.into_bytes().into())),
            Event::ColorRequest(idx, fmt) => {
                // Asked from inside the parser, with the lock held: overrides
                // are read when the lock happens to be free.
                let palette = theme_palette().get();
                let rgb = self
                    .term
                    .get()
                    .and_then(|t| t.try_lock_unfair().map(|t| palette.indexed(t.colors(), idx)))
                    .unwrap_or_else(|| palette.indexed(&Default::default(), idx));
                sh.send(Msg::Input(fmt(rgb).into_bytes().into()));
            },
            Event::TextAreaSizeRequest(fmt) => {
                let s = *sh.size.lock().unwrap();
                let ws = WindowSize { num_lines: s.rows, num_cols: s.cols, cell_width: s.cell_width, cell_height: s.cell_height };
                sh.send(Msg::Input(fmt(ws).into_bytes().into()));
            },
            Event::Title(t) => *sh.title.lock().unwrap() = Some(t),
            Event::ResetTitle => *sh.title.lock().unwrap() = None,
            _ => {},
        }
    }
}

/// A terminal of `size` and its parser, its listener on `shared`.
fn new_term(shared: &Arc<Shared>, size: TermSize, scrollback: usize) -> (Arc<FairMutex<HostTerm>>, HostParser) {
    let cell = Arc::new(OnceLock::new());
    let listener = Listener { shared: shared.clone(), term: cell.clone() };
    let config =
        Config { scrolling_history: scrollback, kitty_keyboard: tern_term::KITTY_KEYBOARD, osc52: Osc52::OnlyCopy, ..Config::default() };
    let term = Arc::new(FairMutex::new(Term::new(config, &size, listener)));
    let _ = cell.set(term.clone());
    (term, Arc::new(Mutex::new(Processor::new())))
}

pub struct Host {
    id: u64,
    pid: u32,
    /// The PTY master, for foreground-process queries and fd passing (none
    /// for a program that had ended when it was adopted).
    #[cfg(unix)]
    master: Option<File>,
    /// Where it started: Windows can't tell where its shell is now.
    #[cfg(windows)]
    start_cwd: Option<PathBuf>,
    scrollback: usize,
    shared: Arc<Shared>,
    term: Arc<FairMutex<HostTerm>>,
    /// Locked after `term`, never before.
    parser: HostParser,
    observer: Arc<dyn Observer>,
}

fn window_size(s: TermSize) -> WindowSize {
    WindowSize { num_lines: s.rows, num_cols: s.cols, cell_width: s.cell_width, cell_height: s.cell_height }
}

impl Host {
    /// Start `cfg`'s program. With `seed` (of `cfg.size`), its terminal
    /// starts with that screen's lines in its scrollback.
    pub fn spawn(id: u64, cfg: &SpawnConfig, seed: Option<Snapshot>, observer: Arc<dyn Observer>) -> io::Result<Arc<Self>> {
        let (tx, rx) = mpsc::channel();
        let poller = Arc::new(Poller::new()?);
        let shared = Shared::new(tx, poller.clone(), cfg.size);
        let (term, parser) = new_term(&shared, cfg.size, cfg.scrollback);
        if let Some(seed) = seed.filter(|s| s.size == cfg.size) {
            snapshot::seed(seed, &mut term.lock(), &mut parser.lock().unwrap());
        }

        let mut env = cfg.env.clone();
        env.entry("TERM".into()).or_insert_with(|| "xterm-256color".into());
        env.entry("COLORTERM".into()).or_insert_with(|| "truecolor".into());
        env.entry("TERM_PROGRAM".into()).or_insert_with(|| "Tern".into());
        // Programs that pick light or dark colors read this before asking
        // (OSC 11, CSI ? 996 n); "foreground;background" as ANSI colors.
        let fgbg = if theme_palette().get().is_dark() { "15;0" } else { "0;15" };
        env.insert("COLORFGBG".into(), fgbg.into());
        let opts = Options {
            shell: cfg.program.clone().map(|p| Shell::new(tern_term::session::program_word(p), cfg.args.clone())),
            working_directory: cfg.cwd.clone(),
            drain_on_exit: true,
            env,
            // Quote arguments for the child's command line (MSVCRT rules).
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&opts, window_size(cfg.size), id)?;
        #[cfg(unix)]
        let (pid, master) = (pty.child().id(), Some(pty.file().try_clone()?));
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map_or(0, |p| p.get());
        let host = Arc::new(Self {
            id,
            pid,
            #[cfg(unix)]
            master,
            #[cfg(windows)]
            start_cwd: cfg.cwd.clone(),
            scrollback: cfg.scrollback,
            shared: shared.clone(),
            term: term.clone(),
            parser: parser.clone(),
            observer: observer.clone(),
        });
        let driver = Driver::new(id, pty, poller, rx, term, shared, observer, parser);
        std::thread::Builder::new().name(format!("host {id}")).spawn(move || driver.run())?;
        Ok(host)
    }

    /// A program handed over by another daemon: its terminal rebuilt from
    /// `snapshot`, its PTY master `fd` (none when it had ended). The driver
    /// comes back parked: [`Paused::resume`] starts it.
    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    pub fn adopt(
        id: u64,
        pid: u32,
        fd: Option<OwnedFd>,
        snapshot: Snapshot,
        scrollback: usize,
        exited: Option<Option<i32>>,
        writes: Vec<u8>,
        scheme_reports: bool,
        images: Vec<crate::proto::HandedImage>,
        observer: Arc<dyn Observer>,
    ) -> io::Result<(Arc<Self>, Option<ParkedDriver>)> {
        let (tx, rx) = mpsc::channel();
        let poller = Arc::new(Poller::new()?);
        let size = snapshot.size;
        let shared = Shared::new(tx, poller.clone(), size);
        *shared.title.lock().unwrap() = snapshot.title.clone();
        *shared.status.lock().unwrap() = snapshot.status;
        let (term, parser) = new_term(&shared, size, scrollback);
        snapshot::restore(snapshot, &mut term.lock(), &mut parser.lock().unwrap());
        shared.images.adopt(images);
        let fd = fd.filter(|_| exited.is_none());
        let master = fd.as_ref().map(|f| f.try_clone().map(File::from)).transpose()?;
        let host = Arc::new(Self {
            id,
            pid,
            master,
            scrollback,
            shared: shared.clone(),
            term: term.clone(),
            parser: parser.clone(),
            observer: observer.clone(),
        });
        let Some(fd) = fd else {
            *shared.exited.lock().unwrap() = Some(exited.flatten());
            *shared.status.lock().unwrap() = ActivityStatus::None;
            return Ok((host, None));
        };
        let pty = AdoptedPty::new(File::from(fd), pid as libc::pid_t)?;
        let mut driver = Driver::new(id, pty, poller, rx, term, shared, observer, parser);
        if !writes.is_empty() {
            driver.writes.push_back((writes.into(), 0));
        }
        driver.scheme_reports = scheme_reports;
        Ok((host, Some(Box::new(driver))))
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    #[cfg(unix)]
    pub fn master_fd(&self) -> Option<RawFd> {
        self.master.as_ref().map(AsRawFd::as_raw_fd)
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback
    }

    pub fn title(&self) -> Option<String> {
        self.shared.title.lock().unwrap().clone()
    }

    pub fn size(&self) -> TermSize {
        *self.shared.size.lock().unwrap()
    }

    pub fn status(&self) -> ActivityStatus {
        *self.shared.status.lock().unwrap()
    }

    pub fn exited(&self) -> Option<Option<i32>> {
        *self.shared.exited.lock().unwrap()
    }

    /// Hook `raw` came for it from its agent; `stop_blocked`: Tern's own
    /// Stop hook blocked it, so the turn goes on.
    pub fn agent_hook(&self, raw: &serde_json::Value, stop_blocked: bool) {
        let mut hooks = self.shared.hooks.lock().unwrap();
        hooks.hooked = true;
        hooks.idle_reads = 0;
        // No lane was set: an older client's tab, which is Claude's.
        let lane = hooks.lane.get_or_insert_with(|| AgentLane::for_agent(tern_agent::CLAUDE).expect("Claude has a lane"));
        if let Some(st) = lane.on_event(raw, epoch_ms(), stop_blocked) {
            hooks.apply(self.id, st, &self.shared.status, &*self.observer);
        }
        drop(hooks);
        // Its lease and session-file reads may have changed.
        let _ = self.shared.poller.notify();
    }

    /// Its hooks are agent `agent`'s.
    pub fn set_agent(&self, agent: &str) {
        self.shared.hooks.lock().unwrap().lane = AgentLane::for_agent(agent);
    }

    /// The user saw its finished turn: its Done is no longer news here
    /// either, so a UI attaching later (Tern started again) doesn't show it
    /// as new, nor do its hooks bring it back.
    pub fn seen(&self) {
        let mut hooks = self.shared.hooks.lock().unwrap();
        let mut status = self.shared.status.lock().unwrap();
        if *status == ActivityStatus::Done {
            hooks.seen = true;
            *status = ActivityStatus::None;
        }
    }

    /// Its agent's status from its hooks, once one came.
    pub fn agent_status(&self) -> Option<AgentStatus> {
        self.shared.hooks.lock().unwrap().status.clone()
    }

    /// Its hook lane, for a daemon taking it over (none before a hook came).
    pub fn lane(&self) -> Option<AgentLane> {
        let hooks = self.shared.hooks.lock().unwrap();
        hooks.lane.clone().filter(AgentLane::knows)
    }

    /// Go on from the hook lane another daemon had (before its driver runs).
    pub fn adopt_lane(&self, mut lane: AgentLane) {
        let mut hooks = self.shared.hooks.lock().unwrap();
        hooks.status = lane.current(epoch_ms());
        hooks.announced = hooks.status.as_ref().and_then(|s| s.turn_completed_at);
        // Handed over no longer done although its turn is: the user saw it.
        if *self.shared.status.lock().unwrap() == ActivityStatus::None {
            hooks.seen = hooks.status.as_ref().is_some_and(|s| s.state == TurnState::Done && !s.session_boundary);
        }
        hooks.lane = Some(lane);
    }

    /// Start sending to `sub`; returns the state it starts from. Replaces a
    /// previous subscriber.
    pub fn attach(&self, sub: Arc<dyn Subscriber>) -> Snapshot {
        let mut out = None;
        self.attach_with(sub, |s| out = Some(s));
        out.unwrap()
    }

    /// [`Self::attach`], handing the snapshot to `f` while the terminal is
    /// still locked: whatever `f` queues goes before the bytes that follow.
    pub fn attach_with(&self, sub: Arc<dyn Subscriber>, f: impl FnOnce(Snapshot)) {
        let mut term = self.term.lock();
        f(self.capture_locked(&mut term));
        *self.shared.subscriber.lock().unwrap() = Some(sub);
    }

    /// The terminal's state now.
    pub fn capture(&self) -> Snapshot {
        self.capture_locked(&mut self.term.lock())
    }

    fn capture_locked(&self, term: &mut HostTerm) -> Snapshot {
        // Bytes held for an open synchronized update aren't in the grid yet:
        // end it, so the snapshot has them (those watching end it too).
        let mut parser = self.parser.lock().unwrap();
        if parser.sync_bytes_count() > 0 {
            parser.stop_sync(term);
            self.shared.each(|old| old.marker(self.id, &Marker::SyncFlush));
        }
        drop(parser);
        snapshot::capture(term, self.size(), self.title(), self.status())
    }

    /// Stop driving the PTY, for a handoff: the driver, or `None` when the
    /// program has ended (no driver runs).
    #[cfg(unix)]
    pub fn pause(&self) -> io::Result<Option<Box<dyn Paused>>> {
        if self.exited().is_some() {
            return Ok(None);
        }
        let (tx, rx) = mpsc::channel();
        self.shared.send(Msg::Pause(tx));
        match rx.recv_timeout(PAUSE_TIMEOUT) {
            Ok(d) => Ok(Some(d)),
            // It ended meanwhile.
            Err(RecvTimeoutError::Disconnected) => Ok(None),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::new(io::ErrorKind::TimedOut, format!("session {} didn't pause", self.id))),
        }
    }

    /// Stop sending to `sub` (if it is still the one attached).
    pub fn detach(&self, sub: &Arc<dyn Subscriber>) {
        let _term = self.term.lock();
        let mut cur = self.shared.subscriber.lock().unwrap();
        if cur.as_ref().is_some_and(|c| same(c, sub)) {
            *cur = None;
        }
    }

    /// Like [`Self::attach_with`], but `sub` watches beside the subscriber
    /// instead of replacing it. Viewing again takes a new snapshot.
    pub fn view_with(&self, sub: Arc<dyn Subscriber>, f: impl FnOnce(Snapshot)) {
        let mut term = self.term.lock();
        f(self.capture_locked(&mut term));
        let mut viewers = self.shared.viewers.lock().unwrap();
        if !viewers.iter().any(|v| same(v, &sub)) {
            viewers.push(sub);
        }
    }

    /// Stop sending to viewer `sub`.
    pub fn unview(&self, sub: &Arc<dyn Subscriber>) {
        let _term = self.term.lock();
        self.shared.viewers.lock().unwrap().retain(|v| !same(v, sub));
    }

    /// Send `sub` every image the session holds: after attaching or
    /// viewing, so it draws what the snapshot's placeholder cells show.
    pub fn send_images(&self, sub: &dyn Subscriber) {
        #[cfg(unix)]
        self.shared.images.all(self.id, |msg| sub.images(self.id, &msg));
        #[cfg(windows)]
        let _ = sub;
    }

    /// Every image the session holds, for the daemon taking it over.
    #[cfg(unix)]
    pub fn handed_images(&self) -> Vec<crate::proto::HandedImage> {
        self.shared.images.handed()
    }

    pub fn attached(&self) -> bool {
        self.shared.subscriber.lock().unwrap().is_some()
    }

    pub fn input(&self, bytes: Vec<u8>) {
        self.shared.send(Msg::Input(bytes.into()));
    }

    pub fn resize(&self, size: TermSize) {
        self.shared.send(Msg::Resize(size));
    }

    /// Resize to one more row, then to `size`: full-screen programs repaint
    /// even when the size didn't change (as shpool does on attach).
    pub fn jiggle(&self, size: TermSize) {
        self.shared.send(Msg::Jiggle(size));
    }

    /// The UI wrote a new palette: the program hears of it if it asked for
    /// color scheme reports and the palette's colors changed.
    pub fn palette_changed(&self) {
        self.shared.send(Msg::Palette);
    }

    pub fn info(&self) -> SessionInfo {
        SessionInfo { cwd: self.cwd(), program: self.foreground_programs().into_iter().next(), ..self.info_without_processes() }
    }

    /// [`Self::info`] without `cwd` and `program`, which ask the OS.
    pub fn info_without_processes(&self) -> SessionInfo {
        SessionInfo {
            id: self.id,
            pid: self.pid,
            exited: self.exited().is_some(),
            title: self.title(),
            status: self.status(),
            attached: self.attached(),
            ..Default::default()
        }
    }

    pub fn cwd(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        return self.master.as_ref().and_then(tern_term::procs::foreground_cwd);
        #[cfg(windows)]
        return tern_term::procs::foreground_cwd(self.pid).or_else(|| self.start_cwd.clone());
    }

    pub fn foreground_programs(&self) -> Vec<String> {
        #[cfg(unix)]
        return self.master.as_ref().map(tern_term::procs::foreground_programs).unwrap_or_default();
        #[cfg(windows)]
        return tern_term::procs::foreground_programs(self.pid);
    }

    /// Whether a shell is in the foreground (at its prompt), rather than a
    /// program run from it.
    pub fn shell_in_foreground(&self) -> bool {
        const SHELLS: [&str; 12] = ["sh", "bash", "zsh", "fish", "dash", "ksh", "tcsh", "csh", "nu", "pwsh", "powershell", "cmd"];
        let programs = self.foreground_programs();
        let name = |p: &str| p.trim_start_matches('-').trim_end_matches(".exe").to_ascii_lowercase();
        !programs.is_empty() && programs.iter().all(|p| SHELLS.contains(&name(p).as_str()))
    }

    /// End the program: SIGHUP, then SIGKILL if it is still there after a
    /// grace period. Returns at once.
    pub fn kill(&self) {
        self.shared.send(Msg::Shutdown);
    }
}

/// What a driver needs of its PTY besides alacritty's traits.
trait HostPty: EventedPty + OnResize + Send + 'static {
    /// The program isn't our child: its end is found by polling.
    const POLLED: bool;
    #[cfg(unix)]
    fn pid(&self) -> libc::pid_t;
    /// The program's id (0 if it isn't known).
    #[cfg(windows)]
    fn pid(&self) -> u32;
    #[cfg(unix)]
    fn master(&self) -> &File;
    /// How the program ended, once it did: what a `POLLED` program's end
    /// is found by, and what a child's is checked by once it closed the
    /// PTY (`None` where that can't be told).
    fn poll_exit(&mut self) -> Option<Option<i32>> {
        None
    }
    /// Whether the program has ended (reaping it if it is our child).
    #[cfg(unix)]
    fn reaped(&mut self) -> bool;
}

impl HostPty for tty::Pty {
    const POLLED: bool = false;

    #[cfg(unix)]
    fn pid(&self) -> libc::pid_t {
        self.child().id() as libc::pid_t
    }

    #[cfg(windows)]
    fn pid(&self) -> u32 {
        self.child_watcher().pid().map_or(0, |p| p.get())
    }

    #[cfg(unix)]
    fn master(&self) -> &File {
        self.file()
    }

    /// Reaps it once it ended. Its SIGCHLD usually tells first
    /// (`next_child_event`); this is for when that was missed.
    #[cfg(unix)]
    fn poll_exit(&mut self) -> Option<Option<i32>> {
        let mut st = 0;
        // SAFETY: waitpid on our own child.
        match unsafe { libc::waitpid(self.pid(), &mut st, libc::WNOHANG) } {
            0 => None,
            r if r < 0 => Some(None),
            _ => Some(libc::WIFEXITED(st).then(|| libc::WEXITSTATUS(st))),
        }
    }

    #[cfg(unix)]
    fn reaped(&mut self) -> bool {
        let mut st = 0;
        // SAFETY: waitpid on our own child.
        unsafe { libc::waitpid(self.pid(), &mut st, libc::WNOHANG) != 0 }
    }
}

/// A PTY handed over by another daemon. Its program is usually not our
/// child (it was the old daemon's; once that exits, init reaps it), so its
/// end is found by polling the pid.
#[cfg(unix)]
struct AdoptedPty {
    file: File,
    pid: libc::pid_t,
    /// When it started, as it was adopted: a process that got its id after
    /// it ended is told apart (none where that can't be read).
    started: Option<u64>,
}

#[cfg(unix)]
impl AdoptedPty {
    fn new(file: File, pid: libc::pid_t) -> io::Result<Self> {
        // SAFETY: plain fcntl on an fd we own.
        unsafe {
            let flags = libc::fcntl(file.as_raw_fd(), libc::F_GETFL);
            if flags < 0 || libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self { file, pid, started: tern_term::procs::start_token(pid as u32) })
    }
}

#[cfg(unix)]
impl EventedReadWrite for AdoptedPty {
    type Reader = File;
    type Writer = File;

    unsafe fn register(&mut self, poll: &Arc<Poller>, mut interest: PollEvent, mode: PollMode) -> io::Result<()> {
        interest.key = PTY_READ_WRITE_TOKEN;
        // SAFETY: the caller keeps the PTY open while it is registered.
        unsafe { poll.add_with_mode(&self.file, interest, mode) }
    }

    fn reregister(&mut self, poll: &Arc<Poller>, mut interest: PollEvent, mode: PollMode) -> io::Result<()> {
        interest.key = PTY_READ_WRITE_TOKEN;
        poll.modify_with_mode(&self.file, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        poll.delete(&self.file)
    }

    fn reader(&mut self) -> &mut File {
        &mut self.file
    }

    fn writer(&mut self) -> &mut File {
        &mut self.file
    }
}

#[cfg(unix)]
impl EventedPty for AdoptedPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        None
    }
}

#[cfg(unix)]
impl OnResize for AdoptedPty {
    fn on_resize(&mut self, size: WindowSize) {
        let win = libc::winsize { ws_row: size.num_lines, ws_col: size.num_cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCSWINSZ with a winsize that outlives the call.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), libc::TIOCSWINSZ, &win as *const _) } < 0 {
            log::warn!("resize: {}", io::Error::last_os_error());
        }
    }
}

#[cfg(unix)]
impl HostPty for AdoptedPty {
    const POLLED: bool = true;

    fn pid(&self) -> libc::pid_t {
        self.pid
    }

    fn master(&self) -> &File {
        &self.file
    }

    fn poll_exit(&mut self) -> Option<Option<i32>> {
        let mut st = 0;
        // SAFETY: plain syscalls on a pid we were given.
        let r = unsafe { libc::waitpid(self.pid, &mut st, libc::WNOHANG) };
        if r == self.pid {
            // Our child after all (a handoff within one process).
            return Some(libc::WIFEXITED(st).then(|| libc::WEXITSTATUS(st)));
        }
        let gone = r < 0 && unsafe { libc::kill(self.pid, 0) } < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        // Its id may have gone to another process since.
        let replaced = self.started.is_some() && tern_term::procs::start_token(self.pid as u32) != self.started;
        (gone || replaced).then_some(None)
    }

    fn reaped(&mut self) -> bool {
        self.poll_exit().is_some()
    }
}

/// Why the driving loop stopped.
enum Stop {
    Exited(Option<i32>),
    /// Asked to end the program; it did.
    Ended,
    /// The program won't end: let go of it without dropping the PTY.
    #[cfg(unix)]
    Abandon,
    #[cfg(unix)]
    Pause(Sender<Box<dyn Paused>>),
}

struct Driver<P: HostPty> {
    id: u64,
    pty: P,
    poller: Arc<Poller>,
    rx: Receiver<Msg>,
    term: Arc<FairMutex<HostTerm>>,
    shared: Arc<Shared>,
    observer: Arc<dyn Observer>,
    parser: HostParser,
    scanner: OscScanner,
    writes: VecDeque<(Cow<'static, [u8]>, usize)>,
    last_probe_reply: Option<Instant>,
    /// The program asked for color scheme reports (`CSI ? 2031 h`).
    scheme_reports: bool,
    /// The app's palette when last looked at.
    scheme: Scheme,
    /// The size to go back to after an attach's extra row, and when.
    jiggle: Option<(Instant, TermSize)>,
    /// When a polled program was last checked for its end.
    exit_checked: Instant,
    /// The program closed the PTY: its end is checked for like a polled
    /// program's, should its SIGCHLD not tell.
    closed: bool,
    /// When to read Claude Code's session file again, while a turn it
    /// called done is held as working.
    claude_check: Option<Instant>,
    /// Kitty graphics commands in the output, run on a thread of their own.
    #[cfg(unix)]
    graphics: tern_term::graphics::GraphicsWorker,
}

/// Runs session `id`'s kitty graphics commands: replies go to the program,
/// changed images to whoever shows the session.
#[cfg(unix)]
fn graphics_worker(id: u64, shared: &Arc<Shared>) -> tern_term::graphics::GraphicsWorker {
    let (replies, changes) = (shared.clone(), shared.clone());
    tern_term::graphics::GraphicsWorker::new(
        shared.images.store().clone(),
        move |bytes| replies.send(Msg::Input(bytes.into())),
        move || changes.images.changes(id, |msg| changes.each(|sub| sub.images(id, msg))),
    )
}

impl<P: HostPty> Driver<P> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: u64,
        pty: P,
        poller: Arc<Poller>,
        rx: Receiver<Msg>,
        term: Arc<FairMutex<HostTerm>>,
        shared: Arc<Shared>,
        observer: Arc<dyn Observer>,
        parser: HostParser,
    ) -> Self {
        #[cfg(unix)]
        let graphics = graphics_worker(id, &shared);
        Self {
            id,
            pty,
            poller,
            rx,
            term,
            shared,
            observer,
            parser,
            scanner: OscScanner::new(),
            writes: VecDeque::new(),
            last_probe_reply: None,
            scheme_reports: false,
            scheme: Scheme::of(&theme_palette().get()),
            jiggle: None,
            exit_checked: Instant::now(),
            closed: false,
            claude_check: None,
            #[cfg(unix)]
            graphics,
        }
    }

    fn run(mut self) {
        // A bug in reading or parsing its output ends this session alone,
        // as closing its tab would: the tab learns of the end, the daemon
        // goes on.
        let stop = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.drive())) {
            Ok(stop) => stop,
            Err(_) => {
                log::error!("host {}: panicked; ending its program", self.id);
                #[cfg(unix)]
                if !self.hang_up() {
                    return self.abandon();
                }
                Stop::Ended
            },
        };
        match stop {
            Stop::Exited(code) => self.finish(code),
            #[cfg(unix)]
            Stop::Ended => self.finish(None),
            #[cfg(windows)]
            Stop::Ended => self.end(),
            #[cfg(unix)]
            Stop::Abandon => self.abandon(),
            #[cfg(unix)]
            Stop::Pause(reply) => {
                let _ = self.pty.deregister(&self.poller);
                // Input that came with or after the request goes along.
                while let Ok(msg) = self.rx.try_recv() {
                    if let Msg::Input(bytes) = msg {
                        self.writes.push_back((bytes, 0));
                    }
                }
                // The pauser gave up waiting: go on.
                if let Err(mpsc::SendError(driver)) = reply.send(Box::new(self)) {
                    driver.resume();
                }
            },
        }
    }

    fn drive(&mut self) -> Stop {
        let mut interest = PollEvent::readable(0);
        // SAFETY: the PTY's fds stay open (owned by `self.pty`) until they
        // are deregistered (in `report_exit`, or on a pause).
        if let Err(e) = unsafe { self.pty.register(&self.poller, interest, PollMode::Level) } {
            log::error!("host {}: poll registration failed: {e}", self.id);
            return Stop::Exited(None);
        }
        let mut events = Events::with_capacity(NonZeroUsize::new(64).unwrap());
        let mut buf = vec![0u8; READ_BUFFER];
        loop {
            let now = Instant::now();
            let sync_deadline = self.parser.lock().unwrap().sync_timeout().sync_timeout();
            let exit_check = (P::POLLED || self.closed).then(|| self.exit_checked + EXIT_POLL);
            let hooks_check = self.claude_hooks_check(now);
            let deadlines = [sync_deadline, self.jiggle.map(|j| j.0), exit_check, self.claude_check, hooks_check];
            let timeout = deadlines.into_iter().flatten().min().map(|d| d.saturating_duration_since(now));
            events.clear();
            if let Err(e) = self.poller.wait(&mut events, timeout) {
                if e.kind() == ErrorKind::Interrupted {
                    continue;
                }
                log::error!("host {}: poll failed: {e}", self.id);
                return Stop::Exited(None);
            }
            let now = Instant::now();
            if sync_deadline.is_some_and(|t| t <= now) {
                let mut term = self.term.lock();
                let mut parser = self.parser.lock().unwrap();
                // An attach may have ended it meanwhile.
                if parser.sync_timeout().sync_timeout().is_some_and(|t| t <= now) {
                    parser.stop_sync(&mut *term);
                    self.emit_marker(&Marker::SyncFlush);
                }
            }
            if self.claude_check.is_some_and(|t| t <= now) {
                self.check_claude(now);
            }
            if hooks_check.is_some_and(|t| t <= now) {
                self.check_claude_hooks(now);
            }
            if exit_check.is_some_and(|t| t <= now) {
                self.exit_checked = now;
                if let Some(code) = self.pty.poll_exit() {
                    let _ = self.read(&mut buf);
                    return Stop::Exited(code);
                }
            }
            if let Some((at, size)) = self.jiggle
                && at <= now
            {
                self.jiggle = None;
                self.resize(size);
            }
            loop {
                match self.rx.try_recv() {
                    Ok(Msg::Input(bytes)) => self.writes.push_back((bytes, 0)),
                    Ok(Msg::Resize(size)) => {
                        self.jiggle = None;
                        self.resize(size);
                    },
                    Ok(Msg::Jiggle(size)) => {
                        self.resize(TermSize { rows: size.rows + 1, ..size });
                        self.jiggle = Some((Instant::now() + JIGGLE, size));
                    },
                    Ok(Msg::Palette) => self.check_scheme(),
                    Ok(Msg::Shutdown) => {
                        // On Windows, `end` closes the pseudoconsole and
                        // makes sure the program ends.
                        #[cfg(unix)]
                        if !self.hang_up() {
                            // Dropping the PTY would wait for it forever: leave it.
                            log::warn!("host {}: the program won't end; leaving it", self.id);
                            return Stop::Abandon;
                        }
                        return Stop::Ended;
                    },
                    #[cfg(unix)]
                    Ok(Msg::Pause(reply)) => return Stop::Pause(reply),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Stop::Exited(None),
                }
            }
            for event in events.iter() {
                match event.key {
                    PTY_CHILD_EVENT_TOKEN => {
                        if let Some(ChildEvent::Exited(status)) = self.pty.next_child_event() {
                            let _ = self.read(&mut buf);
                            return Stop::Exited(status.and_then(|s| s.code()));
                        }
                    },
                    PTY_READ_WRITE_TOKEN if !event.is_interrupt() => {
                        if event.readable {
                            match self.read(&mut buf) {
                                Ok(true) => {},
                                // ConPTY: the program's end comes by its
                                // child watcher.
                                #[cfg(windows)]
                                Ok(false) | Err(_) if !P::POLLED => {},
                                // The program closed the PTY; it ends now or
                                // soon. Ask (a polled program's end is only
                                // seen so, and a child's SIGCHLD can be
                                // missed), and stop watching the closed PTY:
                                // it reads as ready forever, which would spin
                                // this loop until the end is seen.
                                _ => {
                                    if let Some(code) = self.pty.poll_exit() {
                                        return Stop::Exited(code);
                                    }
                                    self.closed = true;
                                    self.exit_checked = Instant::now();
                                    interest.readable = false;
                                    if let Err(e) = self.pty.reregister(&self.poller, interest, PollMode::Level) {
                                        log::error!("host {}: poll reregistration failed: {e}", self.id);
                                        return Stop::Exited(None);
                                    }
                                },
                            }
                        }
                        if event.writable
                            && let Err(e) = self.write()
                        {
                            log::warn!("host {}: write: {e}", self.id);
                        }
                    },
                    _ => {},
                }
            }
            let needs_write = !self.writes.is_empty();
            if needs_write != interest.writable {
                interest.writable = needs_write;
                if let Err(e) = self.pty.reregister(&self.poller, interest, PollMode::Level) {
                    log::error!("host {}: poll reregistration failed: {e}", self.id);
                    return Stop::Exited(None);
                }
            }
        }
    }

    fn emit_marker(&self, marker: &Marker) {
        self.shared.each(|sub| sub.marker(self.id, marker));
    }

    fn resize(&mut self, size: TermSize) {
        *self.shared.size.lock().unwrap() = size;
        self.pty.on_resize(window_size(size));
        let mut term = self.term.lock();
        term.resize(size);
        self.emit_marker(&Marker::Resized(size));
    }

    /// Read what the program wrote: `Ok(false)` once the PTY is closed (its
    /// programs are gone; on Linux an error says so instead).
    ///
    /// All the PTY has is read before the lock is taken, so a flood goes on
    /// as few big messages rather than one per (often 1 KB) read.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<bool> {
        let mut locked = 0;
        loop {
            let mut n = 0;
            let end = loop {
                match self.pty.reader().read(&mut buf[n..]) {
                    Ok(0) => break Some(Ok(false)),
                    Ok(k) => {
                        n += k;
                        if n == buf.len() {
                            break None;
                        }
                    },
                    Err(e) if matches!(e.kind(), ErrorKind::Interrupted) => {},
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break Some(Ok(true)),
                    Err(e) => break Some(Err(e)),
                }
            };
            if n > 0 {
                let bytes = &buf[..n];
                {
                    let mut term = self.term.lock();
                    self.parser.lock().unwrap().advance(&mut *term, bytes);
                    self.shared.each(|sub| sub.output(self.id, bytes));
                }
                self.scan(n, buf);
                #[cfg(unix)]
                self.graphics.feed(&buf[..n]);
                locked += n;
            }
            if let Some(end) = end {
                return end;
            }
            if locked >= MAX_LOCKED_READ {
                return Ok(true);
            }
        }
    }

    /// Watch the bytes just read for OSC 7501 / 9 / 777.
    fn scan(&mut self, n: usize, buf: &[u8]) {
        let mut signals = vec![];
        self.scanner.feed(&buf[..n], |sig| signals.push(sig));
        for sig in signals {
            match &sig {
                OscSignal::ProgramStatusProbe => {
                    // If the tty echoes our reply back as output (echoctl
                    // off), an unthrottled reply would loop forever.
                    let now = Instant::now();
                    if self.last_probe_reply.is_none_or(|t| now.duration_since(t) >= PROBE_REPLY_MIN_INTERVAL) {
                        self.last_probe_reply = Some(now);
                        self.writes.push_back((PROGRAM_STATUS_PROBE_REPLY.into(), 0));
                    }
                },
                OscSignal::Notify { title, body } => self.observer.notify(self.id, title.clone(), body.clone()),
                OscSignal::ColorSchemeReports(on) => {
                    self.scheme_reports = *on;
                    self.check_scheme();
                },
                OscSignal::ColorSchemeQuery => {
                    self.scheme = Scheme::of(&theme_palette().get());
                    self.writes.push_back((color_scheme_report(self.scheme.dark).into(), 0));
                },
                OscSignal::VersionQuery => self.writes.push_back((version_report(env!("CARGO_PKG_VERSION")).into(), 0)),
                // The UI's (it keeps the folder).
                OscSignal::Cwd(_) => {},
                // Its hooks tell a Claude tab's status; its reports only say
                // sooner that a question was answered or a turn may have
                // been cancelled (no hook says either).
                OscSignal::ProgramStatus(st) if self.shared.hooks.lock().unwrap().knows() => {
                    let mut hooks = self.shared.hooks.lock().unwrap();
                    if st.state == "working" {
                        if hooks.asking()
                            && let Some(status) = hooks.lane.as_mut().and_then(|l| l.question_answered(epoch_ms()))
                        {
                            hooks.apply(self.id, status, &self.shared.status, &*self.observer);
                        }
                    } else if hooks.main_agent_busy() {
                        hooks.next_read = Some(Instant::now());
                    }
                },
                OscSignal::ProgramStatus(st) => {
                    if st.state == "working" {
                        self.claude_check = None;
                    }
                    let old = *self.shared.status.lock().unwrap();
                    let Some(new) = next_status(old, &sig) else { continue };
                    // Claude Code can call a turn done before its session
                    // file stops saying busy: working until the file says
                    // otherwise.
                    if new == ActivityStatus::Done
                        && st.app.as_deref() == Some("claude-code")
                        && self.claude_status() == Some(ActivityStatus::Working)
                    {
                        self.claude_check = Some(Instant::now() + CLAUDE_CHECK);
                    } else {
                        self.claude_check = None;
                        self.set_status(new);
                    }
                },
            }
        }
    }

    fn set_status(&self, new: ActivityStatus) {
        let old = std::mem::replace(&mut *self.shared.status.lock().unwrap(), new);
        if old != new {
            self.observer.status(self.id, old, new);
        }
    }

    /// What Claude Code's session file says the foreground program does
    /// (see [`tern_term::status::claude_session_status`]); `None` when it isn't Claude Code.
    fn claude_status(&self) -> Option<ActivityStatus> {
        #[cfg(unix)]
        return {
            let pid = tern_term::procs::foreground_pid(self.pty.master())?;
            tern_term::status::claude_session_status(&tern_term::status::claude_sessions_dir_of(pid)?, pid)
        };
        #[cfg(windows)]
        return None;
    }

    /// A held turn ends once Claude Code no longer works on it.
    fn check_claude(&mut self, now: Instant) {
        match self.claude_status() {
            Some(ActivityStatus::Working) => self.claude_check = Some(now + CLAUDE_CHECK),
            status => {
                self.claude_check = None;
                self.set_status(if status == Some(ActivityStatus::Blocked) { ActivityStatus::Blocked } else { ActivityStatus::Done });
            },
        }
    }

    /// When its Claude hooks want a look: the lease on a notification its
    /// idle main agent is owed runs out, or its session file is to be read
    /// again while the main agent is in a turn.
    fn claude_hooks_check(&mut self, now: Instant) -> Option<Instant> {
        let mut hooks = self.shared.hooks.lock().unwrap();
        if !hooks.knows() {
            return None;
        }
        let lease = hooks.lane.as_ref().and_then(AgentLane::deadline).map(instant_at);
        if hooks.main_agent_busy() && hooks.reads_session_file() {
            hooks.next_read.get_or_insert(now + CLAUDE_CHECK);
        } else {
            hooks.next_read = None;
            hooks.idle_reads = 0;
        }
        [lease, hooks.next_read].into_iter().flatten().min()
    }

    /// Give up on owed notifications past their lease; and, from its session
    /// file, notice a cancelled turn (at its prompt twice in a row with no
    /// hook between: Esc and Ctrl+C send none) and an answered question.
    fn check_claude_hooks(&mut self, now: Instant) {
        let busy = {
            let hooks = self.shared.hooks.lock().unwrap();
            hooks.main_agent_busy() && hooks.reads_session_file()
        };
        // Read before locking: it reads the disk.
        let file = if busy { self.claude_status() } else { None };
        let mut hooks = self.shared.hooks.lock().unwrap();
        let ms = epoch_ms();
        if hooks.lane.as_ref().and_then(AgentLane::deadline).is_some_and(|d| d <= ms)
            && let Some(st) = hooks.lane.as_mut().and_then(|l| l.current(ms))
        {
            hooks.apply(self.id, st, &self.shared.status, &*self.observer);
        }
        if !hooks.next_read.is_some_and(|t| t <= now) || !hooks.main_agent_busy() {
            return;
        }
        hooks.next_read = Some(now + CLAUDE_CHECK);
        if std::mem::take(&mut hooks.hooked) {
            hooks.idle_reads = 0;
            return;
        }
        let update = match file {
            Some(ActivityStatus::None) => {
                hooks.idle_reads += 1;
                if hooks.idle_reads < 2 {
                    return;
                }
                hooks.idle_reads = 0;
                hooks.lane.as_mut().and_then(|l| l.interrupted(ms))
            },
            Some(ActivityStatus::Working) if hooks.asking() => hooks.lane.as_mut().and_then(|l| l.question_answered(ms)),
            _ => {
                hooks.idle_reads = 0;
                None
            },
        };
        if let Some(st) = update {
            hooks.apply(self.id, st, &self.shared.status, &*self.observer);
        }
    }

    /// Tell a program that asked for it when the app's palette changed:
    /// turned from dark to light or back, or (as herdr and Ghostty do) took
    /// other default colors, which the program asks for again (OSC 10 / 11
    /// / 12) on a report.
    fn check_scheme(&mut self) {
        let scheme = Scheme::of(&theme_palette().get());
        if scheme != self.scheme {
            self.scheme = scheme;
            if self.scheme_reports {
                self.writes.push_back((color_scheme_report(scheme.dark).into(), 0));
            }
        }
    }

    fn write(&mut self) -> io::Result<()> {
        while let Some((bytes, done)) = self.writes.front_mut() {
            match self.pty.writer().write(&bytes[*done..]) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    *done += n;
                    if *done == bytes.len() {
                        self.writes.pop_front();
                    }
                },
                Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// End the program and everything in its session (its foreground job,
    /// background jobs in groups of their own), as herdr does: SIGHUP (as
    /// the kernel would on a hangup, which can't come while the UI holds the
    /// PTY too), then SIGTERM, which ends what ignores the hangup (Claude
    /// does) in its own way, then SIGKILL, each after a grace period.
    /// Whether it ended: a program can be stuck past SIGKILL, and this never
    /// waits for one forever.
    #[cfg(unix)]
    fn hang_up(&mut self) -> bool {
        // Already gone (and an adopted program's id maybe someone else's).
        if self.pty.reaped() {
            return true;
        }
        let pid = self.pty.pid();
        // SAFETY: plain syscalls on our program and its PTY.
        let fg = unsafe { libc::tcgetpgrp(self.pty.master().as_raw_fd()) };
        // The child leads its own session.
        let members = tern_term::procs::session_members(pid as u32);
        let signal = |sig| {
            // The child leads its own group too, so its group id is its pid.
            unsafe { libc::kill(-pid, sig) };
            if fg > 0 && fg != pid {
                unsafe { libc::kill(-fg, sig) };
            }
            for &m in &members {
                unsafe { libc::kill(m as libc::pid_t, sig) };
            }
        };
        let mut sink = [0u8; 4096];
        for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGKILL] {
            signal(sig);
            // Stopped jobs only see a signal once continued.
            signal(libc::SIGCONT);
            // Reap it here, so the Pty's drop doesn't wait forever on a
            // program that ignores signals.
            let deadline = Instant::now() + if sig == libc::SIGKILL { KILL_GRACE } else { KILL_GRACE / 2 };
            loop {
                // A program on its way out still writes its last output to
                // the tty, and its exit waits until that's read: read it,
                // or it never ends (and the wait never returns).
                while matches!(self.pty.master().read(&mut sink), Ok(n) if n > 0) {}
                if self.pty.reaped() {
                    // What it ran may outlive it: what is left gets a moment
                    // to go on its own.
                    if sig != libc::SIGKILL {
                        signal(libc::SIGTERM);
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    signal(libc::SIGKILL);
                    return true;
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        false
    }

    /// The program is gone (`code` = its exit status, if known).
    fn finish(mut self, code: Option<i32>) {
        self.report_exit(code);
    }

    /// End a closed program. Closing its pseudoconsole (dropping the PTY)
    /// asks it to; one still starting up ignores that and runs on, keeping
    /// its conhost too, so what's left after a grace period is terminated.
    #[cfg(windows)]
    fn end(self) {
        let tree = tern_term::procs::ProcessTree::open(self.pty.pid());
        self.finish(None);
        tree.end(KILL_GRACE);
    }

    /// Report the end without dropping the PTY, whose drop would wait for a
    /// program that won't end. Its fds and this driver leak.
    #[cfg(unix)]
    fn abandon(mut self) {
        self.report_exit(None);
        std::mem::forget(self);
    }

    fn report_exit(&mut self, code: Option<i32>) {
        let _ = self.pty.deregister(&self.poller);
        {
            let _term = self.term.lock();
            // Locks a panic may have poisoned.
            *self.shared.exited.locked() = Some(code);
            *self.shared.status.locked() = ActivityStatus::None;
            self.emit_marker(&Marker::Exited(code));
        }
        self.observer.exited(self.id, code);
    }
}

impl<P: HostPty> Paused for Driver<P> {
    fn writes(&self) -> Vec<u8> {
        self.writes.iter().flat_map(|(bytes, done)| bytes[*done..].iter().copied()).collect()
    }

    fn scheme_reports(&self) -> bool {
        self.scheme_reports
    }

    fn resume(self: Box<Self>) {
        let id = self.id;
        if let Err(e) = std::thread::Builder::new().name(format!("host {id}")).spawn(move || self.run()) {
            log::error!("host {id}: can't resume: {e}");
        }
    }

    fn forget(self: Box<Self>) {
        std::mem::forget(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Quiet;

    impl Observer for Quiet {
        fn status(&self, _: u64, _: ActivityStatus, _: ActivityStatus) {}
        fn notify(&self, _: u64, _: Option<String>, _: String) {}
        fn exited(&self, _: u64, _: Option<i32>) {}
    }

    fn st(state: TurnState) -> AgentStatus {
        AgentStatus {
            state,
            monitoring: false,
            wakeup: None,
            main_agent: None,
            turn_completed_at: None,
            subagents: vec![],
            session_boundary: false,
            held: Default::default(),
        }
    }

    #[test]
    fn a_seen_turn_stays_seen_until_the_next_one() {
        let (mut hooks, status) = (AgentHooks { seen: true, ..Default::default() }, Mutex::new(ActivityStatus::None));
        // Its hooks tell again that the turn ended (a UI attaching, a
        // notification): not news.
        hooks.apply(1, st(TurnState::Done), &status, &Quiet);
        assert_eq!(*status.lock().unwrap(), ActivityStatus::None);
        // A new turn, and its end, are.
        hooks.apply(1, st(TurnState::Working), &status, &Quiet);
        assert_eq!(*status.lock().unwrap(), ActivityStatus::Working);
        hooks.apply(1, st(TurnState::Done), &status, &Quiet);
        assert_eq!(*status.lock().unwrap(), ActivityStatus::Done);
    }
}
