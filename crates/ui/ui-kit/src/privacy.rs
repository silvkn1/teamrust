//! The covering of privacy mode. GPUI has no blur, so a covered part is laid out at its own
//! size and then left unpainted, with a soft block in its place. It gets no prepaint either:
//! no hitbox, no deferred child and no accessibility node carries its text.
//!
//! A [`zone`] is what the pointer uncovers (a message, a list row); a [`cover`] is a part
//! with text in it. Outside every zone a part stays covered.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::*;

use crate::theme;

const BLOCK_RADIUS: f32 = 4.;
const BLOCK_OPACITY: f32 = 0.22;

pub struct PrivacyMode(bool);

impl Global for PrivacyMode {}

pub fn is_on(cx: &App) -> bool {
    cx.try_global::<PrivacyMode>().is_some_and(|mode| mode.0)
}

pub fn set_on(on: bool, cx: &mut App) {
    cx.set_global(PrivacyMode(on));
    cx.refresh_windows();
}

thread_local! {
    /// Whether the zone being prepainted has the pointer on it.
    static UNCOVERED: Cell<bool> = const { Cell::new(false) };
    /// Whether the zone being laid out holds a part that keeps it uncovered.
    static HELD: Cell<bool> = const { Cell::new(false) };
    /// The test window never reports the pointer: what it would say.
    #[cfg(test)]
    static TEST_HOVERED: Cell<bool> = const { Cell::new(true) };
}

/// Windows sends no exit event when the pointer leaves it, so there and on Linux the window
/// is asked. macOS tells by the exit event.
fn window_hovered(window: &Window) -> bool {
    #[cfg(test)]
    let hovered = {
        let _ = window;
        TEST_HOVERED.get()
    };
    #[cfg(not(test))]
    let hovered = cfg!(target_os = "macos") || window.is_window_hovered();
    hovered
}

/// Keeps the zone around `child` uncovered while `held`: for a player that is a window of its
/// own, which covering its place would close.
pub struct Held {
    child: AnyElement,
    held: Box<dyn Fn(&App) -> bool>,
}

pub fn hold_open(child: impl IntoElement, held: impl Fn(&App) -> bool + 'static) -> Held {
    Held {
        child: child.into_any_element(),
        held: Box::new(held),
    }
}

impl IntoElement for Held {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Held {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        if (self.held)(cx) {
            HELD.set(true);
        }
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// What a zone remembers between frames.
#[derive(Default)]
pub struct Pointer {
    on: bool,
    /// It left the window, whose last position still looks like it is on the zone.
    left: bool,
}

pub struct Zone {
    id: ElementId,
    child: AnyElement,
}

pub fn zone(id: impl Into<ElementId>, child: impl IntoElement) -> Zone {
    Zone {
        id: id.into(),
        child: child.into_any_element(),
    }
}

impl IntoElement for Zone {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Zone {
    /// Whether a part inside holds the zone open.
    type RequestLayoutState = bool;
    type PrepaintState = Option<(Rc<RefCell<Pointer>>, Hitbox)>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, bool) {
        let outer = HELD.replace(false);
        let layout = self.child.request_layout(window, cx);
        (layout, HELD.replace(outer))
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        held: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let Some(id) = id.filter(|_| is_on(cx)) else {
            self.child.prepaint(window, cx);
            return None;
        };
        let pointer = window.with_element_state(id, |state: Option<Rc<RefCell<Pointer>>>, _| {
            let state = state.unwrap_or_default();
            (state.clone(), state)
        });
        // Under the children's, so none of them takes the pointer away from the zone.
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let outer = UNCOVERED.replace(*held || pointer.borrow().on);
        self.child.prepaint(window, cx);
        UNCOVERED.set(outer);
        Some((pointer, hitbox))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut bool,
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        let Some((pointer, hitbox)) = state.take() else {
            return;
        };
        // Also without a move: the list scrolled, or the zone appeared under the pointer.
        if point_at(&pointer, &hitbox, bounds, window) {
            window.request_animation_frame();
        }
        let moved = pointer.clone();
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            moved.borrow_mut().left = false;
            if point_at(&moved, &hitbox, bounds, window) {
                window.refresh();
            }
        });
        window.on_mouse_event(move |_: &MouseExitEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let mut pointer = pointer.borrow_mut();
            pointer.left = true;
            if std::mem::take(&mut pointer.on) {
                window.refresh();
            }
        });
    }
}

