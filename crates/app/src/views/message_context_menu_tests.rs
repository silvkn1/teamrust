use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Bounds, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px,
    size,
};

use crate::app_state::{AppState, Selection};
use crate::layout_guard::frames::{collect, menu_rows, mount};
use crate::views::message_context_menu::CONTEXT_MENU_TAG;
use crate::views::message_row::BUBBLE_TAGS;

#[gpui_kit::test]
fn right_click_copies_the_selected_message_text(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.set_actions_on_right_click(true, cx);
            state.select(Selection::Chat("demo-chat-priya".to_owned()), cx);
        })
    });
    collect(&mut visual, None);
    let bubbles: Vec<_> = BUBBLE_TAGS
        .iter()
        .filter_map(|tag| visual.debug_bounds(tag))
        .filter(|bubble| bubble.size.width > px(80.))
        .collect();
    let drag = |visual: &mut VisualTestContext, bubble: &Bounds<Pixels>| {
        let y = bubble.top() + px(18.);
        let start = point(bubble.left() + px(14.), y);
        let end = point(bubble.left() + px(44.), y);
        visual.simulate_mouse_down(start, MouseButton::Left, Default::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Default::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Default::default());
        collect(visual, None);
        visual.update(gpui_kit::base::TextSelection::selected_text)
    };
    let (index, selected) = bubbles
        .iter()
        .enumerate()
        .find_map(|(index, bubble)| {
            let selected = drag(&mut visual, bubble);
            (!selected.is_empty()).then_some((index, selected))
        })
        .expect("a demo message has a partial selection");
    assert_eq!(selected, "Have");
    let copy = |visual: &mut VisualTestContext, position| {
        visual.write_to_clipboard(gpui_kit::ClipboardItem::new_string(String::new()));
        visual.simulate_mouse_down(position, MouseButton::Right, Default::default());
        visual.simulate_mouse_up(position, MouseButton::Right, Default::default());
        collect(visual, Some(CONTEXT_MENU_TAG));
        let rows = menu_rows(visual);
        visual.update(|window, cx| {
            window.render_frame(cx);
            let mut menu = window.within("popup-menu");
            let index = rows
                .iter()
                .map(|row| row.index)
                .find(|&index| menu.find(index).label() == Some("Copy text"))
                .expect("message menu has the expected copy action");
            menu.click(index, cx);
        });
        visual
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap()
    };
    let other = bubbles
        .iter()
        .enumerate()
        .find(|(other_index, _)| *other_index != index)
        .expect("another demo message")
        .1;
    let other = point(other.left() + px(14.), other.top() + px(18.));
    let other_text = copy(&mut visual, other);
    assert!(!other_text.is_empty());
    assert_ne!(other_text, selected);
    collect(&mut visual, None);
    visual.update(gpui_kit::base::TextSelection::clear);
    assert_eq!(copy(&mut visual, other), other_text);
    collect(&mut visual, None);
    let bubble = &bubbles[index];
    assert_eq!(drag(&mut visual, bubble), selected);
    let position = point(bubble.left() + px(26.), bubble.top() + px(18.));
    assert_eq!(copy(&mut visual, position), selected);
}

#[gpui_kit::test]
fn a_reminder_toast_for_a_message_or_chat_that_is_gone_opens_without_a_crash(
    cx: &mut TestAppContext,
) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    set_presence(&mut visual, present);
    visual.update(|_, cx| {
        app.update(cx, |state, _| {
            for conversation_id in ["demo-chat-priya", "19:gone-chat"] {
                state
                    .store
                    .set_reminder(&store::Reminder {
                        conversation_id: conversation_id.to_owned(),
                        message_id: "gone-message".to_owned(),
                        due_at: chrono::Utc::now(),
                        preview: "Laporan".to_owned(),
                        shown: false,
                    })
                    .unwrap();
            }
            state.message_reminders = state.store.reminders().unwrap();
        })
    });
    for _ in 0..20 {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
    }
    // Windows holds notifications back on a busy screen; the reminders then stay due.
    if app_desktop::notify::platform::system_quiet() {
        return;
    }
    let center = visual
        .update(|_, cx| crate::views::shell::notification_center(cx))
        .expect("the shell has a notification center");
    let toasts: Vec<u64> = visual.update(|_, cx| {
        let center = center.read(cx);
        (1..20)
            .filter(|id| center.model(*id).is_some_and(|toast| toast.reminder))
            .collect()
    });
    assert_eq!(toasts.len(), 2, "both toasts show");
    for id in toasts {
        visual.update(|_, cx| center.update(cx, |center, cx| center.activate(id, cx)));
        visual.run_until_parked();
        collect(&mut visual, None);
    }
    // Shown once; the demo's own reminder is not due and stays.
    visual.update(|_, cx| {
        let open = &app.read(cx).message_reminders;
        assert!(
            open.iter()
                .all(|reminder| reminder.message_id != "gone-message")
        );
    });
}

