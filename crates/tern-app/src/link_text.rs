//! Text the mouse can select and copy, whose links open as a terminal's do:
//! with ⌘ held (Ctrl off macOS) the URL or the path of an existing file
//! under the mouse is underlined, and a click opens it (a web link in a
//! browser tab, Shift for the system's browser; a path in a tab, at its
//! `:line:col`). Templates draw a text node with `"select": true` as this.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::base::{SelectableText, TextSelectionHandle};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::links::{self, Link};

/// Open the file or folder at `path` (at `line` and `col` when given), as a
/// ⌘-click on a path in a terminal does.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenPath {
    pub path: PathBuf,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Url(String),
    Path { path: PathBuf, line: Option<u32>, col: Option<u32> },
}

impl Target {
    fn open(self, system: bool, window: &mut Window, cx: &mut App) {
        match self {
            Target::Url(url) => crate::browser::open(&url, system, window, cx),
            Target::Path { path, line, col } => window.dispatch_action(Box::new(OpenPath { path, line, col }), cx),
        }
    }
}

/// The link under the last right mouse press, with where it was pressed
/// (see [`right_clicked`]).
#[derive(Default)]
struct RightClicked(Option<(Point<Pixels>, Target)>);

impl Global for RightClicked {}

/// The link the right mouse button was pressed on, in selectable text or
/// Markdown, if that press is where the mouse is now: what a context menu
/// opened by it offers (Orca's link rows).
pub fn right_clicked(window: &Window, cx: &App) -> Option<Target> {
    if let Some((at, target)) = cx.try_global::<RightClicked>().and_then(|r| r.0.clone())
        && at == window.mouse_position()
    {
        return Some(target);
    }
    let url = gpui_kit::component::text::right_clicked_link(window, cx)?;
    if url.starts_with("file://") {
        let Some(Link::Path { path, line, col }) = links::from_uri(&url) else { return None };
        return Some(Target::Path { path: path.into(), line, col });
    }
    tern_chat::prompt::web_url(&url).then(|| Target::Url(url.to_string()))
}

/// The link the mouse is on while ⌘ is held: its bytes and where it goes.
#[derive(Default)]
pub struct Hover {
    link: Option<(Range<usize>, Target)>,
}

/// Paths looked up, by the folders they were looked up in: a lookup reads
/// the disk, so it runs off the UI thread once.
#[derive(Default)]
struct Resolved {
    found: HashMap<(Rc<[PathBuf]>, String), Option<PathBuf>>,
    asked: Vec<(Rc<[PathBuf]>, String)>,
}

impl Global for Resolved {}

const MAX_RESOLVED: usize = 256;

pub struct LinkText {
    id: ElementId,
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    bases: Rc<[PathBuf]>,
    inner: Option<SelectableText>,
}

/// Selectable `text`; its relative paths are looked up in `bases`.
pub fn link_text(id: impl Into<ElementId>, text: impl Into<SharedString>, bases: Rc<[PathBuf]>) -> LinkText {
    LinkText { id: id.into(), text: text.into(), highlights: Vec::new(), bases, inner: None }
}

impl LinkText {
    /// Styles parts of the text by byte range, sorted and apart.
    pub fn with_highlights(mut self, highlights: Vec<(Range<usize>, HighlightStyle)>) -> Self {
        self.highlights = highlights;
        self
    }
}

impl IntoElement for LinkText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for LinkText {
    type RequestLayoutState = (TextSelectionHandle, Rc<RefCell<Hover>>);
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let hover = window.with_element_state(global_id.expect("LinkText has an id"), |h: Option<Rc<RefCell<Hover>>>, _| {
            let h = h.unwrap_or_default();
            (h.clone(), h)
        });
        let link = hover.borrow().link.as_ref().map(|(r, _)| r.clone()).filter(|r| r.end <= self.text.len());
        let highlights = match link {
            Some(r) => with_link(&self.highlights, r, link_style(cx)),
            None => std::mem::take(&mut self.highlights),
        };
        let mut inner = SelectableText::new(self.id.clone(), self.text.clone()).with_highlights(highlights);
        let (layout, handle) = inner.request_layout(global_id, inspector_id, window, cx);
        self.inner = Some(inner);
        (layout, (handle, hover))
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (handle, _): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.inner.as_mut().expect("laid out").prepaint(global_id, inspector_id, bounds, handle, window, cx)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (handle, hover): &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let inner = self.inner.as_mut().expect("laid out");
        inner.paint(global_id, inspector_id, bounds, handle, hitbox, window, cx);
        let layout = inner.layout().clone();
        if hover.borrow().link.is_some() && hitbox.is_hovered(window) {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        let text = self.text.clone();
        let bases = self.bases.clone();
        // What is under the mouse now: the link, if ⌘ is held over one.
        let track = {
            let (hover, hitbox, layout) = (hover.clone(), hitbox.clone(), layout.clone());
            move |pos: Point<Pixels>, cmd: bool, window: &mut Window, cx: &mut App| {
                let link = (cmd && hitbox.is_hovered(window)).then(|| link_at(&text, &layout, pos, &bases, window, cx)).flatten();
                let mut h = hover.borrow_mut();
                if h.link != link {
                    h.link = link;
                    window.refresh();
                }
            }
        };
        let track = Rc::new(track);
        window.on_mouse_event({
            let track = track.clone();
            move |e: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    track(e.position, e.modifiers.secondary(), window, cx);
                }
            }
        });
        window.on_modifiers_changed({
            let track = track.clone();
            move |e: &ModifiersChangedEvent, window, cx| track(window.mouse_position(), e.modifiers.secondary(), window, cx)
        });
        // A right press notes the link under it, for the menu it opens.
        window.on_mouse_event({
            let (hitbox, layout, text, bases) = (hitbox.clone(), layout.clone(), self.text.clone(), self.bases.clone());
            move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || e.button != MouseButton::Right || !hitbox.is_hovered(window) {
                    return;
                }
                let link = link_at(&text, &layout, e.position, &bases, window, cx);
                cx.set_global(RightClicked(link.map(|(_, target)| (e.position, target))));
            }
        });
        let (hover, hitbox) = (hover.clone(), hitbox.clone());
        // Before the selection starts: a ⌘-click on a link opens it.
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || e.button != MouseButton::Left || !e.modifiers.secondary() || !hitbox.is_hovered(window) {
                return;
            }
            let Some((_, target)) = hover.borrow_mut().link.take() else { return };
            cx.stop_propagation();
            window.prevent_default();
            target.open(e.modifiers.shift, window, cx);
            window.refresh();
        });
    }
}

