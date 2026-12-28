//! "Remind me later" on a message. The open reminders of the org live in `message_reminders`;
//! the notification center takes the due ones and shows them.

use app_base::schedule_time::{RemindChoice, remind_at};
use chrono::{DateTime, Local, Utc};
use gpui_kit::Context;
use store::{Reminder, Store};

use crate::app_state::{AppEvent, AppState};
use crate::rows::reply_excerpt;
use store::DELETED_PREVIEW;

/// The open reminders as they are shown: a deleted message gets a neutral text.
pub fn open_reminders(store: &Store) -> Vec<Reminder> {
    let mut reminders = store.reminders().unwrap_or_default();
    for reminder in &mut reminders {
        if reminder.preview == DELETED_PREVIEW {
            reminder.preview = app_base::ui_locale::tr("state.notify.reminder_deleted");
        }
    }
    reminders
}

/// The due reminders not shown yet, marked as shown, so each one shows by itself only once.
/// They stay open until the user handles them.
pub fn take_due(store: &Store, open: &mut [Reminder], now: DateTime<Utc>) -> Vec<Reminder> {
    let mut due = Vec::new();
    for reminder in open
        .iter_mut()
        .filter(|reminder| reminder.due_at <= now && !reminder.shown)
    {
        if let Err(error) =
            store.mark_reminder_shown(&reminder.conversation_id, &reminder.message_id)
        {
            log::warn!("reminder not marked as shown: {error}");
        }
        reminder.shown = true;
        due.push(reminder.clone());
    }
    due
}

impl AppState {
    pub fn remind_later(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        choice: RemindChoice,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.message_record(conversation_id, message_id) else {
            return;
        };
        let reminder = Reminder {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            due_at: remind_at(choice, Local::now()).with_timezone(&Utc),
            preview: reply_excerpt(&record),
            shown: false,
        };
        if let Err(error) = self.store.set_reminder(&reminder) {
            log::warn!("reminder not saved: {error}");
            return;
        }
        self.reload_reminders(cx);
        let due = reminder.due_at.with_timezone(&Local);
        let when = format!(
            "{} {}",
            app_base::format::weekday_date_label(due.date_naive()),
            app_base::format::clock_label(&due)
        );
        self.raise_notice(
            app_base::ui_locale::tr_with("state.notify.reminder_set", &[("when", &when)]),
            None,
            cx,
        );
    }

    pub fn delete_reminder(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.store.delete_reminder(conversation_id, message_id) {
            log::warn!("reminder not removed: {error}");
        }
        self.reload_reminders(cx);
    }

    /// A deleted message takes its text out of the list at once.
    pub fn refresh_reminder_text(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        if !self
            .message_reminders
            .iter()
            .any(|reminder| reminder.conversation_id == conversation_id)
        {
            return;
        }
        let open = open_reminders(&self.store);
        if open != self.message_reminders {
            self.message_reminders = open;
            cx.emit(AppEvent::Saved);
            cx.notify();
        }
    }

    pub fn take_due_reminders(
        &mut self,
        now: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) -> Vec<Reminder> {
        // A message may have been deleted since the reminder was set.
        self.message_reminders = open_reminders(&self.store);
        let due = take_due(&self.store, &mut self.message_reminders, now);
        if !due.is_empty() {
            cx.emit(AppEvent::Saved);
            cx.notify();
        }
        due
    }

    fn reload_reminders(&mut self, cx: &mut Context<Self>) {
        self.message_reminders = open_reminders(&self.store);
        cx.emit(AppEvent::Saved);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone, Utc};
    use store::{Reminder, Store};

    use super::take_due;

    #[test]
    fn a_reminder_due_while_the_app_was_closed_shows_once() {
        let store = Store::open_in_memory().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 28, 9, 0, 0).unwrap();
        for (message, due_at) in [
            ("missed", now - Duration::days(3)),
            ("later", now + Duration::seconds(1)),
        ] {
            store
                .set_reminder(&Reminder {
                    conversation_id: "19:chat".to_owned(),
                    message_id: message.to_owned(),
                    due_at,
                    preview: "Laporan".to_owned(),
                    shown: false,
                })
                .unwrap();
        }
        // The next start reads the store.
        let mut open = store.reminders().unwrap();
        let due = take_due(&store, &mut open, now);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].message_id, "missed");
        assert!(take_due(&store, &mut open, now).is_empty());
        // Shown, it stays open until the user handles it, also after a restart.
        assert_eq!(store.reminders().unwrap(), open);
        assert_eq!(open.len(), 2);
        assert!(open[0].shown && !open[1].shown);
        assert!(take_due(&store, &mut store.reminders().unwrap(), now).is_empty());
    }
}
