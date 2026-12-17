# Browser Tabs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Web links open in a native browser tab in Tern's center tab bar.

**Architecture:** Port herdr-gpui's browser core (wry page beneath GPUI's view, router NSView above it, parking, popups, key routing). GPUI gets a `paint_hole` primitive so the page shows through whatever templates paint. A `BrowserView` per tab, rendered by a `browser` template, lives in `CenterTab::Browser`; one router function sends every web link to it or to the system browser.

**Tech Stack:** Rust, vendored gpui-pre 0.3.9 (Metal / DirectX), wry 0.58.2, objc2 0.6 / objc2-app-kit 0.3 / objc2-web-kit 0.3.

**Spec:** `docs/superpowers/specs/2026-12-16-browser-tabs-design.md`

## Global Constraints

- Code and comments in English; UI through the template engine (`templates.json`).
- Build in the repo's own `target/`; no `cargo clean` before builds.
- macOS and Windows only (`cfg(any(target_os = "macos", windows))`); elsewhere links go to the system browser.
- Only `http`/`https` open in tabs; pages navigate only to http(s) and `about:blank`/`about:srcdoc`.
- Downloads refused (`with_download_started_handler(|_, _| false)`).
- herdr code ported under Apache-2.0: add a NOTICE entry.
- Must pass CI fmt/clippy/test and Windows `cargo xwin clippy`.

## Review Focus

- A hidden page (other tab, other workspace) must not take clicks or drags: test that `present([])` hides and parks every page (live check).
- Typing `localhost:3000` in the address field must go to `http://localhost:3000/`, not a search: unit test in Task 3.
- A popup closed by its script must close its tab even when the event queue was full: herdr's test ported in Task 3.
- ⌘W / ⌘1–9 / ctrl-tab must still work while the page has focus: routing unit tests in Task 3 (`route`, `leaves`).
- Restoring a workspace whose saved browser URL is not http(s) must not open a tab: test in Task 5.

---

### Task 1: GPUI hole primitive + transparent main window

**Files:**
- Modify: `vendor/gpui-pre/src/scene.rs` (new `Hole` primitive kind + `PrimitiveBatch::Holes`), `vendor/gpui-pre/src/window.rs` (`pub fn paint_hole(&mut self, bounds: Bounds<Pixels>)`), `vendor/gpui-pre-apple/src/metal_renderer.rs` + `shaders.metal` (pipeline with blending off writing 0), `vendor/gpui-pre-windows/src/directx_renderer.rs` (skip the batch), `vendor/README.md` (note the patch).
- Modify: `crates/tern-app/src/style.rs` / `platform` (macOS: main window GPUI-transparent, NSWindow opaque with the window bg color when the theme is opaque).

- [ ] Hole stored as a `Quad`-shaped primitive (bounds, content mask, order); inserted into the bounds tree like a quad so later overlapping paints get higher order.
- [ ] `cargo test -p gpui-pre scene` passes (existing); add `holes_batch_in_paint_order` asserting a hole between two quads yields batches Quads, Holes, Quads.
- [ ] Main window looks unchanged (screenshot) with the opaque theme and with `background_opacity < 1`.

### Task 2: Dependencies + browser core port

**Files:**
- Modify: `crates/tern-app/Cargo.toml`: `[target.'cfg(any(target_os = "macos", windows))'.dependencies] wry = { version = "=0.58.2", default-features = false, features = ["os-webview"] }`; macOS: `objc2-app-kit` (NSView, NSEvent, NSResponder, NSTrackingArea, NSDragging, NSColor, NSAppearance, NSWindow), `objc2-web-kit` (WKWebView, WKUIDelegate, WKWebViewConfiguration), `block2`, `dispatch2`.
- Create: `crates/tern-app/src/browser/{mod.rs,page.rs,stacking.rs,parking.rs,popup.rs,page_keys.rs}` (+ `building.rs` on Windows).

