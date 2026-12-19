//! Templates: the window's parts as trees of boxes, so a theme can
//! rearrange them (`templates`), not just restyle them.
//!
//! A template is a node; a node is a box with children, a piece the code
//! provides (`slot`: a terminal, the explorer, a tab bar), text with values
//! put in (`"{title}"`), a list the code provides drawn once per entry
//! (`each` + `item`), or another template (`use`). Boxes take an element's
//! properties (`element`) and their own (`style`, the same values as
//! `elements` in a theme), lay out their children (`layout`, `align`,
//! `justify`, `grow`, `fill`), sit over their parent (`position`, `z`,
//! `overlay`), show only when a condition holds (`when`), change while one
//! does (`states`), or split into panels the user resizes (`split`).
//!
//! The code still owns behavior: what a click or a drag does, focus,
//! scrolling. It attaches that to boxes by name (`frame`) and fills the
//! slots; what a template doesn't use is simply not drawn.
//!
//! The built-in templates (`templates.json`) draw Tern as it looks out of the
//! box; one given in a theme replaces the one of that name.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use gpui_kit::*;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::arrange::{Arrangement, Dir, DockInfo, Size, Tree};
use crate::dock::OnChange;
use crate::style::{self, Props, Val};

mod actor;
mod css;
mod draw;
mod html;
mod markup;
mod menu;
mod motion;
mod motion_spec;
mod picture;
mod play;
mod shared;
mod unmarkup;
mod web;

pub use actor::ActorSpec;
pub use css::Media;
pub use markup::{Markup, Source as MarkupSource, compile as compile_markup};
pub use motion::RawAnimations;
pub use play::set_motion;
pub use web::{rgba, val_json};

pub use draw::{Framed, Frames, MenuHandler, MenuItems, clipped, menu, no_line, on_event, render, render_part, render_plain, split_cell};
#[allow(unused_imports)] // `Frames` is named by `render`'s callers only through inference.
pub use shared::{check_docks, dock_values, forget_docks, publish as publish_shared, set_texts, text};

/// The built-in templates.
const BUILTIN: &str = include_str!("../templates.json");
/// The keyframe sets the built-in templates run; a theme's of the same name
/// replaces one.
const BUILTIN_ANIMATIONS: &str = include_str!("../animations.json");

/// A node as written.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Spec {
    /// A piece the code provides here (see `reference/templates.md` for each
    /// template's slots).
    pub slot: Option<String>,
    /// Text; `{name}` puts in the template's value of that name.
    pub text: Option<String>,
    /// Another template, drawn here. This node's `when`, `position`, `z`,
    /// `grow`, `fill` and panel settings go over its own.
    #[serde(rename = "use")]
    pub use_: Option<String>,
    /// A list the code provides: `item` is drawn once for each entry, with
    /// the entry's values and slots (and `index`, its place); `children`
    /// come after the entries.
    pub each: Option<String>,
    pub item: Option<Box<Spec>>,
    /// An icon by name (`"plus"`, `"columns-2"`: the bundled Lucide names),
    /// or `"{name}"` for one the code gives. On a `button`: its icon.
    pub icon: Option<String>,
    /// A picture: a PNG, SVG or GIF (an animated GIF plays by itself), by path
    /// relative to the config folder (or absolute, or `~/…`). Give the box a
    /// `width` and `height` in its `style`; the picture is fitted in it.
    pub image: Option<String>,
    /// An actor from `actors`, moving over this box's parent (its stage).
    /// Hidden while `ui.decorations` is false.
    pub actor: Option<String>,
    /// Runs keyframes from `animations` on this box: a name and timing, as
    /// the shorthand `"pulse 1.2s infinite ease-in-out"` or an object
    /// (`name`, `duration`, `delay`, `iteration`, `direction`, `easing`,
    /// `fill`, `play`), or a list of them.
    #[schemars(with = "Option<serde_json::Value>")]
    pub animation: Option<serde_json::Value>,
    /// Properties that ease to their new value when a state starts or stops
    /// holding or a `"{name}"` changes: `"background 0.15s ease-out, opacity
    /// 0.2s"`, `"all 0.2s"`, or objects (`property`, `duration`, `delay`,
    /// `easing`).
    #[schemars(with = "Option<serde_json::Value>")]
    pub transition: Option<serde_json::Value>,
    /// Runs a keyframe set once on an event (`appear`, `click`, `hover`):
    /// `{"click": "pop 0.3s"}`; a value is an `animation`'s. On `appear`, its
    /// `play` says whether it runs as the box first shows.
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    pub on: BTreeMap<String, serde_json::Value>,
    /// A ring `"{name}"` percent full (0 to 100): an arc clockwise from the
    /// top over its track, which is dashed while the value is empty. Its
    /// `text` colors the arc, `track` the track, `stroke_width` both;
    /// `spin` turns it once every that many seconds (0 keeps it still). Size
    /// it with `width` and `height`.
    pub ring: Option<String>,
    /// A button; the code attaches what it does by this name, as for `frame`.
    /// It takes `icon`, `label`, `tooltip`, `hint`, `variant`, `size`,
    /// `selected`, `disabled` and `loading`.
    pub button: Option<String>,
    /// A switch; the code attaches what turning it does by this name, as
    /// for `button`. It takes `selected` (on), `disabled` and `tooltip`.
    pub switch: Option<String>,
    /// A checkbox with its `label` beside it; the code attaches what ticking
    /// it does by this name, as for `button`. It takes `label`, `selected`
    /// (ticked), `disabled` and `tooltip`.
    pub checkbox: Option<String>,
    /// A button's text; `{name}` puts in a value. In a menu, on a box with
    /// `children`: the submenu's name.
    pub label: Option<String>,
    /// An action by name (`"file_tree::NewFile"`, see `reference/actions.md`):
    /// a menu item that dispatches it and shows its key, or on a `button`
    /// what clicking it does.
    pub action: Option<String>,
    /// On a `button`: the menu template it opens under it when clicked,
    /// `menu.<name>`, its entries doing their `action`s.
    pub menu: Option<String>,
    /// In a menu: a line between entries.
    pub separator: bool,
    /// What a button says under the pointer; `{name}` puts in a value.
    pub tooltip: Option<String>,
    /// A button's key, drawn small and faint after its label (`"↵"`,
    /// `"Esc"`); `{name}` puts in a value, and an empty one draws nothing.
    pub hint: Option<String>,
    /// A button's look: `ghost` (the default), `primary`, `secondary`,
    /// `danger`, `outline` or `text`.
    pub variant: Option<String>,
    /// A button drawn as on: `true`, `false` or a condition.
    #[schemars(with = "Option<serde_json::Value>")]
    pub selected: Option<serde_json::Value>,
    /// A button that can't be clicked: `true`, `false` or a condition.
    #[schemars(with = "Option<serde_json::Value>")]
    pub disabled: Option<serde_json::Value>,
    /// A button that shows a spinner for its icon: `true`, `false` or a
    /// condition.
    #[schemars(with = "Option<serde_json::Value>")]
    pub loading: Option<serde_json::Value>,
    /// Names this box for `"hover:<group>"` states of the boxes in it.
    pub group: Option<String>,
    /// A name the code attaches behavior to (clicks, drags, focus).
    pub frame: Option<String>,
    /// The element whose properties this box takes (see `reference/elements.md`).
    /// On a `use` site: the element the used template's root takes, and the
    /// one `$element` names in it (`"$element"`, `"$element.count_gap"`).
    pub element: Option<String>,
    /// Properties of the box, over its element's: any of an element's box
    /// properties (`padding`, `background`, `border_width`, …). `"{name}"`
    /// takes a value the code gives (a tab group's color).
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    pub style: BTreeMap<String, serde_json::Value>,
    /// Properties over `style` while a condition holds:
    /// `{"focused": {"border": "$accent"}}`. `hover` holds under the pointer,
    /// `hover:<group>` while the box named `group` is (`"hover && !selected"`).
    /// `"element": "x"` among them takes element x's properties (`{"active":
    /// {"element": "pane_tab_bar.tab_active"}}`).
    #[schemars(with = "BTreeMap<String, BTreeMap<String, serde_json::Value>>")]
    pub states: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    /// How the children line up: `column` (the default), `row`, `wrap`
    /// (a row that wraps), or `fit` (a row of the children that fit whole:
    /// from the end, those that don't are hidden; give the box a `height`).
    pub layout: Option<String>,
    /// Across the layout: `start`, `center`, `end`, `stretch` (the default).
    pub align: Option<String>,
    /// Along the layout: `start` (the default), `center`, `end`, `between`, `around`.
    pub justify: Option<String>,
    /// Takes its parent's whole size.
    pub fill: bool,
    /// Its share of the space its parent has left along its layout.
    pub grow: Option<f32>,
    /// `0` keeps it from getting smaller than its content.
    pub shrink: Option<f32>,
    /// Placed over its parent at these edges (sizes), out of the layout.
    pub position: Option<Edges>,
    /// Paint order among its siblings: higher is on top.
    pub z: i32,
    /// Painted over everything else in the window.
    pub overlay: bool,
    /// Shown only while this holds: `focused`, `!vertical`, `tabs > 1`,
    /// `a && b`, `a || b`.
    pub when: Option<String>,
    /// One line, cut with an ellipsis when it doesn't fit.
    pub truncate: bool,
    /// Its `text` has a light sweeping over it while this holds (a
    /// condition as `when` takes): something is running.
    pub shimmer: Option<String>,
    /// What the box is, for its motion: `"{name}"`. When what it says
    /// changes, the box is a new one: its `appear` runs again (React's
    /// `key`, a pulse replayed per change).
    pub key: Option<String>,
    /// One line that is never cut: its text spills over (or widens a list
    /// that scrolls sideways) rather than wraps.
    pub nowrap: bool,
    /// Text wraps at the box's width, even where a box around it keeps
    /// it on one line (a dialog's message).
    pub wrap: bool,
    /// Its `text` can be selected with the mouse and copied, and its links
    /// open with ⌘-click, as in a terminal (see [`crate::link_text`]).
    /// Relative paths are looked up in the scope's `link_root`.
    pub select: bool,
    /// Hides what spills out of it.
    pub clip: bool,
    /// Paints its border under its children, so a child can sit on it (a
    /// box normally paints its border over them).
    pub border_under: bool,
    /// Its children are panels the user resizes, side by side (`row`) or
    /// one above another (`column`).
    pub split: Option<String>,
    /// As a split's panel: its starting size. On a `button`: `xsmall`,
    /// `small`, `medium` or `large`.
    #[schemars(with = "Option<serde_json::Value>")]
    pub size: Option<serde_json::Value>,
    /// As a split's panel: how small and how large it may get.
    #[schemars(with = "Option<serde_json::Value>")]
    pub min: Option<serde_json::Value>,
    #[schemars(with = "Option<serde_json::Value>")]
    pub max: Option<serde_json::Value>,
    /// As a split's panel: keeps its size when the split grows (`true`, or
    /// a condition).
    #[schemars(with = "Option<serde_json::Value>")]
    pub fixed: Option<serde_json::Value>,
    /// A piece the user may move between docks; the code fills it like a slot
    /// of the same name (`explorer`, `scratches`, `changes`).
    pub part: Option<String>,
    /// What a dock matches a part on (default `panel`).
    pub kind: Option<String>,
    /// As a part: a widget, a small part (one line high) the widget manager
    /// lists, put away and placed in any panel group; it never stacks as a tab.
    pub widget: bool,
    /// This box holds parts, named so a layout can refer to it; its children
    /// are its default parts, and only parts. It needs a `split` and a `strip`.
    /// The dock named `center` holds the panes instead: it draws the code's
    /// `center` slot and has no children, `split` or `strip`.
    pub dock: Option<String>,
    /// The part names or kinds a dock takes.
    pub accepts: Vec<String>,
    /// Where a part may be dropped in a dock: `before` and `after` (next to
    /// a part along the dock), `edges` (on a part's side, splitting it) and
    /// `stack` (onto a part, as tabs in one area).
    pub zones: Vec<String>,
    /// What a dock does when it has no parts: `hide` (the default) or `keep`.
    pub empty: Option<String>,
    /// `left` or `right`: the tool strip whose buttons show this dock's parts
    /// (a dock needs one).
    pub strip: Option<String>,
    /// Dragging this box drags the part it is drawn for.
    pub handle: bool,
    /// Whether the box can be dragged: `true`, `false` or a condition
    /// (default `true`).
    #[schemars(with = "Option<serde_json::Value>")]
    pub drag: Option<serde_json::Value>,
    /// Whether a part may float over the docks: `true`, `false` or a
    /// condition (default `true`).
    #[schemars(with = "Option<serde_json::Value>")]
    pub float: Option<serde_json::Value>,
    /// Whether a part may move to a window of its own: `true`, `false` or a
    /// condition (default `true`). GUI only.
    #[schemars(with = "Option<serde_json::Value>")]
    pub window: Option<serde_json::Value>,
    /// Whether a part takes other parts dropped onto it, stacked with it as
    /// tabs: `true`, `false` or a condition (default `true`).
    #[schemars(with = "Option<serde_json::Value>")]
    pub attach: Option<serde_json::Value>,
    /// A dock whose panels are always in panel groups: each the template
    /// places in it, or the user drops in it, gets a group of its own.
    pub grouped: bool,
    /// A dock whose panels are one row of tabs (templates `right_panel` and,
    /// without one, `right_panel.empty`).
    pub tabbed: bool,
    /// The size a part gets when it arrives in this dock from elsewhere.
    #[schemars(with = "Option<serde_json::Value>")]
    pub part_size: Option<serde_json::Value>,
    pub children: Vec<Spec>,
}

