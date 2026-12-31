//! Which photos there are, how good each is, and the order to show them in.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, DirEntry, File};
use std::io;
use std::path::{Component, Path};
use std::thread;
use std::time::Duration;

use chrono::{Datelike, NaiveDate};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use serde::Deserialize;

use crate::settings::Settings;

pub const SCORES_FILE: &str = "facet-scores.parquet";
/// A photo shown this many days ago has half the chance of one that was not.
const HALF_CHANCE_DAYS: f32 = 7.0;
/// How long to wait before trying a photo folder again that went offline.
pub const OFFLINE_RETRY: Duration = Duration::from_secs(5);
const RAW: &[&str] = &["cr2", "cr3", "nef", "arw", "raf", "rw2", "dng", "orf", "srw", "pef"];
const PICTURES: &[&str] = &["jpg", "jpeg", "png"];

#[derive(Clone, Default, Debug)]
pub struct Photo {
    /// Relative to the photo folder, with `/` between names.
    pub path: String,
    pub date: Option<NaiveDate>,
    pub category: String,
    /// The point to keep in view, from 0 to 1 across and down.
    pub focus: Option<(f32, f32)>,
    group: String,
    /// Whether Facet chose this photo from its group. None without a group.
    pub best_of_group: Option<bool>,
    /// With commas between them.
    pub tags: String,
    pub faces: Option<i32>,
    /// Degrees to turn the photo clockwise to put it upright.
    pub rotation: i32,
    rejected: bool,
    /// In the order of the file's metrics. Empty without a scores file.
    pub scores: Vec<f32>,
    /// Place in the library by the user's priorities, from 0 (worst) to 1 (best).
    pub rank: f32,
    /// How many days ago it was last shown. None if not lately.
    pub shown: Option<f32>,
}

impl Photo {
    /// A random number, higher for photos shown lately. Photos play from the lowest to the highest.
    pub fn draw(&self) -> f64 {
        let chance = self.shown.map_or(1.0, |days| f64::from(days / (days + HALF_CHANCE_DAYS)).max(0.0001));
        -rand::random::<f64>().max(f64::MIN_POSITIVE).ln() / chance
    }
}

/// One score that photos can be ordered by, as described in the scores file.
#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct Metric {
    pub group: String,
    pub label: String,
    pub column: String,
}

/// One turn in the slideshow.
#[derive(Clone, PartialEq, Debug)]
pub struct Turn {
    pub photo: usize,
    /// Why a memory was chosen, such as "On this day, 2012".
    pub note: Option<String>,
}

fn extension(path: &Path) -> String {
    path.extension().unwrap_or(OsStr::new("")).to_string_lossy().to_lowercase()
}

pub fn is_raw(path: &Path) -> bool {
    RAW.contains(&extension(path).as_str())
}

fn is_picture(path: &Path) -> bool {
    PICTURES.contains(&extension(path).as_str()) || is_raw(path)
}

/// Reads the metrics the scores file offers, without its photos.
pub fn read_metrics(file: &Path) -> io::Result<Vec<Metric>> {
    metrics(&SerializedFileReader::new(File::open(file)?)?)
}

fn metrics(reader: &SerializedFileReader<File>) -> io::Result<Vec<Metric>> {
    let entries = reader.metadata().file_metadata().key_value_metadata();
    let json =
        entries.into_iter().flatten().find(|entry| entry.key == "metrics").and_then(|entry| entry.value.as_ref());
    Ok(json.map(|json| serde_json::from_str(json)).transpose()?.unwrap_or_default())
}

/// Whether a path stays in the photo folder, and does not lead to a file elsewhere or on another computer.
fn is_inside(path: &Path) -> bool {
    path.components().all(|part| matches!(part, Component::Normal(_)))
}

/// The value of any kind of number.
fn number(field: &Field) -> Option<f32> {
    match field {
        Field::Float(value) => Some(*value),
        Field::Double(value) => Some(*value as f32),
        Field::Byte(value) => Some((*value).into()),
        Field::Short(value) => Some((*value).into()),
        Field::Int(value) => Some(*value as f32),
        Field::Long(value) => Some(*value as f32),
        Field::UByte(value) => Some((*value).into()),
        Field::UShort(value) => Some((*value).into()),
        Field::UInt(value) => Some(*value as f32),
        Field::ULong(value) => Some(*value as f32),
        _ => None,
    }
}

