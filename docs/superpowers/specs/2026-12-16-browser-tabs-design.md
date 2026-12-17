# Browser tabs

## Intent

Web links opened inside Tern (a terminal ⌘-click, a chat link, a Markdown
link, a service's port) open in a browser tab in Tern's center tab bar,
beside terminals and files, instead of jumping to Safari or Chrome. Like
t3code's in-app browser, but as a center tab.

## Goals

- `CenterTab::Browser`: a native web page (WKWebView on macOS, WebView2 on
  Windows) with a chrome row: back, forward, reload/stop, an address field,
  "open in system browser".
- Every place that opens a web link goes through one router that picks the
  in-app tab or the system browser.
- Setting `browser.open_links`: `"tern"` (default) or `"system"`. Shift held
  on the click always picks the system browser.
- Only http(s) opens in a tab; any other scheme goes to the OS as today.
- A link whose URL a tab already shows activates that tab.
- `window.open` / target=_blank popups become new browser tabs; on macOS
  they are linked to their opener (OAuth sign-in flows work) and close
  their tab on `window.close()`.
- Tern's own overlays (palette, menus, popovers, toasts, dialogs) draw over
  the page on macOS.
- Keys: while the page has focus it gets keys first, except cut/copy/paste
  (sent as edit actions), the macOS app keys (quit, hide, minimize, cycle
  windows) and Tern's tab-switching keys. ⌘L focuses the address field,
  ⌘R reloads, ⌘⌥I opens the Web Inspector (debug builds and release).
- Browser tabs are saved and restored with the workspace (their URL).

## Non-goals (this round)

- Auto-opening a preview when a dev server starts, port discovery cards.
- Annotations, screenshots, recordings, device emulation, profiles.
- Linux (wry has no GPUI child-view backend there): links keep opening in
  the system browser.
- Windows overlays drawing over the page (see Windows below).

## Anti-goals

- The page covering Tern's palette/menus on macOS.
- A hidden page swallowing clicks, drags or keys meant for Tern.
- Pages navigating to `file:` or app schemes (`vscode://`, ...).
- Downloads written to disk silently.

## Approaches

- A. Native view above GPUI, hidden whenever an overlay is open. Small, but
  every popover blanks the page.
- **B (picked).** Port herdr-gpui's browser core (Apache-2.0, credited in
  NOTICE): the page lies *beneath* GPUI's view; GPUI leaves the page's
  rectangle transparent; a router NSView above GPUI forwards mouse events
  to the page unless GPUI's hit test found something over it. Windows
  keeps the child window above GPUI (approach A there, minus overlay
  hiding for now).

## Design

### Transparent hole (vendored GPUI, macOS)

herdr paints every background *around* the pages. Tern's backgrounds come
from templates, including user themes, so instead GPUI gets a primitive
that clears: `Window::paint_hole(bounds)` adds a `Hole` primitive whose
Metal pipeline writes (0,0,0,0) with blending off. The page element paints
one at its bounds; anything painted later (overlays, deferred popovers)
has a higher draw order and draws over it. DirectX: the batch is skipped
(no-op).

GPUI's layer clears to transparent only in the `Transparent` appearance,
so the main window always runs GPUI `Transparent` on macOS and, when the
theme wants an opaque window, makes the NSWindow opaque again with the
theme's window background color (herdr `window/backdrop/macos.rs`).

### Browser module (`crates/tern-app/src/browser/`)

- `page.rs`: `Page` (wry view + router), `PageElement` (fills its space,
  places the native view in prepaint, paints the hole, blurs the page on a
  click elsewhere).
- `stacking.rs`, `parking.rs`, `popup.rs`, `page_keys.rs`: ported from
  herdr nearly as is.
- `mod.rs`: the event queue (title, URL, loading, new window, popup opened,
  popup closed), `navigable()`, URL parsing of what's typed in the address
  field (scheme-less `example.com` → https, `localhost:3000` → http, other
  text → a search engine URL, DuckDuckGo).
- `view.rs`: `BrowserView` entity, one per tab, owning its `Page`. Chrome
  rendered by a `browser` template in `templates.json`; behavior attached
  by `frame`/`slot`. Address field is a gpui-component `Input`.

Visibility is explicit: `Workspace::render` tells each browser tab whether
it is the shown tab of a shown pane; `MainWindow` hides a workspace's pages
when it switches away from it. Hidden pages are parked off-window (AppKit
still hit-tests hidden views during drags).

### Link routing

`browser::open(url, shift, window, cx)`: if the setting is `tern`, Shift is
not held, the URL is http(s), and the platform has a browser → dispatch
`OpenBrowser(url)` to the workspace; else `cx.open_url`. Call sites: the
terminal link click, chat links and the chat `open_url` button, the
Markdown viewer, Services/status widget ports, the file tree's open-URL.

### Workspace

- `CenterTab::Browser { view, _sub }`; title is the page title (falls back
  to host), icon `globe`.
- `SavedTab::Browser { url }` restores it.
- New tabs open in the focused pane, like files.

### Windows

The WebView2 child sits above GPUI; Tern's overlays that reach it are
hidden behind it for now. wry's Windows build needs the page built off the
App borrow (herdr `building.rs`); ported. Must pass `cargo xwin clippy`.

## Left to the builder

Exact template markup of the chrome row, the precise list of "leave the
page" keys (match Tern's keymap: ⌘1–9, ctrl-tab, ⌘T, ⌘W, ⌘P, ⌘L), the
DirectX no-op detail.