/// Where a positioned node sits: distances from its parent's edges.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Edges {
    #[schemars(with = "Option<serde_json::Value>")]
    pub top: Option<serde_json::Value>,
    #[schemars(with = "Option<serde_json::Value>")]
    pub right: Option<serde_json::Value>,
    #[schemars(with = "Option<serde_json::Value>")]
    pub bottom: Option<serde_json::Value>,
    #[schemars(with = "Option<serde_json::Value>")]
    pub left: Option<serde_json::Value>,
}

/// The built-in templates, by name.
pub fn builtin() -> BTreeMap<String, Spec> {
    serde_json::from_str(BUILTIN).expect("built-in templates")
}

/// The built-in templates as written, for the reference folder.
pub fn builtin_text() -> &'static str {
    BUILTIN
}

/// The built-in keyframe sets (`animations.json`).
pub fn builtin_animations() -> RawAnimations {
    serde_json::from_str(BUILTIN_ANIMATIONS).expect("built-in animations")
}

/// The built-in templates as HTML and the CSS that styles them, for the
/// reference folder: a starting point to copy.
pub fn builtin_markup() -> (String, String) {
    let all: serde_json::Map<String, serde_json::Value> = serde_json::from_str(BUILTIN).expect("built-in templates");
    unmarkup::render(&all).expect("built-in templates as HTML")
}

/// A value a template reads: in text, in conditions.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Num(f64),
    Text(SharedString),
    /// For a `"{name}"` color in a style.
    Color(Hsla),
}

impl Value {
    fn truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.,
            Value::Text(t) => !t.is_empty(),
            Value::Color(c) => c.a > 0.,
        }
    }

    fn num(&self) -> f64 {
        match self {
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::Num(n) => *n,
            Value::Text(t) => t.parse().unwrap_or(0.),
            Value::Color(_) => 0.,
        }
    }

    fn text(&self) -> SharedString {
        match self {
            Value::Bool(b) => b.to_string().into(),
            Value::Num(n) => n.to_string().into(),
            Value::Text(t) => t.clone(),
            Value::Color(_) => SharedString::default(),
        }
    }

    /// As a property of `kind`, when it can be one.
    fn val(&self, kind: style::Kind) -> Option<Val> {
        match (kind, self) {
            (style::Kind::Color, Value::Color(c)) => Some(Val::Color(*c)),
            (style::Kind::Len, Value::Num(n)) => Some(Val::Len(px(*n as f32).into())),
            (style::Kind::Num, v @ (Value::Num(_) | Value::Bool(_))) => Some(Val::Num(v.num() as f32)),
            (style::Kind::Text, Value::Text(t)) => Some(Val::Text(t.clone())),
            _ => None,
        }
    }
}

impl From<Hsla> for Value {
    fn from(c: Hsla) -> Self {
        Value::Color(c)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<usize> for Value {
    fn from(n: usize) -> Self {
        Value::Num(n as f64)
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Self {
        Value::Num(n)
    }
}

impl From<String> for Value {
    fn from(t: String) -> Self {
        Value::Text(t.into())
    }
}

impl From<&str> for Value {
    fn from(t: &str) -> Self {
        Value::Text(t.to_owned().into())
    }
}

impl From<SharedString> for Value {
    fn from(t: SharedString) -> Self {
        Value::Text(t)
    }
}

/// What the code gives a template to draw: values, slots, lists.
#[derive(Default)]
pub struct Scope {
    /// Makes the ids of resizable splits unique to this drawing (a pane's).
    id: SharedString,
    vars: HashMap<&'static str, Value>,
    slots: HashMap<&'static str, AnyElement>,
    lists: HashMap<&'static str, Vec<Scope>>,
    /// The entry's place in its list.
    index: Option<usize>,
    /// Where the parts sit, and who hears of changes to it; docks draw their
    /// default parts without it.
    arrangement: Option<Arc<Arrangement>>,
    on_change: Option<OnChange>,
    /// What has the keys in a tabbed dock without a tab (its list of panels).
    launcher: Option<FocusHandle>,
}

impl Scope {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Scope { id: id.into(), ..Default::default() }
    }

    pub fn var(mut self, name: &'static str, v: impl Into<Value>) -> Self {
        self.vars.insert(name, v.into());
        self
    }

    /// A copy of its values, without its slots and lists.
    pub fn values(&self, id: impl Into<SharedString>) -> Self {
        Scope { id: id.into(), vars: self.vars.clone(), ..Default::default() }
    }

    /// Value `name` as text, when it was given.
    pub fn text_var(&self, name: &str) -> Option<SharedString> {
        self.vars.get(name).map(Value::text)
    }

    pub fn slot(mut self, name: &'static str, e: impl IntoElement) -> Self {
        self.slots.insert(name, e.into_any_element());
        self
    }

    pub fn slot_opt(self, name: &'static str, e: Option<impl IntoElement>) -> Self {
        match e {
            Some(e) => self.slot(name, e),
            None => self,
        }
    }

    /// Take slot `name` out, for another template.
    pub fn take_slot(&mut self, name: &str) -> Option<AnyElement> {
        self.slots.remove(name)
    }

    /// Where the keys of a tabbed dock's list of panels go.
    pub fn launcher(mut self, focus: FocusHandle) -> Self {
        self.launcher = Some(focus);
        self
    }

    /// The arrangement the docks draw, and where their changes go.
    pub fn docks(mut self, arrangement: Arc<Arrangement>, on_change: OnChange) -> Self {
        self.arrangement = Some(arrangement);
        self.on_change = Some(on_change);
        self
    }

    /// This entry's place, for a list given with [`Self::numbered`]: what
    /// the code hears as a frame's index (and `index` in conditions).
    pub fn at(mut self, index: usize) -> Self {
        self.index = Some(index);
        self
    }

    /// List `name`'s entries as they are numbered ([`Self::at`]), not by
    /// their place in it: lists nested in one another's entries can then
    /// number theirs all in one run, which the code tells apart.
    pub fn numbered(mut self, name: &'static str, items: Vec<Scope>) -> Self {
        self.lists.insert(name, items);
        self
    }

    /// Value `var` of each entry of list `name`, as text.
    #[cfg(test)]
    pub fn list_texts(&self, name: &str, var: &str) -> Vec<String> {
        self.lists.get(name).map(|l| l.iter().filter_map(|s| s.text_var(var)).map(|t| t.to_string()).collect()).unwrap_or_default()
    }

    /// The values a chat row's template reads, from the transcript (see
    /// [`tern_chat::timeline::Look::row`]); a list's entries numbered.
    pub fn vars(self, vars: tern_chat::timeline::Vars) -> Self {
        self.vars_each(vars, &mut |_, _, item| item)
    }

    /// [`Self::vars`], each list entry passed through `each` (with its
    /// list's name and its place) for what the code adds to it: slots,
    /// lists of its own.
    pub fn vars_each(mut self, vars: tern_chat::timeline::Vars, each: &mut dyn FnMut(&str, usize, Scope) -> Scope) -> Self {
        use tern_chat::timeline::Var;
        for (name, v) in vars.0 {
            self = match v {
                Var::Bool(b) => self.var(name, b),
                Var::Num(n) => self.var(name, n),
                Var::Text(t) => self.var(name, t),
                Var::List(items) => {
                    let items = items.into_iter().enumerate().map(|(n, v)| each(name, n, Scope::default().vars(v))).collect();
                    self.list(name, items)
                },
            };
        }
        self
    }

    /// List `name`'s entries, for `each`.
    pub fn list(mut self, name: &'static str, items: Vec<Scope>) -> Self {
        let items = items.into_iter().enumerate().map(|(i, s)| Scope { index: Some(i), ..s }).collect();
        self.lists.insert(name, items);
        self
    }
}

/// The templates in effect, ready to draw.
#[derive(Default)]
pub struct Templates {
    nodes: HashMap<String, Arc<Node>>,
    /// The docks each template holds, its used templates' included.
    docks: HashMap<String, Vec<DockInfo>>,
    /// Every part, by name: its kind and its node.
    parts: BTreeMap<&'static str, (String, Node)>,
    /// The actors, by name.
    actors: BTreeMap<String, Arc<actor::ActorDef>>,
    /// Which compile this is: a new one means the settings changed.
    generation: u64,
}

impl Templates {
    /// The docks `template` holds.
    pub fn docks(&self, template: &str) -> Vec<DockInfo> {
        self.docks.get(template).cloned().unwrap_or_default()
    }

    /// Every part's name and kind.
    pub fn parts(&self) -> Vec<(&'static str, String)> {
        self.parts.iter().map(|(n, (k, _))| (*n, k.clone())).collect()
    }

    /// True when part `name` is a widget.
    pub fn is_widget(&self, name: &str) -> bool {
        self.parts.get(name).is_some_and(|(_, n)| n.widget || WIDGETS.contains(&name))
    }

    /// The widgets, by name: the built-in ones first, in their order.
    pub fn widgets(&self) -> Vec<&'static str> {
        let flagged = self.parts.iter().filter(|(n, (_, node))| node.widget && !WIDGETS.contains(n)).map(|(n, _)| *n);
        WIDGETS.iter().copied().filter(|w| self.parts.contains_key(w)).chain(flagged).collect()
    }

    /// The node a part is drawn with.
    pub(crate) fn part(&self, name: &str) -> Option<&Node> {
        self.parts.get(name).map(|(_, n)| n)
    }

    /// A part's kind: its node's, or a panel group's.
    pub fn kind_of(&self, part: &str) -> Option<&str> {
        match self.parts.get(part) {
            Some((k, _)) => Some(k),
            None => crate::arrange::is_group(part).then_some(crate::arrange::GROUP_KIND),
        }
    }

    /// What `template`'s pane dock allows.
    pub fn pane_dock(&self, template: &str) -> PaneDock {
        fn find(n: &Node) -> Option<PaneDock> {
            n.pane_dock.clone().or_else(|| n.children.iter().find_map(find))
        }
        self.nodes.get(template).and_then(|n| find(n)).unwrap_or_default()
    }

    /// The tool strip (`left`, `right`) that shows the parts of `dock` in `template`.
    pub fn dock_strip(&self, template: &str, dock: &str) -> Option<SharedString> {
        self.nodes.get(template).and_then(|n| find_dock(n, dock)).and_then(|d| d.strip.clone())
    }

    /// Bumped on every compile, so a change of settings can be noticed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The parts whose `drag` doesn't hold with `scope`'s values, the ones
    /// their `when` reads where the docks draw them.
    pub fn pinned(&self, scope: &Scope) -> BTreeSet<&'static str> {
        let get = draw::lookup(scope, &[]);
        self.parts.iter().filter(|(_, (_, n))| n.drag.as_ref().is_some_and(|c| !c.holds(&get))).map(|(name, _)| *name).collect()
    }

    /// The parts whose `float` doesn't hold with `scope`'s values (read as `pinned` reads `drag`).
    pub fn grounded(&self, scope: &Scope) -> BTreeSet<&'static str> {
        let get = draw::lookup(scope, &[]);
        self.parts.iter().filter(|(_, (_, n))| n.float.as_ref().is_some_and(|c| !c.holds(&get))).map(|(name, _)| *name).collect()
    }

    /// The parts whose `window` doesn't hold with `scope`'s values (read as `pinned` reads `drag`).
    pub fn windowless(&self, scope: &Scope) -> BTreeSet<&'static str> {
        let get = draw::lookup(scope, &[]);
        self.parts.iter().filter(|(_, (_, n))| n.window.as_ref().is_some_and(|c| !c.holds(&get))).map(|(name, _)| *name).collect()
    }

    /// Says which actions the templates name that `known` doesn't have,
    /// and which menus a button opens that no template is.
    pub fn check_actions(&self, known: &[&str], problems: &mut Vec<String>) {
        fn walk(n: &Node, known: &[&str], nodes: &HashMap<String, Arc<Node>>, problems: &mut Vec<String>) {
            if let What::Button(b) = &n.what {
                if let Some(a) = &b.action
                    && !known.contains(&a.as_ref())
                {
                    problems.push(format!("{}.action: no action \"{a}\"", n.path));
                }
                if let Some(m) = &b.menu
                    && !nodes.contains_key(&format!("menu.{m}"))
                {
                    problems.push(format!("{}.menu: no template \"menu.{m}\"", n.path));
                }
            }
            if let What::Each(_, item) = &n.what {
                walk(item, known, nodes, problems);
            }
            n.children.iter().for_each(|c| walk(c, known, nodes, problems));
        }
        let start = problems.len();
        let mut names: Vec<&String> = self.nodes.keys().collect();
        names.sort();
        for name in names {
            walk(&self.nodes[name], known, &self.nodes, problems);
        }
        // A template another uses names its actions there too.
        let mut said = BTreeSet::new();
        let mut ix = 0;
        problems.retain(|p| {
            ix += 1;
            ix <= start || said.insert(p.clone())
        });
    }

    /// Whether `template`'s root is a drag handle.
    #[cfg(test)]
    pub fn is_handle(&self, template: &str) -> bool {
        self.nodes.get(template).is_some_and(|n| n.handle)
    }
}

