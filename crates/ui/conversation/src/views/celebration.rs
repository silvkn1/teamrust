//! Confetti over the conversation when a message with a celebration word arrives.

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui_kit::*;

use crate::render::blocks::Block;
use crate::rows::MessageRow;
use crate::theme;

pub const CELEBRATION: Duration = Duration::from_millis(1600);
const PIECES: u64 = 60;
const FRESH_SECONDS: i64 = 2 * 60;
const SIGNS: [&str; 2] = ["🎉", "🥳"];
/// "selamat" before one of these is a greeting, not a congratulation.
const GREETINGS: [&str; 23] = [
    "pagi",
    "siang",
    "sore",
    "malam",
    "datang",
    "jalan",
    "tinggal",
    "tidur",
    "istirahat",
    "makan",
    "bekerja",
    "beraktivitas",
    "petang",
    "beristirahat",
    "berlibur",
    "berpuasa",
    "berbuka",
    "sahur",
    "berjuang",
    "mencoba",
    "membaca",
    "menikmati",
    "berakhir",
];
/// "selamat" elsewhere in a sentence congratulates only before one of these; else it is
/// "safe", as in "semua penumpang selamat".
const CONGRATULATED: [&str; 8] = [
    "ya", "atas", "ulang", "tahun", "menempuh", "buat", "untuk", "kepada",
];
const INTERJECTIONS: [&str; 5] = ["wah", "wow", "waah", "hore", "yeay"];
/// A message with one of these never celebrates.
const MOURNING: [&str; 14] = [
    "duka",
    "berduka",
    "dukacita",
    "belasungkawa",
    "berbelasungkawa",
    "wafat",
    "wafatnya",
    "meninggal",
    "meninggalnya",
    "innalillahi",
    "almarhum",
    "almarhumah",
    "condolences",
    "rip",
];

pub fn celebrates(text: &str) -> bool {
    let text = text.to_lowercase();
    let words = words_of(&text);
    if words.iter().any(|word| MOURNING.contains(word))
        || words.windows(2).any(|pair| pair == ["inna", "lillahi"])
    {
        return false;
    }
    SIGNS.iter().any(|sign| text.contains(sign))
        || words.iter().enumerate().any(|(index, word)| match *word {
            "congrats" | "congratulations" | "hbd" => true,
            "happy" => words.get(index + 1) == Some(&"birthday"),
            _ => false,
        })
        || text
            .split(['.', '!', '?', '\n', '\u{2026}'])
            .any(|sentence| congratulates(&words_of(sentence)))
}

fn words_of(text: &str) -> Vec<&str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether a "selamat" of this sentence is a congratulation.
fn congratulates(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(index, word)| {
        if *word != "selamat" {
            return false;
        }
        let before = &words[..index];
        let next = words.get(index + 1);
        if matches!(before.last(), Some(&("tidak" | "tak" | "belum")))
            || next.is_some_and(|next| GREETINGS.contains(next))
        {
            return false;
        }
        opens(before)
            || matches!(before.last(), Some(&("mengucapkan" | "ucapan")))
            || next.is_some_and(|next| CONGRATULATED.contains(next))
    })
}

/// Whether the words before it are interjections only, so that the sentence starts here.
fn opens(mut before: &[&str]) -> bool {
    loop {
        before = match before {
            [] => return true,
            ["sekali", "lagi", rest @ ..] => rest,
            [word, rest @ ..] if INTERJECTIONS.contains(word) => rest,
            _ => return false,
        };
    }
}

/// A message from longer ago does not celebrate, also one that only now arrived.
pub fn fresh(sent: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now.signed_duration_since(sent).num_seconds() <= FRESH_SECONDS
}

/// What the sender wrote: no quoted message and no code.
pub fn written_text(message: &MessageRow) -> String {
    let mut text = message.subject.clone().unwrap_or_default();
    collect(&message.blocks, &mut text);
    text
}

