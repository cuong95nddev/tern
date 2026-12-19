//! What a link in a chat is, for the card hovering it shows (Orca's
//! `NativeChatLinkPeek`): a GitHub pull request or issue as `gh` reads it,
//! or what a web page says about itself (its `og:` and `<meta>` tags), fetched
//! by Tern. Only public hosts are fetched: a name that resolves to a private,
//! loopback or link-local address is refused at every redirect, so a link
//! can't make Tern reach into the user's own network. Answers are kept 10
//! minutes (a page that gave none, a minute).

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::ResponseExt;

/// How long a page may take, redirects and its image included.
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_PAGE_BYTES: u64 = 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 1024 * 1024;
const MAX_ICON_BYTES: u64 = 64 * 1024;
const FRESH: Duration = Duration::from_secs(10 * 60);
const UNAVAILABLE_FRESH: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 200;
/// How long `gh` may take.
const GH_LIMIT: Duration = Duration::from_secs(15);

/// Hosts only reachable on the user's own network.
const PRIVATE_SUFFIXES: [&str; 5] = [".localhost", ".local", ".internal", ".lan", ".home.arpa"];

/// A GitHub pull request or issue a link names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GitHubLink {
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub pr: bool,
}

/// What a card previews.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    GitHub(GitHubLink),
    Web(String),
}

/// The card `url` gets, when it gets one.
pub fn target(url: &str) -> Option<Target> {
    let web = web_target(url)?;
    Some(github_link(&web).map_or(Target::Web(web), Target::GitHub))
}

/// `https://HOST/OWNER/REPO/pull/N` or `.../issues/N` (a GitHub server's).
pub fn github_link(url: &str) -> Option<GitHubLink> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    // GitHub's own, or an Enterprise server named for it.
    if host != "github.com" && host != "www.github.com" && !host.starts_with("github.") {
        return None;
    }
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (owner, repo, kind, n) = (segs.first()?, segs.get(1)?, segs.get(2)?, segs.get(3)?);
    let pr = match *kind {
        "pull" => true,
        "issues" => false,
        _ => return None,
    };
    let number = n.parse::<u64>().ok().filter(|n| *n > 0)?;
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    Some(GitHubLink { host, owner: (*owner).to_owned(), repo: (*repo).to_owned(), number, pr })
}

/// The http(s) URL a card may preview, without its fragment: no
/// credentials, a public-looking name (an address or a local name never).
pub fn web_target(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') || authority.starts_with('[') {
        return None;
    }
    let host =
        authority.rsplit_once(':').map_or(authority, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { authority });
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if !host.contains('.')
        || host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || PRIVATE_SUFFIXES.iter().any(|s| host.ends_with(s))
        || host.contains(char::is_whitespace)
    {
        return None;
    }
    let url = url.split('#').next().unwrap_or(url);
    Some(url.to_owned())
}

/// An address on the public internet: not private, loopback, link-local,
/// shared (CGNAT), documentation, multicast or reserved.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19)))
        },
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || first == 0x2001 && v6.segments()[1] == 0x0db8
                || first == 0x0064 && v6.segments()[1] == 0xff9b)
        },
    }
}

/// Resolves as ureq does, keeping only public addresses; none is "host not
/// found", so a name pointing inward is never connected to.
#[derive(Debug, Default)]
struct PublicResolver(ureq::unversioned::resolver::DefaultResolver);

impl ureq::unversioned::resolver::Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let all = self.0.resolve(uri, config, timeout)?;
        let mut kept = self.empty();
        for addr in all.iter().filter(|a: &&SocketAddr| public_ip(a.ip())) {
            kept.push(*addr);
        }
        if kept.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(kept) }
    }
}

/// The one agent: no cookies, the system's roots, public hosts only.
static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    let roots: Vec<ureq::tls::Certificate<'static>> = rustls_native_certs::load_native_certs()
        .certs
        .into_iter()
        .map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned())
        .collect();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(if roots.is_empty() { ureq::tls::RootCerts::WebPki } else { ureq::tls::RootCerts::new_with_certs(&roots) })
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(DEADLINE))
        .max_redirects(5)
        .http_status_as_error(true)
        .user_agent("Mozilla/5.0 (compatible; Tern link preview)")
        .build();
    ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::new(), PublicResolver::default())
});

/// An image a page names: its bytes, and their kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub bytes: Arc<Vec<u8>>,
    pub format: PictureFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Ico,
    Svg,
}

