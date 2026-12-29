use app_widgets::chat_look::{self, BubbleStyle, ChatBackground};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::active_appearance;
use crate::active_locale;
use crate::app_state::AppState;
use crate::appearance::{FontChoice, ThemeChoice};
use crate::effects::{self, AnimationSpeed};
use crate::i18n::tr;
use crate::theme::{self, Palette, Shade};
use crate::views::settings_rows::{
    Choice, ROW_INSET, caption, control_row, radio, select_with_width, titled, toggle_row,
};
use app_base::ui_locale::LocalePreference;
use std::sync::Arc;
use store::Store;

const TILE_WIDTH: f32 = 168.;
const TILE_PADDING: f32 = 8.;
const TILE_GAP: f32 = 12.;
const TILE_RADIUS: f32 = 12.;
const PREVIEW_HEIGHT: f32 = 96.;
const PREVIEW_RADIUS: f32 = TILE_RADIUS - TILE_PADDING;
const THEME_SELECT_WIDTH: f32 = 240.;
const LANGUAGE_SELECT_WIDTH: f32 = 240.;

fn language_label(pref: LocalePreference) -> String {
    match pref {
        LocalePreference::Auto => tr("settings.appearance.language.follow_system"),
        LocalePreference::Fixed(code) => app_base::ui_locale::native_name(code),
    }
}

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let current = active_appearance::current(cx);
    let locale_pref = active_locale::current_preference(cx);
    let mut preferences = vec![LocalePreference::Auto];
    preferences.extend(
        app_base::ui_locale::available_locales()
            .iter()
            .copied()
            .map(LocalePreference::Fixed),
    );
    let language_choices = preferences
        .into_iter()
        .map(|pref| {
            let app = app.clone();
            Choice::new(language_label(pref), pref == locale_pref, move |cx| {
                let store = app.read(cx).store.clone();
                active_locale::set_preference(pref, &store, cx);
            })
        })
        .collect();
    let chosen_shade = active_appearance::chosen_shade(cx);
    let scheme_tiles = theme::schemes().into_iter().map(|scheme| {
        let app = app.clone();
        tile(
            SharedString::from(format!("settings-color-scheme-{}", scheme.id)),
            scheme_label(scheme),
            scheme.id == current.color_scheme.id,
            scheme_preview(scheme.palette(scheme.effective_shade(chosen_shade))),
        )
        .on_click(move |_, _, cx| {
            let store = app.read(cx).store.clone();
            active_appearance::set_color_scheme(scheme, &store, cx);
        })
    });
    let theme_detail = match current.color_scheme.locked_shade {
        Some(Shade::Light) => tr("settings.appearance.theme_detail_locked_light"),
        Some(Shade::Dark) => tr("settings.appearance.theme_detail_locked_dark"),
        _ => tr("settings.appearance.theme_detail"),
    };
    let scheme_detail = match theme::custom::themes_dir() {
        Some(dir) => {
            let args =
                std::collections::HashMap::from([("path".to_owned(), dir.display().to_string())]);
            crate::i18n::tr_args("settings.appearance.color_scheme_detail_custom", &args)
        }
        None => tr("settings.appearance.color_scheme_detail"),
    };
    let theme_choices = ThemeChoice::ALL
        .into_iter()
        .map(|choice| {
            let app = app.clone();
            Choice::new(choice.label(), choice == current.theme, move |cx| {
                let store = app.read(cx).store.clone();
                active_appearance::set_theme(choice, &store, cx);
            })
        })
        .collect();
    let font_choices = FontChoice::ALL
        .into_iter()
        .map(|choice| {
            let app = app.clone();
            Choice::new(choice.label(), choice == current.font, move |cx| {
                let store = app.read(cx).store.clone();
                active_appearance::set_font(choice, &store, cx);
            })
        })
        .collect();
    let font_row = control_row(
        tr("settings.appearance.font"),
        tr("settings.appearance.font_detail"),
        select_with_width(
            "settings-font",
            current.font.label(),
            THEME_SELECT_WIDTH,
            false,
            font_choices,
        ),
    );
    v_flex()
        .w_full()
        .child(caption(&tr("settings.caption.language")))
        .child(control_row(
            &tr("settings.appearance.language.title"),
            &tr("settings.appearance.language.detail"),
            select_with_width(
                "settings-language",
                language_label(locale_pref),
                LANGUAGE_SELECT_WIDTH,
                false,
                language_choices,
            ),
        ))
        .child(caption(tr("settings.caption.regional_format")))
        .children(super::regional::rows(app, cx))
        .child(caption(tr("settings.caption.theme")))
        .child(control_row(
            tr("settings.appearance.theme"),
            theme_detail,
            select_with_width(
                "settings-theme",
                current.theme.label(),
                THEME_SELECT_WIDTH,
                false,
                theme_choices,
            ),
        ))
        .when(cfg!(target_os = "linux"), |page| page.child(font_row))
        .child(choice_group(
            tr("settings.appearance.color_scheme"),
            scheme_detail,
            scheme_tiles,
        ))
        .child(caption(tr("settings.caption.chat_background")))
        .child(background_group(app, cx))
        .child(bubble_row(app, cx))
        .child(caption(tr("settings.caption.motion")))
        .child(speed_row(app, cx))
        .child(celebration_row(app, cx))
}

