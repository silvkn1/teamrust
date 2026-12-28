//! The user's own texts for the "/" menu of the message box. Local, one list per account.

use serde::{Deserialize, Serialize};
use store::Store;

pub const KEY: &str = "composer.quick_replies";
pub const MAX_REPLIES: usize = 100;
pub const MAX_NAME_CHARS: usize = 32;
pub const MAX_TEXT_CHARS: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickReply {
    pub name: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickReplyError {
    Name,
    Taken,
    Text,
    Full,
}

/// The built-in slash commands, which win over a reply of the same name. The composer's test
/// keeps the list equal to its commands.
pub const BUILT_IN_NAMES: [&str; 14] = [
    "available",
    "away",
    "brb",
    "busy",
    "dnd",
    "goto",
    "leavechat",
    "mute",
    "offline",
    "reset",
    "schedulemessage",
    "settings",
    "shortcuts",
    "unmute",
];

pub fn is_built_in(name: &str) -> bool {
    BUILT_IN_NAMES
        .iter()
        .any(|built_in| built_in.eq_ignore_ascii_case(name))
}

impl QuickReplyError {
    pub fn message(self) -> String {
        app_base::ui_locale::tr(match self {
            QuickReplyError::Name => "settings.chats.quick_reply_error_name",
            QuickReplyError::Taken => "settings.chats.quick_reply_error_taken",
            QuickReplyError::Text => "settings.chats.quick_reply_error_text",
            QuickReplyError::Full => "settings.chats.quick_reply_error_full",
        })
    }
}

pub fn load(store: &Store) -> Vec<QuickReply> {
    store
        .meta(KEY)
        .ok()
        .flatten()
        .and_then(|saved| serde_json::from_str(&saved).ok())
        .unwrap_or_default()
}

pub fn save(store: &Store, replies: &[QuickReply]) {
    let saved = serde_json::to_string(replies).map_err(|error| error.to_string());
    let written = saved.and_then(|saved| {
        store
            .set_meta(KEY, &saved)
            .map_err(|error| error.to_string())
    });
    if let Err(error) = written {
        log::warn!("quick replies not saved: {error}");
    }
}

/// Adds a reply, or changes the one at `index`. The text is kept exactly as typed.
pub fn put(
    replies: &mut Vec<QuickReply>,
    index: Option<usize>,
    name: &str,
    text: &str,
) -> Result<(), QuickReplyError> {
    let name = name.trim();
    // Typed the way it is picked, with its slash.
    let name = name.strip_prefix('/').unwrap_or(name);
    let index = index.filter(|index| *index < replies.len());
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_whitespace)
    {
        return Err(QuickReplyError::Name);
    }
    let lower = name.to_lowercase();
    if replies
        .iter()
        .enumerate()
        .any(|(other, reply)| Some(other) != index && reply.name.to_lowercase() == lower)
    {
        return Err(QuickReplyError::Taken);
    }
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(QuickReplyError::Text);
    }
    let reply = QuickReply {
        name: name.to_owned(),
        text: text.to_owned(),
    };
    match index {
        Some(index) => replies[index] = reply,
        None if replies.len() >= MAX_REPLIES => return Err(QuickReplyError::Full),
        None => replies.push(reply),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use store::Store;

    use super::{QuickReply, QuickReplyError, load, put, save};

    #[test]
    fn a_name_has_1_to_32_characters_and_no_spaces() {
        let mut replies = Vec::new();
        for name in ["", "/", "two words", "a\tb", &"x".repeat(33)] {
            assert_eq!(
                put(&mut replies, None, name, "Halo"),
                Err(QuickReplyError::Name),
                "{name:?}"
            );
        }
        assert_eq!(put(&mut replies, None, &"é".repeat(32), "Halo"), Ok(()));
        assert_eq!(put(&mut replies, None, "/salam", "Halo"), Ok(()));
        assert_eq!(replies[1].name, "salam");
    }

    #[test]
    fn a_name_is_unique_but_a_reply_may_keep_its_own() {
        let mut replies = Vec::new();
        put(&mut replies, None, "salam", "Halo").unwrap();
        put(&mut replies, None, "tutup", "Sampai jumpa").unwrap();
        assert_eq!(
            put(&mut replies, None, "SALAM", "x"),
            Err(QuickReplyError::Taken)
        );
        assert_eq!(
            put(&mut replies, Some(1), "Salam", "x"),
            Err(QuickReplyError::Taken)
        );
        assert_eq!(put(&mut replies, Some(0), "Salam", "Halo semua"), Ok(()));
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0].text, "Halo semua");
    }

    #[test]
    fn a_text_has_at_most_4000_characters_and_is_not_empty() {
        let mut replies = Vec::new();
        assert_eq!(
            put(&mut replies, None, "a", "  \n "),
            Err(QuickReplyError::Text)
        );
        assert_eq!(
            put(&mut replies, None, "a", &"é".repeat(4001)),
            Err(QuickReplyError::Text)
        );
        assert_eq!(put(&mut replies, None, "a", &"é".repeat(4000)), Ok(()));
    }

    #[test]
    fn there_are_at_most_100_and_a_full_list_can_still_be_edited() {
        let mut replies = Vec::new();
        for number in 0..100 {
            put(&mut replies, None, &format!("r{number}"), "x").unwrap();
        }
        assert_eq!(
            put(&mut replies, None, "more", "x"),
            Err(QuickReplyError::Full)
        );
        assert_eq!(put(&mut replies, Some(99), "more", "x"), Ok(()));
    }

    #[test]
    fn several_lines_are_kept_as_typed() {
        let store = Store::open_in_memory().unwrap();
        let replies = vec![QuickReply {
            name: "salam".to_owned(),
            text: "Selamat pagi,\n\n  Terima kasih.\n".to_owned(),
        }];
        save(&store, &replies);
        assert_eq!(load(&store), replies);
    }
}
