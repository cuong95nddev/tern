//! A chat table as a PNG (T3 Code's table "Copy as PNG", `tablePng.ts`):
//! drawn as the chat draws it (its surface, border, cell padding, the
//! header row's fill, each column's alignment) into an SVG, its text measured by
//! the same renderer that paints it, then rasterized with resvg.

use std::sync::Arc;

use gpui_kit::component::text::TableData;
use resvg::{tiny_skia, usvg};

/// Space around the table, so its outer border is not cut (T3 Code's).
const MARGIN: f32 = 16.;
/// The cell padding the chat's table draws (`px_3`, `py(7)`).
const PAD_X: f32 = 12.;
const PAD_Y: f32 = 7.;
/// A column's narrowest and widest; a longer cell ends in an ellipsis.
const MIN_COL: f32 = 48.;
const MAX_COL: f32 = 480.;
const MAX_SCALE: f32 = 3.;
/// The largest image, in pixels (T3 Code's canvas limits).
const MAX_AREA: f32 = 16_777_216.;
const MAX_SIDE: f32 = 16_384.;

/// The colors and type of the table as the theme draws it.
#[derive(Debug, Clone)]
pub struct Look {
    pub font: String,
    pub size: f32,
    pub text: String,
    pub background: String,
    /// The header row's fill (the chat's code background).
    pub head: String,
    pub border: String,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The header row then the body rows, as many cells each as the widest.
fn grid(t: &TableData) -> Vec<Vec<String>> {
    let rows: Vec<&Vec<String>> = std::iter::once(&t.headers).chain(&t.rows).collect();
    let columns = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    rows.iter().map(|r| (0..columns).map(|c| r.get(c).cloned().unwrap_or_default().replace('\n', " ")).collect()).collect()
}

fn family(look: &Look) -> String {
    let own = look.font.trim();
    let own = if own.is_empty() || own.starts_with('.') { String::new() } else { format!("'{}', ", escape(own)) };
    format!("{own}'Helvetica Neue', Helvetica, Arial, sans-serif")
}

fn options() -> usvg::Options<'static> {
    let mut options = usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    options
}

/// How wide each text is when drawn, header ones bold.
fn measure(texts: &[(String, bool)], look: &Look, options: &usvg::Options) -> Vec<f32> {
    let family = family(look);
    let mut svg = String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">");
    for (k, (text, bold)) in texts.iter().enumerate() {
        svg.push_str(&format!(
            "<text id=\"m{k}\" x=\"0\" y=\"{}\" font-family=\"{family}\" font-size=\"{}\" font-weight=\"{}\" xml:space=\"preserve\">{}</text>",
            look.size,
            look.size,
            if *bold { 600 } else { 400 },
            escape(text)
        ));
    }
    svg.push_str("</svg>");
    let Ok(tree) = usvg::Tree::from_str(&svg, options) else { return vec![0.; texts.len()] };
    (0..texts.len()).map(|k| tree.node_by_id(&format!("m{k}")).map_or(0., |n| n.bounding_box().width())).collect()
}

/// A column's alignment as the Markdown's delimiter row says.
fn aligns(t: &TableData) -> Vec<&'static str> {
    let Some(delimiter) = t.markdown.lines().nth(1) else { return Vec::new() };
    delimiter
        .trim()
        .trim_matches('|')
        .split('|')
        .map(|d| {
            let d = d.trim();
            match (d.starts_with(':'), d.ends_with(':')) {
                (true, true) => "middle",
                (false, true) => "end",
                _ => "start",
            }
        })
        .collect()
}

