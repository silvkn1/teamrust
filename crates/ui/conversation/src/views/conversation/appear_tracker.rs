use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::views::composer::TypedText;
use crate::views::message_appear::{AppearKind, Appearing};
use crate::views::send_flight::{Flight, Room};

const REPLACEMENT_GRACE: Duration = Duration::from_secs(15);
const SETTLE_MARGIN: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Server,
    Sending,
    Scheduled,
}

pub(super) struct Candidate<'a> {
    pub key: &'a str,
    pub own: bool,
    pub origin: Origin,
    /// A local row that was not sent: no server copy is on its way.
    pub failed: bool,
}

/// The place a local row left for its server copy.
struct Credit {
    key: String,
    since: Instant,
    appearing: Option<Appearing>,
}

/// Marks messages that arrive while the chat is open, never the first paint, a sync or older history. The server copy of a sent message goes on with the animation of the row it replaces.
#[derive(Default)]
pub(super) struct AppearTracker {
    scope: String,
    was_live: bool,
    known: HashSet<String>,
    // In row order, so that server copies take the local rows over in the order they were sent.
    local: Vec<String>,
    unmatched_sending: Vec<String>,
    // Local row to the server copy shown for it.
    claimed: HashMap<String, String>,
    released_credits: Vec<Credit>,
    // Message id to local row, as the server answered; the copy may still be on its way.
    sent: HashMap<String, String>,
    entering: HashMap<String, Appearing>,
    launch: Option<TypedText>,
    room: Rc<RefCell<Room>>,
    // Every message that arrived live, under all its keys, so that none arrives twice.
    seen: HashSet<String>,
    arrived: Vec<String>,
    // Local rows that wait for their send time: their copy arrives like a new message.
    scheduled: HashSet<String>,
}

impl AppearTracker {
    /// The typed text the next own message takes off from.
    pub(super) fn launch_from(&mut self, typed: TypedText) {
        self.launch = Some(typed);
    }

    /// Where the rows of the timeline are, for them to make room for a sent message.
    pub(super) fn room(&self) -> &Rc<RefCell<Room>> {
        &self.room
    }

    /// The animation speed factor of the messages that arrive from now on.
    pub(super) fn set_pace(&mut self, pace: f32) {
        self.room.borrow_mut().set_pace(pace);
    }

    /// The keys of the messages that arrived live since the last call, each message once. A
    /// scheduled one arrives when it is sent.
    pub(super) fn take_arrived(&mut self) -> Vec<String> {
        std::mem::take(&mut self.arrived)
    }

    /// The server has the local row `key` as the message `id`.
    pub(super) fn confirm(&mut self, key: &str, id: &str) {
        self.sent.insert(id.to_owned(), key.to_owned());
    }

    /// The local row `key` was deleted: no server copy takes its place.
    pub(super) fn discard(&mut self, key: &str) {
        self.local.retain(|local| local != key);
        self.unmatched_sending.retain(|sending| sending != key);
        self.released_credits.retain(|credit| credit.key != key);
        self.scheduled.remove(key);
        self.claimed.remove(key);
        if let Some(flight) = self.entering.remove(key).and_then(|row| row.flight) {
            flight.end();
        }
    }

    /// Whether the server copy of the local row `key` is shown, so that the row is not drawn.
    pub(super) fn is_replaced(&self, key: &str) -> bool {
        self.claimed
            .get(key)
            .is_some_and(|copy| self.known.contains(copy))
    }

    pub(super) fn apply(
        &mut self,
        scope: &str,
        live: bool,
        reset: bool,
        rows: &[Candidate],
        now: Instant,
    ) {
        let animate = live && !reset && self.was_live && self.scope == scope;
        if self.scope != scope {
            self.scope = scope.to_owned();
            self.local.clear();
            self.unmatched_sending.clear();
            self.claimed.clear();
            self.released_credits.clear();
            self.sent.clear();
            self.entering.clear();
            self.launch = None;
            self.scheduled.clear();
            self.room.borrow_mut().clear();
        }
        self.was_live = live;
        for row in rows.iter().filter(|row| row.failed) {
            self.unmatched_sending.retain(|sending| sending != row.key);
            self.claimed.remove(row.key);
        }
        let waiting = rows.iter().filter(|row| row.origin == Origin::Scheduled);
        self.scheduled.extend(waiting.map(|row| row.key.to_owned()));
        self.release_departed(rows, now);
        let handed = self.hand_over(rows);
        if animate {
            self.mark_new(rows, &handed, now);
        }
        // A box that its message did not take here must not go to a later one.
        if rows
            .iter()
            .any(|row| row.origin == Origin::Sending && !self.known.contains(row.key))
        {
            self.launch = None;
        }
        self.known = rows.iter().map(|row| row.key.to_owned()).collect();
        self.local = rows
            .iter()
            .filter(|row| row.origin != Origin::Server && !row.failed)
            .map(|row| row.key.to_owned())
            .collect();
        self.entering.retain(|_, appearing| running(appearing, now));
    }

