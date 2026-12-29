//! The chat's background and bubble shape, which Teams does not know: kept in the local
//! database, the photo of one's own as a copy in the data folder.

use std::fs::File;
use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::*;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, Frame, ImageDecoder as _, ImageFormat, ImageReader, Limits, RgbImage};
use state::account_context::TeamsContext;
use store::Store;

use crate::i18n::tr;

pub const BACKGROUND_KEY: &str = "chat.background";
pub const BUBBLE_STYLE_KEY: &str = "chat.bubble_style";
/// Also listed with the account's files in `crates/app/src/sign_out.rs`.
pub const PHOTO_FILE: &str = "chat-background.jpg";
pub const PHOTO_TEMP_FILE: &str = "chat-background.jpg.tmp";
/// Holds the photo of the personal account, whose choices are in a database of its own.
pub const PERSONAL_FOLDER: &str = "chat-background-personal";
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Limits on what the decoder may allocate, against a small file that claims a huge picture.
const MAX_SIDE: u32 = 12_000;
const MAX_PIXELS: u64 = 40_000_000;
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
const SHOWN_SIDE: u32 = 1920;
const JPEG_QUALITY: u8 = 88;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatBackground {
    #[default]
    None,
    Dawn,
    Ocean,
    Forest,
    Lavender,
    Sand,
    Night,
    Photo,
}

impl ChatBackground {
    pub const ALL: [ChatBackground; 8] = [
        ChatBackground::None,
        ChatBackground::Dawn,
        ChatBackground::Ocean,
        ChatBackground::Forest,
        ChatBackground::Lavender,
        ChatBackground::Sand,
        ChatBackground::Night,
        ChatBackground::Photo,
    ];

