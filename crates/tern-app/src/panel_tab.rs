//! A side panel as a tab of the editor (the right panel's expand button): the
//! workspace draws the panel itself; this is the tab it is, and its focus.

use gpui_kit::*;

/// The panels that can be one.
const PANELS: [&str; 6] = ["explorer", "changes", "scratches", "shells", "services", "agents"];

/// Panel `part` by the name the code knows it by; none when it can't be a tab.
pub fn named(part: &str) -> Option<&'static str> {
    PANELS.into_iter().find(|p| *p == part)
}

pub struct PanelTab {
    focus: FocusHandle,
}

impl PanelTab {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle() }
    }
}

impl Focusable for PanelTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
