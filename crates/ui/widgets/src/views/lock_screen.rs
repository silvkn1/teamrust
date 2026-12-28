//! The cover of the app lock. It is a plugin of every window's root: while the app is locked
//! the root's surface is dropped, so the views below are not rendered at all and neither keys,
//! focus, scrolling nor accessibility tools reach them.

use gpui_kit::base::{Root, RootPlugin};
use gpui_kit::component::{ActiveTheme as _, TitleBar, h_flex, v_flex};
use gpui_kit::*;

use app_base::cover;

use crate::app_lock::{self, AppLock, Proof, Status};
use crate::i18n::{tr, tr_with};
use crate::notify::platform;
use crate::theme;
use crate::views::app_hooks;

const PIN_MAX: usize = store::app_lock::PIN_MAX;
/// Content-sized windows below this, such as toasts and the call overlays, only say that the
/// app is locked. App windows always get the PIN field, however far they are zoomed in.
const FULL_MIN_WIDTH: f32 = 360.;
const FULL_MIN_HEIGHT: f32 = 320.;

#[derive(Default)]
struct LockGate {
    screen: Option<Entity<LockScreen>>,
    focus_before: Option<FocusHandle>,
}

impl Render for LockGate {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl RootPlugin for LockGate {
    fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cover::is_locked(cx) {
            if self.screen.take().is_some()
                && let Some(focus) = self.focus_before.take()
            {
                window.focus(&focus, cx);
            }
            return;
        }
        let Some(lock) = app_lock::handle(cx) else {
            return;
        };
        lock.update(cx, |lock, _| lock.hide_title(window));
        if self.screen.is_none() {
            self.focus_before = window.focused(cx);
            self.screen = Some(cx.new(|cx| LockScreen::new(lock, cx)));
        }
    }

    fn decorate(
        &self,
        surface: AnyElement,
        root: &Root,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        if !cover::is_locked(cx) {
            return surface;
        }
        // A large overlay, as the frame around a shared screen, stays see-through: a fill
        // would black out the screen.
        let content_sized = root.is_content_sized();
        if content_sized && !is_small(window) {
            return Empty.into_any_element();
        }
        if let Some(screen) = &self.screen
            && screen.read(cx).compact != content_sized
        {
            screen.update(cx, |screen, cx| {
                screen.compact = content_sized;
                cx.notify();
            });
        }
        div()
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .children(self.screen.clone())
            .into_any_element()
    }
}

fn is_small(window: &Window) -> bool {
    let size = window.viewport_size();
    f32::from(size.width) < FULL_MIN_WIDTH || f32::from(size.height) < FULL_MIN_HEIGHT
}

pub(crate) fn register(cx: &mut App) {
    Root::register_plugin(cx, |_, _: &mut Context<LockGate>| LockGate::default());
}

struct LockScreen {
    lock: Entity<AppLock>,
    focus: FocusHandle,
    pin_focus: FocusHandle,
    /// The window only says that the app is locked.
    compact: bool,
    digits: String,
    confirm_sign_out: bool,
    _observe: Subscription,
}

impl LockScreen {
    fn new(lock: Entity<AppLock>, cx: &mut Context<Self>) -> Self {
        LockScreen {
            _observe: cx.observe(&lock, |_, _, cx| cx.notify()),
            lock,
            focus: cx.focus_handle(),
            pin_focus: cx.focus_handle(),
            compact: false,
            digits: String::new(),
            confirm_sign_out: false,
        }
    }

    fn key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        match keystroke.key.as_str() {
            "tab" if modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            // On a button, Enter presses that button.
            "enter" if self.pin_focus.is_focused(window) || self.focus.is_focused(window) => {
                self.submit(cx)
            }
            "backspace" => {
                self.digits.pop();
                cx.notify();
            }
            key => {
                let typed = keystroke.key_char.as_deref().unwrap_or(key);
                if typed.len() == 1
                    && typed.bytes().all(|byte| byte.is_ascii_digit())
                    && self.digits.len() < PIN_MAX
                {
                    self.digits.push_str(typed);
                    cx.notify();
                }
            }
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let lock = self.lock.read(cx);
        if lock.busy() || lock.wait_left().is_some() {
            return;
        }
        let pin = std::mem::take(&mut self.digits);
        self.lock
            .update(cx, |lock, cx| lock.unlock(Proof::Pin(pin), cx));
        cx.notify();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        let hook = self.lock.read(cx).sign_out_hook();
        if let Some(state) = app_hooks::loaded_orgs(cx).into_iter().next() {
            cx.defer(move |cx| hook(&state, cx));
        }
    }
}

fn button(id: &'static str, label: String) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .debug_selector(move || id.into())
        .px_4()
        .py_2()
        .rounded(px(6.))
        .bg(theme::surface_raised())
        .focus_visible(|style| style.bg(theme::accent_soft()))
        .cursor_pointer()
        .child(label)
}