fn present() -> (bool, Option<std::time::Duration>) {
    (false, Some(std::time::Duration::ZERO))
}

fn session_locked() -> (bool, Option<std::time::Duration>) {
    (true, Some(std::time::Duration::ZERO))
}

fn idle() -> (bool, Option<std::time::Duration>) {
    (false, Some(std::time::Duration::from_secs(3600)))
}

fn set_presence(
    visual: &mut VisualTestContext,
    presence: fn() -> (bool, Option<std::time::Duration>),
) {
    visual.update(|_, cx| {
        let center = crate::views::shell::notification_center(cx).expect("notification center");
        center.update(cx, |center, _| center.set_presence(presence));
    });
}

fn tick(visual: &mut VisualTestContext) {
    for _ in 0..20 {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
    }
}

fn reminder_toasts(visual: &mut VisualTestContext) -> Vec<u64> {
    visual.update(|_, cx| {
        let center = crate::views::shell::notification_center(cx).expect("notification center");
        let center = center.read(cx);
        (1..40)
            .filter(|id| {
                center
                    .model(*id)
                    .is_some_and(|toast| toast.reminder && !toast.dismissed)
            })
            .collect()
    })
}

fn due_reminder(state: &mut AppState, message_id: &str) {
    state
        .store
        .set_reminder(&store::Reminder {
            conversation_id: "demo-chat-priya".to_owned(),
            message_id: message_id.to_owned(),
            due_at: chrono::Utc::now(),
            preview: "Laporan".to_owned(),
            shown: false,
        })
        .unwrap();
    state.message_reminders = state.store.reminders().unwrap();
}

fn kept(state: &AppState, message_id: &str) -> Option<bool> {
    let reminders = state.store.reminders().unwrap();
    let found = reminders
        .iter()
        .find(|reminder| reminder.message_id == message_id);
    found.map(|reminder| reminder.shown)
}

#[gpui_kit::test]
fn a_reminder_waits_until_somebody_can_see_it_and_stays_until_handled(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    // Windows holds notifications back on a busy screen; nothing shows then.
    if app_desktop::notify::platform::system_quiet() {
        return;
    }
    set_presence(&mut visual, session_locked);
    visual.update(|_, cx| app.update(cx, |state, _| due_reminder(state, "unseen")));
    tick(&mut visual);
    assert!(reminder_toasts(&mut visual).is_empty(), "locked session");
    set_presence(&mut visual, idle);
    tick(&mut visual);
    assert!(reminder_toasts(&mut visual).is_empty(), "idle user");
    set_presence(&mut visual, present);
    visual.update(|_, cx| app_base::cover::set_locked(cx, true));
    tick(&mut visual);
    assert!(reminder_toasts(&mut visual).is_empty(), "app lock");
    assert_eq!(
        app.read_with(&visual, |state, _| kept(state, "unseen")),
        Some(false)
    );

    visual.update(|_, cx| app_base::cover::set_locked(cx, false));
    tick(&mut visual);
    let toasts = reminder_toasts(&mut visual);
    assert_eq!(toasts.len(), 1, "shown once");
    assert_eq!(
        app.read_with(&visual, |state, _| kept(state, "unseen")),
        Some(true)
    );

    // Opening its chat takes neither the toast nor the reminder away.
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            let selection = Selection::Chat("demo-chat-priya".to_owned());
            state.selection = Some(selection);
            cx.emit(crate::app_state::AppEvent::Selection);
        })
    });
    tick(&mut visual);
    assert_eq!(reminder_toasts(&mut visual), toasts);
    assert_eq!(
        app.read_with(&visual, |state, _| kept(state, "unseen")),
        Some(true)
    );

    visual.update(|_, cx| {
        let center = crate::views::shell::notification_center(cx).expect("notification center");
        center.update(cx, |center, cx| center.dismiss(toasts[0], cx));
    });
    assert_eq!(
        app.read_with(&visual, |state, _| kept(state, "unseen")),
        None
    );
}

