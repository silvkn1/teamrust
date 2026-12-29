//! What lies behind the chat's timeline: one gradient, or the user's photo under a veil.

use app_widgets::chat_look::{self, ChatBackground};
use gpui_kit::*;

use crate::theme;

pub const CHAT_BACKGROUND_TAG: &str = "chat-background";
/// How much of the surface color lies over a photo, for the text outside bubbles.
const VEIL: f32 = 0.65;

/// `None` in a channel's posts, on the recap and Shared tabs, and with no background chosen.
pub fn chat_background(in_feed: bool, other_tab: bool, cx: &App) -> Option<Div> {
    if in_feed || other_tab {
        return None;
    }
    let background = chat_look::current(cx).background;
    let layer = div()
        .debug_selector(|| CHAT_BACKGROUND_TAG.into())
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0();
    if background == ChatBackground::Photo {
        let photo = chat_look::photo(cx)?;
        return Some(
            layer
                .child(
                    img(ImageSource::Render(photo))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .bg(theme::surface().opacity(VEIL)),
                ),
        );
    }
    let (top, bottom) = background.gradient(theme::palette().shade.is_dark())?;
    Some(layer.bg(linear_gradient(
        180.,
        linear_color_stop(theme::color(top), 0.),
        linear_color_stop(theme::color(bottom), 1.),
    )))
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use gpui_kit::TestAppContext;
    use store::Store;

    use super::*;

    #[gpui_kit::test]
    fn a_background_is_drawn_behind_chats_only(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            assert!(chat_background(false, false, cx).is_none());
            chat_look::install(&store, None, cx);
            assert!(chat_background(false, false, cx).is_none());
            chat_look::set_background(ChatBackground::Forest, &store, cx);
            assert!(chat_background(false, false, cx).is_some());
            assert!(chat_background(true, false, cx).is_none(), "a channel feed");
            assert!(chat_background(false, true, cx).is_none(), "another tab");
        });
    }
}
