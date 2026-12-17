//! A browser tab: the chrome row (back, forward, reload, the address field,
//! open in the system browser), drawn by the `browser` template, over the
//! page's native view.

use super::*;
#[cfg(any(target_os = "macos", windows))]
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
#[cfg(any(target_os = "macos", windows))]
use std::rc::Rc;

use crate::template::{self, Framed, on_event};

/// What the page's router runs as the mouse presses on it.
#[cfg(any(target_os = "macos", windows))]
fn on_press(inbox: &super::build::Inbox) -> Box<dyn Fn()> {
    #[cfg(target_os = "macos")]
    return inbox.on_press();
    #[cfg(not(target_os = "macos"))]
    {
        let _ = inbox;
        Box::new(|| {})
    }
}

/// The zoom steps, as Safari's.
const ZOOMS: &[f64] = &[0.5, 0.75, 0.85, 1., 1.15, 1.25, 1.5, 1.75, 2., 2.5, 3.];

/// What a browser tab asks of its workspace.
pub enum BrowserEvent {
    /// Its title or address changed: the tab bar redraws.
    Changed,
    /// The page asked for `.0` in a new window: a new tab.
    #[cfg(any(target_os = "macos", windows))]
    OpenTab(String),
    /// The page opened a popup, linked to it: a new tab that takes it.
    #[cfg(target_os = "macos")]
    Popup(Rc<std::cell::RefCell<Option<(String, super::popup::Popup, super::build::Inbox)>>>),
    /// The mouse pressed on the page: its pane and tab take Tern's focus.
    #[cfg(target_os = "macos")]
    Pressed,
    /// The page's script closed it.
    #[cfg(any(target_os = "macos", windows))]
    Close,
}

pub struct BrowserView {
    #[cfg(any(target_os = "macos", windows))]
    page: Option<Rc<super::page::Page>>,
    /// The address shown: the page's, or the one asked for until it loads.
    url: String,
    title: String,
    loading: bool,
    /// Loads started, so a check for a load that failed is about the load
    /// it was started for.
    #[cfg(any(target_os = "macos", windows))]
    loads: u64,
    /// The page could not be made, or its address not reached: shown in
    /// its place, with Retry.
    error: Option<String>,
    /// The page's reports, kept to move the page to another window.
    #[cfg(any(target_os = "macos", windows))]
    inbox: Option<super::build::Inbox>,
    /// Whether the workspace shows this tab.
    shown: bool,
    zoom: usize,
    /// The page reports light or dark as Tern's theme is.
    #[cfg(any(target_os = "macos", windows))]
    light: Option<bool>,
    address: Entity<InputState>,
    focus: FocusHandle,
    _tasks: Vec<Task<()>>,
    /// The check on the load last started ([`Self::watch_load`]).
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<BrowserEvent> for BrowserView {}

impl Focusable for BrowserView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BrowserView {
    /// A tab loading `url`. Its page is built just after, outside the
    /// App's borrow ([`super::build`]).
    pub fn new(url: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(url, window, cx);
        this.build(window, cx);
        this
    }