**Interfaces (Produces):**
- `pub struct Page`: `new(view: wry::WebView, window: &Window) -> anyhow::Result<Self>`, `show()`, `hide()`, `focus()`, `blur()`, `holds_keyboard() -> bool`, `set_light(bool)`, `raw() -> &wry::WebView`.
- `pub struct PageElement::new(page: Rc<Page>) -> Self` — places the view in prepaint, paints `paint_hole` (macOS), blurs on outside click, `Router::follow`.
- `pub enum PageEvent { Title(String), Url(String), Loading(bool), NewWindow(String), #[cfg(macos)] Opened(String, Popup), #[cfg(macos)] Closed }` delivered through `pub struct Outbox` (bounded `sync_channel(64)`).
- `pub fn build_page(url: &str, outbox: &Outbox, window: &Window) -> anyhow::Result<Page>` (macOS sync; Windows via `building`).
- `pub fn navigable(url: &str) -> bool`.

- [ ] Port herdr tests: `pages_only_navigate_to_web_addresses`, `page_reports_are_bounded`, `page_keys` route tests.
- [ ] `cargo test -p tern-app browser` passes.

### Task 3: Address parsing + key routing to Tern's keymap

**Files:** `crates/tern-app/src/browser/mod.rs`, `page_keys.rs`.

- [ ] `pub fn address(typed: &str) -> Option<String>`; tests: `"example.com"` → `https://example.com/`, `"localhost:3000"` → `http://localhost:3000/`, `"127.0.0.1:8080/x"` → `http://127.0.0.1:8080/x`, `"https://a.test/b"` unchanged, `"rust gpui"` → `https://duckduckgo.com/?q=rust+gpui`, `""` → `None`, `"file:///etc"` → search (never a file URL).
- [ ] `page_keys::leaves` uses a fixed list matched against Tern's bindings: cmd-1..9, ctrl-tab, ctrl-shift-tab, cmd-t, cmd-w, cmd-p, cmd-shift-p, cmd-l, cmd-r, cmd-alt-i, cmd-shift-[ / ], cmd-= / cmd-- / cmd-0 (page zoom). Test `tab_keys_leave_the_page`.

### Task 4: BrowserView + template

**Files:** Create `crates/tern-app/src/browser/view.rs`; modify `templates.json` (`browser` template: chrome row with `back`, `forward`, `reload`, `address` slot, `external` buttons, `page` slot below), `menus.rs`/keymap for `BrowserFocusAddress`, `BrowserReload`, `BrowserInspector` actions.

**Interfaces (Produces):** `BrowserView::new(url: String, window, cx) -> Self`; `url() -> &str`; `title() -> SharedString`; `set_shown(bool, cx)`; `emit BrowserEvent::{TitleChanged, OpenTab(String), Close}`.

- [ ] Page events polled by a `cx.spawn` loop on a 16 ms timer only while events arrive (wake via `cx.notify`).
- [ ] Live check: open `https://example.com`, back/forward/reload work, address field navigates.

### Task 5: Workspace tab + link router + persistence

**Files:** `workspace.rs` (`CenterTab::Browser`, `open_browser(url, window, cx)`, `OpenBrowser` action, every `CenterTab` match), `window_state.rs` (`SavedTab::Browser { url }`), `main_window.rs` (hide pages of an inactive workspace), `settings.rs` (`browser.open_links`), `browser/mod.rs` (`pub fn open(url: &str, shift: bool, window: &mut Window, cx: &mut App)`), call sites: `terminal_view.rs:1999`, `chat_view.rs:3520,4072`, `viewer.rs:1008`, `services_view.rs:200`, `status_widget.rs:94`, `file_tree_view.rs:755`.

- [ ] Test `restore_skips_non_web_browser_tabs`: `SavedTab::Browser { url: "file:///x" }` restores no tab.
- [ ] Test `open_links_setting_defaults_to_tern`.
- [ ] Live: ⌘-click a URL in a terminal opens a browser tab; ⇧⌘-click opens Safari; the palette draws over the page; switching tabs hides the page.

### Task 6: Checks + NOTICE

- [ ] `cargo fmt --check`, CI grep, `cargo clippy --all-targets -D warnings`, `cargo test`, `cargo xwin clippy --target x86_64-pc-windows-msvc`.
- [ ] NOTICE: herdr-gpui browser code, Apache-2.0.
