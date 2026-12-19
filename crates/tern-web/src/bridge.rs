//! One browser page: its WebSocket, and a viewer connection to the daemon
//! of its own. The page views one session at a time.
//!
//! To the page: `hello` (the theme), `sessions` (the list, when it
//! changes), `view` (a view began: the session's size; the bytes that paint
//! its snapshot follow as one binary message), binary messages (the
//! session's output), `resize`, `control` (who has the session: `you`,
//! `desktop` or `viewer`), `exited`, `gone` and `error`. From the page:
//! `view`, `leave` (back to the list), `input`, `resize` (the size that fits
//! its screen) and `drive` (take the session). The page has the session once
//! it sends its size, types or asks: the PTY takes its size and the desktop's
//! typing is dropped, until the desktop takes it back (then only typing or
//! asking takes it again) or the page leaves. Session ids go as strings: they
//! don't fit a JavaScript number.
//!
//! Chats (see [`crate::chat`]): to the page, `chats` (the list, when it
//! changes), `chat` (a chat view began: its entries) and `chat-entries`
//! (the entries from `from` on changed). From the page: `chat` (view one),
//! `say` (a message), `answer` (a permission or a question), `elicit` (a
//! form) and `stop` (the turn).

use std::io::BufReader;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use tern_mux::proto::{ChatInfo, Controller};
use tern_mux::viewer::{ViewEvent, Viewer};
use tern_term::TermSize;
use tern_term::mirror::Marker;
use tern_term::palette::{Palette, PaletteFile};
use tern_term::vt::vte::ansi::Rgb;

use crate::Hooks;
use crate::access::Role;
use crate::chat::{ChatView, QuestionAct};
use crate::ws::{self, Message, Sender};

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum FromPage {
    View {
        #[serde(with = "id_string")]
        id: u64,
    },
    Leave,
    Drive,
    Input {
        d: String,
    },
    Resize {
        cols: u16,
        rows: u16,
        /// One cell in device pixels, for programs that draw images.
        cell_width: u16,
        cell_height: u16,
    },
    Chat {
        #[serde(with = "id_string")]
        id: u64,
    },
    Say {
        text: String,
    },
    Answer {
        request_id: String,
        choice: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        answers: Option<Value>,
    },
    Elicit {
        request_id: String,
        /// None declines.
        #[serde(default)]
        values: Option<Value>,
    },
    Stop,
    /// Stop work running in the background: task `task`, or all of it.
    StopTask {
        #[serde(default)]
        task: Option<String>,
    },
    /// Open or close what a row's `toggle` names (a run, a folded turn):
    /// this page's view only.
    Toggle {
        what: String,
    },
    /// On the question card: one of these.
    Question {
        #[serde(default)]
        pick: Option<usize>,
        #[serde(default)]
        typed: Option<String>,
        #[serde(default)]
        go: Option<usize>,
        #[serde(default)]
        fold: Option<bool>,
        #[serde(default)]
        advance: bool,
        #[serde(default)]
        confirm: bool,
    },
    /// On the form of entry `entry`: a pick, words typed, or its answer.
    Form {
        entry: usize,
        #[serde(default)]
        pick: Option<(usize, Value)>,
        #[serde(default)]
        text: Option<(usize, String)>,
        #[serde(default)]
        submit: Option<bool>,
    },
}

/// Whether a device with `role` may send `msg`: one that only watches
/// can't type, take a session or change its size.
fn allowed(msg: &FromPage, role: Role) -> bool {
    match msg {
        FromPage::View { .. } | FromPage::Leave | FromPage::Chat { .. } | FromPage::Toggle { .. } => true,
        FromPage::Drive
        | FromPage::Input { .. }
        | FromPage::Resize { .. }
        | FromPage::Say { .. }
        | FromPage::Answer { .. }
        | FromPage::Elicit { .. }
        | FromPage::Question { .. }
        | FromPage::Form { .. }
        | FromPage::Stop
        | FromPage::StopTask { .. } => role.may_type(),
    }
}

/// The page's view.
#[derive(Default)]
struct State {
    id: Option<u64>,
    chat: Option<ChatView>,
    /// The chats, as the daemon said last.
    chats: Vec<ChatInfo>,
}

impl State {
    /// Stop viewing.
    fn leave(&mut self, viewer: &Viewer) {
        if let Some(id) = self.id.take() {
            let _ = viewer.unview(id);
        }
        if let Some(c) = self.chat.take() {
            let _ = viewer.unview_chat(c.id);
        }
    }
}

