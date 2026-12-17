//! How large a chat's text is (`agents.chat_font_size`): set in Settings ▸
//! Appearance, or with ⌘+ ⌘− ⌘0 in a chat, as in Orca.
//!
//! A chat's sizes are in rems, so it is drawn with a rem of its own
//! ([`Rem`]): the conversation and the message box at the size picked, the
//! buttons and cards around them within a narrower range, as Orca does.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::settings::{self, AgentsConfig};
use crate::style;

/// The smallest and the largest text a chat can have, in pixels.
pub const TEXT_SIZES: (f32, f32) = (12., 28.);
/// The largest its buttons and labels grow to.
const MAX_UI_SIZE: f32 = 20.;

actions!(chat, [LargerChatText, SmallerChatText, ResetChatText]);

pub fn init(cx: &mut App) {
    use crate::platform::bind;
    let chat = Some("ChatView");
    cx.bind_keys([
        bind("cmd-=", LargerChatText, chat),
        bind("cmd-+", LargerChatText, chat),
        bind("cmd--", SmallerChatText, chat),
        bind("cmd-0", ResetChatText, chat),
    ]);
    cx.on_action(|_: &LargerChatText, cx| step(Step::Larger, cx));
    cx.on_action(|_: &SmallerChatText, cx| step(Step::Smaller, cx));
    cx.on_action(|_: &ResetChatText, cx| step(Step::Reset, cx));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Larger,
    Smaller,
    Reset,
}

/// The size a chat's text has when none is picked: the theme's.
pub fn default_size(cx: &App) -> f32 {
    f32::from(style::el("chat.reply", cx).px("font_size"))
}

/// The size of a chat's text, in pixels.
fn size(cx: &App) -> f32 {
    cx.try_global::<AgentsConfig>().and_then(|a| a.chat_font_size).unwrap_or_else(|| default_size(cx))
}

/// The size to save after `step` from `size`; none is the default.
fn stepped(size: f32, default: f32, step: Step) -> Option<f32> {
    let by = match step {
        Step::Larger => 1.,
        Step::Smaller => -1.,
        Step::Reset => return None,
    };
    let next = (size.round() + by).clamp(TEXT_SIZES.0, TEXT_SIZES.1);
    (next != default.round()).then_some(next)
}

fn step(step: Step, cx: &mut App) {
    let next = stepped(size(cx), default_size(cx), step);
    if next != cx.try_global::<AgentsConfig>().and_then(|a| a.chat_font_size) {
        settings::set_value(&["agents", "chat_font_size"], next.map(|n| (n as u32).into()), cx);
    }
}

/// What 1rem is in a chat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scale {
    /// For the conversation and the message being written.
    pub text: Pixels,
    /// For the buttons, labels and cards around them.
    pub ui: Pixels,
}

pub fn scale(cx: &App) -> Scale {
    scaled(cx.theme().font_size, size(cx), default_size(cx))
}

/// The rems of a chat whose text is `size`, where a `rem` makes it `default`.
fn scaled(rem: Pixels, size: f32, default: f32) -> Scale {
    let ui = size.min(MAX_UI_SIZE.max(default));
    Scale { text: rem * (size / default), ui: rem * (ui / default) }
}

/// `child`, with a 1rem of its own.
pub struct Rem {
    rem: Pixels,
    child: AnyElement,
}

pub fn with_rem(rem: Pixels, child: impl IntoElement) -> Rem {
    Rem { rem, child: child.into_any_element() }
}

impl IntoElement for Rem {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Rem {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.with_rem_size(Some(self.rem), |window| self.child.request_layout(window, cx)), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_rem_size(Some(self.rem), |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_rem_size(Some(self.rem), |window| self.child.paint(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::px;

    use super::{Scale, Step, scaled, stepped};

    #[test]
    fn a_step_moves_the_text_by_a_pixel_and_the_default_saves_nothing() {
        assert_eq!(stepped(14., 14., Step::Larger), Some(15.));
        assert_eq!(stepped(15., 14., Step::Smaller), None);
        assert_eq!(stepped(20., 14., Step::Reset), None);
        // A theme's size that is no whole number.
        assert_eq!(stepped(12.25, 12.25, Step::Larger), Some(13.));
        assert_eq!(stepped(13., 12.25, Step::Smaller), None);
    }

    #[test]
    fn a_step_stays_within_the_sizes() {
        assert_eq!(stepped(28., 14., Step::Larger), Some(28.));
        assert_eq!(stepped(12., 14., Step::Smaller), Some(12.));
    }

    #[test]
    fn the_buttons_grow_less_than_the_text() {
        assert_eq!(scaled(px(16.), 14., 14.), Scale { text: px(16.), ui: px(16.) });
        assert_eq!(scaled(px(16.), 28., 14.), Scale { text: px(32.), ui: px(16. * (20. / 14.)) });
        assert_eq!(scaled(px(14.), 12., 12.), Scale { text: px(14.), ui: px(14.) });
        // A theme with larger text than that keeps its own.
        assert_eq!(scaled(px(16.), 24., 24.), Scale { text: px(16.), ui: px(16.) });
    }
}
