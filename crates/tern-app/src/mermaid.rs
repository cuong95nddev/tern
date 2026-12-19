//! Mermaid diagrams in a chat's Markdown, as T3 Code draws a `mermaid` code
//! block (`MermaidDiagram.tsx`): the block shows the diagram, in the
//! theme's colors, and opens bigger on a click; one that can't be drawn
//! says why over its source. `mermaid-rs-renderer` lays it out as SVG,
//! which gpui draws.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, Hsla, Image, ImageFormat, Rgba};
use mermaid_rs_renderer::{RenderOptions, Theme};

/// A diagram drawn: its image, the same on the theme's background (to
/// show bigger, as T3 Code's expanded one), and its size in pixels as laid out.
pub struct Diagram {
    pub image: Arc<Image>,
    pub backed: Arc<Image>,
    pub width: f32,
    pub height: f32,
}

/// The most diagrams kept drawn.
const KEPT: usize = 64;

/// The diagrams drawn, by their source, colors and scale; and why those
/// that couldn't be drawn couldn't.
static DRAWN: LazyLock<Mutex<HashMap<u64, Drawn>>> = LazyLock::new(Mutex::default);

/// A diagram, or why it couldn't be drawn.
type Drawn = Result<Arc<Diagram>, String>;

/// The language a code block is drawn as a diagram for.
pub fn is_mermaid(lang: &str) -> bool {
    lang.eq_ignore_ascii_case("mermaid")
}

/// Diagram `source`, drawn in the theme's colors for a screen of `scale`.
pub fn diagram(source: &str, scale: f32, cx: &App) -> Drawn {
    let (theme, back) = (theme(cx), css(cx.theme().background));
    let mut h = DefaultHasher::new();
    (source.trim(), format!("{theme:?}"), scale.to_bits()).hash(&mut h);
    let key = h.finish();
    let mut drawn = DRAWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(done) = drawn.get(&key) {
        return done.clone();
    }
    let done = draw(source, theme, &back, scale).map(Arc::new);
    if drawn.len() >= KEPT {
        drawn.clear();
    }
    drawn.insert(key, done.clone());
    done
}

/// Lay `source` out as SVG, sized for `scale` (gpui draws an SVG image at
/// its own size: at the screen's, it is sharp).
fn draw(source: &str, theme: Theme, back: &str, scale: f32) -> Result<Diagram, String> {
    let svg = mermaid_rs_renderer::render_with_options(source.trim(), RenderOptions { theme, layout: Default::default() })
        .map_err(|e| e.to_string())?;
    let (svg, width, height) = scaled(&svg, scale).ok_or("The diagram has no size.")?;
    // A source it reads as no diagram at all (one line, no breaks) comes
    // out as a small empty box.
    if !svg.contains("<text") && width <= 16. && height <= 16. {
        return Err("The diagram is empty.".into());
    }
    let root_end = svg.find("<svg").and_then(|at| svg[at..].find('>').map(|end| at + end + 1)).unwrap_or(0);
    let backed = format!("{}<rect width=\"100%\" height=\"100%\" fill=\"{back}\"/>{}", &svg[..root_end], &svg[root_end..]);
    let image = |svg: String| Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()));
    Ok(Diagram { image: image(svg), backed: image(backed), width, height })
}

/// `svg` with its root's width and height times `scale` (its view box
/// keeps the drawing whole), and those it had.
fn scaled(svg: &str, scale: f32) -> Option<(String, f32, f32)> {
    let open = svg.find("<svg")?;
    let end = open + svg[open..].find('>')?;
    let mut root = svg[open..end].to_owned();
    let mut size = [0f32; 2];
    for (i, name) in ["width", "height"].iter().enumerate() {
        let attr = format!(" {name}=\"");
        let at = root.find(&attr)? + attr.len();
        let len = root[at..].find('"')?;
        size[i] = root[at..at + len].parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.)?;
        root.replace_range(at..at + len, &(size[i] * scale).to_string());
    }
    Some((format!("{}{root}{}", &svg[..open], &svg[end..]), size[0], size[1]))
}

