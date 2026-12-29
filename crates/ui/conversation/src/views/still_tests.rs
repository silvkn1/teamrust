//! What stays still while the messages move: `still` in our GPUI fork, as the conversation and
//! the main window use it.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ListAlignment, ListState, Modifiers, MouseButton, ParentElement as _, Render, ScrollDelta,
    ScrollWheelEvent, StyleRefinement, Styled as _, TestAppContext, VisualTestContext, Window,
    WindowControlArea, WindowOptions, deferred, div, list, point, px, still,
};

#[derive(Default)]
struct Counts {
    moving: Cell<usize>,
    still: Cell<usize>,
    rows: Cell<usize>,
    clicks: Cell<usize>,
}

struct Page {
    counts: Rc<Counts>,
    menu: ListState,
    floating: bool,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let counts = self.counts.clone();
        counts.moving.set(counts.moving.get() + 1);
        let (menu, floating) = (self.menu.clone(), self.floating);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(still("part", move |_, _| {
                counts.still.set(counts.still.get() + 1);
                let clicked = counts.clone();
                let rows = list(menu, move |_, _, _| {
                    counts.rows.set(counts.rows.get() + 1);
                    div().h(px(20.)).into_any_element()
                })
                .size_full();
                let rows = div()
                    .debug_selector(|| "menu".into())
                    .w(px(100.))
                    .h(px(60.))
                    .child(rows);
                let button = div()
                    .debug_selector(|| "button".into())
                    .window_control_area(WindowControlArea::Drag)
                    .w(px(100.))
                    .h(px(20.))
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        clicked.clicks.set(clicked.clicks.get() + 1)
                    });
                let part = div().w(px(100.)).h(px(80.)).child(button);
                if floating {
                    part.child(deferred(div().absolute().top(px(20.)).child(rows)))
                        .into_any_element()
                } else {
                    part.child(rows).into_any_element()
                }
            }))
    }
}

/// Holds the page as the main window holds a conversation.
struct Host {
    page: Entity<Page>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            self.page
                .clone()
                .cached(StyleRefinement::default().size_full()),
        )
    }
}

fn open(
    cx: &mut TestAppContext,
    floating: bool,
) -> (Rc<Counts>, Entity<Host>, Entity<Page>, AnyWindowHandle) {
    cx.update(gpui_kit::init);
    let counts = Rc::new(Counts::default());
    let page = cx.new(|_| Page {
        counts: counts.clone(),
        menu: ListState::new(50, ListAlignment::Top, px(400.)),
        floating,
    });
    let shown = page.clone();
    let (window, host) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(|_| Host { page: shown })
        })
        .unwrap()
    });
    cx.run_until_parked();
    (counts, host, page, window.into())
}

fn moved(cx: &mut TestAppContext, page: &Entity<Page>) {
    cx.update(|cx| cx.notify_moved(page.entity_id()));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_move_draws_only_what_moves(cx: &mut TestAppContext) {
    let (counts, host, page, window) = open(cx, false);
    // The first frames of a window may be drawn whole.
    moved(cx, &page);
    let (moving, still) = (counts.moving.get(), counts.still.get());
    for _ in 0..3 {
        moved(cx, &page);
    }
    assert_eq!(counts.moving.get(), moving + 3);
    assert_eq!(counts.still.get(), still);

    let mut window_cx = VisualTestContext::from_window(window, cx);
    let button = window_cx
        .debug_bounds("button")
        .expect("still in the frame");
    window_cx.simulate_click(button.center(), Modifiers::none());
    assert_eq!(counts.clicks.get(), 1, "what was taken over still works");
    moved(cx, &page);
    let mut window_cx = VisualTestContext::from_window(window, cx);
    let controls = window_cx.update(|window, _| window.window_control_count());
    assert_eq!(controls, 1, "Windows still finds the title bar");

    // Any other change draws it again, also together with a move.
    let still = counts.still.get();
    cx.update(|cx| {
        cx.notify_moved(page.entity_id());
        page.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    assert!(counts.still.get() > still);

    // A frame that took the whole page over leaves nothing of the page's last frame to use.
    moved(cx, &page);
    host.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let still = counts.still.get();
    moved(cx, &page);
    assert_eq!(counts.still.get(), still + 1);
    moved(cx, &page);
    assert_eq!(counts.still.get(), still + 1);
}

#[gpui_kit::test]
fn a_list_inside_a_still_part_scrolls(cx: &mut TestAppContext) {
    for floating in [false, true] {
        let (counts, _, page, window) = open(cx, floating);
        moved(cx, &page);
        moved(cx, &page);
        let rows = counts.rows.get();
        let mut window_cx = VisualTestContext::from_window(window, cx);
        let menu = window_cx.debug_bounds("menu").expect("a menu");
        window_cx.simulate_event(ScrollWheelEvent {
            position: menu.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(counts.rows.get() > rows, "floating: {floating}");
        let top = cx.update(|cx| page.read(cx).menu.logical_scroll_top());
        assert!(top.item_ix > 0);
    }
}

#[gpui_kit::test]
fn a_frame_nobody_asked_for_as_a_move_is_drawn_whole(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let counts = Rc::new(Counts::default());
    let shown = counts.clone();
    let (window, page) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
            cx.new(|_| Page {
                counts: shown,
                menu: ListState::new(50, ListAlignment::Top, px(400.)),
                floating: false,
            })
        })
        .unwrap()
    });
    cx.run_until_parked();
    moved(cx, &page);
    moved(cx, &page);
    let still = counts.still.get();
    let mut window_cx = VisualTestContext::from_window(window.into(), cx);
    window_cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(counts.still.get(), still + 1);
}

/// Something that notifies in every draw, as the text input once did, would turn every frame
/// into a whole one.
#[gpui_kit::test]
fn a_moving_conversation_does_not_ask_for_whole_frames(cx: &mut TestAppContext) {
    use crate::app_state::{AppState, Mode, Selection};
    use crate::views::conversation::ConversationView;

    cx.update(gpui_kit::init);
    let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
    crate::demo::seed(&store);
    let app = cx.new(|_| {
        let mut state = AppState::new(store, Mode::default());
        state.selection = Some(Selection::Chat("demo-chat-release".to_owned()));
        state
    });
    let (window, view) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| ConversationView::new(app, window, cx))
        })
        .unwrap()
    });
    cx.run_until_parked();
    let mut window_cx = VisualTestContext::from_window(window.into(), cx);
    let mut moves = 0;
    for _ in 0..6 {
        window_cx.update(|window, cx| {
            cx.notify_moved(view.entity_id());
            window.draw(cx).clear(cx);
            moves += usize::from(window.drew_only_a_move());
        });
    }
    assert!(moves >= 4, "only {moves} of 6 frames were moves");
}
