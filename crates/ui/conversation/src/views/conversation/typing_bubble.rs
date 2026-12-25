//! The typing indicator grows into the timeline and shrinks away again. The state is plain, the
//! conversation view draws it.

use std::time::{Duration, Instant};

use crate::sidebar_model::Face;
use crate::views::message_appear::ease_out_back;

const ENTER: Duration = Duration::from_millis(220);
const LEAVE: Duration = Duration::from_millis(180);
const SMALL_SCALE: f32 = 0.3;
const ENTER_BACK: f32 = 1.2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Phase {
    Entering(Instant),
    Resting,
    Leaving(Instant),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct TypingBubble {
    conversation_id: String,
    /// The last who typed, still shown while the bubble leaves.
    pub faces: Vec<Face>,
    pub phase: Phase,
    /// The scale the running phase started at.
    from_scale: f32,
    /// The wave of the dots counts from here in every phase, so it does not jump between them.
    pub wave_start: Instant,
}

impl TypingBubble {
    pub fn scale(&self, now: Instant) -> f32 {
        match self.phase {
            Phase::Entering(since) => {
                let progress = progress(since, ENTER, now);
                self.from_scale + (1. - self.from_scale) * ease_out_back(progress, ENTER_BACK)
            }
            Phase::Resting => 1.,
            Phase::Leaving(since) => {
                let progress = progress(since, LEAVE, now);
                self.from_scale + (SMALL_SCALE - self.from_scale) * progress * progress
            }
        }
    }

    pub fn opacity(&self, now: Instant) -> f32 {
        match self.phase {
            Phase::Leaving(since) => 1. - progress(since, LEAVE, now),
            _ => 1.,
        }
    }

    /// From when the dots stay where the layout puts them; `None` while the bubble leaves.
    pub fn rests_from(&self) -> Option<Instant> {
        match self.phase {
            Phase::Entering(since) => Some(since + ENTER),
            Phase::Resting => Some(self.wave_start),
            Phase::Leaving(_) => None,
        }
    }
}

/// The bubble of this frame. `replaced` says that a message of the other side is coming in, which
/// takes the bubble's place.
pub(super) fn advance(
    previous: Option<TypingBubble>,
    conversation_id: &str,
    faces: Vec<Face>,
    replaced: bool,
    animate: bool,
    now: Instant,
) -> Option<TypingBubble> {
    let previous = previous.filter(|bubble| bubble.conversation_id == conversation_id);
    if faces.is_empty() {
        let mut bubble = previous.filter(|_| animate && !replaced)?;
        match bubble.phase {
            Phase::Leaving(since) => {
                return (progress(since, LEAVE, now) < 1.).then_some(bubble);
            }
            Phase::Entering(_) | Phase::Resting => {
                bubble.from_scale = bubble.scale(now);
                bubble.phase = Phase::Leaving(now);
            }
        }
        return Some(bubble);
    }
    let Some(mut bubble) = previous else {
        return Some(TypingBubble {
            conversation_id: conversation_id.to_owned(),
            faces,
            phase: if animate {
                Phase::Entering(now)
            } else {
                Phase::Resting
            },
            from_scale: SMALL_SCALE,
            wave_start: now,
        });
    };
    bubble.faces = faces;
    match bubble.phase {
        Phase::Entering(since) if progress(since, ENTER, now) >= 1. => {
            bubble.phase = Phase::Resting;
        }
        Phase::Leaving(_) => {
            bubble.from_scale = bubble.scale(now);
            bubble.phase = Phase::Entering(now);
        }
        Phase::Entering(_) | Phase::Resting => {}
    }
    Some(bubble)
}

fn progress(since: Instant, duration: Duration, now: Instant) -> f32 {
    (now.saturating_duration_since(since).as_secs_f32() / duration.as_secs_f32()).min(1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mara() -> Vec<Face> {
        vec![Face {
            user_id: Some("demo-mara".to_owned()),
            name: "Mara Lindqvist".to_owned(),
        }]
    }

    fn step(
        previous: Option<TypingBubble>,
        faces: Vec<Face>,
        now: Instant,
    ) -> Option<TypingBubble> {
        advance(previous, "chat", faces, false, true, now)
    }

    fn resting(now: Instant) -> Option<TypingBubble> {
        let entering = step(None, mara(), now);
        step(entering, mara(), now + ENTER)
    }

    #[test]
    fn the_bubble_grows_in_and_then_rests() {
        let now = Instant::now();
        let entering = step(None, mara(), now).expect("bubble");
        assert_eq!(entering.phase, Phase::Entering(now));
        assert!((entering.scale(now) - SMALL_SCALE).abs() < 0.001);
        assert_eq!(entering.rests_from(), Some(now + ENTER));
        let largest = (0..=220)
            .map(|millis| entering.scale(now + Duration::from_millis(millis)))
            .fold(0., f32::max);
        assert!(largest > 1. && largest < 1.1, "{largest}");
        let rested = step(Some(entering), mara(), now + ENTER).expect("bubble");
        assert_eq!(rested.phase, Phase::Resting);
        assert_eq!(rested.wave_start, now);
        assert_eq!(rested.scale(now + ENTER), 1.);
    }

    #[test]
    fn it_shrinks_away_with_the_last_faces_when_the_typing_stops() {
        let now = Instant::now();
        let stopped = now + Duration::from_secs(2);
        let leaving = step(resting(now), Vec::new(), stopped).expect("bubble");
        assert_eq!(leaving.phase, Phase::Leaving(stopped));
        assert_eq!(leaving.faces, mara());
        assert_eq!(leaving.rests_from(), None);
        assert_eq!((leaving.scale(stopped), leaving.opacity(stopped)), (1., 1.));
        let end = stopped + LEAVE;
        assert!((leaving.scale(end) - SMALL_SCALE).abs() < 0.001);
        assert_eq!(leaving.opacity(end), 0.);
        assert_eq!(step(Some(leaving), Vec::new(), end), None);
    }

    #[test]
    fn typing_again_while_leaving_grows_it_back_from_where_it_is() {
        let now = Instant::now();
        let stopped = now + Duration::from_secs(2);
        let leaving = step(resting(now), Vec::new(), stopped);
        let again = stopped + Duration::from_millis(90);
        let scale = leaving.as_ref().expect("bubble").scale(again);
        let back = step(leaving, mara(), again).expect("bubble");
        assert_eq!(back.phase, Phase::Entering(again));
        assert!(scale < 1. && (back.scale(again) - scale).abs() < 0.001);
    }

    #[test]
    fn another_chat_or_an_incoming_message_drops_it_at_once() {
        let now = Instant::now();
        let stopped = now + Duration::from_secs(2);
        assert_eq!(
            advance(resting(now), "other", Vec::new(), false, true, stopped),
            None
        );
        assert_eq!(
            advance(resting(now), "chat", Vec::new(), true, true, stopped),
            None
        );
        let leaving = step(resting(now), Vec::new(), stopped);
        assert_eq!(
            advance(leaving, "chat", Vec::new(), true, true, stopped),
            None
        );
    }

    #[test]
    fn reduced_motion_shows_and_hides_it_without_a_move() {
        let now = Instant::now();
        let bubble = advance(None, "chat", mara(), false, false, now).expect("bubble");
        assert_eq!(bubble.phase, Phase::Resting);
        assert_eq!(
            advance(Some(bubble), "chat", Vec::new(), false, false, now),
            None
        );
    }
}
