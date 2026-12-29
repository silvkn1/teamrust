use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui_kit::Image;
use serde::{Deserialize, Serialize};
use teams_core::{
    AnnouncementBanner, Draft, FileKind, FileReference, HostedImage, LinkPreview, MentionInput,
    MessageExtras, OBJECT_MARK, UploadedFile,
};

use store::MessageImportance;

use crate::remote_image::RemoteImage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub name: String,
    pub image: Arc<Image>,
    pub dimensions: Option<(u32, u32)>,
}

/// One object in the text: uploaded bytes or a GIF or sticker the message links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingImage {
    Inline(InlineImage),
    Remote(RemoteImage),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingFile {
    pub name: String,
    pub size: u64,
    pub kind: FileKind,
    pub reference: FileReference,
    pub uploaded: Option<UploadedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyPreview {
    pub message_id: String,
    pub author: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPreview {
    pub message_id: String,
    pub excerpt: String,
    pub scheduled: Option<DateTime<Utc>>,
    /// The edit shows the subject field of a channel post and saves its value.
    pub post: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub draft: Draft,
    pub subject: Option<String>,
    pub mentions: Vec<MentionInput>,
    pub reply: Option<ReplyPreview>,
    pub edit: Option<EditPreview>,
    pub images: Vec<OutgoingImage>,
    pub files: Vec<OutgoingFile>,
    pub link_preview: Option<LinkPreview>,
    pub importance: MessageImportance,
    pub banner: Option<AnnouncementBanner>,
}

/// Teams shows a code block's language and Copy button only when a marker paragraph links to it.
/// The server adds the `x_` that Teams' own messages show on the marker's id.
fn link_code_blocks(html: &str) -> String {
    let mut linked = String::with_capacity(html.len());
    for (index, part) in html.split("<pre ").enumerate() {
        if index > 0 {
            // Derived from the body, so every html() of one message gives the same text.
            let id = code_block_id(html, index);
            linked.push_str(&format!(
                "<p itemtype=\"{}\" id=\"codeBlockEditor-{id}\">&nbsp;</p><pre itemid=\"codeBlockEditor-{id}\" ",
                teams_core::CODE_BLOCK_ITEMTYPE
            ));
        }
        linked.push_str(part);
    }
    linked
}

fn code_block_id(html: &str, index: usize) -> uuid::Uuid {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    (html, index).hash(&mut hasher);
    let high = hasher.finish();
    high.hash(&mut hasher);
    uuid::Uuid::from_u64_pair(high, hasher.finish())
}

/// The mentions of `from`, found again where its text starts at `shift` in `into`.
fn moved_mentions(
    mentions: &[MentionInput],
    from: &Draft,
    into: &Draft,
    shift: usize,
) -> Vec<MentionInput> {
    let mut cursor = 0;
    mentions
        .iter()
        .filter_map(|mention| {
            let range = mention.draft_range(from, cursor)?;
            cursor = range.end;
            let moved = mention.clone().at_offset(into, shift + range.start);
            Some(moved.unwrap_or_else(|| mention.clone().without_occurrence()))
        })
        .collect()
}

impl Outgoing {
    /// This message with `later` written below it, so that taking a message back loses neither.
    /// Where the two disagree, `later` wins.
    pub fn in_front_of(self, later: Outgoing) -> Outgoing {
        let empty = |draft: &Draft| draft.text().trim().is_empty();
        let draft = if empty(&later.draft) {
            self.draft.clone()
        } else if empty(&self.draft) {
            later.draft.clone()
        } else {
            let mut lines = self.draft.to_lines();
            lines.extend(later.draft.to_lines());
            Draft::from_lines(&lines)
        };
        let mut mentions = Vec::new();
        if !empty(&self.draft) {
            mentions.extend(moved_mentions(&self.mentions, &self.draft, &draft, 0));
        }
        if !empty(&later.draft) {
            let shift = draft.text().len().saturating_sub(later.draft.text().len());
            mentions.extend(moved_mentions(&later.mentions, &later.draft, &draft, shift));
        }
        let mut images = self.images;
        images.extend(later.images);
        let mut files = self.files;
        files.extend(later.files);
        Outgoing {
            draft,
            subject: later.subject.or(self.subject),
            mentions,
            reply: later.reply.or(self.reply),
            edit: later.edit,
            images,
            files,
            link_preview: later.link_preview.or(self.link_preview),
            importance: match later.importance {
                MessageImportance::Normal => self.importance,
                importance => importance,
            },
            banner: later.banner.or(self.banner),
        }
    }

    /// Without list and quote markers, for previews.
    pub fn text(&self) -> String {
        self.draft.plain_text()
    }

    /// The body before mentions become `<at>` tags.
    pub fn html(&self) -> String {
        let mut html = String::new();
        let mut objects = self.images.iter();
        let mut uploaded = 0;
        for character in self.draft.to_html().chars() {
            if character != OBJECT_MARK {
                html.push(character);
                continue;
            }
            match objects.next() {
                Some(OutgoingImage::Inline(_)) => {
                    uploaded += 1;
                    html.push_str(&format!(
                        "<img src=\"../hostedContents/{uploaded}/$value\">"
                    ));
                }
                Some(OutgoingImage::Remote(remote)) => html.push_str(&remote.html()),
                None => {}
            }
        }
        link_code_blocks(&teams_core::emoticon_tags(
            &html,
            crate::emoticons::send_tag,
        ))
    }

    pub fn has_attachments(&self) -> bool {
        !self.images.is_empty() || !self.files.is_empty()
    }

    pub fn extras(&self) -> MessageExtras {
        MessageExtras {
            importance: self.importance.stored(),
            kept: Vec::new(),
            images: self
                .images
                .iter()
                .filter_map(|outgoing| match outgoing {
                    OutgoingImage::Inline(inline) => Some(HostedImage {
                        content_type: inline.image.format.mime_type().to_owned(),
                        bytes: Arc::new(inline.image.bytes.clone()),
                    }),
                    OutgoingImage::Remote(_) => None,
                })
                .collect(),
            files: self
                .files
                .iter()
                .map(|file| file.reference.clone())
                .collect(),
            links_json: self.link_preview.as_ref().map(LinkPreview::links_json),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unsent(text: &str) -> Outgoing {
        Outgoing {
            draft: Draft::plain(text),
            subject: None,
            mentions: Vec::new(),
            reply: None,
            edit: None,
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: MessageImportance::Normal,
            banner: None,
        }
    }

    /// A mention of the `nth` "@Dina" in the text.
    fn dina(message: &Outgoing, nth: usize) -> MentionInput {
        let offset = message.draft.text().match_indices("@Dina").nth(nth);
        MentionInput::user("demo-dina", "Dina")
            .at_offset(&message.draft, offset.map(|(at, _)| at).unwrap())
            .unwrap()
    }

    fn mentioned(message: &Outgoing) -> Vec<usize> {
        let mut cursor = 0;
        message
            .mentions
            .iter()
            .filter_map(|mention| {
                let range = mention.draft_range(&message.draft, cursor)?;
                cursor = range.end;
                Some(range.start)
            })
            .collect()
    }

    #[test]
    fn a_message_taken_back_goes_in_front_of_the_newer_text() {
        let mut withdrawn = unsent("ask @Dina");
        withdrawn.mentions = vec![dina(&withdrawn, 0)];
        withdrawn.subject = Some("Old".to_owned());
        withdrawn.importance = MessageImportance::Urgent;
        let mut later = unsent("@Dina wrote, not @Dina");
        later.mentions = vec![dina(&later, 1)];

        let joined = withdrawn.in_front_of(later);

        assert_eq!(joined.draft.text(), "ask @Dina\n@Dina wrote, not @Dina");
        assert_eq!(mentioned(&joined), [4, 27]);
        assert_eq!(joined.subject.as_deref(), Some("Old"));
        assert_eq!(joined.importance, MessageImportance::Urgent);
    }

    #[test]
    fn an_empty_side_adds_no_line() {
        let text = |a: &str, b: &str| unsent(a).in_front_of(unsent(b)).draft.text().to_owned();
        assert_eq!(text("sent", ""), "sent");
        assert_eq!(text("", "typed"), "typed");
        assert_eq!(text("sent", "  "), "sent");
    }

    #[test]
    fn each_code_block_gets_its_own_teams_marker() {
        let html = "<p>a</p><pre class=\"language-rs\"><code>x</code></pre><pre class=\"language-py\"><code>&lt;pre y</code></pre>";
        let linked = link_code_blocks(html);
        let ids: Vec<&str> = linked
            .split("itemid=\"codeBlockEditor-")
            .skip(1)
            .map(|rest| &rest[..36])
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        for id in &ids {
            assert!(linked.contains(&format!(
                "<p itemtype=\"{}\" id=\"codeBlockEditor-{id}\">&nbsp;</p><pre itemid=\"codeBlockEditor-{id}\" class=",
                teams_core::CODE_BLOCK_ITEMTYPE
            )));
        }
        assert!(linked.contains("&lt;pre y"));
        assert_eq!(link_code_blocks(html), linked);
        assert_eq!(link_code_blocks("<p>no code</p>"), "<p>no code</p>");
    }
}
