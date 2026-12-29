use super::*;

use super::super::composer::{EditPreview, Outgoing, ReplyPreview};
use crate::app_state::Selection;
use crate::notice::short_error;
use crate::outbox::{
    Delivered, deliver, deliver_personal, new_outbox_id, outbox_record, outgoing_of,
    refresh_personal_conversation,
};
use crate::pending_rows::pending_row;
use crate::rows::{Delivery, Row, message_draft_with_mentions, reply_excerpt};
use crate::runtime;
use crate::send_hold::{self, HeldSend};
use crate::sidebar_model::ChannelKind;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use store::{ChatRecord, MessageRecord, OutboxState, OutboxTarget, Store};

const DEMO_SENT_AFTER: Duration = Duration::from_millis(600);
const DEMO_TYPING_AFTER: Duration = Duration::from_millis(1200);
const DEMO_ANSWER_AFTER: Duration = Duration::from_millis(3200);

/// Now, or right after the newest message: the demo dates its messages by the hour of the day,
/// which can still be ahead.
fn after_latest(store: &store::Store, chat_id: &str) -> DateTime<Utc> {
    let latest = store
        .messages(chat_id, None, 1)
        .ok()
        .and_then(|messages| messages.last().map(|message| message.created_at));
    latest.map_or_else(Utc::now, |latest| {
        Utc::now().max(latest + chrono::Duration::milliseconds(1))
    })
}

/// Stores a message of the demo echo and lets it take the place of the pending row `replaces`.
fn store_demo_message(
    view: &WeakEntity<ConversationView>,
    app: &Entity<AppState>,
    chat_id: &str,
    replaces: Option<&str>,
    cx: &mut AsyncApp,
    make: impl FnOnce(&ChatRecord, DateTime<Utc>) -> (ChatRecord, MessageRecord),
) {
    let stored = app.update(cx, |state, _| {
        let chat = state.sidebar.chats.iter().find(|chat| chat.id == chat_id)?;
        let (chat, message) = make(chat, after_latest(&state.store, chat_id));
        state.store.upsert_chats(std::slice::from_ref(&chat)).ok()?;
        state
            .store
            .upsert_messages(std::slice::from_ref(&message))
            .ok()?;
        Some(message.message_id)
    });
    let Some(message_id) = stored else {
        return;
    };
    // Rows first, so that the typing bubble sees the message that takes its place.
    view.update(cx, |this, cx| {
        if let Some(id) = replaces {
            this.appear_tracker.confirm(id, &message_id);
            this.pending.retain(|row| row.key != id);
            this.pending_outgoing.remove(id);
        }
        this.rebuild_unless_opening(cx);
    })
    .ok();
    app.update(cx, |state, cx| {
        state.reload_sidebar(cx);
        let conversation_id = chat_id.to_owned();
        state.apply(
            crate::backend::BackendEvent::Core(teams_core::CoreEvent::MessagesChanged {
                conversation_id,
            }),
            cx,
        );
    });
}

/// A send that waits out "Undo send", and for how long.
type Held = (Arc<HeldSend>, Duration);

/// Waits out the "Undo send" delay. The chat to send to then, or `None` when the message must
/// not go: it was withdrawn, or its stored row was thrown away meanwhile.
async fn wait_to_send(
    held: Option<Held>,
    store: &Store,
    id: &str,
    stored: bool,
    conversation_id: String,
) -> Option<String> {
    let Some((held, delay)) = held else {
        return Some(conversation_id);
    };
    if !held.wait(tokio::time::sleep(delay)).await {
        return None;
    }
    if !stored {
        return Some(conversation_id);
    }
    // The row may have moved to another chat id meanwhile.
    store
        .outbox_conversation(id)
        .unwrap_or(Some(conversation_id))
}

/// Cleans up after a message that was not sent at all.
fn settle_withdrawn(
    view: &WeakEntity<ConversationView>,
    app: &Entity<AppState>,
    id: &str,
    cx: &mut impl AppContext,
) {
    app.update(cx, |state, cx| state.end_outbox_compose(id, false, cx));
    view.update(cx, |this, cx| this.drop_pending(id, cx)).ok();
}

enum NewChatResult {
    Sent {
        requested: String,
        chat_id: String,
        kept_target_draft: bool,
    },
    Failed {
        created: Option<String>,
        error: String,
    },
}