/// Reads every photo of a scores file, and the metrics its scores are for.
pub fn read_scores(file: &Path) -> io::Result<(Vec<Metric>, Vec<Photo>)> {
    let reader = SerializedFileReader::new(File::open(file)?)?;
    let metrics = metrics(&reader)?;
    let places: HashMap<&str, usize> = metrics.iter().enumerate().map(|(i, m)| (m.column.as_str(), i)).collect();
    let mut photos = Vec::new();
    for row in reader.get_row_iter(None)? {
        let row = row?;
        let mut photo = Photo { scores: vec![f32::NAN; metrics.len()], ..Photo::default() };
        let (mut x, mut y) = (None, None);
        for (name, field) in row.get_column_iter() {
            match (name.as_str(), field) {
                ("path", Field::Str(text)) => photo.path = text.clone(),
                ("date", Field::Str(text)) => photo.date = text.parse().ok(),
                ("group", Field::Str(text)) => photo.group = text.clone(),
                ("category", Field::Str(text)) => photo.category = text.clone(),
                ("best_of_group", Field::Bool(best)) => photo.best_of_group = Some(*best),
                ("tags", Field::Str(text)) => photo.tags = text.clone(),
                ("faces", field) => photo.faces = number(field).map(|count| count as i32),
                ("rotation", field) => photo.rotation = number(field).unwrap_or(0.0) as i32,
                ("rejected", Field::Bool(rejected)) => photo.rejected = *rejected,
                ("focus_x", field) => x = number(field),
                ("focus_y", field) => y = number(field),
                (name, field) => {
                    if let (Some(place), Some(score)) = (places.get(name), number(field)) {
                        photo.scores[*place] = score;
                    }
                }
            }
        }
        photo.focus = x.zip(y);
        if is_inside(Path::new(&photo.path)) && is_picture(Path::new(&photo.path)) {
            photos.push(photo);
        }
    }
    drop(places);
    Ok((metrics, photos))
}

/// Everything in a folder, or an error if the list breaks off.
fn list(folder: &Path) -> io::Result<Vec<DirEntry>> {
    fs::read_dir(folder)?.collect()
}

/// Finds the photos below `root` when there is no scores file, passing on each folder's photos as they are found.
///
/// Folders are read in random order, so the first photos are not all from one place. While `root` is offline, this waits.
pub fn walk(root: &Path, mut found: impl FnMut(Vec<Photo>)) -> io::Result<()> {
    let mut folders = vec![String::new()];
    while !folders.is_empty() {
        let folder = folders.swap_remove(rand::random_range(0..folders.len()));
        let entries = match list(&root.join(&folder)) {
            Ok(entries) => entries,
            Err(e) if folder.is_empty() => return Err(e),
            Err(e) if fs::read_dir(root).is_ok() => {
                log::warn!("cannot read the folder {folder}: {e}");
                continue;
            }
            Err(e) => {
                log::warn!("waiting for the folder {folder}: {e}");
                folders.push(folder);
                thread::sleep(OFFLINE_RETRY);
                continue;
            }
        };
        let mut names = Vec::new();
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            match entry.file_type() {
                _ if name.starts_with(['.', '@', '#', '$']) => {}
                Ok(kind) if kind.is_dir() => folders.push(format!("{folder}{name}/")),
                Ok(kind) if kind.is_file() && is_picture(Path::new(&name)) => names.push(name),
                _ => {}
            }
        }
        let stem = |name: &str| Path::new(name).with_extension("").to_string_lossy().to_lowercase();
        let pictures: HashSet<String> =
            names.iter().filter(|name| !is_raw(Path::new(name))).map(|name| stem(name)).collect();
        names.retain(|name| !is_raw(Path::new(name)) || !pictures.contains(&stem(name)));
        found(names.into_iter().map(|name| Photo { path: format!("{folder}{name}"), ..Photo::default() }).collect());
    }
    Ok(())
}