impl Global for Templates {}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Layout {
    Column,
    Row,
    Wrap,
    /// A row that hides the children that don't fit whole.
    Fit,
}

#[derive(Debug, Clone, Copy)]
enum Align {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Debug, Clone, Copy)]
enum Justify {
    Start,
    Center,
    End,
    Between,
    Around,
}

#[derive(Debug, Clone)]
enum What {
    Box,
    Slot(&'static str),
    /// A part the user may move; filled like the slot of the same name.
    Part(&'static str),
    Text(Vec<Part>),
    Each(SharedString, Arc<Node>),
    /// An icon's name.
    Icon(Vec<Part>),
    /// A picture's file.
    Image(std::path::PathBuf),
    /// An actor's name.
    Actor(SharedString),
    /// How full a ring is, in percent.
    Ring(Vec<Part>),
    Button(Arc<ButtonNode>),
    /// In a menu: a line between entries.
    Separator,
}

/// A button: the code attaches what it does by `frame`.
#[derive(Debug, Clone)]
struct ButtonNode {
    frame: SharedString,
    /// The action it dispatches, by name.
    action: Option<SharedString>,
    /// The menu template it opens (`menu.<name>`), by its name.
    menu: Option<SharedString>,
    icon: Option<Vec<Part>>,
    label: Option<Vec<Part>>,
    tooltip: Option<Vec<Part>>,
    hint: Option<Vec<Part>>,
    variant: Variant,
    size: ButtonSize,
    selected: Option<Cond>,
    disabled: Option<Cond>,
    loading: Option<Cond>,
    /// Drawn as a switch, on while `selected` holds.
    switch: bool,
    /// Drawn as a checkbox with its label, ticked while `selected` holds.
    checkbox: bool,
}

#[derive(Debug, Clone, Copy)]
enum Variant {
    Ghost,
    Primary,
    Secondary,
    Danger,
    Outline,
    Text,
}

#[derive(Debug, Clone, Copy)]
enum ButtonSize {
    XSmall,
    Small,
    Medium,
    Large,
}

/// Properties a value the code gives fills in (`"{name}"`): the property,
/// what it holds, the value's name.
type Holes = Vec<(&'static str, style::Kind, String)>;

/// Properties over a node's style: when they apply, what they are.
#[derive(Debug, Clone)]
struct State {
    when: Option<Cond>,
    /// Under the pointer: over this box (`Some("")`) or the named group.
    hover: Option<SharedString>,
    props: HashMap<&'static str, Val>,
    holes: Holes,
}

#[derive(Debug, Clone)]
enum Part {
    Lit(SharedString),
    Var(String),
}

/// A condition: alternatives (`||`) of conjunctions (`&&`) of tests.
#[derive(Debug, Clone, PartialEq)]
pub struct Cond(Vec<Vec<Test>>);

#[derive(Debug, Clone, PartialEq)]
enum Test {
    Is(String, bool),
    Cmp(String, Cmp, f64),
    /// A value is (or isn't) this text.
    Text(String, bool, String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cond {
    pub fn parse(text: &str) -> Result<Cond, String> {
        let mut any = vec![];
        for alt in text.split("||") {
            let mut all = vec![];
            for test in alt.split("&&") {
                all.push(Test::parse(test.trim()).map_err(|e| format!("\"{text}\": {e}"))?);
            }
            any.push(all);
        }
        Ok(Cond(any))
    }

    fn holds(&self, get: &dyn Fn(&str) -> Option<Value>) -> bool {
        self.0.iter().any(|all| all.iter().all(|t| t.holds(get)))
    }
}

impl Test {
    fn parse(t: &str) -> Result<Test, String> {
        for (op, want) in [("==", true), ("!=", false)] {
            if let Some((name, text)) = t.split_once(op)
                && let Some(text) = text.trim().strip_prefix('"').and_then(|s| s.strip_suffix('"'))
            {
                return Ok(Test::Text(ident(name.trim())?, want, text.to_owned()));
            }
        }
        for (op, cmp) in [("==", Cmp::Eq), ("!=", Cmp::Ne), ("<=", Cmp::Le), (">=", Cmp::Ge), ("<", Cmp::Lt), (">", Cmp::Gt)] {
            if let Some((name, n)) = t.split_once(op) {
                let n: f64 = n.trim().parse().map_err(|_| format!("\"{}\" is not a number", n.trim()))?;
                return Ok(Test::Cmp(ident(name.trim())?, cmp, n));
            }
        }
        match t.strip_prefix('!') {
            Some(name) => Ok(Test::Is(ident(name.trim())?, false)),
            None => Ok(Test::Is(ident(t)?, true)),
        }
    }

    fn holds(&self, get: &dyn Fn(&str) -> Option<Value>) -> bool {
        match self {
            Test::Is(name, want) => get(name).is_some_and(|v| v.truthy()) == *want,
            Test::Text(name, want, text) => get(name).is_some_and(|v| v.text() == text.as_str()) == *want,
            Test::Cmp(name, cmp, n) => {
                let v = get(name).map_or(0., |v| v.num());
                match cmp {
                    Cmp::Eq => v == *n,
                    Cmp::Ne => v != *n,
                    Cmp::Lt => v < *n,
                    Cmp::Le => v <= *n,
                    Cmp::Gt => v > *n,
                    Cmp::Ge => v >= *n,
                }
            },
        }
    }
}

fn ident(t: &str) -> Result<String, String> {
    if t == "true" || t == "false" || (!t.is_empty() && t.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.')) {
        Ok(t.to_owned())
    } else {
        Err(format!("\"{t}\" is not a name"))
    }
}

/// A positioned node's distance from one edge of its parent: fixed, or a
/// value the code gives (`"{name}"`, a number).
#[derive(Debug, Clone)]
enum Edge {
    Len(AbsoluteLength),
    Var(String),
}

/// A split's panel settings.
#[derive(Debug, Clone, Default)]
struct Panel {
    size: Option<AbsoluteLength>,
    min: Option<AbsoluteLength>,
    max: Option<AbsoluteLength>,
    fixed: Option<Cond>,
}

/// A box that holds parts.
#[derive(Debug, Clone)]
pub(crate) struct DockNode {
    name: SharedString,
    dir: Dir,
    zones: Vec<&'static str>,
    empty_keep: bool,
    strip: Option<SharedString>,
    part_size: Option<AbsoluteLength>,
    info: DockInfo,
}

impl DockNode {
    /// The dock panel group `name` is to the panels in it, laid out as `mode` says.
    pub(crate) fn group(name: &str, mode: crate::arrange::GroupMode) -> Self {
        let info = crate::arrange::group_dock(name);
        DockNode {
            name: name.to_owned().into(),
            dir: info.dir,
            zones: mode.zones().to_vec(),
            empty_keep: true,
            strip: None,
            part_size: None,
            info,
        }
    }
}

/// A node, its values read.
#[derive(Debug, Clone)]
pub struct Node {
    what: What,
    /// Unique within its template: the ids of splits.
    path: SharedString,
    element: &'static str,
    style: Arc<HashMap<&'static str, Val>>,
    /// Style properties the code's values fill in.
    holes: Holes,
    states: Vec<State>,
    /// Its name for the `hover:<group>` states inside it.
    group: Option<SharedString>,
    layout: Layout,
    align: Option<Align>,
    justify: Option<Justify>,
    fill: bool,
    grow: Option<f32>,
    shrink: Option<f32>,
    position: Option<[Option<Edge>; 4]>,
    z: i32,
    overlay: bool,
    when: Option<Cond>,
    truncate: bool,
    shimmer: Option<Cond>,
    /// What it is for its motion (see [`Spec::key`]).
    key: Option<Vec<Part>>,
    nowrap: bool,
    wrap: bool,
    select: bool,
    clip: bool,
    border_under: bool,
    split: Option<Axis>,
    /// In a menu: a box with children is a submenu of this name.
    label: Option<Vec<Part>>,
    panel: Panel,
    frame: Option<SharedString>,
    /// As a part: what a dock matches it on (`panel` when unset).
    kind: Option<String>,
    /// As a part: a widget (see [`Spec::widget`]).
    widget: bool,
    dock: Option<Arc<DockNode>>,
    /// As the pane dock: what it allows.
    pane_dock: Option<PaneDock>,
    /// Dragging this box drags the part it is drawn for.
    handle: bool,
    /// Whether it can be dragged; None is always.
    drag: Option<Cond>,
    /// Whether a part may float; None is always.
    float: Option<Cond>,
    /// Whether a part may move to a window of its own; None is always.
    window: Option<Cond>,
    /// Whether a part takes parts dropped onto it; None is always.
    attach: Option<Cond>,
    /// What it does over time.
    motion: Option<Arc<motion::NodeMotion>>,
    /// It or a node below it moves or is an actor.
    moving_below: bool,
    children: Vec<Node>,
}

/// The slots every template may name. The code fills those it has; a slot
/// it leaves empty draws nothing.
const SLOTS: &[&str] = &[
    "details",
    "side",
    "address",
    "page",
    "widgets",
    "footer",
    "model_picker",
    "context_card",
    "agent_icon",
    "switch_icon",
    "diagram",
    "read_lines",
    "hit_lines",
    "code",
    "queue_editor",
    "cite_editor",
    "mcp_callback",
    "find_input",
    "rail_filter",
    "voice_wave",
    "welcome",
    "workspace",
    "floating_workspace",
    "left_strip",
    "title_bar",
    "agents",
    "explorer",
    "scratches",
    "shells",
    "services",
    "history",
    "crumb",
    "usage",
    "system",
    "center",
    "changes",
    "tab_bar",
    "vertical_tabs",
    "content",
    "drop_overlay",
    "buttons",
    "icon",
    "scrollbar",
    "extra",
    "qr",
    "field",
    "search",
    "grid",
    "diff",
    "list",
    "header",
    "image",
    "preview",
    "editor",
    "fit",
    "picture",
    "scene",
    "input",
    "suggestion",
    "thumb",
    "prompt",
    "part",
    "graph",
    "files",
    "panes",
    "markdown",
    "worktree",
    "reply",
    "answer",
    "plan",
    "output",
];

/// The parts a template may name.
/// The parts that are widgets, whatever template places them (see [`Spec::widget`]).
const WIDGETS: &[&str] = &["usage", "system", "workspace_status"];

const PARTS: &[&str] =
    &["agents", "explorer", "scratches", "changes", "shells", "services", "history", "system", "usage", "workspace_status", "panes"];

/// The zones a dock may take a drop in.
const ZONES: &[&str] = &["before", "after", "edges", "stack"];

/// The dock that holds the panes.
const PANE_DOCK: &str = "center";

/// What the pane dock (`"dock": "center"`) lets the user do with tabs and panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneDock {
    /// A whole pane may be dragged (it accepts `pane`).
    pub panes: bool,
    /// Dropping on a pane's side splits it.
    pub edges: bool,
    /// Dropping onto a pane joins it.
    pub stack: bool,
    /// The part names and kinds it takes among the panes, besides `pane`.
    pub parts: Arc<[String]>,
}

impl PaneDock {
    /// True when it takes part `part` of kind `kind` among the panes (on a
    /// pane's side: `edges`).
    pub fn takes(&self, part: &str, kind: &str) -> bool {
        self.edges && kind != "pane" && self.parts.iter().any(|a| a == part || a == kind)
    }
}

impl Default for PaneDock {
    /// Without a pane dock, tabs split and join panes, and panes stay.
    fn default() -> Self {
        PaneDock { panes: false, edges: true, stack: true, parts: Arc::new([]) }
    }
}

/// Reads `specs` (the built-in templates with the theme's and the
/// settings' over them) with `props`; what's wrong goes to `problems`.
#[cfg(test)]
pub fn compile(specs: &BTreeMap<String, Spec>, props: &Props, problems: &mut Vec<String>) -> Templates {
    compile_with(specs, &Defs::default(), props, problems)
}

/// What templates may name besides each other: keyframe sets and actors.
#[derive(Default)]
pub struct Defs<'a> {
    pub animations: Option<&'a RawAnimations>,
    pub actors: Option<&'a BTreeMap<String, ActorSpec>>,
}

/// [`compile`] with the `animations` and `actors` the templates name.
pub fn compile_with(specs: &BTreeMap<String, Spec>, defs: &Defs, props: &Props, problems: &mut Vec<String>) -> Templates {
    let start = problems.len();
    let empty = BTreeMap::new();
    // The built-in sets are always there, under the ones given.
    let mut raw = builtin_animations();
    raw.extend(defs.animations.into_iter().flat_map(|a| a.iter().map(|(k, v)| (k.clone(), v.clone()))));
    let animations = motion_spec::compile_animations(&raw, props, problems);
    let actors = actor::compile(defs.actors.unwrap_or(&empty), &props.path(""), problems);
    let actor_names = actors.keys().cloned().collect();
    let mut c = Compiler { specs, props, problems, done: HashMap::new(), stack: vec![], element: None, animations, actor_names };
    for name in specs.keys() {
        c.template(name);
    }
    // A template no other uses is a root: the parts and docks of its expanded
    // tree are the ones placed, so a repeat (also through `use`) is a problem.
    let mut used = BTreeSet::new();
    specs.values().for_each(|s| uses(s, &mut used));
    let mut parts = BTreeMap::new();
    let mut docks_seen = BTreeSet::new();
    for name in specs.keys().filter(|n| !used.contains(n.as_str())) {
        if let Some(root) = c.done.get(name) {
            let mut root = (**root).clone();
            let mut seen = Seen { parts: &mut parts, docks: &mut docks_seen, root: name, problems: c.problems };
            seen.walk(&mut root);
            c.done.insert(name.clone(), Arc::new(root));
        }
    }
    // The workspace's widgets are its parts whatever its template places:
    // one a theme leaves out is put away, and can be shown or dragged in.
    let mut left_out = vec![];
    if c.done.contains_key("workspace") {
        for w in WIDGETS {
            if parts.contains_key(w) {
                continue;
            }
            left_out.push(*w);
            let Ok(spec) = serde_json::from_value::<Spec>(serde_json::json!({ "part": w })) else { continue };
            let node = c.node(&spec, &format!("widgets.{w}"));
            parts.insert(w, ("panel".to_owned(), node));
        }
    }
    let mut docks: HashMap<String, Vec<DockInfo>> = c
        .done
        .iter()
        .map(|(name, node)| {
            let mut docks = docks_of(node);
            let mut names = BTreeSet::new();
            docks.retain(|d| names.insert(d.name.clone()));
            (name.clone(), docks)
        })
        .collect();
    // Those left out go where the theme put its other widgets, by default.
    if let Some(ds) = docks.get_mut("workspace")
        && let Some(d) = ds.iter_mut().find(|d| WIDGETS.iter().any(|w| !left_out.contains(w) && d.defaults.has(w)))
    {
        for w in &left_out {
            let leaf = (crate::arrange::Tree::Part((*w).to_owned()), crate::arrange::Size::Auto);
            d.defaults = match std::mem::replace(&mut d.defaults, crate::arrange::Tree::Split(d.dir, vec![])) {
                crate::arrange::Tree::Split(dir, mut kids) if dir == d.dir => {
                    kids.push(leaf);
                    crate::arrange::Tree::Split(dir, kids)
                },
                other => crate::arrange::Tree::Split(d.dir, vec![(other, crate::arrange::Size::Auto), leaf]),
            };
        }
    }
    // A template used with an `element` is read once for each use: say each problem once.
    let nodes = c.done;
    let mut said = BTreeSet::new();
    let mut ix = 0;
    problems.retain(|p| {
        ix += 1;
        ix <= start || said.insert(p.clone())
    });
    static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Templates { nodes, docks, parts, actors, generation }
}

/// The templates `spec` uses, below it too.
fn uses(spec: &Spec, out: &mut BTreeSet<String>) {
    out.extend(spec.use_.clone());
    spec.item.iter().for_each(|i| uses(i, out));
    spec.children.iter().for_each(|c| uses(c, out));
}

/// The parts and docks placed so far.
struct Seen<'a> {
    parts: &'a mut BTreeMap<&'static str, (String, Node)>,
    docks: &'a mut BTreeSet<String>,
    root: &'a str,
    problems: &'a mut Vec<String>,
}

impl Seen<'_> {
    /// Indexes the parts of `node` with their use-site settings; a part or dock
    /// seen before turns into a plain box, so it is drawn once.
    fn walk(&mut self, node: &mut Node) {
        if let What::Part(name) = node.what {
            if self.parts.contains_key(name) {
                self.problems.push(format!("templates.{}: part \"{name}\" placed twice", self.root));
                node.what = What::Box;
            } else {
                self.parts.insert(name, (node.kind.clone().unwrap_or_else(|| "panel".to_owned()), node.clone()));
            }
        }
        if let Some(d) = &node.dock
            && !self.docks.insert(d.info.name.clone())
        {
            self.problems.push(format!("templates.{}: dock \"{}\" placed twice", self.root, d.info.name));
            node.dock = None;
        }
        if let What::Each(_, item) = &mut node.what {
            self.walk(Arc::make_mut(item));
        }
        node.children.iter_mut().for_each(|c| self.walk(c));
        // A part placed before is no longer one of the dock's.
        if let Some(d) = &mut node.dock {
            let d = Arc::make_mut(d);
            d.info.defaults = dock_defaults(d.dir, &node.children);
        }
    }
}

/// The dock named `name` in `node`.
fn find_dock<'n>(node: &'n Node, name: &str) -> Option<&'n DockNode> {
    if let Some(d) = node.dock.as_deref().filter(|d| *d.name == *name) {
        return Some(d);
    }
    if let What::Each(_, item) = &node.what
        && let Some(d) = find_dock(item, name)
    {
        return Some(d);
    }
    node.children.iter().find_map(|c| find_dock(c, name))
}

