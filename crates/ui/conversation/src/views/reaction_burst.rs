//! Small copies of an emoji that fly out of its chip when the user adds the reaction. They are
//! painted over everything, so nothing in the layout moves.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::emoticons;
use crate::rows::reaction_glyph;

pub const BURST: Duration = Duration::from_millis(600);
const COPIES: usize = 8;
const COPY_SIZE: f32 = 11.;
/// How far the copies get from the middle of the chip.
const REACH: f32 = 34.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Burst {
    glyph: String,
    since: Instant,
    duration: Duration,
}

impl Burst {
    /// `pace` is the animation speed factor.
    pub fn new(glyph: &str, since: Instant, pace: f32) -> Self {
        Self {
            glyph: plain(glyph),
            since,
            duration: BURST.mul_f32(pace),
        }
    }

    pub fn running(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < self.duration
    }

    /// Whether this is the burst of the chip with `glyph`, whatever its skin tone.
    pub fn of(&self, glyph: &str) -> bool {
        self.glyph == plain(glyph)
    }
}

fn plain(glyph: &str) -> String {
    emoticons::without_tone(&reaction_glyph(glyph))
}

/// Where one copy is, from the middle of the chip, and how opaque it is.
fn copy_at(index: usize, progress: f32) -> (f32, f32, f32) {
    let progress = progress.clamp(0., 1.);
    let angle = TAU * (index as f32 + 0.5) / COPIES as f32;
    let far = REACH * (1. - (1. - progress).powi(3));
    (
        angle.cos() * far,
        angle.sin() * far,
        1. - progress * progress,
    )
}

/// Fills the chip it is a child of and draws the copies around it. `emoji` draws one at a size.
pub fn burst_layer(burst: &Burst, emoji: impl Fn(f32) -> AnyElement) -> impl IntoElement {
    let now = Instant::now();
    let progress =
        now.saturating_duration_since(burst.since).as_secs_f32() / burst.duration.as_secs_f32();
    let copies: Vec<(Point<Pixels>, AnyElement)> = (0..if burst.running(now) { COPIES } else { 0 })
        .map(|index| {
            let (x, y, opacity) = copy_at(index, progress);
            let copy = div().opacity(opacity).child(emoji(COPY_SIZE));
            (point(px(x), px(y)), copy.into_any_element())
        })
        .collect();
    canvas(
        move |bounds, window, cx| {
            // A row the list only prepares beyond its edge must not burst over the header.
            if copies.is_empty() || !bounds.intersects(&window.content_mask().bounds) {
                return;
            }
            window.request_animation_frame();
            for (offset, mut copy) in copies {
                let size = copy.layout_as_root(AvailableSpace::min_size(), window, cx);
                let middle = point(size.width / 2., size.height / 2.);
                window.defer_draw(copy, bounds.center() + offset - middle, 1, None);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use gpui_kit::test::TestWindowExt as _;

    use super::*;

    #[test]
    fn copies_fly_out_and_are_gone_within_600_ms() {
        let now = Instant::now();
        let burst = Burst::new("👍", now, 1.);
        assert!(burst.running(now + Duration::from_millis(599)));
        assert!(!burst.running(now + Duration::from_millis(600)));
        assert!(Burst::new("👍", now, 1.5).running(now + Duration::from_millis(899)));
        for index in 0..COPIES {
            let (x, y, opacity) = copy_at(index, 0.);
            assert_eq!((x, y, opacity), (0., 0., 1.));
            let (x, y, opacity) = copy_at(index, 1.);
            assert!((x.hypot(y) - REACH).abs() < 0.001);
            assert_eq!(opacity, 0.);
        }
    }

    struct Chip(Burst);

    impl Render for Chip {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let copy = |size: f32| {
                div()
                    .debug_selector(|| "copy".into())
                    .size(px(size))
                    .into_any_element()
            };
            div().size_full().child(
                div()
                    .absolute()
                    .left(px(100.))
                    .top(px(100.))
                    .w(px(40.))
                    .h(px(24.))
                    .child(burst_layer(&self.0, copy)),
            )
        }
    }

    #[gpui_kit::test]
    fn the_copies_are_painted_around_the_chip_and_outside_it(cx: &mut TestAppContext) {
        let burst = Burst::new("👍", Instant::now() - Duration::from_millis(300), 1.);
        let window = cx.add_window(|_, _| Chip(burst));
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| window.render_frame(cx));
        let copy = visual.debug_bounds("copy").expect("a copy");
        let from_middle = copy.center() - point(px(120.), px(112.));
        let far = f32::from(from_middle.x).hypot(f32::from(from_middle.y));
        assert!(far > 20. && far <= REACH + 1., "{far}");
    }

    #[test]
    fn a_chip_bursts_for_its_emoji_in_any_form() {
        let burst = Burst::new("like", Instant::now(), 1.);
        assert!(burst.of("👍"));
        assert!(burst.of("👍🏽"));
        assert!(!burst.of("❤️"));
    }
}