fn background_group(app: &Entity<AppState>, cx: &App) -> Div {
    let current = chat_look::current(cx).background;
    let dark = theme::palette().shade.is_dark();
    let detail = chat_look::problem(cx).map_or_else(
        || tr("settings.appearance.background_detail"),
        |problem| problem.message(),
    );
    let tiles = ChatBackground::ALL.into_iter().map(|choice| {
        let app = app.clone();
        let preview = preview_frame(theme::surface());
        let preview = if let Some((top, bottom)) = choice.gradient(dark) {
            preview.bg(linear_gradient(
                180.,
                linear_color_stop(theme::color(top), 0.),
                linear_color_stop(theme::color(bottom), 1.),
            ))
        } else if let Some(photo) = chat_look::photo(cx).filter(|_| choice == ChatBackground::Photo)
        {
            preview.child(
                img(ImageSource::Render(photo))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
        } else {
            preview.shadow_xs()
        };
        tile(
            SharedString::from(format!("settings-chat-background-{}", choice.key())),
            choice.label().into(),
            choice == current,
            preview,
        )
        .on_click(move |_, _, cx| {
            let store = app.read(cx).store.clone();
            if choice == ChatBackground::Photo {
                pick_photo(store, cx);
            } else {
                chat_look::set_background(choice, &store, cx);
            }
        })
    });
    choice_group(tr("settings.appearance.background"), detail, tiles)
}

fn pick_photo(store: Arc<Store>, cx: &mut App) {
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: None,
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        cx.update(|cx| chat_look::choose_photo(path, store, cx));
    })
    .detach();
}

fn bubble_row(app: &Entity<AppState>, cx: &App) -> impl IntoElement {
    let current = chat_look::current(cx).bubble_style;
    let choices = BubbleStyle::ALL
        .into_iter()
        .map(|style| {
            let app = app.clone();
            Choice::new(style.label(), style == current, move |cx| {
                let store = app.read(cx).store.clone();
                chat_look::set_bubble_style(style, &store, cx);
            })
        })
        .collect();
    control_row(
        tr("settings.appearance.bubble_style"),
        tr("settings.appearance.bubble_style_detail"),
        select_with_width(
            "settings-bubble-style",
            current.label(),
            THEME_SELECT_WIDTH,
            false,
            choices,
        ),
    )
}

