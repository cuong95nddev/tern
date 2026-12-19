//! File tab: preview / light editor (tree-sitter) and diff vs HEAD.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::component::input::{
    CaretLook, CaretShape, DefinitionProvider, Editor, EditorState, GoToDefinition, GutterMarker, InputEvent, Position, Rope, RopeExt,
    TabSize,
};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme, WindowExt};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tern_fs::ops;

use crate::diff_pane::{DiffPane, language_for};
use crate::platform::bind;
use crate::symbols;
use crate::template::{Framed, on_event};

const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

actions!(viewer, [Save, ToggleDiff, TogglePreview, OpenExternal, ToggleWordWrap, GoToImplementation, GoToSuper, AddSelectionToChat]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        bind("cmd-s", Save, Some("Viewer")),
        // ⌘-click works too; F12 as in VS Code.
        bind("f12", GoToDefinition, Some("Viewer")),
        bind("cmd-shift-d", ToggleDiff, None),
        bind("cmd-shift-v", TogglePreview, None),
        bind("cmd-shift-o", OpenExternal, None),
        // Only where an editor has focus: in a terminal, Option-Z is typed.
        bind("alt-z", ToggleWordWrap, Some("Viewer")),
        // As in IntelliJ; ⌘⌥-click goes to implementations too.
        bind("cmd-alt-b", GoToImplementation, Some("Viewer")),
        bind("cmd-u", GoToSuper, Some("Viewer")),
        bind("alt-z", ToggleWordWrap, Some("Scratch")),
    ]);
}

/// Flip word wrap for every file and scratch editor. Each one picks it up
/// with [`sync_word_wrap`] when next drawn.
pub fn toggle_word_wrap() {
    crate::window_state::set_word_wrap(!crate::window_state::word_wrap());
}

/// Bring `editor` to the shared word wrap choice; `wrap` is what it was last set to.
pub fn sync_word_wrap(editor: &Entity<EditorState>, wrap: &mut bool, window: &mut Window, cx: &mut App) {
    let want = crate::window_state::word_wrap();
    if *wrap != want {
        *wrap = want;
        editor.update(cx, |ed, cx| ed.set_soft_wrap(want, window, cx));
    }
}

/// What element `editor` set in an editor.
#[derive(Clone, Copy, PartialEq)]
pub struct EditorLook {
    line_numbers: bool,
    folding: bool,
    whitespace: bool,
    gutter_padding: Pixels,
    caret: CaretLook,
    tab_size: usize,
    hard_tabs: bool,
    indent_guides: bool,
}

impl Default for EditorLook {
    /// How a new editor looks.
    fn default() -> Self {
        let tab = TabSize::default();
        Self {
            line_numbers: true,
            folding: true,
            whitespace: false,
            gutter_padding: px(0.),
            caret: CaretLook::default(),
            tab_size: tab.tab_size,
            hard_tabs: tab.hard_tabs,
            indent_guides: true,
        }
    }
}

/// Bring `editor` to element `editor`; `look` is what it was last set to.
pub fn sync_look(editor: &Entity<EditorState>, look: &mut EditorLook, window: &mut Window, cx: &mut App) {
    let el = crate::style::el("editor", cx);
    let shape = match el.text("cursor").as_ref() {
        "block" => CaretShape::Block,
        "underline" => CaretShape::Underline,
        _ => CaretShape::Bar,
    };
    let want = EditorLook {
        line_numbers: el.num("line_numbers") != 0.,
        folding: el.num("folding") != 0.,
        whitespace: el.num("whitespace") != 0.,
        gutter_padding: el.px("gutter_padding"),
        caret: CaretLook { shape, width: el.px_opt("cursor_width"), blink: el.num("cursor_blink") != 0. },
        tab_size: (el.num("tab_size") as usize).max(1),
        hard_tabs: el.num("hard_tabs") != 0.,
        indent_guides: el.num("indent_guides") != 0.,
    };
    if *look != want {
        *look = want;
        editor.update(cx, |ed, cx| {
            ed.set_line_number(want.line_numbers, window, cx);
            ed.set_folding(want.folding, window, cx);
            ed.set_show_whitespaces(want.whitespace, window, cx);
            ed.set_gutter_padding(want.gutter_padding, cx);
            ed.set_caret(want.caret, cx);
            ed.set_tab_size(TabSize { tab_size: want.tab_size, hard_tabs: want.hard_tabs }, cx);
            ed.set_indent_guides(want.indent_guides, window, cx);
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Edit,
    Diff,
    /// Rendered Markdown of the editor's current text (unsaved edits included).
    Preview,
}

fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["md", "markdown", "mdx"].iter().any(|m| e.eq_ignore_ascii_case(m)))
}

pub(crate) fn image_format(path: &Path) -> Option<ImageFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        "pbm" | "pgm" | "ppm" | "pnm" => ImageFormat::Pnm,
        _ => return None,
    })
}

pub struct ViewerState {
    path: Option<PathBuf>,
    mode: Mode,
    unsaved: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ViewerEvent {
    /// A relative link in the Markdown preview points at this file.
    OpenFile(PathBuf),
    /// Go to definition landed in another file: open it at 1-based `line`, `col`.
    OpenFileAt { path: PathBuf, line: u32, col: u32 },
    /// Several places to go (implementations, super methods): offer them.
    ChooseTargets { title: String, targets: Vec<crate::palette::Target> },
}

/// Go to definition for the open file: from its language server, else (no
/// server, not ready, nothing found) from the workspace's [`symbols::Index`].
struct Definitions {
    index: Arc<symbols::Index>,
    lsp: Arc<tern_lsp::Manager>,
    path: PathBuf,
}

impl DefinitionProvider for Definitions {
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Vec<lsp_types::LocationLink>>> {
        let Some(range) = text.word_range(offset) else { return Task::ready(Ok(vec![])) };
        let name = text.slice(range.clone()).to_string();
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            return Task::ready(Ok(vec![]));
        }
        let origin = lsp_types::Range::new(text.offset_to_position(range.start), text.offset_to_position(range.end));
        let at = text.offset_to_position(offset);
        let (index, lsp, path, text) = (self.index.clone(), self.lsp.clone(), self.path.clone(), text.clone());
        cx.background_spawn(async move {
            if lsp.supports(&path)
                && let Ok(found) = lsp.definition_now(&path, at).await
                && !found.is_empty()
            {
                return Ok(found
                    .into_iter()
                    .filter_map(|l| {
                        Some(lsp_types::LocationLink {
                            origin_selection_range: Some(origin),
                            target_uri: symbols::path_to_uri(&l.path)?,
                            target_range: l.range,
                            target_selection_range: l.range,
                        })
                    })
                    .collect());
            }
            let hits = index.lookup(&name, &path, &text, (origin.start.line, origin.start.character));
            Ok(hits
                .into_iter()
                .filter_map(|(path, d)| {
                    let target = lsp_types::Range::new(Position::new(d.line, d.col), Position::new(d.line, d.end_col));
                    Some(lsp_types::LocationLink {
                        origin_selection_range: Some(origin),
                        target_uri: symbols::path_to_uri(&path)?,
                        target_range: target,
                        target_selection_range: target,
                    })
                })
                .collect())
        })
    }
}