/// The docks in `node`, in drawing order.
fn docks_of(node: &Node) -> Vec<DockInfo> {
    let mut out: Vec<DockInfo> = node.dock.iter().map(|d| d.info.clone()).collect();
    if let What::Each(_, item) = &node.what {
        out.extend(docks_of(item));
    }
    for c in &node.children {
        out.extend(docks_of(c));
    }
    out
}

struct Compiler<'a, 'b> {
    specs: &'a BTreeMap<String, Spec>,
    props: &'a Props<'b>,
    problems: &'a mut Vec<String>,
    done: HashMap<String, Arc<Node>>,
    /// The templates being read, to catch one that uses itself.
    stack: Vec<String>,
    /// What `$element` names: the element given where the template being read is used.
    element: Option<&'static str>,
    /// The keyframe sets `animation` may name.
    animations: HashMap<String, Arc<motion::Keyframes>>,
    /// The actors `actor` may name.
    actor_names: BTreeSet<String>,
}

impl Compiler<'_, '_> {
    fn template(&mut self, name: &str) -> Option<Arc<Node>> {
        if let Some(n) = self.done.get(name) {
            return Some(n.clone());
        }
        let node = Arc::new(self.read(name, None)?);
        self.done.insert(name.to_owned(), node.clone());
        Some(node)
    }

    /// Template `name` read with `$element` naming `element`.
    fn read(&mut self, name: &str, element: Option<&'static str>) -> Option<Node> {
        let spec = self.specs.get(name)?;
        if self.stack.iter().any(|s| s == name) {
            self.problems.push(format!("templates.{name}: uses itself"));
            return None;
        }
        self.stack.push(name.to_owned());
        let outer = std::mem::replace(&mut self.element, element);
        let node = self.node(spec, &format!("templates.{name}"));
        self.element = outer;
        self.stack.pop();
        Some(node)
    }

    /// `raw` with `$element.` naming the element in effect; without one, those values go.
    fn bind(&self, raw: &BTreeMap<String, serde_json::Value>) -> BTreeMap<String, serde_json::Value> {
        raw.iter()
            .filter_map(|(k, v)| match v.as_str().and_then(|t| t.strip_prefix("$element.")) {
                Some(prop) => self.element.map(|e| (k.clone(), serde_json::Value::String(format!("${e}.{prop}")))),
                None => Some((k.clone(), v.clone())),
            })
            .collect()
    }