    pub fn key(self) -> &'static str {
        match self {
            ChatBackground::None => "none",
            ChatBackground::Dawn => "dawn",
            ChatBackground::Ocean => "ocean",
            ChatBackground::Forest => "forest",
            ChatBackground::Lavender => "lavender",
            ChatBackground::Sand => "sand",
            ChatBackground::Night => "night",
            ChatBackground::Photo => "photo",
        }
    }

    pub fn label(self) -> String {
        tr(match self {
            ChatBackground::None => "settings.appearance.background_none",
            ChatBackground::Dawn => "settings.appearance.background_dawn",
            ChatBackground::Ocean => "settings.appearance.background_ocean",
            ChatBackground::Forest => "settings.appearance.background_forest",
            ChatBackground::Lavender => "settings.appearance.background_lavender",
            ChatBackground::Sand => "settings.appearance.background_sand",
            ChatBackground::Night => "settings.appearance.background_night",
            ChatBackground::Photo => "settings.appearance.background_photo",
        })
    }

    /// Top and bottom color of a built-in gradient.
    pub fn gradient(self, dark: bool) -> Option<(u32, u32)> {
        let (light, night) = match self {
            ChatBackground::None | ChatBackground::Photo => return None,
            ChatBackground::Dawn => ((0xfde8e0, 0xe9e4fb), (0x3a2630, 0x22243a)),
            ChatBackground::Ocean => ((0xdff1fb, 0xdde6fb), (0x14293a, 0x1b2140)),
            ChatBackground::Forest => ((0xe3f4e4, 0xdcefee), (0x17301f, 0x122a2c)),
            ChatBackground::Lavender => ((0xefe6fb, 0xfbe6f2), (0x2a2140, 0x351f33)),
            ChatBackground::Sand => ((0xf8efdc, 0xf6e4da), (0x302a1b, 0x33241d)),
            ChatBackground::Night => ((0xdfe3f2, 0xc9d0e8), (0x10142b, 0x05060f)),
        };
        Some(if dark { night } else { light })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BubbleStyle {
    #[default]
    Ios,
    Teams,
}

impl BubbleStyle {
    pub const ALL: [BubbleStyle; 2] = [BubbleStyle::Ios, BubbleStyle::Teams];

    pub fn key(self) -> &'static str {
        match self {
            BubbleStyle::Ios => "ios",
            BubbleStyle::Teams => "teams",
        }
    }

    pub fn label(self) -> String {
        tr(match self {
            BubbleStyle::Ios => "settings.appearance.bubble_ios",
            BubbleStyle::Teams => "settings.appearance.bubble_teams",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoError {
    TooLarge,
    Unreadable,
}

impl PhotoError {
    pub fn message(self) -> String {
        tr(match self {
            PhotoError::TooLarge => "settings.appearance.photo_too_large",
            PhotoError::Unreadable => "settings.appearance.photo_unreadable",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatLook {
    pub background: ChatBackground,
    pub bubble_style: BubbleStyle,
}

struct ActiveLook {
    look: ChatLook,
    folder: Option<PathBuf>,
    /// The saved copy, decoded once.
    photo: Option<Arc<RenderImage>>,
    problem: Option<PhotoError>,
    /// Counts the choices of a background, so that a slow decode does not undo a later one.
    choices: u64,
    preparing: bool,
}

impl Global for ActiveLook {}

/// Without the global, as in tests, there is no background and the bubbles are Teams'.
pub fn current(cx: &App) -> ChatLook {
    cx.try_global::<ActiveLook>().map_or(
        ChatLook {
            background: ChatBackground::None,
            bubble_style: BubbleStyle::Teams,
        },
        |active| active.look,
    )
}

pub fn photo(cx: &App) -> Option<Arc<RenderImage>> {
    cx.try_global::<ActiveLook>()
        .and_then(|active| active.photo.clone())
}

pub fn problem(cx: &App) -> Option<PhotoError> {
    cx.try_global::<ActiveLook>()
        .and_then(|active| active.problem)
}

pub fn load(store: &Store) -> ChatLook {
    let saved = |key| store.meta(key).ok().flatten();
    let background = saved(BACKGROUND_KEY);
    let style = saved(BUBBLE_STYLE_KEY);
    ChatLook {
        background: ChatBackground::ALL
            .into_iter()
            .find(|choice| Some(choice.key()) == background.as_deref())
            .unwrap_or_default(),
        bubble_style: BubbleStyle::ALL
            .into_iter()
            .find(|choice| Some(choice.key()) == style.as_deref())
            .unwrap_or_default(),
    }
}

pub fn photo_folder(data_folder: PathBuf, context: TeamsContext) -> PathBuf {
    match context {
        TeamsContext::Work => data_folder,
        TeamsContext::Personal => data_folder.join(PERSONAL_FOLDER),
    }
}

/// Lets go of a picture's texture. Later, because the window that is handling the click is not
/// among the app's windows until it is done.
fn release(picture: Arc<RenderImage>, cx: &mut App) {
    cx.defer(move |cx| cx.drop_image(picture, None));
}

/// Reads the saved choices. `folder` holds the copy of the photo.
pub fn install(store: &Store, folder: Option<PathBuf>, cx: &mut App) {
    let look = load(store);
    cx.set_global(ActiveLook {
        look,
        folder: folder.clone(),
        photo: None,
        problem: None,
        choices: 0,
        preparing: false,
    });
    let Some(path) = folder.map(|folder| folder.join(PHOTO_FILE)) else {
        return;
    };
    if look.background != ChatBackground::Photo {
        return;
    }
    let read = cx
        .background_executor()
        .spawn(async move { read_photo(&path).map(|picture| render_image(picture.into_rgb8())) });
    cx.spawn(async move |cx| {
        let Ok(image) = read.await else {
            log::warn!("The saved chat background cannot be read");
            return;
        };
        cx.update(|cx| {
            let active = cx.default_global_look();
            if active.choices == 0 {
                active.photo = Some(image);
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

trait LookGlobal {
    fn default_global_look(&mut self) -> &mut ActiveLook;
}

impl LookGlobal for App {
    fn default_global_look(&mut self) -> &mut ActiveLook {
        if !self.has_global::<ActiveLook>() {
            self.set_global(ActiveLook {
                look: current(self),
                folder: None,
                photo: None,
                problem: None,
                choices: 0,
                preparing: false,
            });
        }
        self.global_mut::<ActiveLook>()
    }
}

pub fn set_bubble_style(style: BubbleStyle, store: &Store, cx: &mut App) {
    let _ = store.set_meta(BUBBLE_STYLE_KEY, style.key());
    cx.default_global_look().look.bubble_style = style;
    cx.refresh_windows();
}

/// `Photo` is set by [`choose_photo`], which has the picture.
pub fn set_background(background: ChatBackground, store: &Store, cx: &mut App) {
    if background == ChatBackground::Photo {
        return;
    }
    let _ = store.set_meta(BACKGROUND_KEY, background.key());
    let active = cx.default_global_look();
    active.look.background = background;
    active.problem = None;
    active.choices += 1;
    let old = active.photo.take();
    if let Some(folder) = &active.folder {
        let _ = std::fs::remove_file(folder.join(PHOTO_FILE));
    }
    if let Some(old) = old {
        release(old, cx);
    }
    cx.refresh_windows();
}

/// Copies the picture at `path` into the data folder and shows it. On failure the earlier
/// choice stays and [`problem`] says why.
pub fn choose_photo(path: PathBuf, store: Arc<Store>, cx: &mut App) {
    let active = cx.default_global_look();
    let Some(folder) = active.folder.clone() else {
        return;
    };
    if active.preparing {
        return;
    }
    active.preparing = true;
    active.problem = None;
    active.choices += 1;
    let choice = active.choices;
    let temp = folder.join(PHOTO_TEMP_FILE);
    let target = folder.join(PHOTO_FILE);
    let written = temp.clone();
    let prepared = cx
        .background_executor()
        .spawn(async move { prepare_photo(&path, &written) });
    cx.spawn(async move |cx| {
        let prepared = prepared.await;
        cx.update(|cx| {
            let active = cx.default_global_look();
            active.preparing = false;
            if active.choices != choice {
                let _ = std::fs::remove_file(&temp);
                return;
            }
            let shown = prepared.and_then(|image| {
                std::fs::rename(&temp, &target).map_err(|_| PhotoError::Unreadable)?;
                Ok(image)
            });
            match shown {
                Ok(image) => {
                    let old = active.photo.replace(image);
                    active.look.background = ChatBackground::Photo;
                    let _ = store.set_meta(BACKGROUND_KEY, ChatBackground::Photo.key());
                    if let Some(old) = old {
                        release(old, cx);
                    }
                }
                Err(error) => {
                    active.problem = Some(error);
                    let _ = std::fs::remove_file(&temp);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Decodes `source`, shrinks it and writes it to `temp` as a JPEG, which carries no EXIF.
fn prepare_photo(source: &Path, temp: &Path) -> Result<Arc<RenderImage>, PhotoError> {
    let picture = read_photo(source)?;
    let picture = if picture.width().max(picture.height()) > SHOWN_SIDE {
        picture.resize(
            SHOWN_SIDE,
            SHOWN_SIDE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        picture
    };
    let picture = on_white(picture);
    let mut bytes = Vec::new();
    picture
        .write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY))
        .map_err(|_| PhotoError::Unreadable)?;
    if let Some(folder) = temp.parent() {
        std::fs::create_dir_all(folder).map_err(|_| PhotoError::Unreadable)?;
    }
    std::fs::write(temp, bytes).map_err(|_| PhotoError::Unreadable)?;
    Ok(render_image(picture))
}

/// The size is checked before a byte is read, the dimensions before the pixels are decoded.
fn read_photo(path: &Path) -> Result<DynamicImage, PhotoError> {
    let file = File::open(path).map_err(|_| PhotoError::Unreadable)?;
    let metadata = file.metadata().map_err(|_| PhotoError::Unreadable)?;
    if !metadata.is_file() {
        return Err(PhotoError::Unreadable);
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(PhotoError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PhotoError::Unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(PhotoError::TooLarge);
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| PhotoError::Unreadable)?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    ) {
        return Err(PhotoError::Unreadable);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| PhotoError::Unreadable)?;
    let (width, height) = decoder.dimensions();
    if width.max(height) > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(PhotoError::TooLarge);
    }
    // Read before the pixels: the copy keeps no EXIF, so the turn has to be applied to them.
    let orientation = decoder.orientation().ok();
    let mut picture = DynamicImage::from_decoder(decoder).map_err(|_| PhotoError::Unreadable)?;
    if let Some(orientation) = orientation {
        picture.apply_orientation(orientation);
    }
    Ok(picture)
}

/// A JPEG has no transparency, so see-through parts are laid on white.
fn on_white(picture: DynamicImage) -> RgbImage {
    if !picture.color().has_alpha() {
        return picture.into_rgb8();
    }
    let rgba = picture.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [red, green, blue, alpha] = rgba.get_pixel(x, y).0;
        let over = |channel: u8| {
            let alpha = u32::from(alpha);
            ((u32::from(channel) * alpha + 255 * (255 - alpha)) / 255) as u8
        };
        image::Rgb([over(red), over(green), over(blue)])
    })
}

fn render_image(picture: RgbImage) -> Arc<RenderImage> {
    let mut pixels = DynamicImage::ImageRgb8(picture).into_rgba8();
    // GPUI takes BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    // Wins over the `test` attribute of GPUI, which the glob brings along.
    use std::prelude::v1::test;

    use gpui_kit::TestAppContext;

    use super::*;

    fn picture(path: &Path, width: u32, height: u32) {
        image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]))
            .save_with_format(path, ImageFormat::Png)
            .expect("a test picture");
    }

    #[gpui_kit::test]
    fn the_choices_survive_a_restart_and_unknown_values_give_the_defaults(cx: &mut TestAppContext) {
        let store = Store::open_in_memory().expect("in-memory store");
        let fresh = load(&store);
        assert_eq!(fresh.background, ChatBackground::None);
        assert_eq!(fresh.bubble_style, BubbleStyle::Ios);
        cx.update(|cx| {
            assert_eq!(current(cx).bubble_style, BubbleStyle::Teams);
            install(&store, None, cx);
            set_background(ChatBackground::Ocean, &store, cx);
            set_bubble_style(BubbleStyle::Teams, &store, cx);
        });
        let saved = load(&store);
        assert_eq!(saved.background, ChatBackground::Ocean);
        assert_eq!(saved.bubble_style, BubbleStyle::Teams);
        store.set_meta(BACKGROUND_KEY, "plaid").unwrap();
        store.set_meta(BUBBLE_STYLE_KEY, "cloud").unwrap();
        assert_eq!(load(&store), fresh);
    }

    #[test]
    fn a_photo_is_shrunk_and_saved_as_a_jpeg() {
        let folder = tempfile::tempdir().expect("a folder");
        let source = folder.path().join("source.png");
        picture(&source, 2400, 600);
        let copy = folder.path().join("data").join(PHOTO_TEMP_FILE);
        prepare_photo(&source, &copy).expect("a photo");
        let bytes = std::fs::read(&copy).unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Jpeg);
        let saved = image::load_from_memory(&bytes).unwrap();
        assert_eq!((saved.width(), saved.height()), (1920, 480));
    }

    #[test]
    fn a_file_above_the_limit_is_refused_by_its_size() {
        let folder = tempfile::tempdir().expect("a folder");
        let source = folder.path().join("large.png");
        File::create(&source)
            .and_then(|file| file.set_len(MAX_FILE_BYTES + 1))
            .unwrap();
        assert_eq!(read_photo(&source).err(), Some(PhotoError::TooLarge));
    }

    #[gpui_kit::test]
    fn a_broken_file_leaves_the_choice_as_it_was(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().expect("a folder");
        let store = Arc::new(Store::open_in_memory().expect("in-memory store"));
        let data = folder.path().join("data");
        let good = folder.path().join("good.png");
        picture(&good, 40, 20);
        let broken = folder.path().join("broken.png");
        std::fs::write(&broken, b"\x89PNG\r\n\x1a\nnot a picture").unwrap();

        cx.update(|cx| {
            install(&store, Some(data.clone()), cx);
            choose_photo(good.clone(), store.clone(), cx);
        });
        cx.run_until_parked();
        let saved = std::fs::read(data.join(PHOTO_FILE)).expect("the copy");
        cx.update(|cx| choose_photo(broken, store.clone(), cx));
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(problem(cx), Some(PhotoError::Unreadable));
            assert_eq!(current(cx).background, ChatBackground::Photo);
            assert!(photo(cx).is_some());
        });
        assert_eq!(load(&store).background, ChatBackground::Photo);
        assert_eq!(std::fs::read(data.join(PHOTO_FILE)).unwrap(), saved);
        assert!(!data.join(PHOTO_TEMP_FILE).exists());

        cx.update(|cx| set_background(ChatBackground::None, &store, cx));
        assert!(!data.join(PHOTO_FILE).exists());
    }
}
