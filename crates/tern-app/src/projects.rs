//! What Tern keeps for one project (a folder in the Workspaces list), on
//! this computer only, as Orca's local project settings: where its new
//! worktrees start and how its worktrees are cleaned up. Kept in
//! `projects.json` in Tern's data folder, by the project's real path; read
//! without the app (`tern --worktree create` makes worktrees too).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How long a worktree goes unused before the inactive rule takes it, when
/// nothing says.
pub const INACTIVE_DAYS: u32 = 30;

/// The cleanup rules (Orca's, T3 Code's): what is deleted by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// A worktree whose branch is merged into its repository's.
    pub merged: bool,
    /// A worktree not used for `inactive_days`.
    pub inactive: bool,
    pub inactive_days: u32,
}

impl Default for Rules {
    fn default() -> Self {
        Rules { merged: false, inactive: false, inactive_days: INACTIVE_DAYS }
    }
}

impl Rules {
    pub fn any(&self) -> bool {
        self.merged || self.inactive
    }

    /// In a few words, for "Following the global rules: …".
    pub fn summary(&self) -> String {
        match (self.merged, self.inactive) {
            (false, false) => "none on".into(),
            (true, false) => "delete merged".into(),
            (false, true) => format!("delete inactive {} days", self.inactive_days),
            (true, true) => format!("delete merged, inactive {} days", self.inactive_days),
        }
    }
}

/// Whose cleanup rules a project's worktrees follow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Settings ▸ Cleanup's.
    #[default]
    Global,
    /// None: its worktrees stay until deleted by hand.
    Off,
    /// Its own (`Project::rules`).
    Custom,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    /// What a new worktree's branch starts from when none is given (None:
    /// what the main checkout has checked out).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_base: Option<String>,
    pub cleanup: Mode,
    pub rules: Rules,
}

fn file() -> PathBuf {
    crate::dirs::data().join("projects.json")
}

fn key(root: &Path) -> String {
    dunce::canonicalize(root).unwrap_or_else(|_| root.to_owned()).to_string_lossy().into_owned()
}

fn read_all() -> BTreeMap<String, Project> {
    std::fs::read_to_string(file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// What is kept for the project at `root` (the defaults when nothing is).
pub fn get(root: &Path) -> Project {
    read_all().remove(&key(root)).unwrap_or_default()
}

/// Keep `project` for `root`; the defaults leave it out.
pub fn set(root: &Path, project: Project) -> std::io::Result<()> {
    let mut all = read_all();
    if project == Project::default() {
        all.remove(&key(root));
    } else {
        all.insert(key(root), project);
    }
    let path = file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&all).map_err(std::io::Error::other)?;
    // Whole or not at all: another write (the CLI's, a rule run's) never
    // reads half a file.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

/// Change what is kept for `root` with `f`.
pub fn update(root: &Path, f: impl FnOnce(&mut Project)) -> std::io::Result<()> {
    let mut p = get(root);
    f(&mut p);
    set(root, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_reads_back_and_defaults_leave_no_entry() {
        let p = Project { worktree_base: Some("main".into()), cleanup: Mode::Custom, rules: Rules { merged: true, ..Rules::default() } };
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Project>(&text).unwrap(), p);
        // Older or hand-written entries miss keys: the defaults fill them.
        let partial: Project = serde_json::from_str(r#"{"cleanup": "off"}"#).unwrap();
        assert_eq!(partial, Project { cleanup: Mode::Off, ..Project::default() });
        assert_eq!(
            serde_json::to_string(&Project::default()).unwrap(),
            r#"{"cleanup":"global","rules":{"merged":false,"inactive":false,"inactive_days":30}}"#
        );
    }

    #[test]
    fn rules_say_what_is_on() {
        assert_eq!(Rules::default().summary(), "none on");
        assert_eq!(Rules { merged: true, inactive: true, inactive_days: 14 }.summary(), "delete merged, inactive 14 days");
        assert!(!Rules::default().any());
    }
}
