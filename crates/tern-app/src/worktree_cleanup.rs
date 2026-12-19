//! Worktrees deleted by themselves, by rules, as Orca's automatic workspace
//! cleanup and T3 Code's worktree cleanup: one whose branch is merged, one
//! not used for some days. What is never deleted (Orca's "Always kept"):
//! a worktree open in Tern or with something running in it, with
//! uncommitted changes, or with commits only it has that aren't merged. A
//! worktree's branch goes only when merged (`worktrees::remove`), and
//! nothing is forced.
//!
//! The rules are `worktrees.cleanup` in `settings.json`; a project can
//! follow them, pause them or have its own (`projects`). They run a while
//! after Tern starts, then every hour, and when asked (Settings ▸ Cleanup's
//! "Run Now"). What the last run did is kept in `worktree-cleanup.json`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::projects::{self, Mode, Rules};
use crate::workspaces_page::{self, Entry, Kind};

/// The first run, once Tern has settled.
const FIRST: Duration = Duration::from_secs(120);
const EVERY: Duration = Duration::from_secs(3600);

/// Why a rule takes a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Merged,
    /// Unused this many days.
    Inactive(u64),
}

impl Reason {
    pub fn text(self) -> String {
        match self {
            Reason::Merged => "Merged".into(),
            Reason::Inactive(d) => format!("Inactive {d} days"),
        }
    }
}

/// What deleting `e` would lose or end, or one git locked: a worktree kept
/// whatever the rules.
pub fn protected(e: &Entry) -> bool {
    let locked = matches!(&e.kind, Kind::Worktree { wt, .. } if wt.locked);
    locked || e.open || !e.jobs.is_empty() || e.changes > 0 || (e.unpushed > 0 && !e.merged)
}

/// The rule of `rules` that takes worktree `e` at `now`, if any.
pub fn reason(e: &Entry, rules: Rules, now: SystemTime) -> Option<Reason> {
    if !e.is_worktree() || protected(e) {
        return None;
    }
    if rules.merged && e.merged {
        return Some(Reason::Merged);
    }
    let days = e.last_used.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs() / 86_400)?;
    (rules.inactive && days >= u64::from(rules.inactive_days)).then_some(Reason::Inactive(days))
}

/// The project a worktree is of: its repository's main checkout, or the
/// folder of the repositories of a root worktree.
pub fn project_of(e: &Entry) -> Option<&Path> {
    match &e.kind {
        Kind::Worktree { main, .. } => Some(main),
        Kind::RootWorktree(rw) => Some(&rw.root),
        Kind::Folder { .. } => None,
    }
}

/// The rules settings.json sets (Settings ▸ Cleanup).
pub fn global_rules(cx: &App) -> Rules {
    let file = crate::settings::file_value(cx);
    let c = file.get("worktrees").and_then(|w| w.get("cleanup"));
    let flag = |k: &str| c.and_then(|c| c.get(k)).and_then(|v| v.as_bool()).unwrap_or(false);
    let days = c.and_then(|c| c.get("inactive_days")).and_then(|v| v.as_u64()).map_or(projects::INACTIVE_DAYS, |d| d.clamp(1, 3650) as u32);
    Rules { merged: flag("merged"), inactive: flag("inactive"), inactive_days: days }
}

/// The rules the worktrees of the project at `root` follow.
pub fn rules_for(root: &Path, global: Rules) -> Rules {
    let p = projects::get(root);
    match p.cleanup {
        Mode::Global => global,
        Mode::Off => Rules { merged: false, inactive: false, ..global },
        Mode::Custom => p.rules,
    }
}

/// A worktree a run deleted, or could not.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    /// Its project's folder name.
    pub project: String,
    pub reason: String,
    pub bytes: u64,
    /// Why it could not be deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What a run did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Run {
    /// When, in seconds since 1970.
    pub at: u64,
    pub items: Vec<Item>,
}

impl Run {
    pub fn removed(&self) -> usize {
        self.items.iter().filter(|i| i.error.is_none()).count()
    }

    pub fn freed(&self) -> u64 {
        self.items.iter().filter(|i| i.error.is_none()).map(|i| i.bytes).sum()
    }
}

/// What each global rule would take now, as Orca's dry-run wells: how
/// many worktrees and their bytes, with the rules it was counted for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Preview {
    pub rules: Rules,
    pub merged: (usize, u64),
    pub inactive: (usize, u64),
}