fn line(text: String) -> Div {
    div()
        .max_w(px(420.))
        .text_center()
        .text_color(theme::text_muted())
        .child(text)
}

impl Render for LockScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Only from outside the screen or from its background, so the focus stays on the
        // button the user went to with Tab.
        let pin_field = !self.compact && self.lock.read(cx).status() == Status::Locked;
        if !self.focus.contains_focused(window, cx) || (pin_field && self.focus.is_focused(window))
        {
            let target = if pin_field {
                &self.pin_focus
            } else {
                &self.focus
            };
            window.focus(&target.clone(), cx);
        }
        let app = [("app", app_base::APP_NAME)];
        if self.compact {
            return v_flex()
                .id("app-lock-compact")
                .debug_selector(|| "app-lock-compact".into())
                .track_focus(&self.focus)
                .size_full()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(line(tr_with("lock.title", &app)))
                .on_click(|_, _, cx| crate::main_window::show(cx))
                .into_any_element();
        }
        let lock = self.lock.read(cx);
        let (status, busy, notice, hello) =
            (lock.status(), lock.busy(), lock.notice(), lock.hello());
        let wait = lock.wait_left().map(|left| left.as_secs() + 1);
        let in_call: Vec<_> = app_hooks::loaded_orgs(cx)
            .into_iter()
            .filter(|state| state.read(cx).in_call())
            .collect();
        let is_main = app_hooks::main_window(cx)
            .is_some_and(|main| main.window_id() == window.window_handle().window_id());

        let mut panel = v_flex()
            .w_full()
            .min_h_full()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap_3()
            .py_4()
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr_with("lock.title", &app)),
            );
        match status {
            Status::Checking | Status::Open => {
                panel = panel.child(line(tr("lock.checking")));
            }
            Status::Unavailable => {
                panel = panel.child(line(tr("lock.unavailable"))).child(
                    button("app-lock-retry", tr("lock.retry")).on_click(cx.listener(
                        |this, _, _, cx| this.lock.update(cx, |lock, cx| lock.reload(cx)),
                    )),
                );
            }
            Status::Locked => {
                let dots = "\u{2022}".repeat(self.digits.len());
                let focused = self.pin_focus.is_focused(window);
                panel = panel
                    .child(line(tr("lock.enter_pin")))
                    .child(
                        div()
                            .id("app-lock-pin")
                            .debug_selector(|| "app-lock-pin".into())
                            .track_focus(&self.pin_focus)
                            .tab_index(0)
                            .w(px(220.))
                            .h(px(36.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(theme::surface_raised())
                            .border_1()
                            .border_color(if focused {
                                theme::accent()
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .child(dots),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                button("app-lock-unlock", tr("lock.unlock"))
                                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                            )
                            .children(hello.then(|| {
                                button("app-lock-hello", tr("lock.use_hello")).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        if let Some(handle) = platform::native_handle(window) {
                                            this.lock.update(cx, |lock, cx| {
                                                lock.unlock(Proof::Hello(handle), cx)
                                            });
                                        }
                                    }),
                                )
                            })),
                    );
                if busy {
                    panel = panel.child(line(tr("lock.checking")));
                } else if let Some(secs) = wait {
                    let secs = [("seconds", &secs.to_string()[..])];
                    panel = panel.child(line(tr_with("lock.wait", &secs)));
                }
            }
        }
        // Also without a PIN field: a sign-out that failed says so here.
        if let Some(key) = notice
            && !busy
            && (wait.is_none() || key != "lock.wrong_pin")
            && matches!(status, Status::Locked | Status::Unavailable)
        {
            panel = panel.child(line(tr(key)));
        }
        for state in in_call {
            panel = panel.child(line(tr("lock.in_call"))).child(
                button("app-lock-hang-up", tr("lock.hang_up"))
                    .on_click(move |_, _, cx| state.update(cx, |state, cx| state.hang_up_all(cx))),
            );
        }
        if matches!(status, Status::Locked | Status::Unavailable) {
            panel =
                if self.confirm_sign_out {
                    panel.child(line(tr("lock.sign_out_warning"))).child(
                        h_flex()
                            .gap_2()
                            .child(
                                button("app-lock-sign-out-confirm", tr("lock.sign_out_confirm"))
                                    .text_color(theme::red())
                                    .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx))),
                            )
                            .child(
                                button("app-lock-sign-out-cancel", tr("common.cancel")).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.confirm_sign_out = false;
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                } else {
                    panel.child(button("app-lock-sign-out", tr("lock.forgot")).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.confirm_sign_out = true;
                            cx.notify();
                        }),
                    ))
                };
        }
        v_flex()
            .id("app-lock-screen")
            .debug_selector(|| "app-lock-screen".into())
            .track_focus(&self.focus)
            .size_full()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.key(&event.keystroke, window, cx);
                cx.stop_propagation();
            }))
            .children(is_main.then(TitleBar::new))
            .child(
                div()
                    .id("app-lock-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(panel),
            )
            .into_any_element()
    }
}