/// Serve a page of a device with `role` (a change of role ends the page).
pub fn serve(mut reader: BufReader<crate::http::Deadline>, sender: Arc<Sender>, mux_dir: &Path, role: Role, hooks: Hooks) {
    let palette = PaletteFile::new(tern_mux::paths::palette_path()).get();
    if sender
        .text(&json!({ "t": "hello", "theme": theme(&palette), "build": tern_mux::paths::build_id(), "role": role }).to_string())
        .is_err()
    {
        return;
    }
    let (viewer, mut stream) = match Viewer::connect(mux_dir) {
        Ok(v) => v,
        Err(e) => {
            let message = match e.kind() {
                std::io::ErrorKind::Unsupported => "Tern's background server is older than this page: quit Tern and start it again".into(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => "Tern isn't running".into(),
                _ => format!("Can't reach Tern's background server: {e}"),
            };
            let _ = sender.text(&json!({ "t": "error", "message": message }).to_string());
            return sender.close();
        },
    };
    let state = Arc::new(Mutex::new(State::default()));
    let daemon = {
        let (viewer, sender, state) = (viewer.clone(), sender.clone(), state.clone());
        std::thread::Builder::new().name("web daemon".into()).spawn(move || {
            while let Some(event) = stream.next() {
                if on_event(event, &viewer, &sender, &state, &hooks).is_err() {
                    break;
                }
            }
            let _ = sender.text(&json!({ "t": "error", "message": "Tern's background server stopped" }).to_string());
            sender.close();
        })
    };
    if daemon.is_err() {
        return sender.close();
    }
    loop {
        let msg = match ws::read_message(&mut reader, &sender) {
            Ok(Message::Text(t)) => t,
            Ok(Message::Binary(_)) => continue,
            Ok(Message::Close) => break,
            Err(e) => {
                log::info!("page: {e}");
                break;
            },
        };
        let msg = match serde_json::from_str::<FromPage>(&msg) {
            Ok(m) => m,
            Err(e) => {
                log::info!("page sent {msg:?}: {e}");
                continue;
            },
        };
        if !allowed(&msg, role) {
            // Not what it typed: that may be a secret.
            log::info!("refused typing from a device that only watches");
            continue;
        }
        let mut st = state.lock().unwrap();
        match msg {
            FromPage::View { id } => {
                st.leave(&viewer);
                st.id = Some(id);
                let _ = viewer.view(id);
            },
            FromPage::Leave => st.leave(&viewer),
            FromPage::Chat { id } => {
                st.leave(&viewer);
                let view = st.chats.iter().find(|c| c.id == id).and_then(ChatView::new);
                let started = match &view {
                    Some(_) => viewer.view_chat(id),
                    None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                };
                match started {
                    Ok(()) => st.chat = view,
                    Err(e) => {
                        drop(st);
                        let message = if e.kind() == std::io::ErrorKind::Unsupported {
                            json!({ "t": "error", "message": "Tern's background server is older than this page: quit Tern and start it again" })
                        } else {
                            json!({ "t": "gone", "id": id.to_string() })
                        };
                        let _ = sender.text(&message.to_string());
                        continue;
                    },
                }
            },
            FromPage::Say { text } => {
                let Some(c) = st.chat.as_mut() else { continue };
                let lines = c.say(&text);
                let (id, changes) = (c.id, c.changes());
                for line in lines {
                    let _ = viewer.chat_input(id, line);
                }
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Answer { request_id, choice, text, answers } => {
                let Some(c) = st.chat.as_mut() else { continue };
                if let Some(line) = c.answer(&request_id, &choice, text, answers) {
                    let _ = viewer.chat_input(c.id, line);
                }
                let changes = c.changes();
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Elicit { request_id, values } => {
                let Some(c) = st.chat.as_mut() else { continue };
                if let Some(line) = c.elicit(&request_id, values) {
                    let _ = viewer.chat_input(c.id, line);
                }
                let changes = c.changes();
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Question { pick, typed, go, fold, advance, confirm } => {
                let Some(c) = st.chat.as_mut() else { continue };
                let act = match (pick, typed, go, fold) {
                    (Some(n), ..) => QuestionAct::Pick(n),
                    (_, Some(t), ..) => QuestionAct::Typed(t),
                    (_, _, Some(g), _) => QuestionAct::Go(g),
                    (_, _, _, Some(f)) => QuestionAct::Fold(f),
                    _ if advance => QuestionAct::Advance,
                    _ if confirm => QuestionAct::Confirm,
                    _ => continue,
                };
                if let Some(line) = c.question(&act) {
                    let _ = viewer.chat_input(c.id, line);
                }
                let changes = c.changes();
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Form { entry, pick, text, submit } => {
                let Some(c) = st.chat.as_mut() else { continue };
                if let Some(line) = c.form(entry, pick, text, submit) {
                    let _ = viewer.chat_input(c.id, line);
                }
                let changes = c.changes();
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Toggle { what } => {
                let Some(c) = st.chat.as_mut() else { continue };
                c.toggle(&what);
                let changes = c.changes();
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Stop => {
                if let Some(c) = st.chat.as_ref()
                    && let Some(line) = c.interrupt()
                {
                    let _ = viewer.chat_input(c.id, line);
                }
            },
            FromPage::StopTask { task } => {
                let Some(c) = st.chat.as_mut() else { continue };
                for line in c.stop_tasks(task.as_deref()) {
                    let _ = viewer.chat_input(c.id, line);
                }
                let changes = c.changes();
                drop(st);
                if let Some(m) = changes {
                    let _ = sender.text(&m.to_string());
                }
            },
            FromPage::Drive => {
                if let Some(id) = st.id {
                    let _ = viewer.drive(id);
                }
            },
            FromPage::Input { d } => {
                if let Some(id) = st.id {
                    let _ = viewer.input(id, d.into_bytes());
                }
            },
            FromPage::Resize { cols, rows, cell_width, cell_height } => {
                if let Some(id) = st.id {
                    let size = TermSize { cols: cols.clamp(10, 500), rows: rows.clamp(3, 300), cell_width, cell_height };
                    let _ = viewer.resize(id, size);
                }
            },
        }
    }
    state.lock().unwrap().leave(&viewer);
    viewer.shutdown();
    sender.close();
}

/// Pass one daemon event on to the page. Errs when the page is gone.
fn on_event(event: ViewEvent, viewer: &Viewer, sender: &Sender, state: &Mutex<State>, hooks: &Hooks) -> std::io::Result<()> {
    let mut st = state.lock().unwrap();
    match event {
        ViewEvent::Chats(list) => {
            let shown: Vec<Value> = list
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id.to_string(),
                        "cwd": c.cwd,
                        "title": c.title,
                        "status": c.status,
                        "agent": c.agent_id().to_string(),
                        "exited": c.exited,
                        "attached": c.attached,
                    })
                })
                .collect();
            st.chats = list;
            drop(st);
            sender.text(&json!({ "t": "chats", "list": shown }).to_string())
        },
        ViewEvent::ChatViewing { id, started, lines, exited } => {
            let Some(c) = st.chat.as_mut().filter(|c| c.id == id) else { return Ok(()) };
            let mut m = c.viewing(started, &lines, exited.as_ref(), hooks);
            m["id"] = id.to_string().into();
            drop(st);
            sender.text(&m.to_string())
        },
        ViewEvent::ChatLine { id, line } => {
            let Some(c) = st.chat.as_mut().filter(|c| c.id == id) else { return Ok(()) };
            let changes = c.line(&line);
            drop(st);
            changes.map_or(Ok(()), |m| sender.text(&m.to_string()))
        },
        ViewEvent::ChatExited { id, exit } => {
            let Some(c) = st.chat.as_mut().filter(|c| c.id == id) else { return Ok(()) };
            let changes = c.exited(&exit);
            drop(st);
            changes.map_or(Ok(()), |m| sender.text(&m.to_string()))
        },
        ViewEvent::NotFound { id } if st.chat.as_ref().is_some_and(|c| c.id == id) => {
            st.chat = None;
            drop(st);
            sender.text(&json!({ "t": "gone", "id": id.to_string() }).to_string())
        },
        ViewEvent::Sessions(list) => {
            drop(st);
            let list: Vec<_> = list
                .iter()
                .map(|s| {
                    let mut v = serde_json::to_value(s).unwrap_or_default();
                    v["id"] = s.id.to_string().into();
                    v
                })
                .collect();
            sender.text(&json!({ "t": "sessions", "list": list }).to_string())
        },
        ViewEvent::Viewing { id, snapshot } if st.id == Some(id) => {
            drop(st);
            let s = snapshot.size;
            sender
                .text(&json!({ "t": "view", "id": id.to_string(), "cols": s.cols, "rows": s.rows, "title": snapshot.title }).to_string())?;
            sender.binary(&tern_term::replay::to_vt(&snapshot))
        },
        ViewEvent::Output { id, bytes } if st.id == Some(id) => {
            drop(st);
            sender.binary(&bytes)
        },
        ViewEvent::Marker { id, marker } if st.id == Some(id) => match marker {
            Marker::Resized(s) => {
                drop(st);
                sender.text(&json!({ "t": "resize", "cols": s.cols, "rows": s.rows }).to_string())
            },
            Marker::SyncFlush => Ok(()),
            Marker::Exited(code) => {
                drop(st);
                sender.text(&json!({ "t": "exited", "code": code }).to_string())
            },
        },
        // Fell behind: start again from a fresh snapshot.
        ViewEvent::Lagged { id } if st.id == Some(id) => {
            let _ = viewer.view(id);
            Ok(())
        },
        ViewEvent::Control { id, by } if st.id == Some(id) => {
            drop(st);
            let by = match by {
                Controller::You => "you",
                Controller::Desktop => "desktop",
                Controller::Viewer => "viewer",
            };
            sender.text(&json!({ "t": "control", "by": by }).to_string())
        },
        ViewEvent::NotFound { id } if st.id == Some(id) => {
            st.id = None;
            drop(st);
            sender.text(&json!({ "t": "gone", "id": id.to_string() }).to_string())
        },
        // For a session the page no longer views.
        _ => Ok(()),
    }
}

mod id_string {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

/// The app's palette as an xterm.js theme.
fn theme(p: &Palette) -> serde_json::Value {
    const NAMES: [&str; 16] = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "brightBlack",
        "brightRed",
        "brightGreen",
        "brightYellow",
        "brightBlue",
        "brightMagenta",
        "brightCyan",
        "brightWhite",
    ];
    let mut t = serde_json::Map::new();
    for (name, c) in NAMES.iter().zip(p.ansi()) {
        t.insert((*name).into(), hex(c).into());
    }
    t.insert("foreground".into(), hex(p.foreground).into());
    t.insert("background".into(), hex(p.background).into());
    t.insert("cursor".into(), hex(p.cursor).into());
    t.insert("cursorAccent".into(), hex(p.background).into());
    t.insert("selectionBackground".into(), hex(p.selection).into());
    t.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_page_sends() {
        let m: FromPage = serde_json::from_str(r#"{"t":"view","id":"9223372036854775807"}"#).unwrap();
        assert!(matches!(m, FromPage::View { id: 9223372036854775807 }));
        assert!(matches!(serde_json::from_str(r#"{"t":"leave"}"#).unwrap(), FromPage::Leave));
        assert!(matches!(serde_json::from_str(r#"{"t":"drive"}"#).unwrap(), FromPage::Drive));
        let m: FromPage = serde_json::from_str(r#"{"t":"input","d":"ls\r"}"#).unwrap();
        assert!(matches!(m, FromPage::Input { d } if d == "ls\r"));
        let m: FromPage = serde_json::from_str(r#"{"t":"resize","cols":45,"rows":30,"cell_width":24,"cell_height":45}"#).unwrap();
        assert!(matches!(m, FromPage::Resize { cols: 45, rows: 30, cell_width: 24, cell_height: 45 }));
        assert!(serde_json::from_str::<FromPage>(r#"{"t":"view","id":12}"#).is_err());
    }

    #[test]
    fn a_viewer_only_watches() {
        let m = |j: &str| serde_json::from_str::<FromPage>(j).unwrap();
        let typing = [
            m(r#"{"t":"input","d":"rm -rf ~\r"}"#),
            m(r#"{"t":"drive"}"#),
            m(r#"{"t":"stoptask","task":"a1"}"#),
            m(r#"{"t":"resize","cols":45,"rows":30,"cell_width":24,"cell_height":45}"#),
        ];
        let watching = [m(r#"{"t":"view","id":"1"}"#), m(r#"{"t":"leave"}"#)];
        for msg in &typing {
            assert!(!allowed(msg, Role::View));
            assert!(allowed(msg, Role::Drive));
        }
        for msg in &watching {
            assert!(allowed(msg, Role::View));
        }
    }

    #[test]
    fn theme_has_every_color() {
        let t = theme(&Palette::default());
        for k in ["black", "brightWhite", "foreground", "background", "cursor", "selectionBackground"] {
            assert!(t[k].as_str().is_some_and(|c| c.starts_with('#') && c.len() == 7), "{k}");
        }
    }
}
