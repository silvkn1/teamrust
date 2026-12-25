//! The motion of a sent message, as plain maths. Times are in seconds, places in window pixels.
//! Both kinds of motion can be re-aimed at any moment and carry on with the speed they have.

use std::f32::consts::PI;

/// Up and sideways arrive together: the spring is this many radians over the travel time.
const RISE_TURNS: f32 = 5.4;
const RISE_DAMPING: f32 = 0.72;
/// Older rows follow a bit quicker and looser than the bubble rises.
const ROOM_QUICKER: f32 = 1.1;
pub const ROOM_DAMPING: f32 = 0.62;
/// For rows that move before the bubble has its travel time.
pub const ROOM_OMEGA: f32 = 9.5;
const ROW_DELAY: f32 = 0.007;
const DELAYED_ROWS: usize = 14;
const REST_DISTANCE: f32 = 0.3;
const REAIM_TIME: f32 = 0.26;
const SHORTEST_TRAVEL: f32 = 0.5;
const LONGEST_TRAVEL: f32 = 0.86;
const PIXELS_PER_EXTRA_SECOND: f32 = 3000.;
const LIFT: f32 = 0.045;
/// The box starts this far right of the text input, where the send button is.
const PAST_INPUT: f32 = 8.;

/// A damped spring from `x` to `to`, which starts after `wait`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    x: f32,
    v: f32,
    pub to: f32,
    omega: f32,
    zeta: f32,
    wait: f32,
}

impl Spring {
    pub fn new(from: f32, to: f32, omega: f32, zeta: f32, wait: f32) -> Self {
        Self {
            x: from,
            v: 0.,
            to,
            omega,
            zeta: zeta.min(0.999),
            wait,
        }
    }

    /// Position and speed.
    pub fn at(&self, time: f32) -> (f32, f32) {
        let time = time - self.wait;
        if time <= 0. {
            return (self.x, self.v);
        }
        let distance = self.x - self.to;
        let decay = self.zeta * self.omega;
        let turn = self.omega * (1. - self.zeta * self.zeta).sqrt();
        let sideways = (self.v + decay * distance) / turn;
        let fade = (-decay * time).exp();
        let (sin, cos) = (turn * time).sin_cos();
        (
            self.to + fade * (distance * cos + sideways * sin),
            fade * (self.v * cos - (distance * turn + decay * sideways) * sin),
        )
    }

    /// Goes on to `to` from where it is at `time`, which becomes the new time 0. `jump` moves
    /// it at once, to make good a move of what it is measured from.
    pub fn aim(&mut self, to: f32, time: f32, jump: f32) {
        let (x, v) = self.at(time);
        self.x = x + jump;
        self.v = v;
        self.to = to;
        self.wait = (self.wait - time).max(0.);
    }

    /// A softer or stiffer spring, for one that has not started yet.
    pub fn tune(&mut self, omega: f32, zeta: f32) {
        self.omega = omega;
        self.zeta = zeta.min(0.999);
    }

    /// When it is within a third of a pixel for good.
    pub fn rest(&self) -> f32 {
        let size = (self.x - self.to).hypot(self.v / self.omega) * 1.5;
        self.wait + (size / REST_DISTANCE).ln().max(0.) / (self.zeta * self.omega)
    }
}

/// Minimum-jerk path: eases in and out with continuous speed and acceleration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glide {
    factors: [f32; 6],
    pub to: f32,
    pub time: f32,
}

impl Glide {
    pub fn new(from: f32, to: f32, time: f32) -> Self {
        Self::plan(from, 0., 0., to, time)
    }

    fn plan(x: f32, v: f32, a: f32, to: f32, time: f32) -> Self {
        let distance = to - x;
        Self {
            factors: [
                x,
                v,
                a / 2.,
                (20. * distance - 12. * v * time - 3. * a * time * time) / (2. * time.powi(3)),
                (-30. * distance + 16. * v * time + 3. * a * time * time) / (2. * time.powi(4)),
                (12. * distance - 6. * v * time - a * time * time) / (2. * time.powi(5)),
            ],
            to,
            time,
        }
    }

    /// Position, speed and acceleration.
    pub fn at(&self, time: f32) -> (f32, f32, f32) {
        if time >= self.time {
            return (self.to, 0., 0.);
        }
        let t = time.max(0.);
        let [c0, c1, c2, c3, c4, c5] = self.factors;
        (
            c0 + t * (c1 + t * (c2 + t * (c3 + t * (c4 + t * c5)))),
            c1 + t * (2. * c2 + t * (3. * c3 + t * (4. * c4 + t * 5. * c5))),
            2. * c2 + t * (6. * c3 + t * (12. * c4 + t * 20. * c5)),
        )
    }

