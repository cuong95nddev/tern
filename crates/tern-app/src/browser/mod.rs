//! Browser tabs: web pages in Tern's center tab bar, in the platform's own
//! web view (WKWebView on macOS, WebView2 on Windows), and the one place
//! every web link Tern opens goes through ([`open`]).
//!
//! The page lies beneath the window's drawing on macOS, so Tern's overlays
//! draw over it ([`page`], [`stacking`]); a hidden page is moved out of the
//! window ([`parking`]); keys go to a focused page first ([`page_keys`]);
//! popups become tabs of their own ([`popup`]). Those parts are ported from
//! herdr-gpui's browser (Apache-2.0, see NOTICE).

#[cfg(any(target_os = "macos", windows))]
mod build;
#[cfg(any(target_os = "macos", windows))]
mod page;
#[cfg(target_os = "macos")]
mod page_keys;
#[cfg(target_os = "macos")]
mod parking;
#[cfg(target_os = "macos")]
mod popup;
#[cfg(target_os = "macos")]
mod stacking;
mod view;

pub use view::{BrowserEvent, BrowserView};

use gpui_kit::*;
use schemars::JsonSchema;
use serde::Deserialize;

/// What a page's native calls give (no page is made on Linux).
#[cfg(any(target_os = "macos", windows))]
pub type Result<T> = std::result::Result<T, String>;

/// Open `.0` in a browser tab of the workspace the action reaches, or in
/// the system browser when none does.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = browser, no_json)]
pub struct OpenBrowser(pub SharedString);

actions!(
    browser,
    [
        /// Focus the address field of the browser tab.
        FocusAddress,
        /// Load the page again.
        Reload,
        /// Go back in the page's history.
        Back,
        /// Go forward in the page's history.
        Forward,
        /// Open the Web Inspector for the page.
        Inspector,
        /// Zoom the page in.
        ZoomIn,
        /// Zoom the page out.
        ZoomOut,
        /// Show the page at its own size.
        ZoomReset,
    ]
);

/// Where web links open: `browser.open_links` in settings.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OpenLinks {
    /// In a browser tab in Tern.
    #[default]
    Tern,
    /// In the system's browser.
    System,
}

/// The `browser` settings, kept as a global.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserConfig {
    /// Where web links open: `"tern"`, in a browser tab (the default), or
    /// `"system"`, in the system's browser. ⌘-click (Ctrl-click off macOS)
    /// or Shift-click always opens the system's browser; in a terminal,
    /// where ⌘-click opens a link, ⌘⇧-click does.
    pub open_links: OpenLinks,
}

impl Global for BrowserConfig {}

/// Whether this platform has browser tabs.
/// The page of a new tab, before an address is typed.
pub const BLANK: &str = "about:blank";

pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// Binds the browser tab's keys and the fallback for [`OpenBrowser`].
pub fn init(cx: &mut App) {
    use crate::platform::bind;
    cx.bind_keys([
        bind("cmd-l", FocusAddress, Some("Browser")),
        bind("cmd-r", Reload, Some("Browser")),
        bind("cmd-[", Back, Some("Browser")),
        bind("cmd-]", Forward, Some("Browser")),
        bind("cmd-alt-i", Inspector, Some("Browser")),
        bind("cmd-=", ZoomIn, Some("Browser")),
        bind("cmd-+", ZoomIn, Some("Browser")),
        bind("cmd--", ZoomOut, Some("Browser")),
        bind("cmd-0", ZoomReset, Some("Browser")),
    ]);
    // No workspace took it (a dialog, the agents panel, a window without
    // one): a window's workspace, else the system browser.
    cx.on_action(|action: &OpenBrowser, cx| {
        if !crate::main_window::open_browser(&action.0, None, cx) {
            cx.open_url(&action.0);
        }
    });
}

/// Opens web link `url`: in a browser tab, unless `browser.open_links` is
/// `system`, the click asked for the system's browser (`system`, see
/// [`system_held`]), the platform has no browser tabs, or the URL is not
/// http(s), which go to the system as before.
pub fn open(url: &str, system: bool, window: &mut Window, cx: &mut App) {
    if in_tab(url, system, cx) {
        window.dispatch_action(Box::new(OpenBrowser(url.to_owned().into())), cx);
    } else {
        cx.open_url(url);
    }
}

/// Whether a click with `modifiers` asks for the system's browser: ⌘
/// (Ctrl off macOS) or Shift held, as t3code does. A terminal's links need
/// ⌘ to open at all, so there only Shift asks for it.
pub fn system_held(modifiers: &Modifiers) -> bool {
    modifiers.secondary() || modifiers.shift
}

/// Whether [`open`] puts `url` in a browser tab.
pub fn in_tab(url: &str, system: bool, cx: &App) -> bool {
    let setting = cx.try_global::<BrowserConfig>().map(|c| c.open_links).unwrap_or_default();
    SUPPORTED && !system && setting == OpenLinks::Tern && is_web(url)
}