/// The link at `pos` in `text` as laid out: a URL, or a path found under
/// `bases`. A path not looked up yet is looked up off the UI thread, and the
/// window drawn again when that is done.
fn link_at(
    text: &SharedString,
    layout: &TextLayout,
    pos: Point<Pixels>,
    bases: &Rc<[PathBuf]>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Range<usize>, Target)> {
    let byte = layout.index_for_position(pos).ok()?;
    let chars: Vec<char> = text.chars().collect();
    let ix = text.get(..byte)?.chars().count();
    let (range, link) = links::find_at(&chars, ix)?;
    let start = chars[..range.start].iter().map(|c| c.len_utf8()).sum::<usize>();
    let end = start + chars[range].iter().map(|c| c.len_utf8()).sum::<usize>();
    let target = match link {
        Link::Url(url) => Target::Url(url),
        Link::Path { path, line, col } => Target::Path { path: resolved(path, bases, window, cx)?, line, col },
    };
    Some((start..end, target))
}

fn resolved(path: String, bases: &Rc<[PathBuf]>, window: &mut Window, cx: &mut App) -> Option<PathBuf> {
    let key = (bases.clone(), path);
    let r = cx.default_global::<Resolved>();
    if let Some(found) = r.found.get(&key) {
        return found.clone();
    }
    if r.asked.contains(&key) {
        return None;
    }
    r.asked.push(key.clone());
    let win = window.window_handle();
    let (path, dirs) = (key.1.clone(), key.0.to_vec());
    let lookup = cx.background_spawn(async move { links::resolve(&path, &dirs) });
    cx.spawn(async move |cx| {
        let found = lookup.await;
        cx.update(|cx| {
            let r = cx.default_global::<Resolved>();
            r.asked.retain(|k| *k != key);
            if r.found.len() >= MAX_RESOLVED {
                r.found.clear();
            }
            r.found.insert(key, found);
            let _ = win.update(cx, |_, window, _| window.refresh());
        });
    })
    .detach();
    None
}

/// How a link under the mouse looks: underlined in the theme's link color.
fn link_style(cx: &App) -> HighlightStyle {
    let color = cx.theme().link;
    HighlightStyle {
        color: Some(color),
        underline: Some(UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
        ..Default::default()
    }
}

/// `base` with `link` drawn over it: each piece in the link keeps its own
/// style but takes the link's color and underline.
fn with_link(base: &[(Range<usize>, HighlightStyle)], link: Range<usize>, style: HighlightStyle) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut edges: Vec<usize> = base.iter().flat_map(|(r, _)| [r.start, r.end]).chain([link.start, link.end]).collect();
    edges.sort_unstable();
    edges.dedup();
    let mut out = Vec::new();
    for w in edges.windows(2) {
        let (a, b) = (w[0], w[1]);
        let own = base.iter().find(|(r, _)| r.start <= a && b <= r.end).map(|(_, s)| *s);
        let piece = match (own, link.start <= a && b <= link.end) {
            (Some(s), true) => HighlightStyle { color: style.color, underline: style.underline, ..s },
            (None, true) => style,
            (Some(s), false) => s,
            (None, false) => continue,
        };
        out.push((a..b, piece));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{FontWeight, HighlightStyle, with_link};

    #[test]
    fn a_link_over_styled_text_keeps_the_rest_of_its_style() {
        let bold = HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() };
        let link = HighlightStyle { color: Some(gpui_kit::red()), ..Default::default() };
        let out = with_link(&[(0..4, bold), (6..8, bold)], 2..7, link);
        let ranges: Vec<_> = out.iter().map(|(r, _)| r.clone()).collect();
        assert_eq!(ranges, vec![0..2, 2..4, 4..6, 6..7, 7..8]);
        assert_eq!(out[1].1.font_weight, Some(FontWeight::BOLD));
        assert_eq!(out[1].1.color, Some(gpui_kit::red()));
        assert_eq!(out[2].1, link);
        assert_eq!(out[4].1, bold);
    }
}
