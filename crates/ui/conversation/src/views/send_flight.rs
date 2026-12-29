//! A sent message in flight from the typing box to its place, and the rows that make room for it.
//! The motion itself is in [`super::bubble_motion`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gpui_kit::component::message_scroller::MessageScrollerState;
use gpui_kit::*;

use super::bubble_motion::{
    BoxFrame, Landing, ROOM_DAMPING, ROOM_OMEGA, SendPath, Spring, Takeoff, TextBox, Typeset,
    room_omega, row_delay, smoothstep,
};
use super::composer::TypedText;

const FILL_IN: f32 = 0.11;
/// Time and ticks come in late in the flight, when the bubble is slow enough to read.
const META_AFTER: f32 = 0.55;
const META_IN: f32 = 0.2;
const SHADOW_ALPHA: f32 = 0.2;
const SHADOW_OUT: f32 = 0.15;
/// A flight that nobody has drawn for this long is over.
const ABANDONED: Duration = Duration::from_secs(1);
/// Rows are not moved by more than this share of the window: the list jumped, do not chase it.
const CHASED_SHARE: f32 = 0.75;
const STILL: f32 = 0.3;
/// How many frames the place of a row that is not drawn is kept.
const KEPT_FRAMES: u64 = 3;

struct Run {
    path: SendPath,
    started: Instant,
    aimed: Instant,
    drawn: Instant,
}

struct FlightState {
    typed: TypedText,
    created: Instant,
    run: Option<Run>,
    done: bool,
    room: Weak<RefCell<Room>>,
    /// The animation speed factor: the motion runs on a clock slowed by it, so it keeps its shape.
    pace: f32,
}

/// Shared by the tracker and the row that draws it, so a server copy goes on with the same flight.
#[derive(Clone)]
pub struct Flight(Rc<RefCell<FlightState>>);

impl std::fmt::Debug for Flight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Flight").field(&self.typed()).finish()
    }
}

impl PartialEq for Flight {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// The box of one frame and how far along the flight is.
#[derive(Debug, Clone, Copy)]
struct Moment {
    frame: BoxFrame,
    age: f32,
    remaining: f32,
}

impl Flight {
    pub fn new(typed: TypedText, room: &Rc<RefCell<Room>>, now: Instant) -> Self {
        let pace = room.borrow().pace;
        let flight = Self(Rc::new(RefCell::new(FlightState {
            typed,
            created: now,
            run: None,
            done: false,
            room: Rc::downgrade(room),
            pace,
        })));
        let mut room = room.borrow_mut();
        // An earlier message that is still in the air lands at once; rows go on as they were.
        for earlier in room.flights.drain(..) {
            earlier.end();
        }
        room.flights.push(flight.clone());
        drop(room);
        flight
    }

    pub fn typed(&self) -> TypedText {
        self.0.borrow().typed
    }

    pub fn done(&self) -> bool {
        self.0.borrow().done
    }

    pub fn end(&self) {
        self.0.borrow_mut().done = true;
    }

    /// Being drawn, or about to be.
    pub fn airborne(&self, now: Instant) -> bool {
        let state = self.0.borrow();
        let seen = state.run.as_ref().map_or(state.created, |run| run.drawn);
        !state.done && now.saturating_duration_since(seen) < ABANDONED
    }

    pub fn meta_opacity(&self, now: Instant) -> f32 {
        let state = self.0.borrow();
        if state.done {
            return 1.;
        }
        state.run.as_ref().map_or(0., |run| {
            let age = now.saturating_duration_since(run.started).as_secs_f32() / state.pace;
            ((age - run.path.travel * META_AFTER) / META_IN).clamp(0., 1.)
        })
    }

