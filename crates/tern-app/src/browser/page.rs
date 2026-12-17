//! A page in the window: the native view WebKit or WebView2 draws a page
//! into, and the element that lays that view out where its tab draws.
//!
//! On macOS the view lies beneath the window's own drawing, so Tern's menus,
//! popovers and toasts draw over it: the element paints a hole
//! (`Window::paint_hole`, a patch of the vendored GPUI) where the page shows,
//! and a router above GPUI's view hands it the mouse ([`super::stacking`]).
//! On Windows it is a child window above the window's drawing.
//!
//! Ported from herdr-gpui (`browser/page.rs`), Apache-2.0.
use gpui_kit::{
    App, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId,
    MouseDownEvent, Pixels, Size, Style, Window, point, px,
};
use std::{cell::Cell, rc::Rc};

/// One tab's native page.
pub struct Page {
    view: wry::WebView,
    /// Read as the page lays out: a hidden page stays where it was moved
    /// out of the way.
    shown: Cell<bool>,
    /// The zoom factor the view last took.
    zoom: Cell<f64>,
    /// Where the page was before it was hidden, which it goes back to.
    #[cfg(target_os = "macos")]
    parked: Cell<Option<super::parking::Parked>>,
    /// Hands mouse events between the page and GPUI's view above it.
    #[cfg(target_os = "macos")]
    /// A new one when the page moves to another window ([`Page::rehost`]).
    router: std::cell::RefCell<objc2::rc::Retained<super::stacking::Router>>,
    /// The popup's UI delegate, which its view holds only weakly.
    #[cfg(target_os = "macos")]
    _delegate: Option<objc2::rc::Retained<super::popup::Closer>>,
}

impl Page {
    /// Takes over `view`, which wry built as a child of `window`, hidden
    /// until it is shown. On macOS it moves beneath the window's drawing.
    /// `pressed` runs as the mouse presses on the page (macOS).
    pub fn new(view: wry::WebView, window: &Window, pressed: Box<dyn Fn()>) -> super::Result<Self> {
        #[cfg(target_os = "macos")]
        let router = super::stacking::stack(&view, window, pressed)?;
        #[cfg(not(target_os = "macos"))]
        let _ = pressed;
        #[cfg(not(target_os = "macos"))]
        {
            let _ = window;
            let _ = view.set_bounds(wry::Rect::default());
        }
        let page = Self {
            #[cfg(target_os = "macos")]
            parked: Cell::new(None),
            view,
            shown: Cell::new(true),
            zoom: Cell::new(1.),
            #[cfg(target_os = "macos")]
            router: std::cell::RefCell::new(router),
            #[cfg(target_os = "macos")]
            _delegate: None,
        };
        page.hide();
        Ok(page)
    }

    /// A popup's page, which macOS built linked to its opener.
    #[cfg(target_os = "macos")]
    pub fn adopt(popup: super::popup::Popup, window: &Window, pressed: Box<dyn Fn()>) -> super::Result<Self> {
        let mtm = objc2::MainThreadMarker::new().ok_or("not on the main thread")?;
        let (view, delegate, place) = popup.into_parts(mtm);
        let router = super::stacking::stack(&view, window, pressed)?;
        Ok(Self {
            view,
            shown: Cell::new(false),
            zoom: Cell::new(1.),
            parked: Cell::new(Some(place)),
            router: std::cell::RefCell::new(router),
            _delegate: Some(delegate),
        })
    }

