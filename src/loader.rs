//! Reads and decodes photos on background threads, so the display never waits for a disk or the network.

use std::collections::{HashSet, VecDeque};
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;
use std::{fs, thread};

use chrono::NaiveDate;
use egui::{ColorImage, Context};
use exif::{Exif, In, Tag};
use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{DynamicImage, ImageReader, RgbImage};

use crate::library::is_raw;

const THREADS: usize = 3;
/// The largest texture that every graphics chip in use takes.
const MAX_SIDE: f32 = 8192.0;
/// A smaller RAW preview is only a thumbnail.
const MIN_PREVIEW_SIDE: u32 = 1000;
const OFFLINE_RETRY: Duration = Duration::from_secs(5);

pub struct Picture {
    pub photo: ColorImage,
    /// A small blurred copy to fill the rest of the screen.
    pub backdrop: ColorImage,
    pub date: Option<NaiveDate>,
    /// What the camera recorded, as names and values.
    pub details: Vec<(String, String)>,
}

/// How large a photo is drawn, in pixels.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Target {
    pub width: f32,
    pub height: f32,
    pub crop: bool,
}

#[derive(Default)]
struct Queue {
    /// Photo numbers, paths and the degrees to turn them clockwise.
    jobs: VecDeque<(usize, String, i32)>,
    /// Photos being read, or read but not yet collected.
    active: HashSet<usize>,
    target: Target,
}

pub struct Loader {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    done: mpsc::Receiver<(usize, Option<Picture>)>,
}

impl Loader {
    pub fn new(root: &Path, ctx: &Context) -> Self {
        let queue = Arc::<(Mutex<Queue>, Condvar)>::default();
        let (sender, done) = mpsc::channel();
        for _ in 0..THREADS {
            let (queue, sender, ctx, root) = (queue.clone(), sender.clone(), ctx.clone(), root.to_owned());
            thread::spawn(move || work(&queue, &sender, &ctx, &root));
        }
        Self { queue, done }
    }

    /// Replaces the waiting photos, most urgent first. Photos already being read carry on.
    pub fn want<'a>(&self, photos: impl Iterator<Item = (usize, &'a str, i32)>, target: Target) {
        let mut queue = self.queue.0.lock().unwrap();
        queue.target = target;
        let wanted = photos.filter(|(id, ..)| !queue.active.contains(id));
        queue.jobs = wanted.map(|(id, path, turn)| (id, path.to_owned(), turn)).collect();
        self.queue.1.notify_all();
    }

    /// The next finished photo, or None in its place when it cannot be shown.
    pub fn finished(&self) -> Option<(usize, Option<Picture>)> {
        let done = self.done.try_recv().ok()?;
        self.queue.0.lock().unwrap().active.remove(&done.0);
        Some(done)
    }
}