    /// The box of this frame towards `to`, `None` once it rests there.
    fn advance(
        &self,
        to: Landing,
        type_set: Typeset,
        text: TextBox,
        now: Instant,
    ) -> Option<Moment> {
        let mut state = self.0.borrow_mut();
        if state.done {
            return None;
        }
        let typed = state.typed;
        let pace = state.pace;
        let seconds_since = |since| now.saturating_duration_since(since).as_secs_f32() / pace;
        let room = state.room.clone();
        let run = state.run.get_or_insert_with(|| {
            let path = SendPath::new(takeoff(typed), to, type_set, text);
            if let Some(room) = room.upgrade() {
                room.borrow_mut().tune(room_omega(path.travel));
            }
            Run {
                path,
                started: now,
                aimed: now,
                drawn: now,
            }
        });
        run.drawn = now;
        if !run.path.aims_at(to) {
            run.path.aim(to, seconds_since(run.aimed));
            run.aimed = now;
        }
        let time = seconds_since(run.aimed);
        let age = seconds_since(run.started);
        let moment = Moment {
            frame: run.path.frame(time, age),
            age,
            remaining: run.path.remaining(time, age),
        };
        if moment.remaining <= 0. {
            state.done = true;
            return None;
        }
        Some(moment)
    }
}

fn takeoff(typed: TypedText) -> Takeoff {
    Takeoff {
        left: f32::from(typed.left),
        middle: f32::from(typed.middle),
        bottom: f32::from(typed.bottom),
        right: f32::from(typed.right),
        lines: typed.lines,
        font_size: f32::from(typed.font_size),
    }
}

struct RowPlace {
    /// Its bottom edge: rows stand on the one below, so a row that changes its height stays put.
    y: f32,
    /// The frame it was last drawn in: an older place says nothing about a move.
    frame: u64,
    spring: Option<(Spring, Instant)>,
    born: u64,
}

/// Where each row was drawn last. While a message flies, a row that the layout moves stays where
/// it was and springs to its new place.
pub struct Room {
    rows: HashMap<String, RowPlace>,
    frame: u64,
    omega: f32,
    flights: Vec<Flight>,
    pace: f32,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            rows: HashMap::new(),
            frame: 0,
            omega: ROOM_OMEGA,
            flights: Vec::new(),
            pace: 1.,
        }
    }
}

impl Room {
    pub fn pace(&self) -> f32 {
        self.pace
    }

    pub fn set_pace(&mut self, pace: f32) {
        self.pace = pace;
    }

    pub fn clear(&mut self) {
        self.end();
        self.rows.clear();
    }

    /// A local row and its server copy are one row on screen.
    pub fn rename(&mut self, from: &str, to: &str) {
        if let Some(row) = self.rows.remove(from) {
            self.rows.insert(to.to_owned(), row);
        }
    }

    /// Ends every flight and puts every row in its place.
    pub fn end(&mut self) -> bool {
        let moving = !self.flights.is_empty() || self.rows.values().any(|row| row.spring.is_some());
        for flight in self.flights.drain(..) {
            flight.end();
        }
        for row in self.rows.values_mut() {
            row.spring = None;
        }
        moving
    }

    pub fn begin_frame(&mut self, now: Instant) {
        self.frame += 1;
        let frame = self.frame;
        self.rows.retain(|_, row| frame - row.frame <= KEPT_FRAMES);
        self.flights.retain(|flight| flight.airborne(now));
    }

    /// The spring of the bubble that just took off, for it and for the rows that moved with it.
    fn tune(&mut self, omega: f32) {
        self.omega = omega;
        for row in self.rows.values_mut().filter(|row| row.born == self.frame) {
            if let Some((spring, _)) = &mut row.spring {
                spring.tune(omega, ROOM_DAMPING);
            }
        }
    }

    /// How far below its place the row `key` with its bottom at `y` is drawn, `None` when it rests there. `step`
    /// counts the rows between it and the new message.
    pub fn offset(
        &mut self,
        key: &str,
        y: f32,
        step: usize,
        viewport: f32,
        now: Instant,
    ) -> Option<f32> {
        let frame = self.frame;
        let pace = self.pace;
        let seconds_since = |since| now.saturating_duration_since(since).as_secs_f32() / pace;
        let flying = self.flights.iter().any(|flight| flight.airborne(now));
        let Some(row) = self.rows.get_mut(key) else {
            self.rows.insert(
                key.to_owned(),
                RowPlace {
                    y,
                    frame,
                    spring: None,
                    born: 0,
                },
            );
            return None;
        };
        let seen = row.frame + 1 >= frame;
        let moved = y - row.y;
        row.y = y;
        row.frame = frame;
        if !seen {
            row.spring = None;
        } else if flying && moved.abs() > STILL {
            let (mut spring, since) = row.spring.take().unwrap_or_else(|| {
                row.born = frame;
                let wait = row_delay(step);
                (Spring::new(0., 0., self.omega, ROOM_DAMPING, wait), now)
            });
            spring.aim(0., seconds_since(since), -moved);
            row.spring = Some((spring, now));
        }
        let (spring, since) = row.spring?;
        let time = seconds_since(since);
        let offset = spring.at(time).0;
        if time >= spring.rest() || offset.abs() > viewport * CHASED_SHARE {
            row.spring = None;
            return None;
        }
        Some(offset)
    }
}