    /// Moves the page into `window`, the tab having moved there, keeping
    /// what it shows and its history. `pressed` as in [`Page::new`].
    pub fn rehost(&self, window: &Window, pressed: Box<dyn Fn()>) -> super::Result<()> {
        #[cfg(target_os = "macos")]
        {
            let router = super::stacking::stack(&self.view, window, pressed)?;
            let old = self.router.replace(router);
            old.remove();
            if self.shown.get() {
                self.router.borrow().set_shown(true);
            }
        }
        #[cfg(windows)]
        {
            let _ = pressed;
            use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
            let RawWindowHandle::Win32(handle) = handle.as_raw() else { return Err("the window has no HWND".into()) };
            wry::WebViewExtWindows::reparent(&self.view, handle.hwnd.get()).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Whether the page is loading, as WebKit tells; `None` where the
    /// platform reports every load's end itself (WebView2 finishes a failed
    /// load on its error page).
    pub fn is_loading(&self) -> Option<bool> {
        #[cfg(target_os = "macos")]
        // SAFETY: a property read on the page's live WKWebView, on the main
        // thread, where the page is only ever touched.
        #[allow(unsafe_code)]
        return Some(unsafe { wry::WebViewExtMacOS::webview(&self.view).isLoading() });
        #[cfg(not(target_os = "macos"))]
        None
    }

    pub fn raw(&self) -> &wry::WebView {
        &self.view
    }

    pub fn is_shown(&self) -> bool {
        self.shown.get()
    }

    /// Shows the page, back where it was.
    pub fn show(&self) {
        if self.shown.replace(true) {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(place) = self.parked.take() {
            super::parking::unpark(&self.view, place);
        }
        let _ = self.view.set_visible(true);
        #[cfg(target_os = "macos")]
        self.router.borrow().set_shown(true);
    }

    /// Hides the page, first taking the keyboard back from it: a hidden view
    /// would go on receiving keys. On macOS it also leaves the window's
    /// area, where a hidden view still takes drags ([`super::parking`]).
    pub fn hide(&self) {
        if !self.shown.replace(false) {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.router.borrow().release_keyboard();
            self.router.borrow().set_shown(false);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = self.view.focus_parent();
        let _ = self.view.set_visible(false);
        #[cfg(target_os = "macos")]
        self.parked.set(Some(super::parking::park(&self.view)));
    }

    /// Has the page report light, or dark, as its `prefers-color-scheme`,
    /// as Tern's theme is, whatever the system's appearance.
    pub fn set_light(&self, light: bool) {
        #[cfg(target_os = "macos")]
        {
            use objc2_app_kit::{NSAppearance, NSAppearanceCustomization};
            let name = if light {
                objc2_foundation::ns_string!("NSAppearanceNameAqua")
            } else {
                objc2_foundation::ns_string!("NSAppearanceNameDarkAqua")
            };
            let appearance = NSAppearance::appearanceNamed(name);
            wry::WebViewExtMacOS::webview(&self.view).setAppearance(appearance.as_deref());
        }
        #[cfg(windows)]
        {
            let theme = if light { wry::Theme::Light } else { wry::Theme::Dark };
            if let Err(error) = wry::WebViewExtWindows::set_theme(&self.view, theme) {
                log::debug!("Could not set a page's color scheme: {error}");
            }
        }
    }

    /// Draws the page at `factor`; only a change reaches the platform.
    pub fn zoom(&self, factor: f64) {
        if self.zoom.get() == factor {
            return;
        }
        match self.view.zoom(factor) {
            Ok(()) => self.zoom.set(factor),
            Err(error) => log::debug!("Browser zoom failed: {error}"),
        }
    }

    /// Moves keyboard input into the page.
    pub fn focus(&self) {
        #[cfg(target_os = "macos")]
        self.router.borrow().focus();
        #[cfg(not(target_os = "macos"))]
        let _ = self.view.focus();
    }

    /// Hands the keyboard back from the page to the window.
    pub fn blur(&self) {
        #[cfg(target_os = "macos")]
        self.router.borrow().blur();
        #[cfg(not(target_os = "macos"))]
        let _ = self.view.focus_parent();
    }

    /// Puts the page at `bounds`, in the window's points.
    fn place(&self, bounds: Bounds<Pixels>) {
        #[cfg(target_os = "macos")]
        self.router.borrow().place(bounds);
        #[cfg(not(target_os = "macos"))]
        let _ = self.view.set_bounds(wry::Rect {
            size: wry::dpi::Size::Logical(wry::dpi::LogicalSize::new(bounds.size.width.into(), bounds.size.height.into())),
            position: wry::dpi::Position::Logical(wry::dpi::LogicalPosition::new(bounds.origin.x.into(), bounds.origin.y.into())),
        });
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.hide();
        // wry takes the page's own view out of the window as it drops.
        #[cfg(target_os = "macos")]
        self.router.borrow().remove();
    }
}

/// The element a page lays out in: it fills its space, and the native view
/// follows wherever that is.
pub struct PageElement {
    page: Rc<Page>,
}

impl PageElement {
    pub fn new(page: Rc<Page>) -> Self {
        Self { page }
    }
}

impl IntoElement for PageElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for PageElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style { size: Size::full(), flex_shrink: 1., ..Default::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        if !self.page.shown.get() {
            return None;
        }
        // Whole device pixels, so the page's edges are sharp and meet the
        // window's drawing around them exactly.
        let bounds = snap(bounds, window.scale_factor());
        self.page.place(bounds);
        Some(window.insert_hitbox(bounds, HitboxBehavior::Normal))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(hitbox) = hitbox.take() else {
            return;
        };
        #[cfg(target_os = "macos")]
        window.paint_hole(hitbox.bounds);
        // A press elsewhere in the window takes the keyboard back.
        let page = self.page.clone();
        let area = hitbox.bounds;
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, _| {
            // Capture: a view that stops the press still takes the keyboard.
            if phase == DispatchPhase::Capture && !area.contains(&event.position) {
                page.blur();
            }
        });
        #[cfg(target_os = "macos")]
        super::stacking::Router::follow(&self.page.router.borrow(), hitbox, window);
    }
}

/// `bounds` with each edge on the nearest whole device pixel at `scale`.
pub fn snap(bounds: Bounds<Pixels>, scale: f32) -> Bounds<Pixels> {
    if !scale.is_finite() || scale <= 0. {
        return bounds;
    }
    let edge = |value: Pixels| px((f32::from(value) * scale).round() / scale);
    Bounds::from_corners(point(edge(bounds.left()), edge(bounds.top())), point(edge(bounds.right()), edge(bounds.bottom())))
}
