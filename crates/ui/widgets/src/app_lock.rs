//! The app lock: when the app is covered, and what opens it again. The cover itself is
//! `views::lock_screen`. It hides the app; it encrypts nothing on the disk.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use app_base::{cover, windows_hello};
use gpui_kit::*;
use store::Store;
use store::app_lock::{
    KEPT_OFF, PIN_ROUNDS, PinHash, PinVault, VaultError, decode_kept, encode_kept, valid_pin,
    wait_after,
};

use crate::app_state::AppState;
use crate::notify::platform;
use crate::views::lock_screen;
use crate::views::shortcuts::LockApp;

const ENABLED_KEY: &str = "lock.enabled";
const AFTER_KEY: &str = "lock.after_minutes";
const SYSTEM_LOCK_KEY: &str = "lock.on_system_lock";
const NEVER: &str = "never";
const DEFAULT_AFTER_MINUTES: u64 = 5;
const TICK: Duration = Duration::from_secs(1);
const DEMO_PIN: &str = "123456";

/// Minutes without input before the lock; `None` is never.
pub const AFTER_CHOICES: [Option<u64>; 5] = [Some(1), Some(5), Some(15), Some(30), None];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Open,
    /// Covered until the keyring said whether there is a PIN.
    Checking,
    Locked,
    /// Covered, and no PIN can be checked: retry or sign out.
    Unavailable,
}

/// What a change of the PIN needs besides the new one.
pub enum Proof {
    Pin(String),
    /// Windows Hello, asked over the window with this handle.
    Hello(isize),
}

pub fn idle_locks(idle: Option<Duration>, after_minutes: Option<u64>) -> bool {
    matches!((idle, after_minutes), (Some(idle), Some(minutes))
        if idle >= Duration::from_secs(minutes * 60))
}

/// The state at start. A PIN in the keyring locks whatever the settings say, so a lost or
/// damaged setting cannot switch the lock off.
pub fn start_state(
    enabled: Option<&str>,
    kept: Result<Option<String>, VaultError>,
) -> (Status, Option<PinHash>) {
    let off = matches!(enabled, None | Some("false"));
    match kept {
        // Turned off by the PIN's owner, maybe in the context that shares this entry.
        Ok(Some(text)) if text == KEPT_OFF => (Status::Open, None),
        Ok(Some(text)) => match decode_kept(&text) {
            Some((hash, _)) => (Status::Locked, Some(hash)),
            None => (Status::Unavailable, None),
        },
        // Without this, a system with no keyring could never open the app, lock or not.
        Ok(None) | Err(_) if off => (Status::Open, None),
        _ => (Status::Unavailable, None),
    }
}

/// What a try with a PIN came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tried {
    /// The count could not be read or saved: nothing was checked.
    NoKeyring,
    /// The PIN is no longer in the keyring.
    Gone,
    /// Another start of the app counted wrong tries meanwhile: wait first.
    Waits(u32),
    Wrong(u32),
    Right,
}

/// Blocks. `seen` is the count this app knows of.
fn try_pin(vault: &dyn PinVault, pin: &str, seen: u32) -> Tried {
    let Ok(kept) = vault.load() else {
        return Tried::NoKeyring;
    };
    let Some((hash, failed)) = kept.as_deref().and_then(decode_kept) else {
        return Tried::Gone;
    };
    if failed > seen && wait_after(failed).is_some() {
        return Tried::Waits(failed);
    }
    let failed = failed.saturating_add(1);
    // Saved before the check, so quitting in between does not undo it.
    if vault.save(&encode_kept(&hash, failed)).is_err() {
        return Tried::NoKeyring;
    }
    if !hash.matches(pin) {
        return Tried::Wrong(failed);
    }
    // The right PIN opens even if the count stays.
    let _ = vault.save(&encode_kept(&hash, 0));
    Tried::Right
}

/// Blocks.
fn reset_tries(vault: &dyn PinVault) {
    if let Ok(Some(kept)) = vault.load()
        && let Some((hash, _)) = decode_kept(&kept)
    {
        let _ = vault.save(&encode_kept(&hash, 0));
    }
}

/// A notice that reports success, which is not shown as an error.
pub fn is_success(notice: &str) -> bool {
    matches!(
        notice,
        "settings.lock.turned_on" | "settings.lock.pin_changed" | "lock.turned_off"
    )
}

pub type SignOut = fn(&Entity<AppState>, &mut App);