/// [`theme`] for the web page's server (`tern --web`), which draws a chat's
/// diagrams itself: written in the chat's look (`web_look.rs`).
pub fn web_theme(cx: &App) -> serde_json::Value {
    serde_json::to_value(theme(cx)).unwrap_or_default()
}

/// The renderer's theme in the app's colors: Mermaid's dark or light one
/// with the app's text, lines, boxes and font, on no background of its own
/// (the code block's shows).
fn theme(cx: &App) -> Theme {
    let t = cx.theme();
    let c = |c: Hsla| css(c);
    let mut m = if t.is_dark() { Theme::dark() } else { Theme::modern() };
    // The system font's own name (`.SystemUIFont`) is no family the SVG's fonts know.
    let own = if t.font_family.starts_with('.') { String::new() } else { format!("'{}', ", t.font_family) };
    m.font_family = format!("{own}'Helvetica Neue', Helvetica, 'Segoe UI', Arial, sans-serif");
    m.font_size = 14.;
    m.background = "none".into();
    // Boxes stand out of the code block's background by their border.
    let edge = t.muted_foreground.opacity(0.6);
    (m.primary_color, m.primary_text_color, m.primary_border_color) = (c(t.background), c(t.foreground), c(edge));
    (m.line_color, m.text_color) = (c(t.muted_foreground), c(t.foreground));
    (m.secondary_color, m.tertiary_color) = (c(t.muted), c(t.background));
    (m.edge_label_background, m.cluster_background, m.cluster_border) = (c(t.background), c(t.muted.opacity(0.5)), c(edge));
    (m.sequence_actor_fill, m.sequence_actor_border, m.sequence_actor_line) = (c(t.background), c(edge), c(t.muted_foreground));
    (m.sequence_note_fill, m.sequence_note_border) = (c(t.muted), c(t.border));
    (m.sequence_activation_fill, m.sequence_activation_border) = (c(t.muted), c(t.border));
    (m.pie_title_text_color, m.pie_section_text_color, m.pie_legend_text_color) = (c(t.foreground), c(t.foreground), c(t.foreground));
    (m.pie_stroke_color, m.pie_outer_stroke_color) = (c(t.background), c(t.border));
    let charts = [t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5];
    for (i, color) in m.pie_colors.iter_mut().enumerate() {
        *color = c(charts[i % charts.len()].opacity(if i < charts.len() { 1. } else { 0.6 }));
    }
    m
}

/// A color as SVG reads it.
fn css(c: Hsla) -> String {
    let c = Rgba::from(c);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("rgba({}, {}, {}, {:.3})", byte(c.r), byte(c.g), byte(c.b), c.a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flowchart_draws_at_the_screens_scale() {
        let d = draw("flowchart LR\n  A[Start] --> B[Done]", Theme::dark(), "#000", 2.).expect("drawn");
        assert!(d.width > 0. && d.height > 0.);
        let svg = std::str::from_utf8(d.image.bytes()).unwrap();
        let root = &svg[..svg.find('>').unwrap()];
        assert!(root.contains(&format!("width=\"{}\"", d.width * 2.)), "{root}");
        assert!(root.contains("viewBox"), "{root}");
    }

    #[test]
    fn a_broken_diagram_says_why() {
        let e = draw("flowchart LR\n A -->", Theme::dark(), "#000", 1.).err().expect("an error");
        assert!(!e.is_empty());
        assert!(draw("not a diagram", Theme::dark(), "#000", 1.).is_err());
        // Read as no diagram, not as an error.
        assert_eq!(draw("flowchart LR A -->", Theme::dark(), "#000", 1.).err().as_deref(), Some("The diagram is empty."));
    }

    #[test]
    fn only_the_root_size_is_scaled() {
        let (svg, w, h) = scaled(r#"<svg width="10" height="5" viewBox="0 0 10 5"><rect width="10" height="5"/></svg>"#, 2.).unwrap();
        assert_eq!((w, h), (10., 5.));
        assert_eq!(svg, r#"<svg width="20" height="10" viewBox="0 0 10 5"><rect width="10" height="5"/></svg>"#);
    }
}
