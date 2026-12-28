//! Motion and sound of our own, which Teams does not know: kept in the local database.

use std::time::Duration;

use gpui_kit::*;
use store::Store;

use crate::app_state::AppState;
use crate::data::{self, PresenceKind};
use crate::i18n::tr;
use crate::notify::{platform, sound_cache};
use crate::views::app_hooks;

const SPEED_KEY: &str = "animation.speed";
const CELEBRATION_KEY: &str = "effects.celebration";
const SEND_SOUND_KEY: &str = "sound.send";
/// Linux answers with its reduced-motion setting a moment after start, and the answer is dropped
/// once the app has set the flag itself.
const SYSTEM_ANSWER: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationSpeed {
    Slow,
    #[default]
    Normal,
    Fast,
    Off,
}

impl AnimationSpeed {
    pub const ALL: [AnimationSpeed; 4] = [
        AnimationSpeed::Slow,
        AnimationSpeed::Normal,
        AnimationSpeed::Fast,
        AnimationSpeed::Off,
    ];

    fn key(self) -> &'static str {
        match self {
            AnimationSpeed::Slow => "slow",
            AnimationSpeed::Normal => "normal",
            AnimationSpeed::Fast => "fast",
            AnimationSpeed::Off => "off",
        }
    }

    /// How long a motion takes, as a factor of its normal time. `Off` needs none: it stops motion.
    pub fn factor(self) -> f32 {
        match self {
            AnimationSpeed::Slow => 1.5,
            AnimationSpeed::Normal | AnimationSpeed::Off => 1.,
            AnimationSpeed::Fast => 0.6,
        }
    }

    pub fn label(self) -> String {
        match self {
            AnimationSpeed::Slow => tr("settings.appearance.speed_slow"),
            AnimationSpeed::Normal => tr("settings.appearance.speed_normal"),
            AnimationSpeed::Fast => tr("settings.appearance.speed_fast"),
            AnimationSpeed::Off => tr("settings.appearance.speed_off"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    pub speed: AnimationSpeed,
    pub celebration: bool,
    pub send_sound: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Effects {
            speed: AnimationSpeed::default(),
            celebration: true,
            send_sound: true,
        }
    }
}

#[derive(Default)]
struct ActiveEffects {
    effects: Effects,
    /// The system's reduced-motion flag, kept while `Off` holds the flag set.
    system_reduce_motion: Option<bool>,
}

impl Global for ActiveEffects {}

pub fn load(store: &Store) -> Effects {
    let saved = |key| store.meta(key).ok().flatten();
    let speed = saved(SPEED_KEY);
    Effects {
        speed: AnimationSpeed::ALL
            .into_iter()
            .find(|choice| Some(choice.key()) == speed.as_deref())
            .unwrap_or_default(),
        celebration: saved(CELEBRATION_KEY).as_deref() != Some("0"),
        send_sound: saved(SEND_SOUND_KEY).as_deref() != Some("0"),
    }
}

/// Reads the saved choices. Call it after `gpui_kit::init`, which reads the system's setting.
pub fn install(store: &Store, cx: &mut App) {
    let effects = load(store);
    cx.set_global(ActiveEffects {
        effects,
        system_reduce_motion: None,
    });
    if cfg!(target_os = "linux") && effects.speed == AnimationSpeed::Off {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SYSTEM_ANSWER).await;
            cx.update(apply_speed);
        })
        .detach();
    } else {
        apply_speed(cx);
    }
}

pub fn current(cx: &App) -> Effects {
    cx.try_global::<ActiveEffects>()
        .map(|active| active.effects)
        .unwrap_or_default()
}

pub fn pace(cx: &App) -> f32 {
    current(cx).speed.factor()
}

pub fn set_speed(speed: AnimationSpeed, store: &Store, cx: &mut App) {
    save(store, SPEED_KEY, speed.key());
    cx.default_global::<ActiveEffects>().effects.speed = speed;
    apply_speed(cx);
    cx.refresh_windows();
}

pub fn set_celebration(on: bool, store: &Store, cx: &mut App) {
    save(store, CELEBRATION_KEY, if on { "1" } else { "0" });
    cx.default_global::<ActiveEffects>().effects.celebration = on;
    cx.refresh_windows();
}

pub fn set_send_sound(on: bool, store: &Store, cx: &mut App) {
    save(store, SEND_SOUND_KEY, if on { "1" } else { "0" });
    cx.default_global::<ActiveEffects>().effects.send_sound = on;
    cx.refresh_windows();
}

fn save(store: &Store, key: &str, value: &str) {
    let _ = store.set_meta(key, value);
}