/// Whether `url` is an http(s) address with a host.
pub fn is_web(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        return false;
    };
    rest.split(['/', '?', '#']).next().is_some_and(|host| !host.is_empty() && !host.contains(char::is_whitespace))
}

/// Pages navigate only to web addresses and blank pages. Anything else,
/// such as `file:` or an application's scheme, stays unopened rather than
/// reaching the OS.
pub fn navigable(url: &str) -> bool {
    url == "about:blank" || url.starts_with("about:srcdoc") || is_web(url)
}

/// The address to load for what was typed in the address field: a web
/// address as it is, a host without a scheme over https (http for
/// `localhost` and IP addresses, where dev servers run), anything else a
/// web search. `None` for nothing typed.
pub fn address(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    if is_web(typed) {
        return Some(typed.to_owned());
    }
    if !typed.contains("://") && !typed.contains(char::is_whitespace) {
        let host_port = typed.split(['/', '?', '#']).next().unwrap_or("");
        let host = host_port
            .rsplit_once(':')
            .map_or(host_port, |(h, port)| if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) { h } else { host_port });
        let hostlike = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
        let local = host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok();
        if hostlike && (local || (host.contains('.') && !host.starts_with('.') && !host.ends_with('.'))) {
            let scheme = if local { "http" } else { "https" };
            let path = if typed.len() == host_port.len() { "/" } else { "" };
            return Some(format!("{scheme}://{typed}{path}"));
        }
    }
    Some(format!("https://duckduckgo.com/?q={}", query(typed)))
}

/// `text` as a URL query value: spaces as `+`, other reserved bytes
/// percent-encoded.
fn query(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b' ' => out.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{BrowserConfig, OpenLinks, address, navigable, system_held};

    #[test]
    fn typed_addresses() {
        let a = |t: &str| address(t);
        assert_eq!(a("example.com").as_deref(), Some("https://example.com/"));
        assert_eq!(a("localhost:3000").as_deref(), Some("http://localhost:3000/"));
        assert_eq!(a("127.0.0.1:8080/x").as_deref(), Some("http://127.0.0.1:8080/x"));
        assert_eq!(a("https://a.test/b").as_deref(), Some("https://a.test/b"));
        assert_eq!(a("  docs.rs/wry  ").as_deref(), Some("https://docs.rs/wry"));
        assert_eq!(a("rust gpui").as_deref(), Some("https://duckduckgo.com/?q=rust+gpui"));
        assert_eq!(a("file:///etc").as_deref(), Some("https://duckduckgo.com/?q=file%3A%2F%2F%2Fetc"));
        assert_eq!(a("hello").as_deref(), Some("https://duckduckgo.com/?q=hello"));
        assert_eq!(a(""), None);
        assert_eq!(a("   "), None);
    }

    #[test]
    fn pages_only_navigate_to_web_addresses() {
        for allowed in ["https://a.test/", "http://localhost:3000/x", "HTTPS://A.TEST", "about:blank"] {
            assert!(navigable(allowed), "{allowed}");
        }
        for denied in ["file:///etc/passwd", "vscode://file/x", "mailto:a@b.test", "data:text/html,x", "https://", "http:///x"] {
            assert!(!navigable(denied), "{denied}");
        }
    }

    #[test]
    fn modifier_clicks_open_the_system_browser() {
        use gpui_kit::Modifiers;
        assert!(!system_held(&Modifiers::default()));
        assert!(system_held(&Modifiers::secondary_key()));
        assert!(system_held(&Modifiers { shift: true, ..Default::default() }));
    }

    #[test]
    fn open_links_setting_defaults_to_tern() {
        assert_eq!(BrowserConfig::default().open_links, OpenLinks::Tern);
        let parsed: BrowserConfig = serde_json::from_str(r#"{"open_links":"system"}"#).unwrap();
        assert_eq!(parsed.open_links, OpenLinks::System);
        let empty: BrowserConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.open_links, OpenLinks::Tern);
    }

    /// A hole (`Window::paint_hole`, the vendored GPUI's patch) clears what
    /// was painted under it and nothing painted over it: it batches between
    /// the quads it overlaps, in paint order.
    #[test]
    fn holes_batch_in_paint_order() {
        use gpui_kit::{Bounds, ContentMask, Primitive, PrimitiveBatch, Quad, ScaledPixels, Scene, point, size};
        let area =
            |x: f32| Bounds::<ScaledPixels>::new(point(ScaledPixels(x), ScaledPixels(0.)), size(ScaledPixels(100.), ScaledPixels(100.)));
        let quad = |x: f32| Quad { bounds: area(x), content_mask: ContentMask { bounds: area(0.).union(&area(x)) }, ..Default::default() };
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0.));
        scene.insert_primitive(Primitive::Hole(quad(10.)));
        scene.insert_primitive(quad(20.));
        scene.finish();
        let kinds: Vec<&str> = scene
            .batches()
            .map(|b| match b {
                PrimitiveBatch::Quads(_) => "quads",
                PrimitiveBatch::Holes(_) => "holes",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["quads", "holes", "quads"]);
    }
}
