//! Updates from GitHub releases: Tern checks the latest release at launch and
//! every few hours, and the workspace bar then shows an update button (also
//! Tern ▸ Check for Updates…). It doesn't install updates itself: the button
//! opens the release's page, where the user downloads the new version (an
//! update Tern installed itself, swapping its own bundle and restarting its
//! terminals, failed too often).

use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;
use std::time::Duration;

use futures::channel::oneshot;
use gpui_kit::*;

/// The GitHub repo whose releases ship Tern; the release workflow sets
/// `TERN_RELEASE_REPO` when they go to a separate public repo.
const REPO: &str = match option_env!("TERN_RELEASE_REPO") {
    Some(r) if !r.is_empty() => r,
    _ => "cuong95nddev/tern",
};
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

actions!(tern, [CheckForUpdates]);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: semver::Version,
    /// The release's page, with its downloads.
    pub page_url: String,
}

#[derive(Clone, Default)]
pub enum State {
    #[default]
    Idle,
    Checking,
    Available(Release),
}

/// Where the update check is; windows observe it for the bar's button.
#[derive(Default)]
pub struct Updater {
    pub state: State,
}

impl Global for Updater {}

pub fn current_version() -> semver::Version {
    semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver")
}

/// The newer release the bar offers, if any.
pub fn offered(cx: &App) -> Option<Release> {
    match &cx.try_global::<Updater>()?.state {
        State::Available(r) => Some(r.clone()),
        _ => None,
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(Updater::default());
    cx.on_action(|_: &CheckForUpdates, cx| check(true, cx));
    // Only an installed app checks by itself, not `cargo run`.
    if installation().is_some() && std::env::var_os("TERN_NO_UPDATE_CHECK").is_none() {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            loop {
                cx.update(|cx| check(false, cx));
                cx.background_executor().timer(CHECK_EVERY).await;
            }
        })
        .detach();
    }
}

/// Look for a newer release. `manual` (the menu item) reports the outcome
/// in a dialog; the background check only updates the bar.
pub fn check(manual: bool, cx: &mut App) {
    let state = cx.global::<Updater>().state.clone();
    match state {
        State::Checking => return,
        State::Available(r) if manual => return offer(r, cx),
        _ => {},
    }
    set_state(State::Checking, cx);
    cx.spawn(async move |cx| {
        let latest = cx.background_spawn(async { fetch_latest() }).await;
        cx.update(|cx| {
            let newer = latest.as_ref().ok().and_then(|r| r.clone()).filter(|r| r.version > current_version());
            set_state(newer.clone().map_or(State::Idle, State::Available), cx);
            if !manual {
                if let Err(e) = &latest {
                    log::warn!("update check failed: {e}");
                }
                return;
            }
            match (latest, newer) {
                (Err(e), _) => alert(PromptLevel::Warning, "Couldn't check for updates", &e, cx),
                (Ok(_), Some(r)) => offer(r, cx),
                (Ok(_), None) => {
                    let msg = format!("Tern {} is the newest version.", current_version());
                    alert(PromptLevel::Info, "You're up to date", &msg, cx);
                },
            }
        });
    })
    .detach();
}

/// Tell of release `r`: Download opens its page. Once the window is done with
/// the action that asked: it can't be updated, so shows no dialog, till then.
fn offer(r: Release, cx: &mut App) {
    cx.defer(move |cx| show_offer(r, cx));
}

fn show_offer(r: Release, cx: &mut App) {
    let msg = format!("Tern {} is available", r.version);
    let detail = format!(
        "You have {}. Download the new version from its release page and install it over this one: your windows and tabs come back.",
        current_version()
    );
    let Some(answer) = prompt(PromptLevel::Info, &msg, &detail, &["Download", "Later"], cx) else { return };
    cx.spawn(async move |cx| {
        if answer.await == Ok(0) {
            cx.update(|cx| cx.open_url(&r.page_url));
        }
    })
    .detach();
}

fn set_state(state: State, cx: &mut App) {
    cx.update_global::<Updater, _>(|u, _| u.state = state);
    cx.refresh_windows();
}

fn alert(level: PromptLevel, msg: &str, detail: &str, cx: &mut App) {
    if let Some(rx) = prompt(level, msg, detail, &["OK"], cx) {
        cx.spawn(async move |_| {
            let _ = rx.await;
        })
        .detach();
    }
}

/// A dialog on the active window (else any).
fn prompt(level: PromptLevel, msg: &str, detail: &str, answers: &[&str], cx: &mut App) -> Option<oneshot::Receiver<usize>> {
    let window = cx.active_window().or_else(|| cx.windows().first().copied())?;
    let shown = window.update(cx, |_, window, cx| window.prompt(level, msg, Some(detail), answers, cx));
    shown.inspect_err(|e| log::warn!("can't show \"{msg}\": {e}")).ok()
}

/// The installed Tern this process runs from (only it checks by itself),
/// `None` for a build in `target/`: the Tern.app bundle (macOS), the folder the installer put it in
/// (Windows: it holds the uninstaller) or the executable (Linux).
fn installation() -> Option<PathBuf> {
    let exe = dunce::canonicalize(std::env::current_exe().ok()?).ok()?;
    if cfg!(target_os = "macos") {
        bundle_of(&exe)
    } else if cfg!(windows) {
        exe.parent().filter(|d| d.join("unins000.exe").is_file()).map(Path::to_owned)
    } else {
        (!exe.components().any(|c| c.as_os_str() == "target")).then_some(exe)
    }
}