/// `Off` sets the app's reduced-motion flag on top of the system's; the other speeds give the flag
/// back, so the system's setting still wins.
fn apply_speed(cx: &mut App) {
    let off = current(cx).speed == AnimationSpeed::Off;
    let held = cx.default_global::<ActiveEffects>().system_reduce_motion;
    match (off, held) {
        (true, None) => {
            let system = cx.reduce_motion();
            cx.default_global::<ActiveEffects>().system_reduce_motion = Some(system);
            cx.set_reduce_motion(true);
        }
        (false, Some(system)) => {
            cx.default_global::<ActiveEffects>().system_reduce_motion = None;
            cx.set_reduce_motion(system);
            // Windows and macOS may have changed the setting meanwhile.
            gpui_kit::base::apply_system_reduce_motion(cx);
        }
        _ => {}
    }
}

/// Whether a message the user sends makes its sound: switched on, no call and not in Do not
/// disturb, in any loaded org. Silent until the choices are read, as in tests.
fn send_sound_due(app: &Entity<AppState>, cx: &App) -> bool {
    let on = cx
        .try_global::<ActiveEffects>()
        .is_some_and(|active| active.effects.send_sound);
    on && !app_hooks::loaded_orgs(cx)
        .iter()
        .chain([app])
        .any(|org| silenced(org.read(cx)))
}

fn silenced(state: &AppState) -> bool {
    // A call on another device shows in the own presence only.
    let in_call_elsewhere = state
        .engine
        .as_ref()
        .zip(state.directory.me.as_ref())
        .is_some_and(|(engine, me)| data::in_call(engine, &me.user_id));
    state.in_call() || in_call_elsewhere || state.own_presence_kind() == PresenceKind::DoNotDisturb
}

pub fn play_send_sound(app: &Entity<AppState>, cx: &App) {
    if send_sound_due(app, cx) && !platform::system_quiet() {
        sound_cache::play_sent();
    }
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;
    use std::sync::Arc;

    use calling::call_channel;
    use gpui_kit::TestAppContext;
    use store::Store;

    use super::*;
    use crate::app_state::Mode;
    use crate::call::{ActiveCall, CallModel};
    use crate::data::Person;

    #[gpui_kit::test]
    fn the_choices_survive_a_restart(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().expect("in-memory store");
        assert_eq!(load(&store), Effects::default());
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            set_speed(AnimationSpeed::Slow, &store, cx);
            set_celebration(false, &store, cx);
            set_send_sound(false, &store, cx);
            assert_eq!(pace(cx), 1.5);
        });
        let saved = load(&store);
        assert_eq!(saved.speed, AnimationSpeed::Slow);
        assert!(!saved.celebration && !saved.send_sound);
        assert_eq!(
            store.meta("animation.speed").unwrap().as_deref(),
            Some("slow")
        );
        store.set_meta("animation.speed", "warp").unwrap();
        assert_eq!(load(&store).speed, AnimationSpeed::Normal);
        assert_eq!(AnimationSpeed::Fast.factor(), 0.6);
    }

    #[gpui_kit::test]
    fn off_stops_motion_and_leaves_the_system_setting_as_it_was(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            for system in [false, true] {
                cx.set_reduce_motion(system);
                install(&store, cx);
                set_speed(AnimationSpeed::Off, &store, cx);
                assert!(cx.reduce_motion());
                set_speed(AnimationSpeed::Off, &store, cx);
                set_speed(AnimationSpeed::Fast, &store, cx);
                assert_eq!(cx.reduce_motion(), system);
            }
            // A saved Off holds from the start.
            cx.set_reduce_motion(false);
            store.set_meta("animation.speed", "off").unwrap();
            install(&store, cx);
        });
        cx.executor().advance_clock(SYSTEM_ANSWER);
        cx.run_until_parked();
        cx.update(|cx| assert!(cx.reduce_motion()));
    }

    #[gpui_kit::test]
    fn the_send_sound_is_off_in_a_call_in_do_not_disturb_and_when_switched_off(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                state.directory.me = Some(Person {
                    user_id: "me".into(),
                    display_name: "Me".into(),
                });
                state
            })
        });
        cx.update(|cx| {
            assert!(!send_sound_due(&app, cx), "nothing is read yet");
            install(&store, cx);
            assert!(send_sound_due(&app, cx));

            set_send_sound(false, &store, cx);
            assert!(!send_sound_due(&app, cx));
            set_send_sound(true, &store, cx);

            app.update(cx, |state, _| {
                state
                    .directory
                    .set_presence("me", PresenceKind::DoNotDisturb)
            });
            assert!(!send_sound_due(&app, cx));
            app.update(cx, |state, _| {
                state.directory.set_presence("me", PresenceKind::Available)
            });
            assert!(send_sound_due(&app, cx));

            let (handle, _control) = call_channel();
            app.update(cx, |state, _| {
                state.call = Some(ActiveCall::new(
                    1,
                    CallModel::meeting("Design review", false),
                    handle.commands,
                    None,
                    handle.video,
                ));
            });
            assert!(!send_sound_due(&app, cx));
        });
    }
}
