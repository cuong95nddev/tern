//! What a running command prints, read from Claude Code's task output
//! file: headless, Claude sends a command's output only with its result,
//! but it writes it as it comes to `<tmp>/claude-<uid>/<project>/<session>/
//! tasks/<task>.output` (the task its `task_started` names, see
//! [`crate::Tool::task`]).
//!
//! The layout is Claude Code's own and may change: when the file isn't
//! found the call shows its result once it has one, as before.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How many reads look for the file before giving up: Claude may never
/// write it.
const LOCATE_TRIES: u32 = 40;

/// The most read at once: past it, only the tail (a fast writer is skipped
/// ahead; only the tail is shown).
const MAX_READ: u64 = 256 * 1024;

/// Claude Code's temp folder for this user, for a Claude run in `cwd` with
/// environment `env`; none where it has no user id (Windows).
pub fn task_output_root(env: impl Fn(&str) -> Option<String>, cwd: &Path) -> Option<PathBuf> {
    let uid = uid()?;
    // Its macOS build ignores the TMPDIR launchd always sets and uses /tmp;
    // its others take the system temp folder from the environment.
    let fallback = if cfg!(target_os = "macos") {
        "/tmp".to_owned()
    } else {
        ["TMPDIR", "TMP", "TEMP"].iter().find_map(|k| env(k).filter(|v| !v.is_empty())).unwrap_or_else(|| "/tmp".to_owned())
    };
    let base = env("CLAUDE_CODE_TMPDIR").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).unwrap_or(fallback);
    // A relative one is relative to Claude's folder.
    Some(cwd.join(base).join(format!("claude-{uid}")))
}

#[cfg(unix)]
fn uid() -> Option<u32> {
    // SAFETY: getuid has no preconditions and cannot fail.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn uid() -> Option<u32> {
    None
}

/// The output file of one task, read as it grows.
#[derive(Debug)]
pub struct TaskTail {
    root: PathBuf,
    session: String,
    task: String,
    file: Option<PathBuf>,
    tries: u32,
    offset: u64,
}

impl TaskTail {
    /// The tail of task `task` of conversation `session`, under `root`
    /// ([`task_output_root`]).
    pub fn new(root: PathBuf, session: &str, task: &str) -> Self {
        Self { root, session: session.to_owned(), task: task.to_owned(), file: None, tries: 0, offset: 0 }
    }

    /// The file was looked for long enough and isn't there.
    pub fn gave_up(&self) -> bool {
        self.file.is_none() && self.tries >= LOCATE_TRIES
    }

    /// The bytes written since the last read (none while the file isn't
    /// there yet).
    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        let Some(path) = self.locate() else { return Ok(Vec::new()) };
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        if size < self.offset {
            // Written anew.
            self.offset = 0;
        }
        if size == self.offset {
            return Ok(Vec::new());
        }
        let start = if size - self.offset > MAX_READ { size - MAX_READ } else { self.offset };
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::with_capacity((size - start) as usize);
        file.take(size - start).read_to_end(&mut bytes)?;
        let skipped = start > self.offset;
        self.offset = start + bytes.len() as u64;
        if skipped {
            // What was skipped must not join two lines, nor leave an escape
            // open: CAN ends any, and a cut character's rest goes.
            let first = bytes.iter().position(|&b| b & 0xc0 != 0x80).unwrap_or(bytes.len());
            let mut out = b"\x18\n".to_vec();
            out.extend_from_slice(&bytes[first..]);
            return Ok(out);
        }
        Ok(bytes)
    }

    fn locate(&mut self) -> Option<&Path> {
        if self.file.is_none() && self.tries < LOCATE_TRIES {
            self.tries += 1;
            let name = format!("{}.output", self.task);
            self.file = std::fs::read_dir(&self.root)
                .ok()?
                .flatten()
                .map(|project| project.path().join(&self.session).join("tasks").join(&name))
                .find(|p| p.is_file());
        }
        self.file.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_file_is_found_and_read_as_it_grows() {
        let root = tempfile::tempdir().unwrap();
        let mut tail = TaskTail::new(root.path().to_owned(), "s1", "k1");
        assert_eq!(tail.read().unwrap(), b"");
        let dir = root.path().join("-w-proj").join("s1").join("tasks");
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = File::create(dir.join("k1.output")).unwrap();
        f.write_all(b"\x1b[32mone\x1b[0m\n").unwrap();
        assert_eq!(tail.read().unwrap(), b"\x1b[32mone\x1b[0m\n");
        assert_eq!(tail.read().unwrap(), b"");
        f.write_all(b"two\r").unwrap();
        assert_eq!(tail.read().unwrap(), b"two\r");
        assert!(!tail.gave_up());
    }

    #[test]
    fn a_file_never_written_is_given_up() {
        let root = tempfile::tempdir().unwrap();
        let mut tail = TaskTail::new(root.path().to_owned(), "s1", "k1");
        for _ in 0..LOCATE_TRIES {
            tail.read().unwrap();
        }
        assert!(tail.gave_up());
    }

    #[cfg(unix)]
    #[test]
    fn the_root_follows_claudes_own_temp_folder() {
        let env = |k: &str| (k == "CLAUDE_CODE_TMPDIR").then(|| "rel".to_owned());
        let root = task_output_root(env, Path::new("/w")).unwrap();
        assert!(root.starts_with("/w/rel"), "{}", root.display());
        assert!(root.file_name().unwrap().to_str().unwrap().starts_with("claude-"));
    }
}