fn speed_row(app: &Entity<AppState>, cx: &App) -> impl IntoElement {
    let current = effects::current(cx).speed;
    let choices = AnimationSpeed::ALL
        .into_iter()
        .map(|speed| {
            let app = app.clone();
            Choice::new(speed.label(), speed == current, move |cx| {
                let store = app.read(cx).store.clone();
                effects::set_speed(speed, &store, cx);
            })
        })
        .collect();
    control_row(
        tr("settings.appearance.animation_speed"),
        tr("settings.appearance.animation_speed_detail"),
        select_with_width(
            "settings-animation-speed",
            current.label(),
            THEME_SELECT_WIDTH,
            false,
            choices,
        ),
    )
}

fn celebration_row(app: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let (app, on) = (app.clone(), effects::current(cx).celebration);
    toggle_row(
        "settings-celebration",
        tr("settings.appearance.celebration"),
        tr("settings.appearance.celebration_detail"),
        theme::text_muted(),
        on,
    )
    .on_click(move |_, _, cx| {
        let store = app.read(cx).store.clone();
        effects::set_celebration(!on, &store, cx);
    })
}

/// A theme file brings its own name; the built-in colors are translated.
fn scheme_label(scheme: &theme::ColorScheme) -> SharedString {
    match scheme.id {
        "purple" => tr("settings.appearance.color_purple").into(),
        "blue" => tr("settings.appearance.color_blue").into(),
        "green" => tr("settings.appearance.color_green").into(),
        "rusty-teams" => tr("settings.appearance.color_orange").into(),
        "pink" => tr("settings.appearance.color_pink").into(),
        "teams" => tr("settings.appearance.color_indigo").into(),
        _ => scheme.name.into(),
    }
}

fn choice_group(
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    tiles: impl Iterator<Item = Stateful<Div>>,
) -> Div {
    v_flex()
        .w_full()
        .px(px(ROW_INSET))
        .py(px(12.))
        .gap(px(12.))
        .child(titled(title, detail, theme::text_muted()))
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children(tiles),
        )
}

fn tile(id: SharedString, label: SharedString, selected: bool, preview: Div) -> Stateful<Div> {
    v_flex()
        .id(id)
        .w(px(TILE_WIDTH))
        .flex_none()
        .p(px(TILE_PADDING))
        .gap(px(TILE_PADDING))
        .rounded(px(TILE_RADIUS))
        .bg(theme::surface_raised())
        .cursor_pointer()
        .hover(|tile| tile.bg(theme::popup_hover()))
        .child(preview)
        .child(
            h_flex()
                .w_full()
                .px(px(TILE_PADDING / 2.))
                .pb(px(TILE_PADDING / 2.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(theme::text_body())
                        .line_height(px(20.))
                        .text_color(theme::text())
                        .child(label),
                )
                .child(radio(selected)),
        )
}

fn preview_frame(background: Hsla) -> Div {
    div()
        .w_full()
        .h(px(PREVIEW_HEIGHT))
        .rounded(px(PREVIEW_RADIUS))
        .overflow_hidden()
        .bg(background)
}

fn scheme_preview(palette: &Palette) -> Div {
    let fill = |hex: u32| theme::color(hex);
    let bubble = |hex: u32, width: f32| div().w(px(width)).h(px(12.)).rounded(px(6.)).bg(fill(hex));
    preview_frame(fill(palette.background)).child(
        h_flex()
            .size_full()
            .p(px(6.))
            .gap(px(6.))
            .child(
                v_flex()
                    .w(px(14.))
                    .h_full()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .size(px(10.))
                            .rounded(px(3.))
                            .bg(fill(palette.surface_raised)),
                    )
                    .child(div().size(px(10.)).rounded(px(3.)).bg(fill(palette.accent))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .p(px(8.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(fill(palette.surface))
                    .child(h_flex().child(bubble(palette.bubble_other, 64.)))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(bubble(palette.bubble_own, 52.)),
                    )
                    .child(h_flex().child(bubble(palette.bubble_other, 40.)))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(div().size(px(12.)).rounded_full().bg(fill(palette.accent))),
                    ),
            ),
    )
}