    pub(super) fn entering(&self, now: Instant) -> HashMap<String, Appearing> {
        self.entering
            .iter()
            .filter(|(_, appearing)| running(appearing, now))
            .map(|(key, appearing)| (key.clone(), appearing.clone()))
            .collect()
    }

    fn release_departed(&mut self, rows: &[Candidate], now: Instant) {
        let present: HashSet<&str> = rows.iter().map(|row| row.key).collect();
        let departed: Vec<String> = self
            .local
            .iter()
            .filter(|key| !present.contains(key.as_str()))
            .cloned()
            .collect();
        for key in departed {
            self.unmatched_sending.retain(|sending| sending != &key);
            if self.claimed.remove(&key).is_none() {
                self.released_credits.push(Credit {
                    since: now,
                    appearing: self.entering.remove(&key),
                    key,
                });
            }
        }
        self.released_credits
            .retain(|credit| now.duration_since(credit.since) < REPLACEMENT_GRACE);
    }

    /// Gives the confirmed copies what their local rows had, however and whenever they came in.
    fn hand_over(&mut self, rows: &[Candidate]) -> HashSet<String> {
        let mut handed = HashSet::new();
        for row in rows.iter().filter(|row| row.origin == Origin::Server) {
            let Some(key) = self.sent.remove(row.key) else {
                continue;
            };
            let appearing = self.take_local(&key);
            self.replace(&key, row.key, appearing);
            handed.insert(row.key.to_owned());
        }
        handed
    }

    fn take_local(&mut self, key: &str) -> Option<Appearing> {
        if let Some(index) = self
            .released_credits
            .iter()
            .position(|credit| credit.key == key)
        {
            return self.released_credits.remove(index).appearing;
        }
        self.unmatched_sending.retain(|sending| sending != key);
        self.entering.remove(key)
    }

    /// The row `copy` is the server's version of the local row `key`.
    fn replace(&mut self, key: &str, copy: &str, appearing: Option<Appearing>) {
        // A guess made before the confirmation may have given this copy to another row.
        self.claimed.retain(|_, claimed| claimed != copy);
        if self.local.iter().any(|local| local == key) {
            self.claimed.insert(key.to_owned(), copy.to_owned());
        }
        self.room.borrow_mut().rename(key, copy);
        if self.scheduled.remove(key) && self.seen.insert(copy.to_owned()) {
            self.arrived.push(copy.to_owned());
        }
        if self.seen.contains(key) {
            self.seen.insert(copy.to_owned());
        }
        if let Some(appearing) = appearing {
            self.entering.insert(copy.to_owned(), appearing);
        }
    }

    fn mark_new(&mut self, rows: &[Candidate], handed: &HashSet<String>, now: Instant) {
        let newest_known_server = rows
            .iter()
            .rposition(|row| row.origin == Origin::Server && self.known.contains(row.key));
        let first_new = newest_known_server.map_or(0, |index| index + 1);
        let pace = self.room.borrow().pace();
        for row in &rows[first_new..] {
            if self.known.contains(row.key) || handed.contains(row.key) {
                continue;
            }
            let kind = if row.own {
                AppearKind::Own
            } else {
                AppearKind::Incoming
            };
            let mut flight = None;
            match row.origin {
                Origin::Sending => {
                    self.unmatched_sending.push(row.key.to_owned());
                    if row.own {
                        let typed = self.launch.take();
                        flight = typed.map(|typed| Flight::new(typed, &self.room, now));
                    }
                }
                Origin::Scheduled => {}
                Origin::Server if row.own => {
                    if let Some(replaced) = self.guess_replaced() {
                        if let Some((key, appearing)) = replaced {
                            self.replace(&key, row.key, appearing);
                        }
                        continue;
                    }
                }
                Origin::Server => {}
            }
            let appearing = Appearing {
                kind,
                since: now,
                flight,
                pace,
            };
            self.entering.insert(row.key.to_owned(), appearing);
            if row.origin != Origin::Scheduled && self.seen.insert(row.key.to_owned()) {
                self.arrived.push(row.key.to_owned());
            }
        }
    }

