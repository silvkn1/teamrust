use std::time::{Duration, Instant};

use gpui_kit::*;

use super::send_flight::{Flight, SendLook, flying_bubble};

pub const OWN_APPEAR: Duration = Duration::from_millis(450);
pub const INCOMING_APPEAR: Duration = Duration::from_millis(300);

const OWN_RISE: f32 = 56.;
const OWN_START_OPACITY: f32 = 0.5;
const OWN_FADE_SHARE: f32 = 0.4;
const INCOMING_START_SCALE: f32 = 0.6;
/// Back easing of the incoming bubble: 1.4 passes the full size by just under 3 %.
const INCOMING_BACK: f32 = 1.4;
const INCOMING_FADE_SHARE: f32 = 0.4;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearKind {
    Own,
    Incoming,
}

impl AppearKind {
    pub fn duration(self) -> Duration {
        match self {
            Self::Own => OWN_APPEAR,
            Self::Incoming => INCOMING_APPEAR,
        }
    }
}

/// A message that is on its way into the timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct Appearing {
    pub kind: AppearKind,
    pub since: Instant,
    /// The way of a sent message from the composer to its bubble.
    pub flight: Option<Flight>,
    /// The factor of the animation speed setting.
    pub pace: f32,
}

impl Appearing {
    pub fn duration(&self) -> Duration {
        self.kind.duration().mul_f32(self.pace)
    }

    /// Whether it still has to move. A flight takes as long as its way does.
    pub fn moving(&self) -> bool {
        match &self.flight {
            Some(flight) => !flight.done(),
            None => self.progress() < 1.,
        }
    }

    pub fn progress(&self) -> f32 {
        progress_since(self.since, self.duration())
    }
}