    /// Builds the page, loading the tab's address.
    fn build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        #[cfg(any(target_os = "macos", windows))]
        {
            let (outbox, inbox) = super::build::queue();
            let url = self.url.clone();
            let task = cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(parent)) = cx.update(|window, _| super::build::Parent::of(window)) else {
                    return;
                };
                // No await between reading the parent and building, so the
                // window is still open.
                let built = super::build::build(&url, &parent, &outbox);
                let _ =
                    this.update_in(cx, |this, window, cx| match built.and_then(|v| super::page::Page::new(v, window, on_press(&inbox))) {
                        Ok(page) => this.take_page(Rc::new(page), inbox, window, cx),
                        Err(error) => {
                            log::warn!("Cannot create a browser page: {error}");
                            this.error = Some(format!("Cannot open the page: {error}"));
                            this.loading = false;
                            cx.notify();
                        },
                    });
            });
            self._tasks.push(task);
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = (window, cx);
    }

    /// The tab `old` (made in another window), in this window, with its
    /// page: what it shows and its history stay.
    pub fn moved(old: &Entity<Self>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (url, title, zoom, loading) = {
            let o = old.read(cx);
            (o.url.clone(), o.title.clone(), o.zoom, o.loading)
        };
        let mut this = Self::empty(url, window, cx);
        (this.title, this.zoom, this.loading) = (title, zoom, loading);
        #[cfg(any(target_os = "macos", windows))]
        {
            let taken = old.update(cx, |o, _| Some((o.page.take()?, o.inbox.take()?)));
            match taken {
                Some((page, inbox)) => match page.rehost(window, on_press(&inbox)) {
                    Ok(()) => this.take_page(page, inbox, window, cx),
                    Err(error) => {
                        log::warn!("Cannot move a browser page: {error}");
                        this.build(window, cx);
                    },
                },
                None => this.build(window, cx),
            }
        }
        this
    }

    /// A tab for a popup the page `url` opened, already built.
    #[cfg(target_os = "macos")]
    pub fn adopt(url: String, popup: super::popup::Popup, inbox: super::build::Inbox, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(url, window, cx);
        match super::page::Page::adopt(popup, window, inbox.on_press()) {
            Ok(page) => this.take_page(Rc::new(page), inbox, window, cx),
            Err(error) => this.error = Some(format!("Cannot open the page: {error}")),
        }
        this
    }

    fn empty(url: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Search or enter address");
            if url != super::BLANK {
                s.set_value(url.clone(), window, cx);
            }
            s
        });
        let sub = cx.subscribe_in(&address, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let typed = this.address.read(cx).value().to_string();
                if let Some(url) = super::address(&typed) {
                    this.load(url, window, cx);
                }
            }
        });
        let focus = cx.focus_handle();
        // The tab taking focus hands the keyboard to its page; focus leaving
        // it (the address field, another tab, a palette) takes it back.
        let on_focus = cx.on_focus(&focus, window, |this, _, _| this.focus_page());
        let on_blur = cx.on_focus_out(&focus, window, |this, _, _, _| this.blur_page());
        Self {
            #[cfg(any(target_os = "macos", windows))]
            page: None,
            url,
            title: String::new(),
            loading: false,
            #[cfg(any(target_os = "macos", windows))]
            loads: 0,
            error: None,
            #[cfg(any(target_os = "macos", windows))]
            inbox: None,
            shown: false,
            zoom: ZOOMS.iter().position(|z| *z == 1.).unwrap_or_default(),
            #[cfg(any(target_os = "macos", windows))]
            light: None,
            address,
            focus,
            _tasks: Vec::new(),
            _watch: None,
            _subs: vec![sub, on_focus, on_blur],
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    fn take_page(&mut self, page: Rc<super::page::Page>, inbox: super::build::Inbox, window: &mut Window, cx: &mut Context<Self>) {
        page.zoom(ZOOMS[self.zoom]);
        self.page = Some(page);
        self.light = None;
        self.sync_page(cx);
        self.inbox = Some(inbox.clone());
        // A load that fails reports nothing, not even its start.
        if self.loading {
            self.watch_load(window, cx);
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = inbox.events.recv_async().await {
                let closed = inbox.closed();
                let gone = this.update_in(cx, |this, window, cx| {
                    this.apply(event, window, cx);
                    if closed {
                        cx.emit(BrowserEvent::Close);
                    }
                });
                if gone.is_err() || closed {
                    break;
                }
            }
        });
        self._tasks.push(task);
        if self.focus.is_focused(window) {
            self.focus_page();
        }
        cx.notify();
    }

    #[cfg(any(target_os = "macos", windows))]
    fn apply(&mut self, event: super::build::PageEvent, window: &mut Window, cx: &mut Context<Self>) {
        use super::build::PageEvent;
        match event {
            PageEvent::Title(title) => {
                if !title.is_empty() {
                    self.title = title;
                    cx.emit(BrowserEvent::Changed);
                }
            },
            PageEvent::Started(url) => {
                self.loading = true;
                self.error = None;
                self.sync_page(cx);
                self.set_url(url, window, cx);
                self.watch_load(window, cx);
            },
            PageEvent::Finished(url) => {
                self.loading = false;
                self.set_url(url, window, cx);
            },
            PageEvent::NewWindow(url) => cx.emit(BrowserEvent::OpenTab(url)),
            #[cfg(target_os = "macos")]
            PageEvent::Pressed => {
                if !self.focus.is_focused(window) {
                    cx.emit(BrowserEvent::Pressed);
                }
            },
            #[cfg(target_os = "macos")]
            PageEvent::Opened(url, popup, inbox) => {
                cx.emit(BrowserEvent::Popup(Rc::new(std::cell::RefCell::new(Some((url, popup, inbox))))))
            },
        }
        cx.notify();
    }

    /// Watches the load just started: WebKit reports no failed load, but
    /// stops loading without finishing it. Then the address could not be
    /// reached (a dev server not up yet), shown with Retry.
    #[cfg(any(target_os = "macos", windows))]
    fn watch_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loads += 1;
        let load = self.loads;
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut idle = 0;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
                let Ok(still) = this.update(cx, |this, cx| {
                    if this.loads != load || !this.loading {
                        return false;
                    }
                    match this.page.as_ref().and_then(|p| p.is_loading()) {
                        None => false,
                        Some(true) => {
                            idle = 0;
                            true
                        },
                        // Twice, so a moment between redirects is not taken
                        // for an end.
                        Some(false) if idle == 0 => {
                            idle = 1;
                            true
                        },
                        // The blank page has nothing to reach.
                        Some(false) if this.url == super::BLANK => {
                            this.loading = false;
                            this.sync_page(cx);
                            cx.notify();
                            false
                        },
                        Some(false) => {
                            this.loading = false;
                            this.error = Some(format!("Cannot reach {}", this.url));
                            this.sync_page(cx);
                            cx.notify();
                            false
                        },
                    }
                }) else {
                    return;
                };
                if !still {
                    return;
                }
            }
        });
        self._watch = Some(task);
    }

    /// Shows `url` as the page's address; the field keeps what is typed in
    /// it while it has focus.
    #[cfg(any(target_os = "macos", windows))]
    fn set_url(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if url.is_empty() || url == self.url {
            return;
        }
        self.url = url;
        if !self.address.read(cx).focus_handle(cx).is_focused(window) {
            let url = if self.url == super::BLANK { String::new() } else { self.url.clone() };
            self.address.update(cx, |s, cx| s.set_value(url, window, cx));
        }
        cx.emit(BrowserEvent::Changed);
    }

    /// The page's address.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The tab's title: the page's, or its host while it has none.
    pub fn title(&self) -> SharedString {
        if !self.title.is_empty() {
            return self.title.clone().into();
        }
        if self.url == super::BLANK {
            return "New Tab".into();
        }
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, r)| r);
        rest.split(['/', '?', '#']).next().unwrap_or(rest).to_owned().into()
    }

    /// Loads `url`, a web address, in the page.
    pub fn load(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if !super::navigable(&url) {
            return;
        }
        self.address.update(cx, |s, cx| s.set_value(url.clone(), window, cx));
        self.url = url;
        self.go(window, cx);
    }

    /// Loads the tab's address, building the page first when it could not
    /// be made before.
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        #[cfg(any(target_os = "macos", windows))]
        match &self.page {
            Some(page) => {
                if let Err(error) = page.raw().load_url(&self.url) {
                    log::debug!("Browser navigation failed: {error}");
                }
                self.sync_page(cx);
                self.watch_load(window, cx);
                window.focus(&self.focus, cx);
                self.focus_page();
            },
            None => self.build(window, cx),
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        self.build(window, cx);
        cx.emit(BrowserEvent::Changed);
        cx.notify();
    }

    /// Retry: the address again, after it could not be reached.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(window, cx);
    }

    /// Shows or hides the page, as the workspace shows the tab. Called as
    /// the workspace draws.
    pub fn set_shown(&mut self, shown: bool, cx: &App) {
        self.shown = shown;
        self.sync_page(cx);
    }

    /// Shows the page while the tab shows without an error in its place,
    /// else hides it: a page not laid out must not take clicks.
    fn sync_page(&mut self, cx: &App) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            if self.shown && self.error.is_none() {
                page.show();
                let light = !cx.theme().mode.is_dark();
                if self.light != Some(light) {
                    self.light = Some(light);
                    page.set_light(light);
                }
            } else {
                page.hide();
            }
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = cx;
    }

    fn blur_page(&self) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            page.blur();
        }
    }

    fn focus_page(&self) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = self.page.as_ref().filter(|p| p.is_shown()) {
            page.focus();
        }
    }

    fn script(&self, script: &str) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page
            && let Err(error) = page.raw().evaluate_script(script)
        {
            log::debug!("Browser script failed: {error}");
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = script;
    }

    fn back(&mut self, _: &Back, _: &mut Window, _: &mut Context<Self>) {
        self.script("history.back()");
    }

    fn forward(&mut self, _: &Forward, _: &mut Window, _: &mut Context<Self>) {
        self.script("history.forward()");
    }

    fn reload(&mut self, _: &Reload, window: &mut Window, cx: &mut Context<Self>) {
        if self.error.is_some() {
            self.retry(window, cx);
            return;
        }
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            if self.loading {
                self.script("window.stop()");
                self.loading = false;
            } else if let Err(error) = page.raw().reload() {
                log::debug!("Browser reload failed: {error}");
            }
        }
        cx.notify();
    }

    fn inspector(&mut self, _: &Inspector, _: &mut Window, _: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            page.raw().open_devtools();
        }
    }

    /// The keys go to the address field, to type where to go.
    pub fn type_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_address(&FocusAddress, window, cx);
    }

    fn focus_address(&mut self, _: &FocusAddress, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            page.blur();
        }
        self.address.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    fn set_zoom(&mut self, zoom: usize, cx: &mut Context<Self>) {
        self.zoom = zoom.min(ZOOMS.len() - 1);
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            page.zoom(ZOOMS[self.zoom]);
        }
        cx.notify();
    }

    fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom + 1, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom.saturating_sub(1), cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(ZOOMS.iter().position(|z| *z == 1.).unwrap_or_default(), cx);
    }

    /// The page's element, or nothing while it is built or failed.
    fn page_element(&self) -> Option<AnyElement> {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(page) = &self.page {
            return Some(super::page::PageElement::new(page.clone()).into_any_element());
        }
        None
    }
}

