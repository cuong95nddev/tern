//! Images of a chat shown large over the window (template
//! `dialog.chat_image`), as T3 Code's: a click zooms in where it fell or
//! back to fit, a pinch or Ctrl/⌘ with the wheel zooms about the pointer,
//! dragging or the wheel moves a zoomed one; the arrow keys step through the
//! others, `+` `-` `0` zoom, Esc or a click beside it closes. An image
//! going with the next message can be drawn on (T3 Code's annotation, see
//! [`crate::image_draw`]).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::dialog::{Cancel, Confirm};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _};
use gpui_kit::*;

use crate::image_draw::{self, Mark, Tool};
use crate::template::{self, Framed, on_event};

const MAX_ZOOM: f32 = 8.;
/// How far the pointer goes before a press is a drag, not a click.
const DRAG_AT: f32 = 4.;
/// An arrow key moves a zoomed image this far.
const PAN: f32 = 40.;

/// An image and what it is called.
#[derive(Clone)]
pub struct Shown {
    pub image: Arc<Image>,
    pub name: SharedString,
}

/// Opens the file at a path in a tab.
pub type OpenFile = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

/// Takes image `at` drawn on, in place of the one it was.
pub type SaveDrawn = Rc<dyn Fn(usize, Shown, &mut Window, &mut App)>;

/// Puts an image with the next message (T3 Code's "Add to chat" on a sent
/// image).
pub type AttachImage = Rc<dyn Fn(Shown, &mut Window, &mut App)>;

/// What the shown images offer beyond looking: an image going with the
/// next message is drawn on; one already sent goes with the next message.
pub enum Offer {
    Draw(SaveDrawn),
    Attach(AttachImage),
}

/// Drawing on the shown image (T3 Code's `ImageAnnotationOverlay`).
struct Drawing {
    tool: Tool,
    color: u32,
    marks: Vec<Mark>,
    /// The marks before each change, for Undo.
    history: Vec<Vec<Mark>>,
    /// The stroke or arrow the pointer draws now.
    live: Option<Mark>,
    /// A text label being typed: where, in the image's pixels, and its box.
    label: Option<((f32, f32), Entity<InputState>, Subscription)>,
    saving: bool,
    failed: bool,
    _save: Option<Task<()>>,
}

struct ImageViewer {
    images: Rc<Vec<Shown>>,
    at: usize,
    /// The shown image's own size, when it can be read.
    natural: Option<Size<Pixels>>,
    zoom: f32,
    scroll: ScrollHandle,
    /// Where a press began, the scroll then, and whether it became a drag.
    press: Option<(Point<Pixels>, Point<Pixels>, bool)>,
    focus: FocusHandle,
    open: OpenFile,
    save: Option<SaveDrawn>,
    attach: Option<AttachImage>,
    draw: Option<Drawing>,
}

/// Show image `at` of `images` over the window; `open` is its Open in Tab,
/// `offer` what else it does with them.
pub fn show(images: Rc<Vec<Shown>>, at: usize, open: OpenFile, offer: Option<Offer>, window: &mut Window, cx: &mut App) {
    let (save, attach) = match offer {
        Some(Offer::Draw(s)) => (Some(s), None),
        Some(Offer::Attach(a)) => (None, Some(a)),
        None => (None, None),
    };
    if window.has_active_dialog(cx) || images.is_empty() {
        return;
    }
    let viewer = cx.new(|cx| {
        let mut v = ImageViewer {
            images,
            at: 0,
            natural: None,
            zoom: 1.,
            scroll: ScrollHandle::new(),
            press: None,
            focus: cx.focus_handle(),
            open,
            save,
            attach,
            draw: None,
        };
        v.go(at);
        v
    });
    let focus = viewer.read(cx).focus.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let viewer = viewer.clone();
        // No panel of its own: the image lies on the dimmed window.
        dialog
            .w(window.viewport_size().width)
            .max_w(window.viewport_size().width)
            .margin_top(px(0.))
            .close_button(false)
            .p_0()
            .border_0()
            .shadow_none()
            .bg(transparent_black())
            .content(move |c, _, _| c.child(viewer.clone()))
    });
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