    /// The element `name` names (`$element`: the one in effect); an unknown one is a problem.
    fn element(&mut self, name: &str, at: &str) -> Option<&'static style::Element> {
        if name == "$element" {
            return self.element.and_then(style::element);
        }
        let e = style::element(name);
        if e.is_none() {
            self.problems.push(format!("{at}.element: no element \"{name}\""));
        }
        e
    }

    fn len(&mut self, v: &Option<serde_json::Value>, at: &str) -> Option<AbsoluteLength> {
        self.props.len(v.as_ref()?, at, self.problems)
    }

    fn cond(&mut self, text: &str, at: &str) -> Option<Cond> {
        Cond::parse(text).map_err(|e| self.problems.push(format!("{at}: {e}"))).ok()
    }

    /// `raw` (a `style` or a state's properties) read for `element`: the
    /// values, and the properties a `"{name}"` leaves to the code.
    fn style(
        &mut self,
        element: Option<&'static style::Element>,
        raw: &BTreeMap<String, serde_json::Value>,
        at: &str,
    ) -> (HashMap<&'static str, Val>, Holes) {
        let mut fixed = BTreeMap::new();
        let mut holes = vec![];
        let mut raw = self.bind(raw);
        // `"element": "x"`: x's properties, under those given here.
        if let Some(v) = raw.remove("element") {
            match v.as_str().and_then(style::element) {
                Some(e) => {
                    for &(prop, _, _) in e.props() {
                        let takes = element.is_some_and(|own| own.prop(prop).is_some()) || style::BOX.iter().any(|p| p.0 == prop);
                        if takes && !raw.contains_key(prop) {
                            raw.insert(prop.to_owned(), serde_json::Value::String(format!("${}.{prop}", e.name)));
                        }
                    }
                },
                None => self.problems.push(format!("{at}.element: no element {v}")),
            }
        }
        for (name, v) in raw {
            let var = v.as_str().and_then(|t| t.strip_prefix('{')).and_then(|t| t.strip_suffix('}')).map(str::trim);
            let Some(var) = var else {
                fixed.insert(name, v);
                continue;
            };
            match element.and_then(|e| e.prop(&name)).or_else(|| style::box_prop(&name)) {
                Some(&(prop, kind, _)) if ident(var).is_ok() => holes.push((prop, kind, var.to_owned())),
                Some(_) => self.problems.push(format!("{at}.{name}: \"{{{var}}}\" is not a name")),
                None => self.problems.push(format!("{at}: no property \"{name}\"")),
            }
        }
        (self.props.compile(element, &fixed, at, self.problems), holes)
    }

    /// A state's key: its condition, and whether it holds under the pointer
    /// (`hover`, or `hover:<group>`), as one of its `&&` terms.
    fn state_key(&mut self, key: &str, at: &str) -> Option<(Option<Cond>, Option<SharedString>)> {
        let is_hover = |t: &str| t == "hover" || t.starts_with("hover:");
        if key.contains("||") && key.split("||").flat_map(|a| a.split("&&")).any(|t| is_hover(t.trim())) {
            self.problems.push(format!("{at}: \"{key}\": hover can't be in an ||"));
            return None;
        }
        let mut hover = None;
        let mut rest = vec![];
        for term in key.split("&&").map(str::trim) {
            let group = match term {
                "hover" => Some(""),
                t => t.strip_prefix("hover:").map(str::trim),
            };
            match group {
                Some(_) if hover.is_some() => {
                    self.problems.push(format!("{at}: \"{key}\": hover twice"));
                    return None;
                },
                Some(g) => hover = Some(SharedString::from(g.to_owned())),
                None => rest.push(term),
            }
        }
        let when = if rest.is_empty() { None } else { Some(self.cond(&rest.join(" && "), at)?) };
        Some((when, hover))
    }

    /// An icon's name: a bundled one, or `{name}`s the code fills in.
    fn icon(&mut self, name: &str, at: &str) -> Vec<Part> {
        let p = parts(name);
        if let [Part::Lit(n)] = &p[..]
            && !icon_exists(n)
        {
            self.problems.push(format!("{at}: no icon \"{n}\""));
        }
        p
    }

    fn button(&mut self, frame: &str, s: &Spec, at: &str) -> ButtonNode {
        let variant = match s.variant.as_deref() {
            None | Some("ghost") => Variant::Ghost,
            Some("primary") => Variant::Primary,
            Some("secondary") => Variant::Secondary,
            Some("danger") => Variant::Danger,
            Some("outline") => Variant::Outline,
            Some("text") => Variant::Text,
            Some(v) => {
                self.problems.push(format!("{at}.variant: \"{v}\" is not one of ghost, primary, secondary, danger, outline, text"));
                Variant::Ghost
            },
        };
        let size = match s.size.as_ref() {
            None => ButtonSize::Small,
            Some(v) => match v.as_str() {
                Some("xsmall") => ButtonSize::XSmall,
                Some("small") => ButtonSize::Small,
                Some("medium") => ButtonSize::Medium,
                Some("large") => ButtonSize::Large,
                _ => {
                    self.problems.push(format!("{at}.size: a button's size is one of xsmall, small, medium, large"));
                    ButtonSize::Small
                },
            },
        };
        ButtonNode {
            frame: frame.to_owned().into(),
            action: s.action.clone().map(Into::into),
            menu: s.menu.clone().map(Into::into),
            icon: s.icon.as_deref().map(|i| self.icon(i, &format!("{at}.icon"))),
            label: s.label.as_deref().map(parts),
            tooltip: s.tooltip.as_deref().map(parts),
            hint: s.hint.as_deref().map(parts),
            variant,
            size,
            selected: self.flag(&s.selected, &format!("{at}.selected")),
            disabled: self.flag(&s.disabled, &format!("{at}.disabled")),
            loading: self.flag(&s.loading, &format!("{at}.loading")),
            switch: s.switch.is_some(),
            checkbox: s.checkbox.is_some(),
        }
    }

    fn node(&mut self, s: &Spec, at: &str) -> Node {
        let mut node = match &s.use_ {
            Some(name) => match match s.element.as_deref() {
                Some(e) => match self.element(e, at) {
                    Some(e) => self.read(name, Some(e.name)).map(|mut n| {
                        n.element = e.name;
                        Arc::new(n)
                    }),
                    None => self.template(name),
                },
                None => self.template(name),
            } {
                Some(n) => (*n).clone(),
                None => {
                    if !self.stack.iter().any(|t| t == name) {
                        self.problems.push(format!("{at}.use: no template \"{name}\""));
                    }
                    self.own(&Spec::default(), at)
                },
            },
            None => self.own(s, at),
        };
        if s.use_.is_some() {
            // The place it's used in decides where it goes.
            if let Some(w) = &s.when {
                node.when = self.cond(w, &format!("{at}.when"));
            }
            if s.position.is_some() {
                node.position = self.position(s, at);
            }
            node.z = if s.z != 0 { s.z } else { node.z };
            node.overlay |= s.overlay;
            node.fill |= s.fill;
            node.grow = s.grow.or(node.grow);
            node.shrink = s.shrink.or(node.shrink);
            let panel = self.panel(s, at);
            node.panel = Panel {
                size: panel.size.or(node.panel.size),
                min: panel.min.or(node.panel.min),
                max: panel.max.or(node.panel.max),
                fixed: panel.fixed.or(node.panel.fixed),
            };
            node.frame = s.frame.clone().map(Into::into).or(node.frame);
            if let Some(m) = self.motion(s, at) {
                node.motion = Some(m);
                node.moving_below = true;
            }
            node.kind = s.kind.clone().or(node.kind);
            node.widget |= s.widget;
            node.handle |= s.handle;
            if s.drag.is_some() {
                node.drag = self.flag(&s.drag, &format!("{at}.drag"));
            }
            if s.float.is_some() {
                node.float = self.flag(&s.float, &format!("{at}.float"));
            }
            if s.window.is_some() {
                node.window = self.flag(&s.window, &format!("{at}.window"));
            }
        }
        node.path = at.into();
        node
    }

    fn position(&mut self, s: &Spec, at: &str) -> Option<[Option<Edge>; 4]> {
        let p = s.position.as_ref()?;
        Some([
            self.edge(&p.top, &format!("{at}.position.top")),
            self.edge(&p.right, &format!("{at}.position.right")),
            self.edge(&p.bottom, &format!("{at}.position.bottom")),
            self.edge(&p.left, &format!("{at}.position.left")),
        ])
    }

    /// A length, or `"{name}"`: a number the code gives.
    fn edge(&mut self, v: &Option<serde_json::Value>, at: &str) -> Option<Edge> {
        let var = v.as_ref()?.as_str().and_then(|t| t.strip_prefix('{')).and_then(|t| t.strip_suffix('}')).map(str::trim);
        match var {
            Some(var) => match ident(var) {
                Ok(var) => Some(Edge::Var(var)),
                Err(e) => {
                    self.problems.push(format!("{at}: {e}"));
                    None
                },
            },
            None => self.len(v, at).map(Edge::Len),
        }
    }

    /// `true`, `false` or a condition; `false` is a condition that never holds.
    fn flag(&mut self, v: &Option<serde_json::Value>, at: &str) -> Option<Cond> {
        match v {
            None => None,
            Some(serde_json::Value::Bool(b)) => Some(Cond(if *b { vec![vec![]] } else { vec![] })),
            Some(serde_json::Value::String(c)) => self.cond(c, at),
            Some(_) => {
                self.problems.push(format!("{at}: true, false or a condition"));
                None
            },
        }
    }

    fn panel(&mut self, s: &Spec, at: &str) -> Panel {
        let fixed = self.flag(&s.fixed, &format!("{at}.fixed")).filter(|c| !c.0.is_empty());
        // A button's `size` is its own.
        let size = if s.button.is_some() || s.action.is_some() || s.switch.is_some() || s.checkbox.is_some() {
            None
        } else {
            self.len(&s.size, &format!("{at}.size"))
        };
        Panel { size, min: self.len(&s.min, &format!("{at}.min")), max: self.len(&s.max, &format!("{at}.max")), fixed }
    }

    fn own(&mut self, s: &Spec, at: &str) -> Node {
        let switch = s.switch.is_some();
        let checkbox = s.checkbox.is_some();
        let button = s.button.is_some() || s.action.is_some() || switch || checkbox;
        let icon = s.icon.is_some() && !button;
        let kinds = [
            s.slot.is_some(),
            s.part.is_some(),
            s.text.is_some(),
            s.each.is_some(),
            s.use_.is_some(),
            icon,
            s.image.is_some(),
            s.actor.is_some(),
            s.ring.is_some(),
            s.button.is_some() || s.action.is_some(),
            switch,
            checkbox,
            s.separator,
        ];
        if kinds.iter().filter(|k| **k).count() > 1 {
            self.problems.push(format!(
                "{at}: a node is one of slot, part, text, each, use, icon, image, actor, ring, button, switch, checkbox and separator"
            ));
        }
        if switch {
            for (field, set) in [
                ("icon", s.icon.is_some()),
                ("label", s.label.is_some()),
                ("hint", s.hint.is_some()),
                ("variant", s.variant.is_some()),
                ("loading", s.loading.is_some()),
            ] {
                if set {
                    self.problems.push(format!("{at}.{field}: a switch doesn't take it"));
                }
            }
        }
        if checkbox {
            for (field, set) in
                [("icon", s.icon.is_some()), ("hint", s.hint.is_some()), ("variant", s.variant.is_some()), ("loading", s.loading.is_some())]
            {
                if set {
                    self.problems.push(format!("{at}.{field}: a checkbox doesn't take it"));
                }
            }
        }
        // A box with children takes a label: a submenu's name.
        let submenu = !button && kinds.iter().all(|k| !k) && !s.children.is_empty();
        if s.label.is_some() && !button && !submenu {
            self.problems.push(format!("{at}.label: only a button or a submenu takes it"));
        }
        if !button {
            for (field, set) in [
                ("tooltip", s.tooltip.is_some()),
                ("hint", s.hint.is_some()),
                ("variant", s.variant.is_some()),
                ("selected", s.selected.is_some()),
                ("disabled", s.disabled.is_some()),
                ("loading", s.loading.is_some()),
            ] {
                if set {
                    self.problems.push(format!("{at}.{field}: only a button takes it"));
                }
            }
        }
        let element = match &s.element {
            Some(name) => self.element(name, at),
            None => None,
        };
        let what = if s.dock.as_deref() == Some(PANE_DOCK) {
            What::Slot("center")
        } else if let Some(slot) = &s.slot {
            match SLOTS.iter().find(|n| **n == slot) {
                Some(n) => What::Slot(n),
                None => {
                    self.problems.push(format!("{at}.slot: no slot \"{slot}\" (there are: {})", SLOTS.join(", ")));
                    What::Box
                },
            }
        } else if let Some(part) = &s.part {
            match PARTS.iter().find(|n| **n == part) {
                Some(n) => What::Part(n),
                None => {
                    self.problems.push(format!("{at}.part: no part \"{part}\" (there are: {})", PARTS.join(", ")));
                    What::Box
                },
            }
        } else if let Some(text) = &s.text {
            What::Text(parts(text))
        } else if button {
            // An action alone is named by its action.
            let frame = s.button.as_ref().or(s.switch.as_ref()).or(s.checkbox.as_ref()).or(s.action.as_ref()).cloned().unwrap_or_default();
            What::Button(Arc::new(self.button(&frame, s, at)))
        } else if s.separator {
            What::Separator
        } else if let Some(name) = &s.icon {
            What::Icon(self.icon(name, &format!("{at}.icon")))
        } else if let Some(image) = &s.image {
            let path = self.props.path(image);
            if !path.is_file() {
                self.problems.push(format!("{at}.image: no file {}", path.display()));
            }
            What::Image(path)
        } else if let Some(name) = &s.actor {
            if !self.actor_names.contains(name) {
                let known: Vec<&str> = self.actor_names.iter().map(String::as_str).collect();
                self.problems.push(format!("{at}.actor: no actor \"{name}\" (there are: {})", known.join(", ")));
            }
            What::Actor(name.clone().into())
        } else if let Some(ring) = &s.ring {
            What::Ring(parts(ring))
        } else if let Some(list) = &s.each {
            match &s.item {
                Some(item) => What::Each(list.clone().into(), Arc::new(self.node(item, &format!("{at}.item")))),
                None => {
                    self.problems.push(format!("{at}: \"each\" needs an \"item\""));
                    What::Box
                },
            }
        } else {
            What::Box
        };
        let (style, holes) = self.style(element, &s.style, &format!("{at}.style"));
        let mut states = vec![];
        for (key, props) in &s.states {
            let Some((when, hover)) = self.state_key(key, &format!("{at}.states")) else { continue };
            let (props, holes) = self.style(element, props, &format!("{at}.states.{key}"));
            states.push(State { when, hover, props, holes });
        }
        let pick = |v: &Option<String>, what: &str, problems: &mut Vec<String>, opts: &[&str]| -> Option<usize> {
            let v = v.as_deref()?;
            let found = opts.iter().position(|o| *o == v);
            if found.is_none() {
                problems.push(format!("{at}.{what}: \"{v}\" is not one of {}", opts.join(", ")));
            }
            found
        };
        let layout = match pick(&s.layout, "layout", self.problems, &["column", "row", "wrap", "fit"]) {
            Some(1) => Layout::Row,
            Some(2) => Layout::Wrap,
            Some(3) => Layout::Fit,
            _ => Layout::Column,
        };
        let align = pick(&s.align, "align", self.problems, &["start", "center", "end", "stretch"])
            .map(|i| [Align::Start, Align::Center, Align::End, Align::Stretch][i]);
        let justify = pick(&s.justify, "justify", self.problems, &["start", "center", "end", "between", "around"])
            .map(|i| [Justify::Start, Justify::Center, Justify::End, Justify::Between, Justify::Around][i]);
        let split = pick(&s.split, "split", self.problems, &["row", "column"]).map(|i| [Axis::Horizontal, Axis::Vertical][i]);
        let when = s.when.as_deref().and_then(|w| self.cond(w, &format!("{at}.when")));
        let shimmer = s.shimmer.as_deref().and_then(|c| self.cond(c, &format!("{at}.shimmer")));
        if shimmer.is_some() && s.text.is_none() {
            self.problems.push(format!("{at}.shimmer: only a text shimmers"));
        }
        if s.select && s.text.is_none() {
            self.problems.push(format!("{at}.select: only a text is selected"));
        }
        let mut children: Vec<Node> = s.children.iter().enumerate().map(|(i, c)| self.node(c, &format!("{at}.children.{i}"))).collect();
        // Later children paint over earlier ones; `z` reorders them.
        children.sort_by_key(|c| c.z);
        let pane_dock = self.pane_dock(s, at);
        let motion = self.motion(s, at);
        if motion.is_some() && matches!(what, What::Button(_)) {
            self.problems.push(format!("{at}: a button, switch or checkbox doesn't take animation, transition or on"));
        }
        let moving_below = motion.is_some()
            || matches!(what, What::Actor(_))
            || children.iter().any(|c| c.moving_below)
            || matches!(&what, What::Each(_, item) if item.moving_below);
        let dock = if pane_dock.is_some() { None } else { self.dock(s, at, split, &children) };
        let label = if submenu { s.label.as_deref().map(parts) } else { None };
        Node {
            what,
            path: at.into(),
            element: element.map_or("", |e| e.name),
            style: Arc::new(style),
            holes,
            states,
            group: s.group.clone().map(Into::into),
            layout,
            align,
            justify,
            fill: s.fill,
            grow: s.grow,
            shrink: s.shrink,
            position: self.position(s, at),
            z: s.z,
            overlay: s.overlay,
            when,
            truncate: s.truncate,
            shimmer,
            key: s.key.as_deref().map(parts),
            nowrap: s.nowrap,
            wrap: s.wrap,
            select: s.select,
            clip: s.clip,
            border_under: s.border_under,
            split,
            label,
            panel: self.panel(s, at),
            frame: s.frame.clone().map(Into::into),
            dock,
            pane_dock,
            handle: s.handle,
            drag: self.flag(&s.drag, &format!("{at}.drag")),
            float: self.flag(&s.float, &format!("{at}.float")),
            window: self.flag(&s.window, &format!("{at}.window")),
            attach: self.flag(&s.attach, &format!("{at}.attach")),
            kind: s.kind.clone(),
            widget: s.widget,
            motion,
            moving_below,
            children,
        }
    }

    /// What the pane dock allows, when `s` is it.
    fn pane_dock(&mut self, s: &Spec, at: &str) -> Option<PaneDock> {
        if s.dock.as_deref() != Some(PANE_DOCK) {
            return None;
        }
        if !s.children.is_empty() || s.split.is_some() || s.strip.is_some() || s.slot.is_some() {
            self.problems.push(format!("{at}: the \"{PANE_DOCK}\" dock holds the panes: no children, split, strip or slot"));
        }
        let parts: Vec<String> = s.accepts.iter().filter(|a| *a != "pane").cloned().collect();
        let mut dock = PaneDock { panes: s.accepts.iter().any(|a| a == "pane"), edges: false, stack: false, parts: parts.into() };
        for z in &s.zones {
            match z.as_str() {
                "edges" => dock.edges = true,
                "stack" => dock.stack = true,
                _ => self.problems.push(format!("{at}.zones: \"{z}\" is not one of edges, stack")),
            }
        }
        Some(dock)
    }

    /// The dock `s` declares, if it does; its default parts are its children.
    fn dock(&mut self, s: &Spec, at: &str, split: Option<Axis>, children: &[Node]) -> Option<Arc<DockNode>> {
        let name = s.dock.as_ref()?;
        let dir = match split {
            Some(Axis::Horizontal) => Dir::Row,
            Some(Axis::Vertical) => Dir::Column,
            None => {
                if s.split.is_none() {
                    self.problems.push(format!("{at}.dock: a dock needs a \"split\""));
                }
                Dir::Column
            },
        };
        if s.accepts.is_empty() {
            self.problems.push(format!("{at}.accepts: a dock needs at least one part name or kind"));
        }
        let mut zones = vec![];
        for z in &s.zones {
            match ZONES.iter().find(|n| **n == z) {
                Some(n) => zones.push(*n),
                None => self.problems.push(format!("{at}.zones: \"{z}\" is not one of {}", ZONES.join(", "))),
            }
        }
        let empty_keep = match s.empty.as_deref() {
            None | Some("hide") => false,
            Some("keep") => true,
            Some(e) => {
                self.problems.push(format!("{at}.empty: \"{e}\" is not one of hide, keep"));
                false
            },
        };
        let strip = match s.strip.as_deref() {
            None => {
                self.problems.push(format!("{at}: dock \"{name}\" has no strip"));
                None
            },
            Some(v @ ("left" | "right")) => Some(v.to_owned().into()),
            Some(v) => {
                self.problems.push(format!("{at}.strip: \"{v}\" is not one of left, right"));
                None
            },
        };
        for c in children.iter().filter(|c| !dock_item(c)) {
            self.problems.push(format!("{}: a dock holds only parts, and splits of parts", c.path));
        }
        let defaults = dock_defaults(dir, children);
        let info = DockInfo { name: name.clone(), dir, accepts: s.accepts.clone(), defaults, grouped: s.grouped, tabbed: s.tabbed };
        Some(Arc::new(DockNode {
            name: name.clone().into(),
            dir,
            zones,
            empty_keep,
            strip,
            part_size: self.len(&s.part_size, &format!("{at}.part_size")),
            info,
        }))
    }
}