pub struct Viewer {
    root: PathBuf,
    symbols: Arc<symbols::Index>,
    /// The workspace's language servers.
    lsp: Arc<tern_lsp::Manager>,
    /// The file the language servers were told this tab shows.
    lsp_doc: Option<PathBuf>,
    path: Option<PathBuf>,
    editor: Entity<EditorState>,
    /// The editor's soft wrap, kept in step with [`crate::window_state::word_wrap`].
    wrap: bool,
    look: EditorLook,
    diff: Option<Entity<DiffPane>>,
    preview: Entity<TextViewState>,
    /// Set when the open file is an image; the body shows it instead of the editor.
    image: Option<Arc<Image>>,
    mode: Mode,
    dirty: bool,
    /// Ignore the Change event caused by our own `set_value`.
    loading: bool,
    /// The editor's highlighter language: setting it again rebuilds the
    /// highlighter, so a reload of the same file keeps it.
    language: Option<SharedString>,
    message: Option<SharedString>,
    /// Where to put the cursor once the file being loaded is in.
    go_to: Option<Position>,
    /// What each image in the Markdown preview resolved to; cleared when the
    /// note reloads or an image file changes.
    images: ImageCache,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
    _load: Option<Task<()>>,
    /// Go to implementations / super method, asking the language server.
    _nav: Option<Task<()>>,
    /// Inheritance gutter icons: what is known, what the gutter shows (by
    /// id), the viewport the last pass was for, and the pass under way.
    markers: crate::markers::Markers,
    shown_markers: Vec<tern_lsp::nav::LineMarker>,
    markers_view: Option<std::ops::Range<usize>>,
    _markers: Option<Task<()>>,
}

impl EventEmitter<ViewerEvent> for Viewer {}

impl Focusable for Viewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

enum Loaded {
    Text(String),
    Image(Arc<Image>),
    Message(String),
}

fn load_file(path: &Path) -> Loaded {
    use std::io::Read;
    // Open first, then check the handle: avoids size TOCTOU and refuses FIFOs/
    // devices (a read on those could block or never end).
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return Loaded::Message(format!("Cannot open: {e}")),
    };
    match file.metadata() {
        Ok(m) if !m.is_file() => return Loaded::Message("Not a regular file".into()),
        Ok(m) if m.len() > MAX_FILE_BYTES => {
            return Loaded::Message(format!("File too large to preview ({} MB)", m.len() / 1_048_576));
        },
        Err(e) => return Loaded::Message(format!("Cannot open: {e}")),
        _ => {},
    }
    let mut bytes = Vec::new();
    if let Err(e) = file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes) {
        return Loaded::Message(format!("Cannot open: {e}"));
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Loaded::Message("File too large to preview".into());
    }
    if let Some(format) = image_format(path) {
        return Loaded::Image(Arc::new(Image::from_bytes(format, bytes)));
    }
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Loaded::Message("Binary file".into());
    }
    Loaded::Text(String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether a tab can show `path`: a regular file, small enough, and an
/// image or text (no NUL in its first 8 KiB, as [`load_file`] tells).
pub fn can_show(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else { return false };
    match file.metadata() {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {},
        _ => return false,
    }
    if image_format(path).is_some() {
        return true;
    }
    let mut head = Vec::with_capacity(8192);
    file.take(8192).read_to_end(&mut head).is_ok() && !head.contains(&0)
}

type ImageCache = Arc<Mutex<HashMap<SharedUri, Found>>>;

/// Where a Markdown image loads from ([`find_image`]).
#[derive(Debug, Clone, PartialEq)]
enum Found {
    File(PathBuf),
    Bytes(Arc<Image>),
    /// Left to GPUI's loader, which fetches over HTTP.
    Uri,
}

impl Found {
    fn source(self, url: &SharedUri) -> ImageSource {
        match self {
            Found::File(path) => path.into(),
            Found::Bytes(image) => ImageSource::Image(image),
            Found::Uri => url.clone().into(),
        }
    }
}

/// Where a Markdown image in a note in `dir` loads from: a relative path (or
/// `/x`, relative to `root`) from the file, if it is inside the workspace; a
/// `data:` URL from its own bytes; anything else as a URI.
fn find_image(root: &Path, dir: &Path, url: &str) -> Found {
    if url.starts_with("data:") {
        let decoded = data_url::DataUrl::process(url).ok().and_then(|d| {
            let mime = d.mime_type();
            let format = ImageFormat::from_mime_type(&format!("{}/{}", mime.type_, mime.subtype))?;
            Some(Image::from_bytes(format, d.decode_to_vec().ok()?.0))
        });
        if let Some(image) = decoded {
            return Found::Bytes(Arc::new(image));
        }
    } else if !url.contains(':') && !url.starts_with("//") {
        let target = url.split(['#', '?']).next().unwrap_or("");
        let file = link_target(root, dir, target).or_else(|| link_target(root, dir, &percent_decode(target)?));
        if let Some(file) = file {
            return Found::File(file);
        }
    }
    Found::Uri
}

/// `%XX` escapes decoded (as written for GitHub: `My%20Shot.png`), or none
/// when there are none or they don't make UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    if !s.contains('%') {
        return None;
    }
    let (bytes, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            },
            None => {
                out.push(bytes[i]);
                i += 1;
            },
        }
    }
    String::from_utf8(out).ok()
}

/// `file` relative to folder `dir` (both resolved), with `..` steps as needed.
fn relative(dir: &Path, file: &Path) -> PathBuf {
    let (dir, file): (Vec<_>, Vec<_>) = (dir.components().collect(), file.components().collect());
    let common = dir.iter().zip(&file).take_while(|(a, b)| a == b).count();
    let mut out: PathBuf = dir[common..].iter().map(|_| "..").collect();
    out.extend(&file[common..]);
    out
}