/// The size of the image in `bytes`.
fn size_of(bytes: &[u8]) -> Option<Size<Pixels>> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    Some(size(px(w as f32), px(h as f32)))
}

/// How much of `natural` fits in `room`, never larger than it is.
fn fit(natural: Size<Pixels>, room: Size<Pixels>) -> f32 {
    (room.width / natural.width.max(px(1.))).min(room.height / natural.height.max(px(1.))).min(1.)
}

/// The scroll that keeps the spot under the pointer in place as the zoom
/// goes by `ratio`: `pointer` is from the box's corner before, `moved` how
/// far that corner goes as the box grows.
fn anchored(offset: Pixels, pointer: Pixels, moved: Pixels, ratio: f32) -> Pixels {
    pointer - moved - (pointer - offset) * ratio
}

/// Write `image` in Tern's own cache: its path, to open it in a tab.
fn save(image: &Image, name: &str) -> std::io::Result<PathBuf> {
    use std::hash::{Hash as _, Hasher as _};
    let dir = crate::dirs::private_cache().ok_or_else(|| std::io::Error::other("no home folder"))?.join("chat-images");
    let mut h = std::hash::DefaultHasher::new();
    image.bytes().hash(&mut h);
    let ext = match image.format() {
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Gif => "gif",
        ImageFormat::Webp => "webp",
        _ => "png",
    };
    let stem = Path::new(name).file_stem().map_or_else(|| "image".into(), |s| s.to_string_lossy().into_owned());
    // A folder apiece, so its tab is called as the image is.
    let dir = dir.join(format!("{:016x}", h.finish()));
    tern_mux::paths::make_private_dir(&dir)?;
    let path = dir.join(format!("{stem}.{ext}"));
    std::fs::write(&path, image.bytes())?;
    Ok(path)
}

impl ImageViewer {
    fn go(&mut self, at: usize) {
        self.draw = None;
        self.at = at % self.images.len();
        self.natural = size_of(self.images[self.at].image.bytes());
        self.zoom = 1.;
        self.press = None;
        self.scroll.set_offset(Point::default());
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.images.len() > 1 {
            self.go((self.at as isize + by).rem_euclid(self.images.len() as isize) as usize);
            cx.notify();
        }
    }

    /// The room an image has.
    fn room(window: &Window) -> Size<Pixels> {
        let vp = window.viewport_size();
        size((vp.width * 0.92 - px(96.)).max(px(1.)), (vp.height * 0.86).min(vp.height - px(160.)).max(px(1.)))
    }

    /// The image's size at `zoom`, and its box's: the part of it on screen.
    fn sizes(&self, zoom: f32, window: &Window) -> (Size<Pixels>, Size<Pixels>) {
        let room = Self::room(window);
        let natural = self.natural.unwrap_or(room);
        let k = fit(natural, room) * zoom;
        let image = size(natural.width * k, natural.height * k);
        (image, size(image.width.min(room.width), image.height.min(room.height)))
    }

    /// Zoom to `next`, the spot at `about` (else the middle) staying put.
    fn zoom_to(&mut self, next: f32, about: Option<Point<Pixels>>, window: &Window, cx: &mut Context<Self>) {
        let next = next.clamp(1., MAX_ZOOM);
        if next == self.zoom {
            return;
        }
        let (_, old) = self.sizes(self.zoom, window);
        let (image, new) = self.sizes(next, window);
        let pointer = about.map_or(point(old.width / 2., old.height / 2.), |p| p - self.scroll.bounds().origin);
        let (offset, ratio) = (self.scroll.offset(), next / self.zoom);
        // The box stays centered as it grows.
        let x = anchored(offset.x, pointer.x, (old.width - new.width) / 2., ratio);
        let y = anchored(offset.y, pointer.y, (old.height - new.height) / 2., ratio);
        self.zoom = next;
        self.scroll.set_offset(point(x.clamp(new.width - image.width, px(0.)), y.clamp(new.height - image.height, px(0.))));
        cx.notify();
    }

