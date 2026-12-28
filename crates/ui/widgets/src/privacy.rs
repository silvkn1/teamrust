//! Privacy mode: when it is on. The covering itself is `app_ui_kit::privacy`. It covers the
//! screen; it locks and encrypts nothing.

use std::sync::Arc;

use gpui_kit::*;
use store::Store;

use crate::app_state::{AppEvent, AppState};
use crate::views::shortcuts::TogglePrivacy;

const ON_KEY: &str = "privacy.on";
const ON_SHARE_KEY: &str = "privacy.on_share";

/// Who switched it on, the user or a screen share.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    on: bool,
    by_share: bool,
    sharing: bool,
}

impl Rules {
    pub fn restored(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    pub fn on(self) -> bool {
        self.on
    }

    /// What the next start restores: a share's covering ends with the share.
    pub fn kept(self) -> bool {
        self.on && !self.by_share
    }

    /// The user's switch. It takes over from a share.
    pub fn set(&mut self, on: bool) {
        self.on = on;
        self.by_share = false;
    }

    /// Whether any call shares the screen now. Only a change does something, so a switch-off
    /// during a share holds until the last share ended.
    pub fn share(&mut self, sharing: bool, automatic: bool) {
        if sharing == std::mem::replace(&mut self.sharing, sharing) {
            return;
        }
        if sharing {
            if automatic && !self.on {
                self.on = true;
                self.by_share = true;
            }
        } else if std::mem::take(&mut self.by_share) {
            self.on = false;
        }
    }
}

pub struct Privacy {
    store: Arc<Store>,
    rules: Rules,
    states: Vec<WeakEntity<AppState>>,
    subscriptions: Vec<Subscription>,
}

struct PrivacyHandle(Entity<Privacy>);

impl Global for PrivacyHandle {}

fn handle(cx: &App) -> Option<Entity<Privacy>> {
    cx.try_global::<PrivacyHandle>()
        .map(|handle| handle.0.clone())
}

/// Call before the first window, so a covering kept from the last run shows from the start.
pub fn install(store: Arc<Store>, cx: &mut App) {
    let on = store.meta(ON_KEY).ok().flatten().as_deref() == Some("true");
    app_ui_kit::privacy::set_on(on, cx);
    let privacy = cx.new(|_| Privacy {
        store,
        rules: Rules::restored(on),
        states: Vec::new(),
        subscriptions: Vec::new(),
    });
    cx.set_global(PrivacyHandle(privacy));
    cx.on_action(|_: &TogglePrivacy, cx| {
        // Global actions run under the lock screen too: nobody may uncover a locked app.
        if !app_base::cover::is_locked(cx) {
            set_on(!app_ui_kit::privacy::is_on(cx), cx);
        }
    });
}

/// Follows the screen shares of this org's calls.
pub fn watch(state: &Entity<AppState>, cx: &mut App) {
    let Some(privacy) = handle(cx) else {
        return;
    };
    privacy.update(cx, |privacy, cx| {
        privacy.states.push(state.downgrade());
        let changed = cx.observe(state, |privacy, _, cx| privacy.follow_shares(cx));
        let told = cx.subscribe(state, |privacy, _, _: &AppEvent, cx| {
            privacy.follow_shares(cx)
        });
        privacy.subscriptions.extend([changed, told]);
        privacy.follow_shares(cx);
    });
}

pub fn set_on(on: bool, cx: &mut App) {
    if let Some(privacy) = handle(cx) {
        privacy.update(cx, |privacy, cx| {
            privacy.rules.set(on);
            privacy.apply(cx);
        });
    }
}

pub fn on_while_sharing(store: &Store) -> bool {
    store.meta(ON_SHARE_KEY).ok().flatten().as_deref() != Some("false")
}

pub fn set_on_while_sharing(store: &Store, on: bool) {
    if let Err(error) = store.set_meta(ON_SHARE_KEY, if on { "true" } else { "false" }) {
        log::warn!("privacy: setting not saved: {error:#}");
    }
}

impl Privacy {
    fn follow_shares(&mut self, cx: &mut Context<Self>) {
        let sharing = self
            .states
            .iter()
            .filter_map(WeakEntity::upgrade)
            .any(|state| state.read(cx).sharing_screen());
        // This runs on every change of an org: no database read unless a share began or ended.
        if sharing == self.rules.sharing {
            return;
        }
        let before = self.rules;
        self.rules.share(sharing, on_while_sharing(&self.store));
        if self.rules != before {
            self.apply(cx);
        }
    }

    fn apply(&self, cx: &mut Context<Self>) {
        let kept = if self.rules.kept() { "true" } else { "false" };
        if let Err(error) = self.store.set_meta(ON_KEY, kept) {
            log::warn!("privacy: state not saved: {error:#}");
        }
        if self.rules.on() != app_ui_kit::privacy::is_on(cx) {
            app_ui_kit::privacy::set_on(self.rules.on(), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::TestAppContext;
    use store::Store;

    use super::{Rules, TogglePrivacy, install, on_while_sharing, set_on, set_on_while_sharing};

    #[test]
    fn a_share_covers_the_screen_and_uncovers_it_when_it_ends() {
        let mut rules = Rules::default();
        rules.share(true, true);
        assert!(rules.on());
        assert!(!rules.kept(), "a restart must not keep a share's covering");
        rules.share(false, true);
        assert!(!rules.on());
    }

    #[test]
    fn what_the_user_switched_on_stays_after_the_share() {
        let mut rules = Rules::default();
        rules.set(true);
        rules.share(true, true);
        rules.share(false, true);
        assert!(rules.on() && rules.kept());
    }

    #[test]
    fn switched_off_during_a_share_stays_off_for_that_share_only() {
        let mut rules = Rules::default();
        rules.share(true, true);
        rules.set(false);
        // A second call starts to share while the first still does.
        rules.share(true, true);
        assert!(!rules.on());
        rules.share(false, true);
        assert!(!rules.on());
        rules.share(true, true);
        assert!(rules.on());
    }

    #[test]
    fn without_the_automatic_switch_a_share_changes_nothing() {
        let mut rules = Rules::default();
        rules.share(true, false);
        assert!(!rules.on());
        rules.share(false, false);
        assert!(!rules.on());
    }

    #[gpui_kit::test]
    fn the_key_does_nothing_while_the_app_is_locked(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.update(|cx| install(store, cx));
        cx.update(|cx| app_base::cover::set_locked(cx, true));
        cx.update(|cx| cx.dispatch_action(&TogglePrivacy));
        assert!(!cx.update(|cx| app_ui_kit::privacy::is_on(cx)));
        cx.update(|cx| app_base::cover::set_locked(cx, false));
        cx.update(|cx| cx.dispatch_action(&TogglePrivacy));
        assert!(cx.update(|cx| app_ui_kit::privacy::is_on(cx)));
    }

    #[gpui_kit::test]
    fn the_switch_survives_a_restart(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        assert!(on_while_sharing(&store), "on by default");
        cx.update(|cx| {
            install(store.clone(), cx);
            assert!(!app_ui_kit::privacy::is_on(cx));
            set_on(true, cx);
        });
        cx.update(|cx| {
            app_ui_kit::privacy::set_on(false, cx);
            install(store.clone(), cx);
            assert!(app_ui_kit::privacy::is_on(cx));
            set_on(false, cx);
            install(store.clone(), cx);
            assert!(!app_ui_kit::privacy::is_on(cx));
        });
        set_on_while_sharing(&store, false);
        assert!(!on_while_sharing(&store));
    }
}
