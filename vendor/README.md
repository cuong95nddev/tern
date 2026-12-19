# Patched dependencies

Crates here replace their crates.io release through `[patch.crates-io]` in the
workspace `Cargo.toml`. Each is the published source with `examples/` (and
their `[[example]]` entries) left out, plus the changes listed below. Drop a
crate from here once a release carries its fix.

## gpui-pre 0.3.9

`src/elements/list.rs`, `ListElement::prepaint`: when the list's width
changes, the first layout included, every item became `Unmeasured` with no
size hint, so items not yet drawn counted as zero height. The scroll range
then covered only the visible items, and since a list with no overdraw
measures only what it shows, scrolling stopped at the first screen for good.
It also threw away hints set with `ListState::with_uniform_item_height`
before the first layout, which that method exists for. gpui-component's
`Diff` relies on exactly that, so a diff longer than its view could not be
scrolled. Items now keep their last height (or hint) as the hint until they
are measured again. Zed's `main` has the same code. Test:
`test_uniform_height_hint_survives_first_layout_and_width_change` (the
published crate's tests need Zed's workspace to build).

`src/svg_renderer.rs` and `Window::paint_svg`: the sprite atlas keeps an SVG by
its path and size for good, so an asset that changed under its path kept its old
picture. `RenderSvgParams` has a `generation`, and `bump_svg_generation` makes
every SVG render again. Tern's `icons` settings use it.

`src/scene.rs` (`Primitive::Hole`, `Scene::holes`, `PrimitiveBatch::Holes`) and
`Window::paint_hole`: a quad that clears what lies under it to transparent, so a
native view beneath the window's surface shows there, under whatever paints
after it. Tern's browser tabs put the page's WKWebView beneath GPUI's view
(`crates/tern-app/src/browser`); backgrounds come from templates, so painting
around the page, as herdr-gpui does, would need every template's cooperation.
The renderers draw holes with the quad shaders and blending off (Metal); the
DirectX renderer skips them, as a page there is a child window above the
surface, and so does the wgpu renderer (Linux), where no page is put beneath
it. Test: `browser::tests::holes_batch_in_paint_order` in tern-app.

## gpui-pre-apple 0.3.9 and gpui-pre-windows 0.3.9

`src/metal_renderer.rs` (`build_pipeline_state`, `build_path_sprite_pipeline_state`)
and `src/directx_renderer.rs` (`create_blend_state`,
`create_blend_state_for_path_sprite`): the blend kept the destination's alpha
whole (`One`), so each layer's alpha was added to what was under it rather
than laid over it. In an opaque window that changes nothing, but in a
see-through one (`WindowBackgroundAppearance::Transparent` or `Blurred`) a
few half-transparent backgrounds over each other came out fully opaque: a
panel at 30% over the window at 30% over the workspace at 30% was solid. The
destination's alpha now goes by `OneMinusSourceAlpha`, the usual "over", as
the wgpu renderer (Linux) already does with `PREMULTIPLIED_ALPHA_BLENDING`.

## gpui-pre-wgpu 0.3.9

Left out: `Cargo.lock`.

`src/wgpu_renderer.rs`: the draw loop matches every `PrimitiveBatch`, so the
`Holes` batch `gpui-pre` gains here (see above) needs an arm; it draws nothing.

## gpui-pre-macos 0.3.9

Left out: `Cargo.lock`.

`src/system_notifications.rs`, `NotificationCenter::show` and
`will_present_notification`: a notification's content had no sound, so every
one arrived silently (an agent that finished or needed an answer made no
sound), and the delegate let a notification shown while the app is in front
have a banner but no sound. The content now has the default sound and the
delegate presents it with `Sound`. `Cargo.toml` turns on
objc2-user-notifications' `UNNotificationSound` for it.

## gpui-component 0.7.3

Left out: `Cargo.lock`.

`src/diff/state.rs`: `DiffState::range_text` gives the source of a
`DiffLineRange` (the lines a review comment quotes), which only the crate's
own `text_for_lines` could read.

`src/title_bar.rs`: `TitleBar::controls(false)` leaves out the window controls,
so an app can draw them where it likes.

`src/diff/mod.rs`: `Diff::change_colors` sets the colors of added and removed
lines, which were always the theme's `success` and `danger`.