fn work(queue: &(Mutex<Queue>, Condvar), done: &mpsc::Sender<(usize, Option<Picture>)>, ctx: &Context, root: &Path) {
    loop {
        let mut waiting = queue.1.wait_while(queue.0.lock().unwrap(), |queue| queue.jobs.is_empty()).unwrap();
        let (id, path, turn) = waiting.jobs.pop_front().expect("the wait ends with a job");
        waiting.active.insert(id);
        let target = waiting.target;
        drop(waiting);
        let bytes = read(&root.join(&path), root);
        // A damaged file must not take the thread with it.
        let picture: Option<Picture> = bytes.and_then(|bytes| {
            catch_unwind(AssertUnwindSafe(|| decode(&bytes, is_raw(Path::new(&path)), turn, target))).ok()?
        });
        if picture.is_none() {
            log::warn!("cannot show {path}");
        }
        if done.send((id, picture)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// Reads a file, waiting while the whole photo folder is offline. None when only this file cannot be read.
fn read(file: &PathBuf, root: &Path) -> Option<Vec<u8>> {
    loop {
        match fs::read(file) {
            Ok(bytes) => return Some(bytes),
            Err(_) if fs::read_dir(root).is_ok() => return None,
            Err(e) => {
                log::warn!("waiting for {}: {e}", file.display());
                thread::sleep(OFFLINE_RETRY);
            }
        }
    }
}

fn read_exif(bytes: &[u8]) -> Option<Exif> {
    exif::Reader::new().read_from_container(&mut Cursor::new(bytes)).ok()
}

fn orientation(exif: &Exif) -> Option<Orientation> {
    let value = exif.get_field(Tag::Orientation, In::PRIMARY)?.value.get_uint(0)?;
    Orientation::from_exif(u8::try_from(value).ok()?)
}

/// What the camera recorded about a photo, as names and values.
fn details(exif: &Exif) -> Vec<(String, String)> {
    let fields = [
        ("Taken", Tag::DateTimeOriginal),
        ("Camera", Tag::Model),
        ("Lens", Tag::LensModel),
        ("Shutter", Tag::ExposureTime),
        ("Aperture", Tag::FNumber),
        ("ISO", Tag::PhotographicSensitivity),
        ("Focal length", Tag::FocalLength),
        ("Exposure bias", Tag::ExposureBiasValue),
        ("Flash", Tag::Flash),
        ("Software", Tag::Software),
    ];
    let value = |tag| Some(exif.get_field(tag, In::PRIMARY)?.display_value().with_unit(exif).to_string());
    let named = |(name, tag): (&str, Tag)| Some((name.to_owned(), value(tag)?.replace('"', "").trim().to_owned()));
    fields.into_iter().filter_map(named).filter(|(_, value)| !value.is_empty()).collect()
}

/// The width and height of the JPEG that `bytes` starts with, if it is an ordinary colour photo.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        let marker = bytes.get(at..at + 10)?;
        if marker[0] != 0xFF {
            return None;
        }
        match marker[1] {
            // Lossless frames (0xC3) hold the RAW data itself.
            0xC0..=0xC2 => {
                let side = |i: usize| u32::from(marker[i]) << 8 | u32::from(marker[i + 1]);
                return (marker[4] == 8 && marker[9] == 3).then(|| (side(7), side(5)));
            }
            0xC4 | 0xDB | 0xDD | 0xE0..=0xEF | 0xFE => at += 2 + (usize::from(marker[2]) << 8 | usize::from(marker[3])),
            _ => return None,
        }
    }
}

/// The JPEG previews inside a RAW file, largest first. Works for any maker, because it looks for JPEGs, not a layout.
fn previews(raw: &[u8]) -> Vec<&[u8]> {
    let starts = raw.windows(3).enumerate().filter(|(_, bytes)| *bytes == [0xFF, 0xD8, 0xFF]).map(|(at, _)| &raw[at..]);
    let mut found: Vec<(u32, &[u8])> = starts
        .filter_map(|jpeg| jpeg_size(jpeg).map(|size| (size, jpeg)))
        .filter(|((width, height), _)| *width.max(height) >= MIN_PREVIEW_SIDE)
        .map(|((width, height), jpeg)| (width * height, jpeg))
        .collect();
    found.sort_by_key(|(area, _)| std::cmp::Reverse(*area));
    found.into_iter().map(|(_, jpeg)| jpeg).collect()
}

fn open(bytes: &[u8]) -> Option<DynamicImage> {
    ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.decode().ok()
}

fn decode(bytes: &[u8], raw: bool, turn: i32, target: Target) -> Option<Picture> {
    let mut exif = read_exif(bytes);
    let mut image = if raw {
        let (image, jpeg) = previews(bytes).into_iter().find_map(|jpeg| Some((open(jpeg)?, jpeg)))?;
        exif = exif.or_else(|| read_exif(jpeg));
        image
    } else {
        open(bytes)?
    };
    image.apply_orientation(exif.as_ref().and_then(orientation).unwrap_or(Orientation::NoTransforms));
    image = match turn {
        90 => image.rotate90(),
        180 => image.rotate180(),
        270 => image.rotate270(),
        _ => image,
    };
    let photo = image.into_rgb8();
    let (width, height) = (photo.width() as f32, photo.height() as f32);
    let (across, down) = (target.width / width, target.height / height);
    let scale = if target.crop { across.max(down) } else { across.min(down) }.min(MAX_SIDE / width.max(height));
    let size = |scale: f32| (((width * scale).round() as u32).max(1), ((height * scale).round() as u32).max(1));
    let (tiny_width, tiny_height) = size(64.0 / width.max(height));
    let tiny = imageops::fast_blur(&imageops::thumbnail(&photo, tiny_width, tiny_height), 2.0);
    let backdrop = imageops::resize(&tiny, tiny_width * 8, tiny_height * 8, FilterType::CatmullRom);
    let mut details = exif.as_ref().map(details).unwrap_or_default();
    if !raw {
        details.push(("Size".to_owned(), format!("{width} x {height}")));
    }
    let taken = exif.as_ref().and_then(|exif| exif.get_field(Tag::DateTimeOriginal, In::PRIMARY));
    let date = taken.and_then(|taken| taken.display_value().to_string().get(..10)?.parse().ok());
    let shown = if scale < 1.0 {
        let (width, height) = size(scale);
        // Smoother than a plain average, whose fine detail flickers during a slow zoom.
        imageops::resize(&photo, width, height, FilterType::Triangle)
    } else {
        photo
    };
    let backdrop = to_egui(&backdrop);
    Some(Picture { photo: to_egui(&shown), backdrop, date, details })
}

fn to_egui(image: &RgbImage) -> ColorImage {
    ColorImage::from_rgb([image.width() as usize, image.height() as usize], image.as_raw())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const SCREEN: Target = Target { width: 1920.0, height: 1080.0, crop: false };

    /// A JPEG that is red on its left half and blue on its right half.
    pub fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, _| {
            image::Rgb(if x < width / 2 { [220, 20, 20] } else { [20, 20, 220] })
        });
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode_image(&image).unwrap();
        bytes
    }

    /// The start of a TIFF file, as most RAW files have, that says the camera was turned on its side.
    fn turned_raw(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut raw = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        raw.extend(parts.iter().flatten());
        raw
    }

    #[test]
    fn a_photo_is_shrunk_to_the_screen_but_never_enlarged() {
        let size = |bytes: &[u8], target| decode(bytes, false, 0, target).unwrap().photo.resolution();
        assert_eq!(size(&jpeg(4000, 3000), SCREEN), [1440, 1080]);
        assert_eq!(size(&jpeg(4000, 3000), Target { crop: true, ..SCREEN }), [1920, 1440]);
        assert_eq!(size(&jpeg(400, 300), SCREEN), [400, 300]);
    }

    #[test]
    fn a_sideways_photo_is_turned() {
        let picture = decode(&jpeg(400, 300), false, 90, SCREEN).unwrap().photo;
        assert_eq!(picture.resolution(), [300, 400]);
        assert!(picture.pixels()[0].r() > 150, "the left side is on top");
    }

    #[test]
    fn a_raw_file_shows_its_largest_preview_upright() {
        let raw = turned_raw(&[jpeg(160, 120), vec![0xFF, 0xD8, 0xFF, 0x00], jpeg(1600, 1200), jpeg(1200, 900)]);
        let picture = decode(&raw, true, 0, SCREEN).unwrap();
        assert_eq!(picture.photo.resolution(), [810, 1080]);
        assert!(picture.photo.pixels()[0].r() > 150, "the left side is on top");
        assert!(decode(&turned_raw(&[jpeg(160, 120)]), true, 0, SCREEN).is_none(), "a thumbnail is too small");
    }

    #[test]
    fn unreadable_files_are_reported_as_such() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("bad.jpg"), b"no photo").unwrap();
        fs::write(folder.path().join("good.jpg"), jpeg(40, 30)).unwrap();
        let loader = Loader::new(folder.path(), &Context::default());
        loader.want([(0, "bad.jpg", 0), (1, "gone.jpg", 0), (2, "good.jpg", 0)].into_iter(), SCREEN);
        let mut shown = [true; 3];
        for _ in 0..3 {
            let (id, picture) = loop {
                if let Some(done) = loader.finished() {
                    break done;
                }
                thread::sleep(Duration::from_millis(5));
            };
            shown[id] = picture.is_some();
        }
        assert_eq!(shown, [false, false, true]);
    }
}
