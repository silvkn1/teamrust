//! Whether the app lock covers the app, for code that writes text outside its windows.

use gpui_kit::{App, Global};

/// Observe this global to act when the app is locked or unlocked.
#[derive(Default)]
pub struct Cover {
    locked: bool,
}

impl Global for Cover {}

pub fn is_locked(cx: &App) -> bool {
    cx.try_global::<Cover>().is_some_and(|cover| cover.locked)
}

pub fn set_locked(cx: &mut App, locked: bool) {
    cx.set_global(Cover { locked });
}