impl PictureFormat {
    fn of(mime: &str, icon: bool) -> Option<Self> {
        Some(match mime {
            "image/png" => Self::Png,
            "image/jpeg" | "image/jpg" => Self::Jpeg,
            "image/gif" => Self::Gif,
            "image/webp" => Self::Webp,
            "image/x-icon" | "image/vnd.microsoft.icon" if icon => Self::Ico,
            "image/svg+xml" if icon => Self::Svg,
            _ => return None,
        })
    }
}

/// What a page says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebPreview {
    /// Where it ended up, past its redirects.
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub site_name: Option<String>,
    pub image: Option<Picture>,
    pub icon: Option<Picture>,
}

/// `og:`/`twitter:`/`<meta>` and `<title>` of a page's head; image and icon
/// URLs as written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Meta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site_name: Option<String>,
    pub image: Option<String>,
    pub icon: Option<String>,
}

/// A tag's attributes, lowercased names: `<meta property="og:title" ...>`.
fn attributes(tag: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let s: Vec<char> = tag.chars().collect();
    let mut i = 0;
    // Past the tag's name.
    while i < s.len() && !s[i].is_whitespace() {
        i += 1;
    }
    while i < s.len() {
        while i < s.len() && (s[i].is_whitespace() || s[i] == '/') {
            i += 1;
        }
        let start = i;
        while i < s.len() && !s[i].is_whitespace() && s[i] != '=' && s[i] != '/' {
            i += 1;
        }
        let name: String = s[start..i].iter().collect::<String>().to_ascii_lowercase();
        while i < s.len() && s[i].is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < s.len() && s[i] == '=' {
            i += 1;
            while i < s.len() && s[i].is_whitespace() {
                i += 1;
            }
            if i < s.len() && (s[i] == '"' || s[i] == '\'') {
                let q = s[i];
                i += 1;
                let start = i;
                while i < s.len() && s[i] != q {
                    i += 1;
                }
                value = s[start..i].iter().collect();
                i += 1;
            } else {
                let start = i;
                while i < s.len() && !s[i].is_whitespace() {
                    i += 1;
                }
                value = s[start..i].iter().collect();
            }
        }
        if !name.is_empty() {
            out.entry(name).or_insert_with(|| entities(&value));
        }
    }
    out
}

/// Text with its HTML character references read: `&amp;`, `&#39;`, `&#x27;`.
pub fn entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest[1..].find(';').map(|e| e + 1).filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let ch = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "rsquo" => Some('’'),
            "lsquo" => Some('‘'),
            "rdquo" => Some('”'),
            "ldquo" => Some('“'),
            _ => name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .map(|h| u32::from_str_radix(h, 16).ok())
                .unwrap_or_else(|| name.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            },
            None => {
                out.push('&');
                rest = &rest[1..];
            },
        }
    }
    out.push_str(rest);
    out
}

/// What a page's head declares.
pub fn read_meta(html: &str) -> Meta {
    // The head only: a page's body names other pages' titles.
    let lower = html.to_ascii_lowercase();
    let end = lower.find("</head").or_else(|| lower.find("<body")).unwrap_or(lower.len());
    let (head, lower) = (&html[..end], &lower[..end]);
    let mut by: HashMap<String, String> = HashMap::new();
    let mut icon: Option<(u8, String)> = None;
    let mut at = 0;
    while let Some(open) = lower[at..].find('<').map(|o| at + o) {
        let Some(close) = lower[open..].find('>').map(|c| open + c) else { break };
        let tag = &head[open + 1..close];
        let ltag = &lower[open + 1..close];
        at = close + 1;
        if ltag.starts_with("meta") {
            let a = attributes(tag);
            let key = a.get("property").or_else(|| a.get("name")).or_else(|| a.get("itemprop")).map(|k| k.to_ascii_lowercase());
            if let (Some(key), Some(content)) = (key, a.get("content")) {
                let content = content.trim();
                if !content.is_empty() {
                    by.entry(key).or_insert_with(|| content.to_owned());
                }
            }
        } else if ltag.starts_with("link") {
            let a = attributes(tag);
            let rel = a.get("rel").map(|r| r.to_ascii_lowercase()).unwrap_or_default();
            let rank = match rel.as_str() {
                "icon" => 3,
                "shortcut icon" => 2,
                "apple-touch-icon" => 1,
                _ => 0,
            };
            if rank > 0
                && let Some(href) = a.get("href").filter(|h| !h.trim().is_empty())
                && icon.as_ref().is_none_or(|(r, _)| rank > *r)
            {
                icon = Some((rank, href.trim().to_owned()));
            }
        } else if ltag.starts_with("title")
            && !by.contains_key("<title>")
            && let Some(end) = lower[at..].find("</title").map(|e| at + e)
        {
            let text = entities(head[at..end].trim());
            if !text.is_empty() {
                by.insert("<title>".into(), text);
            }
            at = end;
        }
    }
    let pick = |keys: &[&str]| keys.iter().find_map(|k| by.get(*k)).map(|v| collapse(v));
    Meta {
        title: pick(&["og:title", "twitter:title", "<title>"]),
        description: pick(&["og:description", "twitter:description", "description"]),
        site_name: pick(&["og:site_name", "application-name"]),
        image: pick(&["og:image", "og:image:url", "og:image:secure_url", "twitter:image", "twitter:image:src"]),
        icon: icon.map(|(_, h)| h),
    }
}