impl ConversationView {
    pub(super) fn submit_main(
        &mut self,
        mut outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft_active {
            return self.send_new_chat(outgoing, window, cx);
        }
        let in_feed = self.in_feed();
        if in_feed && outgoing.edit.is_none() {
            outgoing.subject = self.take_subject(window, cx);
        }
        if in_feed {
            self.close_new_post(cx);
        }
        match &outgoing.edit {
            Some(edit) if edit.scheduled.is_some() => {
                self.send_scheduled_edit(outgoing, window, cx)
            }
            Some(_) => {
                self.send_edit(outgoing, None, window, cx);
            }
            None => self.send(outgoing, window, cx),
        }
    }
    pub(super) fn typing_root(&self) -> Option<String> {
        match self.current.as_ref().map(|current| &current.mode) {
            Some(ViewMode::Thread(root_id)) => Some(root_id.clone()),
            _ => None,
        }
    }
    pub(super) fn send_typing(&self, active: bool, cx: &App) {
        self.send_typing_in(self.typing_root(), active, cx);
    }
    pub(super) fn send_typing_in(&self, thread_root_id: Option<String>, active: bool, cx: &App) {
        let state = self.app.read(cx);
        if state.mode.demo || state.mode.read_only || self.draft_active {
            return;
        }
        let (Some(engine), Some(conversation_id)) = (state.engine.clone(), self.conversation_id())
        else {
            return;
        };
        drop(runtime::spawn(async move {
            let sent = engine
                .send_typing(&conversation_id, thread_root_id.as_deref(), active)
                .await;
            if let Err(error) = sent
                && cfg!(debug_assertions)
            {
                crate::diagnostics::record(format!("typing indicator not sent: {error}"));
            }
        }));
    }
    pub(super) fn stop_typing(&mut self, cx: &mut Context<Self>) {
        if self
            .composer
            .update(cx, |composer, _| composer.stop_typing())
        {
            self.send_typing(false, cx);
        }
    }
    pub(super) fn reply_target(
        &self,
        message_id: &str,
        cx: &App,
    ) -> Option<(MessageRecord, ReplyPreview)> {
        let conversation_id = self.conversation_id()?;
        let record = self
            .app
            .read(cx)
            .store
            .messages_by_id(&conversation_id, &[message_id.to_owned()])
            .ok()
            .and_then(|mut found| found.remove(message_id))
            .filter(|record| !record.deleted)?;
        let preview = ReplyPreview {
            message_id: record.message_id.clone(),
            author: record
                .sender_name
                .clone()
                .unwrap_or_else(|| crate::i18n::tr("common.unknown")),
            excerpt: reply_excerpt(&record),
        };
        Some((record, preview))
    }
    pub(super) fn begin_reply(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((record, preview)) = self.reply_target(message_id, cx) else {
            return;
        };
        if self.in_feed() {
            let root_id = record
                .reply_to_id
                .clone()
                .unwrap_or_else(|| record.message_id.clone());
            self.open_reply_editor(root_id, Some(preview), window, cx);
            return;
        }
        self.composer.update(cx, |composer, cx| {
            if composer.is_editing() {
                composer.cancel_edit(window, cx);
            }
            composer.set_reply(Some(preview), cx);
            composer.focus(window, cx);
        });
    }
    /// Right-click reply: on the message already quoted it drops the quote and keeps the text, on any other
    /// message it quotes that one instead. During an edit the composer shows the edit, not a quote, so a
    /// right-click always ends the edit (the draft from before it comes back) and quotes the message.
    pub(super) fn toggle_reply(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composer = if self.in_feed() {
            self.reply_composer
                .clone()
                .filter(|_| self.reply_root.is_some())
        } else {
            Some(self.composer.clone())
        };
        let drops_quote = composer.as_ref().is_some_and(|composer| {
            let composer = composer.read(cx);
            right_click_drops_quote(
                composer.reply_target_id(),
                composer.is_editing(),
                message_id,
            )
        });
        match composer {
            Some(composer) if drops_quote => {
                composer.update(cx, |composer, cx| composer.set_reply(None, cx));
            }
            _ => self.begin_reply(message_id, window, cx),
        }
    }
    /// Escape in the chat composer drops the quote and keeps the text, as in Teams. It comes last: the composer's own
    /// popups, an edit, forward selection and the view's Escape (feed reply box, new post, thread view) take it
    /// first. While an IME is composing, Escape belongs to the IME (it cancels the candidate) and the quote stays.
    pub(super) fn drop_reply_on_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.in_feed() {
            return false;
        }
        let composer = self.composer.clone();
        let quoted = {
            let composer = composer.read(cx);
            composer.reply_target_id().is_some()
                && !composer.is_editing()
                && composer.has_focus(window, cx)
        };
        quoted
            && composer.update(cx, |composer, cx| {
                let composing = composer.is_composing(window, cx);
                if !composing {
                    composer.set_reply(None, cx);
                }
                !composing
            })
    }
    pub(super) fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_outgoing.clear();
    }
    pub(super) fn outbox_route(
        &self,
        reply_root: Option<String>,
    ) -> (OutboxTarget, Option<String>) {
        if let Some(root_id) = reply_root {
            return (OutboxTarget::Thread, Some(root_id));
        }
        match self.current.as_ref().map(|current| &current.mode) {
            Some(ViewMode::Thread(root_id)) => (OutboxTarget::Thread, Some(root_id.clone())),
            Some(ViewMode::ThreadList) => (OutboxTarget::Post, None),
            _ => (OutboxTarget::Flat, None),
        }
    }
    pub(super) fn reload_pending(&mut self, cx: &App) {
        self.clear_pending();
        let state = self.app.read(cx);
        if state.mode.demo || state.mode.read_only {
            return;
        }
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let conversation_id = current.selection.conversation_id().to_owned();
        let Ok(records) = state.store.outbox_for_conversation(&conversation_id) else {
            return;
        };
        let my_user_id = state.store.meta(META_USER_ID).ok().flatten();
        let mut pending = Vec::new();
        for record in records {
            if !shown_in_view(&current.mode, &record) {
                continue;
            }
            let Some(outgoing) = outgoing_of(&record) else {
                continue;
            };
            let delivery = match record.state {
                OutboxState::Sending => Delivery::Sending,
                OutboxState::Failed => Delivery::Failed(record.last_error.unwrap_or_default()),
            };
            let mut row = pending_row(
                record.id.clone(),
                conversation_id.clone(),
                my_user_id.clone(),
                record.created_at,
                &outgoing,
                delivery,
            );
            row.reply_root = record.thread_root_id.clone();
            pending.push((row, record.id, outgoing));
        }
        for (row, id, outgoing) in pending {
            self.pending.push(row);
            self.pending_outgoing.insert(id, outgoing);
        }
    }
    pub(super) fn discard_outbox_row(&self, id: &str, cx: &mut Context<Self>) {
        self.app.update(cx, |state, cx| {
            let conversation_id = state.store.outbox_conversation(id).ok().flatten();
            state.store.delete_outbox(id).ok();
            match conversation_id {
                Some(chat_id) => state.outbox_changed(chat_id, cx),
                None => state.refresh_local_previews(cx),
            }
        });
    }
    pub(super) fn delete_pending(&mut self, key: &str, cx: &mut Context<Self>) {
        self.discard_outbox_row(key, cx);
        self.drop_pending(key, cx);
    }
    /// Takes the unsent row off the screen.
    fn drop_pending(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.pending.iter().any(|row| row.key == key) {
            return;
        }
        self.pending.retain(|row| row.key != key);
        self.pending_outgoing.remove(key);
        self.appear_tracker.discard(key);
        self.rebuild(false, cx);
    }
    /// Holds a new message back for the "Undo send" delay and redraws once that is over.
    fn hold_send(&self, id: &str, conversation_id: &str, cx: &mut Context<Self>) -> Option<Held> {
        let holds = self.app.read(cx).send_holds.clone();
        let delay = send_hold::current(cx).delay();
        let held = holds.hold(id, conversation_id, delay)?;
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            holds.ended(&id).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
        Some((Arc::new(held), delay))
    }
    /// Takes back a message that still waits out its "Undo send" delay: it is not sent, and
    /// what it held goes back into the box it was written in.
    pub(super) fn undo_send(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Read before the row goes. Without it there is nothing to give back, so it is sent.
        let Some(outgoing) = self.pending_outgoing.get(key).cloned() else {
            return;
        };
        let reply_root = self
            .pending
            .iter()
            .find(|row| row.key == key)
            .and_then(|row| row.reply_root.clone());
        if !self.app.read(cx).send_holds.withdraw(key) {
            // Too late: it is on its way.
            cx.notify();
            return;
        }
        self.delete_pending(key, cx);
        self.app
            .update(cx, |state, cx| state.end_outbox_compose(key, false, cx));
        self.take_back(&outgoing, reply_root.as_deref(), window, cx);
    }
    fn take_back(
        &mut self,
        outgoing: &Outgoing,
        reply_root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inline = self.in_feed() && self.channel_kind(cx) == ChannelKind::Posts;
        let composer = match reply_root {
            Some(root_id) if inline => {
                // Opening the editor that is open already would drop the quote typed there.
                if self.reply_root.as_deref() != Some(root_id) {
                    self.open_reply_editor(root_id.to_owned(), None, window, cx);
                }
                self.reply_composer
                    .clone()
                    .unwrap_or_else(|| self.composer.clone())
            }
            Some(root_id) if self.in_feed() => {
                self.open_reply_editor(root_id.to_owned(), None, window, cx);
                self.composer.clone()
            }
            _ => {
                self.show_main_composer(cx);
                self.composer.clone()
            }
        };
        composer.update(cx, |composer, cx| {
            composer.take_back(outgoing, window, cx);
            composer.focus(window, cx);
        });
        cx.notify();
    }
    pub(super) fn send(&mut self, outgoing: Outgoing, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self
            .composer
            .update(cx, |composer, _| composer.take_submitted_from());
        if let Some(typed) =
            typed.filter(|_| !cx.reduce_motion() && !app_ui_kit::privacy::is_on(cx))
        {
            self.appear_tracker.launch_from(typed);
        }
        self.leave_detached(cx);
        self.send_as(new_outbox_id(), outgoing, None, true, window, cx);
    }
    pub(super) fn send_in_thread(
        &mut self,
        root_id: String,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_as(new_outbox_id(), outgoing, Some(root_id), true, window, cx);
    }
    pub(super) fn send_as(
        &mut self,
        id: String,
        outgoing: Outgoing,
        reply_root: Option<String>,
        undoable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (mode, engine, store, personal_ready) = (
            state.mode,
            state.engine.clone(),
            state.store.clone(),
            state.personal_session.is_some(),
        );
        let Some(current) = self.current.as_ref() else {
            return;
        };
        if mode.demo
            && !mode.read_only
            && matches!(current.selection, Selection::Chat(_))
            && self.outbox_route(reply_root.clone()) == (OutboxTarget::Flat, None)
        {
            let chat_id = current.selection.conversation_id().to_owned();
            let held = undoable
                .then(|| self.hold_send(&id, &chat_id, cx))
                .flatten();
            self.send_demo_echo(id, chat_id, outgoing, held, cx);
            effects::play_send_sound(&self.app, cx);
            return;
        }
        if mode.read_only || mode.demo {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.read_only_nothing_sent"),
                &outgoing,
                reply_root.as_deref(),
                window,
                cx,
            );
            return;
        }
        if engine.is_none() && !personal_ready {
            self.discard_outbox_row(&id, cx);
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.not_connected_nothing_sent"),
                &outgoing,
                reply_root.as_deref(),
                window,
                cx,
            );
            return;
        }
        let conversation_id = current.selection.conversation_id().to_owned();
        let (target, thread_root_id) = self.outbox_route(reply_root.clone());
        let created_at = Utc::now();
        self.push_pending(
            id.clone(),
            created_at,
            &outgoing,
            thread_root_id.clone(),
            cx,
        );
        effects::play_send_sound(&self.app, cx);
        self.app
            .update(cx, |state, _| state.begin_outbox_compose(id.clone()));
        // Stored before the delay: should the app die in it, the next start sends the row.
        let stored = outbox_record(
            &id,
            &conversation_id,
            target,
            thread_root_id.as_deref(),
            &outgoing,
            created_at,
        )
        .is_some_and(|record| store.put_outbox(&record).is_ok());
        let held = undoable
            .then(|| self.hold_send(&id, &conversation_id, cx))
            .flatten();
        self.notice = None;
        self.rebuild(false, cx);
        if self.in_feed() {
            if thread_root_id.is_none() {
                if self.feed_newest_first(cx) {
                    self.scroller
                        .update(cx, |scroller, cx| scroller.scroll_to_item(0, cx));
                } else {
                    self.scroller
                        .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
                }
            }
        } else {
            self.scroller
                .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        }

        // Personal path (ADR 0031): no Graph Engine — immediate personal write + finish_send.
        let Some(engine) = engine else {
            let session = self
                .app
                .read(cx)
                .personal_session
                .clone()
                .expect("personal_ready checked above");
            let store = store.clone();
            let outgoing_for_send = outgoing.clone();
            let refresh_session = session.clone();
            let refresh_store = store.clone();
            let refresh_conversation = conversation_id.clone();
            let (waiting, send_id) = (held.clone(), id.clone());
            let receiver = runtime::spawn(async move {
                let conversation_id =
                    wait_to_send(waiting, &store, &send_id, stored, conversation_id).await?;
                Some(
                    deliver_personal(
                        &session,
                        &store,
                        &conversation_id,
                        target,
                        &outgoing_for_send,
                    )
                    .await,
                )
            });
            let (app, conversation) = (self.app.clone(), refresh_conversation.clone());
            cx.spawn_in(window, async move |this, cx| {
                let Some(result) = receiver.await.transpose() else {
                    settle_withdrawn(&this, &app, &id, cx);
                    return;
                };
                let accepted = matches!(result, Ok(Ok(_)));
                settle_send(&this, &app, &id, conversation, result, cx);
                // Held until its row is settled: a quit waits for that, or it is sent twice.
                drop(held);
                if !accepted {
                    return;
                }
                // Peer replies: refresh after Sending is cleared.
                let session = refresh_session;
                let store = refresh_store;
                let conversation_id = refresh_conversation.clone();
                let refreshed = runtime::spawn(async move {
                    refresh_personal_conversation(&session, &store, &conversation_id).await
                })
                .await
                .unwrap_or(false);
                if refreshed {
                    this.update(cx, |this, cx| {
                        this.app.update(cx, |_, cx| {
                            cx.emit(AppEvent::Messages(refresh_conversation));
                        });
                        this.rebuild(false, cx);
                    })
                    .ok();
                }
            })
            .detach();
            return;
        };

        let (app, conversation) = (self.app.clone(), conversation_id.clone());
        let (waiting, send_id) = (held.clone(), id.clone());
        let receiver = runtime::spawn(async move {
            let conversation_id =
                wait_to_send(waiting, &store, &send_id, stored, conversation_id).await?;
            Some(
                deliver(
                    &engine,
                    &conversation_id,
                    target,
                    thread_root_id.as_deref(),
                    &outgoing,
                )
                .await,
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(result) = receiver.await.transpose() else {
                settle_withdrawn(&this, &app, &id, cx);
                return;
            };
            settle_send(&this, &app, &id, conversation, result, cx);
            drop(held);
        })
        .detach();
    }
    /// `--demo` plays the other side, so that sending can be seen: the pending row becomes a
    /// stored copy, then somebody else types and answers. Nothing leaves the demo store.
    fn send_demo_echo(
        &mut self,
        id: String,
        chat_id: String,
        outgoing: Outgoing,
        held: Option<Held>,
        cx: &mut Context<Self>,
    ) {
        let created_at = after_latest(&self.app.read(cx).store, &chat_id);
        self.push_pending(id.clone(), created_at, &outgoing, None, cx);
        self.notice = None;
        self.rebuild(false, cx);
        self.scroller
            .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        let app = self.app.clone();
        cx.spawn(async move |this, cx| {
            if let Some((held, delay)) = &held
                && !held.wait(cx.background_executor().timer(*delay)).await
            {
                settle_withdrawn(&this, &app, &id, cx);
                return;
            }
            cx.background_executor().timer(DEMO_SENT_AFTER).await;
            let (preview, html) = (outgoing.text(), outgoing.html());
            store_demo_message(&this, &app, &chat_id, Some(&id), cx, |chat, now| {
                crate::demo::send_in_chat(chat, &preview, &html, now)
            });
            drop(held);
            cx.background_executor()
                .timer(DEMO_TYPING_AFTER - DEMO_SENT_AFTER)
                .await;
            let partner = app.update(cx, |state, cx| {
                let chat = state.sidebar.chats.iter().find(|chat| chat.id == chat_id)?;
                let partner = crate::demo::echo_partner(chat)?;
                let now = std::time::Instant::now();
                state
                    .typing
                    .start(&chat_id, &partner.0, &partner.1, now, Utc::now());
                cx.emit(AppEvent::Typing);
                cx.notify();
                Some(partner)
            });
            let Some(partner) = partner else {
                return;
            };
            cx.background_executor()
                .timer(DEMO_ANSWER_AFTER - DEMO_TYPING_AFTER)
                .await;
            store_demo_message(&this, &app, &chat_id, None, cx, |chat, now| {
                crate::demo::echo_reply(chat, &partner, now)
            });
        })
        .detach();
    }
    pub(super) fn restore_unsent(
        &mut self,
        message: &str,
        outgoing: &Outgoing,
        reply_root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(message.to_owned());
        let inline = self.in_feed() && self.channel_kind(cx) == ChannelKind::Posts;
        if let (Some(root_id), true) = (reply_root, inline) {
            self.open_reply_editor(root_id.to_owned(), outgoing.reply.clone(), window, cx);
            if let Some(composer) = self.reply_composer.clone() {
                composer.update(cx, |composer, cx| composer.restore(outgoing, window, cx));
            }
        } else {
            self.show_main_composer(cx);
            self.restore_subject(outgoing.subject.as_deref(), window, cx);
            self.composer
                .update(cx, |composer, cx| composer.restore(outgoing, window, cx));
        }
        cx.notify();
    }
    pub(super) fn next_pending_key(&mut self) -> String {
        self.pending_counter += 1;
        format!("{PENDING_KEY_PREFIX}{}", self.pending_counter)
    }
    pub(super) fn push_pending(
        &mut self,
        key: String,
        created_at: DateTime<Utc>,
        outgoing: &Outgoing,
        reply_root: Option<String>,
        cx: &App,
    ) {
        let my_user_id = self.my_user_id(cx);
        let conversation_id = self
            .current
            .as_ref()
            .map(|current| current.selection.conversation_id().to_owned())
            .unwrap_or_default();
        let mut row = pending_row(
            key.clone(),
            conversation_id,
            my_user_id,
            created_at,
            outgoing,
            Delivery::Sending,
        );
        row.reply_root = reply_root;
        self.pending.push(row);
        self.pending_outgoing.insert(key, outgoing.clone());
    }
    pub(super) fn send_new_chat(
        &mut self,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (recipients, topic) = {
            let draft = self.draft.read(cx);
            let topic = Some(draft.group_name(cx)).filter(|name| !name.is_empty());
            (draft.chips().to_vec(), topic)
        };
        if recipients.is_empty() {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.add_person"),
                &outgoing,
                None,
                window,
                cx,
            );
            self.draft
                .update(cx, |draft, cx| draft.focus_query(window, cx));
            return;
        }
        if self
            .pending
            .iter()
            .any(|row| matches!(row.delivery, Delivery::Sending))
        {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.still_creating"),
                &outgoing,
                None,
                window,
                cx,
            );
            return;
        }
        let state = self.app.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        if mode.read_only {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.read_only_nothing_sent"),
                &outgoing,
                None,
                window,
                cx,
            );
            return;
        }
        if mode.demo && outgoing.has_attachments() {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.read_only_nothing_sent"),
                &outgoing,
                None,
                window,
                cx,
            );
            return;
        }
        if mode.demo {
            self.send_demo_new_chat(&outgoing, &recipients, topic.as_deref(), cx);
            effects::play_send_sound(&self.app, cx);
            return;
        }
        let Some(engine) = engine else {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.not_connected_nothing_sent"),
                &outgoing,
                None,
                window,
                cx,
            );
            return;
        };
        let user_ids: Vec<String> = recipients.into_iter().map(|pick| pick.user_id).collect();
        let known_chat = self
            .draft_created
            .as_ref()
            .filter(|(created_for, _)| *created_for == user_ids)
            .map(|(_, chat_id)| chat_id.clone())
            .or_else(|| self.draft_target_chat(cx));
        self.pending.clear();
        self.pending_outgoing.clear();
        self.draft_error = None;
        self.notice = None;
        let key = self.next_pending_key();
        self.push_pending(key.clone(), Utc::now(), &outgoing, None, cx);
        effects::play_send_sound(&self.app, cx);
        self.rebuild(true, cx);
        let recipients_for_finish = user_ids.clone();
        let receiver = runtime::spawn(async move {
            let chat_id = match known_chat {
                Some(chat_id) => chat_id,
                None => {
                    let created = match user_ids.as_slice() {
                        [user_id] => engine.create_one_on_one(user_id).await,
                        _ => engine.create_group(&user_ids, topic.as_deref()).await,
                    };
                    match created {
                        Ok(chat_id) => chat_id,
                        Err(error) => {
                            return NewChatResult::Failed {
                                created: None,
                                error: short_error(&error),
                            };
                        }
                    }
                }
            };
            let sent = engine
                .send_message_with_rekey(
                    &chat_id,
                    &outgoing.html(),
                    None,
                    &outgoing.mentions,
                    &outgoing.extras(),
                )
                .await;
            let sent = match sent {
                Ok(sent) => sent,
                Err(error) => {
                    return NewChatResult::Failed {
                        created: Some(chat_id),
                        error: short_error(&error),
                    };
                }
            };
            if let Some(preview) = &outgoing.link_preview {
                let _ = engine
                    .attach_link_preview(
                        &sent.record.conversation_id,
                        &sent.record.message_id,
                        preview,
                    )
                    .await;
            }
            NewChatResult::Sent {
                requested: chat_id,
                chat_id: sent.record.conversation_id,
                kept_target_draft: sent.kept_target_draft,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            this.update_in(cx, |this, _, cx| {
                this.finish_new_chat(&key, recipients_for_finish, result, cx)
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn has_draft_pending(&self) -> bool {
        self.draft_active
            && self
                .pending
                .iter()
                .any(|row| row.key.starts_with(PENDING_KEY_PREFIX))
    }
    fn finish_new_chat(
        &mut self,
        key: &str,
        user_ids: Vec<String>,
        result: Result<NewChatResult, tokio::sync::oneshot::error::RecvError>,
        cx: &mut Context<Self>,
    ) {
        if !self.draft_active || !self.pending.iter().any(|row| row.key == key) {
            return;
        }
        let outcome = result.unwrap_or(NewChatResult::Failed {
            created: None,
            error: "cancelled".to_owned(),
        });
        match outcome {
            NewChatResult::Sent {
                requested,
                chat_id,
                kept_target_draft,
            } => {
                // Completion can beat the core event. Protect the draft before selection changes.
                if requested != chat_id {
                    self.composer.update(cx, |composer, cx| {
                        composer.rekey_conversation(&requested, &chat_id, kept_target_draft, cx);
                        if kept_target_draft {
                            composer.keep_target_draft(&chat_id);
                        }
                    });
                }
                self.draft_created = Some((user_ids, chat_id.clone()));
                self.app.update(cx, |state, cx| {
                    state.reload_sidebar(cx);
                    state.select(Selection::Chat(chat_id), cx);
                });
            }
            NewChatResult::Failed { created, error } => {
                // A failed send may already have rekeyed the 1:1. Retry from the sidebar or
                // probe again; only a group needs its created id to avoid creating a second one.
                self.draft_created = created
                    .clone()
                    .filter(|_| user_ids.len() != 1)
                    .map(|id| (user_ids, id));
                log::warn!("chat: new chat not started: {error}");
                if let Some(row) = self.pending.iter_mut().find(|row| row.key == key) {
                    row.delivery = Delivery::Failed(error);
                }
                self.draft_error = Some(if created.is_some() {
                    crate::i18n::tr("conversation.notice.send_failed")
                } else {
                    crate::i18n::tr("conversation.notice.create_failed")
                });
                self.rebuild(false, cx);
            }
        }
    }
    pub(super) fn send_demo_new_chat(
        &mut self,
        outgoing: &Outgoing,
        recipients: &[super::super::new_chat::Pick],
        topic: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let (store, chats) = {
            let state = self.app.read(cx);
            (state.store.clone(), state.sidebar.chats.clone())
        };
        let people: Vec<(String, String)> = recipients
            .iter()
            .map(|pick| (pick.user_id.clone(), pick.name.clone()))
            .collect();
        let (chat, message) = match self.draft_target_chat(cx) {
            Some(chat_id) => {
                let Some(chat) = chats.iter().find(|chat| chat.id == chat_id) else {
                    return;
                };
                crate::demo::send_in_chat(chat, &outgoing.text(), &outgoing.html(), Utc::now())
            }
            None => crate::demo::new_chat(
                &chats,
                &people,
                topic,
                &outgoing.text(),
                &outgoing.html(),
                Utc::now(),
            ),
        };
        let _ = store.upsert_chats(std::slice::from_ref(&chat));
        let _ = store.upsert_messages(std::slice::from_ref(&message));
        self.app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            state.select(Selection::Chat(chat.id.clone()), cx);
        });
    }
    pub(super) fn begin_edit(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.read(cx).is_editing_message(message_id) {
            self.show_main_composer(cx);
            let post = self
                .own_record(message_id, cx)
                .filter(|record| self.in_feed() && record.reply_to_id.is_none());
            self.composer.update(cx, |composer, cx| {
                if let Some(post) = post {
                    composer.edit_as_post(post.subject.as_deref(), window, cx);
                }
                composer.focus(window, cx)
            });
            return;
        }
        let Some(record) = self.own_record(message_id, cx) else {
            return;
        };
        let in_chat = matches!(
            self.current.as_ref().map(|current| &current.selection),
            Some(Selection::Chat(_))
        );
        let post = !in_chat && self.in_feed() && record.reply_to_id.is_none();
        let edit = EditPreview {
            message_id: record.message_id.clone(),
            excerpt: reply_excerpt(&record),
            scheduled: None,
            post,
        };
        let (draft, mut mentions) = if in_chat {
            message_draft_with_mentions(&record)
        } else if record.reply_to_id.is_some() {
            teams_core::Draft::from_spans_with_mentions(
                &teams_core::message_spans(&record),
                &teams_core::mentions(&record),
            )
        } else {
            let spans: Vec<_> = teams_core::message_spans(&record)
                .into_iter()
                .filter(|span| !matches!(span, teams_core::Span::Quote { .. }))
                .collect();
            teams_core::Draft::from_spans_with_mentions(&spans, &teams_core::mentions(&record))
        };
        if in_chat {
            // A chat edit keeps its people and bots; an Everyone mention stays text as before.
            mentions.retain(|mention| {
                matches!(
                    mention.target,
                    graph::MentionTarget::User { .. } | graph::MentionTarget::Bot { .. }
                )
            });
        } else {
            // A channel offers no bots, so a bot mention there stays text as before.
            mentions.retain(|mention| !matches!(mention.target, graph::MentionTarget::Bot { .. }));
        }
        let draft = Outgoing {
            banner: None,
            draft,
            subject: record.subject.clone().filter(|_| post),
            mentions,
            reply: None,
            edit: Some(edit),
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
        };
        self.show_main_composer(cx);
        self.composer
            .update(cx, |composer, cx| composer.begin_edit(draft, window, cx));
    }
    /// An agent's edit as the composer would send it: same post subject and preserved parts as a manual edit.
    pub(super) fn agent_edit(
        &self,
        message_id: &str,
        text: &str,
        mentions: &[mcp::ProposalMention],
        cx: &App,
    ) -> Option<Outgoing> {
        let record = self.own_record(message_id, cx)?;
        let in_chat = matches!(
            self.current.as_ref().map(|current| &current.selection),
            Some(Selection::Chat(_))
        );
        let post = !in_chat && self.in_feed() && record.reply_to_id.is_none();
        Some(Outgoing {
            banner: None,
            draft: teams_core::Draft::from_markdown(text),
            subject: None,
            mentions: mentions
                .iter()
                .map(|mention| teams_core::MentionInput::user(&mention.user_id, &mention.name))
                .collect(),
            reply: None,
            edit: Some(EditPreview {
                message_id: record.message_id.clone(),
                excerpt: reply_excerpt(&record),
                scheduled: None,
                post,
            }),
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
        })
    }

    pub(super) fn edit_last_own(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft_active {
            return;
        }
        self.land_opening_rows(cx);
        let holds = self.app.read(cx).send_holds.clone();
        let key = self
            .rows
            .borrow()
            .iter()
            .flat_map(Row::messages)
            .filter(|message| {
                message.own
                    && !message.deleted
                    && !message.key.starts_with(PENDING_KEY_PREFIX)
                    && !holds.is_held(&message.key)
            })
            .max_by_key(|message| message.created_at)
            .map(|message| message.key.clone());
        if let Some(key) = key {
            self.begin_edit(&key, window, cx);
        }
    }
    pub(super) fn send_edit(
        &mut self,
        outgoing: Outgoing,
        proposal_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = outgoing.edit.clone() else {
            return;
        };
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let state = self.app.read(cx);
        let (mode, engine, store) = (state.mode, state.engine.clone(), state.store.clone());
        let subject = (edit.post && proposal_id.is_none())
            .then(|| outgoing.subject.clone().unwrap_or_default());
        let personal_session = state.personal_session.clone().filter(|_| !mode.read_only);
        let engine = engine.filter(|_| !mode.read_only);
        if !mode.demo && engine.is_none() && personal_session.is_none() {
            self.notice = Some(crate::i18n::tr("conversation.notice.read_only_edit"));
            if proposal_id.is_none() {
                self.show_main_composer(cx);
                self.composer
                    .update(cx, |composer, cx| composer.restore(&outgoing, window, cx));
            }
            cx.notify();
            return;
        }
        if self.saving_edits.contains(&edit.message_id) && proposal_id.is_some() {
            return;
        }
        let original = self.own_record(&edit.message_id, cx);
        let preserved = original
            .as_ref()
            .map(teams_core::edit_preserved)
            .unwrap_or_default();
        let text_html = outgoing.html();
        if (proposal_id.is_none() || mode.demo)
            && let Some(mut record) = original.clone()
        {
            record.body_html = preserved.wrap_body_html(&text_html);
            record.edited_at = Some(Utc::now());
            record.subject = edited_subject(record.subject, subject.as_deref());
            let _ = store.upsert_messages(std::slice::from_ref(&record));
            if record.subject.is_none() {
                let _ = store.clear_message_subject(&conversation_id, &record.message_id);
            }
        }
        if mode.demo {
            self.rebuild(false, cx);
            if let Some(proposal_id) = &proposal_id {
                crate::agent_api::resolve_reaction_proposal(
                    &conversation_id,
                    &edit.message_id,
                    proposal_id,
                    mcp::ReactionOutcome::Accepted,
                    cx,
                );
            }
            return;
        }
        if proposal_id
            .as_ref()
            .is_some_and(|id| !crate::agent_api::begin_reaction_execution(id, cx))
        {
            return;
        }
        let message_id = edit.message_id.clone();
        self.saving_edits.insert(message_id.clone());
        self.rebuild(false, cx);
        let mentions = outgoing.mentions.clone();
        let edited_conversation = conversation_id.clone();
        let agent_edit = proposal_id.is_some();
        let receiver = runtime::spawn(async move {
            if let Some(engine) = engine {
                if agent_edit {
                    return engine
                        .edit_post_confirmed(
                            &conversation_id,
                            &edit.message_id,
                            &text_html,
                            &mentions,
                            subject.as_deref(),
                        )
                        .await
                        .map_err(|error| short_error(&error));
                }
                engine
                    .edit_post_html(
                        &conversation_id,
                        &edit.message_id,
                        &text_html,
                        &mentions,
                        subject.as_deref(),
                    )
                    .await
                    .map_err(|error| short_error(&error))
            } else {
                let session = personal_session.expect("personal session");
                let messages = chatsvc::personal::messages(&session);
                let (personal_html, qtd_msgs) = personal_edit_html(&preserved, &text_html);
                chatsvc::personal::edit_html_with_quotes(
                    &messages,
                    &conversation_id,
                    &edit.message_id,
                    &personal_html,
                    qtd_msgs.as_deref(),
                )
                .await
                .map_err(|error| error.to_string())
            }
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let failed = !matches!(receiver.await, Ok(Ok(())));
            if failed
                && !agent_edit
                && let Some(record) = &original
            {
                let _ = store.upsert_messages(std::slice::from_ref(record));
                if record.subject.is_none() {
                    let _ = store.clear_message_subject(&edited_conversation, &record.message_id);
                }
            }
            if let Some(proposal_id) = &proposal_id {
                cx.update(|cx| {
                    if failed {
                        crate::agent_api::release_reaction_execution(proposal_id, cx);
                        return;
                    }
                    crate::agent_api::resolve_reaction_proposal(
                        &edited_conversation,
                        &message_id,
                        proposal_id,
                        mcp::ReactionOutcome::Accepted,
                        cx,
                    );
                });
            }
            let _ = cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.saving_edits.remove(&message_id);
                    this.rebuild(false, cx);
                    let same_chat =
                        this.conversation_id().as_deref() == Some(&*edited_conversation);
                    if failed && (!same_chat || proposal_id.is_some()) {
                        this.notice = Some(crate::i18n::tr("conversation.notice.edit_failed"));
                        cx.notify();
                    } else if failed {
                        this.show_main_composer(cx);
                        if !this.composer.read(cx).is_editing() {
                            this.notice =
                                Some(crate::i18n::tr("conversation.notice.edit_failed_restored"));
                            this.composer.update(cx, |composer, cx| {
                                composer.begin_edit(outgoing.clone(), window, cx)
                            });
                        } else {
                            this.notice = Some(crate::i18n::tr("conversation.notice.edit_failed"));
                        }
                        cx.notify();
                    }
                })
                .ok();
            });
        })
        .detach();
    }

    pub(super) fn retry(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(outgoing) = self.pending_outgoing.remove(key) else {
            return;
        };
        let reply_root = self
            .pending
            .iter()
            .find(|row| row.key == key)
            .and_then(|row| row.reply_root.clone());
        self.pending.retain(|row| row.key != key);
        if self.draft_active {
            self.send_new_chat(outgoing, window, cx);
        } else {
            // A retry goes at once: the delay is for what was just written.
            self.send_as(key.to_owned(), outgoing, reply_root, false, window, cx);
        }
    }
    pub(super) fn finish_send(
        &mut self,
        key: &str,
        result: Result<teams_core::Result<Delivered>, tokio::sync::oneshot::error::RecvError>,
        cx: &mut Context<Self>,
    ) {
        if matches!(result, Ok(Ok(Delivered::WithoutBanner))) {
            self.notice = Some(tr("conversation.notice.posted_without_banner"));
        }
        if let Ok(Ok(Delivered::Complete {
            message_id: Some(message_id),
        })) = &result
        {
            self.keep_sent_previews(key, message_id);
            self.appear_tracker.confirm(key, message_id);
            crate::views::jumbo_emoji::hand_over_sent(key, message_id, cx);
        }
        let failure = match &result {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(short_error(error)),
            Err(error) => Some(short_error(error)),
        };
        let store = self.app.read(cx).store.clone();
        let outbox_chat = store.outbox_conversation(key).ok().flatten();
        match failure {
            None => {
                store.delete_outbox(key).ok();
                self.pending.retain(|row| row.key != key);
                self.pending_outgoing.remove(key);
            }
            Some(_) if send_left_queued(&result) => {}
            Some(error) => {
                // was in no log at all, only on screen
                log::warn!("chat: message not sent: {error}");
                store.mark_outbox_failed(key, &error).ok();
                if let Some(row) = self.pending.iter_mut().find(|row| row.key == key) {
                    row.delivery = Delivery::Failed(error.clone());
                    self.notice = Some(crate::i18n::tr_with(
                        "conversation.notice.not_sent",
                        &[("error", &error)],
                    ));
                }
            }
        }
        self.app.update(cx, |state, cx| {
            match outbox_chat {
                Some(chat_id) => state.outbox_changed(chat_id, cx),
                None => state.refresh_local_previews(cx),
            }
            state.end_outbox_compose(key, send_left_queued(&result), cx);
        });
        self.rebuild(false, cx);
    }
    pub(super) fn keep_sent_previews(&mut self, pending_key: &str, message_id: &str) {
        let Some(row) = self.pending.iter().find(|row| row.key == pending_key) else {
            return;
        };
        if row.local_images.is_empty() {
            return;
        }
        self.sent_previews
            .push_back((message_id.to_owned(), row.local_images.clone()));
        if self.sent_previews.len() > SENT_PREVIEWS_KEPT {
            self.sent_previews.pop_front();
        }
    }
}

