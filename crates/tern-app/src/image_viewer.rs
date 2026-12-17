//! Images of a chat shown large over the window (template
//! `dialog.chat_image`), as T3 Code's: a click zooms in where it fell or
//! back to fit, a pinch or Ctrl/⌘ with the wheel zooms about the pointer,
//! dragging or the wheel moves a zoomed one; the arrow keys step through the
//! others, `+` `-` `0` zoom, Esc or a click beside it closes.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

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
}

/// Show image `at` of `images` over the window; `open` is its Open in Tab.
pub fn show(images: Rc<Vec<Shown>>, at: usize, open: OpenFile, window: &mut Window, cx: &mut App) {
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
            .slot("image", self.picture(window, cx));
        template::render(
            "dialog.chat_image",
            scope,
            &mut |name, _, f| match (name, f) {
                ("viewer", Framed::Box(d)) => d
                    .track_focus(&self.focus)
                    .on_key_down(on_event(&me, |this: &mut Self, e: &KeyDownEvent, window, cx| this.key(e, window, cx)))
                    // Beside the image and its buttons.
                    .on_mouse_down(MouseButton::Left, |_, window, cx| window.close_dialog(cx))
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
