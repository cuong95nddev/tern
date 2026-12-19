//! A command's output in the chat, drawn as its terminal would: colors and
//! styles in the terminal's palette, progress redrawn in place
//! ([`tern_chat::term_output`]). While the command runs it shows what it
//! printed so far (from its agent, or from Claude Code's task file, see
//! [`tern_chat::claude::task_tail`]); once it ran, its result.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::*;
use tern_chat::Tool;
use tern_chat::term_output::{Color, Pen, Screen};
use tern_term::palette::Palette;
use tern_term::vt::vte::ansi::Rgb;

use crate::link_text::{LinkText, link_text};
use crate::terminal_view::TerminalLook;

/// The most styled ranges drawn; the rest of the text is drawn plain.
const MAX_SPANS: usize = 2_000;

/// A tool's output as shown, kept between frames.
#[derive(Debug)]
pub struct Output {
    /// It shows what the running command printed, not its result.
    live: bool,
    /// How much of its source was fed: [`Tool::streamed`] while live, the
    /// result's length after.
    fed: u64,
    screen: Screen,
    pub text: SharedString,
    spans: Vec<(Range<usize>, Pen)>,
    /// Its oldest output isn't shown.
    pub truncated: bool,
}

impl Output {
    fn new(live: bool, fed: u64, bytes: &[u8]) -> Self {
        let mut o = Self { live, fed, screen: Screen::of(bytes), text: SharedString::default(), spans: Vec::new(), truncated: false };
        o.take_spans();
        o
    }

    fn take_spans(&mut self) {
        let (text, mut spans) = self.screen.spans();
        spans.truncate(MAX_SPANS);
        self.text = text.into();
        self.spans = spans;
        self.truncated = self.screen.truncated();
    }

    /// How much was fed: it changes as output comes.
    pub fn version(&self) -> (bool, u64) {
        (self.live, self.fed)
    }

    /// It shows a command still running.
    pub fn live(&self) -> bool {
        self.live
    }
}

/// What `tool` shows as its output, kept in `held` and fed only what is
/// new; none when it has none. True when it changed.
pub fn update(held: &mut Option<Output>, tool: &Tool) -> bool {
    let want = match &tool.result {
        Some(result) => Some((false, result.len() as u64)),
        None if tool.streamed > 0 => Some((true, tool.streamed)),
        None => None,
    };
    let Some((live, fed)) = want else { return held.take().is_some() };
    match held {
        Some(o) if o.version() == (live, fed) => false,
        // More of the running command's output: only the new bytes.
        Some(o) if live && o.live && fed > o.fed && (fed - o.fed) as usize <= tool.stream.len() => {
            let new = &tool.stream[tool.stream.len() - (fed - o.fed) as usize..];
            o.screen.feed(new);
            o.fed = fed;
            o.take_spans();
            true
        },
        _ => {
            let bytes = match &tool.result {
                // A failed command's `Exit code N` shows beside it (T3 Code's `exit N`).
                Some(result) => tern_chat::tool_view::exit_code(tool).map_or(result.as_str(), |(_, rest)| rest).as_bytes(),
                None => &tool.stream,
            };
            *held = Some(Output::new(live, fed, bytes));
            if live && tool.streamed > tool.stream.len() as u64 {
                // The stream lost its start.
                if let Some(o) = held {
                    o.truncated = true;
                }
            }
            true
        },
    }
}

/// `o`'s text with its styles, in the terminal's palette: selectable, its
/// links opening as a terminal's (paths are looked up in `bases`).
pub fn element(o: &Output, id: impl Into<ElementId>, bases: Rc<[PathBuf]>, cx: &App) -> LinkText {
    let palette = cx.try_global::<TerminalLook>().map(|l| l.palette.clone()).unwrap_or_default();
    let highlights: Vec<(Range<usize>, HighlightStyle)> = o.spans.iter().map(|(r, pen)| (r.clone(), style(pen, &palette))).collect();
    link_text(id, o.text.clone(), bases).with_highlights(highlights)
}