/// `text` cut with an ellipsis to fit `room` by `width`.
fn fit(text: &str, room: f32, width: &dyn Fn(&str) -> f32) -> String {
    if width(text) <= room {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cut: String = chars[..mid].iter().collect::<String>() + "…";
        if width(&cut) <= room { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_owned() + "…"
}

/// The table's SVG and its size: column widths from `widths` (each cell's
/// drawn width, by row then column).
fn svg_of(
    rows: &[Vec<String>],
    widths: &[Vec<f32>],
    aligns: &[&str],
    look: &Look,
    cut: &dyn Fn(&str, bool, f32) -> String,
) -> (String, f32, f32) {
    let columns = rows.first().map_or(0, Vec::len);
    let col_w: Vec<f32> = (0..columns)
        .map(|c| (widths.iter().map(|r| r.get(c).copied().unwrap_or(0.)).fold(0., f32::max) + 2. * PAD_X).clamp(MIN_COL, MAX_COL))
        .collect();
    let row_h = (look.size * 1.5).round() + 2. * PAD_Y;
    let table_w = col_w.iter().sum::<f32>();
    let table_h = row_h * rows.len() as f32;
    let (w, h) = (table_w + 2. * MARGIN, table_h + 2. * MARGIN);
    let family = family(look);
    let mut svg = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">");
    svg.push_str(&format!(
        "<rect x=\"{MARGIN}\" y=\"{MARGIN}\" width=\"{table_w}\" height=\"{table_h}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
        look.background, look.border
    ));
    svg.push_str(&format!("<rect x=\"{MARGIN}\" y=\"{MARGIN}\" width=\"{table_w}\" height=\"{row_h}\" fill=\"{}\"/>", look.head));
    let mut x = MARGIN;
    for cw in &col_w[..columns.saturating_sub(1)] {
        x += cw;
        svg.push_str(&format!(
            "<line x1=\"{x}\" y1=\"{MARGIN}\" x2=\"{x}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            MARGIN + table_h,
            look.border
        ));
    }
    for r in 1..rows.len() {
        let y = MARGIN + row_h * r as f32;
        svg.push_str(&format!(
            "<line x1=\"{MARGIN}\" y1=\"{y}\" x2=\"{}\" y2=\"{y}\" stroke=\"{}\" stroke-width=\"1\"/>",
            MARGIN + table_w,
            look.border
        ));
    }
    for (r, row) in rows.iter().enumerate() {
        // The chat's header row is set apart by its fill, not its weight.
        let bold = false;
        // The text's baseline, the line's middle a third of the size below it.
        let baseline = MARGIN + row_h * r as f32 + row_h / 2. + look.size * 0.35;
        let mut left = MARGIN;
        for (c, cell) in row.iter().enumerate() {
            let align = aligns.get(c).copied().unwrap_or("start");
            // Half a pixel spare: a column's widest cell must not lose to rounding.
            let room = col_w[c] - 2. * PAD_X + 0.5;
            let tx = match align {
                "middle" => left + col_w[c] / 2.,
                "end" => left + col_w[c] - PAD_X,
                _ => left + PAD_X,
            };
            // Only a cell wider than its column is measured again.
            let shown =
                if widths.get(r).and_then(|w| w.get(c)).copied().unwrap_or(0.) > room { cut(cell, bold, room) } else { cell.clone() };
            if !shown.is_empty() {
                svg.push_str(&format!(
                    "<text x=\"{tx}\" y=\"{baseline}\" text-anchor=\"{align}\" font-family=\"{family}\" font-size=\"{}\" font-weight=\"{}\" fill=\"{}\" xml:space=\"preserve\">{}</text>",
                    look.size,
                    if bold { 600 } else { 400 },
                    look.text,
                    escape(&shown)
                ));
            }
            left += col_w[c];
        }
    }
    svg.push_str("</svg>");
    (svg, w, h)
}

/// The PNG of table `t` drawn with `look` at `scale` (the window's, at most
/// 3; less for a table too big to draw whole).
pub fn png(t: &TableData, look: &Look, scale: f32) -> Result<Arc<gpui_kit::Image>, String> {
    let options = options();
    let rows = grid(t);
    if rows.first().is_none_or(Vec::is_empty) {
        return Err("empty table".into());
    }
    let texts: Vec<(String, bool)> = rows.iter().flat_map(|row| row.iter().map(move |c| (c.clone(), false))).collect();
    let measured = measure(&texts, look, &options);
    let columns = rows[0].len();
    let widths: Vec<Vec<f32>> = measured.chunks(columns).map(<[f32]>::to_vec).collect();
    let cut = |text: &str, bold: bool, room: f32| {
        let width = |s: &str| measure(&[(s.to_owned(), bold)], look, &options)[0];
        fit(text, room, &width)
    };
    let (svg, w, h) = svg_of(&rows, &widths, &aligns(t), look, &cut);
    let scale = scale.clamp(1., MAX_SCALE).min((MAX_AREA / (w * h)).sqrt()).min(MAX_SIDE / w.max(h));
    let tree = usvg::Tree::from_str(&svg, &options).map_err(|e| e.to_string())?;
    let (pw, ph) = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or("table too big to draw")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let bytes = pixmap.encode_png().map_err(|e| e.to_string())?;
    Ok(Arc::new(gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableData {
        TableData {
            headers: vec!["Name".into(), "Count".into()],
            rows: vec![vec!["apples & <pears>".into(), "3".into()], vec!["kiwi".into()]],
            markdown: "| Name | Count |\n| --- | --: |\n| apples & <pears> | 3 |\n| kiwi |".into(),
            ..Default::default()
        }
    }

    fn look() -> Look {
        Look {
            font: ".SystemUIFont".into(),
            size: 14.,
            text: "#ececec".into(),
            background: "#181818".into(),
            head: "#222222".into(),
            border: "#333333".into(),
        }
    }

    #[test]
    fn a_table_draws_its_cells_aligned_and_escaped() {
        let rows = grid(&table());
        assert_eq!(rows[2], vec!["kiwi".to_owned(), String::new()]);
        let widths = vec![vec![40., 30.], vec![100., 8.], vec![30., 0.]];
        let (svg, w, h) = svg_of(&rows, &widths, &aligns(&table()), &look(), &|t, _, _| t.to_owned());
        assert!(svg.contains("apples &amp; &lt;pears&gt;") && svg.contains("text-anchor=\"end\""), "{svg}");
        assert!(!svg.contains("SystemUIFont"), "a hidden system name is no family");
        assert_eq!(w, 2. * MARGIN + (100. + 2. * PAD_X) + (30. + 2. * PAD_X));
        assert!(h > 3. * 2. * PAD_Y);
        assert!(usvg::Tree::from_str(&svg, &usvg::Options::default()).is_ok());
    }

    #[test]
    fn a_long_cell_ends_in_an_ellipsis() {
        let width = |s: &str| s.chars().count() as f32 * 10.;
        assert_eq!(fit("short", 100., &width), "short");
        assert_eq!(fit("a much longer cell", 60., &width), "a muc…");
    }

    #[test]
    fn the_png_is_drawn() {
        let image = png(&table(), &look(), 2.).unwrap();
        assert_eq!(image.format(), gpui_kit::ImageFormat::Png);
        assert!(image.bytes().starts_with(b"\x89PNG"));
    }
}
