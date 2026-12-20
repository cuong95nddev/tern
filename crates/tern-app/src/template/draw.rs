//! Drawing compiled templates with gpui.

use std::collections::HashMap;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::ResizablePanel;
use gpui_kit::component::shimmer::ShimmerText;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable, Icon, Selectable, Sizable, h_resizable, resizable_panel, v_resizable};
use gpui_kit::*;

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use super::fill_parts as fill;
use super::menu::Entry;
use super::motion::{Chan, NodeMotion, Transform};
use super::play::Motion;
use super::{Align, ButtonNode, ButtonSize, Cond, DockNode, Edge, Justify, Layout, Node, Panel, Scope, Templates, Value, Variant, What};
use crate::arrange::{self, Shown, Size};
use crate::dock::{ActiveDrag, Change, DraggedPart, FloatResize, Floats, LayoutLock, OnChange, PinnedParts};
use crate::style::{self, Val};

/// What a `frame` or a `button` names, for the code to attach behavior to.
// gpui's builders are large and move by value everywhere; these do too.
#[allow(clippy::large_enum_variant)]
pub enum Framed {
    Box(Div),
    Button(Button),
    Switch(Switch),
    Checkbox(Checkbox),
}

impl Framed {
    pub fn into_any_element(self) -> AnyElement {
        match self {
            Framed::Box(d) => d.into_any_element(),
            Framed::Button(b) => b.into_any_element(),
            Framed::Switch(s) => s.into_any_element(),
            Framed::Checkbox(c) => c.into_any_element(),
        }
    }
}

/// Attaches behavior to a box named by `frame` or a `button`: gets the
/// name, the list entry it is in (if any) and the box or button; gives back
/// what to draw.
pub type Frames<'a> = dyn FnMut(&str, Option<usize>, Framed) -> AnyElement + 'a;