/// Each value's place among the others, from 0 (lowest) to 1 (highest). Missing values get the middle.
fn ranks(values: &[f32]) -> Vec<f32> {
    let mut order: Vec<usize> = (0..values.len()).filter(|i| !values[*i].is_nan()).collect();
    order.sort_by(|a, b| values[*a].total_cmp(&values[*b]));
    let mut ranks = vec![0.5; values.len()];
    let last = order.len().saturating_sub(1).max(1) as f32;
    let mut start = 0;
    while start < order.len() {
        let end = start + order[start..].iter().take_while(|i| values[**i] == values[order[start]]).count();
        for i in &order[start..end] {
            ranks[*i] = (start + end - 1) as f32 / 2.0 / last;
        }
        start = end;
    }
    ranks
}

/// Ranks the photos by the priorities, the first counting most, and drops those never to show.
pub fn choose(
    mut photos: Vec<Photo>,
    metrics: &[Metric],
    settings: &Settings,
    disliked: &HashSet<String>,
) -> Vec<Photo> {
    let skipped: Vec<String> = settings.skip_folders.iter().map(|f| format!("{}/", f.to_lowercase())).collect();
    photos.retain(|photo| {
        let path = photo.path.to_lowercase();
        !photo.rejected && !disliked.contains(&photo.path) && !skipped.iter().any(|folder| path.starts_with(folder))
    });
    for photo in &mut photos {
        if !settings.fix_rotation {
            photo.rotation = 0;
        }
        photo.focus = photo.focus.map(|(x, y)| match photo.rotation {
            90 => (1.0 - y, x),
            180 => (1.0 - x, 1.0 - y),
            270 => (y, 1.0 - x),
            _ => (x, y),
        });
    }
    let mut totals = vec![0.0; photos.len()];
    let place_of = |column: &String| metrics.iter().position(|metric| metric.column == *column);
    let mut places: Vec<usize> = settings.priorities.iter().filter_map(place_of).collect();
    if places.is_empty() && !metrics.is_empty() {
        places.push(0);
    }
    for (i, place) in places.into_iter().enumerate() {
        let column: Vec<f32> = photos.iter().map(|photo| photo.scores[place]).collect();
        for (total, rank) in totals.iter_mut().zip(ranks(&column)) {
            *total += rank / (i + 1) as f32;
        }
    }
    for (photo, rank) in photos.iter_mut().zip(ranks(&totals)) {
        photo.rank = rank;
    }
    let mut best: HashMap<String, (usize, f32)> = HashMap::new();
    for (i, photo) in photos.iter().enumerate().filter(|(_, photo)| !photo.group.is_empty()) {
        let entry = best.entry(photo.group.clone()).or_insert((i, photo.rank));
        if photo.rank > entry.1 {
            *entry = (i, photo.rank);
        }
    }
    let mut i = 0;
    photos.retain(|photo| {
        i += 1;
        best.get(&photo.group).is_none_or(|(kept, _)| *kept == i - 1)
    });
    photos
}

/// Orders the photos from `from` on: best first, or shuffled with better photos earlier.
///
/// The shuffle draws photos without repeats, each with a chance that grows with the sixth power of its rank, so about
/// half of those shown early come from the best tenth.
pub fn play_order(photos: &[Photo], from: usize, randomise: bool) -> Vec<Turn> {
    let key = |photo: &Photo| {
        let draw = if randomise { photo.draw() } else { 1.0 };
        draw / f64::from(photo.rank).max(0.01).powi(6)
    };
    let mut keyed: Vec<(f64, usize)> = photos.iter().enumerate().skip(from).map(|(i, photo)| (key(photo), i)).collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
    keyed.into_iter().map(|(_, photo)| Turn { photo, note: None }).collect()
}

/// Days from the photo's nearest anniversary to `today`, and the years between them.
fn anniversary(date: NaiveDate, today: NaiveDate) -> Option<(i64, i32)> {
    (today.year() - 1..=today.year() + 1)
        // 29 February has its anniversary on the 28th in other years.
        .filter_map(|year| date.with_year(year).or_else(|| NaiveDate::from_ymd_opt(year, 2, 28)))
        .map(|day| ((day - today).num_days().abs(), day.year() - date.year()))
        .filter(|(_, years)| *years > 0)
        .min()
}