    /// Move a zoomed image; false when it doesn't move that way.
    fn pan(&mut self, dx: f32, dy: f32, window: &Window, cx: &mut Context<Self>) -> bool {
        let (image, shown) = self.sizes(self.zoom, window);
        if (dx != 0. && image.width <= shown.width) || (dy != 0. && image.height <= shown.height) {
            return false;
        }
        let o = self.scroll.offset();
        self.scroll.set_offset(point(
            (o.x + px(dx)).clamp(shown.width - image.width, px(0.)),
            (o.y + px(dy)).clamp(shown.height - image.height, px(0.)),
        ));
        cx.notify();
        true
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.draw.is_some() {
            return;
        }
        let m = e.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        match e.keystroke.key.as_str() {
            "left" if !self.pan(PAN, 0., window, cx) => self.step(-1, cx),
            "right" if !self.pan(-PAN, 0., window, cx) => self.step(1, cx),
            "up" => _ = self.pan(0., PAN, window, cx),
            "down" => _ = self.pan(0., -PAN, window, cx),
            "enter" | "space" => self.zoom_to(if self.zoom > 1. { 1. } else { 2. }, None, window, cx),
            "+" | "=" => self.zoom_to(self.zoom * 1.5, None, window, cx),
            "-" => self.zoom_to(self.zoom / 1.5, None, window, cx),
            "0" => self.zoom_to(1., None, window, cx),
            "left" | "right" => {},
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Draw on the shown image: at its fitted size, so a press is where it looks.
    fn start_drawing(&mut self, cx: &mut Context<Self>) {
        if self.save.is_none() || self.natural.is_none() {
            return;
        }
        self.zoom = 1.;
        self.scroll.set_offset(Point::default());
        let color = theme_color(cx);
        self.draw = Some(Drawing {
            tool: Tool::Draw,
            color,
            marks: Vec::new(),
            history: Vec::new(),
            live: None,
            label: None,
            saving: false,
            failed: false,
            _save: None,
        });
        cx.notify();
    }

    /// The keys while drawing: D A T E pick the tool, ⌘Z undoes.
    fn draw_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        let key = e.keystroke.key.as_str();
        let typing = self.draw.as_ref().is_some_and(|d| d.label.is_some());
        match key {
            // Enter and Esc come as the dialog's Confirm and Cancel (`render`).
            "z" if m.platform || m.control => self.undo(),
            k if !typing && !m.platform && !m.control && !m.alt => match Tool::of_key(k) {
                Some(tool) => self.set_tool(tool, window, cx),
                None => return,
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn set_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_label(window, cx);
        if let Some(d) = &mut self.draw {
            d.tool = tool;
        }
        cx.notify();
    }

    fn commit(&mut self, mark: Mark) {
        if let Some(d) = &mut self.draw {
            d.history.push(d.marks.clone());
            d.marks.push(mark);
            d.failed = false;
        }
    }

    fn undo(&mut self) {
        if let Some(d) = &mut self.draw
            && let Some(before) = d.history.pop()
        {
            d.marks = before;
            d.live = None;
        }
    }

    /// How many screen pixels an image pixel is, drawn now.
    fn scale(&self, window: &Window) -> f32 {
        let (image, _) = self.sizes(self.zoom, window);
        self.natural.map_or(1., |n| f32::from(image.width) / f32::from(n.width).max(1.))
    }

    /// Where `p` on screen is in the image's pixels.
    fn in_image(&self, p: Point<Pixels>, window: &Window) -> (f32, f32) {
        let k = self.scale(window);
        let at = p - self.scroll.bounds().origin;
        (f32::from(at.x) / k, f32::from(at.y) / k)
    }

    fn draw_down(&mut self, p: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.in_image(p, window);
        let k = self.scale(window);
        let Some(tool) = self.draw.as_ref().map(|d| d.tool) else { return };
        let color = self.draw.as_ref().map_or(0, |d| d.color);
        let width = image_draw::STROKE_SCREEN / k;
        match tool {
            Tool::Draw => self.set_live(Some(Mark::Stroke { color, width, points: vec![at] })),
            Tool::Arrow => self.set_live(Some(Mark::Arrow { color, width, from: at, to: at })),
            Tool::Erase => self.erase(at, k),
            Tool::Text => {
                self.finish_label(window, cx);
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Text label"));
                let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.finish_label(window, cx),
                    _ => {},
                });
                input.update(cx, |i, cx| i.focus(window, cx));
                if let Some(d) = &mut self.draw {
                    d.label = Some((at, input, sub));
                }
            },
        }
        cx.notify();
    }

    fn set_live(&mut self, mark: Option<Mark>) {
        if let Some(d) = &mut self.draw {
            d.live = mark;
        }
    }

    fn draw_move(&mut self, p: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.in_image(p, window);
        let k = self.scale(window);
        let Some(d) = &mut self.draw else { return };
        match &mut d.live {
            Some(Mark::Stroke { points, .. }) => {
                if points.last().is_none_or(|l| (l.0 - at.0).hypot(l.1 - at.1) * k >= 1.) {
                    points.push(at);
                }
            },
            Some(Mark::Arrow { to, .. }) => *to = at,
            _ if d.tool == Tool::Erase => self.erase(at, k),
            _ => return,
        }
        cx.notify();
    }

    fn draw_up(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.draw.as_mut().and_then(|d| d.live.take()) else { return };
        let keep = match &live {
            Mark::Arrow { from, to, width, .. } => image_draw::arrow_lines(*from, *to, *width).is_some(),
            _ => true,
        };
        if keep {
            self.commit(live);
        }
        cx.notify();
    }

    /// Take away the mark under `at`, the newest first.
    fn erase(&mut self, at: (f32, f32), k: f32) {
        let Some(d) = &mut self.draw else { return };
        if let Some(i) = d.marks.iter().rposition(|m| image_draw::hits(m, at, 6. / k)) {
            d.history.push(d.marks.clone());
            d.marks.remove(i);
        }
    }

    /// The label typed becomes a mark (none when it is empty).
    fn finish_label(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let k = self.scale(window);
        let Some((at, input, _)) = self.draw.as_mut().and_then(|d| d.label.take()) else { return };
        let text = input.read(cx).value().trim().to_owned();
        let color = self.draw.as_ref().map_or(0, |d| d.color);
        if !text.is_empty() {
            self.commit(Mark::Text { color, size: image_draw::LABEL_SCREEN / k, at, text });
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Paint the marks into the image and give it back in its place.
    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_label(window, cx);
        let Some(d) = self.draw.as_mut().filter(|d| !d.saving) else { return };
        if d.marks.is_empty() {
            self.draw = None;
            return cx.notify();
        }
        d.saving = true;
        d.failed = false;
        let (marks, shown, at) = (d.marks.clone(), self.images[self.at].clone(), self.at);
        let task = cx.spawn_in(window, async move |this, cx| {
            let bytes = shown.image.bytes().to_vec();
            let drawn = cx.background_spawn(async move { image_draw::flatten(&bytes, &marks) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match drawn {
                    Ok(png) => {
                        let new = Shown {
                            image: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
                            name: image_draw::drawn_name(&shown.name).into(),
                        };
                        let mut images = (*this.images).clone();
                        images[at] = new.clone();
                        this.images = Rc::new(images);
                        this.go(at);
                        if let Some(save) = this.save.clone() {
                            save(at, new, window, cx);
                        }
                    },
                    Err(e) => {
                        log::warn!("image: drawing not saved: {e}");
                        if let Some(d) = &mut this.draw {
                            (d.saving, d.failed) = (false, true);
                        }
                    },
                }
                cx.notify();
            });
        });
        if let Some(d) = &mut self.draw {
            d._save = Some(task);
        }
        cx.notify();
    }

    /// The marks over the image, at scale `k`, and what takes the pointer.
    fn overlay(&self, k: f32, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = &self.draw else { return div().into_any_element() };
        let marks: Vec<Mark> = d.marks.iter().chain(d.live.iter()).cloned().collect();
        let painted = marks.clone();
        let paint = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let o = bounds.origin;
                let at = |(x, y): (f32, f32)| point(o.x + px(x * k), o.y + px(y * k));
                let line = |pts: &[(f32, f32)], width: f32, color: u32, window: &mut Window| {
                    use lyon_tessellation::{LineCap, LineJoin, StrokeOptions};
                    let w = px(width * k);
                    let opts = StrokeOptions::default()
                        .with_line_width(f32::from(w))
                        .with_line_cap(LineCap::Round)
                        .with_line_join(LineJoin::Round);
                    let mut pb = PathBuilder::stroke(w).with_style(PathStyle::Stroke(opts));
                    match pts {
                        [one] => pb.add_polygon(&[at(*one), at((one.0 + 0.01, one.1))], false),
                        pts => pb.add_polygon(&pts.iter().map(|p| at(*p)).collect::<Vec<_>>(), false),
                    }
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, rgb(color));
                    }
                };
                for m in &painted {
                    match m {
                        Mark::Stroke { color, width, points } if !points.is_empty() => line(points, *width, *color, window),
                        Mark::Arrow { color, width, from, to } => {
                            for (a, b) in image_draw::arrow_lines(*from, *to, *width).into_iter().flatten() {
                                line(&[a, b], *width, *color, window);
                            }
                        },
                        _ => {},
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();
        let labels = marks.iter().filter_map(|m| match m {
            Mark::Text { color, size, at, text } => Some(
                div()
                    .absolute()
                    .left(px(at.0 * k))
                    .top(px(at.1 * k))
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(size * k))
                    .line_height(px(size * k * 1.2))
                    .text_color(rgb(*color))
                    .child(text.clone()),
            ),
            _ => None,
        });
        let label = d.label.as_ref().map(|((x, y), input, _)| {
            div()
                .absolute()
                .left(px(x * k))
                .top(px(y * k))
                .w(px(200.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(Input::new(input).small())
        });
        let cursor = if d.tool == Tool::Text { CursorStyle::IBeam } else { CursorStyle::Crosshair };
        div()
            .id("chat-image-draw")
            .absolute()
            .inset_0()
            .cursor(cursor)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.draw_down(e.position, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                if e.pressed_button == Some(MouseButton::Left) {
                    this.draw_move(e.position, window, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    cx.stop_propagation();
                    this.draw_up(cx);
                }),
            )
            .child(paint)
            .children(labels)
            .children(label)
            .into_any_element()
    }

    fn open_in_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = &self.images[self.at];
        match save(&shown.image, &shown.name) {
            Ok(path) => {
                let open = self.open.clone();
                window.close_dialog(cx);
                window.defer(cx, move |window, cx| open(path, window, cx));
            },
            Err(e) => window.push_notification(format!("Could not open the image: {e}"), cx),
        }
    }

    /// The image in its box, which takes the pointer.
    fn picture(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (image, shown) = self.sizes(self.zoom, window);
        if self.draw.is_some() {
            let k = self.scale(window);
            return div()
                .id("chat-image-box")
                .relative()
                .w(shown.width)
                .h(shown.height)
                .rounded(px(8.))
                .overflow_hidden()
                .track_scroll(&self.scroll)
                .child(img(ImageSource::Image(self.images[self.at].image.clone())).size_full().object_fit(ObjectFit::Contain))
                .child(self.overlay(k, cx))
                .into_any_element();
        }
        let cursor = match (self.zoom > 1., self.press) {
            (false, _) => CursorStyle::PointingHand,
            (true, Some((_, _, true))) => CursorStyle::ClosedHand,
            (true, _) => CursorStyle::OpenHand,
        };
        div()
            .id("chat-image-box")
            .w(shown.width)
            .h(shown.height)
            .rounded(px(8.))
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .cursor(cursor)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.press = Some((e.position, this.scroll.offset(), false));
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                let Some((from, offset, dragged)) = this.press else { return };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.press = None;
                    return;
                }
                let by = e.position - from;
                if !dragged && f32::from(by.x).hypot(f32::from(by.y)) <= DRAG_AT {
                    return;
                }
                this.press = Some((from, offset, true));
                this.scroll.set_offset(offset);
                // Each way by itself: an image may overflow only one.
                this.pan(f32::from(by.x), 0., window, cx);
                this.pan(0., f32::from(by.y), window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| {
                    if let Some((_, _, false)) = this.press.take() {
                        this.zoom_to(if this.zoom > 1. { 1. } else { 2. }, Some(e.position), window, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, window, cx| {
                if e.modifiers.control || e.modifiers.platform {
                    let dy = f32::from(e.delta.pixel_delta(window.line_height()).y);
                    this.zoom_to(this.zoom * (dy * 0.01).exp(), Some(e.position), window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_pinch(cx.listener(|this, e: &PinchEvent, window, cx| {
                this.zoom_to(this.zoom * (1. + e.delta), Some(e.position), window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .w(image.width)
                    .h(image.height)
                    .child(img(ImageSource::Image(self.images[self.at].image.clone())).size_full().object_fit(ObjectFit::Contain)),
            )
            .into_any_element()
    }
}

/// The theme's primary color, T3 Code's first swatch.
fn theme_color(cx: &App) -> u32 {
    let c = cx.theme().primary.to_rgb();
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    (byte(c.r) << 16) | (byte(c.g) << 8) | byte(c.b)
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let n = self.images.len();
        let name = self.images[self.at].name.clone();
        let scope = template::Scope::new("chat-image")
            .var("height", f64::from(f32::from(window.viewport_size().height)))
            .var("many", n > 1)
            .var("name", if n > 1 { format!("{name} ({}/{n})", self.at + 1) } else { name.to_string() })
            .var("zoom", format!("{:.0}%", self.zoom * 100.))
            .var("can_draw", self.save.is_some() && self.natural.is_some())
            .var("can_attach", self.attach.is_some())
            .var("drawing", self.draw.is_some());
        let theme = theme_color(cx);
        let scope = match &self.draw {
            Some(d) => scope
                .var("tool_draw", d.tool == Tool::Draw)
                .var("tool_arrow", d.tool == Tool::Arrow)
                .var("tool_text", d.tool == Tool::Text)
                .var("tool_erase", d.tool == Tool::Erase)
                .var("can_undo", !d.history.is_empty())
                .var("saving", d.saving)
                .var("failed", d.failed)
                .list(
                    "swatches",
                    std::iter::once((theme, "Theme color"))
                        .chain(image_draw::SWATCHES.into_iter().zip(["Red", "Amber", "Green", "White", "Black"]))
                        .map(|(c, label)| {
                            template::Scope::default()
                                .var("color", Hsla::from(rgb(c)))
                                .var("label", label)
                                .var("on", c == d.color && d.tool != Tool::Erase)
                        })
                        .collect(),
                ),
            None => scope,
        };
        let swatches: Vec<u32> = std::iter::once(theme).chain(image_draw::SWATCHES).collect();
        let scope = scope.slot("image", self.picture(window, cx));
        template::render(
            "dialog.chat_image",
            scope,
            &mut |name, item, f| match (name, f) {
                ("viewer", Framed::Box(d)) => d
                    .track_focus(&self.focus)
                    // While drawing, the dialog's Enter (Confirm, which a label's
                    // Enter falls through to) and Esc (Cancel) are the drawing's.
                    .capture_action(on_event(&me, |this: &mut Self, _: &Confirm, window, cx| {
                        if this.draw.is_some() {
                            cx.stop_propagation();
                            if this.draw.as_ref().is_some_and(|d| d.label.is_some()) {
                                this.finish_label(window, cx);
                            } else {
                                this.done(window, cx);
                            }
                        }
                    }))
                    .capture_action(on_event(&me, |this: &mut Self, _: &Cancel, _, cx| {
                        if let Some(d) = &mut this.draw {
                            cx.stop_propagation();
                            if d.label.take().is_none() {
                                this.draw = None;
                            }
                            cx.notify();
                        }
                    }))
                    // While drawing, first: Esc leaves the drawing, not the viewer.
                    .capture_key_down(on_event(&me, |this: &mut Self, e: &KeyDownEvent, window, cx| {
                        if this.draw.is_some() {
                            this.draw_key(e, window, cx);
                        }
                    }))
                    .on_key_down(on_event(&me, |this: &mut Self, e: &KeyDownEvent, window, cx| this.key(e, window, cx)))
                    // Beside the image and its buttons; not while drawing on it.
                    .on_mouse_down(
                        MouseButton::Left,
                        on_event(&me, |this: &mut Self, _: &MouseDownEvent, window, cx| {
                            if this.draw.is_none() {
                                window.close_dialog(cx);
                            }
                        }),
                    )
                    .into_any_element(),
                ("bar", Framed::Box(d)) => d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).into_any_element(),
                ("close", Framed::Button(b)) => b.on_click(|_, window, cx| window.close_dialog(cx)).into_any_element(),
                ("previous", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.step(-1, cx))).into_any_element()
                },
                ("next", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.step(1, cx))).into_any_element()
                },
                ("zoom_out", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.zoom_to(this.zoom / 1.5, None, window, cx)))
                    .into_any_element(),
                ("zoom_in", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.zoom_to(this.zoom * 1.5, None, window, cx)))
                    .into_any_element(),
                ("draw", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| this.start_drawing(cx))).into_any_element()
                },
                (name @ ("tool_draw" | "tool_arrow" | "tool_text" | "tool_erase"), Framed::Button(b)) => {
                    let tool = match name {
                        "tool_draw" => Tool::Draw,
                        "tool_arrow" => Tool::Arrow,
                        "tool_text" => Tool::Text,
                        _ => Tool::Erase,
                    };
                    b.on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, window, cx| this.set_tool(tool, window, cx)))
                        .into_any_element()
                },
                ("swatch", Framed::Box(d)) => {
                    let color = item.and_then(|i| swatches.get(i).copied()).unwrap_or(theme);
                    d.id(SharedString::from(format!("chat-image-swatch-{}", item.unwrap_or(0))))
                        .cursor_pointer()
                        .on_click(on_event(&me, move |this: &mut Self, _: &ClickEvent, _, cx| {
                            if let Some(d) = &mut this.draw {
                                d.color = color;
                                // A color is for drawing: erasing stops.
                                if d.tool == Tool::Erase {
                                    d.tool = Tool::Draw;
                                }
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                },
                ("draw_undo", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.undo();
                        cx.notify();
                    }))
                    .into_any_element(),
                ("draw_cancel", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, _, cx| {
                        this.draw = None;
                        cx.notify();
                    }))
                    .into_any_element(),
                ("draw_done", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.done(window, cx))).into_any_element()
                },
                ("add_to_chat", Framed::Button(b)) => b
                    .on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| {
                        if let Some(attach) = this.attach.clone() {
                            attach(this.images[this.at].clone(), window, cx);
                        }
                    }))
                    .into_any_element(),
                ("open_in_tab", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this: &mut Self, _: &ClickEvent, window, cx| this.open_in_tab(window, cx))).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{px, size};

    use super::{anchored, fit};

    #[test]
    fn an_image_fits_its_room_but_never_grows() {
        let room = size(px(800.), px(600.));
        assert_eq!(fit(size(px(1600.), px(600.)), room), 0.5);
        assert_eq!(fit(size(px(100.), px(1200.)), room), 0.5);
        assert_eq!(fit(size(px(10.), px(10.)), room), 1.);
    }

    #[test]
    fn zooming_keeps_the_spot_under_the_pointer() {
        // The box at its full size: 200 px in, scrolled by 100, is 300 px
        // into the image; twice as large that is 600, still at 200.
        assert_eq!(anchored(px(-100.), px(200.), px(0.), 2.), px(-400.));
        // The box's corner went 50 px out as it grew: the spot is 250 in.
        assert_eq!(anchored(px(0.), px(200.), px(-50.), 2.), px(-150.));
    }
}
