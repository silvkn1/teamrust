use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::quick_replies::{self, QuickReply, QuickReplyError};
use crate::theme;
use crate::views::settings_rows::{caption, control_row, stacked_field, text_button};

const TEXT_MIN_ROWS: usize = 3;
const TEXT_MAX_ROWS: usize = 8;

pub struct QuickRepliesForm {
    app: Entity<AppState>,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    /// `None` while no form is open, `Some(None)` for a new reply.
    editing: Option<Option<usize>>,
    error: Option<QuickReplyError>,
}

impl QuickRepliesForm {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        // The warning below follows the typed name.
        cx.observe(&name, |_, _, cx| cx.notify()).detach();
        QuickRepliesForm {
            app,
            name,
            text: cx
                .new(|cx| TextareaState::new(window, cx).auto_grow(TEXT_MIN_ROWS, TEXT_MAX_ROWS)),
            editing: None,
            error: None,
        }
    }

    fn replies(&self, cx: &App) -> Vec<QuickReply> {
        quick_replies::load(&self.app.read(cx).store)
    }

    fn open(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let reply = index.and_then(|index| self.replies(cx).into_iter().nth(index));
        let (name, text) = reply
            .map(|reply| (reply.name, reply.text))
            .unwrap_or_default();
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.text
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.editing = Some(index);
        self.error = None;
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.editing else {
            return;
        };
        let name = self.name.read(cx).value().to_string();
        let text = self.text.read(cx).value().to_string();
        let mut replies = self.replies(cx);
        match quick_replies::put(&mut replies, index, &name, &text) {
            Ok(()) => {
                quick_replies::save(&self.app.read(cx).store, &replies);
                self.editing = None;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut replies = self.replies(cx);
        if index < replies.len() {
            replies.remove(index);
            quick_replies::save(&self.app.read(cx).store, &replies);
        }
        // The open form may point at another row now.
        self.editing = None;
        cx.notify();
    }
}

impl Render for QuickRepliesForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self
            .replies(cx)
            .into_iter()
            .enumerate()
            .map(|(index, reply)| {
                let first_line = reply.text.lines().next().unwrap_or_default().to_owned();
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(control_row(
                        format!("/{}", reply.name),
                        first_line,
                        div(),
                    )))
                    .child(
                        text_button(
                            ElementId::Name(format!("settings-quick-reply-edit-{index}").into()),
                            tr("settings.chats.quick_reply_edit"),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.open(Some(index), window, cx),
                        )),
                    )
                    .child(
                        text_button(
                            ElementId::Name(format!("settings-quick-reply-delete-{index}").into()),
                            tr("common.delete"),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.remove(index, cx))),
                    )
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .child(caption(tr("settings.chats.quick_replies")))
            .children(rows)
            .map(|panel| {
                if self.editing.is_none() {
                    return panel.child(control_row(
                        tr("settings.chats.quick_reply_add"),
                        tr("settings.chats.quick_replies_detail"),
                        text_button(
                            "settings-quick-reply-add",
                            tr("settings.chats.quick_reply_new"),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.open(None, window, cx))),
                    ));
                }
                panel
                    .child(stacked_field(
                        tr("settings.chats.quick_reply_name"),
                        "",
                        Input::new(&self.name),
                    ))
                    .when(
                        quick_replies::is_built_in(&self.name.read(cx).value()),
                        |panel| {
                            panel.child(
                                div()
                                    .px(px(12.))
                                    .text_size(theme::text_small())
                                    .text_color(theme::red())
                                    .child(tr("settings.chats.quick_reply_builtin")),
                            )
                        },
                    )
                    .child(stacked_field(
                        tr("settings.chats.quick_reply_text"),
                        "",
                        Textarea::new(&self.text),
                    ))
                    .when_some(self.error, |panel, error| {
                        panel.child(
                            div()
                                .px(px(12.))
                                .text_size(theme::text_small())
                                .text_color(theme::red())
                                .child(error.message()),
                        )
                    })
                    .child(control_row(
                        "",
                        "",
                        h_flex()
                            .gap_2()
                            .child(
                                text_button("settings-quick-reply-save", tr("common.save"))
                                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                            )
                            .child(
                                text_button("settings-quick-reply-cancel", tr("common.cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.editing = None;
                                        cx.notify();
                                    })),
                            ),
                    ))
            })
    }
}