`src/text/compat.rs`, `TextView::image_source`: the component's `TextView`
wraps gpui-base's and forwards its builder methods, all but `image_source`.
Without it an image's URL went to GPUI's loader, which only fetches over
HTTP, so a Markdown preview showed none of a note's own images
(`![](img/shot.png)`). The method forwards to the base view's, as
`on_link_click` does.

`src/menu/context_menu.rs`, `open_menu`: a menu was opened whatever its
builder gave, so one that has items only in some places (Tern's chat offers
Copy and "Add to chat" over selected text, a terminal none while its program
takes the mouse) showed an empty box elsewhere. A builder that adds no item
now opens nothing.

`src/message_scroller.rs`, `MessageScrollerState::scroll_pages` and
`scroll_to_start`: the scroller had no way for keys to move it, so Tern's
chat transcript couldn't take PageUp / PageDown / Home / End as Orca's does.

## alacritty_terminal 0.26.0

Left out: `tests/` (46 MB of reference recordings) and its `[[test]]` entry.

`src/term/mod.rs`, `Term::input` / `Term::widen_for_emoji`: a character that
is one cell wide alone but has an emoji presentation (☁, ❤, ✔) followed by
VS16 (U+FE0F) stayed one cell wide, with VS16 kept as a zero-width char, so
the two-cell emoji glyph covered the next character. Programs that measure
text with Unicode's emoji rules (Claude Code through Node's `string-width`)
count it as two cells, so their cursor also drifted. It now becomes a wide
char with its spacer, as in kitty, WezTerm, Ghostty and Warp; only when the
cursor still sits right after it (not one in the last column). Test:
`vs16_widens_text_emoji`.

## gpui-base 0.7.3

`src/input/`: `set_caret` (bar, block or underline, its thickness, whether it
blinks) and `set_gutter_padding` on an input's state, which had these as
constants.

Left out: `Cargo.lock`.

`src/resizable/panel.rs`, `ResizablePanel::transient`: a panel drawn at its
`size` without telling the state. The state keeps a panel's size from its
first prepaint, so a dock that opened with an animation kept the first
frame's sliver as its width; a transient panel's passing sizes stay its own.

`src/text/format/markdown.rs`, `unknown_html`: tag-shaped prose in Markdown
(`<Button>`, `<T>`) went to the HTML parser, which took it for an element and
the words vanished. A tag GitHub's sanitizer doesn't allow is shown as text
(Orca's `remarkUnknownHtmlAsText`); known tags beside it still render.

`src/text/node.rs`, `table_cell_padding_x`: a table cell draws `px_3`, in
rems, but its column was measured with 24 pixels, so with a UI font size over
16 each column was short of its text by the difference and broke a word
("director", "y") beside free room. The padding is taken at the rem,
rounded up to device pixels as layout rounds it.

`src/input/editor/gutter_markers.rs` (new), `src/input/base/element.rs`
(`layout_line_numbers`, `layout_gutter_markers`), `src/input/base/kind.rs`
(`InputExtras::gutter_markers_*`): the code editor had no way to put an icon
in a line's gutter, which file tabs need for "is implemented by" / "overrides"
markers (as in IntelliJ). `EditorState::set_gutter_markers` takes markers by
line; each is tracked by its line's byte range through edits (with the same
`adjust_range_for_edit` the decorations use), so it stays on its line while
the user types and goes with the line when deleted. They are drawn in a
16px column between the line numbers and the fold icons; a click calls the
host's `GutterMarkerHandler`, a hover shows the host's tooltip view.

`src/input/editor/lsp/definitions.rs`, `handle_click_hover_definition`, and
`Lsp::alt_click`: a ⌘⌥-click (Ctrl+Alt on Windows / Linux) on the text was
ignored; it now calls `Lsp::alt_click` with the clicked offset when the host
set one (go to implementations).

`src/selectable_text.rs`, `SelectableText::with_highlights` and `layout`:
selectable plain text could only be drawn in one style, and its layout was
out of reach, so Tern's chat could not make a command's colored output or a
⌘-hovered link selectable. Highlights go to its `StyledText`; the layout is
the `StyledText`'s, to find the char under the mouse.