/// The photos in the order to show them, with memories at the start and, if set, every so many photos.
pub fn show_order(photos: &[Photo], settings: &Settings, today: NaiveDate) -> Vec<Turn> {
    let mut order = play_order(photos, 0, settings.randomise);
    // Always by chance, or the same few would open every show.
    let mut memories = memories(&play_order(photos, 0, true), photos, settings, today);
    let first = memories.len().min(usize::from(settings.on_this_day) + usize::from(settings.years_ago));
    if settings.memories_every == 0 {
        memories.truncate(first);
    }
    let used: HashSet<usize> = memories.iter().map(|turn| turn.photo).collect();
    order.retain(|turn| !used.contains(&turn.photo));
    let mut later = memories.split_off(first).into_iter();
    let mut shown = memories;
    for others in order.chunks(settings.memories_every.saturating_sub(1).max(1)) {
        shown.extend_from_slice(others);
        shown.extend(later.next());
    }
    shown.extend(later);
    shown
}

/// Photos of this day and of this week in earlier years, by turns, better placed ones in `order` first.
fn memories(order: &[Turn], photos: &[Photo], settings: &Settings, today: NaiveDate) -> Vec<Turn> {
    let (mut days, mut weeks) = (VecDeque::new(), VecDeque::new());
    for photo in order.iter().map(|turn| turn.photo) {
        let Some((date, (away, years))) = photos[photo].date.and_then(|date| Some((date, anniversary(date, today)?)))
        else {
            continue;
        };
        if settings.on_this_day && away == 0 {
            days.push_back(Turn { photo, note: Some(format!("On this day, {}", date.year())) });
        } else if settings.years_ago && away <= 7 {
            let s = if years == 1 { "" } else { "s" };
            weeks.push_back(Turn { photo, note: Some(format!("{years} year{s} ago this week")) });
        }
    }
    let year = |turn: &Turn| photos[turn.photo].date.map(|date| date.year());
    if let Some(day) = days.front()
        && let Some(other_year) = weeks.iter().position(|week| year(week) != year(day))
    {
        weeks.swap(0, other_year);
    }
    let mut memories = Vec::new();
    while !days.is_empty() || !weeks.is_empty() {
        memories.extend(days.pop_front());
        memories.extend(weeks.pop_front());
    }
    memories
}

/// Photo numbers by category and then rank, so that neighbours make close pairs.
pub fn pairing_order(photos: &[Photo]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..photos.len()).collect();
    order.sort_by(|a, b| {
        let (a, b) = (&photos[*a], &photos[*b]);
        a.category.cmp(&b.category).then(a.rank.partial_cmp(&b.rank).unwrap_or(Ordering::Equal))
    });
    order
}