    /// As [`Spring::aim`].
    pub fn aim(&mut self, to: f32, time: f32) {
        let (x, v, a) = self.at(time);
        *self = Self::plan(x, v, a, to, (self.time - time).max(REAIM_TIME));
    }
}

/// Longer trips take longer, so the text never races across a wide window.
pub fn travel_time(distance: f32) -> f32 {
    (SHORTEST_TRAVEL + distance.abs() / PIXELS_PER_EXTRA_SECOND)
        .clamp(SHORTEST_TRAVEL, LONGEST_TRAVEL)
}

/// The scale at take-off, at which the text is as large as it was typed.
pub fn takeoff_scale(typed_font: f32, bubble_font: f32) -> f32 {
    (typed_font / bubble_font).clamp(0.85, 1.3)
}

/// From `start` to 1, lifted a little on the way; the lift is over before touchdown.
pub fn scale_at(start: f32, travel: f32, age: f32) -> f32 {
    let share = smoothstep(age / (travel * 0.6));
    let lift = (PI * (age / (travel * 0.8)).clamp(0., 1.)).sin();
    start + (1. - start) * share + LIFT * lift * lift
}

/// The unscaled width of the box whose sides are `sides` apart on screen. Never narrower than the
/// bubble, or its text would be cut off.
pub fn visible_width(sides: f32, scale: f32, bubble: f32) -> f32 {
    (sides / scale).max(bubble)
}

/// How long the row `step` places above the new one waits before it makes room.
pub fn row_delay(step: usize) -> f32 {
    step.min(DELAYED_ROWS) as f32 * ROW_DELAY
}

/// The spring of the rows that make room for a bubble with this travel time.
pub fn room_omega(travel: f32) -> f32 {
    RISE_TURNS / travel * ROOM_QUICKER
}

pub fn smoothstep(share: f32) -> f32 {
    let share = share.clamp(0., 1.);
    share * share * (3. - 2. * share)
}

/// Where the typed text stood.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Takeoff {
    pub left: f32,
    /// Middle of the first line and bottom of the last one.
    pub middle: f32,
    pub bottom: f32,
    /// Right edge of the text input.
    pub right: f32,
    pub lines: usize,
    pub font_size: f32,
}

/// The bubble the message ends as.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Landing {
    pub left: f32,
    pub right: f32,
    pub bottom: f32,
    pub height: f32,
}

/// How the bubble sets its text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Typeset {
    pub line_height: f32,
    pub font_size: f32,
}

/// Where the text is in the bubble, from its top left. A quote may be above it, and time, picture
/// or card below.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBox {
    pub left: f32,
    pub top: f32,
    pub height: f32,
}

/// The box at one moment: its bottom right corner, its unscaled width and the scale around
/// that corner. The height is that of the bubble all the way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxFrame {
    pub right: f32,
    pub bottom: f32,
    pub width: f32,
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SendPath {
    pub travel: f32,
    start_scale: f32,
    left: Glide,
    right: Glide,
    rise: Spring,
}

impl SendPath {
    /// Takes off with the text exactly where, and as large as, it was typed.
    pub fn new(from: Takeoff, to: Landing, type_set: Typeset, text: TextBox) -> Self {
        let start_scale = takeoff_scale(from.font_size, type_set.font_size);
        let left = from.left - text.left * start_scale;
        // A single line lands on the typed one by its middle, more lines by their last bottom.
        let bottom = if from.lines == 1 && text.height < type_set.line_height * 1.5 {
            let below_middle = to.height - text.top - type_set.line_height / 2.;
            from.middle + below_middle * start_scale
        } else {
            from.bottom + (to.height - text.top - text.height) * start_scale
        };
        let right = (from.right + PAST_INPUT).max(left + (to.right - to.left) * start_scale);
        let travel = travel_time(to.left - left);
        Self {
            travel,
            start_scale,
            left: Glide::new(left, to.left, travel),
            right: Glide::new(right, to.right, travel),
            rise: Spring::new(bottom, to.bottom, RISE_TURNS / travel, RISE_DAMPING, 0.),
        }
    }

    pub fn aims_at(&self, to: Landing) -> bool {
        (self.left.to - to.left).abs() <= REST_DISTANCE
            && (self.right.to - to.right).abs() <= REST_DISTANCE
            && (self.rise.to - to.bottom).abs() <= REST_DISTANCE
    }