#[gpui_kit::test]
fn a_reminder_of_another_loaded_org_fires_and_opens_that_org(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    if app_desktop::notify::platform::system_quiet() {
        return;
    }
    set_presence(&mut visual, present);
    let org = |id: &str, guest: bool| app_base::orgs::Org {
        id: id.to_owned(),
        name: id.to_owned(),
        guest,
        member: false,
    };
    let other = visual.update(|_, cx| {
        let mode = app.read(cx).mode;
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let guest = org("fab-1", true);
        cx.new(|_| {
            let mut state = AppState::new(store, mode);
            state.orgs.list = vec![org("contoso", false), guest.clone()];
            state.orgs.activate(&guest);
            state
        })
    });
    visual.update(|_, cx| {
        other.update(cx, |state, _| due_reminder(state, "of-the-guest"));
        app.update(cx, |state, _| due_reminder(state, "of-home"));
        let center = crate::views::shell::notification_center(cx).expect("notification center");
        center.update(cx, |center, cx| center.watch_org(&other, cx));
    });
    tick(&mut visual);
    let toasts = reminder_toasts(&mut visual);
    assert_eq!(toasts.len(), 2, "one for each org");
    let of_guest = visual.update(|_, cx| {
        let center = crate::views::shell::notification_center(cx).expect("notification center");
        let center = center.read(cx);
        toasts
            .iter()
            .copied()
            .find(|id| {
                let toast = center.model(*id).expect("toast");
                toast.message_id == "of-the-guest"
                    && toast.org.as_ref().is_some_and(|org| org.id == "fab-1")
                    && toast.source.as_ref() == Some(&other)
            })
            .expect("the toast of the guest org")
    });
    visual.update(|_, cx| {
        let center = crate::views::shell::notification_center(cx).expect("notification center");
        center.update(cx, |center, cx| center.activate(of_guest, cx));
    });
    visual.run_until_parked();
    assert_eq!(
        other.read_with(&visual, |state, _| kept(state, "of-the-guest")),
        None
    );
    assert_eq!(
        app.read_with(&visual, |state, _| kept(state, "of-home")),
        Some(true)
    );
}

/// The soft blocks of privacy mode painted inside `area`.
fn covering_blocks(visual: &mut VisualTestContext, area: Bounds<Pixels>) -> usize {
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let block = gpui_kit::Background::from(app_ui_kit::theme::text_muted().opacity(0.22));
        let scale = window.scale_factor();
        window
            .painted_quads()
            .iter()
            .filter(|quad| {
                let center = quad.bounds.center();
                let center = point(px(center.x.0 / scale), px(center.y.0 / scale));
                quad.background == block && area.contains(&center)
            })
            .count()
    })
}

#[gpui_kit::test]
fn privacy_mode_paints_no_text_in_a_message_or_chat_row_and_keeps_their_size(
    cx: &mut TestAppContext,
) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.select(Selection::Chat("demo-chat-priya".to_owned()), cx);
        })
    });
    collect(&mut visual, None);
    // Not the open chat: an agent's proposal takes the place of its preview.
    let chat_row: &'static str = "chat-row/demo-chat-jonas";
    let drag = |visual: &mut VisualTestContext, bubble: Bounds<Pixels>| {
        let y = bubble.top() + px(18.);
        let start = point(bubble.left() + px(14.), y);
        let end = point(bubble.left() + px(44.), y);
        visual.simulate_mouse_down(start, MouseButton::Left, Default::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Default::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Default::default());
        collect(visual, None);
        let selected = visual.update(gpui_kit::base::TextSelection::selected_text);
        visual.update(gpui_kit::base::TextSelection::clear);
        selected
    };
    let (tag, bubble) = BUBBLE_TAGS
        .iter()
        .find_map(|tag| {
            let bubble = visual.debug_bounds(tag)?;
            (!drag(&mut visual, bubble).is_empty()).then_some((*tag, bubble))
        })
        .expect("a demo message with text");
    let row = visual.debug_bounds(chat_row).expect("the chat in the list");
    assert_eq!(covering_blocks(&mut visual, bubble), 0);
    assert_eq!(covering_blocks(&mut visual, row), 0);

    visual.update(|_, cx| app_ui_kit::privacy::set_on(true, cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    assert_eq!(visual.debug_bounds(tag), Some(bubble), "same message size");
    assert_eq!(visual.debug_bounds(chat_row), Some(row), "same row size");
    assert!(covering_blocks(&mut visual, bubble) > 0);
    assert!(covering_blocks(&mut visual, row) > 0);
    assert_eq!(drag(&mut visual, bubble), "", "no text to select");
}