    /// The local row that a new own message is the copy of, while the server has not said so.
    /// `Some(None)`: a copy of one of ours, but it cannot be told of which.
    fn guess_replaced(&mut self) -> Option<Option<(String, Option<Appearing>)>> {
        // A row with a known message id waits for that id.
        let unconfirmed = |key: &String| !self.sent.values().any(|sent| sent == key);
        if let Some(index) = self
            .released_credits
            .iter()
            .position(|credit| unconfirmed(&credit.key))
        {
            let credit = self.released_credits.remove(index);
            return Some(Some((credit.key, credit.appearing)));
        }
        let mut candidates = self.unmatched_sending.iter().filter(|key| unconfirmed(key));
        let key = candidates.next()?.clone();
        if candidates.next().is_some() {
            return Some(None);
        }
        let appearing = self.take_local(&key);
        Some(Some((key, appearing)))
    }
}

fn running(appearing: &Appearing, now: Instant) -> bool {
    match &appearing.flight {
        Some(flight) => flight.airborne(now),
        None => now.duration_since(appearing.since) < appearing.duration() + SETTLE_MARGIN,
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::px;

    use super::*;

    fn server<'a>(key: &'a str, own: bool) -> Candidate<'a> {
        Candidate {
            key,
            own,
            origin: Origin::Server,
            failed: false,
        }
    }

    fn sending(key: &str) -> Candidate<'_> {
        Candidate {
            key,
            own: true,
            origin: Origin::Sending,
            failed: false,
        }
    }

    fn failed(key: &str) -> Candidate<'_> {
        Candidate {
            failed: true,
            ..sending(key)
        }
    }

    fn typed_of(tracker: &AppearTracker, key: &str, now: Instant) -> Option<TypedText> {
        tracker
            .entering(now)
            .get(key)
            .and_then(|appearing| appearing.flight.as_ref())
            .map(Flight::typed)
    }

    fn typed_at(y: f32) -> TypedText {
        TypedText {
            left: px(320.),
            middle: px(y),
            bottom: px(y + 10.),
            right: px(900.),
            lines: 1,
            font_size: px(14.),
        }
    }

    fn keys(tracker: &AppearTracker, now: Instant) -> Vec<(String, AppearKind)> {
        let mut entering: Vec<_> = tracker
            .entering(now)
            .into_iter()
            .map(|(key, appearing)| (key, appearing.kind))
            .collect();
        entering.sort_by(|left, right| left.0.cmp(&right.0));
        entering
    }

    fn opened(rows: &[Candidate], now: Instant) -> AppearTracker {
        let mut tracker = AppearTracker::default();
        tracker.apply("chat", true, false, rows, now);
        tracker
    }

    #[test]
    fn a_scheduled_message_arrives_once_when_it_is_sent() {
        let now = Instant::now();
        let waiting = |key| Candidate {
            origin: Origin::Scheduled,
            ..sending(key)
        };
        let mut tracker = opened(&[server("a", false)], now);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), waiting("s")],
            now,
        );
        assert!(tracker.take_arrived().is_empty());
        let sent = [server("a", false), server("copy", true)];
        tracker.apply("chat", true, false, &sent, now);
        assert_eq!(tracker.take_arrived(), ["copy"]);
        tracker.apply("chat", true, false, &sent, now);
        assert!(tracker.take_arrived().is_empty());
    }

    #[test]
    fn opening_a_chat_animates_nothing() {
        let now = Instant::now();
        let tracker = opened(&[server("a", false), server("b", true)], now);
        assert!(keys(&tracker, now).is_empty());
    }

    #[test]
    fn a_live_message_from_others_slides_in_once() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false)],
            now,
        );
        assert_eq!(
            keys(&tracker, now),
            vec![("b".to_owned(), AppearKind::Incoming)]
        );
        let later = now + Duration::from_secs(1);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false)],
            later,
        );
        assert!(keys(&tracker, later).is_empty());
    }

    #[test]
    fn messages_fetched_while_syncing_or_right_after_do_not_animate() {
        let now = Instant::now();
        let mut tracker = AppearTracker::default();
        tracker.apply("chat", true, false, &[server("a", false)], now);
        tracker.apply(
            "chat",
            false,
            false,
            &[server("a", false), server("b", false)],
            now,
        );
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false), server("c", false)],
            now,
        );
        assert!(keys(&tracker, now).is_empty());
    }

    #[test]
    fn older_history_above_the_known_messages_does_not_animate() {
        let now = Instant::now();
        let mut tracker = opened(&[server("c", false), server("d", false)], now);
        tracker.apply(
            "chat",
            true,
            false,
            &[
                server("a", false),
                server("b", false),
                server("c", false),
                server("d", false),
            ],
            now,
        );
        assert!(keys(&tracker, now).is_empty());
    }

    #[test]
    fn switching_chats_drops_the_baseline() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.apply(
            "other",
            true,
            false,
            &[server("x", false), server("y", false)],
            now,
        );
        assert!(keys(&tracker, now).is_empty());
    }

    #[test]
    fn a_sent_message_animates_as_pending_and_not_again_as_server_copy() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        assert_eq!(
            keys(&tracker, now),
            vec![("local-1".to_owned(), AppearKind::Own)]
        );
        let later = now + Duration::from_secs(1);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("m1", true)],
            later,
        );
        assert!(keys(&tracker, later).is_empty());
    }

    #[test]
    fn a_server_copy_arriving_before_the_pending_row_leaves_takes_its_animation_over() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        let later = now + Duration::from_millis(100);
        for rows in [
            vec![server("a", false), server("m1", true), sending("local-1")],
            vec![server("a", false), server("m1", true)],
        ] {
            tracker.apply("chat", true, false, &rows, later);
            assert_eq!(
                keys(&tracker, later),
                vec![("m1".to_owned(), AppearKind::Own)]
            );
            assert_eq!(tracker.entering(later)["m1"].since, now);
        }
        let settled = now + Duration::from_secs(1);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("m1", true), server("m2", true)],
            settled,
        );
        assert_eq!(
            keys(&tracker, settled),
            vec![("m2".to_owned(), AppearKind::Own)]
        );
    }

    #[test]
    fn a_server_copy_continues_the_running_send_animation() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        let gone = now + Duration::from_millis(50);
        let pending = tracker.entering(now).remove("local-1").expect("pending");
        assert_eq!(
            pending.flight.as_ref().map(Flight::typed),
            Some(typed_at(700.))
        );
        tracker.apply("chat", true, false, &[server("a", false)], gone);
        let later = now + Duration::from_millis(200);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("m1", true)],
            later,
        );
        assert_eq!(
            tracker.entering(later).into_iter().collect::<Vec<_>>(),
            vec![("m1".to_owned(), pending)]
        );
    }

    #[test]
    fn a_second_message_sent_in_flight_ends_the_first_and_keeps_its_own_take_off() {
        let now = Instant::now();
        let next = now + Duration::from_millis(100);
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        let first = tracker.entering(now).remove("local-1").expect("first");
        tracker.launch_from(typed_at(680.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1"), sending("local-2")],
            next,
        );
        assert!(first.flight.expect("flying").done());
        for rows in [
            vec![server("a", false), server("m1", true), sending("local-2")],
            vec![server("a", false), server("m1", true), server("m2", true)],
        ] {
            tracker.apply("chat", true, false, &rows, next);
        }
        let entering = tracker.entering(next);
        assert_eq!(entering.len(), 1);
        assert_eq!(entering["m2"].since, next);
        assert_eq!(typed_of(&tracker, "m2", next), Some(typed_at(680.)));
    }

    #[test]
    fn a_failed_and_deleted_message_leaves_no_place_for_the_next_one() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        for rows in [
            vec![server("a", false), sending("local-1")],
            vec![server("a", false), failed("local-1")],
        ] {
            tracker.apply("chat", true, false, &rows, now);
        }
        tracker.discard("local-1");
        tracker.apply("chat", true, false, &[server("a", false)], now);
        tracker.launch_from(typed_at(680.));
        for rows in [
            vec![server("a", false), sending("local-2")],
            vec![server("a", false)],
            vec![server("a", false), server("m2", true)],
        ] {
            tracker.apply("chat", true, false, &rows, now);
        }
        assert_eq!(typed_of(&tracker, "m2", now), Some(typed_at(680.)));
    }

    #[test]
    fn a_confirmed_copy_that_comes_during_a_sync_takes_the_flight_over() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        tracker.confirm("local-1", "m1");
        tracker.apply(
            "chat",
            false,
            false,
            &[server("a", false), server("m1", true)],
            now,
        );
        assert_eq!(typed_of(&tracker, "m1", now), Some(typed_at(700.)));
    }

    #[test]
    fn a_copy_shown_before_the_answer_takes_the_flight_over_once_confirmed() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        tracker.apply(
            "chat",
            false,
            false,
            &[server("a", false), server("m1", true), sending("local-1")],
            now,
        );
        assert!(!tracker.is_replaced("local-1"));
        tracker.confirm("local-1", "m1");
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("m1", true)],
            now,
        );
        assert_eq!(typed_of(&tracker, "m1", now), Some(typed_at(700.)));
    }

    #[test]
    fn the_second_copy_arriving_first_takes_the_second_flight_and_hides_its_row() {
        let now = Instant::now();
        for confirmed_first in [true, false] {
            let mut tracker = opened(&[server("a", false)], now);
            tracker.launch_from(typed_at(700.));
            tracker.apply(
                "chat",
                true,
                false,
                &[server("a", false), sending("local-1")],
                now,
            );
            tracker.launch_from(typed_at(680.));
            tracker.apply(
                "chat",
                true,
                false,
                &[server("a", false), sending("local-1"), sending("local-2")],
                now,
            );
            let rows = [
                server("a", false),
                server("m2", true),
                sending("local-1"),
                sending("local-2"),
            ];
            if confirmed_first {
                tracker.confirm("local-2", "m2");
                tracker.apply("chat", true, false, &rows, now);
            } else {
                // Which of the two it is cannot be told yet.
                tracker.apply("chat", true, false, &rows, now);
                assert_eq!(typed_of(&tracker, "m2", now), None);
                assert!(!tracker.is_replaced("local-1") && !tracker.is_replaced("local-2"));
                tracker.confirm("local-2", "m2");
                tracker.apply("chat", true, false, &rows, now);
            }
            assert_eq!(typed_of(&tracker, "m2", now), Some(typed_at(680.)));
            assert!(tracker.is_replaced("local-2") && !tracker.is_replaced("local-1"));
        }
    }

    #[test]
    fn a_launch_box_is_used_by_one_message_only() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1"), sending("local-2")],
            now,
        );
        let entering = tracker.entering(now);
        assert_eq!(
            entering["local-1"].flight.as_ref().map(Flight::typed),
            Some(typed_at(700.))
        );
        assert_eq!(entering["local-2"].flight.as_ref().map(Flight::typed), None);
    }

    #[test]
    fn an_incoming_message_does_not_take_the_launch_box() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.launch_from(typed_at(700.));
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false)],
            now,
        );
        assert_eq!(
            tracker.entering(now)["b"]
                .flight
                .as_ref()
                .map(Flight::typed),
            None
        );
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false), sending("local-1")],
            now,
        );
        assert_eq!(
            tracker.entering(now)["local-1"]
                .flight
                .as_ref()
                .map(Flight::typed),
            Some(typed_at(700.))
        );
    }

    #[test]
    fn an_incoming_message_below_a_pending_row_still_animates() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false), sending("local-1")], now);
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false), sending("local-1")],
            now,
        );
        assert_eq!(
            keys(&tracker, now),
            vec![("b".to_owned(), AppearKind::Incoming)]
        );
    }

    #[test]
    fn a_reset_rebuild_never_animates() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        tracker.apply(
            "chat",
            true,
            true,
            &[server("a", false), server("b", false)],
            now,
        );
        assert!(keys(&tracker, now).is_empty());
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), server("b", false), server("c", false)],
            now,
        );
        assert_eq!(
            keys(&tracker, now),
            vec![("c".to_owned(), AppearKind::Incoming)]
        );
    }

    #[test]
    fn a_message_arrives_once_under_all_its_keys() {
        let now = Instant::now();
        let mut tracker = opened(&[server("a", false)], now);
        assert!(tracker.take_arrived().is_empty());
        tracker.apply(
            "chat",
            true,
            false,
            &[server("a", false), sending("local-1")],
            now,
        );
        assert_eq!(tracker.take_arrived(), ["local-1"]);
        tracker.confirm("local-1", "m1");
        for rows in [
            vec![server("a", false), server("m1", true)],
            vec![server("a", false)],
            vec![server("a", false), server("m1", true)],
        ] {
            tracker.apply("chat", true, false, &rows, now);
        }
        assert!(tracker.take_arrived().is_empty());
    }

    #[test]
    fn a_slow_message_is_still_arriving_after_the_normal_one_has_landed() {
        let now = Instant::now();
        let later = now + Duration::from_millis(500);
        for (pace, arriving) in [(1., false), (1.5, true)] {
            let mut tracker = opened(&[server("a", false)], now);
            tracker.set_pace(pace);
            tracker.apply(
                "chat",
                true,
                false,
                &[server("a", false), server("b", false)],
                now,
            );
            assert_eq!(!tracker.entering(later).is_empty(), arriving);
        }
    }

    #[test]
    fn edits_and_reactions_keep_the_key_and_do_not_animate() {
        let now = Instant::now();
        let rows = [server("a", false), server("b", true)];
        let mut tracker = opened(&rows, now);
        tracker.apply("chat", true, false, &rows, now);
        assert!(keys(&tracker, now).is_empty());
    }
}
