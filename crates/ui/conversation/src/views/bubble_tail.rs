//! The small curved tail of an iOS-style bubble, drawn as a one-color SVG sprite from the atlas.

use app_widgets::chat_look::BubbleStyle;
use gpui_kit::*;

use crate::rows::{Delivery, MessageRow};

pub const BUBBLE_TAIL_TAG: &str = "bubble-tail";
/// How far the tail reaches past the bubble.
pub const TAIL_OUT: f32 = 5.;
const TAIL_WIDTH: f32 = 23.;
const TAIL_HEIGHT: f32 = 18.;
const RIGHT_PATH: &str = "teamrust/bubble-tail-right.svg";
const LEFT_PATH: &str = "teamrust/bubble-tail-left.svg";
const RIGHT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="23" height="18" viewBox="0 0 23 18"><path d="M14 0H18C18 9 19.5 15.5 23 18C17 18.6 11 17.5 6 14Z"/></svg>"#;
const LEFT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="23" height="18" viewBox="0 0 23 18"><path d="M9 0H5C5 9 3.5 15.5 0 18C6 18.6 12 17.5 17 14Z"/></svg>"#;

/// The last bubble of a series has a tail, unless it is compact, a big emoji, deleted, failed
/// or scheduled.
pub fn has_tail(style: BubbleStyle, row: &MessageRow, compact: bool) -> bool {
    style == BubbleStyle::Ios
        && !compact
        && !row.series.has_next
        && !row.deleted
        && row.jumbo.is_none()
        && matches!(row.delivery, Delivery::Delivered | Delivery::Sending)
}

/// Lies over the bubble's bottom corner and takes no room.
pub fn bubble_tail(right: bool, color: Hsla) -> Div {
    let (path, svg) = if right {
        (RIGHT_PATH, RIGHT_SVG)
    } else {
        (LEFT_PATH, LEFT_SVG)
    };
    let place = div()
        .debug_selector(|| BUBBLE_TAIL_TAG.into())
        .absolute()
        .bottom_0()
        .w(px(TAIL_WIDTH))
        .h(px(TAIL_HEIGHT));
    let place = if right {
        place.right(px(-TAIL_OUT))
    } else {
        place.left(px(-TAIL_OUT))
    };
    place.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let drawn = window.paint_svg(
                    bounds,
                    path.into(),
                    Some(svg),
                    TransformationMatrix::unit(),
                    color,
                    cx,
                );
                if let Err(error) = drawn {
                    log::debug!("Bubble tail not drawn: {error}");
                }
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use chrono::Utc;
    use store::MessageImportance;

    use super::*;
    use crate::rows::{Receipt, ScheduledState, Series};

    fn row() -> MessageRow {
        MessageRow {
            key: "k1".to_owned(),
            conversation_id: "c1".to_owned(),
            author: "Dana Demo".to_owned(),
            sender_id: Some("me".to_owned()),
            application_id: None,
            created_at: Utc::now(),
            series: Series::default(),
            time: "09:00".to_owned(),
            day_header: None,
            blocks: Vec::new(),
            jumbo: None,
            edited: false,
            deleted: false,
            reactions: Vec::new(),
            images: Vec::new(),
            local_images: Vec::new(),
            sent_previews: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            meeting_link: None,
            adaptive_cards: Vec::new(),
            subject: None,
            banner: None,
            importance: MessageImportance::Normal,
            new_marker: false,
            reply_root: None,
            delivery: Delivery::Delivered,
            own: true,
            receipt: Receipt::Hidden,
            receipt_label: None,
            forwarded: false,
            translation: None,
            call: None,
        }
    }

    #[test]
    fn only_the_last_plain_bubble_of_a_series_has_a_tail() {
        let tail = |row: &MessageRow| has_tail(BubbleStyle::Ios, row, false);
        let plain = row();
        assert!(tail(&plain));
        assert!(!has_tail(BubbleStyle::Teams, &plain, false));
        assert!(!has_tail(BubbleStyle::Ios, &plain, true));

        let mut middle = row();
        middle.series.has_next = true;
        let mut deleted = row();
        deleted.deleted = true;
        let mut failed = row();
        failed.delivery = Delivery::Failed("offline".into());
        let mut scheduled = row();
        scheduled.delivery = Delivery::Scheduled(ScheduledState::DeliveryFailed);
        let mut jumbo = row();
        jumbo.jumbo = Some(Vec::new());
        for row in [middle, deleted, failed, scheduled, jumbo] {
            assert!(!tail(&row), "{:?}", row.delivery);
        }
    }
}
