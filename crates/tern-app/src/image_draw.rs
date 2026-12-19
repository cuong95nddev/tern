//! Drawing on an image going with a message (T3 Code's image annotation,
//! `ImageAnnotationOverlay.tsx`): freehand strokes, arrows and text
//! labels, kept in the image's own pixels, then painted into a PNG of it.

use resvg::{tiny_skia, usvg};

/// What a press on the image does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Draw,
    Arrow,
    Text,
    Erase,
}

impl Tool {
    /// T3 Code's keys: D, A, T, E.
    pub fn of_key(key: &str) -> Option<Self> {
        match key {
            "d" => Some(Self::Draw),
            "a" => Some(Self::Arrow),
            "t" => Some(Self::Text),
            "e" => Some(Self::Erase),
            _ => None,
        }
    }
}

/// T3 Code's swatches after the theme's own color (the first, given by
/// the caller): red, amber, green, white, black.
pub const SWATCHES: [u32; 5] = [0xef4444, 0xf59e0b, 0x22c55e, 0xffffff, 0x000000];

/// A stroke is this wide and a label this tall on screen, as T3 Code's.
pub const STROKE_SCREEN: f32 = 4.;
pub const LABEL_SCREEN: f32 = 20.;

/// A mark, in the image's pixels; colors as `0xrrggbb`.
#[derive(Debug, Clone, PartialEq)]
pub enum Mark {
    Stroke {
        color: u32,
        width: f32,
        points: Vec<(f32, f32)>,
    },
    Arrow {
        color: u32,
        width: f32,
        from: (f32, f32),
        to: (f32, f32),
    },
    /// `at` is the label's top left.
    Text {
        color: u32,
        size: f32,
        at: (f32, f32),
        text: String,
    },
}

/// The outline a label of `color` gets, so it reads on any picture.
fn outline_of(color: u32) -> &'static str {
    if color == 0x000000 { "rgba(255,255,255,0.85)" } else { "rgba(0,0,0,0.6)" }
}

/// A label's stroke around its letters.
fn outline_width(size: f32) -> f32 {
    size / 7.
}

/// A point in the image's pixels.
pub type Pt = (f32, f32);

/// The lines of an arrow: its shaft, then its head's two sides (T3 Code's
/// `arrowPath`); none when it is too short to see.
pub fn arrow_lines(from: Pt, to: Pt, width: f32) -> Option<[(Pt, Pt); 3]> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = dx.hypot(dy);
    if length < width {
        return None;
    }
    let angle = dy.atan2(dx);
    let head = (width * 4.5).min(length * 0.65);
    let side = |a: f32| (to.0 - head * a.cos(), to.1 - head * a.sin());
    let spread = std::f32::consts::PI / 7.;
    Some([(from, to), (side(angle - spread), to), (side(angle + spread), to)])
}

/// About how wide a label is: the text isn't laid out here.
pub fn label_width(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.58
}

/// Whether a press at `p` (image pixels) with a reach of `r` touches `mark`.
pub fn hits(mark: &Mark, p: (f32, f32), r: f32) -> bool {
    let near = |a: (f32, f32), b: (f32, f32), reach: f32| segment_distance(p, a, b) <= reach;
    match mark {
        Mark::Stroke { width, points, .. } => match points.as_slice() {
            [one] => near(*one, *one, r + width / 2.),
            pts => pts.windows(2).any(|w| near(w[0], w[1], r + width / 2.)),
        },
        Mark::Arrow { width, from, to, .. } => {
            arrow_lines(*from, *to, *width).is_some_and(|lines| lines.iter().any(|(a, b)| near(*a, *b, r + width / 2.)))
        },
        Mark::Text { size, at, text, .. } => {
            let (w, h) = (label_width(text, *size), *size * 1.2);
            p.0 >= at.0 - r && p.0 <= at.0 + w + r && p.1 >= at.1 - r && p.1 <= at.1 + h + r
        },
    }
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0. { 0. } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0., 1.) };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn polyline(points: &[(f32, f32)]) -> String {
    let mut d = String::new();
    for (i, (x, y)) in points.iter().enumerate() {
        d.push_str(&format!("{}{x:.2} {y:.2} ", if i == 0 { "M" } else { "L" }));
    }
    // A dot: a line of no length draws a round cap.
    if points.len() == 1 {
        let (x, y) = points[0];
        d.push_str(&format!("L{x:.2} {y:.2}"));
    }
    d
}