fn edited_subject(stored: Option<String>, edited: Option<&str>) -> Option<String> {
    match edited {
        Some(subject) => Some(subject.trim().to_owned()).filter(|subject| !subject.is_empty()),
        None => stored,
    }
}

fn personal_edit_html(
    preserved: &teams_core::EditPreserved,
    text_html: &str,
) -> (String, Option<String>) {
    let (mut html, quoted) =
        teams_core::chatsvc_kept_html(&preserved.kept, &preserved.quote_html, "8:live:");
    html.push_str(text_html);
    html.push_str(&preserved.images_html);
    (html, quoted)
}

/// Whether a right-click on `clicked` drops the composer's quote instead of quoting it: only when that very
/// message is quoted and no edit is in progress.
fn right_click_drops_quote(quoted: Option<&str>, editing: bool, clicked: &str) -> bool {
    !editing && quoted == Some(clicked)
}

type SendResult = Result<teams_core::Result<Delivered>, tokio::sync::oneshot::error::RecvError>;

/// A withdrawn personal session fails the page fetch with its revoke detail. Leave the row
/// Sending so the next verified session resends it. Other LoginRequired errors, including a
/// work-account grant or sign-in failure, still fail the row.
fn send_left_queued(result: &SendResult) -> bool {
    matches!(
        result,
        Ok(Err(teams_core::Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(detail)
        )))) if detail == session::PERSONAL_SESSION_WITHDRAWN
    )
}