/// Runs of white space as one space.
fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `href` read against `base`: absolute, scheme-relative, root-relative or
/// relative to the page's folder.
pub fn join(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.starts_with("https://") || href.starts_with("http://") {
        return Some(href.to_owned());
    }
    let (scheme, rest) = base.split_once("://")?;
    if let Some(r) = href.strip_prefix("//") {
        return Some(format!("{scheme}://{r}"));
    }
    if href.contains(':') && !href.starts_with('/') && href.split(':').next().is_some_and(|s| !s.contains('/')) {
        // Another scheme (`data:`, `javascript:`): not fetched.
        return None;
    }
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..authority_end]);
    if href.starts_with('/') {
        return Some(format!("{origin}{href}"));
    }
    let path = rest[authority_end..].split(['?', '#']).next().unwrap_or("");
    let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
    Some(format!("{origin}{dir}{href}"))
}

/// What `url` says about itself, fetched now; None when it can't be read,
/// isn't a web page, or says nothing.
pub fn fetch_web(url: &str) -> Option<WebPreview> {
    let started = Instant::now();
    let mut res = AGENT.get(url).header("Accept", "text/html,application/xhtml+xml").call().ok()?;
    let mime = res.body().mime_type().unwrap_or_default().to_ascii_lowercase();
    if mime != "text/html" && mime != "application/xhtml+xml" {
        return None;
    }
    let final_url = res.get_uri().to_string();
    let html = res.body_mut().with_config().limit(MAX_PAGE_BYTES).lossy_utf8(true).read_to_string().ok()?;
    let meta = read_meta(&html);
    if meta.title.is_none() && meta.description.is_none() {
        return None;
    }
    let left = || DEADLINE.saturating_sub(started.elapsed());
    let picture = |href: &Option<String>, max: u64, icon: bool| {
        let href = join(&final_url, href.as_deref()?)?;
        web_target(&href)?;
        (!left().is_zero()).then_some(())?;
        fetch_picture(&href, max, icon)
    };
    let image = picture(&meta.image, MAX_IMAGE_BYTES, false);
    let icon = picture(&meta.icon.clone().or_else(|| Some("/favicon.ico".into())), MAX_ICON_BYTES, true);
    Some(WebPreview { url: final_url, title: meta.title, description: meta.description, site_name: meta.site_name, image, icon })
}

fn fetch_picture(url: &str, max: u64, icon: bool) -> Option<Picture> {
    let mut res = AGENT.get(url).call().ok()?;
    let mime = res.body().mime_type().unwrap_or_default().to_ascii_lowercase();
    let format = PictureFormat::of(&mime, icon)?;
    let mut bytes = Vec::new();
    res.body_mut().with_config().limit(max).reader().take(max).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty()).then(|| Picture { bytes: Arc::new(bytes), format })
}

/// A pull request's or issue's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemState {
    Open,
    Draft,
    Merged,
    Closed,
    /// An issue closed as done.
    Completed,
    /// An issue closed as not planned.
    NotPlanned,
}

impl ItemState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed | Self::NotPlanned => "Closed",
            Self::Completed => "Completed",
        }
    }

    /// The template's flag for its color.
    pub fn flag(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Draft => "draft",
            Self::Merged | Self::Completed => "merged",
            Self::Closed => "closed",
            Self::NotPlanned => "draft",
        }
    }
}