`src/text/text_view.rs`, `TextView::code_block_body` (with `state.rs` and
`node.rs`; gpui-component's `src/text/compat.rs` passes it on): a code block
could only show its text, so a `mermaid` block in Tern's chat couldn't be its
diagram (T3 Code's `MermaidDiagram`). What the host gives for a block shows
in place of its text, in its box and under its actions; None keeps the text.

`src/text/inline.rs` and `src/text/text_view.rs`, `right_clicked_link`
(gpui-component's `src/text/mod.rs` passes it on): a right press on a
Markdown link opened it (the click handler took any button), and a context
menu could not know which link it was over. Only the left button opens a
link now; a right press notes the link under it, with where, and
`right_clicked_link` gives it while the mouse is still there, so Tern's
chat menu offers Orca's link rows (open each way, reveal, copy).

`src/text/inline.rs` and `src/text/text_view.rs`, `hovered_link` /
`observe_hovered_link` (gpui-component's `src/text/mod.rs` passes them on):
nothing told which link the mouse was over, so a chat could not preview a
link on hover (Orca's `NativeChatLinkPeek`). As the mouse enters a link the
element notes its URL and the box of its line under the mouse, and clears it
as the mouse leaves it (only the one it noted itself); observers of the
global hear each change.

The crate's own tests need its dev-dependencies (criterion, gpui-fast), which
are not built here, so these changes are covered by the app's tests and use.

## gpui-pre, gpui-pre-apple, gpui-pre-macos and gpui-pre-windows 0.3.9: `window-capture`

A new feature, `window-capture`, compiles `Window::render_to_image` (and the
platform window's and the Metal and DirectX renderers' `render_to_image`
under it) outside `test-support`: `src/window.rs`, `src/platform.rs`,
`src/metal_renderer.rs` (and its `read_texture_to_image`), the macOS and
Windows `src/window.rs`, and `src/directx_renderer.rs` take
`feature = "window-capture"` in their `cfg`s, and each crate's `Cargo.toml`
declares it (passing it on to the crates under it). Tern turns it on so an
agent can see the window as it was last drawn (`tern --shot`),
without screen recording permission and even when the
window is covered. The code is unchanged.

## gpui-pre 0.3.9, gpui-pre-macos 0.3.9 and gpui-component 0.7.3: hiding the traffic lights

`Window::set_traffic_lights_hidden` (`PlatformWindow::set_traffic_lights_hidden`,
macOS only) hides the standard close, minimize and zoom buttons; the macOS window
hides them again on each layout pass, as AppKit can recreate them. gpui-component's
`TitleBar` without its `controls` hides them and drops the 80px kept for them on
the left, so a window that draws its own buttons has none of the system's. Tern
draws its own where a template puts `window_close`, `window_minimize` and
`window_maximize` once `title_bar.controls` is hidden.

## gpui-component 0.7.3: dictation turned off

`src/speech/system/macos.rs`: with Siri and Dictation turned off in System
Settings, `SFSpeechRecognizer` still says it can recognize on the device,
then fails each request with kLSRErrorDomain 201. That error is now
`SpeechError::Unsupported`, as a recognizer that can't work, rather than a
recognizer failure, so the chat's mic (dictation, `chat_view.rs`) tells the
user to turn Dictation on.

## taffy 0.13.0

`src/tree/cache.rs`, `Cache`: a node's size measurements were kept one per
kind of input (which dimensions are known, which space is min-content), so
two inputs of one kind evicted each other. A flex item is measured at its
basis (0 for a growing item) and again at its resolved width, at every level
of nesting, and each level threw away the level below's results: a nested
tree was measured exponentially often. The Settings page of 7 agents measured
its text 116,295 times a frame (64 ms of layout in a debug build, each
frame it scrolled); now 1,596 (2.7 ms). The cache now replaces its entries
in clock (second chance) order, as taffy 0.17 does; gpui-pre pins 0.13, whose
API 0.17 changed. Tests: `tree::cache::tests` (`cargo test --manifest-path
vendor/taffy/Cargo.toml --target-dir target --lib`).

- gpui-base `input`: `TextareaState` takes decorations (Tern): `TextareaExtras`
  in `base/kind.rs` and `InputBaseState::<TextareaMode>::set_decorations` in
  `editor/decorations.rs` (one collection the owner replaces; it slides with
  edits). The chat box colors its fenced code blocks with it.