    /// Changes the target at `time` since the last aim, which becomes the new time 0.
    pub fn aim(&mut self, to: Landing, time: f32) {
        self.left.aim(to.left, time);
        self.right.aim(to.right, time);
        self.rise.aim(to.bottom, time, 0.);
    }

    /// `time` counts from the last aim, `age` from the take-off.
    pub fn frame(&self, time: f32, age: f32) -> BoxFrame {
        let scale = scale_at(self.start_scale, self.travel, age);
        let (left, right) = (self.left.at(time).0, self.right.at(time).0);
        BoxFrame {
            right,
            bottom: self.rise.at(time).0,
            width: visible_width(right - left, scale, self.right.to - self.left.to),
            scale,
        }
    }

    /// How long until the box rests on the bubble, 0 once it does.
    pub fn remaining(&self, time: f32, age: f32) -> f32 {
        (self.left.time.max(self.right.time).max(self.rise.rest()) - time)
            .max(self.travel - age)
            .max(0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f32, right: f32, within: f32) -> bool {
        (left - right).abs() <= within
    }

    fn typed() -> Takeoff {
        Takeoff {
            left: 320.,
            middle: 720.,
            bottom: 730.,
            right: 900.,
            lines: 1,
            font_size: 14.,
        }
    }

    fn bubble() -> Landing {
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

    /// Where the text's left edge and the given distance above the box's bottom are at take-off.
    fn takeoff_of(
        from: Takeoff,
        height: f32,
        type_set: Typeset,
        text: TextBox,
        above_bottom: f32,
    ) -> (f32, f32) {
        let to = Landing { height, ..bubble() };
        let frame = SendPath::new(from, to, type_set, text).frame(0., 0.);
        let left = frame.right - frame.width * frame.scale;
        (
            left + text.left * frame.scale,
            frame.bottom - above_bottom * frame.scale,
        )
    }

    #[test]
    fn a_spring_starts_at_from_and_rests_on_to() {
        let spring = Spring::new(100., 40., 10., 0.72, 0.);
        assert_eq!(spring.at(0.), (100., 0.));
        let rest = spring.rest();
        assert!(rest > 0. && close(spring.at(rest).0, 40., REST_DISTANCE));
        assert_eq!(Spring::new(40., 40., 10., 0.72, 0.).rest(), 0.);
    }

    #[test]
    fn a_glide_starts_at_from_and_ends_on_to() {
        let glide = Glide::new(100., 40., 0.6);
        assert_eq!(glide.at(0.), (100., 0., 0.));
        assert_eq!(glide.at(0.6), (40., 0., 0.));
        assert!(close(glide.at(0.5999).0, 40., 0.01));
    }

    #[test]
    fn a_new_aim_keeps_position_and_speed() {
        let mut spring = Spring::new(100., 40., 10., 0.72, 0.);
        let before = spring.at(0.2);
        spring.aim(10., 0.2, 0.);
        assert!(close(spring.at(0.).0, before.0, 0.001) && close(spring.at(0.).1, before.1, 0.001));
        assert!(close(spring.at(spring.rest()).0, 10., REST_DISTANCE));

        let mut glide = Glide::new(100., 40., 0.6);
        let before = glide.at(0.2);
        glide.aim(10., 0.2);
        let after = glide.at(0.);
        assert!(close(after.0, before.0, 0.001) && close(after.1, before.1, 0.001));
        assert_eq!(glide.at(glide.time).0, 10.);
    }

    #[test]
    fn a_jump_moves_the_spring_and_a_waiting_one_holds_still() {
        let mut spring = Spring::new(0., 0., 10., 0.62, 0.014);
        spring.aim(0., 0., 36.);
        assert_eq!(spring.at(0.), (36., 0.));
        assert_eq!(spring.at(0.014), (36., 0.));
        assert!(spring.at(0.1).0 < 36.);
    }

    #[test]
    fn the_travel_time_has_limits() {
        assert_eq!(travel_time(0.), 0.5);
        assert!(close(travel_time(-600.), 0.7, 0.001));
        assert_eq!(travel_time(5000.), 0.86);
    }

    #[test]
    fn the_scale_goes_from_the_typed_size_to_one() {
        assert_eq!(scale_at(1.2, 0.6, 0.), 1.2);
        assert!(close(scale_at(1.2, 0.6, 0.6), 1., 0.0001));
        assert!(scale_at(1., 0.6, 0.24) > 1.04);
        assert_eq!(takeoff_scale(14., 13.5), 14. / 13.5);
        assert_eq!(takeoff_scale(30., 13.5), 1.3);
        assert_eq!(takeoff_scale(5., 13.5), 0.85);
    }

    #[test]
    fn rows_make_room_from_the_new_one_upwards() {
        assert_eq!(row_delay(0), 0.);
        assert!((1..15).all(|step| row_delay(step) > row_delay(step - 1)));
        assert_eq!(row_delay(14), row_delay(40));
    }

    #[test]
    fn the_box_takes_off_with_the_text_where_it_was_typed() {
        let path = SendPath::new(typed(), bubble(), type_set(), text_box());
        let frame = path.frame(0., 0.);
        let scale = takeoff_scale(14., 13.5);
        assert_eq!(frame.scale, scale);
        let left = frame.right - frame.width * frame.scale;
        assert!(close(left + 12. * scale, typed().left, 0.01));
        let first_line_middle = frame.bottom - (36. - 8. - 10.) * scale;
        assert!(close(first_line_middle, typed().middle, 0.01));
        assert!(close(frame.right, typed().right + PAST_INPUT, 0.01));
    }

    #[test]
    fn a_time_on_its_own_line_stays_below_the_typed_text() {
        let (left, middle) = takeoff_of(typed(), 56., type_set(), text_box(), 56. - 8. - 10.);
        assert!(close(left, typed().left, 0.01) && close(middle, typed().middle, 0.01));
        let lines = Takeoff {
            lines: 3,
            ..typed()
        };
        let three = TextBox {
            height: 60.,
            ..text_box()
        };
        let (_, bottom) = takeoff_of(lines, 96., type_set(), three, 96. - 8. - 60.);
        assert!(close(bottom, typed().bottom, 0.01));
    }

    #[test]
    fn a_quote_above_does_not_move_the_line_off_the_typed_one() {
        let below_quote = TextBox {
            top: 44.,
            ..text_box()
        };
        let (left, middle) = takeoff_of(typed(), 72., type_set(), below_quote, 72. - 44. - 10.);
        assert!(close(left, typed().left, 0.01) && close(middle, typed().middle, 0.01));
        // A quote that is part of the text makes it taller: the last line lands on the typed one.
        let with_quote = TextBox {
            height: 56.,
            ..text_box()
        };
        let (_, bottom) = takeoff_of(typed(), 72., type_set(), with_quote, 72. - 8. - 56.);
        assert!(close(bottom, typed().bottom, 0.01));
    }

    #[test]
    fn a_picture_or_card_below_the_text_stays_below_the_typed_line() {
        let (left, middle) = takeoff_of(typed(), 240., type_set(), text_box(), 240. - 8. - 10.);
        assert!(close(left, typed().left, 0.01) && close(middle, typed().middle, 0.01));
    }

    #[test]
    fn a_big_emoji_lands_on_the_typed_line_without_bubble_padding() {
        let jumbo = Typeset {
            line_height: 50.,
            font_size: 40.,
        };
        let glyph = TextBox {
            left: 0.,
            top: 0.,
            height: 50.,
        };
        let (left, middle) = takeoff_of(typed(), 70., jumbo, glyph, 70. - 25.);
        assert!(close(left, typed().left, 0.01) && close(middle, typed().middle, 0.01));
    }

    #[test]
    fn the_box_lands_exactly_on_the_bubble_even_after_a_new_aim() {
        let mut path = SendPath::new(typed(), bubble(), type_set(), text_box());
        let moved = Landing {
            left: 980.,
            bottom: 600.,
            ..bubble()
        };
        assert!(path.aims_at(bubble()) && !path.aims_at(moved));
        let before = path.frame(0.2, 0.2);
        path.aim(moved, 0.2);
        let after = path.frame(0., 0.2);
        assert!(close(before.right, after.right, 0.01) && close(before.bottom, after.bottom, 0.01));
        let end = path.remaining(0., 0.2);
        assert!(end > 0.);
        let landed = path.frame(end, 0.2 + end);
        assert!(close(landed.right, moved.right, 0.01));
        assert!(close(landed.bottom, moved.bottom, REST_DISTANCE));
        assert!(close(landed.width, moved.right - moved.left, 0.01));
        assert!(close(landed.scale, 1., 0.001));
        assert_eq!(path.remaining(end, 0.2 + end), 0.);
    }

    #[test]
    fn the_visible_width_is_never_below_the_bubble() {
        // A short answer, and a long one which is wider than the typed text.
        for to in [
            bubble(),
            Landing {
                left: 300.,
                height: 200.,
                ..bubble()
            },
        ] {
            let path = SendPath::new(typed(), to, type_set(), text_box());
            for step in 0..=200 {
                let time = step as f32 / 100.;
                assert!(path.frame(time, time).width >= to.right - to.left);
            }
        }
    }
}
