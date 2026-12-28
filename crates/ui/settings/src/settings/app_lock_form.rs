//! Settings > General > App lock.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use store::app_lock::valid_pin;

use crate::app_lock::{self, AFTER_CHOICES, AppLock, Proof, is_success};
use crate::i18n::{tr, tr_with};
use crate::notify::platform;
use crate::theme;
use crate::views::settings_rows::{caption, control_row, stacked_field, text_button, toggle_row};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Editing {
    TurnOn,
    Change,
    TurnOff,
}

pub struct AppLockForm {
    lock: Entity<AppLock>,
    current: Entity<InputState>,
    pin: Entity<InputState>,
    again: Entity<InputState>,
    editing: Option<Editing>,
    error: Option<&'static str>,
    /// The lock's count of finished changes when the form was opened.
    done: u64,
    _observe: Subscription,
}

impl AppLockForm {
    /// `None` where no lock is installed, as in tests of the settings alone.
    pub fn new(window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        let lock = app_lock::handle(cx)?;
        let field = |window: &mut Window, cx: &mut App| {
            cx.new(|cx| InputState::new(window, cx).masked(true))
        };
        let (current, pin, again) = (field(window, cx), field(window, cx), field(window, cx));
        let done = lock.read(cx).done();
        Some(cx.new(|cx| AppLockForm {
            // The form closes when the change is made, and stays after an error.
            _observe: cx.observe_in(&lock, window, |this: &mut Self, lock, window, cx| {
                let done = lock.read(cx).done();
                if done != this.done {
                    this.done = done;
                    this.edit(None, window, cx);
                }
                cx.notify();
            }),
            lock,
            current,
            pin,
            again,
            editing: None,
            error: None,
            done,
        }))
    }

    fn edit(&mut self, editing: Option<Editing>, window: &mut Window, cx: &mut Context<Self>) {
        for field in [&self.current, &self.pin, &self.again] {
            field.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.editing = editing;
        self.error = None;
        // The notice of a finished change stays; an older one goes when the form opens.
        if editing.is_some() {
            self.lock.update(cx, |lock, cx| lock.clear_notice(cx));
        }
        cx.notify();
    }

    fn submit(&mut self, hello: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing else {
            return;
        };
        let current = self.current.read(cx).value().to_string();
        let pin = self.pin.read(cx).value().to_string();
        let again = self.again.read(cx).value().to_string();
        if editing != Editing::TurnOff {
            if !valid_pin(&pin) {
                self.error = Some("settings.lock.pin_rule");
                return cx.notify();
            }
            if pin != again {
                self.error = Some("settings.lock.pin_mismatch");
                return cx.notify();
            }
        }
        self.error = None;
        let proof = if hello {
            let Some(handle) = platform::native_handle(window) else {
                return;
            };
            Proof::Hello(handle)
        } else {
            Proof::Pin(current)
        };
        self.lock.update(cx, |lock, cx| match editing {
            Editing::TurnOn => lock.turn_on(pin, cx),
            Editing::Change => lock.change_pin(proof, pin, cx),
            Editing::TurnOff => lock.turn_off(proof, cx),
        });
        cx.notify();
    }
}

fn after_label(minutes: Option<u64>) -> String {
    match minutes {
        Some(1) => tr("settings.lock.after_one"),
        Some(minutes) => tr_with(
            "settings.lock.after_minutes",
            &[("count", &minutes.to_string())],
        ),
        None => tr("settings.lock.after_never"),
    }
}

impl Render for AppLockForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lock = self.lock.read(cx);
        let (on, hello, notice) = (lock.is_on(), lock.hello(), lock.notice());
        let (after, on_system_lock) = (lock.after_minutes(), lock.on_system_lock());
        let wait = lock.wait_left().map(|left| left.as_secs() + 1);
        let busy = lock.busy();
        let mut panel = v_flex()
            .w_full()
            .child(caption(tr("settings.lock.caption")))
            .child(
                toggle_row(
                    "settings-app-lock",
                    tr("settings.lock.enable"),
                    tr("settings.lock.enable_detail"),
                    theme::text_muted(),
                    on,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let next = if on {
                        Editing::TurnOff
                    } else {
                        Editing::TurnOn
                    };
                    this.edit(Some(next), window, cx);
                })),
            );
        if on {
            let choices = AFTER_CHOICES
                .into_iter()
                .enumerate()
                .map(|(index, choice)| {
                    let selected = choice == after;
                    let lock = self.lock.clone();
                    text_button(
                        ElementId::Name(format!("settings-app-lock-after-{index}").into()),
                        after_label(choice),
                    )
                    .border_1()
                    .border_color(if selected {
                        theme::text()
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .on_click(move |_, _, cx| {
                        lock.update(cx, |lock, cx| lock.set_after_minutes(choice, cx))
                    })
                });
            panel = panel.child(control_row(
                tr("settings.lock.after"),
                "",
                h_flex().gap_1().children(choices),
            ));
            if cfg!(windows) {
                let lock = self.lock.clone();
                panel = panel.child(
                    toggle_row(
                        "settings-app-lock-windows",
                        tr("settings.lock.on_system_lock"),
                        "",
                        theme::text_muted(),
                        on_system_lock,
                    )
                    .on_click(move |_, _, cx| {
                        lock.update(cx, |lock, cx| lock.set_on_system_lock(!on_system_lock, cx))
                    }),
                );
            }
            panel = panel.child(control_row(
                tr("settings.lock.change_pin"),
                "",
                text_button("settings-app-lock-change", tr("settings.lock.change")).on_click(
                    cx.listener(|this, _, window, cx| this.edit(Some(Editing::Change), window, cx)),
                ),
            ));
        }
        if let Some(editing) = self.editing {
            if editing != Editing::TurnOn {
                panel = panel.child(stacked_field(
                    tr("settings.lock.current_pin"),
                    "",
                    Input::new(&self.current),
                ));
            }
            if editing != Editing::TurnOff {
                panel = panel
                    .child(stacked_field(
                        tr("settings.lock.new_pin"),
                        tr("settings.lock.pin_rule"),
                        Input::new(&self.pin),
                    ))
                    .child(stacked_field(
                        tr("settings.lock.pin_again"),
                        "",
                        Input::new(&self.again),
                    ));
            }
            let mut buttons = h_flex().gap_2().child(
                text_button("settings-app-lock-save", tr("common.save"))
                    .on_click(cx.listener(|this, _, window, cx| this.submit(false, window, cx))),
            );
            if hello && editing != Editing::TurnOn {
                buttons = buttons.child(
                    text_button("settings-app-lock-hello", tr("lock.use_hello"))
                        .on_click(cx.listener(|this, _, window, cx| this.submit(true, window, cx))),
                );
            }
            buttons = buttons.child(
                text_button("settings-app-lock-cancel", tr("common.cancel"))
                    .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx))),
            );
            panel = panel.child(control_row("", "", buttons));
        }
        let messages = [
            self.error.or(notice).map(|key| {
                let color = if is_success(key) {
                    theme::text_muted()
                } else {
                    theme::red()
                };
                (tr(key), color)
            }),
            busy.then(|| (tr("lock.checking"), theme::text_muted())),
            wait.map(|secs| {
                let text = tr_with("lock.wait", &[("seconds", &secs.to_string())]);
                (text, theme::red())
            }),
        ];
        for (message, color) in messages.into_iter().flatten() {
            panel = panel.child(
                div()
                    .px(px(12.))
                    .text_size(theme::text_small())
                    .text_color(color)
                    .child(message),
            );
        }
        panel
    }
}
