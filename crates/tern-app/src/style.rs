//! How each part of the window looks. Every element Tern draws (a panel, a
//! row, a bar) has its own properties: sizes, paddings, colors, a
//! background image. Out of the box most of them point at a shared token
//! (`$row_height`, `$bar_background`) or a theme color (`$muted.foreground`),
//! so the window is consistent; a theme can give any one element its
//! own value, or point several at a token of the user's own to keep them
//! alike ([`crate::settings`] reads `tokens` and `elements`).
//!
//! A value is a number (logical pixels), `"0.875rem"` (scales with the UI
//! font size), `"auto"` for a size (the content's, also where the element
//! sets one), a color (`#rrggbb`, `#rrggbbaa`, `blue-500/50`,
//! `transparent`), plain text, or `$name`: a token, another element's
//! property (`$explorer.row.height`), or a theme color by its key. A color
//! `$name` takes `/NN` for NN% of its opacity (`$primary/15`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use gpui_kit::component::{ActiveTheme, Icon, ThemeColor, try_parse_color};
use gpui_kit::*;
use tern_fs::GitStatus;

/// What a property holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// A size: a number of pixels, `"12px"` or `"0.75rem"`.
    Len,
    Color,
    /// A plain number: a font weight, an opacity.
    Num,
    /// Text: a path, a choice like `cover`.
    Text,
}

use Kind::*;

/// A shared value: name, default, what it's for.
pub const TOKENS: &[(&str, &str, &str)] = &[
    ("bar_height", "30", "Every bar under the window title: panel headers, the file header, the vertical tabs' header"),
    ("row_height", "22", "A row in the explorer, changes and scratches"),
    ("indent", "14", "One level of nesting in a list"),
    ("radius", "6", "Corners of buttons, inputs and rows (also the component theme's `radius`)"),
    ("radius_lg", "8", "Corners of dialogs and popovers (the component theme's `radius_lg`)"),
    ("text_xs", "0.75rem", "Small text: panel titles, the status bar, details in rows"),
    ("text_sm", "0.875rem", "Row and tab text"),
    ("text", "$foreground", "Main text color"),
    ("text_muted", "$muted.foreground", "Secondary text color"),
    ("border", "$border", "Lines between parts"),
    ("bar_background", "$title_bar.background", "Window chrome: tool strips, status bar, menu bar"),
    ("tab_bar_background", "$background", "Tab bars and the file header"),
    ("panel_background", "$sidebar.background", "Explorer, changes, scratches"),
    ("row_hover", "$list.hover.background", "A row under the pointer"),
    ("row_selected", "$list.active.background", "A selected row"),
    ("git_added", "$success.background", "Untracked and added files"),
    ("git_modified", "$warning.background", "Modified and renamed files"),
    ("git_deleted", "$danger.background", "Deleted and conflicted files"),
];

/// A property: name, kind, default. An empty default leaves it unset: the
/// element looks as its code draws it until a value is given.
pub type Prop = (&'static str, Kind, &'static str);

/// An element: its name, what it is, its own properties (in groups, so
/// elements alike share them) with their defaults. Every element also has
/// all of [`BOX`].
pub struct Element {
    pub name: &'static str,
    pub about: &'static str,
    pub groups: &'static [&'static [Prop]],
}

impl Element {
    /// Its own properties, then those of [`BOX`] it doesn't redefine.
    pub fn props(&self) -> impl Iterator<Item = &'static Prop> + '_ {
        let own = self.groups.iter().flat_map(|g| g.iter());
        own.clone().chain(BOX.iter().filter(move |b| !self.groups.iter().any(|g| g.iter().any(|p| p.0 == b.0))))
    }

    pub(crate) fn prop(&self, name: &str) -> Option<&'static Prop> {
        self.props().find(|p| p.0 == name)
    }
}

/// What every element can set, unset unless the element gives a default.
/// `border_width` and the paddings, margins and radii by side or corner go
/// over the general one. `visible: 0` hides the element. `grow` is its
/// share of its parent's room, grown from nothing (a box's own `grow`, but
/// one the code can give: `"{used}"`). `text_transform`
/// (`uppercase`, `lowercase`, `capitalize`, `none`) applies to the labels
/// Tern writes (titles, tab names). `line_clamp` wraps text and cuts it
/// with an ellipsis after that many lines. `border_style` is `solid` or
/// `dashed`.
pub const BOX: &[Prop] = &[
    ("visible", Num, ""),
    ("grow", Num, ""),
    ("width", Len, ""),
    ("height", Len, ""),
    ("min_width", Len, ""),
    ("min_height", Len, ""),
    ("max_width", Len, ""),
    ("max_height", Len, ""),
    ("padding", Len, ""),
    ("padding_x", Len, ""),
    ("padding_y", Len, ""),
    ("padding_top", Len, ""),
    ("padding_right", Len, ""),
    ("padding_bottom", Len, ""),
    ("padding_left", Len, ""),
    ("margin", Len, ""),
    ("margin_x", Len, ""),
    ("margin_y", Len, ""),
    ("margin_top", Len, ""),
    ("margin_right", Len, ""),
    ("margin_bottom", Len, ""),
    ("margin_left", Len, ""),
    ("gap", Len, ""),
    ("radius", Len, ""),
    ("radius_top_left", Len, ""),
    ("radius_top_right", Len, ""),
    ("radius_bottom_right", Len, ""),
    ("radius_bottom_left", Len, ""),
    ("border_width", Len, ""),
    ("border_top_width", Len, ""),
    ("border_right_width", Len, ""),
    ("border_bottom_width", Len, ""),
    ("border_left_width", Len, ""),
    ("border", Color, ""),
    ("border_style", Text, ""),
    ("background", Color, ""),
    ("text", Color, ""),
    ("font_family", Text, ""),
    ("font_size", Len, ""),
    ("font_weight", Num, ""),
    ("italic", Num, ""),
    ("line_through", Num, ""),
    ("line_height", Len, ""),
    ("opacity", Num, ""),
    ("shadow", Text, ""),
    ("text_transform", Text, ""),
    ("line_clamp", Num, ""),
];

/// A template box's own properties: those of [`BOX`], of [`IMAGE`] (any
/// box can show an image behind its children), and of [`RING`] (for a
/// `ring`).
pub fn box_prop(name: &str) -> Option<&'static Prop> {
    BOX.iter().chain(IMAGE).chain(RING).find(|p| p.0 == name)
}

/// A template `ring`: its track's color, the width of its track and arc, and
/// how many seconds it takes to turn once (0 keeps it still). Its arc takes
/// its `text` color.
pub const RING: &[Prop] = &[("track", Color, ""), ("stroke_width", Len, ""), ("spin", Num, "")];

/// A container that can show an image behind its content: the file
/// (absolute, `~/…`, or relative to the config folder), how it fits
/// (`cover`, `contain`, `fill`, `scale_down`, `none`), and its opacity.
const IMAGE: &[Prop] = &[("background_image", Text, ""), ("background_image_fit", Text, "cover"), ("background_image_opacity", Num, "1")];

const PANEL: &[Prop] = &[("background", Color, "$panel_background")];

/// A panel's list of rows: rows sit inset from the panel's edges.
const LIST: &[Prop] = &[("padding_x", Len, "8")];

/// A list row, the same in each panel by default.
const ROW: &[Prop] = &[
    ("height", Len, "$row_height"),
    ("indent", Len, "$indent"),
    ("padding_left", Len, "6"),
    ("padding_right", Len, "8"),
    ("gap", Len, "4"),
    ("radius", Len, "$radius"),
    ("font_size", Len, "$text_sm"),
    ("detail_font_size", Len, "$text_xs"),
    ("text", Color, "$text"),
    ("detail_text", Color, "$text_muted"),
    ("hover_background", Color, "$row_hover"),
    ("selected_background", Color, "$row_selected"),
    ("selected_text", Color, ""),
    ("icon_size", Len, "16"),
    ("chevron_size", Len, "12"),
    ("chevron_color", Color, "$text_muted"),
];

/// A row of a side panel (explorer, changes, scratches, shells,
/// services), as the model picker's: rounded, a light hover.
const PANEL_ROW: &[Prop] = &[
    ("height", Len, "$row_height"),
    ("indent", Len, "$indent"),
    ("padding_left", Len, "8"),
    ("padding_right", Len, "8"),
    ("gap", Len, "8"),
    ("radius", Len, "6"),
    ("font_size", Len, "$text_sm"),
    ("detail_font_size", Len, "$text_xs"),
    ("text", Color, "$foreground"),
    ("detail_text", Color, "$muted.foreground"),
    ("hover_background", Color, "$foreground/9"),
    ("selected_background", Color, "$foreground/12"),
    ("selected_text", Color, ""),
    ("icon_size", Len, "16"),
    ("chevron_size", Len, "12"),
    ("chevron_color", Color, "$muted.foreground"),
];

/// A button in a side panel's title bar or on its row.
const HEADER_BUTTON: &[Prop] = &[("text", Color, "$muted.foreground"), ("hover_background", Color, "$foreground/10")];

/// A side panel's list of rows.
const PANEL_LIST: &[Prop] = &[("padding_x", Len, "8"), ("padding_top", Len, "6")];

/// A panel title bar (EXPLORER, CHANGES, …). `title` replaces its text.
const HEADER: &[Prop] = &[
    ("height", Len, "$bar_height"),
    ("padding_left", Len, "12"),
    ("padding_right", Len, "4"),
    ("gap", Len, "2"),
    ("count_gap", Len, "8"),
    ("font_size", Len, "$text_xs"),
    ("font_weight", Num, "600"),
    ("text", Color, "$text_muted"),
    ("count_text", Color, ""),
    ("title", Text, ""),
    ("text_transform", Text, "uppercase"),
    ("tabbed_border", Color, "$foreground/10"),
];

/// A panel title bar's inset in a tab (see [`HEADER`]).
const HEADER_MARGIN: &[Prop] = &[("tabbed_margin", Len, "12")];

/// What a panel shows with nothing in it.
const EMPTY: &[Prop] = &[("gap", Len, "4"), ("font_size", Len, "$text_sm"), ("text", Color, "$text_muted")];

/// A tool strip down a window edge.
const STRIP: &[Prop] = &[
    ("width", Len, "34"),
    ("padding_y", Len, "6"),
    ("gap", Len, "4"),
    ("background", Color, "$bar_background"),
    ("border", Color, "$border"),
];

/// A tab in a horizontal bar (gpui-component's `Tab`; unset keeps its look).
const TAB: &[Prop] = &[("text_transform", Text, "none"), ("icon_text", Color, ""), ("close_text", Color, "")];

/// A tab in a horizontal tab bar drawn by a template (`pane_tab_bar.tab`).
const BAR_TAB: &[Prop] = &[
    ("height", Len, "26"),
    ("margin_y", Len, "3"),
    ("radius", Len, "$radius"),
    ("gap", Len, "4"),
    ("font_size", Len, "$text_sm"),
    ("text", Color, "$tab.foreground"),
    ("hover_text", Color, "$tab.active.foreground"),
    ("border", Color, "transparent"),
    ("border_left_width", Len, "1"),
    ("border_right_width", Len, "1"),
];

/// The shown tab, over [`BAR_TAB`]: a gray rounded chip.
const BAR_TAB_ACTIVE: &[Prop] = &[("background", Color, "$muted"), ("text", Color, "$tab.active.foreground")];

macro_rules! simple {
    ($name:literal, $about:literal) => {
        Element { name: $name, about: $about, groups: &[] }
    };
}

/// Elements drawn over other content, not in the window's flow: in a
/// see-through window they keep a background the color of the window's.
const OVER_CONTENT: &[&str] = &["floating", "drag_chip", "settings.switch.knob", "terminal.find", "terminal.remote"];

/// Properties only the GUI front end draws; others ignore them.
pub const GUI_ONLY: &[&str] = &[
    "radius",
    "radius_top_left",
    "radius_top_right",
    "radius_bottom_right",
    "radius_bottom_left",
    "shadow",
    "opacity",
    "background_image",
    "background_image_fit",
    "background_image_opacity",
    "background_opacity",
    "background_blur",
];