/// Where the rules stand, for Settings ▸ Cleanup.
#[derive(Default)]
pub struct State {
    pub running: bool,
    pub last: Option<Run>,
    /// When the next timed run is, in seconds since 1970.
    pub next: Option<u64>,
    pub preview: Option<Preview>,
    pub previewing: bool,
}

impl Global for State {}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn file() -> PathBuf {
    crate::dirs::data().join("worktree-cleanup.json")
}

fn load() -> Option<Run> {
    std::fs::read_to_string(file()).ok().and_then(|t| serde_json::from_str(&t).ok())
}

fn save(run: &Run) {
    let write = || -> std::io::Result<()> {
        let path = file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(run).map_err(std::io::Error::other)?)
    };
    if let Err(e) = write() {
        log::warn!("worktree cleanup: can't keep what it did: {e}");
    }
}

/// Start the timed runs.
pub fn init(cx: &mut App) {
    cx.set_global(State { last: load(), next: Some(now_secs() + FIRST.as_secs()), ..State::default() });
    cx.spawn(async move |cx| {
        let mut wait = FIRST;
        loop {
            cx.background_executor().timer(wait).await;
            wait = EVERY;
            cx.update(|cx| {
                cx.global_mut::<State>().next = Some(now_secs() + EVERY.as_secs());
                run(false, cx);
            });
        }
    })
    .detach();
}

/// Whether any rule could take something: the global ones, or a project's own.
fn any_on(global: Rules, listed: &[PathBuf]) -> bool {
    global.any() || listed.iter().any(|p| matches!(projects::get(p), projects::Project { cleanup: Mode::Custom, rules, .. } if rules.any()))
}