/// What a dock starts with: its `part` children, each once. A part's own
/// `fixed` and `size` give its default size; a size that isn't in pixels
/// leaves it to share what's left. A dock without parts has an empty split,
/// which `prune` reads as nothing.
fn dock_defaults(dir: Dir, children: &[Node]) -> Tree {
    defaults_in(dir, children, &mut BTreeSet::new())
}

/// True when `node` may sit in a dock: a part, or a split of parts.
fn dock_item(node: &Node) -> bool {
    match node.what {
        What::Part(_) => true,
        What::Box => node.split.is_some() && node.dock.is_none() && node.children.iter().all(dock_item),
        _ => false,
    }
}

/// The tree `children` start a split along `dir` with; `names` are the parts
/// placed so far, so each goes in once.
fn defaults_in(dir: Dir, children: &[Node], names: &mut BTreeSet<&'static str>) -> Tree {
    let mut items: Vec<(Tree, Size)> = children
        .iter()
        .filter_map(|c| {
            let tree = match (&c.what, c.split) {
                (What::Part(p), _) => names.insert(p).then(|| Tree::Part((*p).to_owned()))?,
                (What::Box, Some(axis)) if c.dock.is_none() => {
                    let inner = if axis == Axis::Horizontal { Dir::Row } else { Dir::Column };
                    match defaults_in(inner, &c.children, names) {
                        Tree::Split(_, items) if items.is_empty() => return None,
                        t => t,
                    }
                },
                _ => return None,
            };
            let fixed = c.panel.fixed.is_some();
            let size = match c.panel.size {
                Some(AbsoluteLength::Pixels(px)) if fixed => Size::Px(f32::from(px)),
                _ => Size::Auto,
            };
            Some((tree, size))
        })
        .collect();
    match items.len() {
        1 => items.remove(0).0,
        _ => Tree::Split(dir, items),
    }
}

/// Where the bundled icon `name` is.
pub(crate) fn icon_path(name: &str) -> SharedString {
    format!("icons/{name}.svg").into()
}

/// Whether `name` is a bundled icon: one the app's assets hold (the Lucide
/// names gpui-kit knows include many that aren't embedded and draw nothing).
fn icon_exists(name: &str) -> bool {
    use gpui_kit::AssetSource;
    matches!(crate::file_icons::AppAssets.load(&icon_path(name)), Ok(Some(_)))
}

/// `parts` with the values `get` gives put in.
fn fill_parts(parts: &[Part], get: &dyn Fn(&str) -> Option<Value>) -> String {
    parts
        .iter()
        .map(|p| match p {
            Part::Lit(t) => t.to_string(),
            Part::Var(v) => get(v).map(|v| v.text().to_string()).unwrap_or_default(),
        })
        .collect()
}

fn parts(text: &str) -> Vec<Part> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else { break };
        if start > 0 {
            out.push(Part::Lit(rest[..start].to_owned().into()));
        }
        out.push(Part::Var(rest[start + 1..start + len].trim().to_owned()));
        rest = &rest[start + len + 1..];
    }
    if !rest.is_empty() {
        out.push(Part::Lit(rest.to_owned().into()));
    }
    out
}

#[cfg(test)]
mod shared_tests {
    use super::{Cond, HashMap, Scope, Value, draw, shared};

    #[test]
    fn a_shared_value_reaches_any_scope_and_a_views_own_goes_over_it() {
        let shared: shared::Values = HashMap::from([("caffeine_on", true.into()), ("monitor", true.into())]);
        let scope = Scope::new("t").var("monitor", false);
        let outer = [&shared];
        let get = draw::lookup(&scope, &outer);
        assert!(matches!(get("caffeine_on"), Some(Value::Bool(true))));
        assert!(matches!(get("monitor"), Some(Value::Bool(false))));
    }

