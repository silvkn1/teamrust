//! "Undo send", which Teams does not have: a new message waits a moment before it goes out.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use gpui_kit::*;
use store::Store;
use tokio::sync::watch;

pub const UNDO_SEND_KEY: &str = "chat.undo_send_seconds";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UndoSend {
    Off,
    #[default]
    FiveSeconds,
    TenSeconds,
}

impl UndoSend {
    pub const ALL: [UndoSend; 3] = [UndoSend::Off, UndoSend::FiveSeconds, UndoSend::TenSeconds];

    pub fn delay(self) -> Duration {
        Duration::from_secs(match self {
            UndoSend::Off => 0,
            UndoSend::FiveSeconds => 5,
            UndoSend::TenSeconds => 10,
        })
    }

    fn stored(self) -> String {
        self.delay().as_secs().to_string()
    }
}

struct ActiveUndoSend(UndoSend);

impl Global for ActiveUndoSend {}

pub fn load(store: &Store) -> UndoSend {
    let saved = store.meta(UNDO_SEND_KEY).ok().flatten();
    UndoSend::ALL
        .into_iter()
        .find(|choice| Some(choice.stored()) == saved)
        .unwrap_or_default()
}

pub fn install(store: &Store, cx: &mut App) {
    cx.set_global(ActiveUndoSend(load(store)));
}

/// Nothing waits until the choice is read, as in tests.
pub fn current(cx: &App) -> UndoSend {
    cx.try_global::<ActiveUndoSend>()
        .map_or(UndoSend::Off, |active| active.0)
}

pub fn set(value: UndoSend, store: &Store, cx: &mut App) {
    let _ = store.set_meta(UNDO_SEND_KEY, &value.stored());
    cx.set_global(ActiveUndoSend(value));
    cx.refresh_windows();
}

/// The messages that wait or are still being sent. Sending and withdrawing take the same
/// lock, and whoever comes first wins: a message is never both sent and withdrawn.
#[derive(Clone, Default)]
pub struct SendHolds {
    inner: Arc<Mutex<Inner>>,
    changed: Arc<watch::Sender<()>>,
}

#[derive(Default)]
struct Inner {
    holds: HashMap<String, Hold>,
    next: u64,
    /// Holds older than this do not wait for their delay.
    released_up_to: u64,
}

struct Hold {
    conversation: String,
    order: u64,
    claimed: bool,
}

impl Inner {
    fn claim(&mut self, id: &str) -> bool {
        match self.holds.get_mut(id) {
            Some(hold) if !hold.claimed => {
                hold.claimed = true;
                true
            }
            _ => false,
        }
    }

    /// Whether an earlier message of the same chat still has to go first. After a release it
    /// has to be through, so the messages arrive in the order they were written.
    fn behind(&self, conversation: &str, order: u64, released: bool) -> bool {
        self.holds.values().any(|hold| {
            hold.order < order && hold.conversation == conversation && (released || !hold.claimed)
        })
    }
}

impl SendHolds {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Holds a message back for `delay`. `None` when it can go at once, which is not so while
    /// an earlier one of its chat still waits.
    pub fn hold(&self, id: &str, conversation: &str, delay: Duration) -> Option<HeldSend> {
        let mut inner = self.lock();
        let order = inner.next;
        if delay.is_zero() && !inner.behind(conversation, order, false) {
            return None;
        }
        inner.next += 1;
        inner.holds.insert(
            id.to_owned(),
            Hold {
                conversation: conversation.to_owned(),
                order,
                claimed: false,
            },
        );
        Some(HeldSend {
            holds: self.clone(),
            id: id.to_owned(),
            order,
        })
    }

    /// Takes the message for sending. `false` when it was withdrawn or taken before.
    pub fn claim(&self, id: &str) -> bool {
        let claimed = self.lock().claim(id);
        if claimed {
            self.changed.send_replace(());
        }
        claimed
    }

    /// Takes the message back. `false` when it is already on its way.
    pub fn withdraw(&self, id: &str) -> bool {
        let withdrawn = {
            let mut inner = self.lock();
            let waiting = inner.holds.get(id).is_some_and(|hold| !hold.claimed);
            waiting && inner.holds.remove(id).is_some()
        };
        if withdrawn {
            self.changed.send_replace(());
        }
        withdrawn
    }

