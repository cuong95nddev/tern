//! The compiled templates as JSON, for the web page's interpreter
//! (`tern-web/assets/template.js`), which draws them as the app does: each
//! node's kind, the element it takes, its own resolved properties (sizes in
//! pixels, colors as CSS), the values the code fills in, its states, its
//! layout and conditions. `use` and `$element` are already resolved by the
//! compiler, so the page reads exactly what the app draws.

use std::collections::BTreeSet;

use gpui_kit::*;
use serde_json::{Map, Value as Json, json};

use super::{Align, ButtonNode, ButtonSize, Cmp, Cond, Edge, Justify, Layout, Node, Part, State, Templates, Test, Variant, What};
use crate::style::Val;

impl Templates {
    /// The compiled templates `wanted` keeps, by name, and the elements they
    /// name. `rem` is the UI font size, for sizes in rems.
    pub fn web_json(&self, wanted: &dyn Fn(&str) -> bool, rem: f32) -> (Map<String, Json>, BTreeSet<&'static str>) {
        let mut elements = BTreeSet::new();
        let mut out = Map::new();
        for (name, node) in &self.nodes {
            if wanted(name) {
                out.insert(name.clone(), node_json(node, rem, &mut elements));
            }
        }
        (out, elements)
    }
}

/// A resolved value as the page reads it: sizes in pixels, colors as CSS.
pub fn val_json(v: &Val, rem: f32) -> Json {
    match v {
        Val::Len(l) => json!(f32::from(l.to_pixels(px(rem)))),
        Val::Color(c) => rgba(*c).into(),
        Val::Num(n) => json!(n),
        Val::Text(t) => t.to_string().into(),
    }
}

/// A color as CSS's `rgba()`.
pub fn rgba(c: Hsla) -> String {
    let c = c.to_rgb();
    let b = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("rgba({},{},{},{})", b(c.r), b(c.g), b(c.b), (c.a.clamp(0., 1.) * 1000.).round() / 1000.)
}

