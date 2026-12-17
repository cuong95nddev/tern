//! Building a page's native view, and the queue its handlers report on.
//!
//! wry runs a page's handlers on the platform's callbacks, so they only
//! queue what they saw ([`PageEvent`]) for the tab to apply. The view is
//! built outside the App's borrow: on Windows wry's build waits for
//! WebView2 in a nested message pump, which runs GPUI's frames, and those
//! borrow the App (herdr-gpui `browser/building.rs`). A foreground task
//! between GPUI's updates holds no borrow.
#![allow(unsafe_code)]

use super::{Result, navigable};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use wry::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};

/// Enough for a burst of title and load reports between two updates; later
/// ones are dropped rather than queued without bound.
const EVENT_CAPACITY: usize = 64;

/// What a page reported.
pub enum PageEvent {
    Title(String),
    /// A load started, at this address.
    Started(String),
    /// A load finished, at this address.
    Finished(String),
    /// The page asked for a new window, which becomes a new, unrelated tab.
    /// macOS asks for this only when it cannot build the popup itself.
    NewWindow(String),
    /// The page opened a popup, already built and linked to it, which
    /// becomes a new tab with the popup's own reports. Only macOS builds
    /// them.
    #[cfg(target_os = "macos")]
    Opened(String, super::popup::Popup, Inbox),
    /// The mouse pressed on the page, which Tern's own views never see.
    #[cfg(target_os = "macos")]
    Pressed,
}

/// Where a page's handlers send what it reports.
#[derive(Clone)]
pub struct Outbox {
    sender: flume::Sender<PageEvent>,
    /// The page's script closed it (a popup's `window.close()`). Kept apart
    /// from the queue, so a full queue cannot drop it. Only macOS builds
    /// popups.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    closed: Arc<AtomicBool>,
}

/// What a tab reads its page's reports from.
#[derive(Clone)]
pub struct Inbox {
    pub events: flume::Receiver<PageEvent>,
    closed: Arc<AtomicBool>,
    /// The page's own end, for what Tern reports for it ([`Self::on_press`]).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    outbox: Outbox,
}

impl Inbox {
    /// Whether the page's script closed it.
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// What the page's router runs as the mouse presses on it.
    #[cfg(target_os = "macos")]
    pub fn on_press(&self) -> Box<dyn Fn()> {
        let outbox = self.outbox.clone();
        Box::new(move || outbox.report(PageEvent::Pressed))
    }
}

/// A page's queue: its handlers' end and its tab's.
pub fn queue() -> (Outbox, Inbox) {
    let (sender, events) = flume::bounded(EVENT_CAPACITY);
    let closed = Arc::new(AtomicBool::new(false));
    let outbox = Outbox { sender, closed: closed.clone() };
    (outbox.clone(), Inbox { events, closed, outbox })
}

impl Outbox {
    fn report(&self, event: PageEvent) {
        if self.sender.try_send(event).is_err() {
            log::debug!("Dropped a browser event");
        }
    }

    /// Wakes the tab, which also reads [`Inbox::closed`]. A full queue
    /// drops the wake, but then the tab reads the events queued, and
    /// `closed` after each.
    #[cfg(target_os = "macos")]
    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.report(PageEvent::Title(String::new()));
    }
}

/// The handlers every page has, its own or a popup's.
fn with_handlers<'a>(builder: wry::WebViewBuilder<'a>, outbox: &Outbox) -> wry::WebViewBuilder<'a> {
    let (title, load, popup) = (outbox.clone(), outbox.clone(), outbox.clone());
    builder
        .with_devtools(true)
        .with_navigation_handler(|url| navigable(&url))
        .with_new_window_req_handler(move |url, features| new_window(url, features, &popup))
        // Nothing a page offers is saved to disk.
        .with_download_started_handler(|_, _| false)
        .with_document_title_changed_handler(move |text| title.report(PageEvent::Title(text)))
        .with_on_page_load_handler(move |event, url| {
            load.report(match event {
                wry::PageLoadEvent::Started => PageEvent::Started(url),
                wry::PageLoadEvent::Finished => PageEvent::Finished(url),
            })
        })
}

/// Answers a page's request for a new window. On macOS the popup is built
/// now, linked to its opener; elsewhere, or when that fails, the address
/// opens in a new, unrelated tab.
fn new_window(url: String, features: wry::NewWindowFeatures, outbox: &Outbox) -> wry::NewWindowResponse {
    if !super::is_web(&url) {
        return wry::NewWindowResponse::Deny;
    }
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        let (popup_outbox, inbox) = queue();
        let builder = with_handlers(wry::WebViewBuilder::new(), &popup_outbox);
        let closer = popup_outbox.clone();
        match super::popup::build(builder, features.opener, move || closer.close(), mtm) {
            Ok(popup) => {
                let webview = popup.webview(mtm);
                // A popup the tab never hears of would stay hidden.
                return match outbox.sender.try_send(PageEvent::Opened(url, popup, inbox)) {
                    Ok(()) => wry::NewWindowResponse::Create { webview },
                    Err(_) => wry::NewWindowResponse::Deny,
                };
            },
            Err(error) => log::debug!("Cannot build a popup: {error}"),
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = features;
    outbox.report(PageEvent::NewWindow(url));
    wry::NewWindowResponse::Deny
}

/// A window's native handle, read while the window is known to be open, as
/// the parent wry builds a child of. A GPUI window's handle borrows the
/// window, which an awaiting task cannot hold.
pub struct Parent(RawWindowHandle);

impl Parent {
    pub fn of(window: &gpui_kit::Window) -> Result<Self> {
        // Window has an inherent `window_handle` of its own.
        let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
        Ok(Self(handle.as_raw()))
    }
}

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        // SAFETY: read from the open window in the same foreground task
        // that builds the page, with no await between: the window is still
        // open, and on Windows an HWND is checked on every use.
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

/// Builds a page loading `url` as a child of `parent`, reporting to
/// `outbox`. Call it outside the App's borrow.
pub fn build(url: &str, parent: &Parent, outbox: &Outbox) -> Result<wry::WebView> {
    let view = with_handlers(wry::WebViewBuilder::new(), outbox)
        .with_url(url)
        .with_visible(false)
        .build_as_child(parent)
        .map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    super::page_keys::install();
    Ok(view)
}