pub const ELEMENTS: &[Element] = &[
    Element {
        name: "window",
        about: "The whole window, behind everything. A `background_opacity` below 1 lets the desktop show through every \
                part's background (the window's, the panels', the tab bars', the terminals'; not menus or dialogs), \
                blurred by `background_blur` points (0: not blurred; on Windows and Linux, the system's blur)",
        groups: &[&[("background", Color, "$background"), ("background_opacity", Num, "1"), ("background_blur", Num, "20")], IMAGE],
    },
    Element {
        name: "agents",
        about: "The agents panel: each workspace of the window with the terminals running an agent",
        groups: &[PANEL, &[("start_width", Len, "240")], IMAGE],
    },
    Element { name: "agents.header", about: "The agents panel's title bar", groups: &[HEADER, HEADER_MARGIN] },
    simple!("agents.header.button", "A button in the agents panel's title bar"),
    Element {
        name: "agents.search.row",
        about: "The agents panel's search row: Search, Projects, New thread (T3 Code's)",
        groups: &[&[("padding_x", Len, "8"), ("padding_y", Len, "8"), ("gap", Len, "4")]],
    },
    Element {
        name: "agents.search",
        about: "The agents panel's Search pill",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "0"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "500"),
            ("text", Color, "$text_muted"),
            ("hover_background", Color, "$list.hover.background"),
        ]],
    },
    Element {
        name: "agents.footer",
        about: "The agents panel's foot: Settings, Keep Awake, and an update when there is one over them",
        groups: &[&[("padding_x", Len, "8"), ("padding_top", Len, "4"), ("padding_bottom", Len, "8"), ("gap", Len, "2")]],
    },
    simple!("agents.footer.button", "A button in the agents panel's foot"),
    Element { name: "agents.footer.update", about: "The agents panel's update pill", groups: &[&[("radius", Len, "9999")]] },
    Element {
        name: "details",
        about: "The details card (⌘⇧B, T3 Code's): the worktree, its repositories, services and scripts; `top` and `right` are its place in the pane",
        groups: &[&[
            ("width", Len, "13.75rem"),
            ("top", Len, "4"),
            ("right", Len, "12"),
            ("radius", Len, "13"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$popover.background"),
            ("text", Color, "$foreground/80"),
        ]],
    },
    Element { name: "details.section", about: "A part of the details card", groups: &[&[("padding", Len, "0.3125rem")]] },
    Element {
        name: "details.line",
        about: "The line between its parts",
        groups: &[&[("height", Len, "1"), ("background", Color, "$foreground/8")]],
    },
    Element {
        name: "details.row",
        about: "A line of the details card: hover_background under the pointer",
        groups: &[&[
            ("min_height", Len, "1.75rem"),
            ("line_height", Len, "1.125rem"),
            ("padding_y", Len, "0.3125rem"),
            ("padding_left", Len, "0.375rem"),
            ("padding_right", Len, "0.25rem"),
            ("gap", Len, "0.5rem"),
            ("radius", Len, "8"),
            ("font_size", Len, "0.8125rem"),
            ("font_weight", Num, "500"),
            ("hover_background", Color, "$foreground/8"),
        ]],
    },
    Element { name: "details.split", about: "A line with a menu behind its chevron", groups: &[&[("radius", Len, "8")]] },
    Element {
        name: "details.seam",
        about: "The line before that chevron: hover_background under the pointer",
        groups: &[&[
            ("width", Len, "1"),
            ("height", Len, "1rem"),
            ("margin_top", Len, "0.375rem"),
            ("hover_background", Color, "$foreground/14"),
        ]],
    },
    Element {
        name: "details.more",
        about: "Where that chevron is clicked",
        groups: &[&[
            ("width", Len, "1.375rem"),
            ("height", Len, "1.75rem"),
            ("radius", Len, "8"),
            ("hover_background", Color, "$foreground/5"),
        ]],
    },
    Element {
        name: "details.chevron",
        about: "That chevron",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "details.icon",
        about: "A line's mark; drop puts it at the middle of the name's line",
        groups: &[&[
            ("drop", Len, "0.09375rem"),
            ("width", Len, "0.9375rem"),
            ("height", Len, "0.9375rem"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "details.numbers",
        about: "The numbers under a branch or a repository: commits to push, lines added and removed",
        groups: &[&[("gap", Len, "0.5rem"), ("line_height", Len, "1.0625rem")]],
    },
    Element {
        name: "details.muted",
        about: "A line's dim words: a worktree, another branch, commits to push, a port",
        groups: &[&[
            ("font_size", Len, "0.75rem"),
            ("font_weight", Num, "400"),
            ("line_height", Len, "1.0625rem"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "details.added",
        about: "Lines added since HEAD",
        groups: &[&[("font_size", Len, "0.75rem"), ("font_weight", Num, "400"), ("text", Color, "$success.background")]],
    },
    Element {
        name: "details.removed",
        about: "Lines removed since HEAD",
        groups: &[&[("font_size", Len, "0.75rem"), ("font_weight", Num, "400"), ("text", Color, "$danger.background")]],
    },
    Element {
        name: "details.dot",
        about: "A running service's dot",
        groups: &[&[("width", Len, "7"), ("height", Len, "7"), ("radius", Len, "4"), ("background", Color, "$success.background")]],
    },
    Element {
        name: "details.meter",
        about: "A line of numbers with a bar, as T3 Code's: the context window, CPU, memory, disk",
        groups: &[&[
            ("height", Len, "1.5rem"),
            ("padding_x", Len, "0.375rem"),
            ("gap", Len, "0.5rem"),
            ("radius", Len, "8"),
            ("font_size", Len, "0.75rem"),
        ]],
    },
    Element {
        name: "details.meter.label",
        about: "Its name; the names of a part line up",
        groups: &[&[("font_size", Len, "0.75rem"), ("font_weight", Num, "400"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "details.meter.bar",
        about: "Its bar's room: as tall as the mark on it",
        groups: &[&[("height", Len, "9"), ("min_width", Len, "2rem")]],
    },
    Element {
        name: "details.meter.mark",
        about: "Where the context hands off, on its bar",
        groups: &[&[("width", Len, "2"), ("height", Len, "9"), ("radius", Len, "1"), ("background", Color, "$warning.background")]],
    },
    Element {
        name: "details.meter.track",
        about: "Its bar; `details.meter.fill` is the part in use",
        groups: &[&[("height", Len, "3"), ("radius", Len, "2"), ("background", Color, "$text_muted/25")]],
    },
    Element {
        name: "details.meter.fill",
        about: "The part in use on its bar; `warning` and `critical` are its colors, and its value's, when it runs high",
        groups: &[&[
            ("min_width", Len, "6"),
            ("radius", Len, "2"),
            ("background", Color, "$text_muted"),
            ("warning", Color, "$warning.background"),
            ("critical", Color, "$danger.background"),
        ]],
    },
    Element {
        name: "details.meter.value",
        about: "Its numbers; the numbers of a part line up at their end",
        groups: &[&[("font_size", Len, "0.75rem"), ("font_weight", Num, "500"), ("text", Color, "$foreground/80")]],
    },
    simple!("details.button", "A small button in a line of the details card"),
    Element {
        name: "details.menu",
        about: "A menu of the details card: `wide_width` for branches and scripts, `label_width` is the most a name takes there",
        groups: &[&[
            ("width", Len, "13rem"),
            ("wide_width", Len, "20rem"),
            ("label_width", Len, "16rem"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("background", Color, "$popover.background"),
            ("text", Color, "$foreground/90"),
            ("shadow", Text, "xl"),
        ]],
    },
    Element {
        name: "details.menu.search",
        about: "Its search, a line under it",
        groups: &[&[
            ("height", Len, "2.125rem"),
            ("padding_left", Len, "0.75rem"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$foreground/10"),
        ]],
    },
    Element {
        name: "details.menu.list",
        about: "Its lines, scrolling past max_height",
        groups: &[&[("padding", Len, "0.25rem"), ("max_height", Len, "20rem")]],
    },
    Element {
        name: "details.menu.row",
        about: "A line of it",
        groups: &[&[
            ("height", Len, "1.75rem"),
            ("padding_left", Len, "0.5rem"),
            ("padding_right", Len, "0.375rem"),
            ("gap", Len, "0.5rem"),
            ("radius", Len, "6"),
            ("font_size", Len, "0.8125rem"),
        ]],
    },
    Element {
        name: "details.menu.detail",
        about: "What a script runs, a number, at a line's end",
        groups: &[&[("font_size", Len, "0.75rem"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "details.menu.line",
        about: "A line between its parts",
        groups: &[&[("height", Len, "1"), ("margin_y", Len, "4"), ("background", Color, "$foreground/10")]],
    },
    Element {
        name: "details.menu.note",
        about: "Nothing to list",
        groups: &[&[("padding", Len, "0.75rem"), ("font_size", Len, "0.8125rem"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "script.problem",
        about: "What is wrong in the script dialog",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$danger.background")]],
    },
    Element {
        name: "pane_header",
        about: "A pane's header in the Title Only tab layout (T3 Code's): its project, its tab's title, its buttons",
        groups: &[&[("height", Len, "52"), ("padding_left", Len, "16"), ("padding_right", Len, "12"), ("gap", Len, "8")]],
    },
    Element {
        name: "pane_header.project",
        about: "The project in a pane's header: its name (cut short with … when long); click starts a new tab in it",
        groups: &[&[
            ("gap", Len, "6"),
            ("max_width", Len, "180"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "500"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "pane_header.worktree",
        about: "The worktree the shown tab works in, after the project (cut short with … when long)",
        groups: &[&[
            ("max_width", Len, "160"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "500"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "pane_header.slash",
        about: "The slash between a pane header's project and title",
        groups: &[&[("font_size", Len, "$text_sm"), ("text", Color, "$text_muted"), ("opacity", Num, "0.6")]],
    },
    Element {
        name: "pane_header.title",
        about: "A pane header's title: the shown tab's, a menu of the pane's tabs",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "500")]],
    },
    Element { name: "agents.search.icon", about: "The Search pill's mark", groups: &[&[("size", Len, "16")]] },
    Element {
        name: "agents.list",
        about: "The agents panel's list of workspaces and agents",
        groups: &[&[("padding_x", Len, "8"), ("padding_y", Len, "6"), ("gap", Len, "0")]],
    },
    Element {
        name: "agents.card",
        about: "A workspace's group in the agents panel: `space` above it, `pad` inside",
        groups: &[&[("space", Len, "8"), ("pad", Len, "4")]],
    },
    Element {
        name: "agents.folder.icon",
        about: "The open folder before a workspace's name heading its group in the agents panel",
        groups: &[&[("size", Len, "15"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "agents.folder.mark",
        about: "A workspace's name heading its group in the agents panel",
        groups: &[&[("height", Len, "22"), ("font_size", Len, "$text_sm"), ("font_weight", Num, "500"), ("text", Color, "$text")]],
    },
    Element {
        name: "agents.folder",
        about: "A workspace in the agents panel: its folder, the state of its agents that most wants you (`dot_size`), its new tab and close buttons",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "4"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "600"),
            ("text", Color, "$text"),
            ("icon_text", Color, "$text_muted"),
            ("dot_size", Len, "0.375rem"),
            ("caption_height", Len, "28"),
            ("caption_margin_top", Len, "0"),
            ("hover_background", Color, "$row_hover"),
            ("active_background", Color, ""),
            ("active_text", Color, ""),
            ("removing_opacity", Num, "0.55"),
        ]],
    },
    Element {
        name: "agents.folder.removing",
        about: "The line \"Removing…\" under a worktree's name on its card in the agents panel while it is removed",
        groups: &[&[
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "400"),
            ("text", Color, "$text_muted"),
            ("gap", Len, "6"),
            ("padding_x", Len, "4"),
            ("height", Len, "24"),
        ]],
    },
    Element {
        name: "agents.error",
        about: "Why removing a worktree failed, under its name on its card in the agents panel",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$danger"), ("padding_x", Len, "6"), ("height", Len, "22")]],
    },
    Element {
        name: "agents.folder.worktree",
        about: "A worktree's tag, beside its folder's name heading its card in the agents panel (its repository too, when \
the folder holds several)",
        groups: &[&[
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "400"),
            ("text", Color, "$text_muted"),
            ("gap", Len, "4"),
            ("padding_x", Len, "0"),
            ("radius", Len, "0"),
            ("background", Color, ""),
            ("icon_size", Len, "12"),
            ("max_width", Len, "160"),
        ]],
    },
    Element {
        name: "agents.thread",
        about: "An agent's card in the agents panel's threads view: its title and state, its latest words, its folder, worktree and agent",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("gap", Len, "2"),
            ("radius", Len, "$radius"),
            ("margin_bottom", Len, "1"),
            ("settled_opacity", Num, "0.6"),
        ]],
    },
    Element {
        name: "agents.thread.raised",
        about: "An agent's card while it is dragged, under the pointer",
        groups: &[&[
            ("background", Color, "$agents.background"),
            ("text", Color, "$text"),
            ("radius", Len, "$radius"),
            ("shadow", Text, "lg"),
        ]],
    },
    Element {
        name: "agents.thread.drop",
        about: "What letting a dragged card go does to its thread, on the card: Pin, Unpin, Settle, Back to Active, Wake",
        groups: &[&[
            ("height", Len, "20"),
            ("padding_x", Len, "6"),
            ("radius", Len, "4"),
            ("border_width", Len, "1"),
            ("border", Color, "$primary.background/40"),
            ("background", Color, "$primary.background/10"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "500"),
            ("text", Color, "$primary.background"),
        ]],
    },
    Element {
        name: "agents.section",
        about: "A section's header in the agents panel's threads view (Pinned, Active, Snoozed, Settled): click folds it",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "500"),
            ("text", Color, "$text_muted"),
            ("hover_text", Color, "$text"),
        ]],
    },
    Element {
        name: "agents.no_match",
        about: "What the threads list says when Search finds none",
        groups: &[&[("padding_x", Len, "8"), ("padding_y", Len, "12"), ("font_size", Len, "$text_sm"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "agents.thread.wakes",
        about: "When a snoozed thread wakes, on its card, and its clock",
        groups: &[&[("text", Color, "$info.background"), ("gap", Len, "4"), ("icon_size", Len, "12")]],
    },
    Element {
        name: "agents.thread.woke",
        about: "\"Woke\" on the card of a thread back from a snooze",
        groups: &[&[("font_weight", Num, "500"), ("text", Color, "$warning"), ("gap", Len, "4")]],
    },
    Element {
        name: "agents.thread.line",
        about: "A thread card's line under its title: the agent's latest words (its tool call while it works)",
        groups: &[&[("gap", Len, "6"), ("min_height", Len, "16")]],
    },
    Element {
        name: "agents.thread.found_user",
        about: "\"You:\" before the message Search found in a thread, on its card",
        groups: &[&[("margin_right", Len, "4"), ("text", Color, "$info.background")]],
    },
    Element {
        name: "agents.thread.found_agent",
        about: "\"Agent:\" before the message Search found in a thread, on its card",
        groups: &[&[("margin_right", Len, "4"), ("text", Color, "$success.background")]],
    },
    Element {
        name: "agents.thread.found_hit",
        about: "The words Search found in a thread's message, on its card",
        groups: &[&[("font_weight", Num, "600"), ("text", Color, "$text")]],
    },
    Element { name: "agents.section.count", about: "How many threads a section holds", groups: &[&[("opacity", Num, "0.7")]] },
    Element { name: "agents.section.chevron", about: "A section's fold mark", groups: &[&[("size", Len, "12")]] },
    Element {
        name: "agents.thread.mark",
        about: "A thread card's project mark (T3 Code's monogram): two letters on its project's color, in a circle",
        groups: &[&[
            ("width", Len, "18"),
            ("height", Len, "18"),
            ("radius", Len, "9"),
            ("font_size", Len, "7.5"),
            ("font_weight", Num, "700"),
        ]],
    },
    Element {
        name: "agents.thread.meta",
        about: "A thread card's first line, over its title: its folder's mark and name, its worktree or branch (none on the default branch), the agent's icon",
        groups: &[&[
            ("gap", Len, "6"),
            ("min_height", Len, "16"),
            ("margin_bottom", Len, "2"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "agents.thread.meta.icon",
        about: "The branch mark on a thread card's first line",
        groups: &[&[("size", Len, "14"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "agents.thread.project",
        about: "A thread card's folder name: whole up to `max_width`, then cut; the branch after it gives way first",
        groups: &[&[("line_height", Len, "16"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted"), ("max_width", Len, "140")]],
    },
    Element {
        name: "agents.thread.branch",
        about: "A thread card's worktree branch, beside its folder's tag",
        groups: &[&[("gap", Len, "3"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted"), ("icon_size", Len, "11")]],
    },
    Element {
        name: "agents.thread.title",
        about: "A thread card's title, on its first line",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "500")]],
    },
    Element {
        name: "new_session",
        about: "The new chat dialog: its fields, one under another",
        groups: &[&[("gap", Len, "16"), ("padding_top", Len, "8")]],
    },
    Element { name: "new_session.dialog", about: "How wide the new chat dialog is", groups: &[&[("width", Len, "512")]] },
    Element {
        name: "new_session.option",
        about: "A project (or a worktree) in the new chat dialog's lists: its mark, its name, its path and its branch",
        groups: &[&[
            ("gap", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("icon_size", Len, "14"),
            ("name_max_width", Len, "200"),
            ("branch_max_width", Len, "150"),
        ]],
    },
    Element { name: "new_session.section", about: "A field with its label", groups: &[&[("gap", Len, "6")]] },
    Element {
        name: "new_session.label",
        about: "A field's name",
        groups: &[&[
            ("height", Len, "20"),
            ("gap", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "500"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element { name: "new_session.label.button", about: "The button at a label's end", groups: &[&[("text", Color, "$muted.foreground")]] },
    Element {
        name: "new_session.optional",
        about: "The word that a field may stay empty",
        groups: &[&[("font_weight", Num, "400"), ("opacity", Num, "0.7")]],
    },
    Element {
        name: "new_session.hint",
        about: "What is to know of what will be made",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "new_session.detail",
        about: "A project's path",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "new_session.repos",
        about: "The repositories of a folder of several that go in the new worktree",
        groups: &[&[("radius", Len, "8"), ("border_width", Len, "1"), ("border", Color, "$border")]],
    },
    Element {
        name: "new_session.repos.header",
        about: "Its line, which folds it",
        groups: &[&[("height", Len, "32"), ("padding_x", Len, "10"), ("gap", Len, "8"), ("font_size", Len, "$text_sm")]],
    },
    Element { name: "new_session.repos.icon", about: "Its icons", groups: &[&[("size", Len, "14"), ("text", Color, "$muted.foreground")]] },
    Element {
        name: "new_session.repos.count",
        about: "How many are taken",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("height", Len, "20"),
            ("radius", Len, "10"),
            ("font_size", Len, "$text_xs"),
            ("background", Color, "$foreground/8"),
        ]],
    },
    Element {
        name: "new_session.repos.list",
        about: "The repositories",
        groups: &[&[("gap", Len, "2"), ("padding_x", Len, "6"), ("padding_bottom", Len, "6"), ("font_size", Len, "$text_sm")]],
    },
    Element {
        name: "new_session.agent",
        about: "The agent field: a click opens the model picker",
        groups: &[&[
            ("height", Len, "36"),
            ("padding_x", Len, "10"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$foreground/4"),
            ("hover_background", Color, "$foreground/8"),
        ]],
    },
    Element {
        name: "new_session.account",
        about: "A Claude account to run as: its name and usage; the one picked is `on`",
        groups: &[&[
            ("padding_x", Len, "10"),
            ("padding_y", Len, "8"),
            ("gap", Len, "10"),
            ("radius", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "500"),
            ("hover_background", Color, "$row_hover"),
            ("on_background", Color, "$row_selected"),
        ]],
    },
    Element {
        name: "new_session.agent.field",
        about: "What is in it: the agent, its model and level, and where it opens",
        groups: &[&[("gap", Len, "8"), ("font_size", Len, "$text_sm"), ("font_weight", Num, "500")]],
    },
    Element {
        name: "new_session.agent.detail",
        about: "The model and the level",
        groups: &[&[("font_weight", Num, "400"), ("text", Color, "$muted.foreground")]],
    },
    Element { name: "new_session.agent.icon", about: "Its icons", groups: &[&[("size", Len, "14"), ("text", Color, "$muted.foreground")]] },
    Element { name: "dialog.snooze.body", about: "The Snooze dialog's fields, one under another", groups: &[&[("gap", Len, "16")]] },
    Element {
        name: "dialog.snooze.option",
        about: "A choice in it: the one picked is `on`",
        groups: &[&[
            ("height", Len, "28"),
            ("radius", Len, "$radius"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("font_size", Len, "$text_sm"),
            ("hover_background", Color, "$row_hover"),
            ("on_border", Color, "$primary.background"),
            ("on_background", Color, "$primary.background/12"),
        ]],
    },
    Element {
        name: "agents.folder.hidden",
        about: "\"hidden\" beside a folder's name in the agents panel: hidden by its workspace picker, shown since it is active or an agent waits",
        groups: &[&[
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "400"),
            ("text", Color, "$text_muted"),
            ("padding_x", Len, "5"),
            ("margin_left", Len, "6"),
            ("radius", Len, "4"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
        ]],
    },
    Element {
        name: "agents.pick",
        about: "The agents panel's Projects menu: which projects' threads it lists",
        groups: &[&[("width", Len, "280"), ("gap", Len, "0")]],
    },
    Element {
        name: "agents.pick.group",
        about: "The Projects menu's first row: how the agents panel groups its agents (Threads or Folders), a line under it",
        groups: &[&[
            ("height", Len, "36"),
            ("padding_x", Len, "8"),
            ("margin_bottom", Len, "4"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text_muted"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$border"),
        ]],
    },
    Element {
        name: "agents.pick.group.switch",
        about: "The Threads / Folders switch in that row",
        groups: &[&[("gap", Len, "2"), ("padding", Len, "2"), ("radius", Len, "6"), ("background", Color, "$foreground/6")]],
    },
    Element {
        name: "agents.pick.group.item",
        about: "Threads or Folders in that switch",
        groups: &[&[("height", Len, "22"), ("padding_x", Len, "8")]],
    },
    Element {
        name: "agents.pick.marks",
        about: "The marks of the projects the agents panel is filtered to, on its Projects button: stacked like avatars, +N for the rest",
        // What the last mark runs on past its slot: mark width less slot width.
        groups: &[&[("padding_right", Len, "8")]],
    },
    Element {
        name: "agents.pick.slot",
        about: "The room a mark takes in that stack: narrower than the mark, which runs on under the next one",
        groups: &[&[("width", Len, "14")]],
    },
    Element {
        name: "agents.pick.mark",
        about: "A project's mark in that stack (or +N, how many more), over the one before it, ringed in the panel's color",
        groups: &[&[
            // A fixed square, so a wide monogram (WH) keeps it round.
            ("width", Len, "22"),
            ("height", Len, "22"),
            ("radius", Len, "11"),
            ("border_width", Len, "2"),
            ("font_size", Len, "7.5"),
            ("font_weight", Num, "700"),
        ]],
    },
    Element {
        name: "agents.pick.search",
        about: "The Projects menu's search field, a line under it",
        groups: &[&[
            ("height", Len, "36"),
            ("margin_x", Len, "8"),
            ("margin_bottom", Len, "4"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$info.background"),
        ]],
    },
    Element { name: "agents.pick.list", about: "The Projects menu's projects", groups: &[&[("max_height", Len, "360")]] },
    Element {
        name: "agents.pick.row",
        about: "A row of the Projects menu: a project's mark and name, Add project, All projects",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "8"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "agents.pick.check",
        about: "The tick on the mark of what the Projects menu shows",
        groups: &[&[
            ("width", Len, "12"),
            ("height", Len, "12"),
            ("radius", Len, "6"),
            ("background", Color, "$info.background"),
            ("text", Color, "#ffffff"),
            ("icon_size", Len, "9"),
        ]],
    },
    Element {
        name: "agents.pick.note",
        about: "Small muted text in the Projects menu",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted"), ("padding_x", Len, "8"), ("padding_y", Len, "4")]],
    },
    Element {
        name: "agents.pick.alert",
        about: "The dot on the agents panel's settings button: an agent of a hidden folder waits for the user",
        groups: &[&[("width", Len, "6"), ("height", Len, "6"), ("radius", Len, "3"), ("background", Color, "$danger")]],
    },
    Element {
        name: "agents.guide",
        about: "An indent guide in the agents panel: one a tree level, the line at its left",
        groups: &[&[("width", Len, "9"), ("margin_left", Len, "7"), ("border", Color, "$border")]],
    },
    Element {
        name: "agents.tab",
        about: "A terminal running an agent, under its workspace, tinted by its state (`working_background`, `needs_background`, `done_background`). `hidden_text` colors one its pane doesn't show",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "4"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("hidden_text", Color, "$text_muted"),
            ("working_background", Color, ""),
            ("needs_background", Color, ""),
            ("done_background", Color, ""),
            ("done_weight", Num, "600"),
            ("hover_background", Color, "$row_hover"),
            ("selected_background", Color, "$row_selected"),
            ("selected_text", Color, ""),
            ("recent_padding_y", Len, "4"),
        ]],
    },
    Element {
        name: "agents.recent",
        about: "Under an agent's name: the last line of its latest reply, so you can follow it without opening its tab. `padding_left` indents it (0: flush with the icon). The row grows to fit it (`agents.tab`'s `height` is then its least, `recent_padding_y` its padding)",
        groups: &[&[
            ("padding_left", Len, "0"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "400"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "agents.recent.tool",
        about: "Under an agent's latest reply line: the tool it called after it (\"Running cargo test\")",
        groups: &[&[
            ("padding_left", Len, "0"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "400"),
            ("text", Color, "$text_muted"),
            ("opacity", Num, "0.75"),
        ]],
    },
    Element {
        name: "agents.status",
        about: "An agent's state: how long it has been working or since its turn ended, and its icon",
        groups: &[&[("gap", Len, "6"), ("padding_x", Len, "4"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "agents.state",
        about: "An agent's state icon, as Harp's sidebar draws it (each color for its state): a filled tick once its turn is done (`done`), a quiet one once seen (`seen`), an amber ring and dot while it waits for you (`needs`), an amber dot after a bell (`bell`), an empty ring before its first turn (`pending`), a pulse while its turn is done and only background tasks it left run (`monitoring`); `glyph` is the icons' size in it",
        groups: &[&[
            ("size", Len, "16"),
            ("glyph", Len, "15"),
            ("done", Color, "$foreground"),
            ("monitoring", Color, "$foreground"),
            ("seen", Color, "$muted.foreground"),
            ("needs", Color, "$warning.background"),
            ("bell", Color, "$warning.background"),
            ("pending", Color, "$muted.foreground/25"),
        ]],
    },
    Element {
        name: "agents.ring",
        about: "An agent's working ring: its arc (`text`) turning on its track",
        groups: &[&[
            ("width", Len, "13.3"),
            ("height", Len, "13.3"),
            ("stroke_width", Len, "1.7"),
            ("text", Color, "$foreground"),
            ("track", Color, "$muted.foreground/25"),
            ("spin", Num, "1"),
        ]],
    },
    Element {
        name: "agents.shell_dot",
        about: "The dot on an agent's state icon once its turn is done while it left shells running in the background",
        groups: &[&[("size", Len, "5"), ("background", Color, "$muted.foreground")]],
    },
    simple!("agents.button", "The buttons on a workspace or agent row (new tab, close)"),
    Element { name: "workspace", about: "One workspace: its panels and tabs", groups: &[&[("background", Color, "$background")], IMAGE] },
    Element {
        name: "title_bar",
        about: "The window's title bar: its title, what is wrong with the background terminals or the settings, the buttons of the panels docked on the right, the window controls (Windows). `border` and `line_width` are the line under it (template `window` draws it)",
        groups: &[&[
            ("height", Len, "34"),
            ("background", Color, "$background"),
            ("border", Color, "$border"),
            // The bar's own line is off: template `window` draws it.
            ("border_bottom_width", Len, "0"),
            ("line_width", Len, "1"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text_muted"),
            ("error_text", Color, "$danger.background"),
            ("status_gap", Len, "16"),
            ("buttons_gap", Len, "2"),
            ("buttons_padding", Len, "6"),
            // macOS: no bar of its own (`merged: 0` brings it back); the traffic
            // lights sit over the window's top left, which keeps `traffic_inset`
            // free, and its buttons are in the agents panel's foot and the view menu.
            ("merged", Num, "1"),
            ("traffic_inset", Len, "76"),
            // Where the first of them starts, as a window opens.
            ("traffic_left", Len, "14"),
            // The space over the panes' top tab bars, with nothing above them.
            ("top_gap", Len, "6"),
        ]],
    },
    simple!("title_bar.button", "A button in the title bar: a panel's, or Settings"),
    Element {
        name: "window_menu",
        about: "A list of switches in a popover (the Widgets list)",
        groups: &[&[("width", Len, "264"), ("padding", Len, "2"), ("gap", Len, "1")]],
    },
    Element {
        name: "window_menu.caption",
        about: "Its name, over it",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "window_menu.item",
        about: "A row of it: an icon, its name, and a switch at its end",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "10"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("hover_background", Color, "$row_hover"),
            ("icon_size", Len, "16"),
            ("icon_text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "window_menu.switch",
        about: "A row's switch: on (`on_background`) while what it names shows",
        groups: &[&[
            ("width", Len, "28"),
            ("height", Len, "16"),
            ("radius", Len, "9999"),
            ("padding", Len, "2"),
            ("background", Color, "$muted.foreground/30"),
            ("on_background", Color, "$primary.background"),
            ("knob", Color, "$background"),
            ("knob_size", Len, "12"),
        ]],
    },
    Element {
        name: "caffeine.mode",
        about: "A mode in the title bar cup's menu (keep the computer awake): its name over what it does",
        groups: &[&[
            ("gap", Len, "2"),
            ("padding_y", Len, "2"),
            ("detail_font_size", Len, "$text_xs"),
            ("detail_text", Color, "$text_muted"),
        ]],
    },
    simple!(
        "title_bar.controls",
        "The window's own minimize, maximize and close buttons (on macOS, its traffic lights): `visible: 0` leaves them out, for a template to draw its own"
    ),
    Element {
        name: "editor",
        about: "The code in a file or scratch tab: box properties such as `padding`, `font_size`, `line_height` apply to it, and these say what it shows (0 turns one off). `cursor` is `bar`, `block` or `underline`; `cursor_width` is how thick a bar or underline is",
        groups: &[&[
            ("line_numbers", Num, "1"),
            ("folding", Num, "1"),
            ("whitespace", Num, "0"),
            ("gutter_padding", Len, "0"),
            ("cursor", Text, "bar"),
            ("cursor_width", Len, ""),
            ("cursor_blink", Num, "1"),
            ("tab_size", Num, "2"),
            ("hard_tabs", Num, "0"),
            ("indent_guides", Num, "1"),
        ]],
    },
    Element {
        name: "diff",
        about: "A diff. `hover` is `none`, `line`, `line_number` or `both`; `hunk_separator` is `metadata`, `line_info` or `simple`; `change_indicator` is `signs`, `bars` or `none`; `context_lines` applies to diffs opened after it changes",
        groups: &[&[
            ("line_numbers", Num, "1"),
            ("syntax_highlight", Num, "1"),
            ("change_background", Num, "1"),
            ("hover", Text, "none"),
            ("hunk_separator", Text, "metadata"),
            ("change_indicator", Text, "signs"),
            ("added", Color, "$success.background"),
            ("removed", Color, "$danger.background"),
            ("context_lines", Num, ""),
        ]],
    },
    simple!("title_bar.update", "The button in the title bar that offers a new version of Tern, left of the others"),
    Element {
        name: "tool_strip.left",
        about: "The panel buttons down the window's left edge",
        groups: &[STRIP, &[("border_right_width", Len, "1")]],
    },
    Element {
        name: "tool_strip.right",
        about: "The panel buttons down the window's right edge",
        groups: &[STRIP, &[("border_left_width", Len, "1")]],
    },
    simple!("tool_strip.button", "A button in a tool strip"),
    Element { name: "explorer", about: "The file explorer panel", groups: &[PANEL, &[("start_width", Len, "250")], IMAGE] },
    Element {
        name: "right_panel",
        about: "The panel on the right: a row of tabs over the one shown (T3 Code's)",
        groups: &[&[("background", Color, "$background")]],
    },
    Element {
        name: "right_panel.bar",
        about: "Its row of tabs, in line with the panes' tab bar",
        groups: &[&[("height", Len, "44"), ("padding_left", Len, "8"), ("padding_right", Len, "4"), ("gap", Len, "4")]],
    },
    Element {
        name: "right_panel.tab",
        about: "A tab in it: a panel's icon and name; the one shown is `active`",
        groups: &[&[
            ("height", Len, "28"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "6"),
            ("gap", Len, "6"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "transparent"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text_muted"),
            ("icon_size", Len, "14"),
            ("active_background", Color, "$muted"),
            ("active_border", Color, "$border"),
            ("active_text", Color, "$foreground"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "right_panel.empty",
        about: "The panels to open, in the right panel while it has no tab",
        groups: &[&[("width", Len, "220"), ("gap", Len, "2")]],
    },
    Element {
        name: "right_panel.empty.title",
        about: "The line over them",
        groups: &[&[("padding_x", Len, "10"), ("padding_bottom", Len, "8"), ("font_size", Len, "$text_sm"), ("font_weight", Num, "500")]],
    },
    Element {
        name: "right_panel.empty.key",
        about: "The letter that opens it",
        groups: &[&[
            ("width", Len, "20"),
            ("height", Len, "20"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("background", Color, "$muted"),
        ]],
    },
    Element {
        name: "right_panel.empty.row",
        about: "One of them",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "10"),
            ("gap", Len, "10"),
            ("radius", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "menu.row",
        about: "A row with an icon in a menu (the + of the right panel)",
        groups: &[&[("width", Len, "200"), ("gap", Len, "10"), ("icon_size", Len, "15"), ("icon_text", Color, "$muted.foreground")]],
    },
    Element {
        name: "menu.row.key",
        about: "The keys at such a row's end",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "explorer.header",
        about: "The explorer's title bar (its title is the folder's name)",
        groups: &[HEADER, HEADER_MARGIN],
    },
    Element { name: "explorer.header.button", about: "A button in the explorer's title bar", groups: &[HEADER_BUTTON] },
    Element {
        name: "explorer.search",
        about: "The explorer's search field: in its title bar under a tab, else on a row of its own",
        groups: &[&[
            ("height", Len, "26"),
            ("padding_x", Len, "6"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$foreground"),
            ("icon_size", Len, "14"),
            ("icon_color", Color, "$text_muted"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "explorer.search.row",
        about: "The row under the explorer's title bar its search field is on, unless a tab holds the explorer",
        groups: &[&[("padding_x", Len, "8"), ("padding_bottom", Len, "4")]],
    },
    Element {
        name: "explorer.no_match",
        about: "What the explorer says when its search finds no file",
        groups: &[&[("padding_x", Len, "18"), ("padding_y", Len, "8"), ("font_size", Len, "$text_sm"), ("text", Color, "$text_muted")]],
    },
    Element { name: "explorer.list", about: "The explorer's list of rows", groups: &[PANEL_LIST] },
    Element { name: "explorer.row", about: "A file or folder in the explorer", groups: &[PANEL_ROW, &[("focus_border", Color, "$ring")]] },
    Element {
        name: "changes",
        about: "The git changes panel",
        groups: &[PANEL, &[("start_width", Len, "300"), ("start_height", Len, "260")], IMAGE],
    },
    Element { name: "changes.header", about: "The changes panel's title bar", groups: &[HEADER, HEADER_MARGIN] },
    Element { name: "changes.header.button", about: "A button in the changes panel's title bar", groups: &[HEADER_BUTTON] },
    Element { name: "changes.list", about: "The changes panel's list of rows", groups: &[PANEL_LIST] },
    Element { name: "changes.row", about: "A repository or changed file", groups: &[PANEL_ROW] },
    Element { name: "changes.empty", about: "What the changes panel shows without repositories", groups: &[EMPTY] },
    simple!("changes.check", "A file's or repository's checkbox in the changes panel: the checked files are committed"),
    Element {
        name: "changes.commit",
        about: "The changes panel's commit box, a footer under its list: the message, Amend, the Commit button",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "10"),
            ("gap", Len, "8"),
            ("border", Color, "$foreground/10"),
            ("border_top_width", Len, "1"),
            ("background", Color, "$muted/40"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element { name: "changes.commit.button", about: "The commit box's Amend switch", groups: &[HEADER_BUTTON] },
    Element {
        name: "changes.commit.count",
        about: "How many files the commit box will commit",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "changes.commit.error",
        about: "Why the last commit failed (git's or a hook's output)",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$danger")]],
    },
    Element {
        name: "changes.commit.done",
        about: "The commit the commit box last made",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "browser",
        about: "A browser tab: a web page with its bar",
        groups: &[&[("background", Color, "$background"), ("font_size", Len, "$text_sm")]],
    },
    Element {
        name: "browser.toolbar",
        about: "A browser tab's bar: back, forward, reload, the address field",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_x", Len, "6"),
            ("gap", Len, "4"),
            ("background", Color, "$tab_bar_background"),
            ("border", Color, "$border"),
            ("border_bottom_width", Len, "1"),
        ]],
    },
    simple!("browser.address", "A browser tab's address field"),
    simple!("browser.button", "A button in a browser tab's bar"),
    Element { name: "browser.message", about: "What a browser tab shows without its page (an error)", groups: &[EMPTY] },
    Element {
        name: "git_log",
        about: "The Git Log tab: the history of the workspace's repositories, with its graph",
        groups: &[&[("background", Color, "$background"), ("font_size", Len, "$text_sm")]],
    },
    Element {
        name: "git_log.toolbar",
        about: "The Git Log's bar: search, the repository, branch and user filters, refresh",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_x", Len, "6"),
            ("gap", Len, "4"),
            ("background", Color, "$tab_bar_background"),
            ("border", Color, "$border"),
            ("border_bottom_width", Len, "1"),
        ]],
    },
    Element { name: "git_log.search", about: "The Git Log's search field (subject, hash, author)", groups: &[&[("width", Len, "260")]] },
    simple!("git_log.button", "A button in the Git Log's bar"),
    Element {
        name: "git_log.count",
        about: "How many commits the Git Log shows",
        groups: &[&[("padding_x", Len, "6"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element { name: "git_log.message", about: "What the Git Log shows without commits (loading, an error)", groups: &[EMPTY] },
    simple!("git_log.list", "The Git Log's list of commits"),
    Element {
        name: "git_log.row",
        about: "A commit in the Git Log: its graph, refs, subject, author and date",
        groups: &[&[
            ("height", Len, "$row_height"),
            ("padding_right", Len, "8"),
            ("gap", Len, "8"),
            ("text", Color, "$text"),
            ("hover_background", Color, "$row_hover"),
            ("selected_background", Color, "$row_selected"),
            ("selected_text", Color, ""),
        ]],
    },
    Element {
        name: "git_log.row.author",
        about: "A commit's author in the Git Log",
        groups: &[&[("width", Len, "160"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "git_log.row.date",
        about: "A commit's date in the Git Log",
        groups: &[&[("width", Len, "120"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "git_log.graph",
        about: "The Git Log's graph: a lane per line of history, its dots and lines; `color_1` … `color_6` color the \
                branches in turn",
        groups: &[&[
            ("lane_width", Len, "14"),
            ("line_width", Len, "1.5"),
            ("dot_size", Len, "8"),
            ("padding_left", Len, "4"),
            ("color_1", Color, "$base.blue"),
            ("color_2", Color, "$base.green"),
            ("color_3", Color, "$base.magenta"),
            ("color_4", Color, "$base.yellow"),
            ("color_5", Color, "$base.cyan"),
            ("color_6", Color, "$base.red"),
        ]],
    },
    Element {
        name: "git_log.ref",
        about: "A branch on a commit in the Git Log; `git_log.ref_head` is the one checked out, `git_log.ref_remote` a \
                remote one, `git_log.ref_tag` a tag",
        groups: &[&[
            ("padding_x", Len, "5"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("background", Color, "$base.green/20"),
            ("text", Color, "$base.green"),
        ]],
    },
    Element {
        name: "git_log.ref_head",
        about: "The branch checked out, on its commit in the Git Log",
        groups: &[&[("background", Color, "$base.yellow/25"), ("text", Color, "$base.yellow"), ("font_weight", Num, "600")]],
    },
    Element {
        name: "git_log.ref_remote",
        about: "A remote branch on a commit in the Git Log",
        groups: &[&[("background", Color, "$base.magenta/20"), ("text", Color, "$base.magenta")]],
    },
    Element {
        name: "git_log.ref_tag",
        about: "A tag on a commit in the Git Log",
        groups: &[&[("background", Color, "$base.cyan/20"), ("text", Color, "$base.cyan")]],
    },
    Element {
        name: "git_log.details",
        about: "The Git Log's side: the selected commit's message, author, refs and files",
        groups: &[&[
            ("start_width", Len, "380"),
            ("background", Color, "$panel_background"),
            ("border", Color, "$border"),
            ("border_left_width", Len, "1"),
        ]],
    },
    Element {
        name: "git_log.details.info",
        about: "The selected commit's message and who made it",
        groups: &[&[("padding", Len, "10"), ("gap", Len, "6"), ("border", Color, "$border"), ("border_bottom_width", Len, "1")]],
    },
    Element {
        name: "git_log.details.subject",
        about: "The selected commit's first line",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "600")]],
    },
    Element {
        name: "git_log.details.body",
        about: "The rest of the selected commit's message",
        groups: &[&[("font_size", Len, "$text_sm")]],
    },
    Element {
        name: "git_log.details.meta",
        about: "The selected commit's author, dates",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    simple!("git_log.details.hash", "The selected commit's hash: clicking it copies the whole hash"),
    Element {
        name: "git_log.details.files_title",
        about: "The line over the selected commit's files",
        groups: &[&[
            ("padding_x", Len, "10"),
            ("padding_y", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "600"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element { name: "git_log.files", about: "The selected commit's files", groups: &[LIST] },
    Element { name: "git_log.file", about: "A file of the selected commit: clicking it shows its diff", groups: &[ROW] },
    Element { name: "scratches", about: "The scratch files panel", groups: &[PANEL, &[("start_height", Len, "220")], IMAGE] },
    Element { name: "scratches.header", about: "The scratches panel's title bar", groups: &[HEADER, HEADER_MARGIN] },
    Element { name: "scratches.header.button", about: "A button in the scratches panel's title bar", groups: &[HEADER_BUTTON] },
    Element { name: "scratches.list", about: "The scratches panel's list of rows", groups: &[PANEL_LIST] },
    Element { name: "scratches.row", about: "A scratch file", groups: &[PANEL_ROW] },
    Element { name: "scratches.empty", about: "What the scratches panel shows without files", groups: &[EMPTY] },
    Element {
        name: "shells",
        about: "The shells panel: the shells the agents in the workspace's terminals run commands in",
        groups: &[PANEL, &[("start_height", Len, "180")], IMAGE],
    },
    Element { name: "shells.header", about: "The shells panel's title bar", groups: &[HEADER, HEADER_MARGIN] },
    Element { name: "shells.header.button", about: "A button in the shells panel's title bar", groups: &[HEADER_BUTTON] },
    Element { name: "shells.list", about: "The shells panel's list of rows", groups: &[PANEL_LIST] },
    Element { name: "shells.row", about: "A shell: the command it runs and how long it has run", groups: &[PANEL_ROW] },
    Element { name: "shells.empty", about: "What the shells panel shows without shells", groups: &[EMPTY] },
    Element {
        name: "history",
        about: "The Session History panel: the conversations Claude and Codex saved, here or in every folder",
        groups: &[PANEL, &[("start_height", Len, "320")], IMAGE],
    },
    Element {
        name: "history.header",
        about: "The Session History panel's title bar (in a tab: its search box, edge to edge with the rows)",
        groups: &[HEADER, &[("tabbed_margin", Len, "8")]],
    },
    Element { name: "history.header.button", about: "A button in the Session History panel's title bar", groups: &[HEADER_BUTTON] },
    Element {
        name: "history.search",
        about: "The Session History panel's search box",
        groups: &[&[
            ("height", Len, "28"),
            ("padding_x", Len, "8"),
            ("gap", Len, "4"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text_muted"),
            ("background", Color, "$foreground/5"),
        ]],
    },
    Element { name: "history.search.icon", about: "The search box's mark", groups: &[&[("size", Len, "14")]] },
    Element {
        name: "history.search.row",
        about: "The search box's row under the title bar (in a tab, the box is in the title bar)",
        groups: &[&[("padding_x", Len, "8"), ("padding_bottom", Len, "4")]],
    },
    Element {
        name: "history.crumb",
        about: "Where the list is: Back and the folder (or worktree) listed, else All folders",
        groups: &[&[
            ("height", Len, "28"),
            ("padding_left", Len, "16"),
            ("padding_right", Len, "16"),
            ("margin_top", Len, "6"),
            ("gap", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "500"),
            ("text", Color, "$foreground"),
        ]],
    },
    Element { name: "history.crumb.icon", about: "The listed folder's mark", groups: &[&[("size", Len, "14")]] },
    Element {
        name: "history.folder",
        about: "A folder with sessions (the outer list), a worktree under its repository: a click lists its sessions",
        groups: &[&[
            ("height", Len, "30"),
            ("indent", Len, "16"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "8"),
            ("gap", Len, "8"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$foreground"),
            ("detail_font_size", Len, "$text_xs"),
            ("detail_text", Color, "$muted.foreground"),
            ("icon_size", Len, "14"),
            ("icon_color", Color, "$muted.foreground"),
            ("chevron_size", Len, "12"),
            ("hover_background", Color, "$foreground/7"),
            ("current_background", Color, "$foreground/10"),
        ]],
    },
    Element { name: "history.list", about: "The Session History panel's list of rows", groups: &[PANEL_LIST] },
    Element {
        name: "history.group",
        about: "A group's heading: its project (or agent) and how many sessions it holds; clicking folds it",
        groups: &[&[
            ("height", Len, "26"),
            ("padding_x", Len, "6"),
            ("gap", Len, "6"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "600"),
            ("text", Color, "$text_muted"),
            ("count_text", Color, "$muted.foreground"),
            ("hover_background", Color, "$foreground/9"),
            ("chevron_size", Len, "12"),
        ]],
    },
    Element {
        name: "history.row",
        about: "A session: its title and age, the latest thing said, its agent, messages, model, folder and branch; a click opens it, a double click resumes it in a chat",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("margin_bottom", Len, "2"),
            ("gap", Len, "2"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("title_weight", Num, "500"),
            ("detail_font_size", Len, "$text_xs"),
            ("text", Color, "$foreground"),
            ("detail_text", Color, "$muted.foreground"),
            ("preview_text", Color, "$text_muted"),
            ("meta_gap", Len, "4"),
            ("hover_background", Color, "$foreground/7"),
            ("selected_background", Color, "$foreground/10"),
        ]],
    },
    Element {
        name: "history.details",
        about: "An open session's first prompt, folder and buttons",
        groups: &[&[("padding_top", Len, "6"), ("gap", Len, "6"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "history.details.prompt",
        about: "An open session's first prompt",
        groups: &[&[("padding", Len, "8"), ("radius", Len, "6"), ("background", Color, "$foreground/5"), ("text", Color, "$foreground")]],
    },
    simple!("history.details.button", "A button of an open session: Resume in Chat, Resume in Terminal, View Log"),
    Element {
        name: "history.more",
        about: "Show more sessions: reads older ones",
        groups: &[&[
            ("height", Len, "28"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
            ("hover_background", Color, "$foreground/7"),
        ]],
    },
    Element { name: "history.empty", about: "What the Session History panel shows without sessions", groups: &[EMPTY] },
    Element {
        name: "services",
        about: "The services panel: the dev servers agents run through Tern (`tern --service`) in the workspace's folder",
        groups: &[PANEL, &[("start_height", Len, "160")], IMAGE],
    },
    Element { name: "services.header", about: "The services panel's title bar", groups: &[HEADER, HEADER_MARGIN] },
    Element { name: "services.header.button", about: "A button in the services panel's title bar", groups: &[HEADER_BUTTON] },
    Element { name: "services.list", about: "The services panel's list of rows", groups: &[PANEL_LIST] },
    Element { name: "services.row", about: "A service: its name, command, ports and state, with Restart and Stop", groups: &[PANEL_ROW] },
    Element {
        name: "services.row.button",
        about: "A button on a service's row: restart, stop (shown under the pointer)",
        groups: &[HEADER_BUTTON],
    },
    Element {
        name: "services.row.port",
        about: "A service's ports: opens the first",
        groups: &[&[
            ("height", Len, "20"),
            ("padding_x", Len, "6"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("background", Color, "$muted"),
            ("hover_background", Color, "$foreground/12"),
        ]],
    },
    Element { name: "services.empty", about: "What the services panel shows without services", groups: &[EMPTY] },
    Element {
        name: "chat",
        about: "A Claude chat tab: its timeline over the message box",
        groups: &[&[("background", Color, "$background")], IMAGE],
    },
    Element { name: "chat.timeline", about: "The chat's conversation, which scrolls", groups: &[&[("padding_top", Len, "0")]] },
    Element {
        name: "chat.fade",
        about: "Where the conversation fades out as it scrolls under the tab bar, into `color`",
        groups: &[&[("height", Len, "24"), ("color", Color, "$background")]],
    },
    Element {
        name: "chat.foot",
        about: "The message box and the cards over it, laid over the bottom of the conversation, which scrolls on under it",
        groups: &[&[("background", Color, "$background/0")]],
    },
    Element {
        name: "chat.card.base",
        about: "Under a card in the message box's place: keeps it opaque over the conversation scrolling under it",
        groups: &[&[("background", Color, "$background")]],
    },
    Element {
        name: "chat.lane",
        about: "The column a chat's rows and message box sit in, centered",
        groups: &[&[("max_width", Len, "784"), ("padding_x", Len, "24")]],
    },
    Element {
        name: "chat.row",
        about: "A line of the chat: a message, a notice, a request; the space under it is the chat's",
        groups: &[&[("padding_bottom", Len, "16")]],
    },
    Element {
        name: "chat.reply",
        about: "Claude's reply (Markdown)",
        groups: &[&[("font_size", Len, "$text_sm"), ("text", Color, "$foreground/90")]],
    },
    Element {
        name: "chat.user",
        about: "The user's message, in a bubble on the right",
        groups: &[&[
            ("max_width", Len, "588"),
            ("padding_x", Len, "16"),
            ("padding_y", Len, "10"),
            ("radius", Len, "20"),
            ("border_width", Len, "0"),
            ("border", Color, "$foreground/6"),
            ("background", Color, "$info.background/28"),
            ("text", Color, "$foreground"),
            ("font_size", Len, "$text_sm"),
            ("found_border", Color, "$warning.background"),
            // The theme's selection is near the bubble's own blue, so text
            // selected in the bubble needs a wash of its own to show.
            ("selection", Color, "$foreground/30"),
        ]],
    },
    Element {
        name: "chat.diffs",
        about: "The files a finished turn changed, under its last reply: a card of rows",
        groups: &[&[
            ("padding", Len, "8"),
            ("gap", Len, "2"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/9"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.diffs.header",
        about: "A turn diff's N changed files and its counts",
        groups: &[&[("gap", Len, "6"), ("padding_x", Len, "4"), ("padding_bottom", Len, "4")]],
    },
    Element { name: "chat.diffs.row", about: "A changed file's line: the file, and its diff toggle", groups: &[&[("gap", Len, "2")]] },
    Element {
        name: "chat.diffs.file",
        about: "A changed file: its icon, name, folder and counts; it opens the file",
        groups: &[&[
            ("gap", Len, "6"),
            ("min_width", Len, "0"),
            ("height", Len, "1.5rem"),
            ("padding_x", Len, "4"),
            ("radius", Len, "6"),
            ("hover_background", Color, "$foreground/5"),
        ]],
    },
    Element { name: "chat.diffs.name", about: "A changed file's name", groups: &[&[("text", Color, "$foreground")]] },
    Element { name: "chat.diffs.dir", about: "A changed file's folder, dim", groups: &[&[("text", Color, "$muted.foreground")]] },
    Element { name: "chat.diffs.patches", about: "A changed file's edits, opened: a diff each", groups: &[&[("padding_left", Len, "8")]] },
    Element {
        name: "chat.agent",
        about: "A subagent's card, as T3 Code draws it: its mark, title, what it does or found, how long it ran; click to open its conversation",
        groups: &[&[
            ("gap", Len, "10"),
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/9"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("hover_background", Color, "$foreground/4"),
        ]],
    },
    Element {
        name: "chat.agent.avatar",
        about: "A subagent's round mark, its state's dot at its corner",
        groups: &[&[("width", Len, "24"), ("height", Len, "24"), ("radius", Len, "12"), ("background", Color, "$foreground/7")]],
    },
    Element {
        name: "chat.agent.bot",
        about: "The bot in a subagent's mark",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.agent.dot",
        about: "A subagent's state on its mark: running, done, failed, stopped",
        groups: &[&[
            ("width", Len, "8"),
            ("height", Len, "8"),
            ("radius", Len, "4"),
            ("border_width", Len, "1.5"),
            ("border", Color, "$background"),
            ("background", Color, "$base.cyan"),
            ("done_background", Color, "$success"),
            ("failed_background", Color, "$danger"),
            ("stopped_background", Color, "$muted.foreground"),
            ("waiting_background", Color, "$warning"),
        ]],
    },
    Element { name: "chat.agent.head", about: "A subagent card's title line", groups: &[&[("gap", Len, "6")]] },
    Element {
        name: "chat.agent.title",
        about: "A subagent's title",
        groups: &[&[("font_size", Len, "$text_xs"), ("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.agent.detail",
        about: "What a subagent does now, or what it found",
        groups: &[&[("font_size", Len, "0.6875rem"), ("text", Color, "$muted.foreground"), ("failed_text", Color, "$danger")]],
    },
    Element {
        name: "chat.agent.meta",
        about: "A subagent's kind, model, tokens and time",
        groups: &[&[("font_size", Len, "0.6875rem"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.agent.tag",
        about: "A subagent's Background mark, and its news (Finished, Failed)",
        groups: &[&[
            ("font_size", Len, "0.625rem"),
            ("padding_x", Len, "5"),
            ("radius", Len, "4"),
            ("background", Color, "$foreground/7"),
            ("text", Color, "$muted.foreground"),
            ("failed_text", Color, "$danger"),
        ]],
    },
    Element {
        name: "chat.agents",
        about: "Subagents started together, as one line: their marks, how many, how they stand; click to list them",
        groups: &[&[
            ("height", Len, "1.75rem"),
            ("gap", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
            ("live_text", Color, "$base.cyan"),
            ("failed_text", Color, "$danger"),
        ]],
    },
    Element {
        name: "chat.agent_head",
        about: "Over a subagent's conversation: back to the one that started it, its title, how it stands, Stop",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding_x", Len, "12"),
            ("padding_y", Len, "6"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$background"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.agent_foot",
        about: "In the message box's place under a subagent's conversation: it runs on its own",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding_x", Len, "12"),
            ("padding_y", Len, "8"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/9"),
            ("background", Color, "$background"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.background",
        about: "Over the message box: the work running in the background (subagents, commands), Details and Stop",
        groups: &[&[
            ("gap", Len, "6"),
            ("padding_x", Len, "10"),
            ("padding_y", Len, "4"),
            ("radius", Len, "8"),
            ("background", Color, "$background"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.diff.comment",
        about: "A comment on lines of a turn's diff, under them: its lines, its words (or the box it is written in)",
        groups: &[&[
            ("gap", Len, "6"),
            ("padding_x", Len, "10"),
            ("padding_y", Len, "8"),
            ("margin_y", Len, "4"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$background"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "chat.cite.cards",
        about: "The passages a sent message cites, over its words (T3 Code's citation cards)",
        groups: &[&[("gap", Len, "6"), ("margin_bottom", Len, "6")]],
    },
    Element {
        name: "chat.cite.card",
        about: "A cited passage: a click goes to the reply it is from",
        groups: &[&[
            ("padding_x", Len, "10"),
            ("padding_y", Len, "6"),
            ("radius", Len, "8"),
            ("background", Color, "#00000059"),
            ("hover", Color, "#00000080"),
            ("text", Color, "$muted.foreground"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element { name: "chat.cite.quote", about: "Its words, two lines at most", groups: &[&[("max_height", Len, "40")]] },
    Element {
        name: "chat.cite.comment",
        about: "The user's comment on it",
        groups: &[&[("margin_top", Len, "6"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.cite.editor",
        about: "The comment on a citation being written, over the message box",
        groups: &[&[("gap", Len, "6"), ("padding_x", Len, "12"), ("padding_top", Len, "8"), ("font_size", Len, "$text_xs")]],
    },
    Element { name: "chat.cite.editor.quote", about: "The passage it is on", groups: &[&[("text", Color, "$muted.foreground")]] },
    Element {
        name: "chat.comment.chip",
        about: "A diff comment going with the next message, over the message box: its file and lines, its words, Remove",
        groups: &[&[
            ("gap", Len, "4"),
            ("padding_left", Len, "6"),
            ("max_width", Len, "320"),
            ("radius", Len, "6"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("font_size", Len, "$text_xs"),
        ]],
    },
    Element {
        name: "chat.background.row",
        about: "A piece of background work, listed: its kind, its name; it opens a subagent",
        groups: &[&[
            ("gap", Len, "6"),
            ("height", Len, "1.5rem"),
            ("padding_x", Len, "6"),
            ("radius", Len, "6"),
            ("hover_background", Color, "$foreground/5"),
        ]],
    },
    Element {
        name: "chat.find",
        about: "Find in chat (⌘F): the bar over the chat's top right corner, and the matches it marks in replies",
        groups: &[&[
            ("top", Len, "8"),
            ("right", Len, "16"),
            ("width", Len, "340"),
            ("padding_x", Len, "8"),
            ("padding_y", Len, "4"),
            ("gap", Len, "4"),
            ("radius", Len, "8"),
            ("background", Color, "$popover/95"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
            ("icon_size", Len, "14"),
            ("icon_color", Color, "$muted.foreground"),
            ("match_background", Color, "$warning.background/35"),
            ("current_background", Color, "$warning.background/80"),
        ]],
    },
    Element {
        name: "chat.find.count",
        about: "The find bar's 3/12, or No results",
        groups: &[&[("padding_x", Len, "4"), ("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.find.divider",
        about: "A hairline between the find bar's parts",
        groups: &[&[("width", Len, "1"), ("height", Len, "16"), ("margin_x", Len, "2"), ("background", Color, "$border")]],
    },
    simple!("chat.find.button", "The find bar's previous, next and close buttons"),
    Element {
        name: "chat.selection",
        about: "The bar over text selected in the chat: Add to chat, Ask in side chat",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding", Len, "3"),
            ("radius", Len, "12"),
            ("background", Color, "$popover/95"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
        ]],
    },
    Element {
        name: "chat.selection.button",
        about: "A button on the selection bar",
        groups: &[&[("radius", Len, "9"), ("font_size", Len, "$text_sm"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.selection.divider",
        about: "The hairline between the selection bar's buttons",
        groups: &[&[("width", Len, "1"), ("height", Len, "18"), ("background", Color, "$border")]],
    },
    Element {
        name: "chat.queued",
        about: "A message waiting for the running turn to end, at the end of the conversation: a dashed bubble, not filled, as it isn't sent yet",
        groups: &[&[
            ("max_width", Len, "588"),
            ("padding_x", Len, "12"),
            ("padding_y", Len, "10"),
            ("radius", Len, "16"),
            ("border_width", Len, "1"),
            ("border_style", Text, "dashed"),
            ("border", Color, "$muted.foreground/45"),
            ("text", Color, "$foreground/80"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "chat.queued.label",
        about: "Over the waiting messages: Queued, sends after this turn (or Paused, not sent)",
        groups: &[&[
            ("height", Len, "1.25rem"),
            ("gap", Len, "6"),
            ("margin_bottom", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element { name: "chat.queued.label.icon", about: "That line's icon", groups: &[&[("size", Len, "0.75rem")]] },
    Element {
        name: "chat.queued.controls",
        about: "Under a waiting message: Steer (or Send), Edit and Remove",
        groups: &[&[("height", Len, "1.5rem"), ("gap", Len, "2"), ("margin_top", Len, "2")]],
    },
    Element {
        name: "chat.queued.editor",
        about: "A waiting message being edited in place: its box, then Cancel and Save",
        groups: &[&[("max_width", Len, "588"), ("gap", Len, "6")]],
    },
    Element {
        name: "chat.queued.editor.box",
        about: "The box a waiting message is edited in",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "8"),
            ("radius", Len, "16"),
            ("border_width", Len, "1"),
            ("border", Color, "$ring"),
            ("background", Color, "$background"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$foreground"),
        ]],
    },
    Element { name: "chat.queued.editor.buttons", about: "Under that box: what it is, Cancel and Save", groups: &[&[("gap", Len, "4")]] },
    Element {
        name: "chat.queued.editor.title",
        about: "Editing queued message",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.user.meta",
        about: "The buttons under the user's message, shown under the pointer",
        groups: &[&[("height", Len, "1.5rem"), ("gap", Len, "4"), ("margin_top", Len, "2")]],
    },
    Element {
        name: "chat.controls",
        about: "The buttons under a turn's last reply (copy): always shown on the latest, under the pointer on others",
        groups: &[&[("height", Len, "1.25rem"), ("gap", Len, "4"), ("margin_top", Len, "8"), ("margin_left", Len, "-5")]],
    },
    Element { name: "chat.control", about: "A button under a message or a reply", groups: &[&[("text", Color, "$muted.foreground/80")]] },
    Element {
        name: "chat.time",
        about: "A message's time beside its buttons (its whole date as a tooltip)",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground/80"), ("margin_left", Len, "4")]],
    },
    Element {
        name: "chat.control.copied",
        about: "A copy button just after it copied: a check",
        groups: &[&[("text", Color, "$success")]],
    },
    Element {
        name: "chat.control.on",
        about: "A code block button that is on (Wrap lines)",
        groups: &[&[("background", Color, "$accent"), ("text", Color, "$accent.foreground")]],
    },
    Element {
        name: "chat.mention.icon",
        about: "A file's mark in the @ mention list",
        groups: &[&[("size", Len, "0.875rem"), ("margin_right", Len, "8"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.mention.name",
        about: "A file's name in the @ mention list (its folder follows, dim)",
        groups: &[&[("margin_right", Len, "8"), ("font_size", Len, "$text_sm")]],
    },
    Element {
        name: "chat.code.actions",
        about: "In a code block's corner: its language and Copy",
        groups: &[&[("gap", Len, "4"), ("padding_left", Len, "8")]],
    },
    Element {
        name: "chat.code.lang",
        about: "A code block's language",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.meta",
        about: "A note in a card (how many options a question takes)",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "chat.bar",
        about: "A turn's bar under its message: \"Working for 5s\", \"Worked for 42s\" (click to show its work)",
        groups: &[&[
            ("height", Len, "1.5rem"),
            ("gap", Len, "4"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
        ]],
    },
    Element {
        name: "chat.bar.line",
        about: "The line under a turn's bar",
        groups: &[&[("height", Len, "1"), ("margin_top", Len, "6"), ("background", Color, "$border")]],
    },
    Element {
        name: "chat.run",
        about: "A run of work in one line (\"Read 2 files and ran 1 command\"), or thinking: click to open",
        groups: &[&[
            ("height", Len, "1.5rem"),
            ("gap", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
            ("live_text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.run.latest",
        about: "The call a running run makes now, after its sentence",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.run.count",
        about: "How many calls of a run failed",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.run.check",
        about: "The mark of a run that finished well",
        groups: &[&[("width", Len, "0.75rem"), ("height", Len, "0.75rem"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.activity",
        about: "What the running turn does now, at the end of the chat: thinking, or waiting for the user",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.spinner",
        about: "A spinner: a call or a turn at work",
        groups: &[&[
            ("width", Len, "0.875rem"),
            ("height", Len, "0.875rem"),
            ("stroke_width", Len, "1.7"),
            ("text", Color, "$muted.foreground"),
            ("track", Color, "$muted.foreground/20"),
            ("spin", Num, "1"),
        ]],
    },
    Element {
        name: "chat.members",
        about: "An opened run's calls, along a line on their left",
        groups: &[&[
            ("margin_left", Len, "7"),
            ("padding_left", Len, "13"),
            ("border_left_width", Len, "1"),
            ("border", Color, "$foreground/7"),
        ]],
    },
    Element {
        name: "chat.line",
        about: "A call of an opened run: its verb and what it worked on; click to open",
        groups: &[&[
            ("height", Len, "1.625rem"),
            ("gap", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
        ]],
    },
    Element {
        name: "chat.line.target",
        about: "What a call worked on: a file, a command",
        groups: &[&[("text", Color, "$foreground/90"), ("hover_text", Color, "$foreground")]],
    },
    Element {
        name: "chat.line.adds",
        about: "The lines a file change added",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$git_added")]],
    },
    Element {
        name: "chat.line.dels",
        about: "The lines a file change removed",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$git_deleted")]],
    },
    Element {
        name: "chat.peek",
        about: "The card hovering a link in a chat shows: a GitHub pull request or issue, or what a web page says about itself",
        groups: &[&[
            ("width", Len, "24rem"),
            ("gap", Len, "6"),
            ("padding", Len, "12"),
            ("radius", Len, "8"),
            ("background", Color, "$popover.background"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
            ("text", Color, "$foreground"),
        ]],
    },
    Element {
        name: "chat.peek.image",
        about: "A web page's own image, over its card",
        groups: &[&[
            ("margin_left", Len, "-12"),
            ("margin_right", Len, "-12"),
            ("margin_top", Len, "-12"),
            ("margin_bottom", Len, "4"),
            ("height", Len, "12.5rem"),
        ]],
    },
    Element {
        name: "chat.peek.head",
        about: "A link card's first line: the site or repository, number, checks and state",
        groups: &[&[("gap", Len, "6"), ("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.peek.icon",
        about: "The site's mark in a link card's first line",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem")]],
    },
    Element { name: "chat.peek.number", about: "A pull request's or issue's number", groups: &[&[]] },
    Element {
        name: "chat.peek.dot",
        about: "How a pull request's checks stand",
        groups: &[&[
            ("width", Len, "8"),
            ("height", Len, "8"),
            ("radius", Len, "4"),
            ("background", Color, "$muted.foreground"),
            ("open_background", Color, "$success"),
            ("closed_background", Color, "$danger"),
            ("pending_background", Color, "$warning"),
            ("draft_background", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.peek.state",
        about: "A pull request's or issue's state: Open, Draft, Merged, Closed",
        groups: &[&[
            ("padding_x", Len, "6"),
            ("radius", Len, "9"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("font_size", Len, "$text_xs"),
            ("open_text", Color, "$success"),
            ("draft_text", Color, "$muted.foreground"),
            ("merged_text", Color, "$base.magenta"),
            ("closed_text", Color, "$danger"),
        ]],
    },
    Element {
        name: "chat.peek.title",
        about: "A link card's title",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "600"), ("line_clamp", Num, "2")]],
    },
    Element {
        name: "chat.peek.label",
        about: "An issue's label",
        groups: &[&[
            ("max_width", Len, "22rem"),
            ("padding_x", Len, "6"),
            ("radius", Len, "9"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.peek.description",
        about: "What a web page says it is about",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground"), ("line_clamp", Num, "3")]],
    },
    Element {
        name: "chat.peek.foot",
        about: "A link card's last line: who, when, how much; or that there is no preview",
        groups: &[&[("gap", Len, "6"), ("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.peek.placeholder",
        about: "A line's place in a link card while it is read",
        groups: &[&[("height", Len, "0.75rem"), ("radius", Len, "4"), ("background", Color, "$muted")]],
    },
    Element {
        name: "chat.prs.row",
        about: "A pull request a turn opened (\"Opened tern#12 · title\"), or the line of several: click to open",
        groups: &[&[
            ("height", Len, "1.5rem"),
            ("gap", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
        ]],
    },
    Element {
        name: "chat.prs.state",
        about: "A pull request's state icon: open, draft, merged or closed",
        groups: &[&[
            ("width", Len, "0.875rem"),
            ("height", Len, "0.875rem"),
            ("text", Color, "$muted.foreground"),
            ("open_text", Color, "$success"),
            ("draft_text", Color, "$muted.foreground"),
            ("merged_text", Color, "$base.magenta"),
            ("closed_text", Color, "$danger"),
        ]],
    },
    Element { name: "chat.prs.name", about: "A pull request's name: its repository and number", groups: &[&[]] },
    Element { name: "chat.prs.title", about: "A pull request's title, once read", groups: &[&[("text", Color, "$foreground/90")]] },
    Element {
        name: "chat.prs.placeholder",
        about: "The title's place while it is read",
        groups: &[&[("width", Len, "10rem"), ("height", Len, "0.75rem"), ("radius", Len, "4"), ("background", Color, "$foreground/7")]],
    },
    Element {
        name: "chat.prs.chevron",
        about: "Opens the list of several pull requests",
        groups: &[&[("width", Len, "0.75rem"), ("height", Len, "0.75rem")]],
    },
    Element {
        name: "chat.prs.list",
        about: "The pull requests of the line of several, opened",
        groups: &[&[
            ("margin_left", Len, "7"),
            ("padding_left", Len, "13"),
            ("border_left_width", Len, "1"),
            ("border", Color, "$foreground/7"),
        ]],
    },
    Element {
        name: "chat.code",
        about: "An opened call's command or output",
        groups: &[&[
            ("margin_left", Len, "20"),
            ("margin_top", Len, "4"),
            ("margin_bottom", Len, "4"),
            ("padding", Len, "8"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/7"),
            ("background", Color, "$foreground/4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$foreground/90"),
            ("max_height", Len, "256"),
        ]],
    },
    Element {
        name: "chat.result",
        about: "An opened call's result in a look of its own: a file read, search results",
        groups: &[&[
            ("margin_left", Len, "20"),
            ("margin_top", Len, "4"),
            ("margin_bottom", Len, "4"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/7"),
            ("background", Color, "$foreground/4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$foreground/90"),
        ]],
    },
    Element {
        name: "chat.result.head",
        about: "Over a file read: its file and lines",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "6"),
            ("padding_left", Len, "10"),
            ("padding_right", Len, "10"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$foreground/7"),
        ]],
    },
    Element {
        name: "chat.result.body",
        about: "A file read's lines, scrolling past their height",
        groups: &[&[
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "6"),
            ("padding_left", Len, "10"),
            ("padding_right", Len, "10"),
            ("max_height", Len, "256"),
        ]],
    },
    Element {
        name: "chat.result.num",
        about: "Line numbers and counts beside a result",
        groups: &[&[("text", Color, "$muted.foreground/80")]],
    },
    Element {
        name: "chat.result.group",
        about: "A file's matches in search results",
        groups: &[&[
            ("gap", Len, "2"),
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "6"),
            ("padding_left", Len, "10"),
            ("padding_right", Len, "10"),
        ]],
    },
    Element {
        name: "chat.result.note",
        about: "What a result says besides its lines",
        groups: &[&[
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "6"),
            ("padding_left", Len, "10"),
            ("padding_right", Len, "10"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.result.links",
        about: "A web search's links",
        groups: &[&[
            ("margin_left", Len, "20"),
            ("margin_top", Len, "4"),
            ("margin_bottom", Len, "4"),
            ("gap", Len, "4"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "chat.result.link",
        about: "One of them",
        groups: &[&[("gap", Len, "4"), ("text", Color, "$foreground/90"), ("hover_text", Color, "$foreground")]],
    },
    Element {
        name: "chat.rail.filter",
        about: "The rail panel's filter row (Orca's)",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding_left", Len, "10"),
            ("padding_right", Len, "10"),
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "6"),
        ]],
    },
    Element {
        name: "chat.new.label",
        about: "The \"New\" marker's word, over what came while the reader was away (Orca's)",
        groups: &[&[
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "600"),
            ("text", Color, "$info.background"),
            ("margin_right", Len, "12"),
        ]],
    },
    Element { name: "chat.new.line", about: "Its line", groups: &[&[("height", Len, "1"), ("background", Color, "$info.background/50")]] },
    Element {
        name: "chat.stash.badge",
        about: "The stash's tab over the message box (T3 Code's)",
        groups: &[&[
            ("text", Color, "$muted.foreground"),
            ("padding_x", Len, "6"),
            ("padding_y", Len, "2"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("gap", Len, "4"),
        ]],
    },
    Element { name: "chat.stash.badge.icon", about: "Its bookmark", groups: &[&[("width", Len, "12"), ("height", Len, "12")]] },
    Element {
        name: "chat.stash.badge.pulse",
        about: "The color its words and count flash in, as a prompt is stashed",
        groups: &[&[("text", Color, "$foreground"), ("count", Color, "$info.foreground")]],
    },
    Element {
        name: "chat.composer.error",
        about: "Why the message can't be sent (over the length limit)",
        groups: &[&[
            ("padding_left", Len, "12"),
            ("padding_right", Len, "12"),
            ("padding_bottom", Len, "8"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$danger.background"),
        ]],
    },
    Element { name: "chat.tool.exit", about: "A failed command's exit code", groups: &[&[("text", Color, "$danger.background")]] },
    Element {
        name: "chat.image",
        about: "A chat's image shown large over the dimmed window",
        groups: &[&[("gap", Len, "8"), ("text", Color, "#ffffffcc")]],
    },
    Element {
        name: "chat.image.bar",
        about: "Under it: its name, the zoom, Open in tab",
        groups: &[&[("gap", Len, "6"), ("font_size", Len, "$text_xs"), ("max_width", Len, "640")]],
    },
    Element { name: "chat.image.zoom", about: "How far it is zoomed", groups: &[&[("width", Len, "40")]] },
    Element {
        name: "chat.image.tools",
        about: "Drawing on it (T3 Code's annotation): the tools, the colors, Undo, Cancel, Done",
        groups: &[&[("gap", Len, "4"), ("padding", Len, "4"), ("radius", Len, "10"), ("background", Color, "#000000a0")]],
    },
    Element { name: "chat.image.swatches", about: "The colors to draw with", groups: &[&[("gap", Len, "6"), ("padding_x", Len, "8")]] },
    Element {
        name: "chat.image.swatch",
        about: "A color to draw with; the one picked is ringed",
        groups: &[&[
            ("width", Len, "16"),
            ("height", Len, "16"),
            ("radius", Len, "8"),
            ("border_width", Len, "2"),
            ("border", Color, "#ffffff40"),
            ("on_border", Color, "#ffffff"),
        ]],
    },
    Element {
        name: "chat.image.failed",
        about: "Said when a drawing couldn't be put in the image",
        groups: &[&[("text", Color, "$danger"), ("font_size", Len, "$text_xs")]],
    },
    Element {
        name: "chat.image.button",
        about: "A button over it: close, the next one, zoom, open in a tab, a drawing tool (the one picked on its on_background)",
        groups: &[&[
            ("background", Color, "#00000080"),
            ("text", Color, "#ffffffe6"),
            ("radius", Len, "8"),
            ("on_background", Color, "#ffffff33"),
        ]],
    },
    Element {
        name: "chat.tool.images",
        about: "The images in an opened tool call's result",
        groups: &[&[("gap", Len, "6"), ("margin_left", Len, "20"), ("margin_top", Len, "4"), ("margin_bottom", Len, "4")]],
    },
    Element {
        name: "chat.tool.image",
        about: "An image in a tool call's result: its thumbnail",
        groups: &[&[
            ("width", Len, "160"),
            ("height", Len, "120"),
            ("radius", Len, "$radius"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$muted"),
        ]],
    },
    Element {
        name: "chat.user.images",
        about: "The images sent with the user's message, over its bubble",
        groups: &[&[("gap", Len, "6"), ("padding_bottom", Len, "6")]],
    },
    Element {
        name: "chat.user.image",
        about: "An image sent with the user's message: its thumbnail",
        groups: &[&[
            ("width", Len, "120"),
            ("height", Len, "120"),
            ("radius", Len, "$radius"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$muted"),
        ]],
    },
    Element {
        name: "chat.tool.icon",
        about: "The icon of a line of work",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem")]],
    },
    Element {
        name: "chat.tool.error",
        about: "The icon of a call that failed",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem"), ("text", Color, "$danger/70")]],
    },
    Element {
        name: "chat.detail",
        about: "A request's command or input",
        groups: &[&[
            ("margin_top", Len, "2"),
            ("margin_bottom", Len, "6"),
            ("padding", Len, "8"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/7"),
            ("background", Color, "$foreground/4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$foreground/90"),
            ("max_height", Len, "420"),
        ]],
    },
    Element {
        name: "chat.diff",
        about: "An opened file change's diff, or a request's; it scrolls past `max_rows` lines",
        groups: &[&[
            ("margin_left", Len, "20"),
            ("margin_top", Len, "4"),
            ("margin_bottom", Len, "4"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/7"),
            ("max_rows", Num, "18"),
        ]],
    },
    Element {
        name: "chat.reasoning",
        about: "Thinking, opened",
        groups: &[&[
            ("padding_left", Len, "22"),
            ("margin_top", Len, "4"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("max_height", Len, "320"),
        ]],
    },
    Element {
        name: "chat.notice",
        about: "A line from the session: failed, compacted, a warning",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding", Len, "12"),
            ("radius", Len, "$radius_lg"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$muted/20"),
            ("font_size", Len, "$text_sm"),
            ("line_height", Len, "1.25rem"),
            ("text", Color, "$foreground/90"),
            ("error_text", Color, "$danger"),
            ("error_background", Color, "$danger/5"),
        ]],
    },
    Element {
        name: "chat.prompt",
        about: "A request that stops the chat until it is answered (trust the folder, an MCP server's form): the full card",
        groups: &[&[
            ("gap", Len, "8"),
            ("padding_x", Len, "16"),
            ("padding_y", Len, "12"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$foreground/4"),
            ("shadow", Text, "xs"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element { name: "chat.prompt.head", about: "A request's icon and title", groups: &[&[("gap", Len, "8")]] },
    Element {
        name: "chat.prompt.icon",
        about: "A request's icon",
        groups: &[&[("width", Len, "1rem"), ("height", Len, "1rem"), ("margin_top", Len, "2"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.prompt.title",
        about: "What a request asks",
        groups: &[&[("font_weight", Num, "600"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.prompt.content",
        about: "What a request is about, under its title",
        groups: &[&[("gap", Len, "8"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.prompt.path",
        about: "The folder or page a request is about",
        groups: &[&[("font_size", Len, "$text_xs"), ("line_height", Len, "1.125rem"), ("text", Color, "$foreground/85")]],
    },
    Element {
        name: "chat.prompt.question",
        about: "A question over its options",
        groups: &[&[("padding_top", Len, "2"), ("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element { name: "chat.prompt.actions", about: "A request's answers, the default first", groups: &[&[("gap", Len, "8")]] },
    Element {
        name: "chat.prompt.button",
        about: "An answer to a request: trust, submit, decline",
        groups: &[&[("height", Len, "2rem"), ("padding_x", Len, "16"), ("font_weight", Num, "600")]],
    },
    simple!("chat.prompt.option", "An option of a question on a request"),
    Element { name: "chat.elicit.fields", about: "An MCP server's form: its fields", groups: &[&[("gap", Len, "6")]] },
    Element { name: "chat.elicit.input", about: "A text box of an MCP server's form", groups: &[&[("max_width", Len, "420")]] },
    Element { name: "chat.elicit.url", about: "The page an MCP server asks the user to open", groups: &[&[("gap", Len, "8")]] },
    Element {
        name: "chat.approval",
        about: "A tool's request for permission, in the message box's place",
        groups: &[&[
            ("gap", Len, "6"),
            ("padding_x", Len, "10"),
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "8"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$foreground/4"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "chat.approval.head",
        about: "A request's shield, title and cancel",
        groups: &[&[("gap", Len, "6"), ("min_height", Len, "1.5rem")]],
    },
    Element {
        name: "chat.approval.icon",
        about: "A request's shield",
        groups: &[&[
            ("width", Len, "0.875rem"),
            ("height", Len, "0.875rem"),
            ("margin_top", Len, "5"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.approval.title",
        about: "What a request asks",
        groups: &[&[("line_height", Len, "1.5rem"), ("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.approval.close",
        about: "The button that cancels a request (stops the turn)",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.approval.content",
        about: "A request's detail: its command, path or plan",
        groups: &[&[("gap", Len, "6"), ("padding_left", Len, "20"), ("text", Color, "$muted.foreground"), ("max_height", Len, "288")]],
    },
    Element {
        name: "chat.approval.detail",
        about: "A request's command or input",
        groups: &[&[("font_size", Len, "$text_xs"), ("line_height", Len, "1.125rem"), ("text", Color, "$foreground/85")]],
    },
    Element {
        name: "chat.approval.plan",
        about: "The plan a request asks to approve (Markdown)",
        groups: &[&[("text", Color, "$foreground")]],
    },
    Element { name: "chat.approval.more", about: "The row of a request's Details button", groups: &[&[("padding_left", Len, "14")]] },
    Element {
        name: "chat.approval.toggle",
        about: "The button that shows all of a request's detail",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.approval.footer",
        about: "A request's reply box and answers, under a line across it",
        groups: &[&[
            ("gap", Len, "8"),
            ("margin_x", Len, "-10"),
            ("margin_bottom", Len, "-8"),
            ("margin_top", Len, "2"),
            ("padding_y", Len, "6"),
            ("padding_right", Len, "8"),
            ("padding_left", Len, "22"),
            ("border_top_width", Len, "1"),
            ("border", Color, "$border"),
        ]],
    },
    Element {
        name: "chat.approval.reply",
        about: "The box to tell the agent what to do instead",
        groups: &[&[("min_width", Len, "160"), ("padding_y", Len, "2")]],
    },
    Element { name: "chat.approval.buttons", about: "A request's answers", groups: &[&[("gap", Len, "6")]] },
    simple!("chat.approval.option", "An answer to a request: deny, allow"),
    Element {
        name: "chat.question",
        about: "The agent's question, in the message box's place",
        groups: &[&[
            ("radius", Len, "12"),
            ("border_width", Len, "1"),
            ("border", Color, "$primary/28"),
            ("background", Color, "$foreground/4"),
            ("shadow", Text, "sm"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "chat.question.head",
        about: "A question's band: what it asks, which of several, fold and dismiss",
        groups: &[&[
            ("gap", Len, "6"),
            ("min_height", Len, "2.25rem"),
            ("padding_y", Len, "8"),
            ("padding_left", Len, "14"),
            ("padding_right", Len, "6"),
            ("radius_top_left", Len, "11"),
            ("radius_top_right", Len, "11"),
            ("background", Color, "$primary/9"),
        ]],
    },
    Element {
        name: "chat.question.icon",
        about: "A question's icon",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem"), ("margin_top", Len, "3"), ("text", Color, "$primary")]],
    },
    Element {
        name: "chat.question.title",
        about: "What a question asks",
        groups: &[&[("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.question.done",
        about: "The check by an answered question's place",
        groups: &[&[("width", Len, "0.75rem"), ("height", Len, "0.75rem"), ("margin_top", Len, "4"), ("text", Color, "$success")]],
    },
    Element {
        name: "chat.question.step",
        about: "Which of several questions shows (\"1 of 3\")",
        groups: &[&[
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "500"),
            ("line_height", Len, "1.25rem"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element { name: "chat.question.nav", about: "A button in a question's band", groups: &[&[("text", Color, "$muted.foreground")]] },
    Element {
        name: "chat.question.options",
        about: "A question's options",
        groups: &[&[("gap", Len, "6"), ("padding_x", Len, "14"), ("padding_top", Len, "10"), ("padding_bottom", Len, "4")]],
    },
    Element {
        name: "chat.question.option",
        about: "An option of a question: its number, label and what it means",
        groups: &[&[
            ("gap", Len, "10"),
            ("padding_x", Len, "12"),
            ("padding_y", Len, "10"),
            ("radius", Len, "10"),
            ("border_width", Len, "1.5"),
            ("border", Color, "transparent"),
            ("background", Color, "$foreground/5"),
            ("hover_background", Color, "$foreground/8"),
            ("selected_background", Color, "$accent"),
            ("selected_border", Color, "$foreground/45"),
        ]],
    },
    Element {
        name: "chat.question.badge",
        about: "An option's number (its key)",
        groups: &[&[
            ("width", Len, "1.375rem"),
            ("height", Len, "1.375rem"),
            ("radius", Len, "6"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/12"),
            ("background", Color, "$background"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "600"),
        ]],
    },
    Element {
        name: "chat.question.picked",
        about: "A picked option's check, in its number's place",
        groups: &[&[
            ("width", Len, "1.375rem"),
            ("height", Len, "1.375rem"),
            ("radius", Len, "6"),
            ("background", Color, "$primary"),
            ("text", Color, "$primary.foreground"),
        ]],
    },
    Element {
        name: "chat.question.pen",
        about: "The pencil by the typed answer",
        groups: &[&[("width", Len, "1.375rem"), ("height", Len, "1.375rem"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.question.check",
        about: "The check or pencil in a 22px badge",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem")]],
    },
    Element { name: "chat.question.label", about: "An option's label", groups: &[&[("gap", Len, "6"), ("font_weight", Num, "500")]] },
    Element {
        name: "chat.question.recommended",
        about: "The pill on the option the agent recommends",
        groups: &[&[
            ("padding_x", Len, "6"),
            ("radius", Len, "999"),
            ("background", Color, "$success/16"),
            ("text", Color, "$success"),
            ("font_size", Len, "0.6875rem"),
            ("line_height", Len, "1rem"),
            ("font_weight", Num, "600"),
        ]],
    },
    Element {
        name: "chat.question.about",
        about: "What an option means",
        groups: &[&[("margin_top", Len, "1"), ("font_size", Len, "0.8125rem"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.question.answer",
        about: "The box to type an answer of one's own",
        groups: &[&[
            ("gap", Len, "10"),
            ("margin_x", Len, "14"),
            ("margin_top", Len, "8"),
            ("padding_x", Len, "12"),
            ("padding_y", Len, "8"),
            ("radius", Len, "10"),
            ("background", Color, "$foreground/5"),
        ]],
    },
    Element {
        name: "chat.question.footer",
        about: "A question's Back and Next / Submit / Skip",
        groups: &[&[("gap", Len, "8"), ("padding_x", Len, "14"), ("padding_top", Len, "12"), ("padding_bottom", Len, "14")]],
    },
    Element {
        name: "chat.question.button",
        about: "Back on a question",
        groups: &[&[
            ("height", Len, "2rem"),
            ("padding_x", Len, "12"),
            ("radius", Len, "8"),
            ("font_size", Len, "0.8125rem"),
            ("font_weight", Num, "600"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.question.confirm",
        about: "Next, Submit or Skip on a question: as wide as \"Submit ↵\", so it keeps its place as its word changes",
        groups: &[&[
            ("height", Len, "2rem"),
            ("min_width", Len, "92"),
            ("padding_x", Len, "14"),
            ("radius", Len, "8"),
            ("font_size", Len, "0.8125rem"),
            ("font_weight", Num, "600"),
        ]],
    },
    Element {
        name: "chat.question.strip",
        about: "A hidden question, as a line in the message box's place: click to show it",
        groups: &[&[
            ("gap", Len, "6"),
            ("height", Len, "2.25rem"),
            ("padding_x", Len, "14"),
            ("radius", Len, "12"),
            ("border_width", Len, "1"),
            ("border", Color, "$primary/28"),
            ("background", Color, "$primary/9"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "chat.receipt",
        about: "An answered request, as a line: \"You allowed Bash\"",
        groups: &[&[
            ("gap", Len, "6"),
            ("min_height", Len, "1.5rem"),
            ("font_size", Len, "$text_sm"),
            ("line_height", Len, "1.5rem"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
        ]],
    },
    Element {
        name: "chat.receipt.icon",
        about: "An answered request's shield",
        groups: &[&[("width", Len, "0.875rem"), ("height", Len, "0.875rem"), ("margin_top", Len, "5")]],
    },
    Element { name: "chat.receipt.sentence", about: "What was answered", groups: &[&[("gap", Len, "4")]] },
    Element {
        name: "chat.receipt.chip",
        about: "The tool an answered request was for",
        groups: &[&[
            ("gap", Len, "4"),
            ("max_width", Len, "256"),
            ("padding_x", Len, "6"),
            ("radius", Len, "6"),
            ("background", Color, "$foreground/5"),
            ("text", Color, "$foreground"),
            ("font_size", Len, "$text_xs"),
            ("line_height", Len, "1.25rem"),
        ]],
    },
    Element {
        name: "chat.receipt.chip_icon",
        about: "The icon in a request's tool chip",
        groups: &[&[("width", Len, "0.75rem"), ("height", Len, "0.75rem")]],
    },
    Element {
        name: "chat.receipt.said",
        about: "What the user told the agent with an answer",
        groups: &[&[
            ("margin_left", Len, "20"),
            ("padding_left", Len, "8"),
            ("border_left_width", Len, "2"),
            ("border", Color, "$foreground/10"),
            ("text", Color, "$foreground"),
            ("font_size", Len, "$text_sm"),
            ("max_height", Len, "160"),
        ]],
    },
    Element {
        name: "chat.receipt.detail",
        about: "An answered request, opened: its command, or the questions and answers",
        groups: &[&[
            ("gap", Len, "4"),
            ("padding_left", Len, "20"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("max_height", Len, "288"),
        ]],
    },
    Element {
        name: "chat.receipt.question",
        about: "A question over its answer, in an opened receipt",
        groups: &[&[("font_weight", Num, "500"), ("text", Color, "$foreground/85")]],
    },
    Element {
        name: "chat.composer.row",
        about: "The band the message box sits in",
        groups: &[&[("padding_top", Len, "8"), ("padding_bottom", Len, "16")]],
    },
    Element {
        name: "chat.queue",
        about: "A tray tucked behind the message box: the docked task list, and a paused queue's line",
        groups: &[&[
            ("margin_x", Len, "8"),
            ("margin_bottom", Len, "-8"),
            ("padding_bottom", Len, "8"),
            ("radius_top_left", Len, "12"),
            ("radius_top_right", Len, "12"),
            ("border_width", Len, "1"),
            ("border_bottom_width", Len, "0"),
            ("border", Color, "$foreground/9"),
            ("background", Color, "$muted"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.queue.header",
        about: "A paused queue's line over the message box: Paused · N waiting, Clear all and Resume",
        groups: &[&[("height", Len, "2rem"), ("gap", Len, "6"), ("padding_left", Len, "12"), ("padding_right", Len, "6")]],
    },
    Element {
        name: "chat.queue.title",
        about: "Paused · N waiting; a tray's title",
        groups: &[&[("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element { name: "chat.queue.chevron", about: "The queue's fold arrow", groups: &[&[("size", Len, "0.75rem")]] },
    Element {
        name: "chat.queue.icon",
        about: "The paused queue's mark",
        groups: &[&[("size", Len, "0.875rem"), ("text", Color, "$muted.foreground")]],
    },
    simple!("chat.queue.images", "How many images go with a queued message being edited"),
    Element {
        name: "chat.tray.header",
        about: "The first line of the tray `/mcp` and `/usage` open over the message box: its title, a summary, Read again and Close",
        groups: &[&[("height", Len, "2rem"), ("gap", Len, "6"), ("padding_left", Len, "12"), ("padding_right", Len, "6")]],
    },
    Element {
        name: "chat.tray.summary",
        about: "What the tray's title sums up: 3 servers · 2 connected, the plan",
        groups: &[&[("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.tray.error",
        about: "Why the tray's question failed",
        groups: &[&[("padding_x", Len, "12"), ("padding_bottom", Len, "6"), ("font_size", Len, "$text_sm"), ("text", Color, "$danger")]],
    },
    Element {
        name: "chat.tray.list",
        about: "The tray's rows: MCP servers, usage limits; scrolls past its height",
        groups: &[&[("max_height", Len, "220"), ("padding_x", Len, "6"), ("padding_bottom", Len, "6")]],
    },
    Element {
        name: "chat.tray.row",
        about: "An MCP server in the tray: its dot, name, where it is set up, how it stands, and its buttons",
        groups: &[&[("gap", Len, "8"), ("padding_x", Len, "6"), ("height", Len, "1.875rem")]],
    },
    Element {
        name: "chat.tray.dot",
        about: "How an MCP server stands, as a dot: connected, warn (needs sign-in, connecting), failed, else off",
        groups: &[&[
            ("width", Len, "0.5rem"),
            ("height", Len, "0.5rem"),
            ("radius", Len, "4"),
            ("background", Color, "$muted.foreground/40"),
            ("connected", Color, "$success.background"),
            ("warn", Color, "$warning.background"),
            ("failed", Color, "$danger.background"),
        ]],
    },
    Element {
        name: "chat.tray.name",
        about: "An MCP server's name",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.tray.source",
        about: "Where an MCP server is set up: User, Project, Plugin, claude.ai, ...",
        groups: &[&[
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("padding_x", Len, "5"),
            ("radius", Len, "4"),
            ("background", Color, "$foreground/6"),
        ]],
    },
    Element {
        name: "chat.tray.detail",
        about: "How an MCP server stands: its tools, Needs sign-in, its error",
        groups: &[&[("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.tray.callback",
        about: "Under an MCP server signing in: the box for the address the browser ended on, and Finish",
        groups: &[&[("gap", Len, "6"), ("padding_x", Len, "6"), ("padding_bottom", Len, "6")]],
    },
    Element {
        name: "chat.tray.callback.box",
        about: "The box for the address the browser ended on",
        groups: &[&[("padding_x", Len, "6"), ("radius", Len, "6"), ("border_width", Len, "1"), ("border", Color, "$border")]],
    },
    Element {
        name: "chat.tray.note",
        about: "A line in the tray with nothing to list, or under the usage limits",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_bottom", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.queue.divider",
        about: "The line between the tray's docked tasks and its queued messages",
        groups: &[&[("height", Len, "1"), ("background", Color, "$foreground/9")]],
    },
    Element {
        name: "chat.dock.tasks",
        about: "The task list docked in the tray over the message box: Tasks, how many are done; click to open",
        groups: &[&[
            ("gap", Len, "6"),
            ("padding_x", Len, "12"),
            ("padding_y", Len, "8"),
            ("hover_background", Color, "$accent"),
            ("hover_text", Color, "$accent.foreground"),
        ]],
    },
    Element { name: "chat.dock.tasks.icon", about: "The docked task list's mark", groups: &[&[("size", Len, "1rem")]] },
    Element { name: "chat.dock.tasks.title", about: "Tasks, over the docked list", groups: &[&[("font_weight", Num, "500")]] },
    Element {
        name: "chat.dock.tasks.list",
        about: "The docked task list, opened: scrolls past its height",
        groups: &[&[("max_height", Len, "160"), ("padding_x", Len, "12"), ("padding_bottom", Len, "8")]],
    },
    Element {
        name: "chat.tasks",
        about: "A task list update in an opened run: what changed, or the whole list",
        groups: &[&[("gap", Len, "4"), ("padding_y", Len, "4"), ("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.tasks.header",
        about: "Tasks and how many are done",
        groups: &[&[("gap", Len, "6"), ("font_size", Len, "$text_xs")]],
    },
    Element { name: "chat.tasks.icon", about: "The task list's mark", groups: &[&[("size", Len, "1rem")]] },
    Element { name: "chat.tasks.title", about: "Tasks, over a list", groups: &[&[("font_weight", Num, "500")]] },
    Element { name: "chat.tasks.list", about: "Tasks, one per line", groups: &[&[("gap", Len, "4"), ("padding_y", Len, "4")]] },
    Element {
        name: "chat.tasks.task",
        about: "A task: its status and name (the one in progress stands out, done ones are struck)",
        groups: &[&[("gap", Len, "6")]],
    },
    Element { name: "chat.tasks.status", about: "A task's status icon", groups: &[&[("size", Len, "0.875rem"), ("margin_top", Len, "3")]] },
    Element { name: "chat.tasks.note", about: "Tasks unchanged, or why the plan changed", groups: &[&[("font_size", Len, "$text_xs")]] },
    Element {
        name: "chat.tasks.more",
        about: "Full task list: opens the whole list under an update",
        groups: &[&[("gap", Len, "4"), ("padding_y", Len, "2"), ("font_size", Len, "$text_xs")]],
    },
    Element { name: "chat.tasks.chevron", about: "The full task list's fold arrow", groups: &[&[("size", Len, "0.875rem")]] },
    Element {
        name: "chat.composer.base",
        about: "Under the message box: keeps it opaque over the queue tucked behind it",
        groups: &[&[("radius", Len, "14"), ("background", Color, "$background")]],
    },
    Element {
        name: "chat.composer.lift",
        about: "Behind the message box: the shadow it takes while the conversation goes on under it",
        groups: &[&[("radius", Len, "14"), ("background", Color, "$background"), ("shadow", Text, "lg")]],
    },
    Element {
        name: "chat.composer",
        about: "The message box: what the user types, and its buttons",
        groups: &[&[
            ("padding", Len, "6"),
            ("gap", Len, "2"),
            ("radius", Len, "14"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/9"),
            ("background", Color, "$foreground/4"),
            ("shadow", Text, "xs"),
        ]],
    },
    Element {
        name: "chat.suggestion",
        about: "The agent's guess at the next message, in the empty message box",
        // The padding is the box's own: its text starts there.
        groups: &[&[
            ("padding_x", Len, "10"),
            ("padding_y", Len, "8"),
            ("gap", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("line_height", Len, "1.25rem"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.suggestion.key",
        about: "The key that takes the suggested message: a click takes it too",
        groups: &[&[
            ("height", Len, "1.125rem"),
            ("padding_x", Len, "5"),
            ("radius", Len, "4"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/15"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("hover_text", Color, "$foreground"),
        ]],
    },
    Element { name: "chat.composer.bar", about: "The message box's buttons", groups: &[&[("gap", Len, "2"), ("padding_top", Len, "2")]] },
    Element {
        name: "chat.composer.button",
        about: "A button in the message box: attach, the permissions",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    simple!("chat.composer.chip", "A mode the chat is in, in the message box (Plan): click to leave it"),
    Element {
        name: "chat.composer.model",
        about: "The model button in the message box",
        groups: &[&[
            ("height", Len, "1.75rem"),
            ("max_width", Len, "256"),
            ("padding_x", Len, "8"),
            ("gap", Len, "6"),
            ("radius", Len, "8"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "500"),
            ("text", Color, "$foreground/80"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "chat.composer.effort",
        about: "The effort level after the model's name",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.composer.caret",
        about: "The model button's caret",
        groups: &[&[("size", Len, "0.75rem"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.place",
        about: "Over a draft's message box: where it works (Current checkout, New worktree), the branch a new one starts from",
        groups: &[&[("gap", Len, "4"), ("padding_x", Len, "6")]],
    },
    Element { name: "chat.place.button", about: "A choice over a draft's message box", groups: &[&[("text", Color, "$muted.foreground")]] },
    Element {
        name: "chat.place.note",
        about: "Words over a draft's message box: its worktree being made",
        groups: &[&[("gap", Len, "6"), ("padding_x", Len, "8"), ("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.usage",
        about: "The account's limits in a chat's message box (the usage bar's numbers). Clicking them opens `usage.card`",
        groups: &[&[
            ("height", Len, "1.75rem"),
            ("padding_x", Len, "8"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "chat.usage.name",
        about: "The account's name before its limits in a chat's message box",
        groups: &[&[("text", Color, "$foreground"), ("font_weight", Num, "500")]],
    },
    Element {
        name: "chat.context.card",
        about: "How full the context window is, its limit and its handoff: under the details card's Context line, once clicked",
        groups: &[&[
            ("width", Len, "288"),
            ("padding", Len, "16"),
            ("gap", Len, "8"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$popover"),
            ("shadow", Text, "lg"),
        ]],
    },
    Element {
        name: "chat.context.card.title",
        about: "The context card's Context",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "500"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.context.card.readout",
        about: "The context card's 45k/200k (22.5%)",
        groups: &[&[("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.context.card.track",
        about: "The context card's bar: its width is the full window",
        groups: &[&[("width", Len, "256"), ("height", Len, "6"), ("radius", Len, "3"), ("background", Color, "$foreground/10")]],
    },
    Element {
        name: "chat.context.card.fill",
        about: "The used part of the context card's bar; critical_background past 90%",
        groups: &[&[
            ("height", Len, "6"),
            ("radius", Len, "3"),
            ("background", Color, "$primary"),
            ("critical_background", Color, "$danger.background"),
        ]],
    },
    Element {
        name: "chat.context.card.mark",
        about: "Where the limit hands off, on the context card's bar",
        groups: &[&[
            ("top", Len, "-2"),
            ("width", Len, "2"),
            ("height", Len, "10"),
            ("radius", Len, "1"),
            ("background", Color, "$warning.background"),
        ]],
    },
    Element {
        name: "chat.context.card.line",
        about: "The lines between the context card's parts",
        groups: &[&[("height", Len, "1"), ("margin_y", Len, "4"), ("background", Color, "$border")]],
    },
    Element {
        name: "chat.context.card.row",
        about: "A choice in the context card: hand off at a limit, then start a fresh chat",
        groups: &[&[("min_height", Len, "24"), ("gap", Len, "6"), ("font_size", Len, "$text_sm"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "chat.context.card.note",
        about: "The context card's smaller text: what a handoff is, or where it was written",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element { name: "chat.models.anchor", about: "Holds the model button and, while open, the model picker over it", groups: &[&[]] },
    Element {
        name: "chat.models",
        about: "Where the model picker sits over the model button",
        groups: &[&[("bottom", Len, "30"), ("right", Len, "0")]],
    },
    Element { name: "chat.voice.anchor", about: "Holds the mic button and, while it records, the level meter over it", groups: &[&[]] },
    Element {
        name: "chat.voice",
        about: "The microphone's level over the mic while it records (T3 Code's voice pill)",
        groups: &[&[
            ("bottom", Len, "38"),
            ("right", Len, "0"),
            ("height", Len, "32"),
            ("padding_x", Len, "12"),
            ("radius", Len, "16"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$popover"),
            ("shadow", Text, "md"),
        ]],
    },
    Element {
        name: "chat.voice.note",
        about: "What dictation says over the mic: no speech heard, or why it failed",
        groups: &[&[
            ("max_width", Len, "352"),
            ("min_height", Len, "32"),
            ("padding_left", Len, "12"),
            ("padding_right", Len, "4"),
            ("gap", Len, "4"),
            ("radius", Len, "16"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$popover"),
            ("shadow", Text, "md"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
            ("error_text", Color, "$danger"),
        ]],
    },
    Element {
        name: "chat.composer.effort.icon",
        about: "The marks after the level on the model button: fast, Ultracode",
        groups: &[&[("size", Len, "0.75rem"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "new_tab",
        about: "The menu of the tabs' +: the search, the icons, then the agents or what the search found",
        groups: &[&[
            ("width", Len, "288"),
            ("radius", Len, "11"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("background", Color, "$popover"),
            ("text", Color, "$foreground"),
            ("shadow", Text, "xl"),
        ]],
    },
    Element {
        name: "new_tab.search",
        about: "The search, a line under it",
        groups: &[&[
            ("height", Len, "37"),
            ("padding_x", Len, "8"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$foreground/10"),
        ]],
    },
    Element {
        name: "new_tab.tools",
        about: "The row of icons, a line under it",
        groups: &[&[("padding", Len, "5"), ("gap", Len, "2"), ("border_bottom_width", Len, "1"), ("border", Color, "$foreground/10")]],
    },
    Element {
        name: "new_tab.tool",
        about: "An icon of the row, and its gear: hover_background and hover_text under the pointer and the keys",
        groups: &[&[
            ("width", Len, "36"),
            ("height", Len, "28"),
            ("radius", Len, "7"),
            ("icon_size", Len, "16"),
            ("text", Color, "$muted.foreground"),
            ("hover_background", Color, "$foreground/10"),
            ("hover_text", Color, "$foreground"),
        ]],
    },
    Element {
        name: "new_tab.list",
        about: "The agents, or what the search found, scrolling past max_height",
        groups: &[&[("padding", Len, "5"), ("gap", Len, "1"), ("max_height", Len, "420")]],
    },
    Element {
        name: "new_tab.row",
        about: "A line of the menu and of those beside it: hover_background under the pointer and the keys",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "9"),
            ("radius", Len, "7"),
            ("font_size", Len, "$text_sm"),
            ("hover_background", Color, "$foreground/9"),
        ]],
    },
    Element {
        name: "new_tab.detail",
        about: "What a line is of, or its keys, at its end",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element { name: "new_tab.icon", about: "A line's icon", groups: &[&[("size", Len, "16"), ("text", Color, "$muted.foreground")]] },
    Element {
        name: "new_tab.arrow",
        about: "The small icon at a line's end",
        groups: &[&[("size", Len, "14"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "new_tab.grip",
        about: "The handle of a line that can be dragged",
        groups: &[&[("size", Len, "14"), ("text", Color, "$muted.foreground/60")]],
    },
    Element {
        name: "new_tab.note",
        about: "Nothing found, or what to type",
        groups: &[&[("padding", Len, "14"), ("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "new_tab.agent",
        about: "The menu beside an agent",
        groups: &[&[
            ("width", Len, "190"),
            ("padding", Len, "5"),
            ("radius", Len, "11"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("background", Color, "$popover"),
            ("text", Color, "$foreground"),
            ("shadow", Text, "xl"),
        ]],
    },
    Element {
        name: "new_tab.order",
        about: "The menu beside the gear: the icons in order, and the hidden ones",
        groups: &[&[
            ("width", Len, "270"),
            ("padding", Len, "5"),
            ("radius", Len, "11"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("background", Color, "$popover"),
            ("text", Color, "$foreground"),
            ("shadow", Text, "xl"),
        ]],
    },
    Element {
        name: "new_tab.heading",
        about: "A title in it",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "new_tab.line",
        about: "A line between its parts",
        groups: &[&[("height", Len, "1"), ("margin_y", Len, "5"), ("background", Color, "$foreground/10")]],
    },
    Element {
        name: "new_tab.empty",
        about: "Where icons are dropped to hide them, while none is",
        groups: &[&[
            ("height", Len, "32"),
            ("margin_x", Len, "4"),
            ("radius", Len, "7"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "model_picker",
        about: "The model picker: the agents' rail, the models and the levels, then the footer",
        groups: &[&[
            ("width", Len, "552"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("background", Color, "$popover"),
            ("text", Color, "$foreground"),
            ("shadow", Text, "xl"),
        ]],
    },
    Element {
        name: "model_picker.body",
        about: "The rail, the models and the levels side by side: one height, whatever is in them",
        groups: &[&[("height", Len, "346")]],
    },
    Element {
        name: "model_picker.rail",
        about: "The agents whose models there are, the starred ones first",
        groups: &[&[("width", Len, "44"), ("padding", Len, "4"), ("gap", Len, "4"), ("background", Color, "$muted/30")]],
    },
    Element {
        name: "model_picker.rail.line",
        about: "The line under the star",
        groups: &[&[("height", Len, "1"), ("background", Color, "$foreground/10")]],
    },
    Element {
        name: "model_picker.rail.agents",
        about: "The agents, scrolling when they are many",
        groups: &[&[("height", Len, "293"), ("gap", Len, "4")]],
    },
    Element {
        name: "model_picker.tab",
        about: "An agent in the rail (or the star)",
        groups: &[&[
            ("width", Len, "36"),
            ("height", Len, "36"),
            ("radius", Len, "8"),
            ("padding_x", Len, "0"),
            ("hover_background", Color, "$foreground/10"),
        ]],
    },
    Element {
        name: "model_picker.tab.star",
        about: "The star atop the rail",
        groups: &[&[("size", Len, "20"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "model_picker.tab.bar",
        about: "The bar beside the tab shown",
        groups: &[&[("top", Len, "8"), ("width", Len, "3"), ("height", Len, "20"), ("radius", Len, "2"), ("background", Color, "$ring")]],
    },
    Element {
        name: "model_picker.column",
        about: "The search and the models",
        groups: &[&[("border_left_width", Len, "1"), ("border", Color, "$foreground/10"), ("background", Color, "$muted/40")]],
    },
    Element {
        name: "model_picker.search",
        about: "The search over the models, a line under it: focus_border while the keys move in the models",
        groups: &[&[
            ("height", Len, "36"),
            ("margin_x", Len, "12"),
            ("margin_top", Len, "6"),
            ("gap", Len, "4"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("focus_border", Color, "$ring"),
        ]],
    },
    Element {
        name: "model_picker.search.icon",
        about: "Its icon",
        groups: &[&[("size", Len, "16"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "model_picker.list",
        about: "The models, scrolling",
        groups: &[&[("height", Len, "303"), ("padding_x", Len, "12"), ("padding_y", Len, "10"), ("gap", Len, "2")]],
    },
    Element {
        name: "model_picker.row",
        about: "A model: hover_background under the pointer and the keys",
        groups: &[&[
            ("min_height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "8"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("hover_background", Color, "$foreground/9"),
        ]],
    },
    Element {
        name: "model_picker.check",
        about: "The check on the model, and the level, in use",
        groups: &[&[("size", Len, "14"), ("text", Color, "$foreground")]],
    },
    Element {
        name: "model_picker.star",
        about: "A model's star, shown under the pointer",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    Element { name: "model_picker.star.on", about: "The star of a starred model", groups: &[&[("text", Color, "$warning")]] },
    Element {
        name: "model_picker.key",
        about: "The key that picks a model",
        groups: &[&[
            ("height", Len, "20"),
            ("padding_x", Len, "5"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("background", Color, "$muted"),
        ]],
    },
    Element {
        name: "model_picker.note",
        about: "No models, or an agent being asked",
        groups: &[&[("padding", Len, "20"), ("font_size", Len, "$text_sm"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "model_picker.levels",
        about: "The reasoning levels of the model in use",
        groups: &[&[
            ("width", Len, "192"),
            ("border_left_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$muted/40"),
        ]],
    },
    Element {
        name: "model_picker.levels.header",
        about: "Their title, the model's name at its end",
        groups: &[&[
            ("height", Len, "36"),
            ("margin_x", Len, "12"),
            ("margin_top", Len, "6"),
            ("gap", Len, "8"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element { name: "model_picker.levels.model", about: "The model's name there", groups: &[&[("font_size", Len, "$text_xs")]] },
    Element {
        name: "model_picker.levels.list",
        about: "The levels",
        groups: &[&[("padding_x", Len, "8"), ("padding_top", Len, "10"), ("gap", Len, "2")]],
    },
    Element {
        name: "model_picker.level",
        about: "A level",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "8"),
            ("gap", Len, "8"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_sm"),
        ]],
    },
    Element {
        name: "model_picker.level.own",
        about: "The mark on the level the model runs at by itself",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground/70")]],
    },
    Element {
        name: "model_picker.levels.none",
        about: "A model without levels",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_x", Len, "16"),
            ("padding_top", Len, "10"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "model_picker.footer",
        about: "The picker's footer: where it opens, the speed, Ultracode and the permissions",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "8"),
            ("gap", Len, "8"),
            ("border_top_width", Len, "1"),
            ("border", Color, "$foreground/10"),
            ("background", Color, "$muted/40"),
        ]],
    },
    Element {
        name: "model_picker.footer.label",
        about: "What a choice in the footer is of",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "model_picker.segments",
        about: "A choice in the footer",
        groups: &[&[("padding", Len, "2"), ("radius", Len, "8"), ("background", Color, "$foreground/6")]],
    },
    Element {
        name: "model_picker.segment",
        about: "One of it",
        groups: &[&[
            ("height", Len, "24"),
            ("padding_x", Len, "8"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("hover_background", Color, "transparent"),
        ]],
    },
    Element {
        name: "model_picker.segment.on",
        about: "The one picked",
        groups: &[&[
            ("height", Len, "24"),
            ("padding_x", Len, "8"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$foreground"),
            ("background", Color, "$foreground/12"),
        ]],
    },
    Element {
        name: "model_picker.mode",
        about: "The permissions in the footer",
        groups: &[&[
            ("height", Len, "28"),
            ("padding_x", Len, "8"),
            ("gap", Len, "6"),
            ("radius", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
            ("hover_background", Color, "$foreground/9"),
        ]],
    },
    Element {
        name: "chat.send",
        about: "The round send button (stop while the agent works)",
        groups: &[&[("width", Len, "32"), ("height", Len, "32"), ("radius", Len, "16")]],
    },
    Element {
        name: "chat.attachments",
        about: "The files going with the next message, over its text",
        groups: &[&[("gap", Len, "8"), ("padding_x", Len, "4"), ("padding_top", Len, "6"), ("padding_bottom", Len, "8")]],
    },
    Element {
        name: "chat.attachment",
        about: "An image going with the next message: its thumbnail",
        groups: &[&[
            ("width", Len, "56"),
            ("height", Len, "56"),
            ("radius", Len, "8"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$background"),
        ]],
    },
    Element {
        name: "chat.attachment.remove",
        about: "The button on an attached image that takes it off",
        groups: &[&[("width", Len, "16"), ("height", Len, "16"), ("radius", Len, "8")]],
    },
    Element {
        name: "chat.commands",
        about: "The slash commands matching what the user types, over the message box",
        groups: &[&[
            ("padding", Len, "4"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$border"),
            ("background", Color, "$popover"),
            ("shadow", Text, "lg"),
        ]],
    },
    Element {
        name: "chat.commands.heading",
        about: "The heading over the slash commands",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_top", Len, "6"),
            ("padding_bottom", Len, "4"),
            ("font_size", Len, "0.6875rem"),
            ("font_weight", Num, "600"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.commands.row",
        about: "A slash command: its name over what it does",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("gap", Len, "1"),
            ("radius", Len, "8"),
            ("text", Color, "$text"),
            ("hover_background", Color, "$accent/50"),
            ("selected_background", Color, "$accent"),
            ("selected_text", Color, ""),
        ]],
    },
    Element {
        name: "chat.commands.name",
        about: "A slash command's name",
        groups: &[&[("font_size", Len, "$text_xs"), ("font_weight", Num, "500")]],
    },
    Element {
        name: "chat.commands.about",
        about: "What a slash command does",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "chat.commands.note",
        about: "The slash command list's line while it loads or matches nothing",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "chat.model",
        about: "A model in the chat's model menu: its name over what it is",
        groups: &[&[
            ("gap", Len, "2"),
            ("padding_y", Len, "2"),
            ("detail_font_size", Len, "$text_xs"),
            ("detail_text", Color, "$text_muted"),
        ]],
    },
    Element { name: "panel_group", about: "A panel group: a panel the user added, holding the panels dragged onto it", groups: &[PANEL] },
    Element {
        name: "panel_group.header",
        about: "A panel group's bar while the layout is edited, over its top: it drags the group, and holds its layout and close buttons",
        groups: &[&[
            ("margin_top", Len, "3"),
            ("padding_x", Len, "4"),
            ("height", Len, "24"),
            ("gap", Len, "2"),
            ("radius", Len, "$radius"),
            ("background", Color, "$background"),
            ("border", Color, "$primary/60"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
            ("title", Text, ""),
        ]],
    },
    Element {
        name: "widget.chrome",
        about: "Over a widget's right end while the pointer is on it: its grip (drags it) and its close button (puts it away)",
        groups: &[&[("background", Color, "$background"), ("padding_x", Len, "4"), ("gap", Len, "2"), ("radius", Len, "4")]],
    },
    Element {
        name: "widget.chrome.grip",
        about: "The grip that drags a widget; `size` is its icon's",
        groups: &[&[("size", Len, "14"), ("text", Color, "$text_muted")]],
    },
    simple!("widget.chrome.close", "The button that puts a widget away"),
    Element {
        name: "widgets.list.grip",
        about: "The grip on a row of the Widgets list (dragging the row drags the widget into the layout)",
        groups: &[&[("width", Len, "12"), ("height", Len, "12"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "panel_group.header.grip",
        about: "The grip on a panel group's bar",
        groups: &[&[("width", Len, "14"), ("height", Len, "14"), ("text", Color, "$text_muted")]],
    },
    simple!("panel_group.header.button", "A button in a panel group's title bar"),
    Element { name: "panel_group.empty", about: "What a panel group shows without panels", groups: &[EMPTY] },
    Element {
        name: "split.cell",
        about: "A cell of a split (the panels side by side or one under another): it draws the line before it, \
                `line_width` thick",
        groups: &[&[("border", Color, "$border"), ("line_width", Len, "1")]],
    },
    Element {
        name: "panel_group.edit",
        about: "A panel group while the layout is edited",
        groups: &[&[("border", Color, "$primary/40"), ("border_width", Len, "1")]],
    },
    Element {
        name: "panel.edit",
        about: "Over each panel while the layout is edited: it drags the panel, from anywhere on it",
        groups: &[&[("hover_background", Color, "$primary/10")]],
    },
    Element {
        name: "panel_group.seam",
        about: "A strip along a panel group's bottom, and one along its right side, while the layout is edited; `size` is \
                how thick each is",
        groups: &[&[("size", Len, "18")]],
    },
    simple!("panel_group.seam.button", "The button on a seam that adds an empty panel group there: below the group, or beside it"),
    Element {
        name: "usage",
        about: "The usage panel: the Claude account the shown tab runs as (the first one turned on when it isn't a \
                Claude tab) and how much of its plan is used, as a status bar",
        groups: &[
            PANEL,
            &[
                ("start_height", Len, "32"),
                ("padding_x", Len, "6"),
                ("gap", Len, "4"),
                ("font_size", Len, "$text_xs"),
                ("text", Color, "$text"),
            ],
        ],
    },
    Element {
        name: "usage.item",
        about: "The account in the usage bar: its name and limits. Clicking it opens `usage.card`",
        groups: &[&[
            ("height", Len, "22"),
            ("padding_x", Len, "6"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text"),
            ("detail_text", Color, "$text_muted"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element { name: "usage.item.name", about: "An account's name in the usage bar", groups: &[&[("font_weight", Num, "600")]] },
    Element {
        name: "usage.context",
        about: "The shown Claude tab's context window in the usage bar: a ring of how full it is, the percent and the limit \
                it keeps. Clicking it opens `usage.context.card`",
        groups: &[&[
            ("height", Len, "22"),
            ("padding_x", Len, "6"),
            ("gap", Len, "5"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text"),
        ]],
    },
    Element {
        name: "usage.context.ring",
        about: "How full the context window is: its arc (`text`) on its track, full where a limit hands off; `guarded` and \
                `over` are its colors with a limit, and close to it or past it",
        groups: &[&[
            ("width", Len, "13"),
            ("height", Len, "13"),
            ("stroke_width", Len, "2"),
            ("text", Color, "$muted.foreground"),
            ("track", Color, "$muted.foreground/25"),
            ("spin", Num, "0"),
            ("guarded", Color, "$info.background"),
            ("over", Color, "$warning.background"),
        ]],
    },
    Element {
        name: "usage.context.limit",
        about: "Where the limit is typed in `usage.context.card` (5 to 100)",
        groups: &[&[("width", Len, "52")]],
    },
    Element {
        name: "usage.item.limits",
        about: "A service's limits in the usage panel, in one row: those that don't fit are hidden",
        groups: &[&[("height", Len, "$row_height"), ("min_width", Len, "0"), ("gap", Len, "12")]],
    },
    Element {
        name: "usage.item.limit",
        about: "A limit in the usage panel: its name, how much is used, a small bar and when it resets, dropped from the \
                end when they don't fit",
        groups: &[&[("height", Len, "$row_height"), ("min_width", Len, "0"), ("gap", Len, "6")]],
    },
    Element {
        name: "usage.bar",
        about: "A limit's bar: the track. `usage.bar.fill` is the used part, `usage.bar.pace` marks how much would be \
                used by now at an even pace",
        groups: &[&[("height", Len, "6"), ("radius", Len, "3"), ("background", Color, "$foreground/12")]],
    },
    Element { name: "usage.item.bar", about: "The small bar of a limit in the usage panel", groups: &[&[("width", Len, "28")]] },
    Element {
        name: "usage.bar.fill",
        about: "The used part of a limit's bar; `warning` and `critical` are its colors from 80% and 95% used",
        groups: &[&[
            ("radius", Len, "3"),
            ("background", Color, "$info.background"),
            ("warning", Color, "$warning.background"),
            ("critical", Color, "$danger.background"),
        ]],
    },
    Element {
        name: "usage.bar.pace",
        about: "The pace mark on a limit's bar",
        groups: &[&[("width", Len, "2"), ("background", Color, "$text_muted")]],
    },
    Element {
        name: "usage.card",
        about: "What clicking the usage bar's account opens: its plan, every limit with its pace, extra usage, links, and every \
                account, to switch to, open a tab as, rename, turn on or off, add or remove",
        groups: &[&[
            ("width", Len, "340"),
            ("padding_y", Len, "4"),
            ("radius", Len, "$radius_lg"),
            ("background", Color, "$popover"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "lg"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
        ]],
    },
    Element {
        name: "usage.card.section",
        about: "A part of the usage card, with a line above all but the first",
        groups: &[&[("padding_x", Len, "12"), ("padding_y", Len, "8"), ("gap", Len, "4"), ("border", Color, "$border")]],
    },
    Element {
        name: "usage.card.title",
        about: "The usage card's service name",
        groups: &[&[("font_size", Len, "1rem"), ("font_weight", Num, "600")]],
    },
    Element { name: "usage.card.heading", about: "A limit's name and how much is left", groups: &[&[("font_weight", Num, "600")]] },
    Element {
        name: "usage.card.detail",
        about: "Smaller, muted text in the usage card",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "usage.card.error",
        about: "Why the usage card's numbers could not be read",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$danger")]],
    },
    simple!("usage.card.link", "A link in the usage card (refresh, dashboard, status page, add account)"),
    Element {
        name: "usage.card.account",
        about: "An account in the usage card: clicking it runs the shown Claude tab as it (opens a Claude tab as it when \
                the shown tab isn't one); `shown` is the one the card is about",
        groups: &[&[
            ("padding_x", Len, "6"),
            ("padding_y", Len, "4"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("hover_background", Color, "$row_hover"),
            ("shown_background", Color, "$row_selected"),
        ]],
    },
    simple!(
        "usage.card.switch",
        "Turns an account in the usage card on or off: an account turned off is dimmed and \
                can't be run as"
    ),
    Element { name: "usage.card.account.name", about: "An account's name in the usage card", groups: &[&[("font_weight", Num, "600")]] },
    Element {
        name: "system",
        about: "The System widget: how busy the machine is (CPU and memory), as a status bar",
        groups: &[PANEL, &[("start_height", Len, "32")], IMAGE],
    },
    Element { name: "system.empty", about: "What the system panel shows before its first sample", groups: &[EMPTY] },
    Element {
        name: "workspace_status",
        about: "The Workspace Status widget: what changed in the workspace's repos and the services that run there, in one line",
        groups: &[PANEL, &[("start_height", Len, "32"), ("padding_x", Len, "8"), ("gap", Len, "6")], IMAGE],
    },
    Element {
        name: "workspace_status.item",
        about: "The changes or the services of the Workspace Status widget: a click shows its panel",
        groups: &[&[
            ("height", Len, "22"),
            ("padding_x", Len, "6"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "workspace_status.label",
        about: "The ± before the changed files' count",
        groups: &[&[("text", Color, "$text_muted")]],
    },
    simple!("workspace_status.count", "How many files changed (muted while none did)"),
    Element { name: "workspace_status.added", about: "Lines added since HEAD", groups: &[&[("text", Color, "$success.background")]] },
    Element { name: "workspace_status.removed", about: "Lines removed since HEAD", groups: &[&[("text", Color, "$danger.background")]] },
    Element {
        name: "workspace_status.dot",
        about: "The services' dot: `on_background` while one runs",
        groups: &[&[
            ("width", Len, "7"),
            ("height", Len, "7"),
            ("radius", Len, "4"),
            ("background", Color, "$text_muted"),
            ("on_background", Color, "$success.background"),
        ]],
    },
    Element {
        name: "workspace_status.port",
        about: "A running service's port: a click opens it in the browser",
        groups: &[&[("text", Color, "$text_muted"), ("hover_text", Color, "$primary")]],
    },
    Element {
        name: "system.list",
        about: "The system panel's CPU and memory in one row: those that don't fit are hidden",
        groups: &[&[("height", Len, "$row_height"), ("margin_x", Len, "8"), ("margin_y", Len, "4"), ("gap", Len, "10")]],
    },
    Element {
        name: "system.item",
        about: "CPU or memory in the system panel: its label, a graph and the percent",
        groups: &[&[("height", Len, "$row_height"), ("gap", Len, "6"), ("font_size", Len, "$text_xs"), ("text", Color, "$text")]],
    },
    Element { name: "system.label", about: "The name before a system graph: `CPU`, `MEM`", groups: &[&[("text", Color, "$text_muted")]] },
    Element {
        name: "system.spark",
        about: "The CPU's sparkline: a bar per sample, oldest first",
        groups: &[&[("width", Len, "36"), ("height", Len, "10"), ("gap", Len, "1")]],
    },
    Element { name: "system.spark.bar", about: "A sample of the CPU sparkline: the room it may fill", groups: &[&[]] },
    Element {
        name: "system.spark.fill",
        about: "The busy part of a CPU sample; `warning` and `critical` are its colors from 80% and 95%",
        groups: &[&[
            ("min_height", Len, "1"),
            ("radius", Len, "1"),
            ("background", Color, "$text_muted"),
            ("warning", Color, "$warning.background"),
            ("critical", Color, "$danger.background"),
        ]],
    },
    Element {
        name: "system.bar",
        about: "The memory bar: the track. `system.bar.fill` is the part in use",
        groups: &[&[("width", Len, "36"), ("height", Len, "6"), ("radius", Len, "3"), ("background", Color, "$border")]],
    },
    Element {
        name: "system.bar.fill",
        about: "The memory in use on its bar; `warning` and `critical` are its colors from 80% and 95%",
        groups: &[&[
            ("radius", Len, "3"),
            ("background", Color, "$text_muted"),
            ("warning", Color, "$warning.background"),
            ("critical", Color, "$danger.background"),
        ]],
    },
    Element {
        name: "resources.card",
        about: "What clicking the system panel opens, like the model picker: what each workspace's terminals, the \
                background sessions and Tern itself use",
        groups: &[&[
            ("width", Len, "480"),
            ("radius", Len, "10"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/14"),
            ("background", Color, "$popover"),
            ("text", Color, "$foreground"),
            ("shadow", Text, "xl"),
        ]],
    },
    Element {
        name: "resources.body",
        about: "The header, the rows and the footer over the card",
        groups: &[&[("background", Color, "$muted/40"), ("font_size", Len, "$text_sm")]],
    },
    Element {
        name: "resources.header",
        about: "The title and the totals, a line under them",
        groups: &[&[
            ("height", Len, "36"),
            ("margin_x", Len, "12"),
            ("margin_top", Len, "6"),
            ("gap", Len, "12"),
            ("border_bottom_width", Len, "1"),
            ("border", Color, "$foreground/10"),
        ]],
    },
    Element { name: "resources.title", about: "The card's title", groups: &[&[("font_weight", Num, "500")]] },
    Element {
        name: "resources.empty",
        about: "What the Resources card shows before its first sample",
        groups: &[EMPTY, &[("height", Len, "120")]],
    },
    Element {
        name: "resources.total",
        about: "A total in the header: its label and value",
        groups: &[&[("gap", Len, "6"), ("font_size", Len, "$text_xs")]],
    },
    Element {
        name: "resources.total.label",
        about: "A total's label: `CPU`, `Memory`",
        groups: &[&[("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "resources.list",
        about: "The rows: as tall as they are, up to `max_height`",
        groups: &[&[("max_height", Len, "320"), ("padding_x", Len, "8"), ("padding_y", Len, "6")]],
    },
    Element {
        name: "resources.row",
        about: "A row: a workspace, a terminal, a background session or a part of Tern; hover_background under the \
                pointer",
        groups: &[&[
            ("height", Len, "30"),
            ("indent", Len, "$indent"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "8"),
            ("gap", Len, "8"),
            ("radius", Len, "6"),
            ("hover_background", Color, "$foreground/9"),
            ("heading_weight", Num, "500"),
            ("busy_text", Color, "$warning.background"),
            ("detail_text", Color, "$muted.foreground"),
            ("icon_size", Len, "14"),
            ("chevron_size", Len, "12"),
            ("chevron_color", Color, "$muted.foreground"),
        ]],
    },
    Element {
        name: "resources.count",
        about: "How many rows a folder holds",
        groups: &[&[
            ("height", Len, "18"),
            ("padding_x", Len, "5"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "400"),
            ("text", Color, "$muted.foreground"),
            ("background", Color, "$muted"),
        ]],
    },
    Element {
        name: "resources.cpu",
        about: "The CPU column",
        groups: &[&[("width", Len, "3.5rem"), ("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "resources.mem",
        about: "The memory column",
        groups: &[&[("width", Len, "4.5rem"), ("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element { name: "resources.actions", about: "A row's buttons, shown under the pointer", groups: &[&[("gap", Len, "2")]] },
    Element {
        name: "resources.button",
        about: "A button of a row: show, close, end",
        groups: &[&[("text", Color, "$muted.foreground"), ("hover_background", Color, "$foreground/10")]],
    },
    Element {
        name: "resources.spark",
        about: "A workspace's memory over the last minute: a bar per sample, oldest first",
        groups: &[&[("width", Len, "36"), ("height", Len, "12"), ("gap", Len, "1")]],
    },
    Element { name: "resources.spark.bar", about: "A sample of a memory sparkline: the room it may fill", groups: &[&[]] },
    Element {
        name: "resources.spark.fill",
        about: "A memory sample, as a share of the most in the sparkline",
        groups: &[&[("min_height", Len, "1"), ("radius", Len, "1"), ("background", Color, "$muted.foreground/60")]],
    },
    Element {
        name: "resources.footer",
        about: "Under the rows: the sort, the whole machine's numbers",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "8"),
            ("gap", Len, "8"),
            ("border_top_width", Len, "1"),
            ("border", Color, "$foreground/10"),
        ]],
    },
    Element {
        name: "resources.footer.label",
        about: "What the sort choice is of",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "resources.machine",
        about: "The whole machine's CPU and memory, at the footer's end",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$muted.foreground")]],
    },
    Element {
        name: "pane",
        about: "A pane of the center: its tabs and what the active one shows. `focused_border` is its border color while \
                it has focus, `focus_line_*` the line along its top while it has focus with more than one pane",
        groups: &[
            &[("focused_border", Color, ""), ("focus_line_height", Len, "2"), ("focus_line_color", Color, "$primary.background")],
            IMAGE,
        ],
    },
    Element {
        name: "pane.body",
        about: "What a pane's active tab shows, under (or beside) its tabs. `focused_border` is its border color while the \
                pane has focus",
        groups: &[&[("focused_border", Color, "")]],
    },
    Element {
        name: "pane.title",
        about: "The active tab's name on the top edge of `pane.body`, like a TUI box title (`visible: 1` to show it)",
        groups: &[&[
            ("visible", Num, "0"),
            ("top", Len, "-9"),
            ("left", Len, "12"),
            ("padding_x", Len, "6"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "600"),
            ("text", Color, "$text_muted"),
            ("focused_text", Color, "$primary.background"),
            ("background", Color, "$background"),
            ("text_transform", Text, "none"),
        ]],
    },
    Element {
        name: "pane.empty",
        about: "What an empty pane shows",
        groups: &[&[("gap", Len, "12"), ("padding_x", Len, "16"), ("font_size", Len, "$text_sm"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "pane_tab_bar",
        about: "A pane's horizontal tab bar",
        groups: &[&[
            ("background", Color, "$tab_bar_background"),
            ("border", Color, "$border"),
            ("border_bottom_width", Len, "1"),
            // Before the first tab (the traffic lights' corner takes its place).
            ("padding_left", Len, "0"),
        ]],
    },
    Element {
        name: "pane_tab_bar.lead",
        about: "The project before the tabs of the top left pane: its name, the shown tab's worktree, and slashes (T3 Code's)",
        groups: &[&[
            ("height", Len, "32"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "6"),
            ("gap", Len, "8"),
            ("max_width", Len, "380"),
        ]],
    },
    Element {
        name: "pane_tab_bar.tab",
        about: "A tab in a pane's tab bar. `icon_text` colors a terminal or diff icon (file and agent icons keep theirs), \
                `close_text` its close button, `hover_text` its text under the pointer",
        groups: &[BAR_TAB, TAB],
    },
    Element { name: "pane_tab_bar.tab_active", about: "The shown tab of a pane, over `pane_tab_bar.tab`", groups: &[BAR_TAB_ACTIVE, TAB] },
    Element {
        name: "pane_tab_bar.group",
        about: "A tab group's chip in a tab bar (its color is the group's)",
        groups: &[&[
            ("height", Len, "18"),
            ("padding_x", Len, "8"),
            ("radius", Len, "5"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "600"),
            ("text", Color, "$background"),
        ]],
    },
    simple!("pane_tab_bar.button", "The buttons in a tab bar (new tab, split, zoom, layout, close tab)"),
    Element {
        name: "vertical_tabs",
        about: "A pane's tab list down its left",
        groups: &[&[("start_width", Len, "220"), ("background", Color, "$tab_bar_background")], IMAGE],
    },
    Element {
        name: "vertical_tabs.header",
        about: "The bar above the vertical tab list",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_left", Len, "4"),
            ("border", Color, "$border"),
            ("border_bottom_width", Len, "1"),
        ]],
    },
    Element { name: "vertical_tabs.list", about: "The vertical tab list", groups: &[&[("padding", Len, "4"), ("gap", Len, "2")]] },
    Element {
        name: "vertical_tabs.row",
        about: "A tab in the vertical list",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("group_indent", Len, "14"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "4"),
            ("gap", Len, "4"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("hover_background", Color, "$row_hover"),
            ("selected_background", Color, "$row_selected"),
            ("selected_text", Color, ""),
            ("text_transform", Text, "none"),
        ]],
    },
    Element {
        name: "vertical_tabs.group",
        about: "A tab group's header in the vertical list (its color is the group's)",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_left", Len, "8"),
            ("padding_right", Len, "6"),
            ("gap", Len, "8"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "600"),
            ("text", Color, "$background"),
        ]],
    },
    Element {
        name: "file_header",
        about: "The bar above an open file: its path and the Preview / Diff buttons",
        groups: &[&[
            ("height", Len, "$bar_height"),
            ("padding_x", Len, "8"),
            ("gap", Len, "4"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("background", Color, "$tab_bar_background"),
            ("border", Color, "$border"),
            ("border_bottom_width", Len, "1"),
            ("dirty_text", Color, "$warning.background"),
        ]],
    },
    simple!("file_header.button", "The Preview / Diff / VS Code buttons above a file"),
    Element {
        name: "viewer.gutter_marker",
        about: "The inheritance icons in a file's gutter: ↓ is implemented / overridden, ↑ implements / overrides",
        groups: &[&[
            ("implemented", Color, "$info.background"),
            ("overridden", Color, "$info.background"),
            ("implementing", Color, "$success.background"),
            ("overriding", Color, "$success.background"),
        ]],
    },
    Element {
        name: "terminal",
        about: "A terminal tab. Its colors are `terminal.colors`; a `background_opacity` below 1 lets what's behind \
                it (a background image) show through",
        groups: &[&[("padding_x", Len, "8"), ("padding_top", Len, "4"), ("background_opacity", Num, "1")], IMAGE],
    },
    Element {
        name: "terminal.find",
        about: "Find in a terminal (⌘F): the bar over its top right corner, and the matches it marks in the grid",
        groups: &[&[
            ("top", Len, "8"),
            ("right", Len, "16"),
            ("padding_x", Len, "8"),
            ("padding_y", Len, "4"),
            ("gap", Len, "4"),
            ("radius", Len, "$radius"),
            ("background", Color, "$popover"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
            ("field_width", Len, "200"),
            ("icon_size", Len, "14"),
            ("icon_color", Color, "$text_muted"),
            ("match_background", Color, "$warning.background/35"),
            ("current_background", Color, "$warning.background/80"),
        ]],
    },
    Element {
        name: "terminal.find.count",
        about: "The bar's `3/12`; `error_text` when the regex is not valid",
        groups: &[&[
            ("padding_x", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
            ("error_text", Color, "$danger.background"),
        ]],
    },
    simple!("terminal.find.button", "The bar's options, previous, next and close buttons"),
    Element {
        name: "terminal.remote",
        about: "The note over a terminal's bottom right corner while a phone has it (its size, its typing), with \
                Take Back",
        groups: &[&[
            ("bottom", Len, "8"),
            ("right", Len, "16"),
            ("padding_x", Len, "8"),
            ("padding_y", Len, "4"),
            ("gap", Len, "8"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text"),
            ("background", Color, "$popover"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
            ("icon_size", Len, "14"),
            ("icon_color", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "drag_chip",
        about: "What follows the pointer while dragging files, tabs or workspaces",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "4"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("background", Color, "$background"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("shadow", Text, "md"),
        ]],
    },
    Element {
        name: "drop_zone",
        about: "Where a dragged panel or tab would go; `size` is the strip an empty dock shows while a panel is dragged",
        groups: &[&[
            ("background", Color, "$primary/15"),
            ("border", Color, "$primary/60"),
            ("border_width", Len, "2"),
            ("radius", Len, "$radius"),
            ("size", Len, "24"),
        ]],
    },
    Element { name: "drop_zone.hover", about: "A drop zone under the pointer", groups: &[&[("background", Color, "$primary/30")]] },
    Element {
        name: "floating",
        about: "A panel floating over the docks. `width` and `height` are its size when it starts floating,                 `min_width` and `min_height` the least it resizes to, `grip` how wide its resizing edges are",
        groups: &[&[
            ("background", Color, "$background"),
            ("border", Color, "$border"),
            ("border_width", Len, "1"),
            ("radius", Len, "$radius"),
            ("shadow", Text, "lg"),
            ("width", Len, "300"),
            ("height", Len, "400"),
            ("min_width", Len, "0"),
            ("min_height", Len, "0"),
            ("grip", Len, "6"),
        ]],
    },
    Element {
        name: "part_window",
        about: "A panel in a window of its own (GUI only): the window's background around it",
        groups: &[&[("background", Color, "$background")]],
    },
    Element { name: "dialog", about: "Prompts and confirmations", groups: &[&[("width", Len, "420"), ("wide_width", Len, "520")]] },
    Element { name: "dialog.body", about: "A dialog's message, under its title", groups: &[&[("gap", Len, "16")]] },
    Element {
        name: "dialog.note",
        about: "The small line under a dialog's message",
        groups: &[&[("padding_top", Len, "0.5rem"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element { name: "dialog.footer", about: "A dialog's buttons", groups: &[&[("gap", Len, "0.5rem")]] },
    Element {
        name: "dialog.session_history.row",
        about: "A saved conversation in a chat's Session History (/resume): its title and how long ago it changed",
        groups: &[&[("gap", Len, "10")]],
    },
    Element {
        name: "dialog.session_history.age",
        about: "How long ago a saved conversation in Session History changed",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "dialog.pick_account.list",
        about: "The accounts a new Claude tab may run as, in the dialog that asks which",
        groups: &[&[("gap", Len, "2")]],
    },
    Element {
        name: "dialog.pick_account.item",
        about: "An account to run a new Claude tab as: its key, name, email and usage; the one picked (New Session) is `on`",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("gap", Len, "10"),
            ("radius", Len, "$radius"),
            ("hover_background", Color, "$row_hover"),
            ("on_background", Color, "$row_selected"),
        ]],
    },
    Element {
        name: "dialog.pick_account.key",
        about: "The number key that picks an account",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element { name: "dialog.pick_account.name", about: "An account's name", groups: &[&[("font_weight", Num, "600")]] },
    Element {
        name: "dialog.pick_account.detail",
        about: "An account's email and usage",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "palette",
        about: "The command palette (⌘⇧P), Go to File (⌘P) and Search in Files (⌘⇧F), in a dialog `dialog_width` wide",
        groups: &[&[("dialog_width", Len, "640"), ("height", Len, "420"), ("gap", Len, "4")]],
    },
    Element {
        name: "palette.field",
        about: "The palette's search field, with Search in Files' options (`options_gap` apart)",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("gap", Len, "6"),
            ("radius", Len, "$radius"),
            ("border", Color, "$input"),
            ("border_width", Len, "1"),
            ("icon_size", Len, "16"),
            ("icon_color", Color, "$text_muted"),
            ("options_gap", Len, "2"),
        ]],
    },
    simple!("palette.option", "Search in Files' Match Case, Match Whole Word and Use Regular Expression buttons"),
    Element {
        name: "palette.status",
        about: "The line under the field in Search in Files: searching, how many results, or what is wrong with the query",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
            ("error_text", Color, "$danger.background"),
        ]],
    },
    Element { name: "palette.list", about: "The palette's list of commands, files or results", groups: &[&[]] },
    Element {
        name: "palette.row",
        about: "A command, a file in Go to File, or a matching line (its number `line_width` wide and `line_gap` from the text, the matched text in `match_*`)",
        groups: &[
            ROW,
            &[
                ("line_width", Len, "36"),
                ("line_gap", Len, "8"),
                ("code_font_size", Len, "$text_xs"),
                ("match_background", Color, "$warning.background/35"),
                ("match_text", Color, ""),
            ],
        ],
    },
    Element {
        name: "palette.file",
        about: "A file over its matching lines in Search in Files",
        groups: &[ROW, &[("font_weight", Num, "600")]],
    },
    Element { name: "palette.empty", about: "What the palette shows with nothing to list", groups: &[EMPTY] },
    Element {
        name: "palette.footer",
        about: "The keys the palette takes, under its list",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_top", Len, "6"),
            ("gap", Len, "16"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element { name: "welcome", about: "The window with no workspace open", groups: &[&[("width", Len, "520"), ("gap", Len, "24")], IMAGE] },
    Element {
        name: "welcome.title",
        about: "\"Tern\" on the welcome screen",
        groups: &[&[("font_size", Len, "1.875rem"), ("font_weight", Num, "600"), ("text", Color, "$text")]],
    },
    Element {
        name: "welcome.recent",
        about: "A recent folder on the welcome screen",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "4"),
            ("gap", Len, "8"),
            ("radius", Len, "6"),
            ("text", Color, "$text"),
            ("detail_text", Color, "$text_muted"),
            ("detail_font_size", Len, "$text_xs"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "welcome.keys",
        about: "The list of shortcuts on the welcome screen",
        groups: &[&[
            ("padding_top", Len, "16"),
            ("gap", Len, "4"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text"),
            ("detail_text", Color, "$text_muted"),
            ("border", Color, "$border"),
            ("border_top_width", Len, "1"),
        ]],
    },
    Element {
        name: "settings",
        about: "The Settings window",
        groups: &[&[("background", Color, "$background"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.nav",
        about: "The list of sections down the Settings window's side",
        groups: &[&[
            ("width", Len, "240"),
            ("padding", Len, "8"),
            ("gap", Len, "2"),
            ("background", Color, "$panel_background"),
            ("border", Color, "$border"),
            ("border_right_width", Len, "1"),
        ]],
    },
    Element {
        name: "settings.nav_item",
        about: "A section in the Settings window's list",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("gap", Len, "8"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_sm"),
            ("text", Color, "$text_muted"),
            ("hover_background", Color, "$row_hover"),
        ]],
    },
    Element {
        name: "settings.nav.title",
        about: "The word Settings atop the side list",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("height", Len, "40"),
            ("font_size", Len, "$text_sm"),
            ("font_weight", Num, "600"),
            ("text", Color, "$text"),
        ]],
    },
    Element {
        name: "settings.nav.space",
        about: "The space before a group of the side list that shows no heading",
        groups: &[&[("height", Len, "16")]],
    },
    Element {
        name: "settings.nav.caption",
        about: "A group's name in the side list (Preferences, Agents, Code…)",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_top", Len, "16"),
            ("padding_bottom", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "500"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "settings.header",
        about: "The bar atop a settings page: its name, the close button",
        groups: &[&[
            ("height", Len, "48"),
            ("padding_left", Len, "24"),
            ("padding_right", Len, "12"),
            ("border", Color, "$border"),
            ("border_bottom_width", Len, "1"),
        ]],
    },
    Element {
        name: "settings.header.title",
        about: "A settings page's name in its bar",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "500"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.nav_item_active",
        about: "The section shown",
        groups: &[&[("background", Color, "$row_selected"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.page",
        about: "A section's page",
        groups: &[&[
            ("max_width", Len, "896"),
            ("padding_x", Len, "24"),
            ("padding_top", Len, "24"),
            ("padding_bottom", Len, "48"),
            ("gap", Len, "32"),
        ]],
    },
    Element {
        name: "settings.section",
        about: "A titled card of settings on a page: `spacing` above all but the first",
        groups: &[&[("gap", Len, "10"), ("spacing", Len, "32")]],
    },
    Element {
        name: "settings.page_head",
        about: "Over a page within a page (a project's): back, its name, its folder",
        groups: &[&[("gap", Len, "4"), ("padding_x", Len, "8"), ("margin_bottom", Len, "-12")]],
    },
    Element {
        name: "settings.page_head.title",
        about: "The name of a page within a page",
        groups: &[&[("padding_top", Len, "6"), ("font_size", Len, "1.25rem"), ("font_weight", Num, "600"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.section.title",
        about: "A section's title, over its card",
        groups: &[&[("padding_x", Len, "16"), ("font_size", Len, "1rem"), ("font_weight", Num, "600"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.title",
        about: "A page's title",
        groups: &[&[("font_size", Len, "1rem"), ("font_weight", Num, "600"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.group",
        about: "A card of settings rows",
        groups: &[&[
            ("border", Color, "$border/60"),
            ("border_width", Len, "1"),
            ("radius", Len, "12"),
            ("background", Color, "$muted/30"),
        ]],
    },
    Element {
        name: "settings.row",
        about: "A setting: its name and description, its control on the right; `divider_width` is the line above all but the first",
        groups: &[&[
            ("padding_x", Len, "16"),
            ("padding_y", Len, "12"),
            ("gap", Len, "16"),
            ("border", Color, "$border"),
            ("divider_width", Len, "1"),
        ]],
    },
    Element {
        name: "settings.row.title",
        about: "A setting's name",
        groups: &[&[("font_size", Len, "$text_sm"), ("font_weight", Num, "500"), ("text", Color, "$text")]],
    },
    Element {
        name: "settings.row.description",
        about: "What a setting does",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.row.problem",
        about: "Why a setting couldn't be applied",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$danger.background")]],
    },
    Element {
        name: "settings.row.value",
        about: "A setting's current value",
        groups: &[&[("font_size", Len, "$text_sm"), ("text", Color, "$text")]],
    },
    Element { name: "settings.row.field", about: "A setting's text field, on the right of its row", groups: &[&[("width", Len, "120")]] },
    Element {
        name: "settings.badge",
        about: "A word or count by a setting's or section's title (Default, 7 detected), as Orca's",
        groups: &[&[
            ("padding_x", Len, "6"),
            ("padding_y", Len, "1"),
            ("radius", Len, "999"),
            ("border_width", Len, "1"),
            ("border", Color, "$foreground/20"),
            ("background", Color, "$foreground/10"),
            ("font_size", Len, "$text_xs"),
            ("font_weight", Num, "500"),
            ("text", Color, "$text"),
        ]],
    },
    Element {
        name: "settings.agent.logo",
        about: "The box around an agent's logo on the Agents page",
        groups: &[&[
            ("width", Len, "28"),
            ("height", Len, "28"),
            ("radius", Len, "6"),
            ("border_width", Len, "1"),
            ("border", Color, "$border/50"),
            ("background", Color, "$background/50"),
        ]],
    },
    Element {
        name: "settings.agent.command",
        about: "An agent's command line under its name",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.agent.details",
        about: "What an agent's row shows once opened (its arguments field), under its name",
        groups: &[&[("padding_left", Len, "44")]],
    },
    Element {
        name: "settings.switch",
        about: "An on/off switch, off",
        groups: &[&[
            ("width", Len, "30"),
            ("height", Len, "18"),
            ("padding", Len, "2"),
            ("radius", Len, "9"),
            ("background", Color, "$muted.foreground/40"),
        ]],
    },
    Element {
        name: "settings.switch_on",
        about: "An on/off switch, on",
        groups: &[&[("padding_left", Len, "14"), ("background", Color, "$primary")]],
    },
    Element {
        name: "settings.switch.knob",
        about: "The knob of a switch",
        groups: &[&[("width", Len, "14"), ("height", Len, "14"), ("radius", Len, "7"), ("background", Color, "$background")]],
    },
    Element {
        name: "settings.link",
        about: "The secret link to open Tern from another device",
        groups: &[&[
            ("padding_x", Len, "8"),
            ("padding_y", Len, "6"),
            ("radius", Len, "$radius"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text"),
            ("background", Color, "$muted/60"),
        ]],
    },
    Element {
        name: "settings.qr",
        about: "The link as a QR code: `size` is the code's, `color` its dark squares",
        groups: &[&[
            ("size", Len, "132"),
            ("padding", Len, "8"),
            ("radius", Len, "8"),
            ("background", Color, "#ffffff"),
            ("color", Color, "#000000"),
        ]],
    },
    Element {
        name: "settings.device.dot",
        about: "A paired device's dot: `connected_background` while it has a page open",
        groups: &[&[
            ("width", Len, "8"),
            ("height", Len, "8"),
            ("radius", Len, "4"),
            ("background", Color, "$muted.foreground/40"),
            ("connected_background", Color, "$success.background"),
        ]],
    },
    Element {
        name: "settings.ws.row",
        about: "A folder or worktree on the Workspaces page (and a script on the Scripts page): `indent` before a worktree, `hover_background` under the pointer, `selected_background` while ticked, `going_opacity` while deleted",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "9"),
            ("gap", Len, "10"),
            ("border", Color, "$border/50"),
            ("hover_background", Color, "$row_hover"),
            ("selected_background", Color, "$row_hover/60"),
            ("going_opacity", Num, "0.6"),
            ("indent", Len, "20"),
            ("icon_size", Len, "16"),
        ]],
    },
    Element {
        name: "settings.ws.head",
        about: "The line over the Workspaces list: select all, what shows or is selected, and what to do with it",
        groups: &[&[
            ("padding_x", Len, "12"),
            ("padding_y", Len, "6"),
            ("gap", Len, "10"),
            ("min_height", Len, "38"),
            ("border", Color, "$border/50"),
            ("border_bottom_width", Len, "1"),
            ("font_size", Len, "$text_xs"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "settings.ws.check",
        about: "A row's check box on the Workspaces page: on (`on_background`) while selected",
        groups: &[&[
            ("width", Len, "14"),
            ("height", Len, "14"),
            ("radius", Len, "4"),
            ("border_width", Len, "1"),
            ("border", Color, "$muted.foreground/50"),
            ("on_background", Color, "$primary.background"),
            ("on_text", Color, "$primary.foreground"),
            ("icon_size", Len, "10"),
        ]],
    },
    Element {
        name: "settings.ws.spinner",
        about: "Turns in place of a row's check box while it is deleted",
        groups: &[&[
            ("width", Len, "14"),
            ("height", Len, "14"),
            ("stroke_width", Len, "1.7"),
            ("text", Color, "$foreground"),
            ("track", Color, "$muted.foreground/25"),
            ("spin", Num, "1"),
        ]],
    },
    Element {
        name: "settings.ws.chip",
        about: "Where a script runs, on the Scripts page",
        groups: &[&[
            ("padding_x", Len, "6"),
            ("padding_y", Len, "1"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("background", Color, "$muted/80"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "settings.ws.tag",
        about: "The one word about a folder or worktree that matters most for a clean-up, as Orca's: what would be lost (`warn`), merged (`ok`), else idle or what it is",
        groups: &[&[
            ("padding_x", Len, "6"),
            ("padding_y", Len, "1"),
            ("radius", Len, "4"),
            ("font_size", Len, "$text_xs"),
            ("background", Color, "$muted"),
            ("text", Color, "$text_muted"),
        ]],
    },
    Element {
        name: "settings.ws.open_dot",
        about: "By the name of a folder or worktree open in Tern",
        groups: &[&[("width", Len, "6"), ("height", Len, "6"), ("radius", Len, "3"), ("background", Color, "$success.background")]],
    },
    Element {
        name: "settings.ws.detail",
        about: "A row's line under its name: branch, folder, what runs",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.ws.size",
        about: "A row's size, at its right",
        groups: &[&[("width", Len, "72"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.ws.time",
        about: "When a folder or worktree was last used, at the right of its row",
        groups: &[&[("width", Len, "64"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.ws.actions",
        about: "A row's buttons, in place of its size and time while the pointer is on it",
        groups: &[&[("gap", Len, "2"), ("opacity", Num, "0")]],
    },
    Element {
        name: "settings.ws.error",
        about: "Why a worktree could not be deleted, under its row",
        groups: &[&[("padding_left", Len, "48"), ("gap", Len, "8"), ("font_size", Len, "$text_xs"), ("text", Color, "$danger.background")]],
    },
    Element {
        name: "settings.ws.lead",
        about: "What the Workspaces page shows, under its title",
        groups: &[&[("padding_x", Len, "16"), ("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.ws.meta",
        about: "When the Workspaces page last looked, by its title",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted")]],
    },
    Element {
        name: "settings.ws.report",
        about: "What the last clean-up did",
        groups: &[&[("font_size", Len, "$text_xs"), ("text", Color, "$text_muted"), ("padding_x", Len, "16")]],
    },
    Element {
        name: "settings.ws.empty",
        about: "The Workspaces page's line when nothing shows",
        groups: &[&[("padding_y", Len, "24"), ("font_size", Len, "$text_sm"), ("text", Color, "$text_muted")]],
    },
];

pub fn element(name: &str) -> Option<&'static Element> {
    ELEMENTS.iter().find(|e| e.name == name)
}

/// A resolved value.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Len(AbsoluteLength),
    Color(Hsla),
    Num(f32),
    Text(SharedString),
}

/// Every element's properties, resolved for the theme in effect.
#[derive(Default)]
pub struct LooksData {
    props: HashMap<(&'static str, &'static str), Val>,
    /// The built-in tokens' values, for what draws them directly (git colors).
    tokens: HashMap<&'static str, Val>,
    /// What 1rem is: the UI font size.
    rem: Pixels,
    /// In a see-through window, the background under everything: the
    /// theme's, at the window's opacity.
    base: Option<Hsla>,
}

impl LooksData {
    /// Element `name`'s properties that have a value.
    pub fn props_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = (&'static str, &'a Val)> + 'a {
        self.props.iter().filter(move |((el, _), _)| *el == name).map(|((_, prop), v)| (*prop, v))
    }
}

/// [`LooksData`], cheap to clone, so an [`El`] holds it without borrowing
/// the app.
#[derive(Clone, Default)]
pub struct Looks(std::sync::Arc<LooksData>);

impl std::ops::Deref for Looks {
    type Target = LooksData;

    fn deref(&self) -> &LooksData {
        &self.0
    }
}

impl Global for Looks {}

/// What the theme asks for: tokens, and element properties over the
/// defaults. Values are as written (`22`, `"$row_height"`, `"#ff0000"`).
#[derive(Default)]
pub struct Overrides<'a> {
    pub tokens: BTreeMap<&'a str, String>,
    pub elements: BTreeMap<(&'a str, &'a str), String>,
}

/// `v` as the text a value is read from: a number as written, a string as is.
pub fn raw(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Resolves every element's properties: `over` on top of the defaults,
/// `$` names through tokens, other elements and `theme`'s colors. A value
/// that can't be read is reported in `problems` and keeps its default.
pub fn resolve(over: &Overrides, theme: &ThemeColor, rem: Pixels, config_dir: &Path, problems: &mut Vec<String>) -> Looks {
    let colors = theme_colors(theme);
    let r = Resolver { over, colors: &colors, config_dir };
    let mut props = HashMap::new();
    for e in ELEMENTS {
        for &(prop, kind, default) in e.props() {
            let given = over.elements.get(&(e.name, prop)).filter(|v| !v.trim().is_empty());
            if given.is_none() && default.is_empty() {
                continue;
            }
            let v = match given {
                Some(raw) => match r.value(raw, kind, 0) {
                    Ok(v) => Some(v),
                    Err(err) => {
                        problems.push(format!("elements.{}.{prop}: {err}", e.name));
                        None
                    },
                },
                None => None,
            };
            let v = v.or_else(|| match r.value(default, kind, 0) {
                Ok(v) => Some(v),
                // A token the user broke; the token's own entry says why.
                Err(_) => r.builtin(default, kind).ok(),
            });
            let v = match v {
                // Images are read from the config folder.
                Some(Val::Text(t)) if prop == "background_image" && !t.is_empty() => {
                    let path = r.path(&t);
                    if !path.is_file() {
                        problems.push(format!("elements.{}.{prop}: no file {}", e.name, path.display()));
                    }
                    Some(Val::Text(path.to_string_lossy().into_owned().into()))
                },
                v => v,
            };
            if let Some(v) = v {
                props.insert((e.name, prop), v);
            }
        }
    }
    let tokens = TOKENS
        .iter()
        .filter_map(|&(name, _, _)| {
            let raw = format!("${name}");
            [Color, Len, Num].into_iter().find_map(|k| r.value(&raw, k, 0).ok()).map(|v| (name, v))
        })
        .collect();
    let see_through = matches!(props.get(&("window", "background_opacity")), Some(Val::Num(n)) if *n < 1.);
    let base = see_through.then_some(theme.background);
    Looks(std::sync::Arc::new(LooksData { props, tokens, rem, base }))
}

/// The looks of a see-through window: `clear` (resolved with the theme's
/// surfaces at `opacity`), with the window one layer at that opacity. A
/// surface is a background the window's surfaces fill by default (the
/// window's, the title bar's, the panels', the tool strips'...): its value
/// changes when the theme's surfaces turn see-through. A theme can fill one
/// with an opaque color of its own (`"#1a1a1a"`), the same in `solid`
/// (resolved with the opaque theme), which the theme's surfaces don't reach.
/// Laid over the window's background, it would add up to a more opaque
/// layer, and nothing can paint under it less than that; so it takes the
/// window's background, which it then doesn't paint again. One with alpha
/// of its own (`transparent`, `"#00000080"`) stays as given. Elements over
/// other content keep theirs.
pub fn see_through_surfaces(solid: &Looks, clear: &Looks, solid_theme: &ThemeColor, clear_theme: &ThemeColor) -> Looks {
    let by_default = |theme| resolve(&Overrides::default(), theme, solid.rem, Path::new(""), &mut vec![]);
    let (a, b) = (by_default(solid_theme), by_default(clear_theme));
    let base = Val::Color(clear_theme.background);
    let own = |v: &Val, surface: bool, solid: Option<&Val>| match v {
        Val::Color(c) if surface && c.a >= 1. && solid == Some(v) => base.clone(),
        v => v.clone(),
    };
    let props = clear
        .props
        .iter()
        .map(|(key, v)| {
            let surface = key.1.ends_with("background") && !OVER_CONTENT.contains(&key.0) && a.props.get(key) != b.props.get(key);
            (*key, own(v, surface, solid.props.get(key)))
        })
        .collect();
    let tokens = clear
        .tokens
        .iter()
        .map(|(name, v)| {
            let surface = name.ends_with("background") && a.tokens.get(name) != b.tokens.get(name);
            (*name, own(v, surface, solid.tokens.get(name)))
        })
        .collect();
    Looks(std::sync::Arc::new(LooksData { props, tokens, rem: clear.rem, base: clear.base }))
}

/// Token `name` as a size, when `over` sets it (it can't name a color).
pub fn token_px(over: &Overrides, name: &str, rem: Pixels) -> Option<Pixels> {
    over.tokens.get(name)?;
    let colors = HashMap::new();
    let r = Resolver { over, colors: &colors, config_dir: Path::new("") };
    match r.value(&format!("${name}"), Len, 0) {
        Ok(Val::Len(l)) => Some(l.to_pixels(rem)),
        _ => None,
    }
}

/// Problems with the names in `over`: elements, properties and tokens that
/// don't exist, and tokens that can't be read.
pub fn check_names(over: &Overrides, theme: &ThemeColor, problems: &mut Vec<String>) {
    // An element's properties come one after another: one that doesn't
    // exist is told once, not once per property.
    let mut unknown = None;
    for &(name, prop) in over.elements.keys() {
        match element(name) {
            None if unknown == Some(name) => {},
            None => {
                problems.push(format!("elements: no element \"{name}\""));
                unknown = Some(name);
            },
            Some(e) if e.prop(prop).is_none() => {
                let have: Vec<&str> = e.props().map(|p| p.0).collect();
                problems.push(format!("elements.{name}: no property \"{prop}\" (there are: {})", have.join(", ")));
            },
            Some(_) => {},
        }
    }
    let colors = theme_colors(theme);
    let r = Resolver { over, colors: &colors, config_dir: Path::new("") };
    for (name, raw) in &over.tokens {
        // A token takes the kind its users need; one that reads as none is wrong.
        if [Len, Color, Num, Text].iter().all(|k| r.value(raw, *k, 0).is_err())
            && let Err(e) = r.value(raw, Text, 0)
        {
            problems.push(format!("tokens.{name}: {e}"));
        }
    }
}

/// What resolving a `$element.prop` that has no value says: a template
/// leaves such a property unset rather than report it.
pub const UNSET: &str = "unset";

/// Turns the properties a template node writes (`"style"`, `"states"`) and
/// its sizes into values, as [`resolve`] does for elements.
pub struct Props<'a> {
    over: &'a Overrides<'a>,
    colors: HashMap<String, Hsla>,
    config_dir: &'a Path,
}

impl<'a> Props<'a> {
    pub fn new(over: &'a Overrides<'a>, theme: &ThemeColor, config_dir: &'a Path) -> Self {
        Props { over, colors: theme_colors(theme), config_dir }
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver { over: self.over, colors: &self.colors, config_dir: self.config_dir }
    }

    /// `raw`'s properties: those of [`box_prop`] and of `element` (when there is
    /// one). `at` names where they are written, for `problems`.
    pub fn compile(
        &self,
        element: Option<&'static Element>,
        raw: &BTreeMap<String, serde_json::Value>,
        at: &str,
        problems: &mut Vec<String>,
    ) -> HashMap<&'static str, Val> {
        let r = self.resolver();
        let mut out = HashMap::new();
        for (name, v) in raw {
            let found = element.and_then(|e| e.prop(name)).or_else(|| box_prop(name));
            let Some(&(prop, kind, _)) = found else {
                problems.push(format!("{at}: no property \"{name}\""));
                continue;
            };
            let Some(text) = self::raw(v) else {
                problems.push(format!("{at}.{name}: a value is a number or a string"));
                continue;
            };
            match r.value(&text, kind, 0) {
                Ok(v) => _ = out.insert(prop, v),
                Err(e) if e == UNSET => {},
                Err(e) => problems.push(format!("{at}.{name}: {e}")),
            }
        }
        out
    }

    /// `raw` as a size; `None` when it is unset.
    /// `p` as a file: `~/…`, absolute, or relative to the config folder.
    pub fn path(&self, p: &str) -> PathBuf {
        self.resolver().path(p)
    }

    pub fn len(&self, raw: &serde_json::Value, at: &str, problems: &mut Vec<String>) -> Option<AbsoluteLength> {
        let Some(text) = self::raw(raw) else {
            problems.push(format!("{at}: a size is a number or a string"));
            return None;
        };
        match self.resolver().value(&text, Len, 0) {
            Ok(Val::Len(l)) => Some(l),
            Ok(_) => None,
            Err(e) if e == UNSET => None,
            Err(e) => {
                problems.push(format!("{at}: {e}"));
                None
            },
        }
    }
}

struct Resolver<'a> {
    over: &'a Overrides<'a>,
    colors: &'a HashMap<String, Hsla>,
    config_dir: &'a Path,
}

impl Resolver<'_> {
    fn value(&self, raw: &str, kind: Kind, depth: usize) -> Result<Val, String> {
        self.value_in(raw, kind, depth, None)
    }

    /// `raw`, read as the value of token `within` (if any): there `$within`
    /// is the theme color of that name, so `"border": "$border"` works.
    fn value_in(&self, raw: &str, kind: Kind, depth: usize, within: Option<&str>) -> Result<Val, String> {
        let Some(name) = raw.strip_prefix('$') else { return self.literal(raw, kind) };
        // `$name/NN`: the color at NN% of its opacity.
        if kind == Color
            && let Some((base, pct)) = name.rsplit_once('/')
        {
            let pct: f32 = pct
                .trim()
                .parse()
                .ok()
                .filter(|p: &f32| (0. ..=100.).contains(p))
                .ok_or_else(|| format!("\"{pct}\" is not a percentage (0 to 100)"))?;
            return match self.value_in(&format!("${base}"), kind, depth + 1, within)? {
                Val::Color(c) => Ok(Val::Color(c.opacity(pct / 100.))),
                v => Ok(v),
            };
        }
        if depth > 16 {
            return Err(format!("\"${name}\" refers to itself"));
        }
        if within != Some(name) {
            if let Some(v) = self.over.tokens.get(name) {
                return self.value_in(v, kind, depth + 1, Some(name));
            }
            if let Some((_, v, _)) = TOKENS.iter().find(|t| t.0 == name) {
                return self.value_in(v, kind, depth + 1, Some(name));
            }
        }
        // A theme color key before an element's property: `$window.border` is the theme's.
        if kind == Color
            && let Some(c) = theme_color(self.colors, name)
        {
            return Ok(Val::Color(c));
        }
        if let Some((el, prop)) = name.rsplit_once('.')
            && let Some(e) = element(el)
            && let Some(&(_, k, default)) = e.prop(prop)
        {
            if k != kind {
                return Err(format!("\"${name}\" is a {k:?}, not a {kind:?}"));
            }
            let raw = self.over.elements.get(&(e.name, prop)).map_or(default, |s| s.as_str());
            if raw.trim().is_empty() {
                return Err(UNSET.to_owned());
            }
            return self.value(raw, kind, depth + 1);
        }
        Err(format!("no token, element property or theme color \"${name}\""))
    }

    /// `raw` with the built-in tokens only, for when the user's broke it.
    fn builtin(&self, raw: &str, kind: Kind) -> Result<Val, String> {
        let empty = Overrides::default();
        Resolver { over: &empty, colors: self.colors, config_dir: self.config_dir }.value(raw, kind, 0)
    }

    fn literal(&self, raw: &str, kind: Kind) -> Result<Val, String> {
        let raw = raw.trim();
        match kind {
            // Sized by its content, also where its element sets a size.
            Len if raw == AUTO => Ok(Val::Text(AUTO.into())),
            Len => parse_len(raw).map(Val::Len).ok_or_else(|| format!("\"{raw}\" is not a size (22, \"22px\", \"1.5rem\", \"auto\")")),
            Num => raw.parse().map(Val::Num).map_err(|_| format!("\"{raw}\" is not a number")),
            Color => parse_color(raw).map(Val::Color).ok_or_else(|| format!("\"{raw}\" is not a color")),
            Text => Ok(Val::Text(raw.to_owned().into())),
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        if let Some(rest) = p.strip_prefix("~/")
            && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        {
            return PathBuf::from(home).join(rest);
        }
        self.config_dir.join(p)
    }
}

/// A size that is no size: the box takes its content's.
const AUTO: &str = "auto";

fn parse_len(raw: &str) -> Option<AbsoluteLength> {
    let n = |s: &str| s.trim().parse::<f32>().ok().filter(|v| v.is_finite());
    if let Some(r) = raw.strip_suffix("rem") {
        return n(r).map(|v| rems(v).into());
    }
    n(raw.strip_suffix("px").unwrap_or(raw)).map(|v| px(v).into())
}

pub fn parse_color(raw: &str) -> Option<Hsla> {
    match raw {
        "transparent" | "none" => Some(hsla(0., 0., 0., 0.)),
        _ => try_parse_color(raw).ok(),
    }
}

/// The theme's colors by field name (`muted_foreground`, `tab_bar`).
pub fn theme_colors(theme: &ThemeColor) -> HashMap<String, Hsla> {
    let Ok(serde_json::Value::Object(m)) = serde_json::to_value(theme) else { return HashMap::new() };
    m.into_iter().filter_map(|(k, v)| Some((k, serde_json::from_value(v).ok()?))).collect()
}

/// A theme color by its key in theme files (`muted.foreground`,
/// `tab_bar.background`) or its field name (`muted_foreground`).
fn theme_color(colors: &HashMap<String, Hsla>, key: &str) -> Option<Hsla> {
    // The keys whose field isn't the key less `.background`, dots as `_`.
    let field = match key {
        "input.border" => "input".to_owned(),
        "slider.background" => "slider_bar".to_owned(),
        "group_box.title.foreground" => "group_box_foreground".to_owned(),
        _ => {
            let k = key.strip_prefix("base.").unwrap_or(key);
            k.strip_suffix(".background").unwrap_or(k).replace('.', "_")
        },
    };
    colors.get(&field).or_else(|| colors.get(key)).copied()
}

/// The look of element `name`. It reads the properties the element lists in
/// [`ELEMENTS`]; asking for another is a bug, and gives a zero.
pub fn el(name: &'static str, cx: &App) -> El {
    debug_assert!(element(name).is_some(), "no element {name}");
    El { name, looks: looks(cx), inline: None }
}

/// The looks in effect.
pub fn looks(cx: &App) -> Looks {
    static EMPTY: std::sync::LazyLock<Looks> = std::sync::LazyLock::new(|| {
        let theme = ThemeColor::default();
        resolve(&Overrides::default(), &theme, px(16.), Path::new(""), &mut vec![])
    });
    cx.try_global::<Looks>().unwrap_or(&EMPTY).clone()
}

/// A template node's look: element `name` (or none, `""`) with `inline`
/// properties over its own.
pub fn el_with(name: &'static str, inline: std::sync::Arc<HashMap<&'static str, Val>>, cx: &App) -> El {
    El { name, looks: looks(cx), inline: Some(inline) }
}

#[derive(Clone)]
pub struct El {
    name: &'static str,
    looks: Looks,
    /// A template node's own properties, over the element's.
    inline: Option<std::sync::Arc<HashMap<&'static str, Val>>>,
}

impl El {
    fn get(&self, prop: &'static str) -> Option<&Val> {
        if let Some(v) = self.inline.as_ref().and_then(|m| m.get(prop)) {
            return Some(v);
        }
        if self.name.is_empty() {
            return None;
        }
        debug_assert!(element(self.name).is_some_and(|e| e.prop(prop).is_some()), "no property {}.{prop}", self.name);
        self.looks.props.get(&(self.name, prop))
    }

    /// Whether a `background` of `c` would only paint the see-through
    /// window's base over itself. The window already paints it under
    /// everything (gpui-component's root), and a second layer would add up
    /// to a more opaque one; with an opaque window it changes nothing.
    /// Elements that float over other content keep theirs.
    fn repaints_base(&self, c: Hsla) -> bool {
        let Some(base) = self.looks.base else { return false };
        let rgba = |c: Hsla| {
            let c = c.to_rgb();
            [c.r, c.g, c.b, c.a].map(|v| (v * 255.).round() as u8)
        };
        !OVER_CONTENT.contains(&self.name) && rgba(c) == rgba(base)
    }

    /// The value of `prop`, when it has one.
    pub fn val(&self, prop: &'static str) -> Option<Val> {
        self.get(prop).cloned()
    }

    /// Whether `prop` has a value (a default or the user's).
    pub fn is_set(&self, prop: &'static str) -> bool {
        self.get(prop).is_some()
    }

    fn len_opt(&self, prop: &'static str) -> Option<AbsoluteLength> {
        match self.get(prop) {
            Some(Val::Len(l)) => Some(*l),
            _ => None,
        }
    }

    pub fn len(&self, prop: &'static str) -> AbsoluteLength {
        self.len_opt(prop).unwrap_or_else(|| px(0.).into())
    }

    /// A size in pixels (rems at the UI font size).
    pub fn px_opt(&self, prop: &'static str) -> Option<Pixels> {
        self.len_opt(prop).map(|l| l.to_pixels(self.looks.rem))
    }

    pub fn px(&self, prop: &'static str) -> Pixels {
        self.len(prop).to_pixels(self.looks.rem)
    }

    fn color_opt(&self, prop: &'static str) -> Option<Hsla> {
        match self.get(prop) {
            Some(Val::Color(c)) => Some(*c),
            _ => None,
        }
    }

    pub fn color(&self, prop: &'static str) -> Hsla {
        self.color_opt(prop).unwrap_or_else(|| hsla(0., 0., 0., 0.))
    }

    pub fn num_opt(&self, prop: &'static str) -> Option<f32> {
        match self.get(prop) {
            Some(Val::Num(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn num(&self, prop: &'static str) -> f32 {
        self.num_opt(prop).unwrap_or(0.)
    }

    pub fn text(&self, prop: &'static str) -> SharedString {
        match self.get(prop) {
            Some(Val::Text(t)) => t.clone(),
            _ => SharedString::default(),
        }
    }

    /// Whether `visible` is unset or not 0.
    pub fn visible(&self) -> bool {
        self.num_opt("visible").is_none_or(|v| v != 0.)
    }

    /// `text` as this element writes labels (`text_transform`).
    pub fn label(&self, text: impl Into<SharedString>) -> SharedString {
        let text = text.into();
        match self.text("text_transform").as_ref() {
            "uppercase" => text.to_uppercase().into(),
            "lowercase" => text.to_lowercase().into(),
            "capitalize" => {
                let mut c = text.chars();
                c.next().map_or_else(SharedString::default, |f| (f.to_uppercase().collect::<String>() + c.as_str()).into())
            },
            _ => text,
        }
    }

    /// Every box property of the element that is set (see [`BOX`]); call it
    /// after the code's own styling, so these win.
    pub fn apply<S: Styled>(&self, mut s: S) -> S {
        if !self.visible() {
            s.style().display = Some(Display::None);
        }
        let l = |p| self.len_opt(p);
        let size = |v: Option<AbsoluteLength>| v.map(|v| Length::Definite(v.into()));
        let st = s.style();
        // A share of the parent's room, from nothing: `"grow": "{used}"` and
        // `"grow": "{left}"` side by side draw a bar `used` percent full.
        if let Some(g) = self.num_opt("grow") {
            st.flex_grow = Some(g.max(0.));
            st.flex_shrink = Some(1.);
            st.flex_basis = Some(relative(0.).into());
            st.min_size.width = Some(px(0.).into());
            st.min_size.height = Some(px(0.).into());
        }
        if let Some(v) = size(l("width")) {
            st.size.width = Some(v);
        }
        if let Some(v) = size(l("height")) {
            st.size.height = Some(v);
        }
        if let Some(v) = size(l("min_width")) {
            st.min_size.width = Some(v);
        }
        if let Some(v) = size(l("min_height")) {
            st.min_size.height = Some(v);
        }
        if let Some(v) = size(l("max_width")) {
            st.max_size.width = Some(v);
        }
        if let Some(v) = size(l("max_height")) {
            st.max_size.height = Some(v);
        }
        // General, then by axis, then by side: the most specific wins.
        let pick =
            |side: &'static str, axis: &'static str, all: &'static str| self.len_opt(side).or(self.len_opt(axis)).or(self.len_opt(all));
        let pad = [
            pick("padding_top", "padding_y", "padding"),
            pick("padding_right", "padding_x", "padding"),
            pick("padding_bottom", "padding_y", "padding"),
            pick("padding_left", "padding_x", "padding"),
        ];
        let mar = [
            pick("margin_top", "margin_y", "margin"),
            pick("margin_right", "margin_x", "margin"),
            pick("margin_bottom", "margin_y", "margin"),
            pick("margin_left", "margin_x", "margin"),
        ];
        let pick1 = |side: &'static str, all: &'static str| self.len_opt(side).or(self.len_opt(all));
        let border = [
            pick1("border_top_width", "border_width"),
            pick1("border_right_width", "border_width"),
            pick1("border_bottom_width", "border_width"),
            pick1("border_left_width", "border_width"),
        ];
        let radius = [
            pick1("radius_top_left", "radius"),
            pick1("radius_top_right", "radius"),
            pick1("radius_bottom_right", "radius"),
            pick1("radius_bottom_left", "radius"),
        ];
        let st = s.style();
        let [t, r, b, lf] = pad;
        set(&mut st.padding.top, t.map(Into::into));
        set(&mut st.padding.right, r.map(Into::into));
        set(&mut st.padding.bottom, b.map(Into::into));
        set(&mut st.padding.left, lf.map(Into::into));
        let [t, r, b, lf] = mar;
        let m = |v: Option<AbsoluteLength>| v.map(|v| Length::Definite(v.into()));
        set(&mut st.margin.top, m(t));
        set(&mut st.margin.right, m(r));
        set(&mut st.margin.bottom, m(b));
        set(&mut st.margin.left, m(lf));
        let [t, r, b, lf] = border;
        set(&mut st.border_widths.top, t);
        set(&mut st.border_widths.right, r);
        set(&mut st.border_widths.bottom, b);
        set(&mut st.border_widths.left, lf);
        let [tl, tr, br, bl] = radius;
        set(&mut st.corner_radii.top_left, tl);
        set(&mut st.corner_radii.top_right, tr);
        set(&mut st.corner_radii.bottom_right, br);
        set(&mut st.corner_radii.bottom_left, bl);
        if let Some(g) = self.len_opt("gap") {
            st.gap.width = Some(g.into());
            st.gap.height = Some(g.into());
        }
        if let Some(c) = self.color_opt("border") {
            st.border_color = Some(c);
        }
        match self.text("border_style").as_ref() {
            "dashed" => st.border_style = Some(BorderStyle::Dashed),
            "solid" => st.border_style = Some(BorderStyle::Solid),
            _ => {},
        }
        if let Some(c) = self.color_opt("background").filter(|c| !self.repaints_base(*c)) {
            st.background = Some(c.into());
        }
        if let Some(o) = self.num_opt("opacity") {
            st.opacity = Some(o.clamp(0., 1.));
        }
        if let Some(c) = self.color_opt("text") {
            s = s.text_color(c);
        }
        if let Some(v) = self.len_opt("font_size") {
            s = s.text_size(v);
        }
        if let Some(w) = self.num_opt("font_weight") {
            s = s.font_weight(FontWeight(w));
        }
        if self.num_opt("italic").is_some_and(|v| v != 0.) {
            s = s.italic();
        }
        if self.num_opt("line_through").is_some_and(|v| v != 0.) {
            s = s.line_through();
        }
        if let Some(v) = self.len_opt("line_height") {
            s = s.line_height(v);
        }
        // Wraps, and cuts with an ellipsis after this many lines.
        if let Some(n) = self.num_opt("line_clamp").filter(|n| *n >= 1.) {
            s = s.whitespace_normal().text_ellipsis().line_clamp(n as usize);
        }
        let family = self.text("font_family");
        if !family.is_empty() {
            s = s.font_family(family);
        }
        match self.text("shadow").as_ref() {
            "none" => s = s.shadow_none(),
            "sm" => s = s.shadow_sm(),
            "md" => s = s.shadow_md(),
            "lg" => s = s.shadow_lg(),
            "xl" => s = s.shadow_xl(),
            _ => {},
        }
        s
    }

    /// The background image layer, to be the container's first child (the
    /// container must be `relative`), when the element or the template box
    /// has one set.
    pub fn backdrop(&self) -> Option<AnyElement> {
        // A template box takes these without its element having them.
        let image = |prop: &'static str| {
            let own = element(self.name).is_some_and(|e| e.prop(prop).is_some());
            self.inline.as_ref().and_then(|m| m.get(prop)).or_else(|| if own { self.get(prop) } else { None })
        };
        let text = |prop| match image(prop) {
            Some(Val::Text(t)) => t.clone(),
            _ => SharedString::default(),
        };
        let path = text("background_image");
        if path.is_empty() {
            return None;
        }
        let opacity = match image("background_image_opacity") {
            Some(Val::Num(n)) => *n,
            _ => 1.,
        };
        let fit = match text("background_image_fit").as_ref() {
            "contain" => ObjectFit::Contain,
            "fill" => ObjectFit::Fill,
            "scale_down" => ObjectFit::ScaleDown,
            "none" => ObjectFit::None,
            _ => ObjectFit::Cover,
        };
        Some(
            img(PathBuf::from(path.as_ref()))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .object_fit(fit)
                .opacity(opacity.clamp(0., 1.))
                .into_any_element(),
        )
    }
}

fn set<T>(slot: &mut Option<T>, v: Option<T>) {
    if v.is_some() {
        *slot = v;
    }
}

/// How far a list row of element `name` (`explorer.row`, …) at `depth`
/// starts its content: the row templates' `indent`.
pub fn row_indent(name: &'static str, depth: usize, cx: &App) -> f64 {
    let e = el(name, cx);
    f64::from(f32::from(e.px("padding_left") + e.px("indent") * depth as f32))
}

/// A row's file icon.
pub fn row_icon(name: &'static str, icon: impl Into<Icon>, color: Hsla, cx: &App) -> Icon {
    icon.into().size(el(name, cx).px("icon_size")).text_color(color)
}

/// A dialog's width: a prompt or confirmation, or (`wide`) one with more to say.
pub fn dialog_width(wide: bool, cx: &App) -> Pixels {
    el("dialog", cx).px(if wide { "wide_width" } else { "width" })
}

/// What follows the pointer while dragging (files, tabs, workspaces): template
/// `drag_chip` with `label`, and `icon` (a Lucide name) when given.
pub fn drag_chip(label: SharedString, icon: Option<&'static str>, cx: &App) -> AnyElement {
    let mut scope = crate::template::Scope::new("drag_chip").var("label", label);
    if let Some(icon) = icon {
        scope = scope.var("icon", icon);
    }
    crate::template::render_plain("drag_chip", scope, cx)
}

/// How opaque the window's backgrounds are, 0 to 1: the `window` element's
/// `background_opacity`.
pub fn window_opacity(looks: &Looks) -> f32 {
    match looks.props.get(&("window", "background_opacity")) {
        Some(Val::Num(n)) => n.clamp(0., 1.),
        _ => 1.,
    }
}

/// What the desktop does behind a window: hidden, or showing through
/// once the window's backgrounds are see-through, blurred by `blur` points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Backdrop {
    pub appearance: WindowBackgroundAppearance,
    pub blur: u32,
}

/// The [`Backdrop`] the `window` element asks for: see-through below a
/// `background_opacity` of 1, blurred by its `background_blur`. macOS blurs
/// by that radius; Windows and Linux blur as the system does, any radius
/// but 0.
pub fn backdrop(cx: &App) -> Backdrop {
    let looks = looks(cx);
    if window_opacity(&looks) >= 1. {
        return Backdrop::default();
    }
    let blur = match looks.props.get(&("window", "background_blur")) {
        Some(Val::Num(n)) => n.max(0.).round() as u32,
        _ => 0,
    };
    let appearance =
        if blur > 0 && !cfg!(target_os = "macos") { WindowBackgroundAppearance::Blurred } else { WindowBackgroundAppearance::Transparent };
    Backdrop { appearance, blur }
}

/// Gives `window` the [`backdrop`] when it changed from `last`, what it
/// was given before.
pub fn sync_backdrop(last: &mut Backdrop, window: &Window, cx: &App) {
    let now = backdrop(cx);
    if now == *last {
        return;
    }
    if now.appearance != last.appearance {
        window.set_background_appearance(now.appearance);
    }
    #[cfg(target_os = "macos")]
    crate::platform::set_blur_radius(window, now.blur);
    *last = now;
}

/// [`sync_backdrop`] for a window that shows web pages beneath its surface
/// (`crate::browser`). On macOS GPUI leaves its surface transparent only in
/// its `Transparent` appearance, so the window always takes that one, and
/// is made opaque again, black where nothing paints as GPUI's opaque
/// surface was, when the theme wants it opaque. `last` is `None` until the
/// first call.
pub fn sync_backdrop_under_pages(last: &mut Option<Backdrop>, window: &Window, cx: &App) {
    #[cfg(target_os = "macos")]
    {
        let now = backdrop(cx);
        if *last == Some(now) {
            return;
        }
        window.set_background_appearance(WindowBackgroundAppearance::Transparent);
        if now.appearance == WindowBackgroundAppearance::Opaque {
            crate::platform::make_opaque(window);
        }
        crate::platform::set_blur_radius(window, now.blur);
        *last = Some(now);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut was = last.unwrap_or_default();
        if last.is_none() {
            // The window opened with this appearance.
            was = backdrop(cx);
        }
        sync_backdrop(&mut was, window, cx);
        *last = Some(was);
    }
}

/// The appearance a window that shows web pages beneath its surface opens
/// with; see [`sync_backdrop_under_pages`].
pub fn appearance_under_pages(cx: &App) -> WindowBackgroundAppearance {
    if cfg!(target_os = "macos") { WindowBackgroundAppearance::Transparent } else { backdrop(cx).appearance }
}

/// The tint of a file name with this git status, the same in every panel.
pub fn git_color(status: GitStatus, cx: &App) -> Hsla {
    let token = match status {
        GitStatus::Untracked | GitStatus::Added => "git_added",
        GitStatus::Modified | GitStatus::Renamed => "git_modified",
        GitStatus::Deleted | GitStatus::Conflicted => "git_deleted",
    };
    match el("window", cx).looks.tokens.get(token) {
        Some(Val::Color(c)) => *c,
        _ => cx.theme().foreground,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use gpui_kit::component::{ThemeColor, ThemeConfigColors};
    use gpui_kit::{px, rems};

    // Not `super::*`: GPUI's glob brings its own `test` macro.
    use super::{
        ELEMENTS, El, Looks, Overrides, Val, check_names, resolve, see_through_surfaces, theme_color, theme_colors, window_opacity,
    };

    fn looks(over: &Overrides) -> (Looks, Vec<String>) {
        let mut problems = vec![];
        let l = resolve(over, &ThemeColor::default(), px(16.), Path::new("/cfg"), &mut problems);
        check_names(over, &ThemeColor::default(), &mut problems);
        (l, problems)
    }

    fn get<'a>(l: &'a Looks, el: &'static str, prop: &'static str) -> &'a Val {
        l.props.get(&(el, prop)).unwrap_or_else(|| panic!("{el}.{prop} missing"))
    }

    #[test]
    fn every_default_resolves() {
        let (l, problems) = looks(&Overrides::default());
        assert!(problems.is_empty(), "{problems:?}");
        for e in ELEMENTS {
            let mut seen = HashSet::new();
            for (prop, _, default) in e.props() {
                assert!(seen.insert(*prop), "{}.{prop} twice", e.name);
                if default.is_empty() {
                    assert!(!l.props.contains_key(&(e.name, *prop)), "{}.{prop} set", e.name);
                } else {
                    get(&l, e.name, prop);
                }
            }
        }
    }

    #[test]
    fn an_unknown_element_is_told_once() {
        let mut over = Overrides::default();
        over.elements.insert(("gone.tab", "border"), "#000000".into());
        over.elements.insert(("gone.tab", "text"), "#000000".into());
        over.elements.insert(("explorer.row", "nope"), "1".into());
        let (_, problems) = looks(&over);
        assert_eq!(problems.iter().filter(|p| p.contains("no element \"gone.tab\"")).count(), 1, "{problems:?}");
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn a_see_through_window_paints_its_background_once() {
        let el = |l: &Looks, name| El { name, looks: l.clone(), inline: None };
        let mut theme = ThemeColor::default();
        theme.background.a = 0.5;
        let (opaque, _) = looks(&Overrides::default());
        assert_eq!(window_opacity(&opaque), 1.);
        assert!(!el(&opaque, "workspace").repaints_base(theme.background));

        let mut over = Overrides::default();
        over.elements.insert(("window", "background_opacity"), "0.5".into());
        let l = resolve(&over, &theme, px(16.), Path::new("/cfg"), &mut vec![]);
        assert_eq!(window_opacity(&l), 0.5);
        assert!(el(&l, "workspace").repaints_base(theme.background));
        assert!(!el(&l, "workspace").repaints_base(theme.title_bar));
        // It floats over other content.
        assert!(!el(&l, "floating").repaints_base(theme.background));
    }

    #[test]
    fn a_see_through_window_is_one_layer_where_a_theme_colors_its_surfaces() {
        let solid = ThemeColor {
            background: gpui::rgb(0x212121).into(),
            sidebar: gpui::rgb(0x1e1e1e).into(),
            title_bar: gpui::rgb(0x1c1c1c).into(),
            ..Default::default()
        };
        let mut clear = solid;
        for c in [&mut clear.background, &mut clear.sidebar, &mut clear.title_bar] {
            c.a = 0.5;
        }
        let mut over = Overrides::default();
        over.elements.insert(("window", "background_opacity"), "0.5".into());
        over.elements.insert(("window", "background"), "#1a1a1a".into());
        over.elements.insert(("explorer", "background"), "$sidebar".into());
        over.elements.insert(("services", "background"), "#00000080".into());
        over.elements.insert(("chat.context.card", "background"), "#2a2a2a".into());
        over.tokens.insert("panel_background", "#232323".into());
        over.tokens.insert("bar_background", "#1a1a1a".into());
        let resolved = |t: &ThemeColor| resolve(&over, t, px(16.), Path::new("/cfg"), &mut vec![]);
        let l = see_through_surfaces(&resolved(&solid), &resolved(&clear), &solid, &clear);
        let bg = |el: &'static str| match l.props.get(&(el, "background")) {
            Some(Val::Color(c)) => *c,
            v => panic!("{el}: {v:?}"),
        };
        let el = |name| El { name, looks: l.clone(), inline: None };
        // The theme's own colors take the window's background, not painted
        // again; so does what they reach through tokens.
        for name in ["window", "changes", "title_bar", "tool_strip.left"] {
            assert!(el(name).repaints_base(bg(name)), "{name}: {:?}", bg(name));
        }
        assert_eq!(l.tokens.get("panel_background"), Some(&Val::Color(clear.background)));
        // A theme surface keeps its see-through color; a color with alpha
        // of its own stays as given.
        // (Colors are read in 8 bits.)
        assert_eq!(bg("explorer").l, clear.sidebar.l);
        assert_eq!((bg("explorer").a * 100.).round(), 50.);
        assert_eq!((bg("services").a * 100.).round(), 50.);
        // A popover isn't a surface of the window.
        assert_eq!(bg("chat.context.card").a, 1.);
    }

    #[test]
    fn every_theme_color_key_has_a_color() {
        let colors = theme_colors(&ThemeColor::default());
        let Ok(serde_json::Value::Object(keys)) = serde_json::to_value(ThemeConfigColors::default()) else { panic!() };
        let missing: Vec<&String> = keys.keys().filter(|k| theme_color(&colors, k).is_none()).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn tokens_reach_every_element_that_points_at_them() {
        let mut over = Overrides::default();
        over.tokens.insert("row_height", "26".into());
        over.elements.insert(("changes.row", "height"), "30".into());
        let (l, problems) = looks(&over);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(get(&l, "explorer.row", "height"), &Val::Len(px(26.).into()));
        assert_eq!(get(&l, "scratches.row", "height"), &Val::Len(px(26.).into()));
        assert_eq!(get(&l, "changes.row", "height"), &Val::Len(px(30.).into()));
    }

    #[test]
    fn own_tokens_and_element_references() {
        let mut over = Overrides::default();
        over.tokens.insert("list_text", "#ff0000".into());
        over.elements.insert(("explorer.row", "text"), "$list_text".into());
        over.elements.insert(("explorer.row", "font_size"), "1rem".into());
        over.elements.insert(("scratches.row", "font_size"), "$explorer.row.font_size".into());
        over.elements.insert(("explorer", "background_image"), "img/sky.png".into());
        let (l, problems) = looks(&over);
        let red = gpui_kit::component::try_parse_color("#ff0000").unwrap();
        assert_eq!(get(&l, "explorer.row", "text"), &Val::Color(red));
        assert_eq!(get(&l, "scratches.row", "font_size"), &Val::Len(rems(1.).into()));
        let sky = Path::new("/cfg").join("img/sky.png").to_string_lossy().into_owned();
        assert_eq!(get(&l, "explorer", "background_image"), &Val::Text(sky.into()));
        // The image doesn't exist.
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn every_element_takes_box_properties() {
        let mut over = Overrides::default();
        over.elements.insert(("changes.empty", "margin_top"), "10".into());
        over.elements.insert(("pane", "border_width"), "1".into());
        let (l, problems) = looks(&over);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(get(&l, "changes.empty", "margin_top"), &Val::Len(px(10.).into()));
        assert_eq!(get(&l, "pane", "border_width"), &Val::Len(px(1.).into()));
        // An element's own property shadows the box one of that name.
        let row = super::element("explorer.row").unwrap();
        assert_eq!(row.props().filter(|p| p.0 == "height").count(), 1);
    }

    #[test]
    fn color_percentages() {
        let mut over = Overrides::default();
        over.elements.insert(("drop_zone", "border"), "$primary/50".into());
        let (l, problems) = looks(&over);
        assert_eq!(problems, Vec::<String>::new());
        let primary = theme_color(&theme_colors(&ThemeColor::default()), "primary").unwrap();
        assert_eq!(get(&l, "drop_zone", "border"), &Val::Color(primary.opacity(0.5)));
        for bad in ["NaN", "inf", "-5", "500", "x"] {
            let mut over = Overrides::default();
            over.elements.insert(("drop_zone", "border"), format!("$primary/{bad}"));
            let (l, problems) = looks(&over);
            assert_eq!(problems.len(), 1, "{bad}: {problems:?}");
            assert!(problems[0].contains("percentage"), "{bad}: {problems:?}");
            // The default stays.
            assert_eq!(get(&l, "drop_zone", "border"), &Val::Color(primary.opacity(0.6)));
        }
    }

    #[test]
    fn mistakes_are_reported_and_keep_the_default() {
        let mut over = Overrides::default();
        over.tokens.insert("a", "$b".into());
        over.tokens.insert("b", "$a".into());
        over.elements.insert(("explorer.row", "height"), "$a".into());
        over.elements.insert(("explorer.row", "text"), "$row_height".into());
        over.elements.insert(("explorer.row", "colour"), "#fff".into());
        over.elements.insert(("explorer.rows", "height"), "1".into());
        let (l, problems) = looks(&over);
        assert_eq!(get(&l, "explorer.row", "height"), &Val::Len(px(22.).into()));
        // height, text, colour, explorer.rows, and tokens a and b.
        assert_eq!(problems.len(), 6, "{problems:?}");
    }
}