/// A random pair with similar scores from the same category, or None when no two photos share one.
pub fn random_pair(photos: &[Photo], pairing: &[usize]) -> Option<(usize, usize)> {
    (0..1000).find_map(|_| {
        let at = rand::random_range(0..pairing.len().max(1));
        let (a, b) = (*pairing.get(at)?, *pairing.get(at + rand::random_range(1..=10))?);
        (photos[a].category == photos[b].category).then_some(if rand::random() { (a, b) } else { (b, a) })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(path: &str, score: f32) -> Photo {
        Photo { path: path.into(), scores: vec![score], ..Photo::default() }
    }

    fn metrics(columns: &[&str]) -> Vec<Metric> {
        let metric = |name: &&str| Metric { group: String::new(), label: name.to_string(), column: name.to_string() };
        columns.iter().map(metric).collect()
    }

    fn dated(path: &str, date: &str) -> Photo {
        Photo { date: date.parse().ok(), ..photo(path, 1.0) }
    }

    fn paths(photos: &[Photo]) -> Vec<&str> {
        photos.iter().map(|photo| photo.path.as_str()).collect()
    }

    #[test]
    fn unwanted_photos_and_near_duplicates_are_left_out() {
        let grouped = |path, score| Photo { group: "burst1".into(), ..photo(path, score) };
        let photos = vec![
            grouped("burst/a.jpg", 3.0),
            grouped("burst/b.jpg", 8.0),
            photo("Skip/c.jpg", 9.0),
            photo("skipped.jpg", 1.0),
            photo("disliked.jpg", 9.0),
            Photo { rejected: true, ..photo("rejected.jpg", 9.0) },
        ];
        let settings = Settings { skip_folders: vec!["skip".into()], ..Settings::default() };
        let kept = choose(photos, &metrics(&["score"]), &settings, &HashSet::from(["disliked.jpg".to_owned()]));
        assert_eq!(paths(&kept), ["burst/b.jpg", "skipped.jpg"]);
    }

    #[test]
    fn paths_out_of_the_photo_folder_are_refused() {
        assert!(is_inside(Path::new("Trip/a.jpg")));
        for path in ["/a.jpg", "../a.jpg", "Trip/../../a.jpg", "//computer/share/a.jpg"] {
            assert!(!is_inside(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn the_focus_turns_with_a_sideways_photo() {
        let sideways = Photo { rotation: 90, focus: Some((0.25, 0.0)), ..photo("a.jpg", 1.0) };
        let chosen = |fix_rotation| {
            let settings = Settings { fix_rotation, ..Settings::default() };
            choose(vec![sideways.clone()], &metrics(&["score"]), &settings, &HashSet::new()).remove(0)
        };
        assert_eq!((chosen(true).rotation, chosen(true).focus), (90, Some((1.0, 0.25))));
        assert_eq!((chosen(false).rotation, chosen(false).focus), (0, Some((0.25, 0.0))));
    }

    #[test]
    fn the_first_priority_counts_most() {
        let two = |path, a, b| Photo { scores: vec![a, b], ..photo(path, 0.0) };
        let photos = vec![two("second.jpg", 9.0, 1.0), two("first.jpg", 1.0, 9.0), two("both.jpg", 9.0, 9.0)];
        let settings = Settings { priorities: vec!["first".into(), "second".into()], ..Settings::default() };
        let kept = choose(photos, &metrics(&["second", "first"]), &settings, &HashSet::new());
        let order = play_order(&kept, 0, false);
        assert_eq!(
            order.iter().map(|turn| kept[turn.photo].path.as_str()).collect::<Vec<_>>(),
            ["both.jpg", "first.jpg", "second.jpg"]
        );
    }

    #[test]
    fn a_shuffle_shows_better_photos_earlier_and_none_twice() {
        let photos = (0..10_000).map(|i| photo(&format!("{i}.jpg"), i as f32)).collect();
        let photos = choose(photos, &metrics(&["score"]), &Settings::default(), &HashSet::new());
        let order = play_order(&photos, 0, true);
        assert_eq!(order.iter().map(|turn| turn.photo).collect::<HashSet<_>>().len(), 10_000);
        let best = order[..500].iter().filter(|turn| turn.photo >= 9_000).count();
        assert!((200..300).contains(&best), "{best} of the first 500 are from the best tenth");
    }

    #[test]
    fn a_photo_shown_lately_comes_later() {
        let mut photos: Vec<Photo> = (0..1000).map(|i| photo(&format!("{i}.jpg"), 1.0)).collect();
        photos[..500].iter_mut().for_each(|photo| photo.shown = Some(0.01));
        let order = play_order(&photos, 0, true);
        let repeats = order[..400].iter().filter(|turn| turn.photo < 500).count();
        assert!(repeats < 20, "{repeats} of the first 400 were shown lately");
    }

    /// The paths and notes of a show on the last day of 2026, best first.
    fn show(photos: &[Photo], settings: Settings) -> Vec<(String, String)> {
        let settings = Settings { randomise: false, ..settings };
        let order = show_order(photos, &settings, "2026-12-31".parse().unwrap());
        order.into_iter().map(|turn| (photos[turn.photo].path.clone(), turn.note.unwrap_or_default())).collect()
    }

    #[test]
    fn memories_open_the_show() {
        let photos = [
            dated("a", "2026-12-31"),
            dated("b", "2015-06-01"),
            dated("c", "2012-12-31"),
            dated("d", "2012-12-30"),
            dated("e", "2020-01-03"),
        ];
        let both = show(&photos, Settings::default());
        assert_eq!(both[0], ("c".into(), "On this day, 2012".into()));
        assert_eq!(both[1], ("e".into(), "7 years ago this week".into()));
        assert!(both[2..].iter().all(|(_, note)| note.is_empty()));
        assert_eq!(both.len(), photos.len());
        let none = show(&photos, Settings { on_this_day: false, years_ago: false, ..Settings::default() });
        assert_eq!(none[0], ("a".into(), String::new()));
    }

    #[test]
    fn memories_return_every_so_many_photos() {
        let mut photos: Vec<Photo> = (0..9).map(|i| dated(&format!("other{i}"), "2015-06-01")).collect();
        photos.extend((0..4).map(|i| dated(&format!("day{i}"), "2012-12-31")));
        let shown = show(&photos, Settings { memories_every: 4, years_ago: false, ..Settings::default() });
        let places: Vec<usize> = (0..shown.len()).filter(|i| !shown[*i].1.is_empty()).collect();
        assert_eq!(places, [0, 4, 8, 12]);
        assert_eq!(shown.len(), photos.len());
    }

    #[test]
    fn a_folder_without_scores_is_searched() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir_all(folder.path().join("trip/@eaDir")).unwrap();
        for name in ["a.JPG", "a.cr2", "film.mp4", "trip/b.nef", "trip/@eaDir/b.jpg"] {
            fs::write(folder.path().join(name), b"").unwrap();
        }
        let mut photos = Vec::new();
        walk(folder.path(), |found| photos.extend(found)).unwrap();
        photos.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(paths(&photos), ["a.JPG", "trip/b.nef"]);
        assert!(walk(&folder.path().join("missing"), |_| ()).is_err());
    }

    #[test]
    fn pairs_share_a_category() {
        let of = |category: &str| Photo { category: category.into(), ..photo("x", 1.0) };
        let photos = [of("portrait"), of("landscape"), of("portrait")];
        let pairing = pairing_order(&photos);
        let (a, b) = random_pair(&photos, &pairing).unwrap();
        assert_eq!((a.min(b), a.max(b)), (0, 2));
        assert_eq!(random_pair(&photos[..2], &pairing_order(&photos[..2])), None);
        assert_eq!(random_pair(&[], &[]), None);
    }
}

#[cfg(test)]
mod scores_file {
    use super::*;

    #[test]
    fn photos_come_with_their_details_and_chosen_scores() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(SCORES_FILE);
        let labels: Vec<String> = read_metrics(&file).unwrap().into_iter().map(|metric| metric.label).collect();
        assert_eq!(labels, ["Aggregate Score", "Sharpness"]);

        let (metrics, photos) = read_scores(&file).unwrap();
        assert_eq!(photos.len(), 5, "the film is not a photo");
        let tall = &photos[1];
        assert_eq!(
            (tall.path.as_str(), tall.date, tall.focus),
            ("Lake/tall.jpg", "2019-06-01".parse().ok(), Some((0.5, 0.2)))
        );
        assert_eq!(tall.scores, [8.0, 9.0]);
        assert_eq!((tall.faces, photos[0].tags.as_str()), (Some(2), "lake,blue_hour"));
        assert_eq!((photos[2].best_of_group, photos[2].rotation), (Some(true), 90));

        let best = |priorities: &[&str]| {
            let priorities = priorities.iter().map(|name| name.to_string()).collect();
            let settings = Settings { priorities, ..Settings::default() };
            let shown = choose(photos.clone(), &metrics, &settings, &HashSet::new());
            assert_eq!(shown.len(), 3, "one of the burst, and no rejected photo");
            shown[play_order(&shown, 0, false)[0].photo].path.clone()
        };
        assert_eq!(best(&["unknown", "sharpness"]), "Lake/tall.jpg");
        assert_eq!(best(&[]), "Lake/wide.jpg", "the first score is the default");
        assert_eq!(read_metrics(Path::new("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