    #[test]
    fn a_condition_compares_text() {
        let scope = Scope::new("t").var("part", "explorer");
        let get = draw::lookup(&scope, &[]);
        let holds = |c: &str| Cond::parse(c).unwrap().holds(&get);
        assert!(holds(r#"part == "explorer""#));
        assert!(!holds(r#"part == "changes""#));
        assert!(holds(r#"part != "changes""#));
        assert!(holds(r#"missing != "changes""#));
    }
}

#[cfg(test)]
mod tests {
    use super::{BTreeMap, Cond, HashMap, Part, Props, Spec, Value, builtin, compile, parts, style};

    #[test]
    fn conditions() {
        let vars: HashMap<&str, Value> =
            [("focused", Value::Bool(true)), ("tabs", Value::Num(3.)), ("title", Value::Text("".into()))].into();
        let get = |n: &str| vars.get(n).cloned();
        let holds = |c: &str| Cond::parse(c).unwrap().holds(&get);
        assert!(holds("focused"));
        assert!(!holds("!focused"));
        assert!(holds("tabs > 1 && focused"));
        assert!(!holds("tabs > 3"));
        assert!(holds("title || tabs >= 3"));
        assert!(!holds("title"));
        assert!(!holds("missing"));
        assert!(Cond::parse("a b").is_err());
    }

    #[test]
    fn agent_times() {
        use std::time::Duration;
        let (w, a) = (crate::agents::working_label, crate::agents::ago_label);
        assert_eq!([w(Duration::from_secs(12)), w(Duration::from_secs(185)), w(Duration::from_secs(3900))], ["12s", "3m", "1h 5m"]);
        assert_eq!([a(Duration::from_secs(30)), a(Duration::from_secs(300)), a(Duration::from_secs(3 * 3600))], ["now", "5m", "3h"]);
        assert_eq!(a(Duration::from_secs(2 * 86400 + 5)), "2d");
    }

    #[test]
    fn text_parts() {
        let p = parts("Settings: {error}!");
        assert!(matches!(&p[..], [Part::Lit(a), Part::Var(v), Part::Lit(b)] if a == "Settings: " && v == "error" && b == "!"));
    }

    #[test]
    fn builtin_templates_read_cleanly() {
        let over = style::Overrides::default();
        let theme = gpui_kit::component::ThemeColor::default();
        let props = Props::new(&over, &theme, std::path::Path::new(""));
        let mut problems = vec![];
        let t = compile(&builtin(), &props, &mut problems);
        assert_eq!(problems, Vec::<String>::new());
        assert!(t.nodes.contains_key("window") && t.nodes.contains_key("pane"));
    }

    #[test]
    fn builtin_has_side_docks() {
        let (t, problems) = compiled(super::BUILTIN);
        assert_eq!(problems, Vec::<String>::new());
        let docks = t.docks("workspace");
        let names: Vec<&str> = docks.iter().map(|d| d.name.as_str()).collect();
        // The agents panel on the left, as T3 Code's sidebar; the panes in the middle, usage and system in a row
        // under them; every other panel a tab on the right.
        assert_eq!(names, ["start", "main", "right"]);
        let a = crate::arrange::Arrangement::defaults("workspace/main+right+start", &docks);
        // Each panel but those on the right in a group of its own.
        assert_eq!(
            a.encode(),
            "group-1=agents;group-2=panes;group-3=usage;group-4=system;group-5=workspace_status;\
             main=[c group-2@- [r group-3@- group-4@- group-5@-]@32px];right=[s *explorer changes scratches shells services history];start=group-1;\
             g:group-1=grid;g:group-2=grid;g:group-3=grid;g:group-4=grid;g:group-5=grid"
        );
        assert_eq!(crate::arrange::Arrangement::decode(&a.key, &a.encode()), Some(a));
        assert_eq!(t.dock_strip("workspace", "right").as_deref(), Some("right"));
    }

    #[test]
    fn panel_header_template_compiles() {
        let (t, problems) = compiled(super::BUILTIN);
        assert_eq!(problems, Vec::<String>::new());
        assert!(t.is_handle("panel_header"));
        // Each panel's use site gives the header its element, and `$element` in its style.
        for name in ["explorer.header", "changes.header", "scratches.header"] {
            let n = &t.nodes[name];
            assert!(t.is_handle(name), "{name}");
            assert_eq!(n.element, name);
            assert!(n.children[1].style.contains_key("gap"), "{name}");
        }
    }

    #[test]
    fn mistakes_are_reported() {
        let over = style::Overrides::default();
        let theme = gpui_kit::component::ThemeColor::default();
        let props = Props::new(&over, &theme, std::path::Path::new(""));
        let specs: BTreeMap<String, Spec> = serde_json::from_str(
            r#"{"a": {"slot": "nope", "children": [{"use": "b"}, {"use": "a"}, {"layout": "diagonal"}, {"element": "x"},
                {"part": "nope"}, {"dock": "d", "split": "row", "zones": ["middle"], "strip": "left"}, {"dock": "d2", "strip": "right"},
                {"dock": "d3", "split": "row", "accepts": ["panel"], "strip": "left",
                    "children": [{"children": [{"part": "explorer"}]}, {"slot": "center"}, {"part": "changes"}]}]}}"#,
        )
        .unwrap();
        let mut problems = vec![];
        compile(&specs, &props, &mut problems);
        assert_eq!(problems.len(), 12, "{problems:?}");
        assert!(
            problems.iter().any(|p| p.ends_with("children.7.children.0: a dock holds only parts, and splits of parts")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.ends_with("children.7.children.1: a dock holds only parts, and splits of parts")),
            "{problems:?}"
        );
    }

    #[test]
    fn drag_reads_the_docks_values() {
        let (t, problems) = compiled(
            r#"{"w": {"dock": "d", "split": "row", "accepts": ["panel"], "strip": "left",
                "children": [{"part": "explorer", "drag": "explorer && !busy"}, {"part": "changes"}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let scope = || super::Scope::new("w").var("explorer", true);
        assert!(t.pinned(&scope()).is_empty());
        assert_eq!(t.pinned(&scope().var("busy", true)), ["explorer"].into());
        // The header's own values (`part`, `title`) don't count.
        assert_eq!(t.pinned(&super::Scope::new("h").var("part", "explorer")), ["explorer"].into());
    }

    #[test]
    fn float_reads_the_docks_values() {
        let (t, problems) = compiled(
            r#"{"w": {"dock": "d", "split": "row", "accepts": ["panel"], "strip": "left",
                "children": [{"part": "explorer", "float": "!busy"}, {"part": "changes", "float": false}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(t.grounded(&super::Scope::new("w")), ["changes"].into());
        assert_eq!(t.grounded(&super::Scope::new("w").var("busy", true)), ["changes", "explorer"].into());
    }

    #[test]
    fn window_reads_the_docks_values() {
        let (t, problems) = compiled(
            r#"{"w": {"dock": "d", "split": "row", "accepts": ["panel"], "strip": "left",
                "children": [{"part": "explorer", "window": "!busy"}, {"part": "changes", "window": false}, {"part": "scratches"}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(t.windowless(&super::Scope::new("w")), ["changes"].into());
        assert_eq!(t.windowless(&super::Scope::new("w").var("busy", true)), ["changes", "explorer"].into());
        let (_, problems) = compiled(
            r#"{"w": {"dock": "d", "split": "row", "accepts": ["panel"], "strip": "left", "children": [{"part": "explorer", "window": 3}]}}"#,
        );
        assert_eq!(problems, ["templates.w.children.0.window: true, false or a condition".to_string()]);
    }

    #[test]
    fn dock_without_strip_is_reported() {
        let (_, problems) = compiled(r#"{"w": {"dock": "d", "split": "row", "accepts": ["panel"], "children": [{"part": "explorer"}]}}"#);
        assert_eq!(problems, ["templates.w: dock \"d\" has no strip".to_string()]);
    }

    #[test]
    fn an_empty_dock_round_trips() {
        let (t, problems) = compiled(r#"{"w": {"dock": "d", "split": "row", "accepts": ["panel"], "strip": "left"}}"#);
        assert_eq!(problems, Vec::<String>::new());
        let a = crate::arrange::Arrangement::defaults("w/d", &t.docks("w"));
        assert_eq!(a.encode(), "d=");
        assert_eq!(crate::arrange::Arrangement::decode(&a.key, &a.encode()), Some(a));
    }

    fn compiled(json: &str) -> (super::Templates, Vec<String>) {
        let over = style::Overrides::default();
        let theme = gpui_kit::component::ThemeColor::default();
        let props = Props::new(&over, &theme, std::path::Path::new(""));
        let specs: BTreeMap<String, Spec> = serde_json::from_str(json).unwrap();
        let mut problems = vec![];
        let t = compile(&specs, &props, &mut problems);
        (t, problems)
    }

    fn compiled_with(json: &str, animations: &str, actors: &str) -> (super::Templates, Vec<String>) {
        let over = style::Overrides::default();
        let theme = gpui_kit::component::ThemeColor::default();
        let dir = std::env::temp_dir().join(format!("tern-motion-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), b"x").unwrap();
        let props = Props::new(&over, &theme, &dir);
        let specs: BTreeMap<String, Spec> = serde_json::from_str(json).unwrap();
        let animations: super::RawAnimations = serde_json::from_str(animations).unwrap();
        let actors: BTreeMap<String, super::ActorSpec> = serde_json::from_str(actors).unwrap();
        let defs = super::Defs { animations: Some(&animations), actors: Some(&actors) };
        let mut problems = vec![];
        let t = super::compile_with(&specs, &defs, &props, &mut problems);
        (t, problems)
    }

    const PULSE: &str = r#"{"pulse": {"0%": {"opacity": 1, "scale": 1}, "50%, 80%": {"opacity": 0.5, "scale": 1.1, "translate_x": 3},
        "to": {"opacity": 1}}}"#;

    #[test]
    fn animations_transitions_and_events_compile() {
        let (t, problems) = compiled_with(
            r##"{"w": {"children": [
                {"text": "a", "animation": "pulse 1.2s infinite ease-in-out 0.5s alternate both"},
                {"text": "b", "animation": {"name": "pulse", "duration": 2, "iteration": 3, "easing": "steps(4)", "play": "hover"}},
                {"text": "c", "animation": ["pulse 1s", {"name": "pulse", "delay": 1}]},
                {"text": "d", "transition": "background 0.15s ease-out, opacity 200ms 50ms", "states": {"hover": {"background": "#fff"}}},
                {"text": "e", "transition": [{"property": "all", "duration": 0.3}], "on": {"click": "pulse 0.3s", "hover": "pulse", "appear": "pulse"}}
            ]}}"##,
            PULSE,
            "{}",
        );
        assert_eq!(problems, Vec::<String>::new());
        let kids = &t.nodes["w"].children;
        let m = |i: usize| kids[i].motion.clone().unwrap();
        let a = &m(0).anims[0];
        assert_eq!((a.duration, a.delay, a.iterations), (1.2, 0.5, f64::INFINITY));
        assert_eq!(a.direction, super::motion::Direction::Alternate);
        assert_eq!(a.fill, super::motion::Fill::Both);
        assert_eq!(a.easing, super::motion::Easing::parse("ease-in-out").unwrap());
        let b = &m(1).anims[0];
        assert_eq!((b.duration, b.iterations, b.easing), (2., 3., super::motion::Easing::Steps(4)));
        assert!(b.play.is_some() && m(1).tracks_hover());
        assert_eq!(m(2).anims.len(), 2);
        let d = m(3);
        assert_eq!(d.trans.len(), 2);
        assert_eq!((d.trans[0].prop, d.trans[0].duration), (Some("background"), 0.15));
        assert_eq!((d.trans[1].prop, d.trans[1].duration, d.trans[1].delay), (Some("opacity"), 0.2, 0.05));
        let e = m(4);
        assert_eq!((e.click.len(), e.hover.len(), e.appear.len(), e.trans[0].prop), (1, 1, 1, None));
        assert!(t.nodes["w"].moving_below && !kids[0].children.iter().any(|c| c.moving_below));
        // The keyframes: "50%, 80%" is two stops; the transform keys are channels.
        let kf = &a.kf;
        let base = |_: super::motion::Chan| None;
        let at = kf.sample(0.5, &base);
        assert_eq!(at.get(&super::motion::Chan::Tx), Some(&crate::style::Val::Num(3.)));
        assert_eq!(at.get(&super::motion::Chan::Scale), Some(&crate::style::Val::Num(1.1)));
        assert_eq!(kf.sample(0.8, &base).get(&super::motion::Chan::Tx), Some(&crate::style::Val::Num(3.)));
    }

    #[test]
    fn motion_mistakes_are_reported() {
        let (t, problems) = compiled_with(
            r#"{"w": {"children": [
                {"text": "a", "animation": "nope 1s"},
                {"text": "b", "animation": "1s"},
                {"text": "c", "animation": {"name": "pulse", "duration": -1, "direction": "sideways", "fill": "x", "easing": "bouncy", "speed": 3}},
                {"text": "d", "transition": "colour 1s"},
                {"text": "e", "transition": "opacity 1s wobble"},
                {"text": "f", "on": {"tap": "pulse"}},
                {"button": "g", "animation": "pulse 1s"},
                {"text": "h", "animation": {"name": "pulse", "play": "a &&"}}
            ]}}"#,
            r#"{"pulse": {"0%": {"opacity": 1, "wobble": 2}, "sideways": {"opacity": 1}, "50%": {"translate_x": "far"}}, "empty": {}}"#,
            "{}",
        );
        for want in [
            "animations.pulse: \"sideways\" is not from, to or a percent",
            "animations.pulse.0%: no property \"wobble\"",
            "animations.pulse.50%.translate_x: a number",
            "animations.empty: no keyframes",
            "templates.w.children.0.animation: no animation \"nope\" (there are: drop-in, empty, fade-in, pulse, rise-in, rise-in-small, slide-in, stash-count-in, stash-pulse-count, stash-pulse-row)",
            "templates.w.children.1.animation: an animation needs a name",
            "templates.w.children.2.animation.duration: seconds",
            "templates.w.children.2.animation.direction: one of normal",
            "templates.w.children.2.animation.fill: one of none",
            "templates.w.children.2.animation.easing: \"bouncy\" is not an easing",
            "templates.w.children.2.animation.speed: an animation takes name",
            "templates.w.children.3.transition: no property \"colour\"",
            "templates.w.children.4.transition: \"wobble\" is not an easing",
            "templates.w.children.5.on.tap: an event is one of appear, click, hover",
            "templates.w.children.6: a button, switch or checkbox doesn't take animation, transition or on",
            "templates.w.children.7.animation.play",
        ] {
            assert!(problems.iter().any(|p| p.contains(want)), "{want}\n{problems:#?}");
        }
        // What could be read still draws.
        assert!(t.nodes["w"].children[2].motion.is_some());
    }

    #[test]
    fn images_and_actors_compile() {
        let (t, problems) = compiled_with(
            r#"{"w": {"children": [
                {"image": "a.png", "style": {"width": 10, "height": 10}},
                {"image": "gone.png"},
                {"actor": "bunny"},
                {"actor": "ghost"},
                {"image": "a.png", "actor": "bunny"}
            ]}}"#,
            "{}",
            r#"{"bunny": {"looks": {"sit": {"image": "a.png"}}}}"#,
        );
        assert!(matches!(t.nodes["w"].children[0].what, super::What::Image(_)));
        assert!(matches!(&t.nodes["w"].children[2].what, super::What::Actor(n) if n.as_ref() == "bunny"));
        assert!(t.nodes["w"].moving_below);
        assert_eq!(problems.len(), 3, "{problems:#?}");
        assert!(problems[0].starts_with("templates.w.children.1.image: no file "));
        assert!(problems[1].contains("templates.w.children.3.actor: no actor \"ghost\" (there are: bunny)"));
        assert!(problems[2].contains("a node is one of"));
    }

    #[test]
    fn the_center_dock_holds_the_panes() {
        let (t, problems) = compiled(
            r#"{"w": {"split": "row", "children": [
                {"dock": "left", "split": "column", "strip": "left", "accepts": ["panel"], "zones": ["edges", "stack"],
                 "children": [{"part": "explorer"}]},
                {"dock": "center", "accepts": ["pane"], "zones": ["edges"]}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(t.pane_dock("w"), super::PaneDock { panes: true, edges: true, stack: false, parts: std::sync::Arc::new([]) });
        // Not one of the arrangement's docks: stored arrangements keep their key.
        assert_eq!(t.docks("w").iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["left"]);
        assert!(t.nodes["w"].children[1].is_bare());
        // Without one, tabs split and join panes as before.
        assert_eq!(t.pane_dock("nope"), super::PaneDock::default());

        let (_, problems) = compiled(r#"{"w": {"dock": "center", "accepts": ["panel"], "zones": ["before"], "split": "row"}}"#);
        assert_eq!(problems.len(), 2, "{problems:?}");
        // Panels among the panes: on a pane's side only.
        let (t, problems) = compiled(r#"{"w": {"dock": "center", "accepts": ["pane", "explorer"], "zones": ["edges", "stack"]}}"#);
        assert_eq!(problems, Vec::<String>::new());
        let dock = t.pane_dock("w");
        assert!(dock.takes("explorer", "panel") && !dock.takes("changes", "panel") && !dock.takes("pane:1", "pane"));
    }

    #[test]
    fn docks_and_parts_compile() {
        let (t, problems) = compiled(
            r#"{"w": {"split": "row", "children": [{"dock": "left", "split": "column", "accepts": ["panel"],
                "zones": ["before", "after"], "strip": "left",
                "children": [{"part": "explorer"}, {"part": "scratches"}]}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let docks = t.docks("w");
        assert_eq!(docks.len(), 1);
        assert_eq!(docks[0].name, "left");
        assert_eq!(docks[0].accepts, ["panel"]);
        let a = crate::arrange::Arrangement::defaults("w/left", &docks);
        assert_eq!(a.encode(), "left=[c explorer@- scratches@-]");
        assert!(t.parts().contains(&("explorer", "panel".to_string())));
        assert!(t.part("scratches").is_some() && t.part("changes").is_none());
    }

    #[test]
    fn fixed_part_size_is_a_default() {
        let (t, problems) = compiled(
            r#"{"w": {"dock": "left", "split": "column", "accepts": ["panel"], "strip": "left",
                "children": [{"part": "explorer"}, {"part": "scratches", "fixed": true, "size": 220}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let a = crate::arrange::Arrangement::defaults("w/left", &t.docks("w"));
        assert_eq!(a.encode(), "left=[c explorer@- scratches@220px]");
    }

    #[test]
    fn part_placed_twice_is_reported() {
        let (t, problems) = compiled(
            r#"{"w": {"children": [
                {"dock": "a", "split": "column", "accepts": ["panel"], "strip": "left", "children": [{"part": "explorer"}]},
                {"dock": "b", "split": "column", "accepts": ["panel"], "strip": "right", "children": [{"part": "explorer"}]}]}}"#,
        );
        assert_eq!(problems.iter().filter(|p| p.contains("placed twice")).count(), 1, "{problems:?}");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(t.parts().iter().filter(|(n, _)| *n == "explorer").count(), 1);
        let docks = t.docks("w");
        assert_eq!(crate::arrange::Arrangement::defaults("w/a+b", &docks).encode(), "a=explorer;b=");
        assert!(!docks[1].defaults.has("explorer"));

        // Twice in one dock: the dock starts with it once.
        let (t, problems) = compiled(
            r#"{"w": {"dock": "a", "split": "column", "accepts": ["panel"], "strip": "left",
                "children": [{"part": "explorer"}, {"part": "changes"}, {"part": "explorer"}]}}"#,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(crate::arrange::Arrangement::defaults("w/a", &t.docks("w")).encode(), "a=[c explorer@- changes@-]");
    }

    #[test]
    fn part_and_dock_used_twice_are_reported() {
        let (t, problems) = compiled(
            r#"{"w": {"children": [{"use": "p"}, {"use": "p"}]},
                "p": {"children": [{"part": "explorer"},
                    {"dock": "d", "split": "column", "accepts": ["panel"], "strip": "left", "children": [{"part": "changes"}]}]}}"#,
        );
        assert_eq!(problems.iter().filter(|p| p.contains("part \"explorer\" placed twice")).count(), 1, "{problems:?}");
        assert_eq!(problems.iter().filter(|p| p.contains("part \"changes\" placed twice")).count(), 1, "{problems:?}");
        assert_eq!(problems.iter().filter(|p| p.contains("dock \"d\" placed twice")).count(), 1, "{problems:?}");
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert_eq!(t.docks("w").len(), 1);
        assert_eq!(t.parts().len(), 2);
    }

    #[test]
    fn part_keeps_its_use_site_settings() {
        let (t, problems) = compiled(
            r#"{"w": {"children": [{"use": "sc", "fixed": true, "size": 220, "min": 90, "kind": "tool"}]},
                "sc": {"part": "scratches"}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let n = t.part("scratches").unwrap();
        assert!(n.panel.fixed.is_some() && n.panel.size.is_some() && n.panel.min.is_some());
        assert_eq!(t.parts(), [("scratches", "tool".to_string())]);
    }

    #[test]
    fn widgets_are_parts_even_when_a_theme_leaves_them_out() {
        // A theme's own workspace, without the flag and without some widgets.
        let (t, problems) = compiled(
            r#"{"workspace": {"dock": "d", "split": "column", "strip": "right", "accepts": ["panel"],
                "children": [{"part": "usage"}, {"part": "changes"}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert!(t.is_widget("usage") && t.is_widget("system") && t.is_widget("workspace_status"));
        assert!(!t.is_widget("changes"));
        assert_eq!(t.widgets(), vec!["usage", "system", "workspace_status"]);
        assert_eq!(t.kind_of("workspace_status"), Some("panel"));
        assert!(t.part("system").is_some());
        // They default to the dock that holds the theme's other widgets.
        let d = t.docks("workspace").into_iter().find(|d| d.name == "d").unwrap();
        assert!(d.defaults.has("system") && d.defaults.has("workspace_status"));
        // Only the workspace's: other templates get no parts they don't place.
        let (t, _) = compiled(r#"{"w": {"children": [{"part": "changes"}]}}"#);
        assert!(t.part("system").is_none());
    }

    #[test]
    fn widget_flag_marks_parts() {
        let (t, problems) = compiled(
            r#"{"w": {"children": [{"use": "u", "widget": true}, {"part": "changes"}]},
                "u": {"part": "usage"}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert!(t.is_widget("usage"));
        assert!(!t.is_widget("changes"));
        assert!(!t.is_widget("nothing"));
        assert_eq!(t.widgets(), vec!["usage"]);
    }

    #[test]
    fn icons_and_buttons_compile() {
        let (t, problems) = compiled(
            r#"{"w": {"children": [
                {"icon": "plus"}, {"icon": "{icon}"},
                {"button": "go", "icon": "close", "label": "Go {n}", "tooltip": "Go", "size": "xsmall", "variant": "primary",
                    "selected": "on", "disabled": false, "loading": "busy"}]}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let kids = &t.nodes["w"].children;
        assert!(matches!(kids[0].what, super::What::Icon(_)));
        let super::What::Button(b) = &kids[2].what else { panic!("not a button") };
        assert_eq!(b.frame, "go");
        assert!(matches!(b.size, super::ButtonSize::XSmall) && matches!(b.variant, super::Variant::Primary));
        assert!(b.loading.is_some());
        // A button's size is no panel size.
        assert!(kids[2].panel.size.is_none());
    }

    #[test]
    fn side_panel_buttons_and_rows_compile() {
        let (t, problems) = compiled(super::BUILTIN);
        assert_eq!(problems, Vec::<String>::new());
        for name in ["explorer", "changes", "scratches"] {
            let n = &t.nodes[&format!("{name}.header.buttons")];
            assert!(n.children.iter().all(|c| matches!(c.what, super::What::Button(_))), "{name}");
        }
        for name in ["explorer.row", "changes.repo", "changes.file", "scratches.row"] {
            let n = &t.nodes[name];
            assert_eq!(n.frame.as_deref(), Some("row"), "{name}");
            assert!(n.holes.iter().any(|h| h.0 == "padding_left"), "{name}");
        }
        // The explorer's name is never cut: the list scrolls sideways instead.
        assert!(t.nodes["explorer.row"].children.iter().any(|c| c.nowrap && c.grow.is_some()));
    }

    /// A menu's entries, written short: `-` a separator, `"x"` a label,
    /// `name:label` an item (`[x]` checked, `(off)` disabled), `label>[...]` a submenu.
    fn shown(entries: &[super::menu::Entry]) -> Vec<String> {
        use super::menu::Entry;
        entries
            .iter()
            .map(|e| match e {
                Entry::Separator => "-".to_owned(),
                Entry::Label(t) => format!("\"{t}\""),
                Entry::Item(i) => format!(
                    "{}:{}{}{}{}",
                    i.frame,
                    i.label,
                    if i.checked { " [x]" } else { "" },
                    if i.disabled { " (off)" } else { "" },
                    i.index.map(|n| format!(" #{n}")).unwrap_or_default()
                ),
                Entry::Submenu { label, entries } => format!("{label}>{:?}", shown(entries)),
            })
            .collect()
    }

    #[test]
    fn menus_are_entries() {
        let (t, problems) = compiled(
            r#"{
                "menu.m": { "children": [
                    { "separator": true },
                    { "action": "a::Open", "label": "Open" },
                    { "separator": true, "when": "many" },
                    { "separator": true },
                    { "button": "cut", "label": "Cut", "when": "many" },
                    { "button": "paste", "label": "Paste", "disabled": "!clip", "selected": true },
                    { "text": "Pick" },
                    { "each": "kinds", "item": { "button": "new", "label": "{label} .{ext}" } },
                    { "label": "More", "children": [{ "separator": true }, { "use": "menu.sub" }] },
                    { "separator": true }
                ]},
                "menu.sub": { "children": [{ "button": "x", "label": "X {n}" }] }
            }"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let kinds = vec![
            super::Scope::default().var("label", "Text").var("ext", "txt"),
            super::Scope::default().var("label", "Rust").var("ext", "rs"),
        ];
        let scope = super::Scope::new("m").var("many", false).var("clip", false).var("n", 2usize).list("kinds", kinds);
        assert_eq!(
            shown(&t.menu("menu.m", scope, &HashMap::new())),
            ["a::Open:Open", "-", "paste:Paste [x] (off)", "\"Pick\"", "new:Text .txt #0", "new:Rust .rs #1", "More>[\"x:X 2\"]",]
        );
    }

    #[test]
    fn switch_compiles() {
        let (t, problems) = compiled(
            r#"{"s": { "children": [
                { "switch": "on", "selected": "active", "disabled": "last", "tooltip": "{tip}" },
                { "switch": "bad", "icon": "plus", "button": "x" }
            ]}}"#,
        );
        assert_eq!(
            problems,
            [
                "templates.s.children.1: a node is one of slot, part, text, each, use, icon, image, actor, ring, button, switch, checkbox and separator",
                "templates.s.children.1.icon: a switch doesn't take it",
            ]
        );
        let super::What::Button(b) = &t.nodes["s"].children[0].what else { panic!("not a switch") };
        assert!(b.switch && b.frame == "on" && b.selected.is_some() && b.disabled.is_some());
    }

    #[test]
    fn checkbox_compiles() {
        let (t, problems) = compiled(
            r#"{"s": { "children": [
                { "checkbox": "skip", "label": "Don't ask again", "selected": "skipped" },
                { "checkbox": "bad", "variant": "primary" }
            ]}}"#,
        );
        assert_eq!(problems, ["templates.s.children.1.variant: a checkbox doesn't take it"]);
        let super::What::Button(b) = &t.nodes["s"].children[0].what else { panic!("not a checkbox") };
        assert!(b.checkbox && !b.switch && b.frame == "skip" && b.label.is_some() && b.selected.is_some());
    }

    #[test]
    fn menu_problems() {
        let (t, problems) = compiled(
            r#"{"menu.m": { "children": [
                { "label": "Lost" },
                { "separator": true, "text": "x" },
                { "action": "a::Gone", "label": "Gone" },
                { "action": "a::Open", "label": "Open" }
            ]}}"#,
        );
        assert_eq!(
            problems,
            [
                "templates.menu.m.children.0.label: only a button or a submenu takes it",
                "templates.menu.m.children.1: a node is one of slot, part, text, each, use, icon, image, actor, ring, button, switch, checkbox and separator",
            ]
        );
        let mut problems = vec![];
        t.check_actions(&["a::Open"], &mut problems);
        assert_eq!(problems, ["templates.menu.m.children.2.action: no action \"a::Gone\""]);
    }

    #[test]
    fn a_button_opening_a_menu_names_one_that_is() {
        let (t, problems) = compiled(
            r#"{"bar": { "children": [
                { "button": "file", "menu": "m", "label": "File" },
                { "button": "edit", "menu": "gone", "label": "Edit" }
            ]}, "menu.m": { "children": [{ "action": "a::Open", "label": "Open" }] }}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let mut problems = vec![];
        t.check_actions(&["a::Open"], &mut problems);
        assert_eq!(problems, ["templates.bar.children.1.menu: no template \"menu.gone\""]);
    }

    #[test]
    fn file_header_and_terminal_compile() {
        let (t, problems) = compiled(super::BUILTIN);
        assert_eq!(problems, Vec::<String>::new());
        let frames: Vec<&str> = t.nodes["file_header"]
            .children
            .iter()
            .filter_map(|c| match &c.what {
                super::What::Button(b) => Some(b.frame.as_str()),
                _ => None,
            })
            .collect();
        for f in ["preview", "diff", "open_external"] {
            assert!(frames.contains(&f), "{f}");
        }
        // The terminal's box takes its background from the code (the palette's, with its opacity).
        let n = &t.nodes["terminal"];
        assert_eq!(n.frame.as_deref(), Some("terminal"));
        assert!(n.holes.iter().any(|h| h.0 == "background"));
        assert!(matches!(&n.children[0].what, super::What::Slot(s) if *s == "grid"));
    }

    #[test]
    fn nowrap_is_no_bare_slot() {
        let (t, problems) = compiled(r#"{"w": {"children": [{"slot": "icon", "nowrap": true}, {"slot": "icon"}]}}"#);
        assert_eq!(problems, Vec::<String>::new());
        let kids = &t.nodes["w"].children;
        assert!(!kids[0].is_bare() && kids[1].is_bare());
    }

    #[test]
    fn any_box_takes_a_background_image() {
        let (_, problems) = compiled(
            r#"{"w": {"style": {"background_image": "$welcome.background_image", "background_image_fit": "contain",
                "background_image_opacity": 0.5}}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
    }

    #[test]
    fn icon_and_button_mistakes_are_reported() {
        let (_, problems) = compiled(
            r#"{"w": {"children": [{"icon": "no-such-icon"}, {"label": "x"}, {"button": "b", "size": 12, "variant": "loud"},
                {"icon": "plus", "text": "x"}]}}"#,
        );
        assert_eq!(problems.len(), 5, "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("no icon \"no-such-icon\"")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("only a button or a submenu takes it")), "{problems:?}");
    }

    #[test]
    fn values_fill_style_holes() {
        let (t, problems) = compiled(
            r#"{"w": {"element": "pane_tab_bar.tab", "style": {"background": "{color}", "height": "{h}"},
                "states": {"active": {"element": "pane_tab_bar.tab_active"}, "hover && !active": {"text": "{fg}"},
                    "hover:row": {"opacity": 1}}}}"#,
        );
        assert_eq!(problems, Vec::<String>::new());
        let n = &t.nodes["w"];
        assert_eq!(n.holes.len(), 2);
        assert!(!n.style.contains_key("background"));
        let active = n.states.iter().find(|s| s.hover.is_none()).unwrap();
        // The element's set properties, as values.
        assert!(active.props.contains_key("background") && active.props.contains_key("text"), "{:?}", active.props);
        let hover = n.states.iter().find(|s| s.hover.as_deref() == Some("")).unwrap();
        assert!(hover.when.is_some() && hover.holes.len() == 1);
        assert!(n.states.iter().any(|s| s.hover.as_deref() == Some("row") && s.when.is_none()));
        assert_eq!(super::Value::Num(3.).val(style::Kind::Len), Some(style::Val::Len(gpui_kit::px(3.).into())));
        assert_eq!(super::Value::Text("x".into()).val(style::Kind::Color), None);
    }

    #[test]
    fn position_takes_values_from_the_code() {
        let (t, problems) = compiled(r#"{"w": {"position": {"top": "{y}", "right": 8}}, "bad": {"position": {"left": "{a b}"}}}"#);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("bad.position.left"), "{problems:?}");
        let get = |name: &str| (name == "y").then_some(super::Value::Num(12.));
        let placed = super::draw::place(&t.nodes["w"], &get).unwrap();
        assert_eq!(placed[0], Some(gpui_kit::px(12.).into()));
        assert_eq!(placed[1], Some(gpui_kit::px(8.).into()));
        assert_eq!((placed[2], placed[3]), (None, None));
        // A value the code doesn't give leaves that edge unset.
        let placed = super::draw::place(&t.nodes["w"], &|_| None).unwrap();
        assert_eq!(placed[0], None);
    }

    #[test]
    fn hover_in_an_or_is_reported() {
        let (_, problems) = compiled(r#"{"w": {"states": {"hover || a": {"opacity": 1}, "hover && hover:g": {"opacity": 1}}}}"#);
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn dock_without_accepts_is_reported() {
        let (_, problems) = compiled(r#"{"w": {"dock": "d", "split": "row", "strip": "left"}}"#);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("accepts"));
    }
}