/// Counts the frames of the timeline; it goes before the rows.
pub fn room_frame(
    room: &Rc<RefCell<Room>>,
    scroller: Entity<MessageScrollerState>,
) -> impl IntoElement {
    let room = room.clone();
    canvas(
        move |_, _, cx| {
            // A send scrolls to the end and stays there. The wheel, the scrollbar, a page key or
            // a jump leaves it, and whoever scrolls wants to read.
            let left_the_end = !scroller.read(cx).is_following_tail();
            let mut room = room.borrow_mut();
            if left_the_end {
                room.end();
            }
            room.begin_frame(Instant::now());
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// A row of the timeline that makes room for a sent message.
pub fn row_in_room(
    row: impl IntoElement,
    room: Rc<RefCell<Room>>,
    key: String,
    step: usize,
) -> AnyElement {
    RoomRow {
        room,
        key,
        step,
        child: row.into_any_element(),
    }
    .into_any_element()
}

struct RoomRow {
    room: Rc<RefCell<Room>>,
    key: String,
    step: usize,
    child: AnyElement,
}

impl IntoElement for RoomRow {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for RoomRow {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let offset = self.room.borrow_mut().offset(
            &self.key,
            f32::from(bounds.bottom()),
            self.step,
            f32::from(window.viewport_size().height),
            Instant::now(),
        );
        if offset.is_some() {
            window.request_moved_frame();
        }
        let offset = point(px(0.), px(offset.unwrap_or(0.)));
        window.with_element_offset(offset, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// What the flight needs to know about the bubble it ends as.
#[derive(Debug, Clone)]
pub struct SendLook {
    pub flight: Flight,
    /// `None` for a big emoji, which has no bubble.
    pub fill: Option<Hsla>,
    pub corners: Corners<Pixels>,
    pub type_set: Typeset,
    /// How far the bubble's tail reaches past its right edge, zero without one.
    pub tail_room: Pixels,
    /// The layout of the bubble's text, see [`flight_text`].
    pub text: TextProbe,
}

pub type TextProbe = Rc<Cell<Option<LayoutId>>>;

/// Marks the text of a flying bubble, for the flight to find where in the bubble it is.
pub fn flight_text(text: impl IntoElement, probe: TextProbe) -> AnyElement {
    FlightText {
        probe,
        child: text.into_any_element(),
    }
    .into_any_element()
}

struct FlightText {
    probe: TextProbe,
    child: AnyElement,
}

impl IntoElement for FlightText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FlightText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.child.request_layout(window, cx);
        self.probe.set(Some(layout_id));
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// Takes the place of the bubble in the row and hands it to a deferred draw while it flies, so
/// that the timeline does not clip it and it covers the composer. `bubble` has no fill of its own.
pub fn flying_bubble(bubble: impl IntoElement, look: SendLook) -> AnyElement {
    Launch {
        look,
        bubble: Some(bubble.into_any_element()),
        layer: None,
    }
    .into_any_element()
}

struct Launch {
    look: SendLook,
    bubble: Option<AnyElement>,
    layer: Option<AnyElement>,
}

impl IntoElement for Launch {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Launch {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut layer = FlightLayer {
            look: self.look.clone(),
            bubble: self.bubble.take().expect("layout is requested once"),
        }
        .into_any_element();
        let layout_id = layer.request_layout(window, cx);
        self.layer = Some(layer);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let mut layer = self.layer.take()?;
        // A row the list only prepares beyond its edge must not show up over the header or composer.
        let in_view = bounds.intersects(&window.content_mask().bounds);
        if !self.look.flight.done() && in_view {
            let offset = window.element_offset();
            window.defer_draw(layer, offset, 0, None);
            None
        } else {
            layer.prepaint(window, cx);
            Some(layer)
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        layer: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(layer) = layer {
            layer.paint(window, cx);
        }
    }
}

/// The box and the bubble in it, scaled together. The layout is that of the bubble.
struct FlightLayer {
    look: SendLook,
    bubble: AnyElement,
}

#[derive(Clone, Copy)]
struct Flying {
    moment: Moment,
    /// The box before it is scaled around its bottom right corner.
    rect: Bounds<Pixels>,
}

impl IntoElement for FlightLayer {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FlightLayer {
    type RequestLayoutState = ();
    type PrepaintState = Option<Flying>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.bubble.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let to = Landing {
            left: f32::from(bounds.left()),
            right: f32::from(bounds.right()),
            bottom: f32::from(bounds.bottom()),
            height: f32::from(bounds.size.height),
        };
        // Without a probe the whole bubble counts as its text.
        let text = self.look.text.get().map_or(
            TextBox {
                left: 0.,
                top: 0.,
                height: to.height,
            },
            |layout_id| {
                let text = window.layout_bounds(layout_id);
                TextBox {
                    left: f32::from(text.left() - bounds.left()),
                    top: f32::from(text.top() - bounds.top()),
                    height: f32::from(text.size.height),
                }
            },
        );
        let moment = bounds
            .intersects(&window.content_mask().bounds)
            .then(|| {
                self.look
                    .flight
                    .advance(to, self.look.type_set, text, Instant::now())
            })
            .flatten();
        let Some(moment) = moment else {
            self.bubble.prepaint(window, cx);
            return None;
        };
        window.request_moved_frame();
        let frame = moment.frame;
        let rect = Bounds {
            origin: point(
                px(frame.right - frame.width),
                px(frame.bottom) - bounds.size.height,
            ),
            size: size(px(frame.width), bounds.size.height),
        };
        window.with_element_scale(frame.scale, rect.bottom_right(), |window| {
            window.with_element_offset(rect.origin - bounds.origin, |window| {
                self.bubble.prepaint(window, cx);
            });
        });
        Some(Flying { moment, rect })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        flying: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(Flying { moment, rect }) = *flying else {
            if let Some(color) = self.look.fill {
                let corners = self.look.corners.clamp_radii_for_quad_size(bounds.size);
                window.paint_quad(fill(bounds, color).corner_radii(corners));
            }
            self.bubble.paint(window, cx);
            return;
        };
        window.with_element_scale(moment.frame.scale, rect.bottom_right(), |window| {
            if let Some(color) = self.look.fill {
                let shown = smoothstep(moment.age / FILL_IN);
                let corners = self.look.corners.clamp_radii_for_quad_size(rect.size);
                let lifted = shown * (moment.remaining / SHADOW_OUT).min(1.);
                window.paint_drop_shadows(
                    rect,
                    corners,
                    &[BoxShadow {
                        color: hsla(0., 0., 0., SHADOW_ALPHA * lifted),
                        offset: point(px(0.), px(2.)),
                        blur_radius: px(6.),
                        spread_radius: px(0.),
                        inset: false,
                    }],
                );
                window.paint_quad(fill(rect, color.opacity(shown)).corner_radii(corners));
            }
            let mut seen = rect;
            seen.size.width += self.look.tail_room;
            let mask = ContentMask { bounds: seen };
            window.with_content_mask(Some(mask), |window| self.bubble.paint(window, cx));
        });
    }
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::*;

    use super::*;

    fn typed() -> TypedText {
        TypedText {
            left: px(320.),
            middle: px(720.),
            bottom: px(730.),
            right: px(900.),
            lines: 1,
            font_size: px(14.),
        }
    }

    fn landing() -> Landing {
        Landing {
            left: 1000.,
            right: 1140.,
            bottom: 640.,
            height: 36.,
        }
    }

    fn type_set() -> Typeset {
        Typeset {
            line_height: 20.,
            font_size: 13.5,
        }
    }

    fn text_box() -> TextBox {
        TextBox {
            left: 12.,
            top: 8.,
            height: 20.,
        }
    }

    struct Sent {
        look: SendLook,
    }

    impl Render for Sent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(flying_bubble(
                div()
                    .debug_selector(|| "flying".into())
                    .absolute()
                    .left(px(500.))
                    .top(px(100.))
                    .w(px(140.))
                    .h(px(36.)),
                self.look.clone(),
            ))
        }
    }

    #[gpui_kit::test]
    fn the_bubble_is_first_drawn_on_the_typed_text(cx: &mut TestAppContext) {
        let room = Rc::new(RefCell::new(Room::default()));
        let look = SendLook {
            flight: Flight::new(typed(), &room, Instant::now()),
            fill: Some(black()),
            corners: Corners::all(px(8.)),
            tail_room: px(0.),
            type_set: type_set(),
            text: TextProbe::default(),
        };
        let window = cx.add_window(|_, _| Sent { look });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| window.render_frame(cx));
        let drawn = visual.debug_bounds("flying").expect("bubble");
        // Far below its layout place (500 to 640, down to 136) and left of it: on the typed text.
        // Loose, as the flight goes on while the test draws.
        assert!(drawn.bottom() > px(400.), "{drawn:?}");
        assert!(drawn.left() < px(450.), "{drawn:?}");
    }

    #[test]
    fn a_sent_message_flies_until_it_rests_and_shows_its_time_late() {
        let now = Instant::now();
        let room = Rc::new(RefCell::new(Room::default()));
        let flight = Flight::new(typed(), &room, now);
        let start = flight
            .advance(landing(), type_set(), text_box(), now)
            .expect("flying");
        assert_eq!(start.age, 0.);
        assert_eq!(flight.meta_opacity(now), 0.);
        let late = now + Duration::from_millis(700);
        assert!(
            flight
                .advance(landing(), type_set(), text_box(), late)
                .is_some()
        );
        assert_eq!(flight.meta_opacity(late), 1.);
        let landed = now + Duration::from_secs(4);
        assert!(
            flight
                .advance(landing(), type_set(), text_box(), landed)
                .is_none()
        );
        assert!(flight.done());
    }

    struct Framed {
        room: Rc<RefCell<Room>>,
        scroller: Entity<MessageScrollerState>,
    }

    impl Render for Framed {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(room_frame(&self.room, self.scroller.clone()))
        }
    }

    #[gpui_kit::test]
    fn leaving_the_end_of_the_list_ends_the_flight(cx: &mut TestAppContext) {
        let room = Rc::new(RefCell::new(Room::default()));
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let window = cx.add_window(|_, _| Framed {
            room: room.clone(),
            scroller: scroller.clone(),
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let flight = Flight::new(typed(), &room, Instant::now());
        // The scroll of a send keeps the list at its end.
        scroller.update(&mut visual, |scroller, cx| scroller.scroll_to_end(cx));
        visual.update(|window, cx| window.render_frame(cx));
        assert!(!flight.done());
        scroller.update(&mut visual, |scroller, _| scroller.stop_following());
        visual.update(|window, cx| window.render_frame(cx));
        assert!(flight.done());
    }

    struct Standing {
        room: Rc<RefCell<Room>>,
        scroller: Entity<MessageScrollerState>,
        height: f32,
    }

    impl Render for Standing {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let row = div()
                .debug_selector(|| "row".into())
                .w(px(100.))
                .h(px(self.height));
            div()
                .size_full()
                .child(room_frame(&self.room, self.scroller.clone()))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(300. - self.height))
                        .child(row_in_room(row, self.room.clone(), "a".to_owned(), 0)),
                )
        }
    }

    #[gpui_kit::test]
    fn a_row_that_changes_its_height_keeps_standing_where_it_is(cx: &mut TestAppContext) {
        let room = Rc::new(RefCell::new(Room::default()));
        let scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
        let window = cx.add_window(|_, _| Standing {
            room: room.clone(),
            scroller,
            height: 82.,
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| window.render_frame(cx));
        let _flight = Flight::new(typed(), &room, Instant::now());
        window
            .update(&mut visual, |view, _, cx| {
                view.height = 36.;
                cx.notify();
            })
            .expect("window");
        visual.update(|window, cx| window.render_frame(cx));
        let drawn = visual.debug_bounds("row").expect("row");
        assert_eq!((drawn.top(), drawn.bottom()), (px(264.), px(300.)));
    }

    #[test]
    fn a_slow_flight_and_its_rows_take_the_same_way_in_more_time() {
        let now = Instant::now();
        let place_after = |pace: f32, later: Duration| {
            let room = Rc::new(RefCell::new(Room::default()));
            room.borrow_mut().set_pace(pace);
            room.borrow_mut().begin_frame(now);
            room.borrow_mut().offset("a", 600., 0, 800., now);
            let flight = Flight::new(typed(), &room, now);
            flight.advance(landing(), type_set(), text_box(), now);
            room.borrow_mut().begin_frame(now);
            room.borrow_mut().offset("a", 564., 0, 800., now);
            let moment = flight
                .advance(landing(), type_set(), text_box(), now + later)
                .expect("flying");
            room.borrow_mut().begin_frame(now + later);
            let row = room.borrow_mut().offset("a", 564., 0, 800., now + later);
            (moment.frame.bottom, row.expect("moving"))
        };
        let normal = place_after(1., Duration::from_millis(100));
        let slow = place_after(1.5, Duration::from_millis(150));
        assert!((normal.0 - slow.0).abs() < 0.01, "{normal:?} {slow:?}");
        assert!((normal.1 - slow.1).abs() < 0.01, "{normal:?} {slow:?}");
    }

    #[test]
    fn a_new_flight_lands_the_one_before_it_and_leaves_the_rows_moving() {
        let now = Instant::now();
        let room = Rc::new(RefCell::new(Room::default()));
        room.borrow_mut().begin_frame(now);
        room.borrow_mut().offset("a", 600., 0, 800., now);
        let first = Flight::new(typed(), &room, now);
        room.borrow_mut().begin_frame(now);
        room.borrow_mut().offset("a", 564., 0, 800., now);
        let second = Flight::new(typed(), &room, now);
        assert!(first.done() && !second.done());
        let next = now + Duration::from_millis(100);
        room.borrow_mut().begin_frame(next);
        assert!(room.borrow_mut().offset("a", 564., 0, 800., next).is_some());
    }

    #[test]
    fn places_of_rows_that_are_not_drawn_are_forgotten() {
        let now = Instant::now();
        let mut room = Room::default();
        room.begin_frame(now);
        room.offset("a", 600., 0, 800., now);
        for _ in 0..KEPT_FRAMES {
            room.begin_frame(now);
        }
        assert_eq!(room.rows.len(), 1);
        room.begin_frame(now);
        assert!(room.rows.is_empty());
    }

    #[test]
    fn a_row_that_moves_up_starts_where_it_was_and_settles() {
        let now = Instant::now();
        let room = Rc::new(RefCell::new(Room::default()));
        room.borrow_mut().begin_frame(now);
        assert_eq!(room.borrow_mut().offset("a", 600., 0, 800., now), None);
        let flight = Flight::new(typed(), &room, now);
        room.borrow_mut().begin_frame(now);
        assert_eq!(room.borrow_mut().offset("a", 564., 0, 800., now), Some(36.));
        let next = now + Duration::from_millis(100);
        room.borrow_mut().begin_frame(next);
        let on_the_way = room.borrow_mut().offset("a", 564., 0, 800., next).unwrap();
        assert!(on_the_way > 0. && on_the_way < 36.);
        // A second message goes on from where the row is.
        let second = room.borrow_mut().offset("a", 528., 0, 800., next).unwrap();
        assert!((second - on_the_way - 36.).abs() < 0.001);
        let settled = now + Duration::from_millis(990);
        flight.end();
        room.borrow_mut().begin_frame(settled);
        assert_eq!(
            room.borrow_mut()
                .offset("a", 528., 0, 800., settled + Duration::from_secs(3)),
            None
        );
    }

    #[test]
    fn rows_stay_put_without_a_flight_and_after_a_scroll() {
        let now = Instant::now();
        let room = Rc::new(RefCell::new(Room::default()));
        room.borrow_mut().begin_frame(now);
        room.borrow_mut().offset("a", 600., 0, 800., now);
        room.borrow_mut().begin_frame(now);
        assert_eq!(room.borrow_mut().offset("a", 500., 0, 800., now), None);
        let flight = Flight::new(typed(), &room, now);
        room.borrow_mut().begin_frame(now);
        assert!(room.borrow_mut().offset("a", 464., 0, 800., now).is_some());
        assert!(room.borrow_mut().end());
        assert!(flight.done());
        room.borrow_mut().begin_frame(now);
        assert_eq!(room.borrow_mut().offset("a", 300., 0, 800., now), None);
    }
}