/// Run the rules now. A timed run that finds no rule on does nothing; one
/// asked for (`manual`) keeps what it found, even nothing.
pub fn run(manual: bool, cx: &mut App) {
    if cx.global::<State>().running {
        return;
    }
    let global = global_rules(cx);
    let (listed, open) = workspaces_page::listed(cx);
    if !manual && !any_on(global, &listed) {
        return;
    }
    cx.global_mut::<State>().running = true;
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        // What the rules take, as git and the files say.
        let picked: Vec<(Entry, Reason)> = cx
            .background_spawn(async move {
                let now = SystemTime::now();
                workspaces_page::scan(&listed, &open)
                    .into_iter()
                    .filter_map(|e| {
                        let rules = rules_for(project_of(&e)?, global);
                        let r = reason(&e, rules, now)?;
                        Some((e, r))
                    })
                    .collect()
            })
            .await;
        // Opened meanwhile: kept.
        let open_now: Vec<PathBuf> = cx.update(|cx| crate::main_window::open_roots(cx).into_iter().map(|(p, _)| p).collect());
        let picked: Vec<(Entry, Reason)> = picked.into_iter().filter(|(e, _)| !open_now.contains(&e.path)).collect();
        let items: Vec<Item> = cx
            .background_spawn(async move {
                picked
                    .into_iter()
                    .map(|(e, r)| {
                        let bytes = workspaces_page::dir_size(&e.path, workspaces_page::SIZE_CAP).0;
                        let done = match &e.kind {
                            Kind::Worktree { main, wt } => crate::worktrees::remove(main, wt, false),
                            Kind::RootWorktree(rw) => crate::worktrees::remove_root(rw, false),
                            Kind::Folder { .. } => Err("not a worktree".into()),
                        };
                        let project =
                            project_of(&e).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        Item { name: e.name.clone(), path: e.path.clone(), project, reason: r.text(), bytes, error: done.err() }
                    })
                    .collect()
            })
            .await;
        let run = Run { at: now_secs(), items };
        for i in &run.items {
            match &i.error {
                None => log::info!("worktree cleanup: deleted {} ({})", i.path.display(), i.reason),
                Some(e) => log::warn!("worktree cleanup: can't delete {}: {e}", i.path.display()),
            }
        }
        let keep = manual || !run.items.is_empty();
        if keep {
            save(&run);
        }
        cx.update(|cx| {
            if !run.items.is_empty() {
                crate::main_window::refresh_worktrees(cx);
            }
            let state = cx.global_mut::<State>();
            state.running = false;
            if keep {
                state.last = Some(run);
            }
            // What the rules take changed: counted again when next shown.
            state.preview = None;
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Count what each global rule would take now, for Settings ▸ Cleanup
/// (unless counted already for these rules, or counting).
pub fn preview(cx: &mut App) {
    let global = global_rules(cx);
    let state = cx.global::<State>();
    if state.previewing || state.preview.is_some_and(|p| p.rules == global) {
        return;
    }
    cx.global_mut::<State>().previewing = true;
    let (listed, open) = workspaces_page::listed(cx);
    cx.spawn(async move |cx| {
        let found = cx
            .background_spawn(async move {
                let now = SystemTime::now();
                let mut p = Preview { rules: global, ..Preview::default() };
                for e in workspaces_page::scan(&listed, &open) {
                    // Only the projects following the global rules.
                    let Some(root) = project_of(&e) else { continue };
                    if projects::get(root).cleanup != Mode::Global {
                        continue;
                    }
                    let merged = reason(&e, Rules { merged: true, inactive: false, ..global }, now).is_some();
                    let inactive = reason(&e, Rules { merged: false, inactive: true, ..global }, now).is_some();
                    if !merged && !inactive {
                        continue;
                    }
                    let bytes = workspaces_page::dir_size(&e.path, workspaces_page::SIZE_CAP).0;
                    if merged {
                        p.merged.0 += 1;
                        p.merged.1 += bytes;
                    }
                    if inactive {
                        p.inactive.0 += 1;
                        p.inactive.1 += bytes;
                    }
                }
                p
            })
            .await;
        cx.update(|cx| {
            let state = cx.global_mut::<State>();
            state.previewing = false;
            state.preview = Some(found);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// How long ago `at` (seconds since 1970) was, or how long until.
pub fn when(at: u64) -> String {
    let now = now_secs();
    let (s, past) = if at <= now { (now - at, true) } else { (at - now, false) };
    let span = match s {
        0..60 => return if past { "just now".into() } else { "in under a minute".into() },
        60..3600 => format!("{}m", s / 60),
        3600..172_800 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    };
    if past { format!("{span} ago") } else { format!("in {span}") }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::{Item, Kind, Reason, Rules, Run, reason};
    use crate::workspaces_page::Entry;

    fn worktree(days: u64) -> Entry {
        let wt = tern_fs::worktree::Worktree {
            path: "/r/.worktrees/w".into(),
            branch: Some("tern/w".into()),
            head: String::new(),
            main: false,
            prunable: false,
            locked: false,
        };
        let mut e = Entry::new("/r/.worktrees/w".into(), Kind::Worktree { main: "/r".into(), wt }, true);
        e.last_used = SystemTime::now().checked_sub(Duration::from_secs(days * 86_400 + 60));
        e
    }

    const BOTH: Rules = Rules { merged: true, inactive: true, inactive_days: 30 };

    #[test]
    fn rules_take_merged_and_inactive_worktrees() {
        let now = SystemTime::now();
        let mut merged = worktree(1);
        merged.merged = true;
        assert_eq!(reason(&merged, BOTH, now), Some(Reason::Merged));
        assert_eq!(reason(&merged, Rules { merged: false, ..BOTH }, now), None);
        assert_eq!(reason(&worktree(45), BOTH, now), Some(Reason::Inactive(45)));
        assert_eq!(reason(&worktree(29), BOTH, now), None);
        assert_eq!(reason(&worktree(45), Rules { inactive: false, ..BOTH }, now), None);
    }

    #[test]
    fn what_would_be_lost_or_ended_is_always_kept() {
        let now = SystemTime::now();
        let keep = |f: &dyn Fn(&mut Entry)| {
            let mut e = worktree(90);
            e.merged = true;
            f(&mut e);
            reason(&e, BOTH, now)
        };
        assert_eq!(keep(&|e| e.open = true), None);
        assert_eq!(keep(&|e| e.jobs = vec!["claude".into()]), None);
        assert_eq!(keep(&|e| e.changes = 2), None);
        // Commits only it has are in its repository once merged.
        assert_eq!(keep(&|e| e.unpushed = 3), Some(Reason::Merged));
        assert_eq!(
            keep(&|e| {
                e.unpushed = 3;
                e.merged = false;
            }),
            None
        );
        // A folder is never deleted.
        let mut folder = Entry::new("/r".into(), Kind::Folder { listed: true, git: true, root: false }, false);
        folder.merged = true;
        assert_eq!(reason(&folder, BOTH, now), None);
    }

    #[test]
    fn runs_count_what_they_freed() {
        let item = |bytes, error: Option<&str>| Item {
            name: "w".into(),
            path: "/w".into(),
            project: "r".into(),
            reason: "Merged".into(),
            bytes,
            error: error.map(str::to_owned),
        };
        let run = Run { at: 0, items: vec![item(10, None), item(5, Some("locked")), item(7, None)] };
        assert_eq!((run.removed(), run.freed()), (2, 17));
    }
}
