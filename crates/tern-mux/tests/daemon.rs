// The scripts are sh; `windows.rs` covers Windows.
#![cfg(unix)]

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tern_mux::client::{MuxClient, Open, RemoteSession};
use tern_mux::paths;
use tern_mux::proto::{self, ClientMsg, MAJOR, MINOR, ServerMsg};
use tern_mux::server::{ServeOpts, serve};
use tern_term::vt::grid::Dimensions;
use tern_term::vt::index::Line;
use tern_term::{TermEvent, TermSize};

mod common;
use common::*;

/// A raw observer connection: Hello as an observer, read the daemon's Hello.
fn observer(dir: &Path) -> (UnixStream, proto::FrameReader) {
    let mut raw = UnixStream::connect(paths::socket_path(dir)).unwrap();
    proto::write_frame(&mut raw, &ClientMsg::Hello { major: MAJOR, minor: MINOR, app_version: "t".into(), role: proto::Role::Observer })
        .unwrap();
    let mut r = proto::FrameReader::new(raw.try_clone().unwrap(), proto::MAX_SERVER_FRAME);
    assert!(matches!(r.read::<ServerMsg>().unwrap(), Some(ServerMsg::Hello { minor: MINOR, .. })));
    raw.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    (raw, r)
}

/// The next `SessionsChanged` list.
fn next_list(r: &mut proto::FrameReader) -> Vec<proto::SessionInfo> {
    loop {
        match r.read::<ServerMsg>().unwrap() {
            Some(ServerMsg::SessionsChanged { list }) => return list,
            Some(_) => continue,
            None => panic!("connection ended"),
        }
    }
}

fn screen(s: &RemoteSession) -> String {
    let term = s.term().lock();
    let g = term.grid();
    (0..g.screen_lines() as i32)
        .map(|l| g[Line(l)].into_iter().map(|c| c.c).collect::<String>().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[test]
fn spawn_detach_reattach() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink1, ev1) = sink();
    let s = c.open(
        Open::Spawn { cfg: sh("echo before; read x; echo after:$x; read y"), hook: false, seed: None, agent: None },
        SIZE,
        1000,
        sink1,
    );
    wait_until("ready", || ready_id(&ev1).is_some());
    wait_until("output", || screen(&s).contains("before"));
    let id = s.id().unwrap();
    let pid = c.list().unwrap().iter().find(|i| i.id == id).unwrap().pid;
    assert!(s.foreground_programs().iter().any(|p| p == "sh"), "{:?}", s.foreground_programs());
    drop(s); // detach

    // A new UI process: new connection.
    drop(c);
    let c = client(&d.dir);
    let (sink2, ev2) = sink();
    let s = c.open(Open::Attach { id }, SIZE, 1000, sink2);
    wait_until("reattached", || ready_id(&ev2) == Some(id));
    assert!(screen(&s).contains("before"), "{}", screen(&s));
    s.write(b"x\n".to_vec());
    wait_until("after", || screen(&s).contains("after:x"));
    assert!(alive(pid));
    let info = c.list().unwrap();
    assert_eq!(info.iter().find(|i| i.id == id).map(|i| i.pid), Some(pid));

    s.close();
    wait_until("killed", || !alive(pid) || c.list().unwrap().is_empty());
    assert!(c.list().unwrap().iter().all(|i| i.id != id));
}

#[test]
fn unknown_session_is_not_found() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let _s = c.open(Open::Attach { id: 12345 }, SIZE, 1000, sink);
    wait_until("not found", || ev.lock().unwrap().iter().any(|e| matches!(e, TermEvent::NotFound)));
}