/// A Markdown image of `file` for a note in `dir`: relative, `/`-separated,
/// in `<...>` when a space or bracket would end it early.
fn image_markdown(dir: &Path, file: &Path) -> String {
    let rel = relative(dir, file);
    let dest = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    let dest = if dest.contains([' ', '(', ')', '<', '>']) { format!("<{}>", dest.replace('<', "\\<").replace('>', "\\>")) } else { dest };
    let alt = file.file_stem().map(|s| s.to_string_lossy().replace(['[', ']'], "")).unwrap_or_default();
    format!("![{alt}]({dest})")
}

/// How the chooser shows `found`: names and their types read from the files.
fn targets(root: &Path, found: &[tern_lsp::Location]) -> Vec<crate::palette::Target> {
    let files: std::cell::RefCell<HashMap<PathBuf, Option<Vec<String>>>> = Default::default();
    let read = |p: &Path| {
        let mut files = files.borrow_mut();
        files.entry(p.to_path_buf()).or_insert_with(|| tern_lsp::read_text(p).map(|t| t.lines().map(str::to_owned).collect())).clone()
    };
    found
        .iter()
        .map(|l| {
            let d = tern_lsp::nav::describe(l, &read);
            let line = l.range.start.line + 1;
            let rel = l.path.strip_prefix(root).unwrap_or(&l.path).display().to_string();
            crate::palette::Target {
                path: l.path.clone(),
                line,
                col: l.range.start.character + 1,
                name: d.name,
                container: d.container,
                detail: format!("{rel}:{line}"),
            }
        })
        .collect()
}

/// Resolve `.` and `..` lexically, so a linked path compares equal to the
/// same file opened from the tree.
pub fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {},
            Component::ParentDir => {
                out.pop();
            },
            c => out.push(c),
        }
    }
    out
}

/// The file a relative Markdown link in `dir` points to (`/x` is relative to
/// `root`), if it is a file inside `root`. Containment is checked on the
/// resolved path, so a symlink in the workspace can't lead outside it; the
/// returned path stays lexical, to match the same file opened from the tree.
fn link_target(root: &Path, dir: &Path, target: &str) -> Option<PathBuf> {
    let path = normalize(&match target.strip_prefix('/') {
        Some(rest) => root.join(rest),
        None => dir.join(target),
    });
    let real = path.canonicalize().ok()?;
    (path.starts_with(root) && real.starts_with(root.canonicalize().ok()?) && real.is_file()).then_some(path)
}