    /// Whether the message can still be withdrawn.
    pub fn is_held(&self, id: &str) -> bool {
        self.lock().holds.get(id).is_some_and(|hold| !hold.claimed)
    }

    /// Ends every delay that runs now, as before the app quits.
    pub fn release_all(&self) {
        {
            let mut inner = self.lock();
            inner.released_up_to = inner.next;
        }
        self.changed.send_replace(());
    }

    /// Whether no held message waits or is still being sent.
    pub fn is_idle(&self) -> bool {
        self.lock().holds.is_empty()
    }

    /// Returns when the message can no longer be withdrawn.
    pub async fn ended(&self, id: &str) {
        let mut changes = self.changed.subscribe();
        while self.is_held(id) {
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// The answer for a waiting send, or `None` while it has to wait on.
    fn turn(&self, id: &str, order: u64, due: bool) -> Option<bool> {
        let mut inner = self.lock();
        let Some(hold) = inner.holds.get(id).filter(|hold| hold.order == order) else {
            return Some(false);
        };
        if hold.claimed {
            return Some(true);
        }
        let released = order < inner.released_up_to;
        if !(due || released) || inner.behind(&hold.conversation, order, released) {
            return None;
        }
        let claimed = inner.claim(id);
        drop(inner);
        self.changed.send_replace(());
        Some(claimed)
    }
}

/// One held send. Keep it until the message is through: dropping it forgets the message.
pub struct HeldSend {
    holds: SendHolds,
    id: String,
    order: u64,
}

impl HeldSend {
    /// Waits for `elapsed`, a release and the messages before this one. `false` when the
    /// message was withdrawn and must not be sent. Needs no particular runtime.
    pub async fn wait(&self, elapsed: impl Future<Output = ()>) -> bool {
        let mut changes = self.holds.changed.subscribe();
        let mut elapsed = std::pin::pin!(elapsed);
        let mut due = false;
        loop {
            if let Some(send) = self.holds.turn(&self.id, self.order, due) {
                return send;
            }
            tokio::select! {
                () = &mut elapsed, if !due => due = true,
                _ = changes.changed() => {}
            }
        }
    }
}

impl Drop for HeldSend {
    fn drop(&mut self) {
        {
            let mut inner = self.holds.lock();
            if inner
                .holds
                .get(&self.id)
                .is_some_and(|hold| hold.order == self.order)
            {
                inner.holds.remove(&self.id);
            }
        }
        self.holds.changed.send_replace(());
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::TestAppContext;
    use store::Store;

    // Not a glob: `gpui_kit::*` in the parent brings its own `test` attribute.
    use super::{HeldSend, SendHolds, UndoSend, current, install, load, set};

    const DELAY: Duration = Duration::from_secs(5);
    const CHAT: &str = "chat-a";

    fn held(holds: &SendHolds, id: &str, conversation: &str) -> HeldSend {
        match holds.hold(id, conversation, DELAY) {
            Some(held) => held,
            None => panic!("{id} was not held"),
        }
    }

    async fn settle() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn a_claimed_message_can_no_longer_be_withdrawn() {
        let holds = SendHolds::default();
        let _held = held(&holds, "one", CHAT);
        assert!(holds.claim("one"));
        assert!(!holds.withdraw("one"));
        assert!(!holds.claim("one"));
        assert!(!holds.is_held("one"));
        assert!(!holds.is_idle(), "it is still being sent");
    }

    #[test]
    fn a_withdrawn_message_can_no_longer_be_claimed() {
        let holds = SendHolds::default();
        let _held = held(&holds, "one", CHAT);
        assert!(holds.is_held("one"));
        assert!(holds.withdraw("one"));
        assert!(!holds.claim("one"));
        assert!(!holds.withdraw("one"));
        assert!(holds.is_idle());
    }

    #[test]
    fn a_message_without_a_delay_is_not_held() {
        let holds = SendHolds::default();
        assert!(holds.hold("one", CHAT, Duration::ZERO).is_none());
        assert!(holds.is_idle());
    }

    #[test]
    fn a_dropped_send_leaves_nothing_behind() {
        let holds = SendHolds::default();
        drop(held(&holds, "one", CHAT));
        assert!(holds.is_idle());
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_goes_out_when_the_delay_is_over() {
        let holds = SendHolds::default();
        let held = held(&holds, "one", CHAT);
        let started = tokio::time::Instant::now();
        assert!(held.wait(tokio::time::sleep(DELAY)).await);
        assert_eq!(started.elapsed(), DELAY);
        assert!(!holds.withdraw("one"));
    }

    #[tokio::test]
    async fn a_withdrawn_message_is_never_sent() {
        let holds = SendHolds::default();
        let held = held(&holds, "one", CHAT);
        let waiting = tokio::spawn(async move { held.wait(pending()).await });
        settle().await;
        assert!(holds.withdraw("one"));
        assert!(!waiting.await.unwrap());
    }

    #[tokio::test]
    async fn a_message_withdrawn_as_the_delay_ends_is_not_sent() {
        let holds = SendHolds::default();
        let held = held(&holds, "one", CHAT);
        assert!(holds.withdraw("one"));
        assert!(!held.wait(std::future::ready(())).await);
    }

    #[tokio::test]
    async fn releasing_all_sends_what_waits_in_order() {
        let holds = SendHolds::default();
        let first = held(&holds, "one", CHAT);
        let second = held(&holds, "two", CHAT);
        let elsewhere = held(&holds, "three", "chat-b");
        let sent = Arc::new(Mutex::new(Vec::new()));
        let start = |held: HeldSend, name: &'static str| {
            let sent = sent.clone();
            tokio::spawn(async move {
                assert!(held.wait(pending()).await);
                sent.lock().unwrap().push(name);
                held
            })
        };
        let second = start(second, "two");
        let first = start(first, "one");
        let elsewhere = start(elsewhere, "three");
        settle().await;
        assert!(sent.lock().unwrap().is_empty());

        holds.release_all();
        let first = first.await.unwrap();
        let elsewhere = elsewhere.await.unwrap();
        settle().await;
        assert!(!second.is_finished(), "the first is still being sent");
        assert!(!holds.is_held("one"));

        drop(first);
        let second = second.await.unwrap();
        assert_eq!(sent.lock().unwrap().last(), Some(&"two"));
        drop((second, elsewhere));
        assert!(holds.is_idle());
    }

    #[tokio::test]
    async fn a_later_message_waits_for_the_one_before_it() {
        let holds = SendHolds::default();
        let first = held(&holds, "one", CHAT);
        // The setting was switched off meanwhile: still no overtaking.
        let second = match holds.hold("two", CHAT, Duration::ZERO) {
            Some(held) => held,
            None => panic!("the second would overtake the first"),
        };
        let second = tokio::spawn(async move { second.wait(std::future::ready(())).await });
        settle().await;
        assert!(!second.is_finished());
        assert!(holds.claim("one"));
        assert!(second.await.unwrap());
        drop(first);
    }

    #[tokio::test]
    async fn a_withdrawn_message_lets_the_next_one_go() {
        let holds = SendHolds::default();
        let _first = held(&holds, "one", CHAT);
        let second = held(&holds, "two", CHAT);
        let second = tokio::spawn(async move { second.wait(std::future::ready(())).await });
        settle().await;
        assert!(!second.is_finished());
        assert!(holds.withdraw("one"));
        assert!(second.await.unwrap());
    }

    #[tokio::test]
    async fn the_end_of_a_hold_is_announced() {
        let holds = SendHolds::default();
        let _held = held(&holds, "one", CHAT);
        let watching = holds.clone();
        let ended = tokio::spawn(async move { watching.ended("one").await });
        settle().await;
        assert!(!ended.is_finished());
        holds.claim("one");
        ended.await.unwrap();
    }

    #[gpui_kit::test]
    fn the_delay_is_saved_and_read_again(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), UndoSend::FiveSeconds);
        cx.update(|cx| {
            assert_eq!(current(cx), UndoSend::Off);
            install(&store, cx);
            assert_eq!(current(cx), UndoSend::FiveSeconds);
            for delay in UndoSend::ALL {
                set(delay, &store, cx);
                assert_eq!(current(cx), delay);
                assert_eq!(load(&store), delay);
            }
        });
    }
}