/// `f` on view `v` as an event handler that holds it weakly, for frames,
/// which can't borrow a `Context` to make a listener.
pub fn on_event<V: 'static, E: ?Sized + 'static>(
    v: &WeakEntity<V>,
    f: impl Fn(&mut V, &E, &mut Window, &mut Context<V>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let v = v.clone();
    move |e, window, cx| {
        let _ = v.update(cx, |this, cx| f(this, e, window, cx));
    }
}

/// Draws template `name` with `scope`; `frames` attaches behavior to the
/// boxes that name a frame.
pub fn render(name: &str, scope: Scope, frames: &mut Frames, cx: &App) -> AnyElement {
    let Some(node) = cx.try_global::<Templates>().and_then(|t| t.nodes.get(name)).cloned() else {
        return div().into_any_element();
    };
    let mut scope = scope;
    let shared = super::shared::values(cx);
    let mut d = Drawer {
        frames,
        cx,
        rem: cx.theme_rem(),
        lines: Lines::default(),
        win: super::shared::window_key(cx),
        motion: super::play::current(cx),
        moved: Moved::default(),
    };
    let root = d.node(&node, &mut scope, &[&shared]).unwrap_or_else(|| div().into_any_element());
    if scope.arrangement.is_none() {
        return root;
    }
    // The template that holds the docks: its floating parts over it.
    let layer = d.floating(&mut scope);
    div().relative().size_full().child(root).child(layer).into_any_element()
}

/// Draws template `name` with `scope`, with no behavior attached.
pub fn render_plain(name: &str, scope: Scope, cx: &App) -> AnyElement {
    render(name, scope, &mut |_, _, f| f.into_any_element(), cx)
}

/// Draws part `name` by itself, as its node draws it in a dock, with
/// `scope`'s values and slots (a part in a window of its own).
pub fn render_part(name: &str, scope: Scope, cx: &App) -> AnyElement {
    let mut scope = scope;
    let mut frames = |_: &str, _: Option<usize>, f: Framed| f.into_any_element();
    let shared = super::shared::values(cx);
    let mut d = Drawer {
        frames: &mut frames,
        cx,
        rem: cx.theme_rem(),
        lines: Lines::default(),
        win: super::shared::window_key(cx),
        motion: super::play::current(cx),
        moved: Moved::default(),
    };
    d.part_body(name, &mut scope, &[&shared])
}

/// What clicking a menu item does.
pub type MenuHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A shimmering text's light: one sweep's time and its half-width (T3 Code's).
const SHIMMER_TIME: std::time::Duration = std::time::Duration::from_millis(2200);
const SHIMMER_HALF: Pixels = px(36.);

/// Gives what a menu's `button` item does: by its name and the list entry
/// it is in (if any). None leaves it doing nothing.
pub type MenuItems = Rc<dyn Fn(&str, Option<usize>) -> Option<MenuHandler>>;

/// Fills `menu` with menu template `name`'s entries for `scope`; `items`
/// attaches what its buttons do.
pub fn menu(name: &str, scope: Scope, menu: PopupMenu, items: MenuItems, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let shared = super::shared::values(cx);
    let mut entries = cx.try_global::<Templates>().map(|t| t.menu(name, scope, &shared)).unwrap_or_default();
    respell(&mut entries, cx);
    fill_menu(&entries, menu, &items, window, cx)
}

/// `entries` with the `texts` settings applied.
fn respell(entries: &mut [super::menu::Entry], cx: &App) {
    use super::menu::Entry;
    let say = |s: &mut SharedString| *s = super::shared::text(s.to_string(), cx).into();
    for e in entries {
        match e {
            Entry::Separator => {},
            Entry::Label(text) => say(text),
            Entry::Item(it) => say(&mut it.label),
            Entry::Submenu { label, entries } => {
                say(label);
                respell(entries, cx);
            },
        }
    }
}

fn fill_menu(entries: &[Entry], mut menu: PopupMenu, items: &MenuItems, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    for e in entries {
        menu = match e {
            Entry::Separator => menu.separator(),
            Entry::Label(text) => menu.item(PopupMenuItem::label(text.clone())),
            Entry::Item(it) => {
                let mut item = match &it.content {
                    Some((node, content)) => {
                        let (node, content) = (node.clone(), content.clone());
                        PopupMenuItem::element(move |_, cx| content_of(&node, &content, cx))
                    },
                    None => PopupMenuItem::new(it.label.clone()),
                };
                item = item.checked(it.checked).disabled(it.disabled);
                if let Some(icon) = &it.icon {
                    item = item.icon(Icon::default().path(super::icon_path(icon)));
                }
                if let Some(action) = it.action.as_ref().and_then(|a| cx.build_action(a, None).ok()) {
                    item = item.action(action);
                }
                if let Some(h) = items(&it.frame, it.index) {
                    item = item.on_click(move |e, window, cx| h(e, window, cx));
                }
                menu.item(item)
            },
            Entry::Submenu { label, entries } => {
                let (entries, items) = (entries.clone(), items.clone());
                menu.submenu(label.clone(), window, cx, move |m, window, cx| fill_menu(&entries, m, &items, window, cx))
            },
        };
    }
    menu
}

/// A menu item's own content: its node's children, in a row by default.
fn content_of(n: &Node, content: &super::menu::Content, cx: &App) -> AnyElement {
    let mut scope = Scope { vars: content.vars.clone(), index: content.index, ..Default::default() };
    let mut frames = |_: &str, _: Option<usize>, f: Framed| f.into_any_element();
    let mut d = Drawer {
        frames: &mut frames,
        cx,
        rem: cx.theme_rem(),
        lines: Lines::default(),
        win: super::shared::window_key(cx),
        motion: super::play::current(cx),
        moved: Moved::default(),
    };
    let (look, hovers) = d.look(n, &scope, &[]);
    let kids: Vec<AnyElement> = n.children.iter().filter_map(|c| d.node(c, &mut scope, &[])).collect();
    let place = place(n, &lookup(&scope, &[]));
    d.boxed(n, &look, hovers, kids, place, None, None)
}

trait Rem {
    fn theme_rem(&self) -> Pixels;
}

impl Rem for App {
    fn theme_rem(&self) -> Pixels {
        use gpui_kit::component::ActiveTheme as _;
        self.theme().font_size
    }
}

struct Drawer<'a, 'f> {
    frames: &'a mut Frames<'f>,
    cx: &'a App,
    rem: Pixels,
    /// The lines the split drawing a dock asks of the parts at its sides.
    lines: Lines,
    /// The window being drawn, for the keys of what moves.
    win: u64,
    motion: Option<Motion>,
    /// What the node being drawn does over time, for `boxed` to apply.
    moved: Moved,
}

/// What a node's motion made of it at this frame.
#[derive(Default)]
struct Moved {
    xf: Transform,
    running: bool,
    /// The key and motion of a box that wants to know where the pointer is.
    hover: Option<(String, Arc<NodeMotion>)>,
    /// The key and motion of a box that runs animations when clicked.
    click: Option<(String, Arc<NodeMotion>)>,
}

/// The lines a split wants along a node's left and top sides: for each,
/// whether the cell before it there is bordered (None: no line there). A
/// split across that side hands it on to each of its cells, so each part
/// drawn along it decides its stretch of the line.
#[derive(Clone, Copy, Default)]
struct Lines {
    left: Option<bool>,
    top: Option<bool>,
}

impl Lines {
    /// The lines of the cell at `ix` of a split along `dir` holding a node
    /// with these lines, `prev` the trailing edge of the cell before it.
    fn of_cell(self, dir: arrange::Dir, ix: usize, prev: bool) -> Lines {
        let lead = if ix == 0 { None } else { Some(prev) };
        match dir {
            arrange::Dir::Row => Lines { left: if ix == 0 { self.left } else { lead }, top: self.top },
            arrange::Dir::Column => Lines { left: self.left, top: if ix == 0 { self.top } else { lead } },
        }
    }
}

/// What a property is while nothing sets it, for a transition to start from:
/// a color is see-through, a number 1 (`opacity`).
fn unset(prop: &'static str) -> Option<Val> {
    match style::box_prop(prop)?.1 {
        style::Kind::Color => Some(Val::Color(hsla(0., 0., 0., 0.))),
        style::Kind::Num if prop == "opacity" => Some(Val::Num(1.)),
        _ => None,
    }
}

/// The values a node sees: its scope's, then those of the scopes around it.
pub(super) fn lookup<'s>(scope: &'s Scope, outer: &'s [&'s HashMap<&'static str, Value>]) -> impl Fn(&str) -> Option<Value> + 's {
    move |name: &str| match name {
        "true" => Some(Value::Bool(true)),
        "false" => Some(Value::Bool(false)),
        "index" => scope.index.map(Value::from),
        _ => scope.vars.get(name).or_else(|| outer.iter().rev().find_map(|v| v.get(name))).cloned(),
    }
}

impl Drawer<'_, '_> {
    fn holds(&self, cond: &Option<Cond>, scope: &Scope, outer: &[&HashMap<&'static str, Value>]) -> bool {
        cond.as_ref().is_none_or(|c| c.holds(&lookup(scope, outer)))
    }

    fn node(&mut self, n: &Node, scope: &mut Scope, outer: &[&HashMap<&'static str, Value>]) -> Option<AnyElement> {
        if !self.holds(&n.when, scope, outer) {
            // What moves in it starts again when it shows.
            if n.moving_below
                && let Some(m) = &self.motion
            {
                super::play::forget(m, self.win, &scope.id, &n.path);
            }
            return None;
        }
        if self.dock_hidden(n, scope, outer) {
            // Out of a split, an empty dock takes a dragged part on a strip of its own.
            let d = n.dock.as_ref()?;
            let size = style::el("drop_zone", self.cx).px("size");
            return self.end_zone(d, scope).map(|z| z.flex_none().w(size).into_any_element());
        }
        self.draw(n, scope, outer)
    }

    /// `n`, its `when` aside (a split's panel hides rather than goes).
    fn draw(&mut self, n: &Node, scope: &mut Scope, outer: &[&HashMap<&'static str, Value>]) -> Option<AnyElement> {
        let (look, hovers) = self.look(n, scope, outer);
        // What the node's motion made of it; its children draw over `self.moved`.
        let moved = std::mem::take(&mut self.moved);
        let mut kids: Vec<AnyElement> = vec![];
        match &n.what {
            What::Slot(name) | What::Part(name) => {
                let e = scope.slots.remove(name)?;
                if n.is_bare() {
                    return Some(e);
                }
                kids.push(e);
            },
            What::Text(parts) => {
                let text = super::shared::text(fill(parts, &lookup(scope, outer)).to_string(), self.cx);
                let text = look.label(text);
                let get = lookup(scope, outer);
                let still = self.motion.as_ref().is_some_and(|m| m.reduce);
                kids.push(if !still && n.shimmer.as_ref().is_some_and(|c| c.holds(&get)) {
                    // Keyed by its place: words that change (a count, a clock) don't start the sweep again.
                    let id = format!("{}:{}:{}:shimmer", scope.id, n.path, scope.index.unwrap_or(0));
                    let shimmer = ShimmerText::new(text).id(ElementId::Name(id.into()));
                    // It may get narrower than its words, which would then break
                    // between any two letters.
                    let shimmer = if n.wrap { shimmer } else { shimmer.whitespace_nowrap() };
                    shimmer.duration(SHIMMER_TIME).spread(SHIMMER_HALF).highlight_color(self.cx.theme().foreground).into_any_element()
                } else if n.select {
                    // Keyed by its place, as a selection lasts over frames.
                    let id = format!("{}:{}:{}:select", scope.id, n.path, scope.index.unwrap_or(0));
                    let root = get("link_root").map(|r| r.text()).filter(|r| !r.is_empty());
                    let bases: Rc<[std::path::PathBuf]> = root.into_iter().map(|r| std::path::PathBuf::from(r.as_ref())).collect();
                    crate::link_text::link_text(ElementId::Name(id.into()), text, bases).into_any_element()
                } else {
                    text.into_any_element()
                });
            },
            What::Image(path) => {
                kids.push(img(path.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element());
            },
            What::Actor(name) => {
                let motion = self.motion.as_ref().filter(|m| m.decorations)?;
                let def = self.cx.try_global::<Templates>()?.actors.get(name.as_ref())?.clone();
                return Some(super::play::actor(motion, &def, super::play::key(self.win, &scope.id, &n.path, scope.index)));
            },
            What::Icon(parts) => {
                let name = fill(parts, &lookup(scope, outer));
                if name.is_empty() {
                    return None;
                }
                // An asset by its path (an agent's logo) keeps its own colors.
                if name.contains('/') {
                    let logo = look.apply(div()).flex_none().child(img(SharedString::from(name)).size_full());
                    return Some(logo.into_any_element());
                }
                let mut icon = look.apply(Icon::default().path(super::icon_path(&name)));
                // Scale and rotation move the icon itself; the box takes the rest.
                let xf = moved.xf;
                if xf.scale != 1. || xf.rotate != 0. {
                    let t = Transformation::scale(size(xf.scale, xf.scale)).with_rotation(radians(xf.rotate.to_radians()));
                    icon = icon.transform(t);
                }
                if n.is_bare_icon() {
                    return Some(icon.into_any_element());
                }
                kids.push(icon.into_any_element());
                // The box takes the place; the icon keeps the look.
                let place = place(n, &lookup(scope, outer));
                self.moved = moved;
                return Some(self.boxed(n, &style::el_with("", Default::default(), self.cx), hovers, kids, place, scope.index, None));
            },
            What::Ring(parts) => {
                let full = fill(parts, &lookup(scope, outer)).trim().parse::<f32>().ok();
                let id = ElementId::NamedInteger(format!("{}:ring", scope.id).into(), scope.index.unwrap_or(0) as u64);
                kids.push(ring(id, full, &look));
            },
            What::Button(b) => return Some(self.button(n, b, &look, scope, outer)),
            What::Each(list, item) => {
                let items = scope.lists.remove(list.as_ref()).unwrap_or_default();
                let mut chain = outer.to_vec();
                chain.push(&scope.vars);
                for mut entry in items {
                    kids.extend(self.node(item, &mut entry, &chain));
                }
            },
            What::Box => {},
            // Only a menu draws it.
            What::Separator => return None,
        }
        if let Some(d) = &n.dock {
            // Where it is laid out, for the templates that line up with it (`dock_<name>_right`).
            let name = d.name.clone();
            let at = canvas(move |b, window, cx| super::shared::dock_laid_out(name, b, window, cx), |_, _, _, _| {});
            kids.push(at.absolute().inset_0().into_any_element());
            let lines = std::mem::take(&mut self.lines);
            match self.dock_tree(d, scope, outer) {
                tree if d.info.tabbed => kids.push(self.tabs_dock(d, tree, lines, scope, outer)),
                Some(t) => kids.push(self.tree(d, &t, lines, scope, outer)),
                // An empty dock that stays: all of it takes a dragged part.
                None => kids.extend(self.end_zone(d, scope).map(|z| z.absolute().inset_0().into_any_element())),
            }
        } else if let Some(axis) = n.split {
            kids.push(self.split(n, axis, scope, outer));
            // The split's empty docks take a dragged part on a strip along their edge.
            let size = style::el("drop_zone", self.cx).px("size");
            for (i, c) in n.children.iter().enumerate() {
                let Some(d) = c.dock.as_ref().filter(|_| self.holds(&c.when, scope, outer) && self.dock_hidden(c, scope, outer)) else {
                    continue;
                };
                let Some(z) = self.end_zone(d, scope) else { continue };
                let start = i * 2 < n.children.len();
                let z = match (axis, start) {
                    (Axis::Horizontal, true) => z.absolute().top_0().bottom_0().left_0().w(size),
                    (Axis::Horizontal, false) => z.absolute().top_0().bottom_0().right_0().w(size),
                    (Axis::Vertical, true) => z.absolute().left_0().right_0().top_0().h(size),
                    (Axis::Vertical, false) => z.absolute().left_0().right_0().bottom_0().h(size),
                };
                kids.push(z.into_any_element());
            }
        } else {
            for c in &n.children {
                if let Some(e) = self.node(c, scope, outer) {
                    kids.push(e);
                }
            }
        }
        let drag = if n.handle { self.dragged_part(n, scope, outer) } else { None };
        let place = place(n, &lookup(scope, outer));
        self.moved = moved;
        Some(self.boxed(n, &look, hovers, kids, place, scope.index, drag))
    }

    /// Button `b`, drawn as node `n` says, with the code's behavior.
    fn button(&mut self, n: &Node, b: &ButtonNode, look: &style::El, scope: &Scope, outer: &[&HashMap<&'static str, Value>]) -> AnyElement {
        let get = lookup(scope, outer);
        let id = ElementId::Name(format!("{}:{}:{}", scope.id, n.path, scope.index.unwrap_or(0)).into());
        let holds = |c: &Option<Cond>| c.as_ref().is_some_and(|c| c.holds(&get));
        if b.switch {
            let mut switch = look.apply(Switch::new(id)).checked(holds(&b.selected)).disabled(holds(&b.disabled));
            switch = match b.size {
                ButtonSize::XSmall | ButtonSize::Small => switch.small(),
                ButtonSize::Medium => switch,
                ButtonSize::Large => switch.large(),
            };
            if let Some(tip) = &b.tooltip {
                switch = switch.tooltip(fill(tip, &get));
            }
            return (self.frames)(&b.frame, scope.index, Framed::Switch(switch));
        }
        if b.checkbox {
            let mut check = look.apply(Checkbox::new(id)).checked(holds(&b.selected)).disabled(holds(&b.disabled));
            check = match b.size {
                ButtonSize::XSmall | ButtonSize::Small => check.small(),
                ButtonSize::Medium => check,
                ButtonSize::Large => check.large(),
            };
            if let Some(label) = &b.label {
                check = check.label(super::shared::text(fill(label, &get).to_string(), self.cx));
            }
            if let Some(tip) = &b.tooltip {
                check = check.tooltip(fill(tip, &get));
            }
            return (self.frames)(&b.frame, scope.index, Framed::Checkbox(check));
        }
        let mut button = look.apply(Button::new(id));
        button = match b.variant {
            Variant::Ghost => button.ghost(),
            Variant::Primary => button.primary(),
            // Secondary is the default.
            Variant::Secondary => button,
            Variant::Danger => button.danger(),
            Variant::Outline => button.outline(),
            Variant::Text => button.text(),
        };
        button = match b.size {
            ButtonSize::XSmall => button.xsmall(),
            ButtonSize::Small => button.small(),
            // Medium is the default.
            ButtonSize::Medium => button,
            ButtonSize::Large => button.large(),
        };
        if let Some(icon) = &b.icon {
            let name = fill(icon, &get);
            if !name.is_empty() {
                button = button.icon(Icon::default().path(super::icon_path(&name)));
            }
        }
        if let Some(label) = &b.label {
            button = button.label(look.label(super::shared::text(fill(label, &get).to_string(), self.cx)));
        }
        if let Some(tip) = &b.tooltip {
            button = button.tooltip(super::shared::text(fill(tip, &get).to_string(), self.cx));
        }
        if let Some(hint) = &b.hint {
            let hint = fill(hint, &get);
            if !hint.is_empty() {
                // Smaller and fainter than the label, as a key beside a word.
                button = button.child(div().text_size(rems(0.625)).font_weight(FontWeight::MEDIUM).opacity(0.7).child(hint));
            }
        }
        if b.selected.as_ref().is_some_and(|c| c.holds(&get)) {
            button = button.selected(true);
        }
        if b.disabled.as_ref().is_some_and(|c| c.holds(&get)) {
            button = button.disabled(true);
        }
        if b.loading.as_ref().is_some_and(|c| c.holds(&get)) {
            button = button.loading(true);
        }
        if let Some(action) = b.action.as_ref().and_then(|a| self.cx.build_action(a, None).ok()) {
            button = button.on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx));
        }
        if let Some(name) = &b.menu {
            // Its entries dispatch their actions; no button in it needs the code.
            let name = format!("menu.{name}");
            return button
                .dropdown_menu(move |popup, window, cx| {
                    let none: MenuItems = Rc::new(|_, _| None);
                    menu(&name, Scope::new(name.clone()), popup, none, window, cx)
                })
                .into_any_element();
        }
        match super::shared::button(&b.frame, button, self.cx) {
            Ok(e) => e,
            Err(button) => (self.frames)(&b.frame, scope.index, Framed::Button(button)),
        }
    }

    /// What dragging handle `n` drags: the part its scope names, when it may
    /// be dragged (the part's own `drag` was read where its dock draws it).
    fn dragged_part(&self, n: &Node, scope: &Scope, outer: &[&HashMap<&'static str, Value>]) -> Option<DraggedPart> {
        if self.no_drag() || !self.holds(&n.drag, scope, outer) {
            return None;
        }
        let get = lookup(scope, outer);
        let part = get("part")?.text();
        let templates = self.cx.try_global::<Templates>()?;
        let kind = templates.kind_of(part.as_ref())?.to_owned();
        if self.cx.try_global::<PinnedParts>().is_some_and(|p| p.0.contains(part.as_ref())) {
            return None;
        }
        let title = get("title").map(|t| t.text()).unwrap_or_else(|| part.clone());
        let floats = self.cx.try_global::<Floats>();
        let floating = floats.is_some_and(|f| f.floating.contains(part.as_ref()));
        let popped = floats.is_some_and(|f| f.popped.contains(part.as_ref()));
        Some(DraggedPart { part, kind: kind.into(), title, floating, popped })
    }

    /// `part`, or the first panel in it when it is a panel group.
    fn first_panel(&self, part: &str, scope: &Scope) -> Option<String> {
        let mut name = part.to_owned();
        for _ in 0..32 {
            if !arrange::is_group(&name) {
                return Some(name);
            }
            let tree = scope.arrangement.as_ref().and_then(|a| a.docks.get(&name)).cloned().flatten()?;
            name = tree.parts().first()?.to_string();
        }
        None
    }

    /// Whether panels can't be dragged now: the layout is locked. Panes and
    /// their tabs aren't panels.
    fn no_drag(&self) -> bool {
        self.locked()
    }

    /// Whether the layout's structure is edited now: panel groups are added
    /// (the seams), made by dropping on a group's sides, and a whole panel
    /// drags it. Moving panels into the groups there are needs none of it.
    fn editing(&self) -> bool {
        !self.locked() && crate::dock::editing(self.cx)
    }

    /// True when `part` shows: a panel group while it is empty or one of
    /// its panels shows, any other part while its `when` holds.
    fn shown(&self, part: &str, scope: &Scope, outer: &[&HashMap<&'static str, Value>], depth: usize) -> bool {
        let Some(templates) = self.cx.try_global::<Templates>() else { return false };
        if !arrange::is_group(part) {
            return templates.part(part).is_some_and(|p| self.holds(&p.when, scope, outer));
        }
        let tree = scope.arrangement.as_ref().and_then(|a| a.docks.get(part)).cloned().flatten();
        match tree {
            None => true,
            Some(t) => depth < 32 && t.parts().iter().any(|p| self.shown(p, scope, outer, depth + 1)),
        }
    }

    /// Whether moving and resizing panels is turned off.
    fn locked(&self) -> bool {
        self.cx.try_global::<LayoutLock>().is_some_and(|l| l.0)
    }

    /// The part being dragged, when dock `d` takes it, and where a drop goes.
    fn drop_for(&self, d: &DockNode, scope: &Scope) -> Option<(DraggedPart, OnChange)> {
        let p = self.cx.try_global::<ActiveDrag>()?.0.clone()?;
        let on_change = scope.on_change.clone()?;
        let own = scope.arrangement.as_ref().is_some_and(|a| a.groups.contains_key(p.part.as_ref()) && a.group_holds(&p.part, &d.name));
        (d.info.takes(&p.part, &p.kind) && !own).then_some((p, on_change))
    }

    /// A box that drops the dragged part at `at` in dock `d`.
    fn zone(&self, d: &DockNode, at: arrange::Drop, on_change: OnChange) -> Div {
        let hover = style::el("drop_zone.hover", self.cx);
        let dock = d.name.clone();
        style::el("drop_zone", self.cx).apply(div()).drag_over::<DraggedPart>(move |s, _, _, _| hover.apply(s)).on_drop(
            move |p: &DraggedPart, window, cx| {
                let change = Change::Move { part: p.part.clone(), kind: p.kind.clone(), dock: dock.clone(), at: at.clone() };
                on_change(change, window, cx);
            },
        )
    }

    /// Where a dragged part goes to the end of dock `d`, while one it takes is dragged.
    fn end_zone(&self, d: &DockNode, scope: &Scope) -> Option<Div> {
        let (_, on_change) = self.drop_for(d, scope)?;
        Some(self.zone(d, arrange::Drop::End, on_change))
    }

    /// What dragging part `part` by a stack's tab drags, when it may be dragged.
    fn part_drag(&self, part: &str) -> Option<DraggedPart> {
        if self.no_drag() || self.cx.try_global::<PinnedParts>().is_some_and(|p| p.0.contains(part)) {
            return None;
        }
        let kind = self.cx.try_global::<Templates>()?.kind_of(part)?.to_owned();
        Some(DraggedPart {
            part: part.to_owned().into(),
            kind: kind.into(),
            title: crate::dock::part_title(part),
            floating: false,
            popped: false,
        })
    }

    /// Part `name` as its node draws it.
    fn part_body(&mut self, name: &str, scope: &mut Scope, outer: &[&HashMap<&'static str, Value>]) -> AnyElement {
        if arrange::is_group(name) {
            return self.group(name, scope, outer);
        }
        let cx = self.cx;
        let body = cx.try_global::<Templates>().and_then(|ts| ts.part(name)).and_then(|p| self.draw(p, scope, outer));
        let body = body.unwrap_or_else(|| div().into_any_element());
        if !self.editing() && cx.try_global::<Templates>().is_some_and(|ts| ts.is_widget(name)) {
            return self.widget_chrome(name, body, scope);
        }
        // The panes hold docks of their own: their tabs and panes drag in them.
        if !self.editing() || cx.try_global::<Templates>().is_none_or(|ts| !ts.docks(name).is_empty()) {
            return body;
        }
        // While the layout is edited, all of it drags it (a panel without a
        // title bar has nothing else to drag it by), and clicks don't reach it.
        let title = crate::dock::part_title(name);
        let edit = Scope::new(format!("{}:edit:{name}", scope.id)).var("part", name.to_owned()).var("title", title);
        let edit = div().absolute().inset_0().occlude().child(render("panel.edit", edit, &mut |_, _, f| f.into_any_element(), cx));
        div().relative().size_full().flex().flex_col().child(body).child(edit).into_any_element()
    }

    /// Widget `name` in template `widget.chrome`: over its right end, while
    /// the pointer is on it, a grip that drags it and a button that puts it away.
    fn widget_chrome(&self, name: &str, body: AnyElement, scope: &Scope) -> AnyElement {
        let on_change = scope.on_change.clone();
        let part: SharedString = name.to_owned().into();
        let chrome = Scope::new(format!("{}:widget:{name}", scope.id))
            .var("part", name.to_owned())
            .var("title", crate::dock::part_title(name))
            .slot("content", body);
        let mut frames = |frame: &str, _: Option<usize>, f: Framed| match (frame, f, on_change.clone()) {
            ("close", Framed::Button(b), Some(on_change)) => {
                let part = part.clone();
                b.on_click(move |_, window, cx| on_change(Change::Hide { part: part.clone() }, window, cx)).into_any_element()
            },
            (_, f, _) => f.into_any_element(),
        };
        render("widget.chrome", chrome, &mut frames, self.cx)
    }

    /// Panel group `name` (template `panel_group`): its title bar, with a
    /// button per layout and one that closes it, over the panels in it (or
    /// `panel_group.empty` while it has none). It is a dock to them.
    fn group(&mut self, name: &str, scope: &mut Scope, outer: &[&HashMap<&'static str, Value>]) -> AnyElement {
        let mode = scope.arrangement.as_ref().and_then(|a| a.groups.get(name)).copied().unwrap_or_default();
        let d = DockNode::group(name, mode);
        let tree = self.dock_tree(&d, scope, outer);
        let empty = tree.is_none();
        let content = match tree {
            Some(t) => self.tree(&d, &t, Lines::default(), scope, outer),
            None => {
                let hint = render("panel_group.empty", Scope::new(format!("{name}:empty")), &mut |_, _, f| f.into_any_element(), self.cx);
                // All of it takes a dragged panel.
                let zone = self.end_zone(&d, scope).map(|z| z.absolute().inset_0());
                div().relative().size_full().flex().flex_col().child(hint).children(zone).into_any_element()
            },
        };
        let bordered = scope.arrangement.as_ref().is_none_or(|a| a.bordered(name));
        let on_change = scope.on_change.clone();
        let group: SharedString = name.to_owned().into();
        let mut frames = |button: &str, _: Option<usize>, f: Framed| {
            let Framed::Button(b) = f else { return f.into_any_element() };
            let (mode, border, close) = (arrange::GroupMode::parse(button), button == "border", button == "close");
            let Some(on_change) = on_change.clone().filter(|_| mode.is_some() || border || close) else { return b.into_any_element() };
            let group = group.clone();
            b.on_click(move |_, window, cx| {
                let group = group.clone();
                let change = match mode {
                    Some(mode) => Change::GroupMode { group, mode },
                    None if border => Change::GroupBorder { group, on: !bordered },
                    None => Change::CloseGroup { group },
                };
                on_change(change, window, cx);
            })
            .into_any_element()
        };
        let buttons = Scope::new(format!("{name}:buttons"))
            .var("grid", mode == arrange::GroupMode::Grid)
            .var("tabs", mode == arrange::GroupMode::Tabs)
            .var("stack", mode == arrange::GroupMode::Stack)
            .var("border", bordered);
        let header = crate::dock::panel_header(group.clone(), "panel_group.header", "Panel", None, buttons, &mut frames, self.cx);
        let edit = self.editing();
        let scope = Scope::new(format!("{}:{name}", scope.id))
            .var("empty", empty)
            .var("edit", edit)
            .slot("header", header)
            .slot("content", content);
        render("panel_group", scope, &mut |_, _, f| f.into_any_element(), self.cx)
    }

    /// The stack at `path` in dock `d`: a row of tabs (`dock_tabs`) over the
    /// part it shows. A tab shows its part, and drags it.
    #[allow(clippy::too_many_arguments)]
    fn stack(
        &mut self,
        d: &DockNode,
        path: &[usize],
        parts: &[String],
        active: usize,
        scope: &mut Scope,
        outer: &[&HashMap<&'static str, Value>],
    ) -> AnyElement {
        let active = active.min(parts.len().saturating_sub(1));
        let body = self.part_body(&parts[active], scope, outer);
        let tabs = parts
            .iter()
            .enumerate()
            .map(|(i, p)| Scope::default().var("title", crate::dock::part_title(p)).var("part", p.clone()).var("on", i == active))
            .collect();
        let drags: Vec<Option<DraggedPart>> = parts.iter().map(|p| self.part_drag(p)).collect();
        let (id, on_change, dock, at) = (scope.id.clone(), scope.on_change.clone(), d.name.clone(), path.to_vec());
        let names = parts.to_vec();
        let mut frames = |name: &str, ix: Option<usize>, f: Framed| match (name, f, ix.filter(|i| *i < names.len())) {
            ("tab", Framed::Box(b), Some(i)) => {
                let mut b = b.id(ElementId::Name(format!("{id}:dock_tab:{}", names[i]).into()));
                if let Some(on_change) = on_change.clone() {
                    let (dock, path, part) = (dock.clone(), at.clone(), SharedString::from(names[i].clone()));
                    b = b.on_click(move |_, window, cx| {
                        on_change(Change::Activate { dock: dock.clone(), path: path.clone(), part: part.clone() }, window, cx);
                    });
                }
                if let Some(p) = drags[i].clone() {
                    b = b.on_drag(p, crate::dock::start_drag);
                }
                b.into_any_element()
            },
            (_, f, _) => f.into_any_element(),
        };
        let at: Vec<String> = path.iter().map(usize::to_string).collect();
        let tabs = Scope::new(format!("{}:stack:{}:{}", scope.id, d.name, at.join("."))).list("tabs", tabs).slot("content", body);
        let e = render("dock_tabs", tabs, &mut frames, self.cx);
        self.leaf(d, parts, active, e, scope)
    }

    /// Tabbed dock `d`, showing `tree` of it (template `right_panel`): a row
    /// of tabs, each closed by its button and dragged by itself, a button
    /// that adds one of the dock's panels and one that moves the shown one to
    /// the editor; under it that panel, or the panels to open when none is
    /// (`right_panel.empty`).
    fn tabs_dock(
        &mut self,
        d: &DockNode,
        tree: Option<Shown>,
        lines: Lines,
        scope: &mut Scope,
        outer: &[&HashMap<&'static str, Value>],
    ) -> AnyElement {
        let empty = tree.is_none();
        let (parts, active) = match tree {
            Some(Shown::Stack { parts, active, .. }) => (parts, active),
            Some(Shown::Part(part)) => (vec![part], 0),
            Some(Shown::Split { .. }) | None => (vec![], 0),
        };
        let active = active.min(parts.len().saturating_sub(1));
        let cx = self.cx;
        // Every panel of the dock, those put away too.
        let all: Vec<String> = match scope.arrangement.as_ref().and_then(|a| a.docks.get(&*d.name)) {
            Some(t) => t.iter().flat_map(|t| t.parts()).map(str::to_owned).collect(),
            None => d.info.defaults.parts().into_iter().map(str::to_owned).collect(),
        };
        let entry = |p: &String| {
            Scope::default()
                .var("label", crate::dock::part_title(p))
                .var("icon", crate::dock::part_icon(p))
                .var("part", p.clone())
                .var("on", parts.contains(p))
        };
        let on_change = scope.on_change.clone();
        let show = |part: &str| {
            let (on_change, part) = (on_change.clone(), SharedString::from(part.to_owned()));
            move |window: &mut Window, cx: &mut App| {
                if let Some(on_change) = &on_change {
                    on_change(Change::Show { part: part.clone() }, window, cx);
                }
            }
        };
        let content = match parts.get(active) {
            Some(part) => {
                let body = self.part_body(part, scope, outer);
                self.leaf(d, &parts, active, body, scope)
            },
            None => {
                let launcher = Scope::new(format!("{}:{}:empty", scope.id, d.name))
                    .list("parts", all.iter().map(|p| entry(p).var("key", crate::dock::part_letter(p))).collect());
                let mut frames = |name: &str, ix: Option<usize>, f: Framed| match (name, f, ix.and_then(|i| all.get(i))) {
                    ("open", Framed::Box(b), Some(part)) => {
                        let show = show(part);
                        b.id(SharedString::from(format!("right-panel-open-{part}")))
                            .cursor_pointer()
                            .on_click(move |_, window, cx| show(window, cx))
                            .into_any_element()
                    },
                    (_, f, _) => f.into_any_element(),
                };
                let launcher = render("right_panel.empty", launcher, &mut frames, cx);
                // All of it takes a dragged panel.
                let zone = self.end_zone(d, scope).map(|z| z.absolute().inset_0());
                let keys: Vec<(&'static str, _)> = all.iter().map(|p| (crate::dock::part_letter(p), show(p))).collect();
                let mut d = div().relative().size_full().flex().flex_col().child(launcher).children(zone);
                if let Some(focus) = &scope.launcher {
                    d = d.track_focus(focus).on_key_down(move |ev, window, cx| {
                        let key = &ev.keystroke;
                        let hit = keys.iter().find(|(k, _)| !k.is_empty() && k.eq_ignore_ascii_case(&key.key));
                        if let Some((_, show)) = hit.filter(|_| !key.modifiers.modified()) {
                            cx.stop_propagation();
                            show(window, cx);
                        }
                    });
                }
                d.into_any_element()
            },
        };
        let tabs: Vec<Scope> = parts.iter().enumerate().map(|(i, p)| entry(p).var("active", i == active)).collect();
        let drags: Vec<Option<DraggedPart>> = parts.iter().map(|p| self.part_drag(p)).collect();
        let takes = |p: &DraggedPart, cx: &App| cx.try_global::<Templates>().is_none_or(|t| !t.is_widget(&p.part));
        let id = scope.id.clone();
        let moves_window = crate::main_window::title_merged(cx);
        let mut frames = |name: &str, ix: Option<usize>, f: Framed| match (name, f, ix.filter(|i| *i < parts.len())) {
            ("tab", Framed::Box(b), Some(i)) => {
                let part = SharedString::from(parts[i].clone());
                let mut b = b.id(ElementId::Name(format!("{id}:right-tab:{part}").into()));
                let on_click = show(&part);
                b = b.on_click(move |_, window, cx| on_click(window, cx));
                if let Some(on_change) = on_change.clone() {
                    let (hide, dock, names) = (on_change.clone(), d.name.clone(), parts.clone());
                    let closed = part.clone();
                    b = b.on_mouse_up(MouseButton::Middle, move |_, window, cx| {
                        hide(Change::Hide { part: closed.clone() }, window, cx);
                    });
                    b = b.on_drop(move |p: &DraggedPart, window, cx| {
                        if !takes(p, cx) {
                            return;
                        }
                        // It takes this one's place: those between move toward where it was.
                        let from = names.iter().position(|n| **n == *p.part);
                        let at = part.to_string();
                        let at = if from.is_some_and(|from| from < i) { arrange::Drop::After(at) } else { arrange::Drop::Before(at) };
                        on_change(Change::Move { part: p.part.clone(), kind: p.kind.clone(), dock: dock.clone(), at }, window, cx);
                    });
                }
                if let Some(p) = drags[i].clone() {
                    b = b.on_drag(p, crate::dock::start_drag);
                }
                b.into_any_element()
            },
            ("close", Framed::Button(b), Some(i)) => {
                let (on_change, part) = (on_change.clone(), SharedString::from(parts[i].clone()));
                b.on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    if let Some(on_change) = &on_change {
                        on_change(Change::Hide { part: part.clone() }, window, cx);
                    }
                })
                .into_any_element()
            },
            ("add", Framed::Button(b), _) => {
                let (all, entries): (Vec<String>, Vec<Scope>) = all.iter().map(|p| (p.clone(), entry(p))).unzip();
                let entries = std::cell::RefCell::new(Some(entries));
                let on_change = on_change.clone();
                let shown = parts.clone();
                b.dropdown_menu(move |menu, window, cx| {
                    // The menu can open more than once between two draws.
                    let entries = entries.borrow_mut().take().unwrap_or_else(|| {
                        let entry = |p: &String| {
                            Scope::default()
                                .var("label", crate::dock::part_title(p))
                                .var("icon", crate::dock::part_icon(p))
                                .var("on", shown.contains(p))
                        };
                        all.iter().map(entry).collect()
                    });
                    let (all, on_change) = (all.clone(), on_change.clone());
                    let items: MenuItems = Rc::new(move |name, entry| {
                        let (part, on_change) = (all.get(entry.filter(|_| name == "open")?)?.clone(), on_change.clone()?);
                        Some(Rc::new(move |_, window, cx| on_change(Change::Show { part: part.clone().into() }, window, cx)))
                    });
                    super::menu("menu.right_panel", Scope::new("right-panel-add").list("parts", entries), menu, items, window, cx)
                })
                .into_any_element()
            },
            ("to_editor", Framed::Button(b), _) => {
                let (on_change, part) = (on_change.clone(), parts.get(active).cloned().map(SharedString::from));
                b.on_click(move |_, window, cx| {
                    if let (Some(on_change), Some(part)) = (&on_change, &part) {
                        on_change(Change::ToEditor { part: part.clone() }, window, cx);
                    }
                })
                .into_any_element()
            },
            // With no title bar, its empty space moves the window, as the panes' tab bar does.
            ("end", Framed::Box(b), _) if moves_window => b
                .on_mouse_down(MouseButton::Left, |ev, window, _| {
                    if ev.click_count == 2 { window.titlebar_double_click() } else { window.start_window_move() }
                })
                .into_any_element(),
            (_, f, _) => f.into_any_element(),
        };
        let panel = Scope::new(format!("{}:{}:tabs", scope.id, d.name)).var("empty", empty).list("tabs", tabs).slot("content", content);
        let panel = render("right_panel", panel, &mut frames, cx);
        if empty {
            return panel;
        }
        self.cell(format!("{}:dock:{}", scope.id, d.name), lines, true, panel)
    }

    /// The area showing `parts[active]` (one part, or a stack) in dock `d`,
    /// with its drop zones over it while a part the dock takes is dragged:
    /// with `edges` or `stack`, the zone under the pointer; else the
    /// `before`/`after` halves.
    fn leaf(&self, d: &DockNode, parts: &[String], active: usize, body: AnyElement, scope: &Scope) -> AnyElement {
        let dragging = self.cx.try_global::<ActiveDrag>().is_some_and(|a| a.0.is_some());
        if !dragging && self.editing() {
            return self.seam(d, parts.get(active).or(parts.first()), body, scope);
        }
        let Some((p, on_change)) = self.drop_for(d, scope) else { return body };
        // Next to or onto the part shown, or another of its stack when that one is dragged.
        let shown = parts.get(active).or(parts.first());
        let Some(name) = shown.filter(|n| **n != *p.part).or_else(|| parts.iter().find(|n| **n != *p.part)).cloned() else {
            // Let go on its own place: nothing happens (it doesn't float).
            let stay = div().absolute().inset_0().on_drop(|_: &DraggedPart, _, _| {});
            return div().relative().size_full().flex().flex_col().child(body).child(stay).into_any_element();
        };
        // A panel group takes what is dropped in its middle: the dock only
        // has its sides, which make a new group, so only while the layout
        // is edited.
        if arrange::is_group(&name) {
            if !self.editing() {
                return body;
            }
            let sides: &[arrange::Edge] = match (d.zones.contains(&"edges"), d.dir) {
                (true, _) => &[arrange::Edge::Left, arrange::Edge::Right, arrange::Edge::Top, arrange::Edge::Bottom],
                (false, arrange::Dir::Row) => &[arrange::Edge::Left, arrange::Edge::Right],
                (false, arrange::Dir::Column) => &[arrange::Edge::Top, arrange::Edge::Bottom],
            };
            let edges = d.zones.contains(&"edges");
            let bands = crate::dock::side_bands::<DraggedPart>(sides, self.cx).into_iter().map(|(edge, band)| {
                let (on_change, dock, name) = (on_change.clone(), d.name.clone(), name.clone());
                band.on_drop(move |p: &DraggedPart, window, cx| {
                    let at = match (edges, edge.after()) {
                        (true, _) => arrange::Drop::Edge(name.clone(), edge),
                        (false, false) => arrange::Drop::Before(name.clone()),
                        (false, true) => arrange::Drop::After(name.clone()),
                    };
                    on_change(Change::Move { part: p.part.clone(), kind: p.kind.clone(), dock: dock.clone(), at }, window, cx);
                })
            });
            return div().relative().size_full().flex().flex_col().child(body).children(bands.collect::<Vec<_>>()).into_any_element();
        }
        // A part that doesn't `attach` takes nothing onto it, unless stacking
        // is all the dock does (a group of tabs: the group takes it).
        let edges = d.zones.contains(&"edges");
        let attach =
            !edges || self.cx.try_global::<Templates>().and_then(|t| t.part(&name)).is_none_or(|n| self.holds(&n.attach, scope, &[]));
        // A widget never stacks as a tab, nor takes one onto it.
        let widget = self.cx.try_global::<Templates>().is_some_and(|t| t.is_widget(&p.part) || t.is_widget(&name));
        let stack = d.zones.contains(&"stack") && attach && !widget;
        if edges || stack {
            let area = format!("{}:{}:{name}", scope.id, d.name);
            let dock = d.name.clone();
            let overlay = crate::dock::zone_overlay(&area, self.cx);
            let overlay = crate::dock::on_zones(overlay, area.into(), edges, stack, move |p: &DraggedPart, zone, window, cx| {
                let at = match zone {
                    arrange::Zone::Center => arrange::Drop::Stack(name.clone()),
                    arrange::Zone::Edge(e) => arrange::Drop::Edge(name.clone(), e),
                };
                on_change(Change::Move { part: p.part.clone(), kind: p.kind.clone(), dock: dock.clone(), at }, window, cx);
            });
            return div().relative().size_full().flex().flex_col().child(body).child(overlay).into_any_element();
        }
        let mut zones = vec![];
        for zone in &d.zones {
            let (at, start) = match *zone {
                "before" => (arrange::Drop::Before(name.clone()), true),
                "after" => (arrange::Drop::After(name.clone()), false),
                _ => continue,
            };
            let z = self.zone(d, at, on_change.clone()).absolute();
            zones.push(match (d.dir, start) {
                (arrange::Dir::Row, true) => z.top_0().bottom_0().left_0().w(relative(0.5)),
                (arrange::Dir::Row, false) => z.top_0().bottom_0().right_0().w(relative(0.5)),
                (arrange::Dir::Column, true) => z.left_0().right_0().top_0().h(relative(0.5)),
                (arrange::Dir::Column, false) => z.left_0().right_0().bottom_0().h(relative(0.5)),
            });
        }
        div().relative().size_full().flex().flex_col().child(body).children(zones).into_any_element()
    }

    /// `body`, the area of panel group `shown` in dock `d`, while the layout
    /// is edited: along its far side (its bottom in a column) a strip
    /// (`panel_group.seam`) whose button adds an empty group right after it,
    /// and another across (its right side in a column) whose button adds one
    /// beside it, splitting its place.
    fn seam(&self, d: &DockNode, shown: Option<&String>, body: AnyElement, scope: &Scope) -> AnyElement {
        let (Some(name), Some(on_change)) = (shown.filter(|n| arrange::is_group(n)), scope.on_change.clone()) else { return body };
        let size = style::el("panel_group.seam", self.cx).px("size");
        let (after, beside) = match d.dir {
            arrange::Dir::Column => (arrange::Edge::Bottom, arrange::Edge::Right),
            arrange::Dir::Row => (arrange::Edge::Right, arrange::Edge::Bottom),
        };
        let strips =
            [(after, arrange::Drop::After(name.clone())), (beside, arrange::Drop::Edge(name.clone(), beside))].map(|(edge, at)| {
                let (on_change, dock) = (on_change.clone(), d.name.clone());
                let mut frames = |button: &str, _: Option<usize>, f: Framed| match (button, f) {
                    ("add", Framed::Button(b)) => {
                        let (on_change, dock, at) = (on_change.clone(), dock.clone(), at.clone());
                        b.on_click(move |_, window, cx| on_change(Change::AddGroup { dock: dock.clone(), at: at.clone() }, window, cx))
                            .into_any_element()
                    },
                    (_, f) => f.into_any_element(),
                };
                let id = format!("{}:seam:{edge:?}:{name}", scope.id);
                let strip = render("panel_group.seam", Scope::new(id), &mut frames, self.cx);
                let place = div().absolute();
                let place = match edge {
                    arrange::Edge::Bottom => place.left_0().right_0().bottom_0().h(size),
                    _ => place.top_0().bottom_0().right_0().w(size),
                };
                place.child(strip)
            });
        div().relative().size_full().flex().flex_col().child(body).children(strips).into_any_element()
    }

    /// The parts floating over the docks, each in a `floating` box where the
    /// arrangement keeps it (following the pointer while it moves or
    /// resizes), with grips on its sides and corners to resize it.
    fn floating(&mut self, scope: &mut Scope) -> AnyElement {
        let Some(a) = scope.arrangement.clone() else { return div().into_any_element() };
        let cx = self.cx;
        let look = style::el("floating", cx);
        let grip = look.px("grip");
        let resizing = cx.try_global::<crate::dock::Resizing>().is_some_and(|r| r.0.is_some());
        let mut boxes = vec![];
        // Those in windows of their own are drawn there.
        for (name, f) in a.floating.iter().filter(|(_, f)| f.window.is_none()) {
            if !self.shown(name, scope, &[], 0) {
                continue;
            }
            let body = self.part_body(name, scope, &[]);
            let live = crate::dock::live_rect(name, f, cx);
            let mut b = look.apply(div()).absolute().flex().flex_col().overflow_hidden();
            b = match live {
                Some(r) => b.left(px(r.x)).top(px(r.y)).w(px(r.w)).h(px(r.h)),
                None => b.left(relative(f.x)).top(relative(f.y)).w(px(f.w)).h(px(f.h)).max_w_full().max_h_full(),
            };
            // It keeps clicks from what is under it, but not while it moves:
            // the zones under it take it then.
            if live.is_none() || resizing {
                b = b.occlude();
            }
            b = b.child(div().flex().flex_col().size_full().min_h_0().child(body));
            if !self.locked() {
                b = b.children(grips(name, grip, &scope.id));
            }
            boxes.push(b);
        }
        div().absolute().inset_0().overflow_hidden().children(boxes).into_any_element()
    }

    fn split(&mut self, n: &Node, axis: Axis, scope: &mut Scope, outer: &[&HashMap<&'static str, Value>]) -> AnyElement {
        let id = SharedString::from(format!("{}:{}", scope.id, n.path));
        let mut group = match axis {
            Axis::Horizontal => h_resizable(id),
            Axis::Vertical => v_resizable(id),
        };
        // The docks shown here, by panel, with the width they start the drag at:
        // a resize stores the widths that changed.
        let mut docks: Vec<(usize, SharedString, Option<Pixels>)> = vec![];
        let dir = if axis == Axis::Horizontal { arrange::Dir::Row } else { arrange::Dir::Column };
        // A part drawn without its borders (`borders` false) has no lines in it.
        let own = !matches!(lookup(scope, outer)("borders"), Some(Value::Bool(false)));
        // The trailing edge of the cell shown before: None before the first.
        let mut prev: Option<bool> = None;
        let mut cell = 0;
        // A dock after the split's first plain cell is on its far side: it
        // slides in from there.
        let mut past_plain = false;
        let reduce = self.motion.as_ref().is_none_or(|m| m.reduce);
        for (i, c) in n.children.iter().enumerate() {
            let shown = self.holds(&c.when, scope, outer) && !self.dock_hidden(c, scope, outer);
            let fixed = c.panel.fixed.as_ref().is_some_and(|f| f.holds(&lookup(scope, outer)));
            let mut size = c.panel.size.map(|l| l.to_pixels(self.rem));
            if let Some(d) = &c.dock {
                if let Some(w) = scope.arrangement.as_ref().and_then(|a| a.widths.get(&*d.name)) {
                    size = Some(px(*w));
                }
            } else {
                past_plain = true;
            }
            // A dock opening or closing eases its size; one closing is
            // still there (empty) until it is gone.
            let slide = match (&c.dock, size) {
                (Some(_), Some(full)) => dock_slide(format!("{}|{}:{}:{i}", self.win, scope.id, n.path), shown, reduce)
                    .map(|p| (px((f32::from(full) * p).round()), full)),
                _ => None,
            };
            if let Some(d) = &c.dock
                && shown
                && slide.is_none()
            {
                docks.push((i, d.name.clone(), size));
            }
            let body = if shown {
                // A dock's parts draw its lines: they decide them.
                let tree = c.dock.as_ref().and_then(|d| self.dock_tree(d, scope, outer));
                let lines = Lines::default().of_cell(dir, cell, prev.unwrap_or(own));
                self.lines = if tree.is_some() { lines } else { Lines::default() };
                let body = self.draw(c, scope, outer);
                self.lines = Lines::default();
                prev = Some(tree.as_ref().map_or(own, |t| self.edges(t, dir, true, scope).1));
                cell += 1;
                let id = format!("{}:{}:{i}", scope.id, n.path);
                body.map(|b| if tree.is_some() { b } else { self.cell(id, lines, own, b) })
            } else {
                None
            };
            let locked = c.dock.is_some() && self.locked();
            if let Some((now, full)) = slide {
                // Its content keeps its full size and is cut, so it doesn't
                // reflow as the dock grows; `size` holds it while it moves.
                let along = |d: Div| match axis {
                    Axis::Horizontal => d.w(full).h_full(),
                    Axis::Vertical => d.h(full).w_full(),
                };
                let inner =
                    along(div().flex().flex_shrink_0().min_w_0().min_h_0().relative()).children(body).child(super::play::frame_request());
                let mut holder = div().flex().size_full().overflow_hidden();
                if past_plain {
                    holder = holder.justify_end();
                }
                let holder = holder.child(inner);
                let panel = resizable_panel().size(now).transient(true);
                group = group.child(panel.child(holder.into_any_element()));
                continue;
            }
            let panel = self.panel(self.range(&c.panel), fixed, size, locked).visible(shown);
            group = group.child(match body {
                Some(b) => panel.child(clipped(b)),
                None => panel,
            });
        }
        group = group.with_handle_appearance(no_line());
        if let Some(on_change) = scope.on_change.clone().filter(|_| !docks.is_empty() && !self.locked()) {
            group = group.on_resize(move |state, window, cx| {
                let sizes = state.read(cx).sizes().clone();
                for (i, dock, was) in &docks {
                    let Some(w) = sizes.get(*i) else { continue };
                    if was.is_none_or(|was| (f32::from(was) - f32::from(*w)).abs() >= 0.5) {
                        on_change(Change::Width { dock: dock.clone(), width: f32::from(*w) }, window, cx);
                    }
                }
            });
        }
        group.into_any_element()
    }

    /// A split's panel kept in `range`, with `size` and, when `fixed`, kept
    /// at its size; `locked` keeps it at `size` whatever the user drags.
    fn panel(&self, range: Range<Pixels>, fixed: bool, size: Option<Pixels>, locked: bool) -> ResizablePanel {
        let mut panel = resizable_panel().size_range(range);
        if fixed {
            panel = panel.flex_none();
        }
        if let Some(size) = size {
            panel = panel.size(size);
        }
        if let Some(size) = size.filter(|_| locked) {
            panel = panel.size_range(size..size);
        }
        panel
    }

    /// The range `p` keeps its panel in: any size, down to nothing, unless
    /// the template gives a `min` or a `max`.
    fn range(&self, p: &Panel) -> Range<Pixels> {
        let px = |l: Option<AbsoluteLength>| l.map(|l| l.to_pixels(self.rem));
        px(p.min).unwrap_or(px_(0.))..px(p.max).unwrap_or(Pixels::MAX)
    }

    /// The range `t`, shown in a dock, keeps along a split in `dir`: a part's
    /// own (a stack's as the part it shows, a panel group's as the first
    /// panel in it); a split across `dir` as its tightest child, one along
    /// it as its children's together.
    fn extent(&self, t: &Shown, dir: arrange::Dir, scope: &Scope) -> Range<Pixels> {
        let part = match t {
            Shown::Part(name) => Some(name),
            Shown::Stack { parts, active, .. } => parts.get(*active),
            Shown::Split { dir: along, items, .. } => {
                let ranges = items.iter().map(|(_, c)| self.extent(c, dir, scope));
                let r = if *along == dir {
                    ranges.fold(px_(0.)..px_(0.), |a, r| a.start + r.start..(a.end + r.end).min(Pixels::MAX))
                } else {
                    ranges.fold(px_(0.)..Pixels::MAX, |a, r| a.start.max(r.start)..a.end.min(r.end))
                };
                return r.start..r.end.max(r.start);
            },
        };
        let templates = self.cx.try_global::<Templates>();
        let own = part.and_then(|name| self.first_panel(name, scope)).and_then(|name| Some(templates?.part(&name)?.panel.clone()));
        self.range(&own.unwrap_or_default())
    }

    /// True when `n` is a dock with no part shown that hides when empty.
    fn dock_hidden(&self, n: &Node, scope: &Scope, outer: &[&HashMap<&'static str, Value>]) -> bool {
        n.dock.as_ref().is_some_and(|d| !d.empty_keep && self.dock_tree(d, scope, outer).is_none())
    }

    /// The parts of dock `d` to draw: the arrangement's (the template's
    /// defaults without one), less those whose `when` doesn't hold.
    fn dock_tree(&self, d: &DockNode, scope: &Scope, outer: &[&HashMap<&'static str, Value>]) -> Option<Shown> {
        let tree = match scope.arrangement.as_ref().and_then(|a| a.docks.get(&*d.name)) {
            Some(t) => t.as_ref()?,
            None => &d.info.defaults,
        };
        let shown = |part: &str| self.shown(part, scope, outer, 0);
        arrange::shown(tree, &shown)
    }

    /// What dock `d` shows of its tree: ids and resizes go by the stored tree's places.
    fn tree(&mut self, d: &DockNode, t: &Shown, lines: Lines, scope: &mut Scope, outer: &[&HashMap<&'static str, Value>]) -> AnyElement {
        let cx = self.cx;
        let templates = cx.try_global::<Templates>();
        // A panel group's lines are its own: none while it has no borders.
        let on = !arrange::is_group(&d.name) || scope.arrangement.as_ref().is_none_or(|a| a.bordered(&d.name));
        let (dir, path, sizes, items) = match t {
            Shown::Part(name) => {
                let body = self.part_body(name, scope, outer);
                let body = self.leaf(d, std::slice::from_ref(name), 0, body, scope);
                let own = self.edges(t, arrange::Dir::Row, on, scope).0;
                return self.cell(format!("{}:dock:{}:{name}", scope.id, d.name), lines, own, body);
            },
            Shown::Stack { path, parts, active } => {
                let body = self.stack(d, path, parts, *active, scope, outer);
                let own = self.edges(t, arrange::Dir::Row, on, scope).0;
                let at: Vec<String> = path.iter().map(usize::to_string).collect();
                return self.cell(format!("{}:dock:{}:{}:stack", scope.id, d.name, at.join(".")), lines, own, body);
            },
            Shown::Split { dir, path, sizes, items } => (dir, path, sizes, items),
        };
        let mut cells = vec![];
        // The trailing edge of the cell before.
        let mut prev = true;
        for (ix, child) in items {
            // A stack sizes as the part it shows.
            let part = match child {
                Shown::Part(name) => Some(name),
                Shown::Stack { parts, active, .. } => parts.get(*active),
                Shown::Split { .. } => None,
            };
            // A widget, or a group holding only widgets, is one line high.
            let widget = match child {
                Shown::Part(name) => {
                    let panels = scope.arrangement.as_ref().map_or_else(|| vec![name.clone()], |a| a.panels_in(name));
                    let widgets = templates.map(|t| t.widgets()).unwrap_or_default();
                    let all = !panels.is_empty() && panels.iter().all(|p| widgets.contains(&p.as_str()));
                    all.then(|| panels.first().and_then(|p| widgets.iter().find(|w| **w == p.as_str()).copied())).flatten()
                },
                _ => None,
            };
            // A panel group sizes as the first panel in it.
            let part = part.and_then(|name| self.first_panel(name, scope));
            let part = part.as_ref().and_then(|name| Some((name, templates?.part(name)?)));
            let range = self.extent(child, *dir, scope);
            let (fixed, size) = match sizes.get(*ix).copied().unwrap_or(Size::Auto) {
                Size::Px(v) => (true, Some(px(v))),
                Size::Auto | Size::Frac(_) => match part {
                    Some((name, p)) if d.info.defaults.has(name) => {
                        let fixed = p.panel.fixed.as_ref().is_some_and(|f| f.holds(&lookup(scope, outer)));
                        (fixed, p.panel.size.map(|l| l.to_pixels(self.rem)))
                    },
                    // A widget is one line high: in a column it keeps its own height.
                    Some(_)
                        if let Some(w) = widget
                            && *dir == arrange::Dir::Column =>
                    {
                        let h = style::el(w, self.cx).px("start_height");
                        (true, Some(if h > px(0.) { h } else { px(32.) }))
                    },
                    // A part from another dock takes the dock's size for newcomers, or flexes.
                    Some(_) => match d.part_size {
                        Some(l) => (true, Some(l.to_pixels(self.rem))),
                        None => (false, None),
                    },
                    None => (false, None),
                },
            };
            let body = self.tree(d, child, lines.of_cell(*dir, cells.len(), prev), scope, outer);
            prev = self.edges(child, *dir, on, scope).1;
            cells.push((range, fixed, size, body));
        }
        if self.locked() {
            return self.locked_tree(*dir, cells);
        }
        let at: Vec<String> = path.iter().map(usize::to_string).collect();
        let id = SharedString::from(format!("{}:dock:{}:{}", scope.id, d.name, at.join(".")));
        let mut group = match dir {
            arrange::Dir::Row => h_resizable(id),
            arrange::Dir::Column => v_resizable(id),
        };
        let fixed_by_kept: Vec<bool> = cells.iter().map(|c| c.1).collect();
        for (range, fixed, size, body) in cells {
            group = group.child(self.panel(range, fixed, size, false).child(clipped(body)));
        }
        group = group.with_handle_appearance(no_line());
        if let Some(on_change) = scope.on_change.clone() {
            let (dock, path, stored) = (d.name.clone(), path.clone(), sizes.clone());
            let kept: Vec<usize> = items.iter().map(|(i, _)| *i).collect();
            group = group.on_resize(move |state, window, cx| {
                let shown: Vec<f32> = state.read(cx).sizes().iter().map(|s| f32::from(*s)).collect();
                let shown = arrange::dragged_sizes(&shown, &fixed_by_kept);
                let sizes = arrange::merge_sizes(&stored, &kept, &shown);
                on_change(Change::Resize { dock: dock.clone(), path: path.clone(), sizes }, window, cx);
            });
        }
        group.into_any_element()
    }

    /// A dock's split while the layout is locked: the same parts in a plain
    /// row or column, with nothing to drag. Parts with a size keep it.
    fn locked_tree(&self, dir: arrange::Dir, cells: Vec<(Range<Pixels>, bool, Option<Pixels>, AnyElement)>) -> AnyElement {
        let row = dir == arrange::Dir::Row;
        let mut group = div().flex().size_full();
        group = if row { group.flex_row() } else { group.flex_col() };
        for (_, fixed, size, body) in cells {
            let mut cell = div().flex().relative().size_full().min_w_0().min_h_0().overflow_hidden();
            cell = match size.filter(|_| fixed) {
                Some(size) => cell.flex_none().flex_basis(size),
                None => cell.flex_1(),
            };
            group = group.child(cell.child(body));
        }
        group.into_any_element()
    }

    /// `body` in template `split.cell`, which draws the `lines` wanted on its
    /// left and top; `own` is whether `body` itself is bordered. Without
    /// lines wanted, `body` as it is.
    fn cell(&self, id: String, lines: Lines, own: bool, body: AnyElement) -> AnyElement {
        split_cell(id, lines.left, lines.top, own, body, self.cx)
    }

    /// Whether `t`, in a split along `dir`, has its (leading, trailing) edges
    /// bordered: a part unless it is a panel group without borders, all of
    /// it when `on` is false.
    fn edges(&self, t: &Shown, dir: arrange::Dir, on: bool, scope: &Scope) -> (bool, bool) {
        let bordered = |part: &str| on && scope.arrangement.as_ref().is_none_or(|a| a.bordered(part));
        match t {
            Shown::Part(name) => (bordered(name), bordered(name)),
            Shown::Stack { parts, active, .. } => {
                let b = parts.get(*active).is_none_or(|p| bordered(p));
                (b, b)
            },
            Shown::Split { dir: along, items, .. } => {
                let edges: Vec<(bool, bool)> = items.iter().map(|(_, c)| self.edges(c, dir, on, scope)).collect();
                // Along `dir` the first child is at the leading edge and the
                // last at the trailing one; across it, all of them are at both.
                if *along == dir {
                    (edges.first().is_none_or(|e| e.0), edges.last().is_none_or(|e| e.1))
                } else {
                    (edges.iter().all(|e| e.0), edges.iter().all(|e| e.1))
                }
            },
        }
    }

    /// The node's look: its element and style, with the states that hold;
    /// and the looks it takes under the pointer, by group (`""`: its own).
    fn look(&mut self, n: &Node, scope: &Scope, outer: &[&HashMap<&'static str, Value>]) -> (style::El, Vec<(SharedString, style::El)>) {
        self.moved = Moved::default();
        let get = lookup(scope, outer);
        let motion = n.motion.clone().zip(self.motion.clone());
        let key = motion.as_ref().map(|(_, mo)| {
            let base = super::play::key(self.win, &scope.id, &n.path, scope.index);
            match &n.key {
                // A box whose key changed is a new one; the old one is gone.
                Some(k) => {
                    let full = format!("{base}#{}", fill(k, &get));
                    mo.reg().rekey(&base, &full);
                    full
                },
                None => base,
            }
        });
        // A box with transitions or hover animations tracks the pointer itself, so
        // its `hover` states are conditions it can ease between.
        let tracked = motion.as_ref().is_some_and(|(m, _)| m.tracks_hover());
        let over = match (&motion, &key) {
            (Some((_, mo)), Some(k)) if tracked => mo.reg().hover(k),
            _ => false,
        };
        let plain_hover = |s: &super::State| tracked && s.hover.as_deref() == Some("");
        let holds = |c: &Option<Cond>| c.as_ref().is_none_or(|c| c.holds(&get));
        let filled = |holes: &super::Holes, m: &mut HashMap<&'static str, Val>| {
            for (prop, kind, var) in holes {
                if let Some(v) = get(var).and_then(|v| v.val(*kind)) {
                    m.insert(*prop, v);
                }
            }
        };
        let on: Vec<&super::State> =
            n.states.iter().filter(|s| (s.hover.is_none() || (plain_hover(s) && over)) && holds(&s.when)).collect();
        let inline = if on.is_empty() && n.holes.is_empty() {
            n.style.clone()
        } else {
            let mut m = (*n.style).clone();
            filled(&n.holes, &mut m);
            for s in on {
                m.extend(s.props.iter().map(|(k, v)| (*k, v.clone())));
                filled(&s.holes, &mut m);
            }
            Arc::new(m)
        };
        let inline = match (&motion, &key) {
            (Some((m, mo)), Some(key)) => {
                let base_el = style::el_with(n.element, n.style.clone(), self.cx);
                let mut target: HashMap<&'static str, Val> = (*inline).clone();
                // A property a state set goes back to what the box has without it.
                for s in &n.states {
                    for k in s.props.keys() {
                        if !target.contains_key(k)
                            && let Some(v) = base_el.val(k).or_else(|| unset(k))
                        {
                            target.insert(*k, v);
                        }
                    }
                }
                let play = |c: &Cond| c.holds(&|name: &str| if name == "hover" { Some(Value::Bool(over)) } else { get(name) });
                let base = |c: Chan| match c {
                    Chan::Prop(p) => target.get(p).cloned().or_else(|| base_el.val(p)).or_else(|| (p == "opacity").then_some(Val::Num(1.))),
                    Chan::Scale => Some(Val::Num(1.)),
                    Chan::Tx | Chan::Ty | Chan::Rotate => Some(Val::Num(0.)),
                };
                let frame = mo.reg().frame(key, m, mo.now(), mo.reduce, &target, &play, &base);
                for (c, v) in &frame.chans {
                    if let Chan::Prop(p) = c {
                        target.insert(p, v.clone());
                    }
                }
                self.moved = Moved {
                    xf: Transform::of(&frame.chans),
                    running: frame.running,
                    hover: tracked.then(|| (key.clone(), m.clone())),
                    click: (!m.click.is_empty()).then(|| (key.clone(), m.clone())),
                };
                Arc::new(target)
            },
            _ => inline,
        };
        // One look per hover group (gpui takes one): states that hold for
        // the same group merge, the later ones over the earlier.
        let mut merged: Vec<(SharedString, HashMap<&'static str, Val>)> = vec![];
        for st in n.states.iter().filter(|s| s.hover.is_some() && !plain_hover(s) && holds(&s.when)) {
            let group = st.hover.clone().unwrap_or_default();
            let at = match merged.iter().position(|(g, _)| *g == group) {
                Some(i) => i,
                None => {
                    merged.push((group, HashMap::new()));
                    merged.len() - 1
                },
            };
            let m = &mut merged[at].1;
            m.extend(st.props.iter().map(|(k, v)| (*k, v.clone())));
            filled(&st.holes, m);
        }
        let hovers = merged.into_iter().map(|(group, m)| (group, style::el_with("", Arc::new(m), self.cx))).collect();
        (style::el_with(n.element, inline, self.cx), hovers)
    }

    #[allow(clippy::too_many_arguments)]
    fn boxed(
        &mut self,
        n: &Node,
        look: &style::El,
        hovers: Vec<(SharedString, style::El)>,
        kids: Vec<AnyElement>,
        place: Option<[Option<AbsoluteLength>; 4]>,
        index: Option<usize>,
        drag: Option<DraggedPart>,
    ) -> AnyElement {
        let moved = std::mem::take(&mut self.moved);
        let xf = moved.xf;
        // A translation moves the box without moving what is around it.
        let shift = |l: Option<AbsoluteLength>, by: f32| l.map(|l| AbsoluteLength::from(px(f32::from(l.to_pixels(self.rem)) + by)));
        let place = place.map(|[t, r, b, l]| [shift(t, xf.ty), shift(r, -xf.tx), shift(b, -xf.ty), shift(l, xf.tx)]);
        let mut d = div().flex();
        d = match n.layout {
            Layout::Column => d.flex_col(),
            Layout::Row => d.flex_row(),
            Layout::Wrap => d.flex_row().flex_wrap(),
            // The children that don't fit wrap onto lines below the box's
            // height, out of sight.
            Layout::Fit => d.flex_row().flex_wrap().overflow_hidden(),
        };
        d = match n.align {
            Some(Align::Start) => d.items_start(),
            Some(Align::Center) => d.items_center(),
            Some(Align::End) => d.items_end(),
            Some(Align::Stretch) | None => d,
        };
        d = match n.justify {
            Some(Justify::Start) | None => d,
            Some(Justify::Center) => d.justify_center(),
            Some(Justify::End) => d.justify_end(),
            Some(Justify::Between) => d.justify_between(),
            Some(Justify::Around) => d.justify_around(),
        };
        if n.fill {
            d = d.size_full();
        }
        if let Some(g) = n.grow {
            let st = d.style();
            st.flex_grow = Some(g);
            st.flex_shrink = Some(1.);
            st.flex_basis = Some(relative(0.).into());
            d = d.min_w_0().min_h_0();
        }
        if let Some(s) = n.shrink {
            d.style().flex_shrink = Some(s);
        }
        d = match place {
            Some([t, r, b, l]) => {
                let st = d.style();
                st.position = Some(Position::Absolute);
                let len = |v: Option<AbsoluteLength>| v.map(|v| Length::Definite(v.into()));
                if let Some(v) = len(t) {
                    st.inset.top = Some(v);
                }
                if let Some(v) = len(r) {
                    st.inset.right = Some(v);
                }
                if let Some(v) = len(b) {
                    st.inset.bottom = Some(v);
                }
                if let Some(v) = len(l) {
                    st.inset.left = Some(v);
                }
                d
            },
            None => {
                let mut d = d.relative();
                if xf.tx != 0. || xf.ty != 0. {
                    let st = d.style();
                    st.inset.left = Some(Length::Definite(px(xf.tx).into()));
                    st.inset.top = Some(Length::Definite(px(xf.ty).into()));
                }
                d
            },
        };
        // A layer placed over the rest (a popover, a find bar, a menu)
        // keeps clicks from what is under it, as a window over another
        // does; a placed mark with no `z` (a dot, a fade) lets them by.
        if place.is_some() && n.z > 0 {
            d = d.occlude();
        }
        if n.clip || n.truncate {
            d = d.overflow_hidden();
        }
        if n.truncate {
            d = d.min_w_0().whitespace_nowrap().text_ellipsis();
        }
        if n.wrap {
            d = d.whitespace_normal();
        }
        if n.nowrap {
            // At least as wide as its text, even when it grows from nothing.
            d = d.whitespace_nowrap();
            d.style().min_size.width = Some(Length::Auto);
        }
        d = look.apply(d);
        // Scaling a box resizes it around its middle, when it has a size of its own.
        if (xf.scale - 1.).abs() > 1e-3
            && let (Some(w), Some(h)) = (look.px_opt("width"), look.px_opt("height"))
        {
            let (grow_w, grow_h) = (w * (xf.scale - 1.), h * (xf.scale - 1.));
            let st = d.style();
            st.size.width = Some(Length::Definite((w + grow_w).into()));
            st.size.height = Some(Length::Definite((h + grow_h).into()));
            st.margin.left = Some(Length::Definite((-grow_w / 2.).into()));
            st.margin.right = Some(Length::Definite((-grow_w / 2.).into()));
            st.margin.top = Some(Length::Definite((-grow_h / 2.).into()));
            st.margin.bottom = Some(Length::Definite((-grow_h / 2.).into()));
        }
        if let Some(g) = &n.group {
            d = d.group(g.clone());
        }
        for (group, h) in hovers {
            d = if group.is_empty() { d.hover(move |s| h.apply(s)) } else { d.group_hover(group, move |s| h.apply(s)) };
        }
        let mut under = None;
        if n.border_under {
            // The box keeps its border's room; the layer under its children draws it.
            let st = d.style();
            let widths = st.border_widths.clone();
            let color = st.border_color.replace(hsla(0., 0., 0., 0.));
            let radii = st.corner_radii.clone();
            // Out to the box's edge: an absolute child starts inside the border.
            let mut b = div().absolute();
            let bs = b.style();
            let out = |w: Option<AbsoluteLength>| Some(Length::Definite((-w.map_or(px(0.), |w| w.to_pixels(self.rem))).into()));
            bs.inset.top = out(widths.top);
            bs.inset.right = out(widths.right);
            bs.inset.bottom = out(widths.bottom);
            bs.inset.left = out(widths.left);
            bs.border_widths = widths;
            bs.border_color = color;
            bs.corner_radii = radii;
            under = Some(b);
        }
        let kids: Vec<AnyElement> = if n.layout == Layout::Fit {
            // Each as tall as the box, so a wrapped line starts right below
            // it; one alone on the line shrinks to the box, so it can fit
            // what it holds (a `fit` box in it hides the rest).
            kids.into_iter().map(|k| div().h_full().min_w_0().flex().items_center().child(k).into_any_element()).collect()
        } else {
            kids
        };
        let mut kids = kids;
        if let Some(motion) = &self.motion {
            if moved.running {
                kids.push(super::play::frame_request());
            }
            if let Some((key, m)) = moved.hover {
                kids.push(super::play::hover_probe(key, m, motion.clone()));
            }
        }
        let mut d = d.children(look.backdrop()).children(under).children(kids);
        if let (Some((key, m)), Some(motion)) = (moved.click, &self.motion) {
            let motion = motion.clone();
            d = d.on_mouse_down(MouseButton::Left, move |_, window, _| {
                for a in &m.click {
                    motion.reg().trigger(&key, a);
                }
                window.refresh();
            });
        }
        let e = match (drag, &n.frame) {
            // gpui doesn't say what is dragged: the drag's start keeps it for the docks.
            (Some(p), _) => {
                let mut d = d.id(ElementId::Name(format!("handle:{}", p.part).into()));
                // gpui's drags stay in their window: one in a window of its own doesn't drag.
                if !p.popped {
                    d = d.on_drag(p.clone(), crate::dock::start_drag);
                }
                let floats = self.cx.try_global::<Floats>();
                let grounded = floats.is_some_and(|f| f.grounded.contains(p.part.as_ref()));
                let windowless = floats.is_some_and(|f| f.windowless.contains(p.part.as_ref()));
                if p.kind == "pane" || (grounded && windowless && !p.floating && !p.popped) {
                    d.into_any_element()
                } else {
                    d.context_menu(move |menu, window, cx| part_menu(&p, menu, window, cx)).into_any_element()
                }
            },
            (None, Some(f)) => (self.frames)(f, index, Framed::Box(d)),
            (None, None) => d.into_any_element(),
        };
        if n.overlay { deferred(e).with_priority(n.z.max(0) as usize).into_any_element() } else { e }
    }
}

/// Grips on the sides and corners of floating part `part`, `g` wide, that resize it.
fn grips(part: &str, g: Pixels, id: &str) -> Vec<Stateful<Div>> {
    let side = |left, right, top, bottom| arrange::Sides { left, right, top, bottom };
    let all = [
        (side(true, false, false, false), CursorStyle::ResizeLeftRight),
        (side(false, true, false, false), CursorStyle::ResizeLeftRight),
        (side(false, false, true, false), CursorStyle::ResizeUpDown),
        (side(false, false, false, true), CursorStyle::ResizeUpDown),
        (side(true, false, true, false), CursorStyle::ResizeUpLeftDownRight),
        (side(false, true, false, true), CursorStyle::ResizeUpLeftDownRight),
        (side(false, true, true, false), CursorStyle::ResizeUpRightDownLeft),
        (side(true, false, false, true), CursorStyle::ResizeUpRightDownLeft),
    ];
    all.into_iter()
        .enumerate()
        .map(|(i, (sides, cursor))| {
            let mut d = div().absolute().cursor(cursor);
            d = if sides.left {
                d.left_0().w(g)
            } else if sides.right {
                d.right_0().w(g)
            } else {
                d.left(g).right(g)
            };
            d = if sides.top {
                d.top_0().h(g)
            } else if sides.bottom {
                d.bottom_0().h(g)
            } else {
                d.top(g).bottom(g)
            };
            let r = FloatResize { part: part.to_owned().into(), sides };
            d.id(ElementId::Name(format!("{id}:float_grip:{part}:{i}").into())).on_drag(r, crate::dock::start_resize)
        })
        .collect()
}

/// A part's handle's right-click menu (`menu.part`): Float, Move to New
/// Window, or Dock when it floats or is in a window of its own.
fn part_menu(p: &DraggedPart, popup: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let part = p.part.clone();
    let items: MenuItems = Rc::new(move |name, _| {
        let action: Box<dyn Action> = match name {
            "float" => Box::new(crate::dock::FloatPart(part.clone())),
            "window" => Box::new(crate::dock::PopOutPart(part.clone())),
            "dock" => Box::new(crate::dock::DockPart(part.clone())),
            _ => return None,
        };
        let h: MenuHandler = Rc::new(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx));
        Some(h)
    });
    let floats = cx.try_global::<Floats>();
    let can_float = !floats.is_some_and(|f| f.grounded.contains(p.part.as_ref()));
    let can_window = !floats.is_some_and(|f| f.windowless.contains(p.part.as_ref()));
    let centered = floats.is_some_and(|f| f.centered.contains(p.part.as_ref()));
    let scope = Scope::new(format!("part-menu:{}", p.part))
        .var("floating", p.floating)
        .var("popped", p.popped)
        .var("centered", centered)
        .var("can_float", can_float)
        .var("can_window", can_window)
        .var("part", p.part.clone());
    menu("menu.part", scope, popup, items, window, cx)
}

/// Where positioned node `n` sits, its `"{name}"` edges read from `get`.
pub(super) fn place(n: &Node, get: &dyn Fn(&str) -> Option<Value>) -> Option<[Option<AbsoluteLength>; 4]> {
    let edges = n.position.as_ref()?;
    Some(edges.clone().map(|e| match e? {
        Edge::Len(l) => Some(l),
        Edge::Var(v) => get(&v).map(|v| px(v.num() as f32).into()),
    }))
}

fn px_(v: f32) -> Pixels {
    px(v)
}

impl Node {
    /// An icon with nothing a box would do: drawn as the icon alone.
    fn is_bare_icon(&self) -> bool {
        !self.fill
            && self.grow.is_none()
            && self.shrink.is_none()
            && self.position.is_none()
            && !self.overlay
            && !self.clip
            && self.frame.is_none()
            && self.group.is_none()
            && self.motion.is_none()
            && self.states.iter().all(|s| s.hover.is_none())
    }

    /// A slot with nothing of its own: drawn as the code gives it.
    pub(super) fn is_bare(&self) -> bool {
        self.element.is_empty()
            && self.style.is_empty()
            && self.states.is_empty()
            && self.holes.is_empty()
            && self.group.is_none()
            && !self.fill
            && self.grow.is_none()
            && self.shrink.is_none()
            && self.position.is_none()
            && !self.overlay
            && !self.truncate
            && !self.nowrap
            && !self.wrap
            && !self.clip
            && self.motion.is_none()
            && self.frame.is_none()
            && self.align.is_none()
            && self.justify.is_none()
    }
}

/// How often a spinning ring redraws. Each redraw lays out and paints the
/// whole window, so at the display's own rate one small ring can hold a whole
/// core for as long as an agent works.
const RING_FPS: f32 = 30.;

/// A ring `full` percent full, as [`super::Spec::ring`] says, in the box
/// it is drawn in; one that spins turns smoothly, every ring in step.
fn ring(id: ElementId, full: Option<f32>, look: &style::El) -> AnyElement {
    let (arc, track) = (look.color("text"), look.color("track"));
    let width = look.px("stroke_width").max(px(1.));
    let spin = look.num("spin");
    if spin <= 0. {
        return ring_at(0., full, arc, track, width).into_any_element();
    }
    div()
        .size_full()
        .with_animation(
            id,
            Animation::new(std::time::Duration::from_secs_f32(spin)).repeat_synced().with_max_fps(RING_FPS),
            move |d, turn| d.child(ring_at(turn, full, arc, track, width)),
        )
        .into_any_element()
}

/// A ring `full` percent full, turned `turn` turns.
fn ring_at(turn: f32, full: Option<f32>, arc: Hsla, track: Hsla, width: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            use lyon_tessellation::{LineCap, StrokeOptions};
            let size = bounds.size.width.min(bounds.size.height);
            let r = (size - width) / 2.;
            let c = bounds.center();
            // Clockwise from the top, `turn` turns on.
            let at = |t: f32| {
                let a = (t + turn) * std::f32::consts::TAU;
                point(c.x + r * a.sin(), c.y - r * a.cos())
            };
            let points = |from: f32, to: f32| -> Vec<Point<Pixels>> {
                let n = ((to - from) * 64.).ceil().max(2.) as usize;
                (0..=n).map(|i| at(from + (to - from) * i as f32 / n as f32)).collect()
            };
            let mut stroke = |pts: &[Point<Pixels>], closed: bool, dash: bool, color: Hsla| {
                let opts = StrokeOptions::default().with_line_width(f32::from(width)).with_line_cap(LineCap::Round);
                let mut pb = PathBuilder::stroke(width).with_style(PathStyle::Stroke(opts));
                if dash {
                    // Twelve dashes around.
                    let step = r * std::f32::consts::TAU / 24.;
                    pb = pb.dash_array(&[step * 0.9, step * 1.1]);
                }
                pb.add_polygon(pts, closed);
                if let Ok(path) = pb.build() {
                    window.paint_path(path, color);
                }
            };
            let whole = points(0., 1.);
            match full.map(|f| (f / 100.).clamp(0., 1.)) {
                None => stroke(&whole, true, true, track),
                Some(f) => {
                    stroke(&whole, true, false, track);
                    if f >= 1. {
                        stroke(&whole, true, false, arc);
                    } else if f > 0. {
                        stroke(&points(0., f), false, false, arc);
                    }
                },
            }
        },
    )
    .size_full()
}

/// `body` cut to its panel: a panel can be dragged down to nothing, and
/// what doesn't fit must not spill onto its neighbors.
/// How long a dock takes to open, and to close.
const DOCK_OPEN: f32 = 0.22;
const DOCK_CLOSE: f32 = 0.16;
/// A frame or two more at the end size, then the split draws it as usual.
const DOCK_SETTLE: f32 = 0.03;

thread_local! {
    /// Each dock's last shown state, and when it changed.
    static DOCKS: std::cell::RefCell<HashMap<String, (bool, std::time::Instant)>> = Default::default();
}

/// How far dock `key` is open (0 to 1) while it opens or closes; None when
/// it rests (and when it shows for the first time, or with `reduce`).
fn dock_slide(key: String, shown: bool, reduce: bool) -> Option<f32> {
    let now = std::time::Instant::now();
    let since = DOCKS.with_borrow_mut(|m| match m.get_mut(&key) {
        Some((was, at)) if *was != shown => {
            *was = shown;
            *at = now;
            Some(0.)
        },
        Some((_, at)) => Some(now.duration_since(*at).as_secs_f32()),
        None => {
            m.insert(key, (shown, now - std::time::Duration::from_secs(1)));
            None
        },
    })?;
    let length = if shown { DOCK_OPEN } else { DOCK_CLOSE };
    if reduce || since >= length + DOCK_SETTLE {
        return None;
    }
    let t = (since / length).min(1.);
    // Ease out: fast at first, settling into place.
    let eased = 1. - (1. - t).powi(3);
    Some(if shown { eased } else { 1. - eased })
}

pub fn clipped(body: AnyElement) -> AnyElement {
    div().flex().size_full().min_w_0().min_h_0().overflow_hidden().child(body).into_any_element()
}

/// `body` in template `split.cell`, which draws a line on its left and on
/// its top where one is wanted: `left` and `top` say whether the cell across
/// that line is bordered (None: no line there), `own` whether `body` is.
/// Without lines wanted, `body` as it is.
pub fn split_cell(id: String, left: Option<bool>, top: Option<bool>, own: bool, body: AnyElement, cx: &App) -> AnyElement {
    if left.is_none() && top.is_none() {
        return body;
    }
    let scope = Scope::new(id)
        .var("left", left.is_some())
        .var("top", top.is_some())
        .var("left_border", left.unwrap_or(false))
        .var("top_border", top.unwrap_or(false))
        .var("border", own)
        .slot("content", body);
    render("split.cell", scope, &mut |_, _, f| f.into_any_element(), cx)
}

/// A split's dividers without their line (template `split.cell` draws the
/// lines): only the design system's pill, which grows as the pointer takes
/// the divider.
pub fn no_line() -> gpui_kit::base::ResizeHandleRenderer {
    use gpui_kit::base::{ResizeHandleState, Transition, transition};
    use gpui_kit::component::ActiveTheme as _;
    const THICKNESS: Pixels = px(3.);
    Rc::new(|handle, window, cx| {
        let (length, opacity) = match handle.state() {
            ResizeHandleState::Idle => (px(0.), 0.),
            ResizeHandleState::Hovered => (px(20.), 0.35),
            ResizeHandleState::Pressed => (px(28.), 0.6),
            ResizeHandleState::Dragging => (px(44.), 0.9),
        };
        let motion = cx.theme().motion_tokens();
        let policy = Transition::new(motion.duration_fast).easing(motion.easing_move.clone());
        let length = transition("split-divider-length", length, policy.clone(), window, cx);
        let opacity = transition("split-divider-opacity", opacity, policy, window, cx);
        let horizontal = handle.axis() == Axis::Horizontal;
        // Where the line was: the pill straddles it.
        let mut line = div().flex_none().flex();
        line = if horizontal { line.w(px(1.)).h_full().items_center() } else { line.h(px(1.)).w_full().items_start().justify_center() };
        if length > px(0.5) {
            let pill = div().flex_none().rounded(cx.theme().radius_full()).bg(cx.theme().muted_foreground).opacity(opacity);
            let pill = if horizontal {
                pill.w(THICKNESS).h(length).ml((THICKNESS - px(1.)) * -0.5)
            } else {
                pill.h(THICKNESS).w(length).mt((THICKNESS - px(1.)) * -0.5)
            };
            line = line.child(pill);
        }
        Some(line.into_any_element())
    })
}