/// The marks as an SVG `width` × `height`, over nothing.
pub fn svg_of(width: u32, height: u32, marks: &[Mark]) -> String {
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" fill="none" stroke-linecap="round" stroke-linejoin="round">"#
    );
    for m in marks {
        match m {
            Mark::Stroke { color, width, points } if !points.is_empty() => {
                out.push_str(&format!(r##"<path d="{}" stroke="#{color:06x}" stroke-width="{width:.2}"/>"##, polyline(points)));
            },
            Mark::Arrow { color, width, from, to } => {
                if let Some(lines) = arrow_lines(*from, *to, *width) {
                    let d: String = lines.iter().map(|(a, b)| polyline(&[*a, *b])).collect();
                    out.push_str(&format!(r##"<path d="{d}" stroke="#{color:06x}" stroke-width="{width:.2}"/>"##));
                }
            },
            Mark::Text { color, size, at, text } if !text.trim().is_empty() => {
                // The baseline below the label's top, as its letters stand.
                let baseline = at.1 + size * 0.82;
                out.push_str(&format!(
                    r##"<text x="{:.2}" y="{baseline:.2}" font-family="Helvetica Neue, Helvetica, Arial, Segoe UI, sans-serif" font-weight="600" font-size="{size:.2}" fill="#{color:06x}" stroke="{}" stroke-width="{:.2}" paint-order="stroke" xml:space="preserve">{}</text>"##,
                    at.0,
                    outline_of(*color),
                    outline_width(*size),
                    escape(text),
                ));
            },
            _ => {},
        }
    }
    out.push_str("</svg>");
    out
}

/// The image in `bytes` with `marks` painted over it, as a PNG.
pub fn flatten(bytes: &[u8], marks: &[Mark]) -> Result<Vec<u8>, String> {
    let picture = image::load_from_memory(bytes).map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = picture.dimensions();
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("The image is empty.")?;
    for (px, p) in pixmap.pixels_mut().iter_mut().zip(picture.pixels()) {
        *px = tiny_skia::ColorU8::from_rgba(p[0], p[1], p[2], p[3]).premultiply();
    }
    let mut options = usvg::Options::default();
    if marks.iter().any(|m| matches!(m, Mark::Text { .. })) {
        options.fontdb_mut().load_system_fonts();
    }
    let tree = usvg::Tree::from_str(&svg_of(w, h, marks), &options).map_err(|e| e.to_string())?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    pixmap.encode_png().map_err(|e| e.to_string())
}

/// What an image drawn on is called: a PNG of the same name.
pub fn drawn_name(name: &str) -> String {
    let stem = std::path::Path::new(name).file_stem().map_or_else(|| "image".into(), |s| s.to_string_lossy().into_owned());
    format!("{stem}.png")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 255, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_stroke_is_painted_into_the_image() {
        let marks = [Mark::Stroke { color: 0xff0000, width: 6., points: vec![(2., 10.), (18., 10.)] }];
        let out = image::load_from_memory(&flatten(&png(20, 20), &marks).unwrap()).unwrap().to_rgba8();
        assert_eq!(out.dimensions(), (20, 20));
        assert_eq!(out.get_pixel(10, 10).0, [255, 0, 0, 255]);
        // Away from it, the picture as it was.
        assert_eq!(out.get_pixel(10, 1).0, [0, 0, 255, 255]);
    }

    #[test]
    fn an_arrow_has_a_head_unless_too_short() {
        let lines = arrow_lines((0., 0.), (100., 0.), 4.).unwrap();
        assert_eq!(lines[0], ((0., 0.), (100., 0.)));
        // The head's sides go back from the tip, one each side of the shaft.
        assert!(lines[1].0.0 < 100. && lines[2].0.0 < 100.);
        assert!(lines[1].0.1 * lines[2].0.1 < 0.);
        assert!(arrow_lines((0., 0.), (2., 0.), 4.).is_none());
    }

    #[test]
    fn erase_finds_the_mark_under_the_press() {
        let stroke = Mark::Stroke { color: 0, width: 4., points: vec![(0., 0.), (100., 0.)] };
        assert!(hits(&stroke, (50., 3.), 2.));
        assert!(!hits(&stroke, (50., 20.), 2.));
        let label = Mark::Text { color: 0, size: 20., at: (10., 10.), text: "hi".into() };
        assert!(hits(&label, (15., 20.), 0.));
        assert!(!hits(&label, (100., 100.), 0.));
    }

    #[test]
    fn labels_are_escaped_and_named_as_png() {
        let svg = svg_of(10, 10, &[Mark::Text { color: 0, size: 12., at: (0., 0.), text: "a<b & c".into() }]);
        assert!(svg.contains("a&lt;b &amp; c"), "{svg}");
        assert!(usvg::Tree::from_str(&svg, &usvg::Options::default()).is_ok());
        assert_eq!(drawn_name("shot.jpg"), "shot.png");
        assert_eq!(drawn_name("shot"), "shot.png");
    }
}
