//! How a chat looks, written for the web page (`tern --web`) to draw it the
//! same as the chat tab: the chat's compiled templates (see
//! `template/web.rs`), the properties of the elements they name, the
//! theme's colors and fonts, and the colors of each button look. Written
//! next to the daemon's palette whenever the settings apply; the web server
//! hands it to the page, whose template interpreter
//! (`tern-web/assets/template.js`) draws the rows the server sends with it.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::button::{ButtonVariant, variant_colors};
use gpui_kit::*;
use serde_json::{Map, Value as Json, json};

use crate::style;
use crate::template::{Templates, rgba, val_json};

/// The templates a chat draws (those they use are in them, compiled).
fn chat_template(name: &str) -> bool {
    name == "chat" || name.starts_with("chat.")
}

/// The button looks a template names (`variant`), as gpui-kit draws them.
const VARIANTS: &[(&str, ButtonVariant, bool)] = &[
    ("ghost", ButtonVariant::Ghost, false),
    ("primary", ButtonVariant::Primary, false),
    ("secondary", ButtonVariant::Default, false),
    ("danger", ButtonVariant::Danger, false),
    ("outline", ButtonVariant::Default, true),
    ("text", ButtonVariant::Text, false),
];

/// The look as JSON, from the templates and looks in effect.
pub fn build(cx: &mut App) -> Json {
    let rem = f32::from(cx.theme().font_size);
    let (out, named) = cx.global::<Templates>().web_json(&chat_template, rem);
    let looks = style::looks(cx);
    let terminal = crate::chat_output::colors(cx);
    let elements: Map<String, Json> = named
        .iter()
        .map(|e| {
            let mut props: Vec<(&str, Json)> = looks.props_of(e).map(|(p, v)| (p, val_json(v, rem))).collect();
            props.sort_by_key(|(p, _)| *p);
            ((*e).to_owned(), Json::Object(props.into_iter().map(|(p, v)| (p.to_owned(), v)).collect()))
        })
        .collect();
    let mut colors: Vec<(String, Hsla)> = style::theme_colors(&cx.theme().colors).into_iter().collect();
    colors.sort_by(|a, b| a.0.cmp(&b.0));
    let colors: Map<String, Json> = colors.into_iter().map(|(k, c)| (k, rgba(c).into())).collect();
    let buttons: Map<String, Json> = VARIANTS
        .iter()
        .map(|&(name, variant, outline)| {
            let states = variant_colors(variant, outline, cx);
            let look: Map<String, Json> = ["normal", "hover", "active", "selected", "disabled"]
                .iter()
                .zip(states)
                .map(|(state, c)| {
                    let mut m = Map::new();
                    m.insert("bg".into(), rgba(c.bg).into());
                    m.insert("fg".into(), rgba(c.fg).into());
                    m.insert("border".into(), rgba(c.border).into());
                    ((*state).to_owned(), Json::Object(m))
                })
                .collect();
            (name.to_owned(), Json::Object(look))
        })
        .collect();
    let theme = cx.theme();
    let mut fonts = Map::new();
    fonts.insert("ui".into(), theme.font_family.to_string().into());
    fonts.insert("size".into(), json!(rem));
    fonts.insert("mono".into(), theme.mono_font_family.to_string().into());
    fonts.insert("mono_size".into(), json!(f32::from(theme.mono_font_size)));
    fonts.insert("radius".into(), json!(f32::from(theme.radius)));
    fonts.insert("radius_lg".into(), json!(f32::from(theme.radius_lg)));
    // A command and its output look as in a terminal tab.
    let mut term = Map::new();
    term.insert("bg".into(), rgba(terminal.0).into());
    term.insert("fg".into(), rgba(terminal.1).into());
    term.insert("prompt".into(), rgba(terminal.2).into());
    let mut look = Map::new();
    look.insert("templates".into(), out.into());
    look.insert("elements".into(), elements.into());
    look.insert("colors".into(), colors.into());
    look.insert("buttons".into(), buttons.into());
    look.insert("fonts".into(), fonts.into());
    look.insert("terminal".into(), term.into());
    look.insert("dark".into(), theme.mode.is_dark().into());
    // The chat's own settings the page follows as the tab does.
    let agents = cx.try_global::<crate::settings::AgentsConfig>().cloned().unwrap_or_default();
    look.insert("show_opened_prs".into(), agents.show_opened_prs.into());
    look.insert("mermaid".into(), crate::mermaid::web_theme(cx));
    Json::Object(look)
}

#[cfg(test)]
mod tests {
    use super::chat_template;

    #[test]
    fn the_chat_templates_are_the_ones_sent() {
        assert!(chat_template("chat"));
        assert!(chat_template("chat.bar"));
        assert!(!chat_template("chatter"));
        assert!(!chat_template("dialog.rewind"));
    }
}
