//! Which version of its agent a tab will start: asked of `<cli> --version`,
//! run the way the tab runs the agent (its shell, its env), so a version
//! manager's shim picks the same one. A Claude's settings name only the hook
//! events that version knows (see [`tern_bridge::claude_version`]); a Codex
//! too old has no hooks (see [`tern_bridge::codex_hooks`]).
//!
//! What they said is kept on disk too: a new daemon (Tern installed again,
//! a handoff) starts the next tab at once with it and asks again on the
//! side, rather than making that tab wait for a login shell and the agent.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tern_bridge::version::{self, Version};
use tern_term::SpawnConfig;

/// A version this old is asked again (on the side: the old one serves
/// meanwhile).
const FRESH: Duration = Duration::from_secs(5 * 60);
/// A probe that takes longer is given up on.
const TIMEOUT: Duration = Duration::from_secs(5);

struct Known {
    /// When it was asked; `None` for one read from disk, asked again at its
    /// first use.
    at: Option<Instant>,
    version: Option<Version>,
    asking: bool,
}

/// Per shell program, agent command and PATH: what its `--version` said.
static KNOWN: Mutex<Option<HashMap<String, Known>>> = Mutex::new(None);

/// The file the answers are kept in, once [`keep_in`] named it.
static STORE: OnceLock<PathBuf> = OnceLock::new();

/// Keep the answers in daemon folder `dir`, and take the ones kept there.
pub fn keep_in(dir: &Path) {
    let path = dir.join("agent-versions.json");
    let kept: HashMap<String, Option<Version>> =
        std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut known = KNOWN.lock().unwrap();
    let known = known.get_or_insert_with(HashMap::new);
    for (key, version) in kept {
        known.entry(key).or_insert(Known { at: None, version, asking: false });
    }
    let _ = STORE.set(path);
}

/// Note `version` for `key`, and keep all the answers on disk.
fn learn(key: String, version: Option<Version>) {
    let mut known = KNOWN.lock().unwrap();
    let known = known.get_or_insert_with(HashMap::new);
    known.insert(key, Known { at: Some(Instant::now()), version, asking: false });
    let Some(path) = STORE.get() else { return };
    let kept: HashMap<&String, Option<Version>> = known.iter().map(|(k, v)| (k, v.version)).collect();
    let Ok(bytes) = serde_json::to_vec(&kept) else { return };
    // Whole or not at all: another daemon may read it meanwhile.
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)) {
        log::warn!("can't keep agent versions in {}: {e}", path.display());
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The version of agent CLI `command` that `cfg` (the tab's, its command
/// the argument with `placeholder` in it) starts; `None` when it can't be told.
/// The first ask waits for the answer; later ones (also in a later daemon,
/// see [`keep_in`]) get the last answer and ask again on the side once it
/// is old.
pub fn version(command: &str, cfg: &SpawnConfig, placeholder: &str) -> Option<Version> {
    let probe = probe_command(command, cfg, placeholder)?;
    let key = format!("{}\0{command}\0{}", probe.0, cfg.env.get("PATH").map_or("", String::as_str));
    {
        let mut known = KNOWN.lock().unwrap();
        let known = known.get_or_insert_with(HashMap::new);
        if let Some(k) = known.get_mut(&key) {
            if k.at.is_none_or(|at| at.elapsed() >= FRESH) && !k.asking {
                k.asking = true;
                let key = key.clone();
                std::thread::spawn(move || learn(key, run(&probe)));
            }
            return k.version;
        }
    }
    let version = run(&probe);
    learn(key, version);
    version
}

/// What to run: the tab's shell, its arguments with the agent's command
/// swapped for `<command> --version`, its env and folder.
type Probe = (String, Vec<String>, HashMap<String, String>, Option<std::path::PathBuf>);

fn probe_command(command: &str, cfg: &SpawnConfig, placeholder: &str) -> Option<Probe> {
    let program = cfg.program.clone().or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))?;
    let at = cfg.args.iter().position(|a| a.contains(placeholder))?;
    let mut args = cfg.args.clone();
    args[at] = if cfg!(windows) { format!("& {command} --version; exit $LASTEXITCODE") } else { format!("exec {command} --version") };
    Some((program, args, cfg.env.clone(), cfg.cwd.clone()))
}

fn run((program, args, env, cwd): &Probe) -> Option<Version> {
    let mut cmd = Command::new(program);
    cmd.args(args).envs(env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(dir) = cwd.as_ref().filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log::warn!("{args:?}: --version gave no answer");
                return None;
            },
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let version = version::parse(&out);
    log::info!("{args:?}: {version:?}");
    version
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn swaps_the_command_for_the_version() {
        let cfg = SpawnConfig {
            program: Some("/bin/sh".into()),
            args: vec!["-lic".into(), "exec claude --resume x --settings {s}".into()],
            cwd: None,
            env: HashMap::new(),
            size: tern_term::TermSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 },
            scrollback: 0,
        };
        let (program, args, ..) = probe_command("claude", &cfg, "{s}").unwrap();
        assert_eq!(program, "/bin/sh");
        assert_eq!(args, ["-lic", "exec claude --version"]);
        assert!(probe_command("claude", &SpawnConfig { args: vec!["-l".into()], ..cfg }, "{s}").is_none());
    }

    #[test]
    fn reads_what_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho '2.1.312 (Claude Code)'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let probe = (
            "/bin/sh".to_owned(),
            vec!["-c".to_owned(), "exec claude --version".to_owned()],
            HashMap::from([("PATH".to_owned(), path)]),
            None,
        );
        assert_eq!(run(&probe), Some((2, 1, 312)));
    }

    #[test]
    fn a_kept_answer_serves_at_once_and_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("kept-claude");
        std::fs::write(&claude, "#!/bin/sh\necho '2.1.320 (Claude Code)'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let cfg = SpawnConfig {
            program: Some("/bin/sh".into()),
            args: vec!["-c".into(), "exec kept-claude {s}".into()],
            cwd: None,
            env: HashMap::from([("PATH".to_owned(), path.clone())]),
            size: tern_term::TermSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 },
            scrollback: 0,
        };
        // What an earlier daemon was told.
        let key = format!("/bin/sh\0kept-claude\0{path}");
        let kept = HashMap::from([(key, Some((2, 1, 300)))]);
        std::fs::write(dir.path().join("agent-versions.json"), serde_json::to_vec(&kept).unwrap()).unwrap();
        keep_in(dir.path());
        assert_eq!(version("kept-claude", &cfg, "{s}"), Some((2, 1, 300)));
        // Asked again on the side, and kept.
        let deadline = Instant::now() + Duration::from_secs(5);
        while version("kept-claude", &cfg, "{s}") != Some((2, 1, 320)) {
            assert!(Instant::now() < deadline, "not asked again");
            std::thread::sleep(Duration::from_millis(20));
        }
        if STORE.get().is_some_and(|p| p.starts_with(dir.path())) {
            let kept: HashMap<String, Option<Version>> =
                serde_json::from_slice(&std::fs::read(dir.path().join("agent-versions.json")).unwrap()).unwrap();
            assert!(kept.values().any(|v| *v == Some((2, 1, 320))));
        }
    }
}
