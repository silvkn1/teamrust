//! "Remind me later" on a message. Local only: Teams knows nothing of these.

use chrono::{DateTime, Utc};
use rusqlite::params;

use crate::error::Result;
use crate::store::Store;
use crate::time::{from_millis, to_millis};

/// A reminder keeps no more of a message than this.
pub const REMINDER_PREVIEW_CHARS: usize = 120;
/// Stands for the preview of a message that was deleted since: nothing of its text is kept.
pub const DELETED_PREVIEW: &str = "\u{1}deleted";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    pub conversation_id: String,
    pub message_id: String,
    pub due_at: DateTime<Utc>,
    pub preview: String,
    /// Its toast was shown: it stays open, but does not show by itself again.
    pub shown: bool,
}

impl Store {
    /// One reminder per message: setting it again replaces the earlier one.
    pub fn set_reminder(&self, reminder: &Reminder) -> Result<()> {
        let preview: String = reminder
            .preview
            .chars()
            .take(REMINDER_PREVIEW_CHARS)
            .collect();
        self.lock()?.execute(
            "INSERT INTO reminders (conversation_id, message_id, due_at, preview, shown)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (conversation_id, message_id) DO UPDATE SET
                due_at = excluded.due_at, preview = excluded.preview, shown = excluded.shown",
            params![
                reminder.conversation_id,
                reminder.message_id,
                to_millis(reminder.due_at),
                preview,
                reminder.shown,
            ],
        )?;
        Ok(())
    }

    /// The open reminders, the next due first.
    pub fn reminders(&self) -> Result<Vec<Reminder>> {
        self.lock()?.execute(
            "UPDATE reminders SET preview = ?1 WHERE preview <> ?1 AND EXISTS (
                SELECT 1 FROM messages WHERE messages.conversation_id = reminders.conversation_id
                AND messages.message_id = reminders.message_id AND messages.deleted <> 0)",
            params![DELETED_PREVIEW],
        )?;
        let connection = self.read()?;
        let mut statement = connection.prepare(
            "SELECT conversation_id, message_id, due_at, preview, shown FROM reminders
             ORDER BY due_at, conversation_id, message_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Reminder {
                conversation_id: row.get(0)?,
                message_id: row.get(1)?,
                due_at: from_millis(row.get(2)?),
                preview: row.get(3)?,
                shown: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_reminder_shown(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE reminders SET shown = 1 WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, message_id],
        )?;
        Ok(())
    }

    pub fn delete_reminder(&self, conversation_id: &str, message_id: &str) -> Result<()> {
        self.lock()?.execute(
            "DELETE FROM reminders WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, message_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::Reminder;
    use crate::store::Store;

    fn reminder(message: &str, hour: u32, preview: &str) -> Reminder {
        Reminder {
            conversation_id: "19:chat".to_owned(),
            message_id: message.to_owned(),
            due_at: Utc.with_ymd_and_hms(2026, 12, 28, hour, 0, 0).unwrap(),
            preview: preview.to_owned(),
            shown: false,
        }
    }

    #[test]
    fn the_preview_is_cut_to_120_characters_on_a_character_boundary() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_reminder(&reminder("m1", 9, &"é🎉".repeat(100)))
            .unwrap();
        let kept = store.reminders().unwrap().remove(0).preview;
        assert_eq!(kept, "é🎉".repeat(60));
    }

    #[test]
    fn a_deleted_message_leaves_no_preview_behind() {
        let store = Store::open_in_memory().unwrap();
        store.set_reminder(&reminder("m1", 9, "rahasia")).unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO messages (conversation_id, message_id, created_at, deleted)
                 VALUES ('19:chat', 'm1', 0, 1)",
                [],
            )
            .unwrap();
        let kept = store.reminders().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].preview, super::DELETED_PREVIEW);
    }

    #[test]
    fn reminders_come_next_due_first_and_one_per_message() {
        let store = Store::open_in_memory().unwrap();
        store.set_reminder(&reminder("late", 15, "a")).unwrap();
        store.set_reminder(&reminder("soon", 9, "b")).unwrap();
        store.set_reminder(&reminder("late", 8, "c")).unwrap();
        let ids: Vec<String> = store
            .reminders()
            .unwrap()
            .into_iter()
            .map(|reminder| reminder.message_id)
            .collect();
        assert_eq!(ids, ["late", "soon"]);
        store.delete_reminder("19:chat", "late").unwrap();
        assert_eq!(store.reminders().unwrap(), [reminder("soon", 9, "b")]);
    }
}