pub struct AppLock {
    store: Arc<Store>,
    vault: Arc<dyn PinVault>,
    /// The demo writes no lock setting: its database may be one the user keeps.
    demo: bool,
    rounds: u32,
    status: Status,
    hash: Option<PinHash>,
    failed: u32,
    wait_until: Option<Instant>,
    busy: bool,
    /// A locale key to show under the PIN.
    notice: Option<&'static str>,
    hello: bool,
    titles: HashMap<WindowId, String>,
    /// Windows whose taskbar picture is hidden.
    hidden_previews: HashSet<WindowId>,
    /// Counts the finished changes of the PIN, so the settings form knows when to close.
    done: u64,
    /// A keyring answer that an older load or change still owes is dropped.
    generation: u64,
    last_tick: SystemTime,
    sign_out: SignOut,
}

struct AppLockHandle(Entity<AppLock>);

impl Global for AppLockHandle {}

pub fn handle(cx: &App) -> Option<Entity<AppLock>> {
    cx.try_global::<AppLockHandle>().map(|lock| lock.0.clone())
}

/// Call after `gpui_kit::init` and before the first window: the cover is part of every
/// window's root from then on.
pub fn install(
    store: Arc<Store>,
    vault: Arc<dyn PinVault>,
    demo: bool,
    sign_out: SignOut,
    cx: &mut App,
) -> Entity<AppLock> {
    lock_screen::register(cx);
    cx.on_action(|_: &LockApp, cx| lock_now(cx));
    let lock = cx.new(|cx| {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let ticked = this.update(cx, |this: &mut AppLock, cx| {
                    let idle = app_base::user_activity::system_idle();
                    let session = app_base::user_activity::session_locked();
                    this.tick(idle, session, SystemTime::now(), cx);
                });
                if ticked.is_err() {
                    break;
                }
            }
        })
        .detach();
        AppLock {
            store,
            vault,
            demo,
            rounds: PIN_ROUNDS,
            status: Status::Open,
            hash: None,
            failed: 0,
            wait_until: None,
            busy: false,
            notice: None,
            hello: false,
            titles: HashMap::new(),
            hidden_previews: HashSet::new(),
            done: 0,
            generation: 0,
            last_tick: SystemTime::now(),
            sign_out,
        }
    });
    cx.set_global(AppLockHandle(lock.clone()));
    lock.update(cx, |this, cx| {
        if demo {
            this.save_pin(DEMO_PIN.to_owned(), None, cx);
        } else {
            this.reload(cx);
        }
        let available = cx
            .background_executor()
            .spawn(async { windows_hello::available() });
        cx.spawn(async move |this, cx| {
            let available = available.await;
            this.update(cx, |this, cx| {
                this.hello = available;
                cx.notify();
            })
            .ok();
        })
        .detach();
    });
    lock
}

pub fn lock_now(cx: &mut App) {
    if let Some(lock) = handle(cx) {
        lock.update(cx, |lock, cx| lock.lock(cx));
    }
}

impl AppLock {
    pub fn status(&self) -> Status {
        self.status
    }

    /// A PIN is set, so the app can lock.
    pub fn is_on(&self) -> bool {
        self.hash.is_some()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn notice(&self) -> Option<&'static str> {
        self.notice
    }

    pub fn hello(&self) -> bool {
        self.hello
    }

    pub fn done(&self) -> u64 {
        self.done
    }

    pub fn show_notice(&mut self, key: &'static str, cx: &mut Context<Self>) {
        self.notice = Some(key);
        cx.notify();
    }