fn props_json(props: &std::collections::HashMap<&'static str, Val>, rem: f32) -> Json {
    let mut m: Vec<(&str, Json)> = props.iter().map(|(k, v)| (*k, val_json(v, rem))).collect();
    m.sort_by_key(|(k, _)| *k);
    Json::Object(m.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn holes_json(holes: &super::Holes) -> Json {
    holes.iter().map(|(prop, _, var)| json!([prop, var])).collect()
}

/// Text with values put in: its pieces, literal text or `{"v": name}`.
fn parts_json(parts: &[Part]) -> Json {
    parts
        .iter()
        .map(|p| match p {
            Part::Lit(t) => Json::String(t.to_string()),
            Part::Var(v) => json!({ "v": v }),
        })
        .collect()
}

/// A condition: alternatives of conjunctions of tests.
fn cond_json(c: &Cond) -> Json {
    c.0.iter()
        .map(|all| {
            all.iter()
                .map(|t| match t {
                    Test::Is(name, want) => json!({ "is": name, "want": want }),
                    Test::Text(name, want, text) => json!({ "text": name, "want": want, "value": text }),
                    Test::Cmp(name, cmp, n) => {
                        let op = match cmp {
                            Cmp::Eq => "==",
                            Cmp::Ne => "!=",
                            Cmp::Lt => "<",
                            Cmp::Le => "<=",
                            Cmp::Gt => ">",
                            Cmp::Ge => ">=",
                        };
                        json!({ "cmp": name, "op": op, "n": n })
                    },
                })
                .collect::<Json>()
        })
        .collect()
}

fn state_json(s: &State, rem: f32) -> Json {
    let mut m = Map::new();
    if let Some(w) = &s.when {
        m.insert("when".into(), cond_json(w));
    }
    if let Some(h) = &s.hover {
        m.insert("hover".into(), h.to_string().into());
    }
    m.insert("props".into(), props_json(&s.props, rem));
    if !s.holes.is_empty() {
        m.insert("holes".into(), holes_json(&s.holes));
    }
    Json::Object(m)
}

fn button_json(b: &ButtonNode) -> Json {
    let mut m = Map::new();
    m.insert("frame".into(), b.frame.to_string().into());
    let variant = match b.variant {
        Variant::Ghost => "ghost",
        Variant::Primary => "primary",
        Variant::Secondary => "secondary",
        Variant::Danger => "danger",
        Variant::Outline => "outline",
        Variant::Text => "text",
    };
    m.insert("variant".into(), variant.into());
    let size = match b.size {
        ButtonSize::XSmall => "xsmall",
        ButtonSize::Small => "small",
        ButtonSize::Medium => "medium",
        ButtonSize::Large => "large",
    };
    m.insert("size".into(), size.into());
    for (key, parts) in [("icon", &b.icon), ("label", &b.label), ("tooltip", &b.tooltip), ("hint", &b.hint)] {
        if let Some(p) = parts {
            m.insert(key.into(), parts_json(p));
        }
    }
    for (key, cond) in [("selected", &b.selected), ("disabled", &b.disabled), ("loading", &b.loading)] {
        if let Some(c) = cond {
            m.insert(key.into(), cond_json(c));
        }
    }
    if b.switch {
        m.insert("switch".into(), true.into());
    }
    if b.checkbox {
        m.insert("checkbox".into(), true.into());
    }
    if b.menu.is_some() {
        m.insert("menu".into(), true.into());
    }
    Json::Object(m)
}

fn node_json(n: &Node, rem: f32, elements: &mut BTreeSet<&'static str>) -> Json {
    let mut m = Map::new();
    let kind = match &n.what {
        What::Box => "box",
        What::Slot(name) | What::Part(name) => {
            m.insert("slot".into(), (*name).into());
            "slot"
        },
        What::Text(parts) => {
            m.insert("text".into(), parts_json(parts));
            "text"
        },
        What::Each(list, item) => {
            m.insert("each".into(), list.to_string().into());
            m.insert("item".into(), node_json(item, rem, elements));
            "each"
        },
        What::Icon(parts) => {
            m.insert("icon".into(), parts_json(parts));
            "icon"
        },
        What::Ring(parts) => {
            m.insert("ring".into(), parts_json(parts));
            "ring"
        },
        What::Button(b) => {
            m.insert("button".into(), button_json(b));
            "button"
        },
        // Pictures, actors and menu lines: not in a chat.
        What::Image(_) | What::Actor(_) | What::Separator => "none",
    };
    m.insert("kind".into(), kind.into());
    if !n.element.is_empty() {
        elements.insert(n.element);
        m.insert("element".into(), n.element.into());
    }
    if !n.style.is_empty() {
        m.insert("style".into(), props_json(&n.style, rem));
    }
    if !n.holes.is_empty() {
        m.insert("holes".into(), holes_json(&n.holes));
    }
    if !n.states.is_empty() {
        m.insert("states".into(), n.states.iter().map(|s| state_json(s, rem)).collect());
    }
    if let Some(g) = &n.group {
        m.insert("group".into(), g.to_string().into());
    }
    let layout = match n.layout {
        Layout::Column => None,
        Layout::Row => Some("row"),
        Layout::Wrap => Some("wrap"),
        Layout::Fit => Some("fit"),
    };
    if let Some(l) = layout {
        m.insert("layout".into(), l.into());
    }
    let align = n.align.and_then(|a| match a {
        Align::Start => Some("start"),
        Align::Center => Some("center"),
        Align::End => Some("end"),
        Align::Stretch => None,
    });
    if let Some(a) = align {
        m.insert("align".into(), a.into());
    }
    let justify = n.justify.and_then(|j| match j {
        Justify::Start => None,
        Justify::Center => Some("center"),
        Justify::End => Some("end"),
        Justify::Between => Some("between"),
        Justify::Around => Some("around"),
    });
    if let Some(j) = justify {
        m.insert("justify".into(), j.into());
    }
    for (key, on) in [
        ("fill", n.fill),
        ("overlay", n.overlay),
        ("truncate", n.truncate),
        ("nowrap", n.nowrap),
        ("wrap", n.wrap),
        ("select", n.select),
        ("clip", n.clip),
        ("border_under", n.border_under),
    ] {
        if on {
            m.insert(key.into(), true.into());
        }
    }
    if let Some(g) = n.grow {
        m.insert("grow".into(), json!(g));
    }
    if let Some(s) = n.shrink {
        m.insert("shrink".into(), json!(s));
    }
    if n.z != 0 {
        m.insert("z".into(), n.z.into());
    }
    if let Some(edges) = &n.position {
        let edge = |e: &Option<Edge>| match e {
            Some(Edge::Len(l)) => json!(f32::from(l.to_pixels(px(rem)))),
            Some(Edge::Var(v)) => json!({ "v": v }),
            None => Json::Null,
        };
        m.insert("position".into(), edges.iter().map(edge).collect());
    }
    if let Some(c) = &n.when {
        m.insert("when".into(), cond_json(c));
    }
    if let Some(c) = &n.shimmer {
        m.insert("shimmer".into(), cond_json(c));
    }
    if let Some(f) = &n.frame {
        m.insert("frame".into(), f.to_string().into());
    }
    if !n.children.is_empty() {
        m.insert("children".into(), n.children.iter().map(|c| node_json(c, rem, elements)).collect());
    }
    Json::Object(m)
}