impl Viewer {
    pub fn new(
        root: PathBuf,
        symbols: Arc<symbols::Index>,
        lsp: Arc<tern_lsp::Manager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let wrap = crate::window_state::word_wrap();
        let editor = cx.new(|cx| EditorState::new(window, cx).line_number(true).soft_wrap(wrap));
        let sub = cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
            // Back in the tab: another file may have added an implementation.
            if matches!(ev, InputEvent::Focus) {
                this.markers.invalidate();
                this.schedule_markers(cx);
            }
            if !matches!(ev, InputEvent::Change) || this.loading {
                return;
            }
            this.lsp_sync(cx);
            if !this.dirty {
                this.dirty = true;
                cx.notify();
            }
        });
        // A scroll moves the viewport: icons for what came into view.
        let scrolled = cx.observe(&editor, |this, editor, cx| {
            let view = editor.read(cx).visible_row_range();
            if view.is_some() && view != this.markers_view {
                this.markers_view = view;
                this.schedule_markers(cx);
            }
        });
        let gutter_setting = cx.observe_global::<crate::settings::LspConfig>(|this, cx| this.schedule_markers(cx));
        let me = cx.entity().downgrade();
        editor.update(cx, |ed, _| {
            ed.set_gutter_marker_handler(Some(Rc::new(move |id, _, window, cx| {
                let _ = me.update(cx, |this, cx| this.open_marker(id, window, cx));
            })));
            ed.set_gutter_marker_tooltip(Some(Rc::new(|text, window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
            })));
        });
        let preview = cx.new(|cx| TextViewState::markdown("", cx).scrollable(true));
        Self {
            root,
            symbols,
            lsp,
            lsp_doc: None,
            path: None,
            editor,
            wrap,
            look: EditorLook::default(),
            diff: None,
            preview,
            image: None,
            mode: Mode::Edit,
            dirty: false,
            loading: false,
            language: None,
            go_to: None,
            images: ImageCache::default(),
            message: None,
            focus: cx.focus_handle(),
            // The decoded image stays in the app's asset cache until removed.
            _subs: vec![
                sub,
                scrolled,
                gutter_setting,
                cx.on_release(|this: &mut Self, cx| {
                    this.set_image(None, cx);
                    this.lsp_hide();
                }),
            ],
            _load: None,
            _nav: None,
            markers: Default::default(),
            shown_markers: vec![],
            markers_view: None,
            _markers: None,
        }
    }

    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Opening always shows the file itself, even if this file was left in Diff.
        let mode = if is_markdown(&path) { Mode::Preview } else { Mode::Edit };
        if self.path.as_ref() == Some(&path) && !self.dirty {
            self.mode = mode;
            self.message = None;
            return self.reload(window, cx);
        }
        self.mode = mode;
        self.set_definitions(&path, cx);
        self.path = Some(path);
        self.dirty = false;
        self.diff = None;
        self.set_image(None, cx);
        self.reload(window, cx);
    }

    /// Tell the language servers the editor's text: the file it shows is
    /// opened with them first (and the one it showed before closed).
    fn lsp_sync(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        self.markers.note_edit();
        self.schedule_markers(cx);
        // No server for it: no copy of the text per keystroke.
        if !self.lsp.supports(&path) {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        if self.lsp_doc.as_ref() == Some(&path) {
            self.lsp.change(&path, text);
        } else {
            self.lsp_hide();
            self.lsp.open(&path, text);
            self.lsp_doc = Some(path);
        }
    }

    /// The language servers no longer hear of this tab's file.
    fn lsp_hide(&mut self) {
        if let Some(path) = self.lsp_doc.take() {
            self.lsp.close(&path);
        }
    }

    /// Point go to definition at `path`, the file about to be shown.
    fn set_definitions(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.lsp_doc.as_deref() != Some(path) {
            self.lsp_hide();
        }
        let supported = symbols::supports(path) || self.lsp.supports(path);
        if symbols::supports(path) {
            self.symbols.warm(cx);
        }
        let provider: Option<Rc<dyn DefinitionProvider>> =
            supported.then(|| Rc::new(Definitions { index: self.symbols.clone(), lsp: self.lsp.clone(), path: path.to_path_buf() }) as _);
        let (me, here) = (cx.entity().downgrade(), path.to_path_buf());
        // A definition in this file is the editor's to go to; another file
        // opens in a tab.
        let show = Rc::new(move |params: &lsp_types::ShowDocumentParams, _: &mut Window, cx: &mut App| {
            let Some(path) = symbols::uri_to_path(&params.uri) else { return false };
            if path == here {
                return false;
            }
            let start = params.selection.map(|s| s.start).unwrap_or_default();
            let (line, col) = (start.line + 1, start.character + 1);
            me.update(cx, |_, cx| cx.emit(ViewerEvent::OpenFileAt { path, line, col })).is_ok()
        });
        let me = cx.entity().downgrade();
        let alt_click = Rc::new(move |offset: usize, window: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |this, cx| this.go_to_implementations(offset, window, cx));
        });
        self.editor.update(cx, |ed, _| {
            let lsp = ed.lsp_mut();
            lsp.definition_provider = provider;
            lsp.show_document = Some(show);
            lsp.alt_click = Some(alt_click);
        });
    }

    /// Go to the implementations of the symbol at byte `offset`.
    fn go_to_implementations(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let text = self.editor.read(cx).text().clone();
        let (at, name) = (text.offset_to_position(offset), text.word_at(offset));
        let lsp = self.lsp.clone();
        self._nav = Some(cx.spawn_in(window, async move |this, cx| {
            let found = cx.background_spawn(async move { lsp.implementation(&path, at).await }).await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Ok(found) => {
                    let title = format!("Choose Implementation of {name} ({} found)", found.len());
                    this.show_targets(title, found, "No implementations found", window, cx);
                },
                Err(e) => window.push_notification(format!("No implementations found: {e}"), cx),
            });
        }));
    }

    /// Go to the super method of the method at the cursor, or the supertypes
    /// of the type there.
    fn go_to_super(&mut self, _: &GoToSuper, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let at = self.editor.read(cx).cursor_position();
        let lsp = self.lsp.clone();
        self._nav = Some(cx.spawn_in(window, async move |this, cx| {
            let (name, found) = cx.background_spawn(async move { Self::super_targets(&lsp, &path, at).await }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let title = format!("Choose Super Method of {name} ({} found)", found.len());
                this.show_targets(title, found, "No super method found", window, cx);
            });
        }));
    }

    /// What Super Method goes to from `at` in `path`: the name looked for and its places.
    async fn super_targets(lsp: &tern_lsp::Manager, path: &Path, at: Position) -> (String, Vec<tern_lsp::Location>) {
        let outline = lsp.outline(path).await.unwrap_or_default();
        let (method, ty) = tern_lsp::nav::member_at(&outline, at);
        let (name, mut found) = match (method, ty) {
            (Some(m), Some(t)) => {
                let supers = tern_lsp::nav::super_method_targets(path, t.selection_range.start, &m.name, lsp).await;
                (tern_lsp::nav::base_name(&m.name), supers.into_iter().map(|s| s.location).collect())
            },
            (None, Some(t)) => {
                let supers = lsp.supertypes(path, t.selection_range.start).await.unwrap_or_default();
                (t.name.clone(), supers.into_iter().map(|s| tern_lsp::Location { path: s.path, range: s.selection_range }).collect())
            },
            _ => (String::new(), vec![]),
        };
        // Without a type hierarchy (rust-analyzer, gopls), another request answers.
        let fallback = tern_lsp::language_id(path).and_then(tern_lsp::nav::super_fallback_kind);
        if found.is_empty()
            && let Some(kind) = fallback
        {
            let answer = match kind {
                tern_lsp::nav::GotoKind::Implementation => lsp.implementation(path, at).await,
                _ => lsp.declaration(path, at).await,
            };
            found = answer.unwrap_or_default().into_iter().filter(|l| !(l.path == path && l.range.start.line == at.line)).collect();
        }
        (name, found)
    }

    /// Go to the one place in `found`, offer several, or say there are none.
    fn show_targets(&mut self, title: String, found: Vec<tern_lsp::Location>, none: &str, window: &mut Window, cx: &mut Context<Self>) {
        match found.as_slice() {
            [] => window.push_notification(none.to_owned(), cx),
            [one] => self.go_to_location(one, window, cx),
            _ => {
                let root = self.root.clone();
                self._nav = Some(cx.spawn_in(window, async move |this, cx| {
                    let targets = cx.background_spawn(async move { targets(&root, &found) }).await;
                    let _ = this.update(cx, |_, cx| cx.emit(ViewerEvent::ChooseTargets { title, targets }));
                }));
            },
        }
    }

    fn go_to_location(&mut self, l: &tern_lsp::Location, window: &mut Window, cx: &mut Context<Self>) {
        let (line, col) = (l.range.start.line + 1, l.range.start.character + 1);
        if self.path.as_ref() == Some(&l.path) {
            self.go_to(line, Some(col), window, cx);
            let pos = l.range.start;
            self.editor.update(cx, |ed, cx| ed.set_cursor_position(pos, window, cx));
        } else {
            cx.emit(ViewerEvent::OpenFileAt { path: l.path.clone(), line, col });
        }
    }

    /// The language servers finished indexing: what they answered before may be incomplete.
    /// Only a tab on screen asks again now.
    pub fn lsp_settled(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.markers.invalidate();
        if shown {
            self.schedule_markers(cx);
        }
    }

    /// Ask about the gutter icons once edits and scrolling pause.
    fn schedule_markers(&mut self, cx: &mut Context<Self>) {
        let on = cx.try_global::<crate::settings::LspConfig>().is_none_or(|c| c.gutter_icons);
        let path = self.path.clone().filter(|p| on && self.lsp.supports(p));
        self.editor.update(cx, |ed, cx| ed.reserve_gutter_markers(path.is_some(), cx));
        let Some(path) = path else {
            self._markers = None;
            if !self.shown_markers.is_empty() {
                self.show_markers(vec![], cx);
            }
            return;
        };
        // A new pass replaces the one waiting or under way (its requests are cancelled).
        self._markers = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::markers::DEBOUNCE).await;
            let _ = Self::markers_pass(this, path, cx).await;
        }));
    }

    async fn markers_pass(this: WeakEntity<Self>, path: PathBuf, cx: &mut AsyncApp) -> Option<()> {
        let (generation, lsp, text, view, outline) = this
            .update(cx, |this, cx| {
                let ed = this.editor.read(cx);
                let view = ed.visible_row_range().unwrap_or(0..100);
                let text = ed.value().to_string();
                (this.markers.begin(), this.lsp.clone(), text, view, this.markers.outline().cloned())
            })
            .ok()?;
        // The server and the files are asked off the UI thread.
        let (lsp2, path2, known) = (lsp.clone(), path.clone(), outline.is_some());
        let (lines, asked) = cx
            .background_spawn(async move {
                let lines: Vec<String> = text.lines().map(str::to_owned).collect();
                if known {
                    return (lines, Some(None));
                }
                let Ok(outline) = lsp2.outline(&path2).await else { return (lines, None) };
                let candidates = tern_lsp::nav::candidates(&outline, |l| lines.get(l as usize).cloned().unwrap_or_default());
                (lines, Some(Some((outline, candidates))))
            })
            .await;
        let (outline, candidates) = match (asked?, outline) {
            (Some((outline, candidates)), _) => {
                this.update(cx, |this, _| this.markers.set_outline(generation, outline.clone(), candidates.clone())).ok()?.then_some(())?;
                (outline, candidates)
            },
            (None, known) => known?,
        };
        let visible = crate::markers::visible_candidates(&candidates, view.start as u32, view.end as u32);
        let (down, up) = this.update(cx, |this, _| this.markers.wanted(&visible)).ok()?;
        let filled = cx.background_spawn(crate::markers::run(lsp, path, outline, lines, down, up)).await;
        this.update(cx, |this, cx| {
            if this.markers.apply(generation, filled) {
                let shown = this.markers.shown();
                this.show_markers(shown, cx);
            }
        })
        .ok()
    }

    fn show_markers(&mut self, shown: Vec<tern_lsp::nav::LineMarker>, cx: &mut Context<Self>) {
        use tern_lsp::nav::MarkerKind::*;
        let look = crate::style::el("viewer.gutter_marker", cx);
        let markers = shown
            .iter()
            .enumerate()
            .map(|(id, m)| {
                let (icon, color) = match m.kind {
                    Implemented => ("icons/circle-arrow-down.svg", "implemented"),
                    Overridden => ("icons/arrow-down.svg", "overridden"),
                    Implementing => ("icons/circle-arrow-up.svg", "implementing"),
                    Overriding => ("icons/arrow-up.svg", "overriding"),
                };
                GutterMarker {
                    id,
                    line: m.line as usize,
                    icon: icon.into(),
                    color: Some(look.color(color)),
                    tooltip: m.tooltip.clone().into(),
                }
            })
            .collect();
        self.shown_markers = shown;
        self.editor.update(cx, |ed, cx| ed.set_gutter_markers(markers, cx));
    }

    /// A gutter icon was clicked: go to its one target, or choose among them.
    fn open_marker(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.shown_markers.get(id).cloned() else { return };
        self.show_targets(m.chooser_title, m.targets, "Nothing found", window, cx);
    }

    /// Show `image` (or none), dropping the one shown before from the app's
    /// asset cache, which keeps every image decoded for good otherwise.
    fn set_image(&mut self, image: Option<Arc<Image>>, cx: &mut App) {
        if let Some(old) = self.image.take()
            && image.as_ref().is_none_or(|new| new.id != old.id)
        {
            old.remove_asset(cx);
        }
        self.image = image;
    }

    /// Put the cursor on 1-based `line` (and `col`) once the file loads, or
    /// now if it has unsaved edits (it isn't reloaded then).
    pub fn go_to(&mut self, line: u32, col: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let pos = Position::new(line.saturating_sub(1), col.unwrap_or(1).saturating_sub(1));
        if !self.dirty {
            self.go_to = Some(pos);
            return;
        }
        self.mode = Mode::Edit;
        self.editor.update(cx, |ed, cx| ed.set_cursor_position(pos, window, cx));
        cx.notify();
    }

    /// Reload from disk keeping the cursor; skipped when there are unsaved edits.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        if self.dirty {
            return;
        }
        self.images.lock().unwrap().clear();
        let lang = language_for(&path);
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let p = path.clone();
            let loaded = cx.background_spawn(async move { load_file(&p) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.path.as_ref() != Some(&path) {
                    return;
                }
                match loaded {
                    Loaded::Image(image) => {
                        this.message = None;
                        this.set_image(Some(image), cx);
                    },
                    Loaded::Text(text) => {
                        this.message = None;
                        this.set_image(None, cx);
                        this.loading = true;
                        // Restoring the cursor focuses the editor; a reload
                        // must not take focus from where it is.
                        let focused = window.focused(cx);
                        let lang = (this.language.as_ref() != Some(&lang)).then(|| {
                            this.language = Some(lang.clone());
                            lang
                        });
                        this.editor.update(cx, |ed, cx| {
                            if let Some(lang) = lang {
                                ed.set_highlighter(lang, cx);
                            }
                            if ed.value().as_ref() != text {
                                let cursor = ed.cursor_position();
                                ed.set_value(text, window, cx);
                                ed.set_cursor_position(cursor, window, cx);
                            }
                        });
                        if let Some(f) = focused {
                            window.focus(&f, cx);
                        }
                        this.lsp_sync(cx);
                        if let Some(pos) = this.go_to.take() {
                            this.mode = Mode::Edit;
                            this.editor.update(cx, |ed, cx| ed.set_cursor_position(pos, window, cx));
                            // The editor scrolls to the cursor only once it has a
                            // layout of the new text: a tab just opened gets it
                            // when drawn, a frame or two from now.
                            cx.on_next_frame(window, move |_, window, cx| {
                                cx.on_next_frame(window, move |this, window, cx| {
                                    this.editor.update(cx, |ed, cx| ed.set_cursor_position(pos, window, cx));
                                });
                            });
                        }
                        this.loading = false;
                    },
                    Loaded::Message(m) => this.message = Some(m.into()),
                }
                match this.mode {
                    Mode::Diff => this.show_diff(cx),
                    Mode::Preview => this.sync_preview(cx),
                    Mode::Edit => {},
                }
                cx.notify();
            });
        }));
    }

    /// Paths changed on disk: reload if the open file is among them.
    pub fn files_changed(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        // An image the preview shows (or couldn't find) may be among them.
        if paths.iter().any(|p| image_format(p).is_some()) {
            self.images.lock().unwrap().clear();
            cx.notify();
        }
        if let Some(p) = &self.path
            && paths.iter().any(|c| c == p)
        {
            self.reload(window, cx);
        }
    }

    pub fn show_diff(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        self.mode = Mode::Diff;
        match &self.diff {
            Some(d) if d.read(cx).path() == path => d.update(cx, |d, cx| d.reload(cx)),
            _ => self.diff = Some(cx.new(|cx| DiffPane::new(path, cx))),
        }
        cx.notify();
    }

    pub fn toggle_diff(&mut self, _: &ToggleDiff, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Edit => self.show_diff(cx),
            Mode::Preview => self.show_diff(cx),
            Mode::Diff => {
                self.mode = if self.path.as_deref().is_some_and(is_markdown) { Mode::Preview } else { Mode::Edit };
                self.message = None;
                self.reload(window, cx);
                cx.notify();
            },
        }
    }

    fn toggle_word_wrap(&mut self, _: &ToggleWordWrap, _: &mut Window, cx: &mut Context<Self>) {
        toggle_word_wrap();
        cx.notify();
    }

    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        self.preview.update(cx, |p, cx| p.set_text(&text, cx));
    }

    pub fn toggle_preview(&mut self, _: &TogglePreview, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = &self.path else { return };
        if self.mode == Mode::Preview {
            self.mode = Mode::Edit;
        } else if is_markdown(path) {
            self.mode = Mode::Preview;
            self.message = None;
            // Leaving Diff: the editor may hold stale text, reload first.
            self.reload(window, cx);
            self.sync_preview(cx);
        }
        cx.notify();
    }

    /// Images dropped from Finder on a Markdown file: each linked at the
    /// cursor. One from outside the workspace is copied beside the note first
    /// (a taken name getting a ` copy` suffix), so the link stays good.
    fn drop_images(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.path.as_deref().and_then(Path::parent).map(Path::to_path_buf) else { return };
        let (Ok(real_dir), Ok(real_root)) = (dir.canonicalize(), self.root.canonicalize()) else { return };
        let mut links = Vec::new();
        for p in paths.paths().iter().filter(|p| image_format(p).is_some() && p.is_file()) {
            let inside = p.canonicalize().ok().filter(|r| r.starts_with(&real_root) && r.is_file());
            let file = match inside {
                Some(real) => real,
                None => match ops::copy_into(p, &dir).and_then(|to| to.canonicalize()) {
                    Ok(to) => to,
                    Err(e) => {
                        window.push_notification(format!("Could not copy '{}': {e}", p.display()), cx);
                        continue;
                    },
                },
            };
            links.push(image_markdown(&real_dir, &file));
        }
        if links.is_empty() {
            return;
        }
        // In the editor, where the links land.
        self.mode = Mode::Edit;
        self.editor.update(cx, |ed, cx| {
            ed.insert(links.join("\n"), window, cx);
            ed.focus(window, cx);
        });
        self.dirty = true;
        cx.notify();
    }

    /// Web links go to the browser; relative links open the target file here.
    fn open_link(&mut self, url: &str, system: bool, window: &mut Window, cx: &mut Context<Self>) {
        let lower = url.to_ascii_lowercase();
        if ["http://", "https://", "mailto:"].iter().any(|s| lower.starts_with(s)) {
            crate::browser::open(url, system, window, cx);
            return;
        }
        // Other schemes (file:, javascript:, ...) are ignored; so are pure anchors.
        let target = url.split(['#', '?']).next().unwrap_or("");
        if target.is_empty() || target.contains(':') {
            return;
        }
        let Some(dir) = self.path.as_ref().and_then(|p| p.parent()) else { return };
        if let Some(path) = link_target(&self.root, dir, target) {
            cx.emit(ViewerEvent::OpenFile(path));
        }
    }

    /// The selected lines, as the file's path and lines over them in a
    /// code fence, quoted in a chat's message box (Orca's editor "Add to
    /// chat").
    fn add_to_chat(&mut self, _: &AddSelectionToChat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let (text, range) = {
            let e = self.editor.read(cx);
            (e.value().to_string(), e.selected_range())
        };
        if range.is_empty() || range.end > text.len() {
            return;
        }
        let rel = relative(&self.root, &path);
        let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        let lang = fence_language(&path);
        let quote = selection_reference(&rel, &lang, &text, range);
        window.dispatch_action(Box::new(crate::chat_view::QuoteInChat(quote.into())), cx);
    }

    fn save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let text = self.editor.read(cx).value().to_string();
        match std::fs::write(&path, text) {
            Ok(()) => {
                self.dirty = false;
                self.lsp.save(&path);
            },
            Err(e) => self.message = Some(format!("Save failed: {e}").into()),
        }
        cx.notify();
    }

    pub fn open_external(&mut self, _: &OpenExternal, _: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let line = self.editor.read(cx).cursor_position().line + 1;
        let target = format!("{}:{line}", path.display());
        // Prefer the `code` CLI (jumps to line); fall back to Cursor, then the
        // app bundle (macOS) or the file's default app. On Windows the CLIs
        // are batch files, which need their extension.
        let clis: &[&str] = if cfg!(windows) { &["code.cmd", "cursor.cmd"] } else { &["code", "cursor"] };
        let spawned = clis.iter().any(|bin| {
            let mut c = Command::new(bin);
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
            c.arg("-g").arg(&target).spawn().is_ok()
        });
        if !spawned {
            if cfg!(target_os = "macos") {
                let _ = Command::new("open").args(["-a", "Visual Studio Code"]).arg(&path).spawn();
            } else {
                cx.open_with_system(&path);
            }
        }
    }

    /// The open file was renamed or moved to `path`: follow it, keeping
    /// unsaved edits.
    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let lang = language_for(&path);
        self.language = Some(lang.clone());
        self.editor.update(cx, |ed, cx| ed.set_highlighter(lang, cx));
        self.set_definitions(&path, cx);
        self.path = Some(path);
        self.reload(window, cx);
        cx.notify();
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// What a rebuilt viewer needs to show the same thing.
    pub fn state(&self, cx: &App) -> ViewerState {
        ViewerState { path: self.path.clone(), mode: self.mode, unsaved: self.dirty.then(|| self.editor.read(cx).value().to_string()) }
    }

    /// Show `state` (from another viewer), unsaved edits included.
    pub fn restore(&mut self, state: ViewerState, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = state.path else { return };
        self.mode = state.mode;
        self.set_definitions(&path, cx);
        self.path = Some(path.clone());
        let Some(text) = state.unsaved else { return self.reload(window, cx) };
        self.loading = true;
        let lang = language_for(&path);
        self.language = Some(lang.clone());
        self.editor.update(cx, |ed, cx| {
            ed.set_highlighter(lang, cx);
            ed.set_value(text, window, cx);
        });
        self.loading = false;
        self.dirty = true;
        self.lsp_sync(cx);
        match self.mode {
            Mode::Diff => self.show_diff(cx),
            Mode::Preview => self.sync_preview(cx),
            Mode::Edit => {},
        }
        cx.notify();
    }

    #[cfg(debug_assertions)]
    pub fn debug_state(&self, cx: &App) -> String {
        let at = self.editor.read(cx).cursor_position();
        let path = self.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        format!("{:?}:{path}@{}:{}", self.mode, at.line + 1, at.character + 1)
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        sync_word_wrap(&self.editor, &mut self.wrap, window, cx);
        sync_look(&self.editor, &mut self.look, window, cx);
        let name = self.path.as_ref().map(|p| p.strip_prefix(&self.root).unwrap_or(p).display().to_string()).unwrap_or_default();
        let diff_mode = self.mode == Mode::Diff;
        let markdown = self.path.as_deref().is_some_and(is_markdown);
        let is_image = self.image.is_some();
        let me = cx.entity().downgrade();
        let scope = crate::template::Scope::new("viewer")
            .var("name", name)
            .var("dirty", self.dirty)
            .var("markdown", markdown)
            .var("image", is_image)
            .var("preview", self.mode == Mode::Preview)
            .var("diff", diff_mode)
            .var("wrap", self.wrap)
            .var("wrap_key", crate::platform::shortcut("⌥Z"))
            .var("preview_key", crate::platform::shortcut("⌘⇧V"))
            .var("diff_key", crate::platform::shortcut("⌘⇧D"))
            .var("open_external_key", crate::platform::shortcut("⌘⇧O"))
            .var("reveal", crate::platform::REVEAL);
        // What the body shows: one slot (or the message) of the template's.
        let scope = if diff_mode && let Some(diff) = &self.diff {
            scope.slot("diff", diff.clone())
        } else if let Some(msg) = &self.message {
            scope.var("message", msg.clone())
        } else if let Some(image) = &self.image {
            let muted = cx.theme().muted_foreground;
            scope.slot(
                "image",
                img(image.clone()).size_full().object_fit(ObjectFit::ScaleDown).with_fallback({
                    let failed = crate::template::text("Cannot decode image".to_owned(), cx);
                    move || div().text_color(muted).child(failed.clone()).into_any_element()
                }),
            )
        } else if self.mode == Mode::Preview {
            let viewer = me.clone();
            let (root, dir) = (self.root.clone(), self.path.as_deref().and_then(Path::parent).unwrap_or(&self.root).to_path_buf());
            let images = self.images.clone();
            scope.slot(
                "preview",
                TextView::new(&self.preview)
                    .scrollable(true)
                    .size_full()
                    .px_4()
                    .py_2()
                    // Asked every frame: each URL is resolved (a few file
                    // system calls) once.
                    .image_source(move |url| {
                        let found = images.lock().unwrap().entry(url.clone()).or_insert_with(|| find_image(&root, &dir, url)).clone();
                        found.source(url)
                    })
                    .on_link_click(move |url, ev, window, cx| {
                        let (url, system) = (url.clone(), crate::browser::system_held(&ev.modifiers()));
                        let _ = viewer.update(cx, |v, cx| v.open_link(&url, system, window, cx));
                    }),
            )
        } else {
            let editor = self.editor.clone();
            let editor = Editor::new(&self.editor).bordered(false).h_full().context_menu(move |menu, _, cx| editor_menu(menu, &editor, cx));
            scope.slot("editor", crate::style::el("editor", cx).apply(editor))
        };
        let focus = self.focus.clone();
        crate::template::render(
            "viewer",
            scope,
            &mut |name, _, f| match (name, f) {
                ("viewer", Framed::Box(d)) => d
                    .key_context("Viewer")
                    .track_focus(&focus)
                    .on_action(cx.listener(Self::save))
                    .on_action(cx.listener(Self::add_to_chat))
                    .on_action(cx.listener(Self::toggle_diff))
                    .on_action(cx.listener(Self::toggle_preview))
                    .on_action(cx.listener(Self::open_external))
                    .on_action(cx.listener(Self::toggle_word_wrap))
                    .on_action(cx.listener(|this, _: &GoToImplementation, window, cx| {
                        let offset = this.editor.read(cx).cursor();
                        this.go_to_implementations(offset, window, cx);
                    }))
                    .on_action(cx.listener(Self::go_to_super))
                    .when(markdown && !diff_mode && !is_image, |d| d.on_drop(cx.listener(Self::drop_images)))
                    .into_any_element(),
                ("preview", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.toggle_preview(&TogglePreview, w, cx))).into_any_element()
                },
                ("diff", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.toggle_diff(&ToggleDiff, w, cx))).into_any_element()
                },
                ("wrap", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.toggle_word_wrap(&ToggleWordWrap, w, cx)))
                    .into_any_element(),
                ("reveal", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this, _: &ClickEvent, _, cx| {
                        if let Some(path) = &this.path {
                            cx.reveal_path(path);
                        }
                    }))
                    .into_any_element(),
                ("open_external", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.open_external(&OpenExternal, w, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

/// The editor's right-click menu: the built-in items, and Add to chat
/// with the copy ones (Orca's).
fn editor_menu(
    menu: gpui_kit::component::native_menu::NativeMenu,
    editor: &Entity<EditorState>,
    cx: &App,
) -> gpui_kit::component::native_menu::NativeMenu {
    use gpui_kit::component::input::{Copy, Cut, Paste, SelectAll, ToggleCodeActions};
    let caps = editor.read(cx).context_menu_capabilities();
    let enabled = !caps.is_disabled();
    let editable = enabled && !caps.is_readonly();
    menu.menu_with_disabled("Go to Definition", !(enabled && caps.has_definition()), Box::new(GoToDefinition))
        .menu_with_disabled("Show Code Actions", !(editable && caps.has_code_actions()), Box::new(ToggleCodeActions))
        .separator()
        .menu_with_disabled("Cut", !(editable && caps.is_copyable()), Box::new(Cut))
        .menu_with_disabled("Copy", !caps.is_copyable(), Box::new(Copy))
        .menu_with_disabled("Paste", !editable, Box::new(Paste))
        .menu_with_disabled("Add to chat", !caps.is_copyable(), Box::new(AddSelectionToChat))
        .separator()
        .menu("Select All", Box::new(SelectAll))
}

/// A code fence's language for `path`: its extension.
fn fence_language(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase()
}

/// `path:lines` and the selected `range` of `text` in a fence longer than
/// any backtick run in it (Orca's `formatSelectionReference`). A selection
/// ending at a line's start doesn't take that line.
fn selection_reference(path: &str, lang: &str, text: &str, range: std::ops::Range<usize>) -> String {
    let selected = &text[range.clone()];
    let start = text[..range.start].matches('\n').count() + 1;
    let mut end = text[..range.end].matches('\n').count() + 1;
    if selected.ends_with('\n') && end > start {
        end -= 1;
    }
    let lines = if start == end { start.to_string() } else { format!("{start}-{end}") };
    let mut longest = 0;
    let mut run = 0;
    for c in selected.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!("{path}:{lines}\n{fence}{lang}\n{}\n{fence}", selected.strip_suffix('\n').unwrap_or(selected))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_selection_goes_as_its_path_lines_and_a_fence() {
        let text = "a\nb ```x```\nc\n";
        assert_eq!(super::selection_reference("src/m.rs", "rs", text, 2..12), "src/m.rs:2\n````rs\nb ```x```\n````");
        assert_eq!(super::selection_reference("m", "", text, 0..text.len()), "m:1-3\n````\na\nb ```x```\nc\n````");
    }

    use super::{
        Found, Path, PathBuf, can_show, find_image, image_format, image_markdown, is_markdown, normalize, percent_decode, relative,
    };

    #[test]
    fn normalize_resolves_dots() {
        assert_eq!(normalize(Path::new("/r/docs/../README.md")), PathBuf::from("/r/README.md"));
        assert_eq!(normalize(Path::new("/r/./a/./b.md")), PathBuf::from("/r/a/b.md"));
        assert_eq!(normalize(Path::new("/r/../../x")), PathBuf::from("/x"));
    }

    #[test]
    #[cfg(unix)]
    fn links_stay_inside_the_root() {
        use super::link_target;
        let base = std::env::temp_dir().join(format!("tern-viewer-links-{}", std::process::id()));
        let (root, outside) = (base.join("root"), base.join("outside"));
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        std::fs::write(outside.join("secret.txt"), "").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("secret.txt")).unwrap();
        let docs = root.join("docs");

        assert_eq!(link_target(&root, &docs, "../README.md"), Some(root.join("README.md")));
        assert_eq!(link_target(&root, &docs, "/README.md"), Some(root.join("README.md")));
        assert_eq!(link_target(&root, &docs, "../../outside/secret.txt"), None);
        assert_eq!(link_target(&root, &docs, "../out/secret.txt"), None);
        assert_eq!(link_target(&root, &docs, "/secret.txt"), None);
        assert_eq!(link_target(&root, &docs, "missing.md"), None);
        assert_eq!(link_target(&root, &docs, ".."), None);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn markdown_extensions() {
        assert!(is_markdown(Path::new("a/README.md")));
        assert!(is_markdown(Path::new("x.MDX")));
        assert!(!is_markdown(Path::new("main.rs")));
        assert!(!is_markdown(Path::new("md")));
    }

    #[test]
    fn image_extensions() {
        assert!(image_format(Path::new("icon.PNG")).is_some());
        assert!(image_format(Path::new("a/b.svg")).is_some());
        assert!(image_format(Path::new("photo.jpeg")).is_some());
        assert!(image_format(Path::new("main.rs")).is_none());
        assert!(image_format(Path::new("png")).is_none());
    }

    #[test]
    fn percent_escapes() {
        assert_eq!(percent_decode("My%20Shot.png").as_deref(), Some("My Shot.png"));
        assert_eq!(percent_decode("100%.png").as_deref(), Some("100%.png"));
        assert_eq!(percent_decode("plain.png"), None);
    }

    #[test]
    fn preview_images_load_from_inside_the_root() {
        let base = std::env::temp_dir().join(format!("tern-viewer-img-{}", std::process::id()));
        let (root, outside) = (base.join("root"), base.join("outside"));
        std::fs::create_dir_all(root.join("docs/img")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("docs/img/My Shot.png"), b"png").unwrap();
        std::fs::write(outside.join("x.png"), b"png").unwrap();
        let docs = root.join("docs");
        let shot = Found::File(docs.join("img/My Shot.png"));
        assert_eq!(find_image(&root, &docs, "img/My Shot.png"), shot.clone());
        assert_eq!(find_image(&root, &docs, "img/My%20Shot.png"), shot.clone());
        assert_eq!(find_image(&root, &docs, "/docs/img/My Shot.png"), shot.clone());
        assert_eq!(find_image(&root, &docs, "../../outside/x.png"), Found::Uri);
        assert_eq!(find_image(&root, &docs, "https://example.com/a.png"), Found::Uri);
        assert!(matches!(find_image(&root, &docs, "data:image/png;base64,iVBORw0KGgo="), Found::Bytes(_)));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn only_text_and_images_open_in_a_tab() {
        let base = std::env::temp_dir().join(format!("tern-viewer-show-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("a.rs"), b"fn main() {}").unwrap();
        std::fs::write(base.join("b.png"), b"png").unwrap();
        std::fs::write(base.join("c.zip"), b"PK\x03\x04\0\0").unwrap();
        assert!(can_show(&base.join("a.rs")));
        assert!(can_show(&base.join("b.png")));
        assert!(!can_show(&base.join("c.zip")));
        assert!(!can_show(&base));
        assert!(!can_show(&base.join("missing.txt")));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn relative_paths() {
        assert_eq!(relative(Path::new("/r/docs"), Path::new("/r/docs/a.png")), PathBuf::from("a.png"));
        assert_eq!(relative(Path::new("/r/docs"), Path::new("/r/img/a.png")), PathBuf::from("../img/a.png"));
        assert_eq!(relative(Path::new("/r/a/b"), Path::new("/r/c.png")), PathBuf::from("../../c.png"));
    }

    #[test]
    fn image_links() {
        assert_eq!(image_markdown(Path::new("/r"), Path::new("/r/img/shot.png")), "![shot](img/shot.png)");
        assert_eq!(image_markdown(Path::new("/r/d"), Path::new("/r/Screen Shot (1).png")), "![Screen Shot (1)](<../Screen Shot (1).png>)");
        assert_eq!(image_markdown(Path::new("/r"), Path::new("/r/[x]<y>.png")), r"![x<y>](<[x]\<y\>.png>)");
    }
}