/// The system's curl (Windows asks through WinHTTP instead).
#[cfg(not(windows))]
fn curl_path() -> PathBuf {
    if cfg!(target_os = "macos") { "/usr/bin/curl".into() } else { "curl".into() }
}

/// The release asset of this platform: a release is offered once it is up.
fn asset_name(version: &semver::Version) -> String {
    // The names scripts/release-{macos.sh,windows.ps1,linux.sh} give them.
    if cfg!(target_os = "macos") {
        format!("Tern-{version}-macos-universal.dmg")
    } else if cfg!(windows) {
        format!("Tern-{version}-windows-x64-setup.exe")
    } else {
        format!("Tern-{version}-linux-x86_64.tar.gz")
    }
}

fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let ok = macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && bundle.extension()? == "app";
    ok.then(|| bundle.to_owned())
}

/// The latest published release, if it has this platform's asset. Reads the redirect of
/// github.com's /releases/latest (which skips drafts and prereleases) rather
/// than the REST API, whose anonymous limit of 60 requests an hour is shared
/// by everyone behind the same IP address.
fn fetch_latest() -> Result<Option<Release>, String> {
    let latest = format!("https://github.com/{REPO}/releases/latest");
    let Some(tag) = parse_latest_redirect(&head(&latest)?)? else { return Ok(None) };
    let Ok(version) = semver::Version::parse(tag.trim_start_matches('v')) else { return Ok(None) };
    let asset_url = format!("https://github.com/{REPO}/releases/download/{tag}/{}", asset_name(&version));
    // A release whose asset is missing (or still uploading) isn't offered yet.
    if !matches!(head(&asset_url)?.0, 200 | 302) {
        return Ok(None);
    }
    let page_url = format!("https://github.com/{REPO}/releases/tag/{tag}");
    Ok(Some(Release { version, page_url }))
}

const AGENT: &str = concat!("Tern/", env!("CARGO_PKG_VERSION"));

/// The HTTP status of `url` and where it redirects, without following it.
#[cfg(windows)]
fn head(url: &str) -> Result<(u16, String), String> {
    let req = crate::winhttp::Request {
        method: "HEAD",
        url,
        agent: AGENT,
        headers: &[],
        follow_redirects: false,
        max_time: Duration::from_secs(30),
    };
    let answer = crate::winhttp::send(&req, &mut std::io::sink()).map_err(|e| format!("Couldn't reach GitHub: {e}"))?;
    Ok((answer.status, answer.location.unwrap_or_default()))
}

/// The HTTP status of `url` and where it redirects, without following it.
#[cfg(not(windows))]
fn head(url: &str) -> Result<(u16, String), String> {
    let out = Command::new(curl_path())
        .args([
            "-sSI",
            "-o",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            "-w",
            "%{http_code} %{redirect_url}",
            "--connect-timeout",
            "15",
            "--max-time",
            "30",
        ])
        .args(["--proto", "=https"])
        .args(["-A", AGENT])
        .arg(url)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("Couldn't reach GitHub: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (code, location) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
    Ok((code.parse().map_err(|_| format!("unexpected curl output: {text}"))?, location.to_owned()))
}

/// The tag /releases/latest redirects to; `None` when the repo has no
/// release yet (it then redirects to the release list).
fn parse_latest_redirect((code, location): &(u16, String)) -> Result<Option<String>, String> {
    match code {
        301 | 302 => Ok(location.split_once("/releases/tag/").map(|(_, tag)| tag.to_owned()).filter(|t| !t.is_empty())),
        403 | 429 => Err("GitHub is limiting requests from this network. Try again later.".to_owned()),
        404 => Err(format!("The release repository {REPO} wasn't found.")),
        _ => Err(format!("GitHub answered HTTP {code}.")),
    }
}

#[cfg(test)]
mod tests {
    use super::{bundle_of, parse_latest_redirect};
    use std::path::{Path, PathBuf};

    #[test]
    fn finds_the_app_bundle() {
        assert_eq!(bundle_of(Path::new("/Applications/Tern.app/Contents/MacOS/tern")), Some(PathBuf::from("/Applications/Tern.app")));
        assert_eq!(bundle_of(Path::new("/x/target/release/tern-app")), None);
    }

    #[test]
    fn reads_the_latest_tag_from_the_redirect() {
        let r = |code: u16, loc: &str| parse_latest_redirect(&(code, loc.to_owned()));
        assert_eq!(r(302, "https://github.com/o/tern/releases/tag/v0.2.0"), Ok(Some("v0.2.0".into())));
        // No release yet: GitHub redirects to the release list.
        assert_eq!(r(302, "https://github.com/o/tern/releases"), Ok(None));
        assert!(r(403, "").unwrap_err().contains("limiting"));
        assert!(r(429, "").unwrap_err().contains("limiting"));
        assert!(r(500, "").is_err());
    }
}