/// Hands the result to the conversation, or settles the outbox row itself when the conversation is
/// gone: on Linux closing into the tray drops the window, and a reply still on its way would
/// otherwise leave the row sending, shown again as unsent next to the delivered message.
fn settle_send(
    this: &WeakEntity<ConversationView>,
    app: &Entity<AppState>,
    id: &str,
    conversation_id: String,
    result: SendResult,
    cx: &mut AsyncWindowContext,
) {
    let mut result = Some(result);
    let handed = this.update(cx, |this, cx| {
        if let Some(result) = result.take() {
            this.finish_send(id, result, cx);
        }
    });
    let Some(result) = result.filter(|_| handed.is_err()) else {
        return;
    };
    settle_outbox_row(app, id, conversation_id, result, cx);
}

fn settle_outbox_row(
    app: &Entity<AppState>,
    id: &str,
    conversation_id: String,
    result: SendResult,
    cx: &mut impl AppContext,
) {
    app.update(cx, |state, cx| {
        let conversation_id = state
            .store
            .outbox_conversation(id)
            .ok()
            .flatten()
            .unwrap_or(conversation_id);
        let queued = send_left_queued(&result);
        match result {
            Ok(Ok(_)) => state.store.delete_outbox(id).ok(),
            _ if queued => None,
            Ok(Err(error)) => state
                .store
                .mark_outbox_failed(id, &short_error(&error))
                .ok(),
            Err(error) => state
                .store
                .mark_outbox_failed(id, &short_error(&error))
                .ok(),
        };
        state.outbox_changed(conversation_id, cx);
        state.end_outbox_compose(id, queued, cx);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use std::time::Duration;

    use chrono::Utc;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Entity, Modifiers, Pixels, TestAppContext,
        VisualTestContext, WindowOptions,
    };
    use store::{OutboxRecord, OutboxState, OutboxTarget, Store};

    use super::super::ConversationView;
    use super::{
        DEMO_SENT_AFTER, Delivered, personal_edit_html, right_click_drops_quote, settle_outbox_row,
    };
    use crate::app_state::{AppState, Mode, Selection};
    use crate::rows::Row;
    use crate::views::message_row::{BUBBLE_TAGS, UNDO_SEND_TAG};

    #[test]
    fn personal_reply_edits_keep_one_quote_locally_and_on_the_wire() {
        let inline = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"><strong itemprop="mri" itemid="8:live:ada">Ada</strong><p itemprop="preview">hi</p></blockquote>"#;
        let reference = r#"[{"content_type":"messageReference","id":"42","content":"{\"messageId\":\"42\",\"messagePreview\":\"hi\",\"messageSender\":{\"user\":{\"id\":\"ada\",\"displayName\":\"Ada\"}}}","quote":{"message_id":"42","preview":"hi","sender_name":"Ada"}}]"#;
        for (body, attachments) in [
            (inline, "[]"),
            (r#"<attachment id="42"></attachment>"#, reference),
        ] {
            let mut record = store::MessageRecord {
                body_html: format!("{body}old"),
                attachments_json: attachments.into(),
                ..Default::default()
            };
            let preserved = teams_core::edit_preserved(&record);
            record.body_html = preserved.wrap_body_html("changed");
            assert_eq!(
                teams_core::message_spans(&record)
                    .iter()
                    .filter(|span| matches!(span, teams_core::Span::Quote { .. }))
                    .count(),
                1
            );
            let (html, quoted) = personal_edit_html(&preserved, "changed");
            assert!(html.ends_with("</blockquote>changed"));
            assert!(html.contains("itemid=\"8:live:ada\""));
            assert!(!html.contains("<attachment"));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&quoted.unwrap()).unwrap(),
                serde_json::json!([{"messageId":"42","sender":"8:live:ada","time":42}])
            );
        }
    }

    #[test]
    fn an_edited_personal_message_keeps_its_pictures_once() {
        let picture = r#"<img src="https://us-api.asm.skype.com/v1/objects/0-a/views/imgo">"#;
        let emoji = r#"<img itemtype="http://schema.skype.com/Emoji" src="https://x/smile.png">"#;
        let mut record = store::MessageRecord {
            body_html: format!("<p>before {emoji}</p><p>{picture}</p>"),
            ..Default::default()
        };
        for text in ["<p>after</p>", "<p>again</p>"] {
            let (html, quoted) = personal_edit_html(&teams_core::edit_preserved(&record), text);
            assert_eq!(quoted, None);
            record.body_html = html;
            assert!(record.body_html.starts_with(text));
            assert_eq!(record.body_html.matches("/views/imgo").count(), 1);
            assert!(!record.body_html.contains("smile.png"));
        }
        assert_eq!(
            personal_edit_html(&Default::default(), "<p>x</p>").0,
            "<p>x</p>"
        );
    }

    #[test]
    fn an_edited_personal_quote_reply_keeps_its_quote_and_pictures_once() {
        let quote = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="170"><strong itemprop="mri">Bob Sample</strong><p itemprop="preview">original</p></blockquote>"#;
        let picture =
            r#"<p><img src="https://us-api.asm.skype.com/v1/objects/0-a/views/imgo"></p>"#;
        let mut record = store::MessageRecord {
            body_html: format!("{quote}<p>before</p>{picture}"),
            ..Default::default()
        };
        for text in ["<p>after</p>", "<p>again</p>"] {
            let (html, quoted) = personal_edit_html(&teams_core::edit_preserved(&record), text);
            assert!(quoted.is_some());
            record.body_html = html;
            assert!(record.body_html.starts_with("<blockquote"));
            assert!(record.body_html.contains(r#"itemid="170""#));
            assert!(record.body_html.contains("original"));
            assert!(record.body_html.contains(text));
            assert!(!record.body_html.contains("before"));
            assert_eq!(record.body_html.matches("<blockquote").count(), 1);
            assert_eq!(record.body_html.matches("/views/imgo").count(), 1);
        }
    }

    #[test]
    fn an_edited_synced_personal_quote_reply_keeps_its_quote() {
        let record = store::MessageRecord {
            body_html: r#"<attachment id="170"></attachment><p>before</p>"#.into(),
            attachments_json: r#"[{"content_type":"messageReference","id":"170","content":"{\"messageId\":\"170\",\"messagePreview\":\"original\"}","quote":{"message_id":"170","preview":"original","sender_name":"Bob Sample"}}]"#.into(),
            ..Default::default()
        };
        let (html, quoted) =
            personal_edit_html(&teams_core::edit_preserved(&record), "<p>after</p>");
        assert!(quoted.is_some());
        assert!(html.starts_with("<blockquote"));
        assert!(html.contains(r#"itemid="170""#));
        assert!(html.contains("Bob Sample"));
        assert!(html.contains("original"));
        assert!(html.contains("<p>after</p>"));
        assert!(!html.contains("<attachment"));
    }

    #[test]
    fn an_edited_personal_message_keeps_its_video_clip_once() {
        let clip = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-clip/views/video";
        let video = format!(
            r#"<video src="{clip}" itemscope="" itemtype="http://schema.skype.com/AMSVideo"></video>"#
        );
        let mut record = store::MessageRecord {
            body_html: format!("<p>before</p><p>{video}</p>"),
            ..Default::default()
        };
        for text in ["<p>after</p>", "<p>again</p>"] {
            let (html, quoted) = personal_edit_html(&teams_core::edit_preserved(&record), text);
            assert_eq!(quoted, None);
            record.body_html = html;
            assert!(record.body_html.starts_with(text));
            assert_eq!(record.body_html.matches(clip).count(), 1);
            assert_eq!(record.body_html.matches("<video").count(), 1);
        }
    }

    /// The conversation that sent it is gone: the reply still clears or fails the row, so it does
    /// not come back as unsent next to the delivered message.
    #[gpui_kit::test]
    fn a_reply_settles_the_outbox_row_without_its_conversation(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let row = |id: &str| OutboxRecord {
            id: id.to_owned(),
            conversation_id: "19:chat".to_owned(),
            target: OutboxTarget::Flat,
            thread_root_id: None,
            payload: "{}".to_owned(),
            images: Vec::new(),
            state: OutboxState::Sending,
            last_error: None,
            created_at: Utc::now(),
        };
        store.put_outbox(&row("sent")).unwrap();
        store.put_outbox(&row("refused")).unwrap();
        store.put_outbox(&row("withdrawn")).unwrap();
        store.put_outbox(&row("work-login")).unwrap();
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let delivered = Ok(Ok(Delivered::Complete { message_id: None }));
        settle_outbox_row(&app, "sent", "19:chat".to_owned(), delivered, cx);
        let refused = Ok(Err(teams_core::Error::Unsupported("refused")));
        settle_outbox_row(&app, "refused", "19:chat".to_owned(), refused, cx);
        let withdrawn = Ok(Err(teams_core::Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(
                "the personal session no longer matches the expected account".into(),
            ),
        ))));
        settle_outbox_row(&app, "withdrawn", "19:chat".to_owned(), withdrawn, cx);
        let work_login = Ok(Err(teams_core::Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(
                "the Teams web app is not granted https://graph.microsoft.com/User.Read".into(),
            ),
        ))));
        settle_outbox_row(&app, "work-login", "19:chat".to_owned(), work_login, cx);
        let left = store.outbox_for_conversation("19:chat").unwrap();
        assert_eq!(left.len(), 3);
        assert!(
            left.iter()
                .any(|row| { row.id == "refused" && row.state == OutboxState::Failed })
        );
        assert!(
            left.iter()
                .any(|row| { row.id == "work-login" && row.state == OutboxState::Failed })
        );
        assert!(
            left.iter()
                .any(|row| { row.id == "withdrawn" && row.state == OutboxState::Sending })
        );
    }

    /// A demo conversation with "Undo send" at `seconds`.
    fn undo_view(
        cx: &mut TestAppContext,
        seconds: &str,
        selection: Selection,
    ) -> (
        Arc<Store>,
        Entity<AppState>,
        AnyWindowHandle,
        Entity<ConversationView>,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        store
            .set_meta(crate::send_hold::UNDO_SEND_KEY, seconds)
            .unwrap();
        let opened = store.clone();
        let (app, handle, view) = cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::send_hold::install(&opened, cx);
            let app = cx.new(|_| {
                let mut state = AppState::new(
                    opened,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                );
                state.selection = Some(selection);
                state
            });
            let shown = app.clone();
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shown, window, cx))
                })
                .unwrap();
            (app, handle, view)
        });
        cx.run_until_parked();
        (store, app, handle.into(), view)
    }

    fn write(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: &Entity<ConversationView>,
        text: &str,
        submit: bool,
    ) {
        cx.update_window(handle, |_, window, cx| {
            let composer = view.read(cx).composer.clone();
            composer.update(cx, |composer, cx| {
                composer.set_text(text, window, cx);
                if submit {
                    composer.submit_current(window, cx);
                }
            });
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn written(cx: &mut TestAppContext, view: &Entity<ConversationView>) -> Option<String> {
        cx.update(|cx| {
            let composer = view.read(cx).composer.clone();
            composer.read(cx).unsent(cx).map(|unsent| unsent.text())
        })
    }

    /// Draws a frame and returns where the waiting message, its bubble and its link are.
    fn waiting_message(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: &Entity<ConversationView>,
    ) -> (String, usize) {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.update(|cx| {
            let view = view.read(cx);
            let key = view.pending[0].key.clone();
            let index = view
                .rows
                .borrow()
                .iter()
                .position(|row| matches!(row, Row::Message(message) if message.key == key))
                .expect("the waiting message has a row");
            (key, index)
        })
    }

    fn bounds(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        selector: String,
    ) -> Option<Bounds<Pixels>> {
        VisualTestContext::from_window(handle, cx)
            .debug_bounds(Box::leak(selector.into_boxed_str()))
    }

    #[gpui_kit::test]
    fn undo_gives_the_message_back_and_never_sends_it(cx: &mut TestAppContext) {
        let chat = "19:undo-test".to_owned();
        let (store, app, handle, view) = undo_view(cx, "5", Selection::Chat(chat.clone()));
        write(cx, handle, &view, "first", true);
        let (key, index) = waiting_message(cx, handle, &view);
        assert!(cx.update(|cx| app.read(cx).send_holds.is_held(&key)));

        let link = bounds(cx, handle, format!("{UNDO_SEND_TAG}/{index}")).expect("an Undo link");
        VisualTestContext::from_window(handle, cx).simulate_click(link.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|cx| view.read(cx).pending.is_empty()));
        assert_eq!(written(cx, &view).as_deref(), Some("first"));

        // Writing begun since is kept, behind the message taken back.
        write(cx, handle, &view, "second", true);
        let (key, _) = waiting_message(cx, handle, &view);
        write(cx, handle, &view, "third", false);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.undo_send(&key, window, cx))
        })
        .unwrap();
        assert_eq!(written(cx, &view).as_deref(), Some("second\nthird"));

        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        assert!(cx.update(|cx| app.read(cx).send_holds.is_idle()));
        assert!(store.messages(&chat, None, 10).unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn a_held_message_goes_out_after_the_delay(cx: &mut TestAppContext) {
        for (seconds, delay) in [("0", 0), ("5", 5)] {
            let selection = crate::demo::first_selection();
            let Selection::Chat(chat) = selection.clone() else {
                panic!("the demo opens a chat");
            };
            let (store, app, handle, view) = undo_view(cx, seconds, selection);
            let sent = |store: &Store| {
                let messages = store.messages(&chat, None, 500).unwrap();
                messages
                    .iter()
                    .any(|message| message.body_html.contains("held for a while"))
            };
            write(cx, handle, &view, "held for a while", true);
            assert_eq!(
                cx.update(|cx| app.read(cx).send_holds.is_idle()),
                delay == 0
            );
            if delay > 0 {
                cx.executor().advance_clock(Duration::from_secs(delay - 1));
                cx.run_until_parked();
                assert!(!sent(&store));
                cx.executor().advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
            }
            cx.executor().advance_clock(DEMO_SENT_AFTER);
            cx.run_until_parked();
            assert!(sent(&store), "with a delay of {seconds} s");
            assert!(cx.update(|cx| app.read(cx).send_holds.is_idle()));
        }
    }

    #[gpui_kit::test]
    fn the_undo_link_takes_no_room_from_the_message(cx: &mut TestAppContext) {
        let chat = Selection::Chat("19:undo-test".to_owned());
        let (_, app, handle, view) = undo_view(cx, "5", chat);
        write(cx, handle, &view, "first", true);
        let (key, index) = waiting_message(cx, handle, &view);
        let bubble = BUBBLE_TAGS[index].to_owned();
        let link = format!("{UNDO_SEND_TAG}/{index}");
        let held = bounds(cx, handle, bubble.clone()).expect("a bubble");
        let undo = bounds(cx, handle, link.clone()).expect("an Undo link");
        assert!(undo.right() <= held.left(), "beside the bubble: {undo:?}");

        cx.update_window(handle, |_, window, cx| {
            assert!(app.read(cx).send_holds.claim(&key));
            window.render_frame(cx);
        })
        .unwrap();
        assert!(bounds(cx, handle, link).is_none());
        assert_eq!(bounds(cx, handle, bubble), Some(held));
    }

    #[gpui_kit::test]
    fn both_bubble_styles_lay_a_message_out_the_same(cx: &mut TestAppContext) {
        use app_widgets::chat_look::{self, BubbleStyle};

        use crate::views::bubble_tail::BUBBLE_TAIL_TAG;

        let chat = Selection::Chat("19:undo-test".to_owned());
        let (store, _, handle, view) = undo_view(cx, "5", chat);
        write(cx, handle, &view, "first", true);
        let (_, index) = waiting_message(cx, handle, &view);
        let bubble = BUBBLE_TAGS[index].to_owned();
        let teams = bounds(cx, handle, bubble.clone()).expect("a bubble");
        assert!(bounds(cx, handle, BUBBLE_TAIL_TAG.to_owned()).is_none());

        cx.update_window(handle, |_, window, cx| {
            chat_look::install(&store, None, cx);
            chat_look::set_bubble_style(BubbleStyle::Ios, &store, cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(bounds(cx, handle, bubble), Some(teams));
        assert!(bounds(cx, handle, BUBBLE_TAIL_TAG.to_owned()).is_some());
    }

    #[test]
    fn right_click_on_the_quoted_message_drops_the_quote() {
        assert!(right_click_drops_quote(Some("a"), false, "a"));
    }

    #[test]
    fn right_click_on_another_message_or_without_a_quote_quotes_it() {
        assert!(!right_click_drops_quote(Some("a"), false, "b"));
        assert!(!right_click_drops_quote(None, false, "a"));
    }

    #[test]
    fn right_click_during_an_edit_always_quotes() {
        assert!(!right_click_drops_quote(Some("a"), true, "a"));
        assert!(!right_click_drops_quote(None, true, "a"));
    }
}