pub fn progress_since(since: Instant, duration: Duration) -> f32 {
    (since.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppearFrame {
    pub offset_x: f32,
    pub offset_y: f32,
    pub opacity: f32,
}

/// The whole row. An own message only moves like this when the composer box is not known.
pub fn appear_frame(kind: AppearKind, progress: f32) -> AppearFrame {
    let progress = progress.clamp(0., 1.);
    match kind {
        AppearKind::Own => {
            let fade = ease_out_cubic(progress / OWN_FADE_SHARE);
            AppearFrame {
                offset_x: 0.,
                offset_y: (1. - ease_out_quart(progress)) * OWN_RISE,
                opacity: OWN_START_OPACITY + (1. - OWN_START_OPACITY) * fade,
            }
        }
        AppearKind::Incoming => AppearFrame {
            offset_x: 0.,
            offset_y: 0.,
            opacity: ease_out_cubic(progress / INCOMING_FADE_SHARE),
        },
    }
}

pub fn incoming_scale(progress: f32) -> f32 {
    INCOMING_START_SCALE + (1. - INCOMING_START_SCALE) * ease_out_back(progress, INCOMING_BACK)
}

#[derive(Debug, Clone)]
pub enum BubbleMotion {
    Send(SendLook),
    Receive { since: Instant, duration: Duration },
}

pub fn bubble_in_motion(bubble: impl IntoElement, motion: Option<BubbleMotion>) -> AnyElement {
    match motion {
        None => bubble.into_any_element(),
        Some(BubbleMotion::Receive { since, duration }) => {
            let progress = progress_since(since, duration);
            scaled_bubble(bubble, incoming_scale(progress), progress < 1.)
        }
        Some(BubbleMotion::Send(look)) => flying_bubble(bubble, look),
    }
}

/// Paints `child` scaled around its bottom left corner. `running` asks for the next frame.
pub fn scaled_bubble(child: impl IntoElement, scale: f32, running: bool) -> AnyElement {
    ScaledBubble {
        scale,
        running,
        child: child.into_any_element(),
    }
    .into_any_element()
}

struct ScaledBubble {
    scale: f32,
    running: bool,
    child: AnyElement,
}

impl IntoElement for ScaledBubble {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ScaledBubble {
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
        if self.running {
            window.request_animation_frame();
        }
        window.with_element_scale(self.scale, bounds.bottom_left(), |window| {
            self.child.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_scale(self.scale, bounds.bottom_left(), |window| {
            self.child.paint(window, cx);
        });
    }
}

fn ease_out_cubic(progress: f32) -> f32 {
    1. - (1. - progress.clamp(0., 1.)).powi(3)
}

fn ease_out_quart(progress: f32) -> f32 {
    1. - (1. - progress.clamp(0., 1.)).powi(4)
}

/// Passes 1 once and settles on it. A larger `back` passes it further.
pub fn ease_out_back(progress: f32, back: f32) -> f32 {
    let left = progress.clamp(0., 1.) - 1.;
    1. + (back + 1.) * left.powi(3) + back * left.powi(2)
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use gpui_kit::*;

    use super::{AppearFrame, AppearKind, OWN_RISE, appear_frame, incoming_scale, scaled_bubble};

    fn steps() -> impl Iterator<Item = f32> {
        (0..=200).map(|step| step as f32 / 200.)
    }

    #[test]
    fn both_kinds_settle_on_the_resting_place() {
        for kind in [AppearKind::Own, AppearKind::Incoming] {
            assert_eq!(
                appear_frame(kind, 1.),
                AppearFrame {
                    offset_x: 0.,
                    offset_y: 0.,
                    opacity: 1.
                }
            );
        }
    }

    #[test]
    fn own_messages_glide_up_from_behind_the_composer_without_overshoot() {
        let start = appear_frame(AppearKind::Own, 0.);
        assert_eq!(start.offset_y, OWN_RISE);
        assert!(steps().all(|progress| {
            let frame = appear_frame(AppearKind::Own, progress);
            frame.offset_y >= 0. && frame.offset_x == 0.
        }));
    }

    #[test]
    fn incoming_rows_fade_in_early_and_stay_in_place() {
        assert_eq!(appear_frame(AppearKind::Incoming, 0.).opacity, 0.);
        assert_eq!(appear_frame(AppearKind::Incoming, 0.4).opacity, 1.);
        assert!(steps().all(|progress| {
            let frame = appear_frame(AppearKind::Incoming, progress);
            frame.offset_x == 0. && frame.offset_y == 0.
        }));
    }

    #[test]
    fn incoming_bubbles_grow_and_settle_at_full_size() {
        assert!((incoming_scale(0.) - 0.6).abs() < 0.001);
        assert!((incoming_scale(1.) - 1.).abs() < 0.001);
        let largest = steps().map(incoming_scale).fold(0., f32::max);
        assert!(largest > 1. && largest <= 1.03, "{largest}");
    }

    struct ScaledSquare;

    impl Render for ScaledSquare {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(scaled_bubble(
                div()
                    .absolute()
                    .left(px(10.))
                    .top(px(10.))
                    .w(px(100.))
                    .h(px(40.))
                    .overflow_hidden()
                    .rounded(px(8.))
                    .bg(black())
                    .child(div().size_full().bg(white())),
                0.5,
                false,
            ))
        }
    }

    /// The vendored GPUI is not a workspace member, so its scale is checked from here.
    #[gpui_kit::test]
    fn a_scaled_bubble_paints_its_quads_and_masks_around_the_bottom_left(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| ScaledSquare);
        cx.run_until_parked();
        let (quads, scale) = cx
            .update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                (window.painted_quads(), window.scale_factor())
            })
            .expect("window");
        let mapped = |x: f32, y: f32, width: f32, height: f32| {
            Bounds::new(
                point(ScaledPixels(x * scale), ScaledPixels(y * scale)),
                size(ScaledPixels(width * scale), ScaledPixels(height * scale)),
            )
        };
        let outer = quads
            .iter()
            .find(|quad| {
                quad.bounds == mapped(10., 30., 50., 20.) && quad.corner_radii.top_left.0 > 0.
            })
            .expect("the scaled quad");
        assert_eq!(outer.corner_radii.top_left, ScaledPixels(4. * scale));
        let inner = quads
            .iter()
            .find(|quad| {
                quad.bounds == mapped(10., 30., 50., 20.) && quad.corner_radii.top_left.0 == 0.
            })
            .expect("the scaled child");
        assert_eq!(inner.content_mask.bounds, mapped(10., 30., 50., 20.));
    }
}