/// The terminal's background, text and prompt (green) colors.
pub fn colors(cx: &App) -> (Hsla, Hsla, Hsla) {
    let p = cx.try_global::<TerminalLook>().map(|l| l.palette.clone()).unwrap_or_default();
    (hsla(p.background), hsla(p.foreground), hsla(p.indexed[2]))
}

fn resolve(c: Color, p: &Palette) -> Rgb {
    match c {
        Color::Ansi(n) | Color::Indexed(n) => p.indexed[n as usize],
        Color::Rgb(r, g, b) => Rgb { r, g, b },
    }
}

fn hsla(c: Rgb) -> Hsla {
    Rgba { r: c.r as f32 / 255., g: c.g as f32 / 255., b: c.b as f32 / 255., a: 1. }.into()
}

/// WCAG relative luminance.
fn luminance(c: Rgb) -> f32 {
    let ch = |v: u8| {
        let s = v as f32 / 255.;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// How text of pen `pen` is drawn.
fn style(pen: &Pen, p: &Palette) -> HighlightStyle {
    let mut fg = pen.fg.map(|c| resolve(c, p));
    let mut bg = pen.bg.map(|c| resolve(c, p));
    if pen.inverse {
        (fg, bg) = (bg, Some(fg.unwrap_or(p.foreground)));
    }
    // A badge ("PASS" on green) picks its text for the terminal's own
    // palette: keep it readable.
    if let Some(back) = bg
        && fg.is_none_or(|f| contrast(f, back) < 3.)
    {
        fg = Some(if luminance(back) > 0.3 { Rgb { r: 0x1f, g: 0x23, b: 0x28 } } else { Rgb { r: 0xff, g: 0xff, b: 0xff } });
    }
    HighlightStyle {
        color: fg.map(hsla),
        background_color: bg.map(hsla),
        font_weight: pen.bold.then_some(FontWeight::SEMIBOLD),
        font_style: pen.italic.then_some(FontStyle::Italic),
        underline: pen.underline.then_some(UnderlineStyle { thickness: px(1.), color: None, wavy: false }),
        strikethrough: pen.strike.then_some(StrikethroughStyle { thickness: px(1.), color: None }),
        fade_out: pen.dim.then_some(0.35),
    }
}

#[cfg(test)]
mod tests {
    use super::{Color, Palette, Pen, Tool, hsla, style, update};

    fn bash() -> Tool {
        Tool::new("Bash".into(), serde_json::json!({"command": "ls"}))
    }

    #[test]
    fn a_running_command_is_fed_only_what_is_new() {
        let mut tool = bash();
        let mut held = None;
        assert!(!update(&mut held, &tool));
        tool.push_output(b"\x1b[32mone\x1b[0m 10%\r");
        assert!(update(&mut held, &tool));
        tool.push_output(b"one 100%\n");
        assert!(update(&mut held, &tool));
        assert!(!update(&mut held, &tool));
        let o = held.as_ref().unwrap();
        assert!(o.live());
        assert_eq!(o.text.as_ref(), "one 100%");
        // Once it ran, its result.
        tool.result = Some("done\n".into());
        assert!(update(&mut held, &tool));
        let o = held.as_ref().unwrap();
        assert!(!o.live());
        assert_eq!(o.text.as_ref(), "done");
    }

    #[test]
    fn a_badge_keeps_its_text_readable() {
        let p = Palette::default();
        // Green on green: the text goes dark or light.
        let s = style(&Pen { fg: Some(Color::Ansi(2)), bg: Some(Color::Ansi(2)), ..Pen::default() }, &p);
        assert_ne!(s.color, s.background_color);
        let s = style(&Pen { inverse: true, ..Pen::default() }, &p);
        assert_eq!(s.background_color, Some(hsla(p.foreground)));
    }
}