fn collect(blocks: &[Block], text: &mut String) {
    let mut line = |line: String| {
        text.push('\n');
        text.push_str(&line);
    };
    for block in blocks {
        match block {
            Block::Paragraph(inline) | Block::Heading { inline, .. } => line(inline.plain_text()),
            Block::Table { rows, .. } => {
                for cell in rows.iter().flatten() {
                    line(cell.inline.plain_text());
                }
            }
            Block::Indent { children, .. } => {
                let mut inner = String::new();
                collect(children, &mut inner);
                line(inner);
            }
            Block::List { items, .. } => {
                for item in items {
                    let mut inner = String::new();
                    collect(item, &mut inner);
                    line(inner);
                }
            }
            Block::Reply { .. }
            | Block::Quote(_)
            | Block::Code { .. }
            | Block::CodeLine { .. }
            | Block::Rule
            | Block::Image { .. } => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Celebration {
    pub conversation_id: String,
    since: Instant,
    duration: Duration,
}

impl Celebration {
    /// `pace` is the animation speed factor.
    pub fn new(conversation_id: &str, since: Instant, pace: f32) -> Self {
        Self {
            conversation_id: conversation_id.to_owned(),
            since,
            duration: CELEBRATION.mul_f32(pace),
        }
    }

    pub fn running(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < self.duration
    }

    /// Fills its parent and paints inside it only. It has no hit box, so clicks go through.
    pub fn confetti(&self) -> impl IntoElement {
        let (since, duration) = (self.since, self.duration);
        let progress = move || since.elapsed().as_secs_f32() / duration.as_secs_f32();
        canvas(
            move |_, window, _| {
                if progress() < 1. {
                    window.request_animation_frame();
                }
            },
            move |bounds, _, window, _| {
                let progress = progress();
                if progress >= 1. {
                    return;
                }
                let colors = [
                    theme::accent(),
                    hsla(0.13, 0.9, 0.6, 1.),
                    hsla(0.93, 0.8, 0.65, 1.),
                    hsla(0.42, 0.65, 0.55, 1.),
                    hsla(0.57, 0.85, 0.6, 1.),
                ];
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for index in 0..PIECES {
                        let (area, opacity) = piece(index, progress, bounds.size);
                        let color = colors[index as usize % colors.len()].opacity(opacity);
                        let area = Bounds::new(bounds.origin + area.origin, area.size);
                        window.paint_quad(fill(area, color).corner_radii(px(1.5)));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

/// A number from 0 to 1 that is always the same for `n`.
fn scattered(n: u64) -> f32 {
    let mixed = (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mixed = (mixed ^ (mixed >> 31)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (mixed >> 40) as f32 / (1u64 << 24) as f32
}

/// Where one piece is, from the top left of the area, and how opaque it is. Each starts a little
/// apart, falls from above the area, sways and flutters, and fades out at the end.
fn piece(index: u64, progress: f32, area: Size<Pixels>) -> (Bounds<Pixels>, f32) {
    let random = |nth: u64| scattered(index * 5 + nth);
    let delay = random(0) * 0.25;
    let fall = ((progress - delay) / (1. - delay)).clamp(0., 1.);
    let side = 5. + random(1) * 4.;
    let flutter = (fall * 14. + random(2) * 6.).cos().abs();
    let sway = (fall * 7. + random(3) * 6.).sin() * 14.;
    let depth = f32::from(area.height) * (0.55 + random(4) * 0.6);
    let x = scattered(index * 7 + 3) * f32::from(area.width) + sway;
    let y = -side + depth * fall * (0.4 + 0.6 * fall);
    let opacity = ((1. - progress) / 0.3).clamp(0., 1.);
    (
        Bounds::new(point(px(x), px(y)), size(px(side), px(2. + side * flutter))),
        opacity,
    )
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use super::*;

    #[test]
    fn celebration_words_count_as_whole_words_in_any_case() {
        for text in [
            "selamat",
            "Selamat ulang tahun!",
            "SELAMAT atas promosinya",
            "congrats",
            "Congratulations, team",
            "Happy Birthday Ada",
            "hbd!",
            "🎉",
            "rilis selesai 🥳",
            "selamat pagi, dan selamat ulang tahun",
        ] {
            assert!(celebrates(text), "{text}");
        }
        for text in [
            "",
            "keselamatan kerja",
            "congratsnya",
            "happy monday",
            "birthday",
        ] {
            assert!(!celebrates(text), "{text}");
        }
    }

    #[test]
    fn greetings_do_not_celebrate() {
        for next in GREETINGS {
            let text = format!("Selamat {next}");
            assert!(!celebrates(&text), "{text}");
        }
        assert!(!celebrates("selamat pagi semua"));
    }

    #[test]
    fn a_message_older_than_2_minutes_does_not_celebrate() {
        let now = Utc::now();
        let ago = |seconds| now - chrono::Duration::seconds(seconds);
        assert!(fresh(ago(0), now));
        assert!(fresh(ago(120), now));
        assert!(!fresh(ago(121), now));
        assert!(!fresh(ago(86_400), now));
    }

    #[test]
    fn selamat_as_safe_or_as_a_wish_does_not_celebrate() {
        for text in [
            "Selamat beristirahat dalam damai",
            "3 korban tidak selamat",
            "semua penumpang selamat",
            "selamat petang",
            "inna lillahi, selamat",
        ] {
            assert!(!celebrates(text), "{text}");
        }
        for text in [
            "Selamat!",
            "wah selamat ya",
            "Selamat Pak Budi",
            "Selamat atas promosinya",
            "Kami mengucapkan selamat ulang tahun",
        ] {
            assert!(celebrates(text), "{text}");
        }
    }

    #[test]
    fn mourning_never_celebrates() {
        for text in [
            "Selamat jalan, turut berduka cita",
            "duka 🎉",
            "Turut belasungkawa, selamat beristirahat",
            "Pak Budi wafat. Selamat",
            "meninggal 🥳",
            "Innalillahi, selamat",
            "almarhum selamat",
            "almarhumah 🎉",
            "Condolences, congrats",
            "RIP 🎉",
        ] {
            assert!(!celebrates(text), "{text}");
        }
    }

    struct Party(Celebration);

    impl Render for Party {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .relative()
                    .w(px(300.))
                    .h(px(400.))
                    .child(self.0.confetti()),
            )
        }
    }

    #[gpui_kit::test]
    fn about_sixty_pieces_fall_inside_the_area_and_then_stop(cx: &mut TestAppContext) {
        let painted = |age: Duration, cx: &mut TestAppContext| {
            let celebration = Celebration::new("chat", Instant::now() - age, 1.);
            let window = cx.add_window(|_, _| Party(celebration));
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                let scale = window.scale_factor();
                let area = Bounds::new(
                    point(ScaledPixels(0.), ScaledPixels(0.)),
                    size(ScaledPixels(300. * scale), ScaledPixels(400. * scale)),
                );
                window
                    .painted_quads()
                    .iter()
                    .filter(|quad| quad.content_mask.bounds == area)
                    .count()
            })
            .expect("window")
        };
        cx.update(gpui_kit::init);
        let falling = painted(Duration::from_millis(800), cx);
        assert!((40..=60).contains(&falling), "{falling}");
        assert_eq!(painted(Duration::from_millis(1600), cx), 0);
    }
}