/// How a pull request's checks stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Checks {
    Passing,
    Failing,
    Pending,
    Cancelled,
}

impl Checks {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Passing => "c_open",
            Self::Failing => "c_closed",
            Self::Pending => "c_pending",
            Self::Cancelled => "c_draft",
        }
    }
}

/// A pull request or issue, as `gh` tells it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GhItem {
    pub title: String,
    pub state: ItemState,
    pub author: Option<String>,
    /// RFC 3339.
    pub updated: Option<String>,
    pub added: u64,
    pub removed: u64,
    pub comments: Option<usize>,
    pub labels: Vec<String>,
    /// How the checks stand, with how many passed of how many.
    pub checks: Option<(Checks, usize, usize)>,
}

/// `gh pr view` / `gh issue view --json ...`'s answer.
pub fn parse_gh(out: &str, pr: bool) -> Option<GhItem> {
    let v: Value = serde_json::from_str(out).ok()?;
    let state = match (v["state"].as_str()?, pr) {
        ("OPEN", true) if v["isDraft"].as_bool() == Some(true) => ItemState::Draft,
        ("OPEN", _) => ItemState::Open,
        ("MERGED", _) => ItemState::Merged,
        ("CLOSED", true) => ItemState::Closed,
        ("CLOSED", false) => match v["stateReason"].as_str() {
            Some("NOT_PLANNED") => ItemState::NotPlanned,
            _ => ItemState::Completed,
        },
        _ => return None,
    };
    let checks = pr.then(|| v["statusCheckRollup"].as_array().map(|a| checks_of(a))).flatten().flatten();
    Some(GhItem {
        title: v["title"].as_str()?.to_owned(),
        state,
        author: v["author"]["login"].as_str().map(str::to_owned),
        updated: v["updatedAt"].as_str().map(str::to_owned),
        added: v["additions"].as_u64().unwrap_or(0),
        removed: v["deletions"].as_u64().unwrap_or(0),
        comments: (!pr).then(|| v["comments"].as_array().map(Vec::len)).flatten(),
        labels: v["labels"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(str::to_owned)).take(4).collect(),
        checks,
    })
}

/// A rollup's runs and statuses as one outcome: any failing fails, else any
/// running is pending, else all passed (skipped and neutral count as passed).
fn checks_of(runs: &[Value]) -> Option<(Checks, usize, usize)> {
    let (mut passed, mut failed, mut pending, mut cancelled) = (0, 0, 0, 0);
    for r in runs {
        // A check run has status + conclusion; a status context a state.
        let outcome = r["conclusion"].as_str().filter(|c| !c.is_empty()).or_else(|| r["state"].as_str()).unwrap_or("");
        let status = r["status"].as_str().unwrap_or("COMPLETED");
        match (status, outcome) {
            (s, _) if s != "COMPLETED" => pending += 1,
            (_, "SUCCESS" | "NEUTRAL" | "SKIPPED") => passed += 1,
            (_, "PENDING" | "EXPECTED") => pending += 1,
            (_, "CANCELLED") => cancelled += 1,
            (_, "") => pending += 1,
            _ => failed += 1,
        }
    }
    let total = passed + failed + pending + cancelled;
    let outcome = if total == 0 {
        return None;
    } else if failed > 0 {
        Checks::Failing
    } else if pending > 0 {
        Checks::Pending
    } else if cancelled > 0 {
        Checks::Cancelled
    } else {
        Checks::Passing
    };
    Some((outcome, passed, total))
}