    pub fn clear_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }

    /// The pause that goes with this many wrong tries. A restart starts it over, so no
    /// change of the clock can shorten it.
    fn pause(&mut self, failed: u32) {
        self.failed = failed;
        self.wait_until = wait_after(failed).map(|wait| Instant::now() + wait);
    }

    fn set_enabled(&self, on: bool) {
        if !self.demo {
            self.save(ENABLED_KEY, if on { "true" } else { "false" });
        }
    }

    pub fn sign_out_hook(&self) -> SignOut {
        self.sign_out
    }

    pub fn wait_left(&self) -> Option<Duration> {
        self.wait_until
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .filter(|left| !left.is_zero())
    }

    pub fn after_minutes(&self) -> Option<u64> {
        match self.store.meta(AFTER_KEY).ok().flatten().as_deref() {
            Some(NEVER) => None,
            saved => Some(
                saved
                    .and_then(|text| text.parse().ok())
                    .filter(|minutes| AFTER_CHOICES.contains(&Some(*minutes)))
                    .unwrap_or(DEFAULT_AFTER_MINUTES),
            ),
        }
    }

    pub fn set_after_minutes(&mut self, minutes: Option<u64>, cx: &mut Context<Self>) {
        let text = minutes.map_or_else(|| NEVER.to_owned(), |minutes| minutes.to_string());
        self.save(AFTER_KEY, &text);
        cx.notify();
    }

    pub fn on_system_lock(&self) -> bool {
        self.store.meta(SYSTEM_LOCK_KEY).ok().flatten().as_deref() != Some("0")
    }

    pub fn set_on_system_lock(&mut self, on: bool, cx: &mut Context<Self>) {
        self.save(SYSTEM_LOCK_KEY, if on { "1" } else { "0" });
        cx.notify();
    }

    fn save(&self, key: &str, value: &str) {
        if let Err(error) = self.store.set_meta(key, value) {
            log::warn!("app lock setting not saved: {error}");
        }
    }

    pub fn lock(&mut self, cx: &mut Context<Self>) {
        if self.status == Status::Open && self.hash.is_some() {
            self.notice = None;
            self.set_status(Status::Locked, cx);
        }
    }

    fn tick(
        &mut self,
        idle: Option<Duration>,
        session_locked: bool,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) {
        // A computer that slept did not tick: the gap counts as time without input.
        let gap = now.duration_since(self.last_tick).ok();
        self.last_tick = now;
        let after = self.after_minutes();
        if idle_locks(idle, after)
            || idle_locks(gap, after)
            || (session_locked && self.on_system_lock())
        {
            self.lock(cx);
        }
        if self.wait_until.is_some() {
            if self.wait_left().is_none() {
                self.wait_until = None;
            }
            cx.notify();
        }
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cover::set_locked(cx, status != Status::Open);
        cx.notify();
        // The window that asked is still borrowed here.
        let this = cx.entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| this.cover_windows(cx));
            cx.refresh_windows();
        });
    }

    /// Minimized windows do not draw, so their titles are changed here, not by the cover.
    fn cover_windows(&mut self, cx: &mut Context<Self>) {
        let locked = self.status != Status::Open;
        for handle in cx.windows() {
            handle
                .update(cx, |_, window, _| {
                    if locked {
                        self.hide_title(window);
                        return;
                    }
                    if self.hidden_previews.remove(&handle.window_id())
                        && let Some(native) = platform::native_handle(window)
                    {
                        platform::set_previews_hidden(native, false);
                    }
                    if let Some(title) = self.titles.remove(&handle.window_id()) {
                        window.set_window_title(&title);
                    }
                })
                .ok();
        }
        if !locked {
            self.titles.clear();
            self.hidden_previews.clear();
        }
    }

    pub(crate) fn hide_title(&mut self, window: &mut Window) {
        if self
            .hidden_previews
            .insert(window.window_handle().window_id())
            && let Some(native) = platform::native_handle(window)
        {
            platform::set_previews_hidden(native, true);
        }
        let title = window.window_title();
        let name = app_base::app_name();
        if title != name.as_ref() {
            if !title.is_empty() {
                self.titles
                    .insert(window.window_handle().window_id(), title);
            }
            window.set_window_title(&name);
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.notice = None;
        self.set_status(Status::Checking, cx);
        let vault = self.vault.clone();
        let load = cx.background_executor().spawn(async move { vault.load() });
        cx.spawn(async move |this, cx| {
            let kept = load.await;
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.loaded(kept, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn loaded(&mut self, kept: Result<Option<String>, VaultError>, cx: &mut Context<Self>) {
        if matches!(&kept, Ok(Some(text)) if text == KEPT_OFF) {
            self.pause(0);
            self.set_enabled(false);
        }
        if let Ok(Some(text)) = &kept
            && let Some((_, failed)) = decode_kept(text)
        {
            self.pause(failed);
        }
        let enabled = self.store.meta(ENABLED_KEY).ok().flatten();
        let (status, hash) = start_state(enabled.as_deref(), kept);
        // Each context has its own database: the one in use learns that the lock is on.
        if hash.is_some() {
            self.set_enabled(true);
        }
        self.hash = hash;
        self.set_status(status, cx);
    }

    /// Runs `then` if `pin` is the right one. A wrong one counts towards the pause.
    fn check_pin(
        &mut self,
        pin: String,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.busy || self.wait_left().is_some() || self.hash.is_none() {
            return;
        }
        if !valid_pin(&pin) {
            return self.show_notice("settings.lock.pin_rule", cx);
        }
        self.busy = true;
        self.notice = None;
        cx.notify();
        let (vault, seen) = (self.vault.clone(), self.failed);
        let check = cx
            .background_executor()
            .spawn(async move { try_pin(vault.as_ref(), &pin, seen) });
        cx.spawn(async move |this, cx| {
            let tried = check.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match tried {
                    Tried::Right => {
                        this.pause(0);
                        then(this, cx);
                    }
                    Tried::Wrong(failed) => {
                        this.pause(failed);
                        this.notice = Some("lock.wrong_pin");
                    }
                    Tried::Waits(failed) => this.pause(failed),
                    Tried::NoKeyring => this.notice = Some("lock.keyring_failed"),
                    Tried::Gone => this.reload(cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn check_hello(
        &mut self,
        window: isize,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.busy || !self.hello {
            return;
        }
        self.busy = true;
        self.notice = None;
        cx.notify();
        let message = crate::i18n::tr("lock.hello_message");
        let vault = self.vault.clone();
        let check = cx.background_executor().spawn(async move {
            let verified = windows_hello::verify(window, &message);
            if verified {
                reset_tries(vault.as_ref());
            }
            verified
        });
        cx.spawn(async move |this, cx| {
            let verified = check.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if verified {
                    this.pause(0);
                    then(this, cx);
                } else {
                    this.notice = Some("lock.hello_cancelled");
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn prove(
        &mut self,
        proof: Proof,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        match proof {
            Proof::Pin(pin) => self.check_pin(pin, cx, then),
            Proof::Hello(window) => self.check_hello(window, cx, then),
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        if self.status == Status::Locked {
            self.set_status(Status::Open, cx);
        }
    }

    pub fn unlock(&mut self, proof: Proof, cx: &mut Context<Self>) {
        if self.status == Status::Locked {
            self.prove(proof, cx, Self::open);
        }
    }

    /// The first PIN. With a PIN already set, `change_pin` is the only way.
    pub fn turn_on(&mut self, pin: String, cx: &mut Context<Self>) {
        if self.status == Status::Open && self.hash.is_none() && valid_pin(&pin) {
            self.save_pin(pin, Some("settings.lock.turned_on"), cx);
        }
    }

    pub fn change_pin(&mut self, proof: Proof, pin: String, cx: &mut Context<Self>) {
        if self.status == Status::Open && valid_pin(&pin) {
            self.prove(proof, cx, move |this, cx| {
                this.save_pin(pin, Some("settings.lock.pin_changed"), cx)
            });
        }
    }

    pub fn turn_off(&mut self, proof: Proof, cx: &mut Context<Self>) {
        if self.status != Status::Open {
            return;
        }
        self.prove(proof, cx, Self::turn_off_proven);
    }

    fn turn_off_proven(&mut self, cx: &mut Context<Self>) {
        let this = self;
        this.busy = true;
        this.generation += 1;
        // Off first: quitting in between leaves the PIN, which still locks.
        this.set_enabled(false);
        let vault = this.vault.clone();
        // Not deleted: the other context's database still says that the lock is on.
        let save = cx
            .background_executor()
            .spawn(async move { vault.save(KEPT_OFF) });
        cx.spawn(async move |this, cx| {
            let saved = save.await;
            this.update(cx, |this, cx| {
                if saved.is_err() {
                    return this.read_again(false, cx);
                }
                this.busy = false;
                this.hash = None;
                this.pause(0);
                this.notice = Some("lock.turned_off");
                this.done += 1;
                // It may have locked meanwhile, and there is no PIN to open it.
                if this.status != Status::Open {
                    this.set_status(Status::Open, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// After a change of the keyring that failed, or answered too late and may still land:
    /// reads the entry again and adopts what is there.
    fn read_again(&mut self, saving: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.busy = true;
        let vault = self.vault.clone();
        let load = cx.background_executor().spawn(async move { vault.load() });
        cx.spawn(async move |this, cx| {
            let kept = load.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if this.generation == generation {
                    this.adopt(kept, saving, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn adopt(
        &mut self,
        kept: Result<Option<String>, VaultError>,
        saving: bool,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some("lock.pin_unsure");
        // Unreadable: the next try of a PIN reads the entry itself.
        let Ok(kept) = kept else {
            return;
        };
        if let Some((hash, failed)) = kept.as_deref().and_then(decode_kept) {
            self.hash = Some(hash);
            self.pause(failed);
            // After a failed turn-off the setting stays: the PIN in the keyring locks anyway.
            if saving {
                self.set_enabled(true);
            }
            return;
        }
        let enabled = self.store.meta(ENABLED_KEY).ok().flatten();
        let (status, hash) = start_state(enabled.as_deref(), Ok(kept.clone()));
        self.hash = hash;
        if kept.as_deref() == Some(KEPT_OFF) {
            self.pause(0);
            self.set_enabled(false);
        }
        if self.status != Status::Open {
            self.set_status(status, cx);
        }
    }

    fn save_pin(&mut self, pin: String, success: Option<&'static str>, cx: &mut Context<Self>) {
        self.generation += 1;
        self.busy = true;
        self.notice = None;
        cx.notify();
        let (vault, rounds) = (self.vault.clone(), self.rounds);
        let save = cx.background_executor().spawn(async move {
            let hash = PinHash::new(&pin, rounds).ok_or(VaultError)?;
            vault.save(&hash.encode())?;
            Ok::<_, VaultError>(hash)
        });
        cx.spawn(async move |this, cx| {
            let saved = save.await;
            this.update(cx, |this, cx| {
                match saved {
                    Ok(hash) => {
                        this.busy = false;
                        this.hash = Some(hash);
                        this.pause(0);
                        this.set_enabled(true);
                        this.notice = success;
                        this.done += u64::from(success.is_some());
                    }
                    Err(VaultError) => this.read_again(true, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn use_fast_hashes(&mut self) {
        self.rounds = 1;
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::v1::test;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use gpui_kit::base::Root;
    use gpui_kit::*;
    use store::Store;
    use store::app_lock::{MemoryVault, PinHash, PinVault, VaultError};

    use super::{
        AppLock, Proof, Status, Tried, idle_locks, install, lock_now, start_state, try_pin,
    };

    actions!(app_lock_test, [Probe]);

    struct Content {
        focus: FocusHandle,
        probed: usize,
    }

    impl Render for Content {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .debug_selector(|| "secret-content".into())
                .track_focus(&self.focus)
                .size_full()
                .on_action(cx.listener(|this, _: &Probe, _, _| this.probed += 1))
                .child("secret message")
        }
    }

    fn start(
        cx: &mut TestAppContext,
        vault: MemoryVault,
        enabled: Option<&str>,
    ) -> Entity<AppLock> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        if let Some(enabled) = enabled {
            store.set_meta("lock.enabled", enabled).unwrap();
        }
        let lock = cx.update(|cx| {
            gpui_kit::init(cx);
            install(store, Arc::new(vault), false, |_, _| {}, cx)
        });
        lock.update(cx, |lock, _| lock.use_fast_hashes());
        cx.run_until_parked();
        lock
    }

    fn with_pin(pin: &str) -> MemoryVault {
        let vault = MemoryVault::default();
        vault.save(&PinHash::new(pin, 1).unwrap().encode()).unwrap();
        vault
    }

    fn status(lock: &Entity<AppLock>, cx: &mut TestAppContext) -> Status {
        lock.read_with(cx, |lock, _| lock.status())
    }

    fn enter(lock: &Entity<AppLock>, pin: &str, cx: &mut TestAppContext) {
        let pin = Proof::Pin(pin.to_owned());
        lock.update(cx, |lock, cx| lock.unlock(pin, cx));
        cx.run_until_parked();
    }

    #[test]
    fn the_lock_starts_on_idle_at_the_chosen_minutes_and_not_before() {
        let secs = |secs| Some(Duration::from_secs(secs));
        assert!(!idle_locks(secs(299), Some(5)));
        assert!(idle_locks(secs(300), Some(5)));
        assert!(!idle_locks(secs(86_400), None));
        assert!(!idle_locks(None, Some(1)));
    }

    #[test]
    fn a_pin_in_the_keyring_locks_whatever_the_settings_say() {
        let kept = PinHash::new("482915", 1).unwrap().encode();
        for setting in [None, Some("false"), Some("true"), Some("garbage")] {
            let (status, _) = start_state(setting, Ok(Some(kept.clone())));
            assert_eq!(status, Status::Locked, "{setting:?}");
        }
        for setting in [Some("true"), Some("garbage")] {
            for kept in [Ok(None), Err(VaultError)] {
                assert_eq!(start_state(setting, kept).0, Status::Unavailable);
            }
        }
        assert_eq!(start_state(None, Ok(None)).0, Status::Open);
        assert_eq!(start_state(Some("false"), Err(VaultError)).0, Status::Open);
        let damaged = start_state(None, Ok(Some("damaged".to_owned())));
        assert_eq!(damaged.0, Status::Unavailable);
    }

    #[gpui_kit::test]
    fn a_keyring_error_stays_locked(cx: &mut TestAppContext) {
        let lock = start(cx, MemoryVault::broken(), Some("true"));
        assert_eq!(status(&lock, cx), Status::Unavailable);
        enter(&lock, "482915", cx);
        assert_eq!(status(&lock, cx), Status::Unavailable);
        assert!(cx.update(|cx| app_base::cover::is_locked(cx)));
    }

    #[gpui_kit::test]
    fn the_content_is_not_rendered_and_gets_no_keys_while_locked(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), Some("true"));
        cx.update(|cx| cx.bind_keys([KeyBinding::new("ctrl-p", Probe, None)]));
        let mut content = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Content {
                focus: cx.focus_handle(),
                probed: 0,
            });
            content = Some(view.clone());
            Root::new(view, window, cx)
        });
        let content = content.unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("secret-content").is_none());
        assert!(cx.debug_bounds("app-lock-screen").is_some());
        cx.simulate_keystrokes("ctrl-p");
        assert_eq!(content.read_with(cx, |content, _| content.probed), 0);

        cx.simulate_keystrokes("4 8 2 9 1 5 enter");
        cx.run_until_parked();
        assert_eq!(status(&lock, cx), Status::Open);
        assert!(cx.debug_bounds("app-lock-screen").is_none());
        assert!(cx.debug_bounds("secret-content").is_some());

        cx.update(|_, cx| lock_now(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("secret-content").is_none());
    }

    #[gpui_kit::test]
    fn tab_reaches_the_buttons_and_enter_presses_them(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), Some("true"));
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Content {
                focus: cx.focus_handle(),
                probed: 0,
            });
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        // Tab leaves the PIN field for "Unlock"; Enter presses it with the digits typed.
        cx.simulate_keystrokes("4 8 2 9 1 5 tab enter");
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert_eq!(status(&lock, cx), Status::Open);
    }

    #[gpui_kit::test]
    fn five_wrong_tries_pause_even_the_right_pin(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), Some("true"));
        for _ in 0..4 {
            enter(&lock, "000000", cx);
        }
        assert_eq!(lock.read_with(cx, |lock, _| lock.wait_left()), None);
        enter(&lock, "000000", cx);
        let left = lock.read_with(cx, |lock, _| lock.wait_left()).unwrap();
        assert!(left > Duration::from_secs(25) && left <= Duration::from_secs(30));
        enter(&lock, "482915", cx);
        assert_eq!(status(&lock, cx), Status::Locked);

        // The next start reads the count and pauses again, whatever the clock says.
        let (store, vault) = lock.read_with(cx, |lock, _| (lock.store.clone(), lock.vault.clone()));
        let again = cx.update(|cx| install(store, vault, false, |_, _| {}, cx));
        cx.run_until_parked();
        assert!(again.read_with(cx, |lock, _| lock.wait_left()).is_some());
    }

    #[test]
    fn a_count_that_cannot_be_saved_means_no_check() {
        let vault = with_pin("482915");
        vault.set_read_only(true);
        assert_eq!(try_pin(&vault, "482915", 0), Tried::NoKeyring);
        vault.set_read_only(false);
        assert_eq!(try_pin(&vault, "000000", 0), Tried::Wrong(1));
        assert_eq!(try_pin(&vault, "482915", 1), Tried::Right);
        assert_eq!(try_pin(&vault, "000000", 0), Tried::Wrong(1));
    }

    #[test]
    fn tries_counted_by_another_start_pause_before_the_next_check() {
        let vault = with_pin("482915");
        for tries in 0..5 {
            assert_eq!(try_pin(&vault, "000000", tries), Tried::Wrong(tries + 1));
        }
        assert_eq!(try_pin(&vault, "482915", 0), Tried::Waits(5));
    }

    #[gpui_kit::test]
    fn a_found_pin_marks_the_database_in_use(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), None);
        let enabled = lock.read_with(cx, |lock, _| lock.store.meta("lock.enabled").unwrap());
        assert_eq!(enabled.as_deref(), Some("true"));
    }

    #[gpui_kit::test]
    fn a_long_gap_between_two_ticks_locks(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), Some("true"));
        enter(&lock, "482915", cx);
        let now = SystemTime::now();
        lock.update(cx, |lock, cx| lock.tick(None, false, now, cx));
        let soon = now + Duration::from_secs(299);
        lock.update(cx, |lock, cx| lock.tick(None, false, soon, cx));
        assert_eq!(status(&lock, cx), Status::Open);
        let later = soon + Duration::from_secs(300);
        lock.update(cx, |lock, cx| lock.tick(None, false, later, cx));
        assert_eq!(status(&lock, cx), Status::Locked);
    }

    #[gpui_kit::test]
    fn turning_off_opens_an_app_that_locked_meanwhile(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), Some("true"));
        enter(&lock, "482915", cx);
        lock.update(cx, |lock, cx| {
            lock.turn_off(Proof::Pin("482915".to_owned()), cx);
            lock.lock(cx);
        });
        cx.run_until_parked();
        assert_eq!(status(&lock, cx), Status::Open);
        assert!(!lock.read_with(cx, |lock, _| lock.is_on()));
    }

    /// A keyring whose writes answer too late: they count as failed and land afterwards.
    #[derive(Default)]
    struct SlowVault {
        inner: MemoryVault,
        slow: AtomicBool,
        /// The read after the slow write is still too early for it and fails.
        unreadable: AtomicBool,
        late: Mutex<Option<String>>,
    }

    impl SlowVault {
        fn land(&self) {
            if let Some(late) = self.late.lock().unwrap().take() {
                self.inner.save(&late).unwrap();
            }
        }
    }

    impl PinVault for SlowVault {
        fn load(&self) -> Result<Option<String>, VaultError> {
            let pending = self.late.lock().unwrap().is_some();
            if pending && self.unreadable.load(Ordering::Relaxed) {
                return Err(VaultError);
            }
            // The read waits for the write that holds the keyring.
            self.land();
            self.inner.load()
        }

        fn save(&self, encoded: &str) -> Result<(), VaultError> {
            if self.slow.load(Ordering::Relaxed) {
                *self.late.lock().unwrap() = Some(encoded.to_owned());
                return Err(VaultError);
            }
            self.inner.save(encoded)
        }

        fn delete(&self) -> Result<(), VaultError> {
            self.inner.delete()
        }
    }

    fn start_with(
        cx: &mut TestAppContext,
        vault: Arc<dyn PinVault>,
        store: Arc<Store>,
    ) -> Entity<AppLock> {
        let lock = cx.update(|cx| install(store, vault, false, |_, _| {}, cx));
        lock.update(cx, |lock, _| lock.use_fast_hashes());
        cx.run_until_parked();
        lock
    }

    fn slow_vault(
        cx: &mut TestAppContext,
        pin: Option<&str>,
        unreadable: bool,
    ) -> (Arc<SlowVault>, Arc<Store>, Entity<AppLock>) {
        cx.update(gpui_kit::init);
        let vault = Arc::new(SlowVault::default());
        if let Some(pin) = pin {
            vault
                .inner
                .save(&PinHash::new(pin, 1).unwrap().encode())
                .unwrap();
        }
        vault.unreadable.store(unreadable, Ordering::Relaxed);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let lock = start_with(cx, vault.clone(), store.clone());
        if let Some(pin) = pin {
            enter(&lock, pin, cx);
        }
        (vault, store, lock)
    }

    fn told(lock: &Entity<AppLock>, cx: &mut TestAppContext) -> Option<&'static str> {
        lock.read_with(cx, |lock, _| lock.notice())
    }

    #[gpui_kit::test]
    fn a_turn_on_that_lands_late_locks_with_the_pin_that_was_typed(cx: &mut TestAppContext) {
        for unreadable in [false, true] {
            let (vault, store, lock) = slow_vault(cx, None, unreadable);
            vault.slow.store(true, Ordering::Relaxed);
            lock.update(cx, |lock, cx| lock.turn_on("482915".to_owned(), cx));
            cx.run_until_parked();
            assert_eq!(told(&lock, cx), Some("lock.pin_unsure"));
            assert_eq!(lock.read_with(cx, |lock, _| lock.is_on()), !unreadable);
            vault.slow.store(false, Ordering::Relaxed);
            vault.land();
            let again = start_with(cx, vault.clone(), store);
            assert_eq!(status(&again, cx), Status::Locked);
            enter(&again, "482915", cx);
            assert_eq!(status(&again, cx), Status::Open);
        }
    }

    #[gpui_kit::test]
    fn a_change_that_lands_late_is_adopted_or_opens_with_the_new_pin(cx: &mut TestAppContext) {
        for unreadable in [false, true] {
            let (vault, _, lock) = slow_vault(cx, Some("482915"), unreadable);
            // The check of the old PIN saves the count; only the save of the new one is slow.
            let proof = Proof::Pin("482915".to_owned());
            lock.update(cx, |lock, cx| {
                let slow = vault.clone();
                lock.prove(proof, cx, move |this, cx| {
                    slow.slow.store(true, Ordering::Relaxed);
                    this.save_pin("222222".to_owned(), None, cx);
                });
            });
            cx.run_until_parked();
            assert_eq!(told(&lock, cx), Some("lock.pin_unsure"));
            vault.slow.store(false, Ordering::Relaxed);
            vault.land();
            cx.update(lock_now);
            enter(&lock, "222222", cx);
            assert_eq!(status(&lock, cx), Status::Open, "unreadable: {unreadable}");
        }
    }

    #[gpui_kit::test]
    fn a_turn_off_that_lands_late_never_locks_the_owner_out(cx: &mut TestAppContext) {
        for unreadable in [false, true] {
            let (vault, store, lock) = slow_vault(cx, Some("482915"), unreadable);
            let proof = Proof::Pin("482915".to_owned());
            lock.update(cx, |lock, cx| {
                let slow = vault.clone();
                lock.prove(proof, cx, move |this, cx| {
                    slow.slow.store(true, Ordering::Relaxed);
                    this.turn_off_proven(cx);
                });
            });
            cx.run_until_parked();
            assert_eq!(told(&lock, cx), Some("lock.pin_unsure"));
            let enabled = store.meta("lock.enabled").unwrap();
            assert_eq!(enabled.as_deref(), Some("false"), "not written back");
            assert_eq!(lock.read_with(cx, |lock, _| lock.is_on()), unreadable);
            vault.slow.store(false, Ordering::Relaxed);
            vault.land();
            cx.update(lock_now);
            // Still covered only where the app does not know yet; any try then finds it off.
            if status(&lock, cx) == Status::Locked {
                enter(&lock, "482915", cx);
            }
            assert_eq!(status(&lock, cx), Status::Open);
            let again = start_with(cx, vault.clone(), store);
            assert_eq!(status(&again, cx), Status::Open);
        }
    }

    #[gpui_kit::test]
    fn turned_off_in_one_context_opens_the_other_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // One keyring entry, a database for each context.
        let vault = Arc::new(SlowVault::default());
        let work = Arc::new(Store::open_in_memory().unwrap());
        let personal = Arc::new(Store::open_in_memory().unwrap());
        let lock = start_with(cx, vault.clone(), work.clone());
        lock.update(cx, |lock, cx| lock.turn_on("482915".to_owned(), cx));
        cx.run_until_parked();
        let other = start_with(cx, vault.clone(), personal.clone());
        enter(&other, "482915", cx);
        other.update(cx, |lock, cx| {
            lock.turn_off(Proof::Pin("482915".to_owned()), cx)
        });
        cx.run_until_parked();
        assert_eq!(work.meta("lock.enabled").unwrap().as_deref(), Some("true"));
        let back = start_with(cx, vault.clone(), work.clone());
        assert_eq!(status(&back, cx), Status::Open);
        assert!(!back.read_with(cx, |lock, _| lock.is_on()));
        assert_eq!(work.meta("lock.enabled").unwrap().as_deref(), Some("false"));
        // A lost entry is not a turned-off one.
        work.set_meta("lock.enabled", "true").unwrap();
        vault.inner.delete().unwrap();
        let lost = start_with(cx, vault.clone(), work);
        assert_eq!(status(&lost, cx), Status::Unavailable);
    }

    #[gpui_kit::test]
    fn changing_or_removing_the_pin_needs_the_current_one(cx: &mut TestAppContext) {
        let lock = start(cx, with_pin("482915"), Some("true"));
        enter(&lock, "482915", cx);
        lock.update(cx, |lock, cx| lock.turn_on("111111".to_owned(), cx));
        lock.update(cx, |lock, cx| {
            lock.change_pin(Proof::Pin("000000".to_owned()), "222222".to_owned(), cx)
        });
        cx.run_until_parked();
        lock.update(cx, |lock, cx| {
            lock.turn_off(Proof::Pin("000000".to_owned()), cx)
        });
        cx.run_until_parked();
        assert!(lock.read_with(cx, |lock, _| lock.is_on()));
        cx.update(lock_now);
        enter(&lock, "482915", cx);
        assert_eq!(status(&lock, cx), Status::Open);
        lock.update(cx, |lock, cx| {
            lock.turn_off(Proof::Pin("482915".to_owned()), cx)
        });
        cx.run_until_parked();
        assert!(!lock.read_with(cx, |lock, _| lock.is_on()));
        cx.update(lock_now);
        assert_eq!(status(&lock, cx), Status::Open);
    }
}