impl Render for BrowserView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let message = match (&self.error, SUPPORTED) {
            (_, false) => "Browser tabs need macOS or Windows".to_owned(),
            (Some(e), _) => e.clone(),
            (None, _) => String::new(),
        };
        let zoom = ZOOMS[self.zoom];
        let mut scope = template::Scope::new("browser")
            .var("loading", self.loading)
            .var("message", message)
            .var("can_retry", SUPPORTED && self.error.is_some())
            .var("url", self.url.clone())
            .var("zoomed", zoom != 1.)
            .var("zoom_text", format!("{}%", (zoom * 100.).round()))
            .slot("address", Input::new(&self.address).small().cleanable(false));
        if let Some(page) = self.page_element() {
            scope = scope.slot("page", page);
        }
        let focus = &self.focus;
        template::render(
            "browser",
            scope,
            &mut |name, _, f| match (name, f) {
                ("browser", Framed::Box(d)) => d
                    .track_focus(focus)
                    .key_context("Browser")
                    .on_action(cx.listener(Self::back))
                    .on_action(cx.listener(Self::forward))
                    .on_action(cx.listener(Self::reload))
                    .on_action(cx.listener(Self::inspector))
                    .on_action(cx.listener(Self::focus_address))
                    .on_action(cx.listener(Self::zoom_in))
                    .on_action(cx.listener(Self::zoom_out))
                    .on_action(cx.listener(Self::zoom_reset))
                    .into_any_element(),
                ("back", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.back(&Back, w, cx))).into_any_element()
                },
                ("forward", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.forward(&Forward, w, cx))).into_any_element()
                },
                ("reload", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.reload(&Reload, w, cx))).into_any_element()
                },
                ("retry", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.retry(w, cx))).into_any_element()
                },
                ("zoom_reset", Framed::Button(b)) => {
                    b.on_click(on_event(&me, |this, _: &ClickEvent, w, cx| this.zoom_reset(&ZoomReset, w, cx))).into_any_element()
                },
                ("external", Framed::Button(b)) => {
                    let url = self.url.clone();
                    b.on_click(move |_, _, cx| cx.open_url(&url)).into_any_element()
                },
                (_, f) => f.into_any_element(),
            },
            cx,
        )
    }
}