#[test]
fn spawn_error_is_reported() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let mut cfg = sh("true");
    cfg.cwd = Some("/nonexistent/dir".into());
    let _s = c.open(Open::Spawn { cfg, hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("error", || ev.lock().unwrap().iter().any(|e| matches!(e, TermEvent::SpawnError(_) | TermEvent::Ready { .. })));
}

#[test]
fn hook_settings_are_substituted() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(Open::Spawn { cfg: sh("cat {tern-settings}; read x"), hook: true, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    let token = ev.lock().unwrap().iter().find_map(|e| match e {
        TermEvent::Ready { token, .. } => token.clone(),
        _ => None,
    });
    assert!(token.is_some());
    wait_until("settings json", || screen(&s).contains("hooks"));
    s.close();
}

#[test]
fn codex_tab_gets_its_hook_args() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_codex("0.166.0");
    let s = c.open(codex_tab(&path, r#"echo "[$1 $2]"; printf '%s\n' "$3" | cut -c1-20; read x"#), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("hook args", || screen(&s).contains("[--no-daemon -c]") && screen(&s).contains("hooks={SessionStart"));
    s.close();
}

#[test]
fn an_old_codex_runs_without_hooks() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_codex("0.100.0");
    let s = c.open(codex_tab(&path, r#"echo "args:$#"; read x"#), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("no args", || screen(&s).contains("args:0"));
    let id = s.id().unwrap();
    assert!(c.list().unwrap().iter().any(|i| i.id == id && i.agent.is_none()));
    s.close();
}

#[test]
fn a_codex_that_cant_be_found_runs_without_hooks() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(codex_tab("/usr/bin:/bin", r#"echo "args:$#"; read x"#), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("no args", || screen(&s).contains("args:0"));
    s.close();
}

#[test]
fn an_opencode_tab_runs_standalone_with_the_plugin() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_opencode("2.0.30");
    let script = r#"echo "[$*]"; echo "file:${TERN_OPENCODE_HOOK_FILE:+set}"; [ -f "$(printf %s "$OPENCODE_CONFIG_CONTENT" | sed -n 's/.*"plugins":\["\([^"]*\)".*/\1/p')/package.json" ] && echo plugin-there; read x"#;
    let s = c.open(opencode_tab(&path, script), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("launch", || {
        screen(&s).contains("[--standalone]") && screen(&s).contains("file:set") && screen(&s).contains("plugin-there")
    });
    let id = s.id().unwrap();
    assert!(c.list().unwrap().iter().any(|i| i.id == id && i.agent.as_deref() == Some("opencode")));
    s.close();
}

#[test]
fn an_old_opencode_runs_plain() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_opencode("1.14.0");
    let s = c.open(
        opencode_tab(&path, r#"echo "args:$# content:${OPENCODE_CONFIG_CONTENT:-none} file:${TERN_OPENCODE_HOOK_FILE:-none}"; read x"#),
        SIZE,
        1000,
        sink,
    );
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("plain", || screen(&s).contains("args:0 content:none file:none"));
    s.close();
}

#[test]
fn an_opencode_that_says_nothing_runs_plain() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_opencode("");
    let s = c.open(opencode_tab(&path, r#"echo "args:$#"; read x"#), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("plain", || screen(&s).contains("args:0"));
    s.close();
}

#[test]
fn a_users_broken_config_content_runs_plain() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_opencode("2.0.30");
    let mut open = opencode_tab(&path, r#"echo "args:$# content:$OPENCODE_CONFIG_CONTENT"; read x"#);
    if let tern_mux::client::Open::Spawn { cfg, .. } = &mut open {
        cfg.env.insert("OPENCODE_CONFIG_CONTENT".into(), "{oops".into());
    }
    let s = c.open(open, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("plain", || screen(&s).contains("args:0 content:{oops"));
    s.close();
}

#[test]
fn a_users_config_content_is_added_to() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_opencode("2.0.30");
    let mut open = opencode_tab(&path, r#"printf 'c:%s\n' "$OPENCODE_CONFIG_CONTENT" | cut -c1-30; read x"#);
    if let tern_mux::client::Open::Spawn { cfg, .. } = &mut open {
        cfg.env.insert("OPENCODE_CONFIG_CONTENT".into(), r#"{"model":"a/b"}"#.into());
    }
    let s = c.open(open, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("kept", || screen(&s).contains(r#"c:{"model":"a/b","plugins":["#));
    s.close();
}

#[test]
fn an_opencode_event_tells_its_tabs_session_and_a_stop_past_the_limit_steers() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let (_dir, path) = fake_opencode("2.0.30");
    let post = |kind: &str, data: &str| {
        format!(
            r#"curl -s -X POST -H 'content-type: application/json' -d '{{"hook_event_name":"OpenCode","type":"{kind}","data":{data}}}' "$url"; echo; "#
        )
    };
    let url = r#"url=$(sed -n 's/.*"hook_url":"\([^"]*\)".*/\1/p' "$TERN_OPENCODE_HOOK_FILE"); "#;
    let step = |tokens: u32| {
        format!(
            r#"curl -s -X POST -d '{{"hook_event_name":"OpenCode","type":"session.step.ended","window":100,"data":{{"sessionID":"ses_1","tokens":{{"input":{tokens}}}}}}}' "$url"; echo; "#
        )
    };
    let script = format!(
        "{url}{}{}read x; {}{}read y",
        post("session.created", r#"{"sessionID":"ses_1"}"#),
        step(10),
        step(90),
        post("session.execution.succeeded", r#"{"sessionID":"ses_1"}"#),
    );
    let s = c.open(opencode_tab(&path, &script), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    wait_until("session", || c.list().unwrap().iter().any(|i| i.id == id && i.agent_session.as_deref() == Some("ses_1")));
    c.set_context_guard(id, 50, false);
    s.write(b"\n");
    wait_until("steer", || screen(&s).contains(r#"{"steer":{"#) && screen(&s).contains(r#""resume":true"#));
    s.close();
}

#[test]
fn a_codex_hook_reaches_its_own_tab() {
    use tern_term::agent_status::TurnState;
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (_dir, path) = fake_codex("0.166.0");
    let post = r#"curl -s -X POST -H 'content-type: application/json' -d '{"hook_event_name":"UserPromptSubmit","prompt":"hi","session_id":"codex-1"}' "$url" >/dev/null; "#;
    let (sink_a, ev_a) = sink();
    let a = c.open(codex_tab(&path, &format!("{CODEX_URL}{post}read x")), SIZE, 1000, sink_a);
    let (sink_b, ev_b) = sink();
    let b = c.open(codex_tab(&path, "read x"), SIZE, 1000, sink_b);
    wait_until("ready", || ready_id(&ev_a).is_some() && ready_id(&ev_b).is_some());
    let id = a.id().unwrap();
    wait_until("session", || {
        c.list()
            .unwrap()
            .iter()
            .any(|i| i.id == id && !i.claude && i.agent.as_deref() == Some("codex") && i.agent_session.as_deref() == Some("codex-1"))
    });
    wait_until("status", || agent_statuses(&ev_a).last().is_some_and(|s| s.state == TurnState::Working));
    assert!(agent_statuses(&ev_b).is_empty());
    a.close();
    b.close();
}

/// A rollout that has `total` tokens in a window of 258400.
fn rollout_at(path: &Path, total: u64) {
    let line = format!(
        r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"total_tokens":{total}}},"model_context_window":258400}}}}}}"#
    );
    std::fs::write(path, format!("{line}\n")).unwrap();
}

#[test]
fn codex_guard_reads_its_rollout_on_each_hook() {
    let d = daemon(Duration::from_secs(60));
    let got: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let seen = got.clone();
    let hooks: tern_mux::client::HookSink = Arc::new(move |_, body| seen.lock().unwrap().push(serde_json::from_slice(&body).unwrap()));
    let c = MuxClient::connect(&d.dir, false, hooks, Arc::new(|_| {})).unwrap();
    let (sink, ev) = sink();
    let (dir, path) = fake_codex("0.166.0");
    let rollout = dir.path().join("rollout.jsonl");
    rollout_at(&rollout, 36_640);
    let body = format!(
        r#"{{"hook_event_name":"Stop","session_id":"s","transcript_path":"{}","last_assistant_message":"done"}}"#,
        rollout.display()
    );
    let stop = format!(r#"curl -s -X POST -H 'content-type: application/json' -d '{body}' "$url"; echo; "#);
    let s = c.open(codex_tab(&path, &format!("{CODEX_URL}read x; {stop}read y; {stop}read z")), SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    c.set_context_guard(id, 50, false);
    c.list().unwrap(); // After the guard, on the same connection.
    s.write(b"\n".to_vec());
    wait_until("under its limit", || screen(&s).lines().any(|l| l == "{}"));
    assert!(!screen(&s).contains("decision"));
    // Past the limit by the time of the next hook.
    rollout_at(&rollout, 160_000);
    s.write(b"\n".to_vec());
    wait_until("asked for a handoff", || screen(&s).contains(r#""decision":"block""#));
    let percents = || -> Vec<u64> {
        let seen = got.lock().unwrap();
        let lines = seen.iter().filter(|v| v["hook_event_name"] == tern_bridge::statusline::EVENT);
        lines.filter_map(|v| v.pointer("/context_window/used_percentage")?.as_f64()).map(|p| p as u64).collect()
    };
    wait_until("the UI has the readings", || percents().len() >= 2);
    assert_eq!(percents(), [10, 60]);
    assert!(
        got.lock()
            .unwrap()
            .iter()
            .all(|v| v["hook_event_name"] != tern_bridge::statusline::EVENT || v["context_window"]["context_window_size"] == 258_400)
    );
    s.close();
}

#[test]
fn exit_survives_detach() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink1, ev1) = sink();
    let s = c.open(Open::Spawn { cfg: sh("read x; exit 4"), hook: false, seed: None, agent: None }, SIZE, 1000, sink1);
    wait_until("ready", || ready_id(&ev1).is_some());
    let id = s.id().unwrap();
    drop(s);
    // The program ends while no one is attached.
    let (sink2, ev2) = sink();
    let s = c.open(Open::Attach { id }, SIZE, 1000, sink2);
    wait_until("ready again", || ready_id(&ev2).is_some());
    s.write(b"\n".to_vec());
    wait_until("exit", || ev2.lock().unwrap().iter().any(|e| matches!(e, TermEvent::Exit(Some(4)))));
    assert!(c.list().unwrap().iter().find(|i| i.id == id).unwrap().exited);
}

#[test]
fn server_loss_ends_sessions() {
    let d = daemon(Duration::from_millis(300));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(Open::Spawn { cfg: sh("read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    // Kill the connection from the server side: the daemon process of a real
    // run would have died; here, close all its sessions and let it idle out.
    s.close();
    drop(c);
    let mut d = d;
    d.thread.take().unwrap().join().unwrap().unwrap();
    assert!(!paths::socket_path(&d.dir).exists());
}

#[test]
fn second_daemon_refuses_the_dir() {
    let d = daemon(Duration::from_secs(60));
    let opts = ServeOpts {
        idle_exit: Duration::from_secs(1),
        notifications: false,
        run_root: d.dir.join("run2"),
        hooks: false,
        max_queued: 1 << 20,
        max_queued_session: usize::MAX,
        #[cfg(unix)]
        successor: None,
    };
    assert_eq!(serve(&d.dir, opts).unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
}

#[test]
fn slow_client_is_dropped() {
    let d = daemon(Duration::from_secs(60));
    // A client that attaches to a flood and never reads.
    let mut raw = UnixStream::connect(paths::socket_path(&d.dir)).unwrap();
    // Now: on macOS setting it fails (EINVAL) once the daemon has dropped it.
    raw.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    proto::write_frame(&mut raw, &ClientMsg::Hello { major: MAJOR, minor: MINOR, app_version: "t".into(), role: proto::Role::Ui }).unwrap();
    proto::write_frame(
        &mut raw,
        &ClientMsg::Spawn { req: 1, cfg: sh("yes 0123456789012345678901234567890123456789"), hook: false, seed: None, agent: None },
    )
    .unwrap();
    raw.flush().unwrap();
    // A well-behaved client keeps working meanwhile.
    let c = client(&d.dir);
    wait_until("flood session", || !c.list().unwrap().is_empty());
    let (sink, ev) = sink();
    let s = c.open(Open::Spawn { cfg: sh("echo fine; read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("output", || screen(&s).contains("fine"));
    // The stalled one gets disconnected once it is 1 MiB behind: after a
    // while, reading finds what the kernel buffered, then the end.
    std::thread::sleep(Duration::from_secs(3));
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0usize;
    loop {
        match std::io::Read::read(&mut raw, &mut buf) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) => panic!("still connected after {total} bytes: {e}"),
        }
        assert!(total < 32 << 20, "still streaming");
    }
    for i in c.list().unwrap() {
        c.close(i.id);
    }
    s.close();
}

#[test]
fn connector_keeps_one_connection() {
    let d = daemon(Duration::from_secs(60));
    let conn = tern_mux::client::Connector::new(d.dir.clone(), false, Arc::new(|_, _| {}), Arc::new(|_| {}));
    assert!(!conn.connected());
    let (sink, ev) = sink();
    let s = conn.get().unwrap().open(Open::Spawn { cfg: sh("read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    assert!(conn.connected());
    // Same connection: the session is visible to the next `get`.
    assert!(conn.get().unwrap().list().unwrap().iter().any(|i| Some(i.id) == s.id()));
    s.close();
}

#[test]
fn connector_without_daemon_fails() {
    let tmp = tempfile::Builder::new().prefix("tm").tempdir_in("/tmp").unwrap();
    let conn = tern_mux::client::Connector::new(tmp.path().to_owned(), false, Arc::new(|_, _| {}), Arc::new(|_| {}));
    assert!(conn.get().is_err());
}

#[test]
fn attach_to_an_exited_session_reports_the_exit() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink1, ev1) = sink();
    let s = c.open(Open::Spawn { cfg: sh("echo bye; sleep 0.3; exit 5"), hook: false, seed: None, agent: None }, SIZE, 1000, sink1);
    wait_until("ready", || ready_id(&ev1).is_some());
    let id = s.id().unwrap();
    drop(s);
    wait_until("exited", || c.list().unwrap().iter().any(|i| i.id == id && i.exited));
    let (sink2, ev2) = sink();
    let s = c.open(Open::Attach { id }, SIZE, 1000, sink2);
    wait_until("exit event", || ev2.lock().unwrap().iter().any(|e| matches!(e, TermEvent::Exit(Some(5)))));
    assert!(screen(&s).contains("bye"));
    s.close();
}

#[test]
fn closing_before_the_reply_ends_the_session() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink1, _ev1) = sink();
    let s = c.open(Open::Spawn { cfg: sh("read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink1);
    s.close(); // before `Attached` came back
    let (sink2, _ev2) = sink();
    let s2 = c.open(Open::Spawn { cfg: sh("read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink2);
    drop(s2); // dropped before the reply: detached, still listed
    wait_until("only the dropped one left", || {
        let l = c.list().unwrap();
        l.len() == 1 && !l[0].exited
    });
    for i in c.list().unwrap() {
        c.close(i.id);
    }
}

#[test]
fn size_set_before_the_reply_wins() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink1, ev1) = sink();
    let s = c.open(Open::Spawn { cfg: sh("read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink1);
    wait_until("ready", || ready_id(&ev1).is_some());
    let id = s.id().unwrap();
    drop(s);
    // Reattach at a passing size, then settle back at the old one before
    // the daemon answers.
    let (sink2, ev2) = sink();
    let s = c.open(Open::Attach { id }, TermSize { cols: 90, rows: 30, ..SIZE }, 1000, sink2);
    s.resize(SIZE);
    wait_until("ready", || ready_id(&ev2).is_some());
    std::thread::sleep(Duration::from_millis(300));
    let cols = s.term().lock().columns();
    let rows = s.term().lock().screen_lines();
    assert_eq!((cols, rows), (SIZE.cols as usize, SIZE.rows as usize));
    s.close();
}

#[test]
fn dropped_connection_reports_loss_and_lets_go_of_the_pty() {
    // A daemon that drops a client as soon as more than its hello is
    // queued for it (PTY reads come in ~1 KiB chunks).
    let d = daemon_with(Duration::from_secs(60), 200, usize::MAX);
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(
        Open::Spawn { cfg: sh("sleep 0.5; head -c 2000000 /dev/zero | tr '\\0' x; read x"), hook: false, seed: None, agent: None },
        SIZE,
        1000,
        sink,
    );
    wait_until("server lost", || ev.lock().unwrap().iter().any(|e| matches!(e, TermEvent::ServerLost)));
    assert!(s.foreground_programs().is_empty(), "still holds the PTY");
    assert!(!c.alive());
}

#[test]
fn lagging_session_is_detached_alone() {
    // Any output frame puts a session over the limit; the connection's is
    // out of reach.
    let d = daemon_with(Duration::from_secs(60), usize::MAX, 200);
    let c = client(&d.dir);
    let (sink_a, ev_a) = sink();
    let a = c.open(Open::Spawn { cfg: sh("read x; echo got:$x; read y"), hook: false, seed: None, agent: None }, SIZE, 1000, sink_a);
    wait_until("a ready", || ready_id(&ev_a).is_some());
    let (sink_b, ev_b) = sink();
    let b = c.open(
        Open::Spawn {
            cfg: sh("sleep 0.3; head -c 5000 /dev/zero | tr '\\0' x; echo; echo flood; read x"),
            hook: false,
            seed: None,
            agent: None,
        },
        SIZE,
        1000,
        sink_b,
    );
    wait_until("b lost", || ev_b.lock().unwrap().iter().any(|e| matches!(e, TermEvent::ServerLost)));
    assert!(c.alive());
    assert!(!ev_a.lock().unwrap().iter().any(|e| matches!(e, TermEvent::ServerLost)));
    let id_b = b.id().unwrap();
    drop(b); // as the tab does before reattaching

    // The other tab is untouched (its one small read stays under the limit).
    a.write(b"y\n".to_vec());
    wait_until("a echoes", || screen(&a).contains("got:y"));

    // The lagging one comes back from a snapshot that has what it skipped.
    let (sink_b, ev_b) = sink();
    let b = c.open(Open::Attach { id: id_b }, SIZE, 1000, sink_b);
    wait_until("b back", || ready_id(&ev_b) == Some(id_b));
    assert!(screen(&b).contains("flood"), "{}", screen(&b));
    b.close();
    a.close();
}

#[test]
fn input_before_the_reply_is_kept() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(Open::Spawn { cfg: sh("read x; echo got:$x; read y"), hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    s.write(b"early\n".to_vec()); // before `Attached` came back
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("echo", || screen(&s).contains("got:early"));
    s.close();
}

#[test]
fn big_input_goes_in_pieces() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let out = d.dir.join("got");
    let s = c.open(
        Open::Spawn { cfg: sh(&format!("stty raw -echo; head -c 20000000 > {}", out.display())), hook: false, seed: None, agent: None },
        SIZE,
        1000,
        sink,
    );
    wait_until("ready", || ready_id(&ev).is_some());
    std::thread::sleep(Duration::from_millis(200));
    // Over the daemon's 16 MiB frame limit as one message.
    s.write(vec![b'x'; 20_000_000]);
    wait_until("all of it", || std::fs::metadata(&out).is_ok_and(|m| m.len() == 20_000_000));
    assert!(c.alive());
    s.close();
}

#[test]
fn closing_ends_the_foreground_job() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let pidfile = d.dir.join("job");
    // An interactive shell running a job that ignores SIGHUP, in its own
    // process group.
    let mut cfg = sh("");
    cfg.args = vec!["-i".into()];
    cfg.env.insert("PS1".into(), "$ ".into());
    let s = c.open(Open::Spawn { cfg, hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    s.write(format!("sh -c 'trap \"\" HUP; echo $$ > {}; while :; do sleep 0.1; done'\n", pidfile.display()).into_bytes());
    wait_until("job", || std::fs::read_to_string(&pidfile).is_ok_and(|p| p.ends_with('\n')));
    let job: u32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(alive(job));
    s.close();
    wait_until("job ended", || !alive(job));
}

/// The daemon process of `sigterm_ends_programs_that_ignore_the_hangup`:
/// this test binary run again with the folder to serve. Does nothing
/// otherwise.
#[test]
fn sigterm_daemon_process() {
    let Some(dir) = std::env::var_os("TERN_TEST_SIGTERM_DIR") else { return };
    let dir = std::path::PathBuf::from(dir);
    tern_mux::server::catch_sigterm().unwrap();
    let opts = ServeOpts {
        idle_exit: Duration::from_secs(60),
        notifications: false,
        run_root: dir.with_file_name("run"),
        hooks: false,
        max_queued: tern_mux::server::MAX_QUEUED,
        max_queued_session: tern_mux::server::MAX_QUEUED_SESSION,
        successor: None,
    };
    serve(&dir, opts).unwrap();
    std::process::exit(0);
}

#[test]
fn sigterm_ends_programs_that_ignore_the_hangup() {
    let tmp = short_tempdir();
    let dir = tmp.path().join("m");
    let mut daemon = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["sigterm_daemon_process", "--exact", "--nocapture", "--test-threads=1"])
        .env("TERN_TEST_SIGTERM_DIR", &dir)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_until("socket", || UnixStream::connect(paths::socket_path(&dir)).is_ok());
    let c = client(&dir);
    let (sink, ev) = sink();
    let pidfile = tmp.path().join("pid");
    // As Claude does: the hangup a closed PTY sends doesn't end it.
    let cfg = sh(&format!("trap '' HUP; echo $$ > {}; while :; do sleep 0.1; done", pidfile.display()));
    let _s = c.open(Open::Spawn { cfg, hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("pid", || std::fs::read_to_string(&pidfile).is_ok_and(|p| p.ends_with('\n')));
    let program: u32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(alive(program));

    unsafe { libc::kill(daemon.id() as i32, libc::SIGTERM) };
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            break status;
        }
        assert!(std::time::Instant::now() < deadline, "the daemon didn't exit");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status}");
    // It took its program with it, and its socket.
    assert!(!alive(program));
    assert!(!paths::socket_path(&dir).exists());
}

#[test]
fn closing_ends_a_background_job_in_a_group_of_its_own() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let pidfile = d.dir.join("job");
    // With job control a background job leads a group of its own: not the
    // shell's, nor the foreground one.
    let script = format!("set -m; sh -c 'trap \"\" HUP; echo $$ > {}; while :; do sleep 0.1; done' & wait", pidfile.display());
    let s = c.open(Open::Spawn { cfg: sh(&script), hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    wait_until("job", || std::fs::read_to_string(&pidfile).is_ok_and(|p| p.ends_with('\n')));
    let job: u32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(alive(job));
    s.close();
    wait_until("job ended", || !alive(job));
}

#[test]
fn a_deleted_folder_is_made_again_and_its_programs_stay_reachable() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(Open::Spawn { cfg: sh("echo up; read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    drop(s);
    drop(c);
    // A cleaner empties the caches.
    std::fs::remove_dir_all(&d.dir).unwrap();
    wait_until("socket again", || UnixStream::connect(paths::socket_path(&d.dir)).is_ok());
    let c = client(&d.dir);
    assert!(c.list().unwrap().iter().any(|i| i.id == id && !i.exited));
    // And it holds the folder: a second daemon is refused.
    let opts = ServeOpts {
        idle_exit: Duration::from_secs(1),
        notifications: false,
        run_root: d.dir.with_file_name("run2"),
        hooks: false,
        max_queued: 1 << 20,
        max_queued_session: usize::MAX,
        successor: None,
    };
    assert_eq!(serve(&d.dir, opts).unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
}

#[test]
fn programs_a_dead_daemon_left_are_ended_by_the_next() {
    use std::os::unix::process::CommandExt;
    let tmp = short_tempdir();
    let dir = tmp.path().join("m");
    paths::ensure_private_dir(&dir).unwrap();
    // As a daemon's program is left by its `kill -9`: its own session, and
    // the hangup doesn't end it.
    let mut cmd = std::process::Command::new("/bin/sh");
    // Its output not the test's, so one left behind doesn't hold the run.
    cmd.args(["-c", "trap '' HUP; while :; do sleep 0.1; done"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    unsafe { cmd.pre_exec(|| (libc::setsid() >= 0).then_some(()).ok_or_else(std::io::Error::last_os_error)) };
    struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut orphan = Reap(cmd.spawn().unwrap());
    let orphan_id = orphan.0.id();
    let token = tern_term::procs::start_token(orphan_id).unwrap();
    // One that has gone, and whose id may be another process's now.
    std::fs::write(paths::programs_path(&dir), format!("{orphan_id} {token}\n{} 1\n", std::process::id())).unwrap();
    let opts = ServeOpts {
        idle_exit: Duration::from_secs(60),
        notifications: false,
        run_root: tmp.path().join("run"),
        hooks: false,
        max_queued: 1 << 20,
        max_queued_session: usize::MAX,
        successor: None,
    };
    let d = dir.clone();
    std::thread::spawn(move || serve(&d, opts));
    wait_until("orphan ended", || orphan.0.try_wait().unwrap().is_some());
    // This process isn't the one recorded under its id: left alone.
    assert!(alive(std::process::id()));
}

#[test]
fn another_majors_daemon_does_not_block_this_one() {
    use std::os::fd::AsRawFd;
    let tmp = tempfile::Builder::new().prefix("tm").tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("m");
    paths::ensure_private_dir(&dir).unwrap();
    // An older Tern's daemon holds its lock (and runs its programs).
    let other = std::fs::File::create(dir.join(format!("server-{}.lock", MAJOR + 1))).unwrap();
    assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    let old = std::fs::File::create(dir.join("server.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(old.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    let opts = ServeOpts {
        idle_exit: Duration::from_millis(200),
        notifications: false,
        run_root: tmp.path().join("run"),
        hooks: false,
        max_queued: 1 << 20,
        max_queued_session: usize::MAX,
        #[cfg(unix)]
        successor: None,
    };
    serve(&dir, opts).unwrap();
}

#[test]
fn observer_does_not_keep_the_daemon_alive() {
    let mut d = daemon(Duration::from_millis(300));
    let (_raw, _r) = observer(&d.dir);
    let t = d.thread.take().unwrap();
    wait_until("idle exit with an observer connected", || t.is_finished());
    t.join().unwrap().unwrap();
}

#[test]
fn watch_gets_the_list_and_its_changes() {
    let d = daemon(Duration::from_secs(60));
    let (mut raw, mut r) = observer(&d.dir);
    proto::write_frame(&mut raw, &ClientMsg::Watch).unwrap();
    assert!(next_list(&mut r).is_empty());
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(Open::Spawn { cfg: sh("read x; exit 3"), hook: true, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    let list = loop {
        let l = next_list(&mut r);
        if l.iter().any(|i| i.id == id && i.attached) {
            break l;
        }
    };
    assert!(list[0].claude, "spawned with a hook token");
    s.write(b"\n".to_vec());
    while !next_list(&mut r).iter().any(|i| i.id == id && i.exited) {}
    drop(s); // detach
    while next_list(&mut r).iter().any(|i| i.id == id && i.attached) {}
    c.close(id);
    while !next_list(&mut r).is_empty() {}
}

#[test]
fn watch_pushes_only_changes() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let mut held = vec![];
    for _ in 0..5 {
        let (sink, ev) = sink();
        held.push((c.open(Open::Spawn { cfg: sh("read x"), hook: false, seed: None, agent: None }, SIZE, 1000, sink), ev));
    }
    for (_, ev) in &held {
        wait_until("ready", || ready_id(ev).is_some());
    }
    let (mut raw, mut r) = observer(&d.dir);
    proto::write_frame(&mut raw, &ClientMsg::Watch).unwrap();
    let first = next_list(&mut r);
    assert_eq!(first.len(), 5);
    assert!(first.windows(2).all(|w| w[0].id < w[1].id), "sorted by id");
    // Nothing changes for > 4 intervals: no push.
    raw.set_read_timeout(Some(Duration::from_millis(1200))).unwrap();
    let err = r.read::<ServerMsg>().unwrap_err();
    assert!(matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "{err}");
    for (s, _) in held {
        s.close();
    }
}

#[test]
fn reveal_goes_to_the_live_ui() {
    let d = daemon(Duration::from_secs(60));
    let (mut raw, mut r) = observer(&d.dir);
    let revealed = |r: &mut proto::FrameReader| loop {
        if let Some(ServerMsg::Revealed { req: 1, delivered }) = r.read::<ServerMsg>().unwrap() {
            return delivered;
        }
    };
    // No UI.
    proto::write_frame(&mut raw, &ClientMsg::Reveal { req: 1, id: 42 }).unwrap();
    assert!(!revealed(&mut r));
    // An old UI, gone; a new one, connected.
    let old = client(&d.dir);
    drop(old);
    let got = Arc::new(Mutex::new(vec![]));
    let g = got.clone();
    let new = MuxClient::connect(
        &d.dir,
        false,
        Arc::new(|_, _| {}),
        Arc::new(move |r| {
            if let tern_mux::client::UiRequest::Reveal(id) = r {
                g.lock().unwrap().push(id);
            }
        }),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(100)); // the daemon saw the old one go
    proto::write_frame(&mut raw, &ClientMsg::Reveal { req: 1, id: 42 }).unwrap();
    assert!(revealed(&mut r));
    wait_until("reveal reached the UI", || *got.lock().unwrap() == [42]);
    drop(new);
    std::thread::sleep(Duration::from_millis(100));
    proto::write_frame(&mut raw, &ClientMsg::Reveal { req: 1, id: 42 }).unwrap();
    assert!(!revealed(&mut r));
}

#[test]
fn claude_session_comes_from_hooks() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    // Post a hook like Claude Code does, using the URL in the settings file.
    let script = r#"url=$(sed -n 's/.*"url": *"\([^"]*\)".*/\1/p' {tern-settings} | head -1); curl -s -X POST -H 'content-type: application/json' -d '{"hook_event_name":"Stop","session_id":"abc-123"}' "$url" >/dev/null; read x"#;
    let s = c.open(Open::Spawn { cfg: sh(script), hook: true, seed: None, agent: None }, SIZE, 1000, sink);
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    wait_until("claude_session", || {
        c.list().unwrap().iter().any(|i| i.id == id && i.claude && i.claude_session.as_deref() == Some("abc-123"))
    });
    s.close();
}

/// The Claude statuses `ev` got from the daemon, in order.
fn agent_statuses(ev: &Mutex<Vec<TermEvent>>) -> Vec<tern_term::agent_status::AgentStatus> {
    ev.lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            TermEvent::AgentStatus(s) => Some((**s).clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_claude_tabs_status_comes_from_its_hooks() {
    use tern_term::agent_status::{TurnState, Wakeup};
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (tab, ev) = sink();
    // Hooks as Claude Code posts them: a background shell is started, the
    // turn ends while it runs, it ends, and its notification wakes the main
    // agent, whose turn then ends with nothing left.
    let post = |body: &str| format!(r#"curl -s -X POST -H 'content-type: application/json' -d '{body}' "$url" >/dev/null; "#);
    let mut script = r#"url=$(sed -n 's/.*"url": *"\([^"]*\)".*/\1/p' {tern-settings} | head -1); "#.to_owned();
    script += &post(r#"{"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"run it"}"#);
    script += &post(r#"{"hook_event_name":"PostToolUse","session_id":"s","tool_name":"Bash","tool_response":{"backgroundTaskId":"b1"}}"#);
    script += &post(r#"{"hook_event_name":"Stop","session_id":"s","background_tasks":[{"id":"b1","type":"shell","status":"running"}]}"#);
    script += "read x; ";
    script += &post(r#"{"hook_event_name":"Stop","session_id":"s","background_tasks":[]}"#);
    script += "read y; ";
    script += &post(
        r#"{"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>"}"#,
    );
    script += &post(r#"{"hook_event_name":"Stop","session_id":"s","background_tasks":[]}"#);
    script += "read z";
    let s = c.open(Open::Spawn { cfg: sh(&script), hook: true, seed: None, agent: None }, SIZE, 1000, tab);
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    let last = || agent_statuses(&ev).last().cloned();
    wait_until("monitoring", || last().is_some_and(|s| s.monitoring && s.turn_completed_at.is_some()));
    assert_eq!(c.list().unwrap().iter().find(|i| i.id == id).unwrap().status, tern_term::status::ActivityStatus::Working);
    // The shell is gone: Claude owes the main agent its notification.
    s.write(b"\n".to_vec());
    wait_until("owed", || last().is_some_and(|s| s.state == TurnState::Working && s.wakeup == Some(Wakeup::Notification)));
    s.write(b"\n".to_vec());
    wait_until("done", || last().is_some_and(|s| s.state == TurnState::Done));
    assert_eq!(c.list().unwrap().iter().find(|i| i.id == id).unwrap().status, tern_term::status::ActivityStatus::Done);
    // Attached again, it hears the status as it is.
    drop(s);
    let (tab, ev2) = sink();
    let s = c.open(Open::Attach { id }, SIZE, 1000, tab);
    wait_until("status on attach", || agent_statuses(&ev2).last().is_some_and(|s| s.state == TurnState::Done));
    s.close();
}

#[test]
fn the_users_handoff_is_typed_to_an_idle_agent() {
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let (sink, ev) = sink();
    let s = c.open(
        Open::Spawn { cfg: sh("read x; echo got:$x; read y; echo then:$y; read z"), hook: true, seed: None, agent: None },
        SIZE,
        1000,
        sink,
    );
    wait_until("ready", || ready_id(&ev).is_some());
    let id = s.id().unwrap();
    assert!(c.takes_handoffs());
    c.ask_handoff(id);
    wait_until("the handoff prompt", || screen(&s).contains("got:Tern: the user asked for a handoff"));
    // Asked again while it writes one: nothing more.
    c.ask_handoff(id);
    c.resume_handoff(id, Some("docs/h.md".into()));
    wait_until("the clear", || screen(&s).contains("then:/clear"));
    s.close();
}

#[test]
fn services_run_unattached_and_show_their_output() {
    use tern_mux::proto::ServiceSpec;
    use tern_mux::services::Services;
    let d = daemon(Duration::from_secs(60));
    let mut s = Services::connect(&d.dir, false).unwrap();
    let spec = ServiceSpec { name: "web".into(), command: "dev".into(), cwd: "/tmp".into(), by: Some(7), started: 0 };
    let (id, pid) = s.run(sh("echo serving in $TERN_SESSION_ID; read x"), spec).unwrap();
    assert!(alive(pid));
    wait_until("output", || s.text(id, 10).unwrap().unwrap_or_default().contains(&format!("serving in {id}")));
    let info = s.list().unwrap().into_iter().find(|i| i.id == id).unwrap();
    let service = info.service.unwrap();
    assert_eq!((service.name.as_str(), service.by), ("web", Some(7)));
    assert!(service.started > 0);
    assert!(!info.attached && !info.exited);

    // A UI doesn't hold it: it runs on with none connected.
    let c = client(&d.dir);
    drop(c);
    assert!(alive(pid));

    // One that ends keeps its output and exit code.
    let spec = ServiceSpec { name: "build".into(), command: "b".into(), cwd: "/tmp".into(), by: None, started: 0 };
    let (done, _) = s.run(sh("echo built; exit 3"), spec).unwrap();
    wait_until("ended", || s.list().unwrap().iter().any(|i| i.id == done && i.exited));
    assert_eq!(s.list().unwrap().iter().find(|i| i.id == done).unwrap().exit_code, Some(3));
    assert_eq!(s.text(done, 5).unwrap().as_deref(), Some("built"));

    s.close(id).unwrap();
    wait_until("stopped", || !alive(pid));
    assert_eq!(s.text(id, 5).unwrap(), None);
}

#[test]
fn chats_run_on_without_a_tab() {
    use tern_mux::client::{ChatEvent, OpenChat};
    let d = daemon(Duration::from_secs(60));
    let c = client(&d.dir);
    let events = || {
        let ev = Arc::new(Mutex::new(Vec::<ChatEvent>::new()));
        let e = ev.clone();
        (Arc::new(move |x| e.lock().unwrap().push(x)) as tern_mux::client::ChatSink, ev)
    };
    let spec = proto::ChatSpec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), r#"while read l; do echo "{\"echo\":\"$l\"}"; done"#.into()],
        cwd: "/".into(),
        env: Default::default(),
        session: "conv-1".into(),
        account: "acct".into(),
        record: None,
        agent: None,
    };
    let (sink, ev) = events();
    let chat = c.open_chat(OpenChat::Spawn(Box::new(spec)), sink);
    // Sent before the daemon answered: kept, then sent.
    chat.send("a".into());
    wait_until("echo", || ev.lock().unwrap().iter().any(|e| *e == ChatEvent::Line(r#"{"echo":"a"}"#.into())));
    let id = chat.id().unwrap();
    // A user message starts a turn: the chat works.
    chat.send(r#"{"type":"user"}"#.into());
    drop(chat); // the tab goes; the chat runs on

    // Listed for a UI to adopt: whose it is, unattached, working.
    wait_until("listed", || {
        c.list_chats().unwrap().iter().any(|i| {
            i.id == id
                && i.session == "conv-1"
                && i.account == "acct"
                && i.cwd == std::path::Path::new("/")
                && !i.attached
                && i.status == tern_term::status::ActivityStatus::Working
        })
    });

    let (sink, ev) = events();
    let chat = c.open_chat(OpenChat::Attach { id }, sink);
    wait_until("replay", || {
        ev.lock().unwrap().iter().any(|e| matches!(e, ChatEvent::Attached { lines, exited: None, .. } if lines.first().map(String::as_str) == Some(r#"{"echo":"a"}"#)))
    });
    chat.send("b".into());
    wait_until("echo b", || ev.lock().unwrap().iter().any(|e| *e == ChatEvent::Line(r#"{"echo":"b"}"#.into())));
    chat.close();
    let (sink, ev) = events();
    let _gone = c.open_chat(OpenChat::Attach { id }, sink);
    wait_until("gone", || ev.lock().unwrap().contains(&ChatEvent::NotFound));
}