/// Whether the zone changed between covered and uncovered.
fn point_at(
    pointer: &RefCell<Pointer>,
    hitbox: &Hitbox,
    bounds: Bounds<Pixels>,
    window: &Window,
) -> bool {
    let mut pointer = pointer.borrow_mut();
    // Once uncovered it stays so within its bounds, also under its own toolbar.
    let on = !pointer.left
        && window_hovered(window)
        && (hitbox.is_hovered(window) || (pointer.on && bounds.contains(&window.mouse_position())));
    std::mem::replace(&mut pointer.on, on) != on
}

pub struct Cover {
    child: AnyElement,
}

pub fn cover(child: impl IntoElement) -> Cover {
    Cover {
        child: child.into_any_element(),
    }
}

impl IntoElement for Cover {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Cover {
    type RequestLayoutState = ();
    /// Whether the child is shown.
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let shown = !is_on(cx) || UNCOVERED.get();
        if shown {
            self.child.prepaint(window, cx);
        }
        shown
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        shown: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *shown {
            self.child.paint(window, cx);
        } else {
            window.paint_quad(
                fill(bounds, theme::text_muted().opacity(BLOCK_OPACITY))
                    .corner_radii(px(BLOCK_RADIUS)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    // `gpui_kit::*` brings a `test` of its own, which `#[gpui_kit::test]` would expand into.
    use std::prelude::v1::test;
    use std::rc::Rc;

    use gpui_kit::*;

    use super::{TEST_HOVERED, cover, hold_open, set_on, zone};

    type Painted = Rc<RefCell<Vec<&'static str>>>;

    struct Rows(Painted);

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().children(["first", "second"].map(|name| {
                let painted = self.0.clone();
                zone(
                    name,
                    div().w(px(200.)).h(px(40.)).child(
                        div()
                            .debug_selector(move || name.into())
                            .w(px(120.))
                            .h(px(20.))
                            .child(cover(
                                canvas(
                                    |_, _, _| {},
                                    move |_, _, _, _| painted.borrow_mut().push(name),
                                )
                                .size_full(),
                            )),
                    ),
                )
            }))
        }
    }

    /// The rows whose content the next frame paints.
    fn frame(painted: &Painted, cx: &mut VisualTestContext) -> Vec<&'static str> {
        painted.borrow_mut().clear();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        painted.borrow().clone()
    }

    #[gpui_kit::test]
    fn a_covered_row_paints_nothing_keeps_its_size_and_opens_alone_on_hover(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let painted = Painted::default();
        let shown = painted.clone();
        let (_, cx) = cx.add_window_view(|_, _| Rows(shown));
        let outside = point(px(400.), px(300.));
        cx.simulate_mouse_move(outside, None, Modifiers::default());
        assert_eq!(frame(&painted, cx), ["first", "second"]);
        let size = cx.debug_bounds("first").unwrap();

        cx.update(|_, cx| set_on(true, cx));
        assert!(frame(&painted, cx).is_empty());
        assert_eq!(cx.debug_bounds("first").unwrap(), size);

        cx.simulate_mouse_move(point(px(10.), px(50.)), None, Modifiers::default());
        assert_eq!(frame(&painted, cx), ["second"]);
        // Beside the part but still on its row.
        cx.simulate_mouse_move(point(px(180.), px(10.)), None, Modifiers::default());
        assert_eq!(frame(&painted, cx), ["first"]);
        assert_eq!(cx.debug_bounds("first").unwrap(), size);

        cx.simulate_mouse_move(outside, None, Modifiers::default());
        assert!(frame(&painted, cx).is_empty());

        // The pointer left the window, whose last position is still on the row.
        cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::default());
        assert_eq!(frame(&painted, cx), ["first"]);
        TEST_HOVERED.set(false);
        frame(&painted, cx);
        assert!(frame(&painted, cx).is_empty());
        TEST_HOVERED.set(true);

        cx.update(|_, cx| set_on(false, cx));
        assert_eq!(frame(&painted, cx), ["first", "second"]);
    }

    struct Player(Painted);

    impl Render for Player {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().children(["playing", "quiet"].map(|name| {
                let painted = self.0.clone();
                let slot = canvas(
                    |_, _, _| {},
                    move |_, _, _, _| painted.borrow_mut().push(name),
                )
                .size_full();
                let playing = name == "playing";
                zone(
                    name,
                    div()
                        .w(px(200.))
                        .h(px(40.))
                        .child(cover(hold_open(slot, move |_| playing))),
                )
            }))
        }
    }

    #[gpui_kit::test]
    fn a_zone_with_a_playing_video_stays_uncovered(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let painted = Painted::default();
        let shown = painted.clone();
        let (_, cx) = cx.add_window_view(|_, _| Player(shown));
        cx.simulate_mouse_move(point(px(400.), px(300.)), None, Modifiers::default());
        cx.update(|_, cx| set_on(true, cx));
        assert_eq!(frame(&painted, cx), ["playing"]);
    }
}