/// The item `link` names, as `gh` reads it from `dir`.
pub fn fetch_github(link: &GitHubLink, url: &str, dir: &Path) -> Option<GhItem> {
    let path = crate::platform::login_path().map(std::ffi::OsString::from).or_else(|| std::env::var_os("PATH"));
    let gh = crate::agents::find_command("gh", path.as_deref())?;
    let fields = if link.pr {
        "title,state,isDraft,author,updatedAt,additions,deletions,statusCheckRollup"
    } else {
        "title,state,stateReason,author,updatedAt,comments,labels"
    };
    let mut c = Command::new(gh);
    c.args([if link.pr { "pr" } else { "issue" }, "view", url, "--json", fields])
        .current_dir(dir)
        .envs(path.map(|p| ("PATH", p)))
        .envs([("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("GIT_TERMINAL_PROMPT", "0")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = c.spawn().ok()?;
    if !tern_fs::git_sync::wait(&mut child, GH_LIMIT) {
        return None;
    }
    let out = child.stdout.take().and_then(|o| std::io::read_to_string(o).ok())?;
    parse_gh(&out, link.pr)
}

/// What a card found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    GitHub(GhItem),
    Web(WebPreview),
}

/// Answers by URL, and when each came.
/// An answer, and when it came.
type Kept = (Instant, Option<Found>);

static CACHE: LazyLock<Mutex<HashMap<String, Kept>>> = LazyLock::new(Mutex::default);

/// The answer for `url` kept from a moment ago: Some(None) when it had none.
pub fn cached(url: &str) -> Option<Option<Found>> {
    let cache = CACHE.lock().ok()?;
    let (at, found) = cache.get(url)?;
    let fresh = if found.is_some() { FRESH } else { UNAVAILABLE_FRESH };
    (at.elapsed() < fresh).then(|| found.clone())
}

/// Read `target` now (off the UI thread): `gh` for a GitHub item, falling
/// back to the page itself when it can't read it; the page for others.
pub fn load(url: &str, target: &Target, dir: &Path, web: bool) -> Option<Found> {
    if let Some(found) = cached(url) {
        return found;
    }
    let found = match target {
        Target::GitHub(link) => {
            fetch_github(link, url, dir).map(Found::GitHub).or_else(|| web.then(|| fetch_web(url).map(Found::Web)).flatten())
        },
        Target::Web(u) => web.then(|| fetch_web(u).map(Found::Web)).flatten(),
    };
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= MAX_ENTRIES {
            cache.retain(|_, (at, _)| at.elapsed() < FRESH);
            if cache.len() >= MAX_ENTRIES
                && let Some(oldest) = cache.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(url.to_owned(), (Instant::now(), found.clone()));
    }
    found
}

/// Forget `url`'s answer, for Retry.
pub fn forget(url: &str) {
    if let Ok(mut cache) = CACHE.lock() {
        cache.remove(url);
    }
}

/// "updated 3h ago" from an RFC 3339 time.
pub fn updated_label(rfc3339: &str, now: std::time::SystemTime) -> Option<String> {
    let secs = rfc3339_secs(rfc3339)?;
    let now = now.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    let ago = Duration::from_secs(now.saturating_sub(secs).max(0) as u64);
    Some(format!("updated {}", crate::agents::ago_label(ago)))
}

/// Seconds since the epoch of `2024-05-01T12:30:00Z` (an offset allowed).
fn rfc3339_secs(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // Days from civil (Howard Hinnant's).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut secs = days * 86_400 + h * 3600 + mi * 60 + se;
    let tail = s[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = tail.chars().next().filter(|c| *c == '+' || *c == '-') {
        let part = |r: std::ops::Range<usize>| tail.get(r)?.parse::<i64>().ok();
        let off = part(1..3)? * 3600 + part(4..6)? * 60;
        secs -= if sign == '+' { off } else { -off };
    }
    Some(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_find_their_cards() {
        let gh = github_link("https://github.com/cli/cli/pull/9999/files#diff").unwrap();
        assert_eq!((gh.owner.as_str(), gh.repo.as_str(), gh.number, gh.pr), ("cli", "cli", 9999, true));
        assert!(!github_link("https://github.com/cli/cli/issues/3").unwrap().pr);
        assert_eq!(github_link("https://github.com/cli/cli/commit/abc"), None);
        assert_eq!(github_link("https://notgithub.com/a/b/pull/1"), None);
        assert!(matches!(target("https://docs.rs/ureq#x"), Some(Target::Web(u)) if u == "https://docs.rs/ureq"));
        for no in [
            "http://localhost:3000/x",
            "http://127.0.0.1/x",
            "https://user:pw@example.com/",
            "http://printer.local/",
            "http://[::1]/",
            "file:///etc/passwd",
            "http://intranet/",
            "https://x.internal/a",
        ] {
            assert_eq!(target(no), None, "{no}");
        }
        assert_eq!(web_target("https://example.com:8443/a"), Some("https://example.com:8443/a".into()));
    }

    #[test]
    fn only_public_addresses_count() {
        for private in [
            "10.1.2.3",
            "192.168.1.1",
            "172.16.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
            "224.0.0.1",
        ] {
            assert!(!public_ip(private.parse().unwrap()), "{private}");
        }
        for public in ["140.82.112.3", "1.1.1.1", "2606:4700::1111", "::ffff:8.8.8.8"] {
            assert!(public_ip(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn a_head_says_what_the_page_is() {
        let html = r#"<!doctype html><html><head>
            <title>Plain &amp; simple</title>
            <meta property="og:title" content="The &quot;real&quot; title">
            <meta name=description content='A page
               about things'>
            <meta property="og:site_name" content="Example">
            <meta property="og:image" content="/img/card.png">
            <link rel="apple-touch-icon" href="/apple.png"><link rel="icon" href="fav.ico">
            </head><body><meta property="og:title" content="not this"></body></html>"#;
        let m = read_meta(html);
        assert_eq!(m.title.as_deref(), Some("The \"real\" title"));
        assert_eq!(m.description.as_deref(), Some("A page about things"));
        assert_eq!(m.site_name.as_deref(), Some("Example"));
        assert_eq!(m.image.as_deref(), Some("/img/card.png"));
        assert_eq!(m.icon.as_deref(), Some("fav.ico"));
        assert_eq!(read_meta("<html><head><title>Only &#39;this&#x27;</title></head>").title.as_deref(), Some("Only 'this'"));
        assert_eq!(read_meta("<p>no head</p>"), Meta::default());
    }

    #[test]
    fn hrefs_join_their_page() {
        let base = "https://example.com/docs/page.html?x=1";
        assert_eq!(join(base, "/a.png").as_deref(), Some("https://example.com/a.png"));
        assert_eq!(join(base, "b.png").as_deref(), Some("https://example.com/docs/b.png"));
        assert_eq!(join(base, "//cdn.example.com/c.png").as_deref(), Some("https://cdn.example.com/c.png"));
        assert_eq!(join(base, "https://o.example/d.png").as_deref(), Some("https://o.example/d.png"));
        assert_eq!(join(base, "data:image/png;base64,xx"), None);
        assert_eq!(join("https://example.com", "e.png").as_deref(), Some("https://example.com/e.png"));
    }

    #[test]
    fn gh_answers_read() {
        let pr = r#"{"title":"Fix it","state":"OPEN","isDraft":false,"author":{"login":"octo"},"updatedAt":"2026-12-18T10:00:00Z","additions":3,"deletions":1,
            "statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"},{"status":"IN_PROGRESS","conclusion":""},{"state":"SUCCESS"}]}"#;
        let item = parse_gh(pr, true).unwrap();
        assert_eq!(
            (item.state, item.author.as_deref(), item.added, item.checks),
            (ItemState::Open, Some("octo"), 3, Some((Checks::Pending, 2, 3)))
        );
        let failing = r#"{"title":"x","state":"OPEN","statusCheckRollup":[{"status":"COMPLETED","conclusion":"FAILURE"},{"status":"COMPLETED","conclusion":"SUCCESS"}]}"#;
        assert_eq!(parse_gh(failing, true).unwrap().checks, Some((Checks::Failing, 1, 2)));
        let issue = r#"{"title":"Bug","state":"CLOSED","stateReason":"NOT_PLANNED","comments":[{},{}],"labels":[{"name":"bug"}]}"#;
        let item = parse_gh(issue, false).unwrap();
        assert_eq!((item.state, item.comments, item.labels.clone()), (ItemState::NotPlanned, Some(2), vec!["bug".to_owned()]));
        assert_eq!(parse_gh(r#"{"title":"y","state":"CLOSED"}"#, false).unwrap().state, ItemState::Completed);
        assert_eq!(parse_gh("nope", true), None);
    }

    /// Reaches the network: `cargo test -- --ignored live_page`.
    #[test]
    #[ignore]
    fn live_page() {
        let p = fetch_web("https://github.com/rust-lang/rust").expect("a preview");
        assert!(p.title.is_some(), "{p:?}");
        assert!(fetch_web("http://localhost.example.invalid/").is_none());
        // A public name pointing inward is refused.
        assert!(fetch_web("http://127.0.0.1.nip.io/").is_none());
    }

    #[test]
    fn times_read() {
        assert_eq!(rfc3339_secs("1970-01-02T00:00:00Z"), Some(86_400));
        assert_eq!(rfc3339_secs("2026-12-19T00:00:00Z"), Some(1_797_638_400));
        assert_eq!(rfc3339_secs("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(rfc3339_secs("1970-01-01T00:00:00.123Z"), Some(0));
        assert_eq!(rfc3339_secs("bad"), None);
    }
}
