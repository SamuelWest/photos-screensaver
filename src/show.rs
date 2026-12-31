//! The slideshow, the viewer and the side-by-side comparison, which share one window.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use egui::epaint::{RectShape, Vertex};
use egui::{
    Align2, Color32, Context, CursorIcon, Event, FontId, Key, Mesh, Painter, Pos2, Rect, Shape, Spinner, TextureHandle,
    TextureOptions, Ui, Vec2, pos2, vec2,
};

use crate::history;
use crate::library::{self, Metric, Photo, SCORES_FILE, Turn};
use crate::loader::{Loader, Picture, Target};
use crate::ratings::{self, Action, Ratings, Winner};
use crate::settings::{Fit, Settings};

const FADE: f32 = 1.0;
/// Time that one frame may add, in seconds. Still photos are redrawn less often than this, and a hitch skips nothing.
const LONGEST_FRAME: f32 = 0.25;
const ZOOM: f32 = 0.08;
/// Photos are kept this much larger than drawn, or fine detail flickers while they zoom.
const OVERSAMPLE: f32 = 1.25;
const SYMBOL: f32 = 1.0;
/// How long a chosen side stays marked at least, in seconds.
const CHOICE: f32 = 0.3;
/// Mouse movement, in points, that ends the screensaver. A nudged table must not.
const MOVEMENT: f32 = 10.0;
/// How long the windows take to open.
pub const OPENING: Duration = Duration::from_secs(1);
const FOLDER_RETRY: Duration = Duration::from_secs(10);
/// How many lines of details fit above each other.
const DETAIL_ROWS: usize = 18;
/// Each key's meaning for photos and side by side.
const KEYS: &[(&str, &str, &str)] = &[
    ("Left / Right", "Previous / next", "That photo is better"),
    ("Up", "Like", "Previous pair"),
    ("Down", "Dislike", "Too close to call"),
    ("1 to 5", "Star rating", ""),
    ("Space", "Pause or play", ""),
    ("Z", "Undo last action", "Undo and go back"),
    ("I", "Caption, camera, scores", "Caption, camera, scores"),
    ("H", "Show or hide keys", "Show or hide keys"),
    ("Enter", "Open viewer", ""),
    ("C", "Open side by side", ""),
    ("Esc", "Exit", "Back to viewer"),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Any key without a meaning, and the mouse, end the program.
    Screensaver,
    Viewer,
    SideBySide,
}

/// What `I` shows about a photo.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Info {
    Nothing,
    Caption,
    Camera,
    Scores,
}

enum Found {
    /// All photos of a scores file, with their order.
    Scored(Vec<Metric>, Vec<Photo>, Vec<Turn>),
    /// More photos without scores.
    Photos(Vec<Photo>),
    Problem(String),
    /// All photos are found.
    Complete,
}

struct Textures {
    photo: TextureHandle,
    backdrop: TextureHandle,
    date: Option<NaiveDate>,
    details: Vec<(String, String)>,
}

/// An answer in side by side, which counts when its key is up again.
struct Choice {
    key: Key,
    winner: Winner,
    seconds: f32,
    released: bool,
}

struct Shown {
    turn: Turn,
    seconds: f32,
    /// Every second photo zooms out instead of in.
    outwards: bool,
}

pub struct Show {
    settings: Settings,
    /// The folder for this program's own files.
    local: PathBuf,
    today: NaiveDate,
    found: mpsc::Receiver<Found>,
    loader: Loader,
    ratings: Ratings,
    metrics: Vec<Metric>,
    photos: Vec<Photo>,
    /// How many photos there were when the turns were last mixed.
    mixed: usize,
    complete: bool,
    problem: Option<String>,
    textures: HashMap<usize, Textures>,
    failed: HashSet<usize>,
    target: Target,

    order: Vec<Turn>,
    at: usize,
    /// Whether the photo at `at` has replaced the one before it on screen.
    arrived: bool,
    shown: Option<Shown>,
    before: Option<Shown>,
    paused: bool,

    pairing: Vec<usize>,
    pairs: Vec<(usize, usize)>,
    pair: usize,

    mode: Mode,
    choice: Option<Choice>,
    /// The time of each action not yet undone, and the pair it answered, or None for a rating.
    undoable: Vec<(String, Option<usize>)>,
    symbol: Option<(String, Align2, f32)>,
    info: Info,
    help: bool,
    mouse: Option<Pos2>,
    /// When the windows opened, or the display last changed.
    started: Instant,
    screen: Rect,
    pub leaving: bool,
}

impl Show {
    pub fn new(settings: Settings, local: &Path, today: NaiveDate, ctx: &Context) -> Self {
        let info = if settings.captions { Info::Caption } else { Info::Nothing };
        let (sender, found) = mpsc::channel();
        let (for_search, folder, repaint) = (settings.clone(), local.to_owned(), ctx.clone());
        thread::spawn(move || {
            while let Err(e) = find_photos(&for_search, &folder, today, |message| {
                let _ = sender.send(message);
                repaint.request_repaint();
            }) {
                log::warn!("cannot read {}: {e}", for_search.photo_folder.display());
                let _ = sender.send(Found::Problem(format!("Waiting for {}\n{e}", for_search.photo_folder.display())));
                repaint.request_repaint();
                thread::sleep(FOLDER_RETRY);
            }
        });
        Self {
            loader: Loader::new(&settings.photo_folder, ctx),
            ratings: Ratings::new(local, &settings.photo_folder),
            settings,
            local: local.to_owned(),
            today,
            found,
            metrics: Vec::new(),
            photos: Vec::new(),
            mixed: 0,
            complete: false,
            problem: None,
            textures: HashMap::new(),
            failed: HashSet::new(),
            target: Target::default(),
            order: Vec::new(),
            at: 0,
            arrived: false,
            shown: None,
            before: None,
            paused: false,
            pairing: Vec::new(),
            pairs: Vec::new(),
            pair: 0,
            mode: Mode::Screensaver,
            choice: None,
            undoable: Vec::new(),
            symbol: None,
            info,
            help: false,
            mouse: None,
            started: Instant::now(),
            screen: Rect::NOTHING,
            leaving: false,
        }
    }

    pub fn ui(&mut self, ui: &Ui) {
        let screen = ui.ctx().viewport_rect();
        if self.screen != screen {
            let scale = ui.ctx().pixels_per_point();
            log::info!("the screen is {} x {} at scale {scale}", screen.width() * scale, screen.height() * scale);
            // A display that changes its mode can move the mouse.
            (self.screen, self.started) = (screen, Instant::now());
        }
        self.handle_input(ui);
        self.collect_photos();
        self.collect_pictures(ui.ctx());
        self.advance(ui.input(|input| input.unstable_dt.min(LONGEST_FRAME)));
        self.request_pictures(screen, ui.ctx().pixels_per_point());
        self.draw(ui, screen);
    }

    /// Ends the screensaver, but not the viewer. Opening the windows itself causes some input, which is ignored.
    pub fn disturb(&mut self, cause: &str) {
        if self.mode == Mode::Screensaver && self.started.elapsed() > OPENING && !self.leaving {
            log::info!("ended by {cause}");
            self.leaving = true;
        }
    }

    fn collect_photos(&mut self) {
        while let Ok(message) = self.found.try_recv() {
            match message {
                Found::Scored(metrics, photos, order) => {
                    self.problem = None;
                    (self.metrics, self.photos, self.order) = (metrics, photos, order);
                    self.mixed = self.photos.len();
                }
                Found::Photos(photos) => {
                    self.problem = None;
                    let first = self.photos.len();
                    self.photos.extend(photos);
                    self.order.extend(library::play_order(&self.photos, first, true));
                }
                Found::Problem(problem) => self.problem = Some(problem),
                Found::Complete => {
                    log::info!("found {} photos and {} kinds of score", self.photos.len(), self.metrics.len());
                    self.complete = true;
                }
            }
        }
        // They arrive folder by folder, so mix them into the turns still to come. Not after every folder of a large
        // library, because sorting takes a moment.
        let new = self.photos.len() - self.mixed;
        if new * 10 > self.mixed || self.complete && new > 0 {
            self.mixed = self.photos.len();
            let reached = (self.at + 1 + self.settings.ahead).min(self.order.len());
            // Positive numbers sort by their bits.
            self.order[reached..].sort_by_cached_key(|turn| self.photos[turn.photo].draw().to_bits());
        }
    }

    /// Hands at most one decoded photo to the graphics chip per frame, so that motion stays smooth.
    fn collect_pictures(&mut self, ctx: &Context) {
        let Some((id, picture)) = self.loader.finished() else { return };
        ctx.request_repaint();
        if let Some(Picture { photo, backdrop, date, details }) = picture {
            let load = |name: &str, image| ctx.load_texture(format!("{name}{id}"), image, TextureOptions::LINEAR);
            let (photo, backdrop) = (load("photo", photo), load("backdrop", backdrop));
            self.textures.insert(id, Textures { photo, backdrop, date, details });
            return;
        }
        self.failed.insert(id);
        let gone_before = self.order[..self.at.min(self.order.len())].iter().filter(|turn| turn.photo == id).count();
        self.at -= gone_before;
        self.order.retain(|turn| turn.photo != id);
        let gone_before =
            self.pairs[..self.pair.min(self.pairs.len())].iter().filter(|(a, b)| *a == id || *b == id).count();
        self.pair -= gone_before;
        self.pairs.retain(|(a, b)| *a != id && *b != id);
    }

    fn step(&mut self, forward: bool) {
        self.at = if forward { self.at + 1 } else { self.at.saturating_sub(1) };
        self.at = self.at.min(self.order.len().saturating_sub(1));
        self.arrived = false;
    }

    fn advance(&mut self, dt: f32) {
        if let Some((_, _, age)) = &mut self.symbol {
            *age += dt;
        }
        self.symbol.take_if(|(_, _, age)| *age >= SYMBOL);
        if let Some(choice) = &mut self.choice {
            choice.seconds += dt;
        }
        if let Some(choice) = self.choice.take_if(|choice| choice.released && choice.seconds >= CHOICE) {
            self.compare(choice.winner);
        }
        if self.complete
            && self.at + self.settings.ahead + 1 >= self.order.len()
            && self.failed.len() < self.photos.len()
        {
            let again = library::show_order(&self.photos, &self.settings, self.today);
            self.order.extend(again.into_iter().filter(|turn| !self.failed.contains(&turn.photo)));
        }
        if self.mode == Mode::SideBySide {
            // Not after every folder of a large library, because sorting takes a moment.
            let known = self.pairing.len();
            if self.photos.len() > 2 * known || self.complete && self.photos.len() > known {
                self.pairing = library::pairing_order(&self.photos);
            }
            while self.pairs.len() <= self.pair + self.settings.ahead {
                let Some(pair) = library::random_pair(&self.photos, &self.pairing) else { break };
                if self.failed.contains(&pair.0) || self.failed.contains(&pair.1) {
                    break;
                }
                self.pairs.push(pair);
            }
            return;
        }
        for shown in [&mut self.shown, &mut self.before].into_iter().flatten() {
            // A photo chosen during a pause still has to fade in, or the one before it stays on the screen.
            if !self.paused || shown.seconds < FADE {
                shown.seconds += dt;
            }
        }
        let ready = |at: usize| self.order.get(at).is_some_and(|turn| self.textures.contains_key(&turn.photo));
        let due = self.shown.as_ref().is_some_and(|shown| shown.seconds >= self.settings.seconds as f32);
        if self.arrived && due && !self.paused && ready(self.at + 1) {
            self.at += 1;
            self.arrived = false;
        }
        if !self.arrived && ready(self.at) {
            let outwards = self.shown.as_ref().is_some_and(|shown| !shown.outwards);
            self.before = self.shown.replace(Shown { turn: self.order[self.at].clone(), seconds: 0.0, outwards });
            self.arrived = true;
            if let Err(e) = history::add(&self.local, &self.photos[self.order[self.at].photo].path) {
                log::warn!("cannot note which photo is shown: {e}");
            }
        }
    }

    fn request_pictures(&mut self, screen: Rect, pixels: f32) {
        let zoom = if self.settings.zoom { (1.0 + ZOOM) * OVERSAMPLE } else { 1.0 };
        let size = screen.size() * pixels * zoom;
        let target = Target { width: size.x, height: size.y, crop: self.settings.fit == Fit::Crop };
        if target != self.target {
            self.target = target;
            self.textures.clear();
        }
        // The current one first, then those ahead, then those behind.
        let nearby = |at: usize, len: usize| {
            let (ahead, behind) = (self.settings.ahead, self.settings.behind);
            (at..(at + ahead + 1).min(len)).chain((at.saturating_sub(behind)..at.min(len)).rev())
        };
        let wanted: Vec<usize> = if self.mode == Mode::SideBySide {
            nearby(self.pair, self.pairs.len()).flat_map(|i| [self.pairs[i].0, self.pairs[i].1]).collect()
        } else {
            nearby(self.at, self.order.len()).map(|i| self.order[i].photo).collect()
        };
        let mut keep: HashSet<usize> = wanted.iter().copied().collect();
        keep.extend([&self.shown, &self.before].into_iter().flatten().map(|shown| shown.turn.photo));
        self.textures.retain(|id, _| keep.contains(id));
        let missing = wanted.iter().filter(|id| !self.textures.contains_key(id));
        self.loader.want(missing.map(|id| (*id, self.photos[*id].path.as_str(), self.photos[*id].rotation)), target);
    }

    fn handle_input(&mut self, ui: &Ui) {
        if self.mode == Mode::Screensaver {
            ui.ctx().set_cursor_icon(CursorIcon::None);
        }
        for event in ui.input(|input| input.events.clone()) {
            match event {
                // A key held down repeats, which is only useful for going through photos.
                Event::Key { key, pressed: true, repeat, .. }
                    if !repeat || matches!(key, Key::ArrowLeft | Key::ArrowRight) =>
                {
                    self.press(key)
                }
                Event::Key { key, pressed: false, .. } => {
                    if let Some(choice) = self.choice.as_mut().filter(|choice| choice.key == key) {
                        choice.released = true;
                    }
                }
                Event::PointerMoved(position) if self.mode == Mode::Screensaver => {
                    if self.started.elapsed() < OPENING {
                        self.mouse = Some(position);
                    } else if self.mouse.get_or_insert(position).distance(position) > MOVEMENT {
                        self.disturb("mouse movement");
                    }
                }
                Event::PointerButton { pressed: true, .. } | Event::MouseWheel { .. } | Event::Touch { .. }
                    if self.mode == Mode::Screensaver =>
                {
                    self.disturb("a click, wheel or touch")
                }
                _ => {}
            }
        }
    }

    fn press(&mut self, key: Key) {
        let side_by_side = self.mode == Mode::SideBySide;
        match key {
            Key::H => self.help = !self.help,
            Key::I => {
                self.info = match self.info {
                    Info::Nothing => Info::Caption,
                    Info::Caption => Info::Camera,
                    Info::Camera if !self.metrics.is_empty() => Info::Scores,
                    Info::Camera | Info::Scores => Info::Nothing,
                }
            }
            Key::Z => self.undo(),
            Key::ArrowLeft if side_by_side => self.choose(key, Winner::Photo),
            Key::ArrowRight if side_by_side => self.choose(key, Winner::Other),
            Key::ArrowDown if side_by_side => self.choose(key, Winner::Tie),
            Key::ArrowUp if side_by_side => {
                self.choice = None;
                self.pair = self.pair.saturating_sub(1);
            }
            Key::Escape if side_by_side => {
                self.choice = None;
                self.mode = Mode::Viewer;
            }
            _ if side_by_side => {}
            Key::ArrowLeft => self.step(false),
            Key::ArrowRight => self.step(true),
            Key::ArrowUp => self.rate("♥", |photo| Action::Like { photo }),
            Key::ArrowDown => self.rate("👎", |photo| Action::Dislike { photo }),
            Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 => {
                let stars = key as u8 - Key::Num0 as u8;
                self.rate(&"★".repeat(stars.into()), |photo| Action::Stars { photo, stars });
            }
            Key::Space => {
                self.paused = !self.paused;
                self.flash(if self.paused { "⏸" } else { "▶" }, Align2::CENTER_CENTER);
            }
            Key::Enter => {
                self.mode = Mode::Viewer;
                self.flash("Viewer. Press H for the keys, Esc to exit", Align2::CENTER_CENTER);
            }
            Key::C => {
                self.mode = Mode::SideBySide;
                self.flash("Press Left or Right for the better photo", Align2::CENTER_CENTER);
            }
            Key::Escape => {
                log::info!("ended by Escape");
                self.leaving = true;
            }
            _ => self.disturb(&format!("the {key:?} key")),
        }
    }

    fn flash(&mut self, symbol: &str, place: Align2) {
        self.symbol = Some((symbol.to_owned(), place, 0.0));
    }

    /// Saves an action and shows its symbol, or says why it could not be saved.
    fn record(&mut self, action: Action, symbol: &str) -> Option<String> {
        match self.ratings.add(action) {
            Ok(time) => {
                self.flash(symbol, Align2::CENTER_CENTER);
                Some(time)
            }
            Err(e) => {
                self.flash(&format!("Not saved: {e}"), Align2::CENTER_CENTER);
                None
            }
        }
    }

    fn rate(&mut self, symbol: &str, action: impl Fn(String) -> Action) {
        let Some(shown) = &self.shown else { return };
        let action = action(self.photos[shown.turn.photo].path.clone());
        if let Some(time) = self.record(action, symbol) {
            self.undoable.push((time, None));
        }
    }

    /// Marks an answer. Only a pair the user can see gets one, and holding the key down repeats nothing.
    fn choose(&mut self, key: Key, winner: Winner) {
        if self.choice.is_none() && self.visible_pair().is_some() {
            self.symbol = None;
            self.choice = Some(Choice { key, winner, seconds: 0.0, released: false });
        }
    }

    fn compare(&mut self, winner: Winner) {
        let Some((a, b)) = self.visible_pair() else { return };
        let (photo, other) = (self.photos[a].path.clone(), self.photos[b].path.clone());
        match self.ratings.add(Action::Compare { photo, other, winner }) {
            Ok(time) => {
                self.undoable.push((time, Some(self.pair)));
                self.pair += 1;
            }
            Err(e) => self.flash(&format!("Not saved: {e}"), Align2::CENTER_CENTER),
        }
    }

    /// Takes back the last action, and shows its pair again if it was an answer.
    fn undo(&mut self) {
        if self.choice.take().is_some() {
            self.flash("⟲", Align2::CENTER_CENTER);
        } else if let Some((undone, pair)) = self.undoable.pop() {
            self.pair = pair.unwrap_or(self.pair);
            self.record(Action::Undo { undone }, "⟲");
        }
    }

    fn visible_pair(&self) -> Option<(usize, usize)> {
        self.pairs
            .get(self.pair)
            .copied()
            .filter(|(a, b)| self.textures.contains_key(a) && self.textures.contains_key(b))
    }

    fn draw(&self, ui: &Ui, screen: Rect) {
        let painter = ui.ctx().layer_painter(ui.layer_id());
        painter.rect_filled(screen, 0.0, Color32::BLACK);
        if self.mode == Mode::SideBySide {
            self.draw_pair(&painter, screen);
        } else {
            self.draw_slide(&painter, screen);
        }
        if let Some(choice) = &self.choice {
            let (symbol, across) = match choice.winner {
                Winner::Photo => ("♥", 0.25),
                Winner::Other => ("♥", 0.75),
                Winner::Tie => ("=", 0.5),
            };
            let at = screen.lerp_inside(vec2(across, 0.5));
            label(&painter, at, Align2::CENTER_CENTER, symbol, screen.height() * 0.2, 0.9);
        }
        if let Some((symbol, place, age)) = &self.symbol {
            let area = screen.shrink2(vec2(screen.width() * 0.22, 0.0));
            let size = screen.height() * if symbol.contains(' ') { 0.04 } else { 0.15 };
            label(&painter, place.pos_in_rect(&area), Align2::CENTER_CENTER, symbol, size, 0.7 * (1.0 - age / SYMBOL));
        }
        if self.help {
            draw_help(&painter, screen, self.mode == Mode::SideBySide);
        }
        let waiting = if self.mode == Mode::SideBySide { self.visible_pair().is_none() } else { self.shown.is_none() };
        if waiting {
            self.draw_waiting(ui, &painter, screen);
        }
        let moving = self.mode != Mode::SideBySide
            && self.shown.as_ref().is_some_and(|shown| shown.seconds < FADE || self.settings.zoom && !self.paused);
        if moving || self.symbol.is_some() || self.choice.is_some() {
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Says why there is no photo yet, with a spinner while there is hope of one.
    fn draw_waiting(&self, ui: &Ui, painter: &Painter, screen: Rect) {
        let no_pairs = self.mode == Mode::SideBySide && self.complete && self.pairs.is_empty();
        let (message, busy) = match &self.problem {
            Some(problem) => (problem.as_str(), true),
            None if self.complete && self.photos.is_empty() => ("No photos found", false),
            None if self.complete && self.failed.len() >= self.photos.len() => ("No photo can be shown", false),
            None if no_pairs => ("There are no two photos to compare", false),
            None if self.photos.is_empty() => ("Looking for photos", true),
            None => ("Loading photos", true),
        };
        let size = screen.height() * 0.025;
        if busy {
            let place = Rect::from_center_size(screen.center() - vec2(0.0, size * 3.0), Vec2::splat(size * 2.5));
            Spinner::new().color(Color32::from_gray(200)).paint_at(ui, place);
        }
        label(painter, screen.center(), Align2::CENTER_TOP, message, size, 0.6);
    }

    fn draw_slide(&self, painter: &Painter, screen: Rect) {
        let Some(shown) = &self.shown else { return };
        let fade = (shown.seconds / FADE).min(1.0);
        if fade < 1.0
            && let Some(before) = &self.before
        {
            self.draw_photo(painter, screen, before, 1.0);
        }
        self.draw_photo(painter, screen, shown, fade);
        self.draw_info(painter, screen, shown.turn.photo, shown.turn.note.as_deref(), fade);
    }

    /// Writes what is known about a photo in the lower left corner of `area`. A memory's note always shows.
    fn draw_info(&self, painter: &Painter, area: Rect, id: usize, note: Option<&str>, alpha: f32) {
        let (photo, textures) = (&self.photos[id], self.textures.get(&id));
        let size = area.height() * 0.022;
        let corner = area.left_bottom() + vec2(size * 2.0, -size * 2.0);
        let mut lines: Vec<String> = note.map(str::to_owned).into_iter().collect();
        if self.info != Info::Nothing {
            lines.push(caption(photo, textures.and_then(|textures| textures.date)));
        }
        if self.info == Info::Scores && !photo.tags.is_empty() {
            lines.push(photo.tags.replace(',', ", ").replace('_', " "));
        }
        label(painter, corner, Align2::LEFT_BOTTOM, &lines.join("\n"), size, alpha);
        let details = match self.info {
            Info::Nothing | Info::Caption => return,
            Info::Camera => textures.map(|textures| textures.details.clone()).unwrap_or_default(),
            Info::Scores => self.scores(photo),
        };
        let row = size * 1.3;
        let columns = details.len().div_ceil(DETAIL_ROWS);
        let rows = details.len().min(DETAIL_ROWS) as f32;
        let bottom = corner.y - row * (lines.len() as f32 + 1.0);
        let width = row * 15.0;
        let table = Rect::from_min_max(
            pos2(corner.x, bottom - row * rows),
            pos2((corner.x + width * columns as f32).min(area.right()), bottom),
        );
        painter.rect_filled(table.expand(row * 0.5), row * 0.3, Color32::from_black_alpha((170.0 * alpha) as u8));
        for (i, (name, value)) in details.iter().enumerate() {
            let at = table.min + vec2(width * (i / DETAIL_ROWS) as f32, row * (i % DETAIL_ROWS) as f32);
            let font = FontId::proportional(size * 0.9);
            let write = |x: f32, text: &str, colour: Color32| {
                painter.text(at + vec2(x, 0.0), Align2::LEFT_TOP, text, font.clone(), colour.gamma_multiply(alpha));
            };
            write(0.0, name, Color32::GRAY);
            write(row * 7.5, value, Color32::WHITE);
        }
    }

    /// The photo's place, category, faces, place in a burst or similar group, and every score it has.
    fn scores(&self, photo: &Photo) -> Vec<(String, String)> {
        let place = ("Better than".to_owned(), format!("{:.0}% of photos", photo.rank * 100.0));
        let category = ("Category".to_owned(), photo.category.replace('_', " "));
        let scores = self.metrics.iter().zip(&photo.scores).filter(|(_, score)| !score.is_nan());
        let scores = scores.map(|(metric, score)| (metric.label.clone(), format!("{score:.1}")));
        let faces = photo.faces.map(|faces| ("Faces".to_owned(), faces.to_string()));
        let best = photo
            .best_of_group
            .map(|best| ("Best of its group".to_owned(), if best { "Yes" } else { "No" }.to_owned()));
        [place, category].into_iter().chain(faces).chain(best).chain(scores).collect()
    }

    fn draw_photo(&self, painter: &Painter, screen: Rect, shown: &Shown, alpha: f32) {
        let Some(textures) = self.textures.get(&shown.turn.photo) else { return };
        let (fit, focus) = (self.settings.fit, self.photos[shown.turn.photo].focus.unwrap_or((0.5, 0.5)));
        painter.rect_filled(screen, 0.0, Color32::BLACK.gamma_multiply(alpha));
        if fit == Fit::Blur {
            let backdrop = placed(textures.backdrop.resolution_vec2(), screen, true, focus);
            picture(painter, screen, &textures.backdrop, backdrop, 0.45, alpha);
        }
        let still = placed(textures.photo.resolution_vec2(), screen, fit == Fit::Crop, focus);
        let progress = (shown.seconds / (self.settings.seconds as f32 + FADE)).min(1.0);
        let zoomed = if shown.outwards { 1.0 - progress } else { progress };
        let scale = if self.settings.zoom { 1.0 + ZOOM * zoomed } else { 1.0 };
        let centre = still.min + still.size() * vec2(focus.0, focus.1);
        let moved = Rect::from_min_max(centre + (still.min - centre) * scale, centre + (still.max - centre) * scale);
        picture(painter, screen, &textures.photo, moved, 1.0, alpha);
    }

    fn draw_pair(&self, painter: &Painter, screen: Rect) {
        let Some((a, b)) = self.visible_pair() else { return };
        let (left, right) = screen.split_left_right_at_fraction(0.5);
        for (id, half) in [(a, left), (b, right)] {
            let texture = &self.textures[&id].photo;
            let area = half.shrink(screen.height() * 0.01);
            picture(painter, area, texture, placed(texture.resolution_vec2(), area, false, (0.5, 0.5)), 1.0, 1.0);
            self.draw_info(painter, half, id, None, 1.0);
        }
    }
}

fn find_photos(settings: &Settings, local: &Path, today: NaiveDate, send: impl Fn(Found)) -> io::Result<()> {
    let root = &settings.photo_folder;
    let disliked = ratings::disliked(local, root);
    let history = history::load(local);
    let with_history = |mut photos: Vec<Photo>| {
        for photo in &mut photos {
            photo.shown = history.get(&photo.path).copied();
        }
        photos
    };
    let scored = match library::read_scores(&root.join(SCORES_FILE)) {
        _ if !settings.facet => None,
        Ok(scored) => Some(scored),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some((metrics, photos)) = scored {
        let photos = with_history(library::choose(photos, &metrics, settings, &disliked));
        let order = library::show_order(&photos, settings, today);
        send(Found::Scored(metrics, photos, order));
    } else {
        library::walk(root, |photos| {
            let photos = with_history(library::choose(photos, &[], settings, &disliked));
            if !photos.is_empty() {
                send(Found::Photos(photos));
            }
        })?;
    }
    send(Found::Complete);
    Ok(())
}

/// The date and every folder from the photo folder down, such as "3 October 2011  |  Wedding  |  Guests".
fn caption(photo: &Photo, taken: Option<NaiveDate>) -> String {
    let date = photo.date.or(taken).map(|date| date.format("%-d %B %Y").to_string());
    let folders = photo.path.rsplit_once('/').into_iter().flat_map(|(folders, _)| folders.split('/'));
    date.into_iter().chain(folders.map(str::to_owned)).collect::<Vec<_>>().join("  |  ")
}

/// Where a picture of `size` goes in `area`: whole and centred, or covering it with `focus` as central as possible.
fn placed(size: Vec2, area: Rect, cover: bool, focus: (f32, f32)) -> Rect {
    let (across, down) = (area.width() / size.x, area.height() / size.y);
    let size = size * if cover { across.max(down) } else { across.min(down) };
    if !cover {
        return Rect::from_center_size(area.center(), size);
    }
    let wanted = area.center() - size * vec2(focus.0, focus.1);
    let corner = wanted.max(area.max - size).min(area.min);
    Rect::from_min_size(corner, size)
}

/// Draws a picture as a mesh, because plain image shapes snap to whole pixels and make a slow zoom jitter. Its edges
/// fade out over one pixel, so that they move smoothly too.
fn picture(painter: &Painter, clip: Rect, texture: &TextureHandle, rect: Rect, brightness: f32, alpha: f32) {
    let shade = (255.0 * brightness) as u8;
    let colour = Color32::from_rgb(shade, shade, shade).gamma_multiply(alpha);
    let whole = rect;
    let half_pixel = 0.5 / painter.ctx().pixels_per_point();
    let mut mesh = Mesh::with_texture(texture.id());
    for (rect, color) in [(rect.shrink(half_pixel), colour), (rect.expand(half_pixel), Color32::TRANSPARENT)] {
        for pos in [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()] {
            mesh.vertices.push(Vertex { pos, uv: ((pos - whole.min) / whole.size()).to_pos2(), color });
        }
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    for corner in 0..4 {
        let next = (corner + 1) % 4;
        mesh.add_triangle(corner, next, next + 4);
        mesh.add_triangle(corner, next + 4, corner + 4);
    }
    painter.with_clip_rect(clip).add(Shape::mesh(mesh));
}

/// White text on a soft dark glow, readable on any photo.
fn label(painter: &Painter, at: Pos2, align: Align2, text: &str, size: f32, alpha: f32) {
    if text.is_empty() {
        return;
    }
    let text =
        painter.layout_no_wrap(text.to_owned(), FontId::proportional(size), Color32::WHITE.gamma_multiply(alpha));
    let area = align.anchor_size(at, text.size());
    // One blurred shape. Many faint layers would each be rounded to the screen's colours and add up to a tint.
    let glow = RectShape::filled(area, size * 0.5, Color32::BLACK.gamma_multiply(alpha * 0.45)).with_blur_width(size);
    painter.add(glow);
    painter.galley(area.min, text, Color32::WHITE);
}

/// Lists the keys that do something in the current mode.
fn draw_help(painter: &Painter, screen: Rect, side_by_side: bool) {
    let title = ("Key", if side_by_side { "Side by side" } else { "Photos" });
    let keys = KEYS.iter().map(|(key, photos, pair)| (*key, if side_by_side { *pair } else { *photos }));
    let rows: Vec<_> = std::iter::once(title).chain(keys.filter(|(_, meaning)| !meaning.is_empty())).collect();
    let row = screen.height() * 0.045;
    let panel = Rect::from_center_size(screen.center(), vec2(row * 16.0, row * (rows.len() as f32 + 1.5)));
    painter.rect_filled(panel, row * 0.4, Color32::from_black_alpha(200));
    for (i, (key, meaning)) in rows.into_iter().enumerate() {
        let colour = if i == 0 { Color32::GRAY } else { Color32::WHITE };
        for (text, column) in [(key, 1.0), (meaning, 6.5)] {
            let at = pos2(panel.left() + row * column, panel.top() + row * (i as f32 + 1.25));
            painter.text(at, Align2::LEFT_CENTER, text, FontId::proportional(row * 0.55), colour);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use egui::vec2;
    use egui_kittest::{Harness, HarnessBuilder};
    use tempfile::TempDir;

    use super::*;
    use crate::loader::tests::jpeg;

    /// Four photos, scored ones among them, shown in order of score.
    fn library(change: impl Fn(&mut Settings)) -> (TempDir, Settings) {
        let folder = tempfile::tempdir().unwrap();
        let photos = folder.path().join("photos");
        for (name, width, height) in [
            ("Lake/wide.jpg", 1600, 900),
            ("Lake/tall.jpg", 600, 900),
            ("Party/one.jpg", 900, 600),
            ("Party/two.jpg", 900, 600),
            ("Party/three.jpg", 900, 600),
        ] {
            fs::create_dir_all(photos.join(name).parent().unwrap()).unwrap();
            fs::write(photos.join(name), jpeg(width, height)).unwrap();
        }
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(SCORES_FILE), photos.join(SCORES_FILE))
            .unwrap();
        let mut settings = Settings {
            photo_folder: photos,
            randomise: false,
            on_this_day: false,
            years_ago: false,
            ..Settings::default()
        };
        change(&mut settings);
        (folder, settings)
    }

    fn harness(
        folder: &TempDir,
        settings: Settings,
        builder: HarnessBuilder<Option<Show>>,
    ) -> Harness<'static, Option<Show>> {
        let local = folder.path().join("local");
        let mut harness = builder
            .with_size(vec2(1280.0, 720.0))
            .with_step_dt(0.1)
            .with_wait_for_pending_images(false)
            .build_ui_state(
                move |ui, show: &mut Option<Show>| {
                    let today = "2026-12-31".parse().unwrap();
                    show.get_or_insert_with(|| Show::new(settings.clone(), &local, today, ui.ctx())).ui(ui);
                },
                None,
            );
        until(&mut harness, |show| show.arrived || show.complete && show.photos.is_empty());
        harness
    }

    /// Runs frames until the background threads have delivered.
    fn until(harness: &mut Harness<Option<Show>>, done: impl Fn(&Show) -> bool) {
        for _ in 0..1000 {
            if harness.state().as_ref().is_some_and(&done) {
                return;
            }
            harness.step();
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the show did not get there");
    }

    fn press(harness: &mut Harness<Option<Show>>, key: Key) {
        harness.key_press(key);
        harness.step();
        harness.step();
    }

    fn showing(harness: &Harness<Option<Show>>) -> String {
        let show = harness.state().as_ref().unwrap();
        show.photos[show.shown.as_ref().unwrap().turn.photo].path.clone()
    }

    fn sent(folder: &TempDir, words: &str) -> bool {
        // The waiting file first, because lines move from it to the other.
        let mut lines = ratings::read_pending(&folder.path().join("local").join(ratings::PENDING)).unwrap();
        lines.extend(fs::read(folder.path().join("photos").join(ratings::RATINGS_FILE)).unwrap_or_default());
        String::from_utf8(lines).unwrap().contains(words)
    }

    #[test]
    fn photos_change_by_themselves_unless_paused() {
        let (folder, settings) = library(|settings| settings.seconds = 2);
        let mut harness = harness(&folder, settings, Harness::builder());
        assert_eq!(showing(&harness), "Lake/wide.jpg");
        until(&mut harness, |show| show.at == 1 && show.arrived);
        assert_eq!(showing(&harness), "Lake/tall.jpg");
        press(&mut harness, Key::Space);
        for _ in 0..50 {
            harness.step();
        }
        assert_eq!(showing(&harness), "Lake/tall.jpg");
        press(&mut harness, Key::ArrowRight);
        until(&mut harness, |show| show.arrived);
        assert_eq!(showing(&harness), "Party/one.jpg", "the other photo of the burst is left out");
        press(&mut harness, Key::ArrowLeft);
        until(&mut harness, |show| show.arrived);
        assert_eq!(showing(&harness), "Lake/tall.jpg");
        harness.run_steps(12);
        let seconds = harness.state().as_ref().unwrap().shown.as_ref().unwrap().seconds;
        assert!((FADE..FADE + 0.2).contains(&seconds), "the photo fades in and then stands still, not at {seconds}");
    }

    #[test]
    fn ratings_are_written_and_can_be_undone() {
        let (folder, settings) = library(|_| ());
        let mut harness = harness(&folder, settings, Harness::builder());
        for (key, words) in [
            (Key::ArrowUp, r#""action":"like","photo":"Lake/wide.jpg""#),
            (Key::ArrowDown, "dislike"),
            (Key::Num4, r#""stars":4"#),
            (Key::Z, "undo"),
        ] {
            assert!(!sent(&folder, words));
            press(&mut harness, key);
            assert!(sent(&folder, words), "{words}");
        }
        assert!(!harness.state().as_ref().unwrap().leaving);
    }

    #[test]
    fn any_other_key_ends_the_screensaver_but_not_the_viewer() {
        let (folder, settings) = library(|_| ());
        let mut harness = harness(&folder, settings, Harness::builder());
        press(&mut harness, Key::Enter);
        press(&mut harness, Key::X);
        assert!(!harness.state().as_ref().unwrap().leaving);
        harness.state_mut().as_mut().unwrap().mode = Mode::Screensaver;
        harness.state_mut().as_mut().unwrap().started = Instant::now();
        press(&mut harness, Key::AltLeft);
        assert!(!harness.state().as_ref().unwrap().leaving, "taking the keyboard sends a key");
        harness.state_mut().as_mut().unwrap().started -= OPENING;
        press(&mut harness, Key::X);
        assert!(harness.state().as_ref().unwrap().leaving);
    }

    #[test]
    fn a_held_key_rates_once() {
        let (folder, settings) = library(|_| {});
        let mut harness = harness(&folder, settings, Harness::builder());
        for _ in 0..3 {
            harness.key_down(Key::ArrowDown);
            harness.step();
        }
        assert_eq!(harness.state().as_ref().unwrap().undoable.len(), 1);
    }

    #[test]
    fn a_still_photo_changes_on_time() {
        let (folder, settings) = library(|settings| settings.zoom = false);
        let mut harness = harness(&folder, settings, Harness::builder());
        harness.run_steps(15);
        // As outside of tests, where the prediction is one frame of the screen and not the time since the last one.
        let seconds =
            |harness: &Harness<Option<Show>>| harness.state().as_ref().unwrap().shown.as_ref().unwrap().seconds;
        let before = seconds(&harness);
        harness.input_mut().predicted_dt = 1.0 / 60.0;
        harness.input_mut().time = Some(harness.ctx.input(|input| input.time) + 0.1);
        harness.step();
        assert!(seconds(&harness) - before > 0.09);
    }

    #[test]
    fn mouse_movement_ends_the_screensaver() {
        let (folder, settings) = library(|_| ());
        let mut harness = harness(&folder, settings, Harness::builder());
        harness.hover_at(pos2(100.0, 100.0));
        harness.step();
        harness.hover_at(pos2(500.0, 100.0));
        harness.step();
        assert!(!harness.state().as_ref().unwrap().leaving, "the first second is ignored");
        harness.state_mut().as_mut().unwrap().started -= Duration::from_secs(2);
        harness.hover_at(pos2(504.0, 100.0));
        harness.step();
        assert!(!harness.state().as_ref().unwrap().leaving, "a nudge is ignored");
        harness.set_size(Vec2::new(900.0, 500.0));
        harness.hover_at(pos2(560.0, 100.0));
        harness.step();
        assert!(!harness.state().as_ref().unwrap().leaving, "a change of the display is ignored");
        harness.state_mut().as_mut().unwrap().started -= Duration::from_secs(2);
        harness.hover_at(pos2(540.0, 100.0));
        harness.step();
        assert!(harness.state().as_ref().unwrap().leaving);
    }

    #[test]
    fn two_photos_can_be_compared() {
        let (folder, settings) = library(|_| ());
        let mut harness = harness(&folder, settings, Harness::builder());
        press(&mut harness, Key::C);
        until(&mut harness, |show| show.visible_pair().is_some());
        harness.key_down(Key::ArrowLeft);
        harness.run_steps(8);
        assert!(!sent(&folder, "winner"), "the key is still down");
        harness.key_up(Key::ArrowLeft);
        harness.run_steps(2);
        assert!(sent(&folder, r#""winner":"photo""#));
        until(&mut harness, |show| show.pair == 1 && show.visible_pair().is_some());
        press(&mut harness, Key::Z);
        assert!(sent(&folder, "undo"));
        assert_eq!(harness.state().as_ref().unwrap().pair, 0);
        press(&mut harness, Key::Escape);
        assert_eq!(harness.state().as_ref().unwrap().mode, Mode::Viewer);
    }

    #[test]
    fn missing_photos_are_skipped() {
        let (folder, settings) = library(|_| ());
        fs::remove_file(folder.path().join("photos/Lake/wide.jpg")).unwrap();
        fs::write(folder.path().join("photos/Lake/tall.jpg"), b"damaged").unwrap();
        let harness = harness(&folder, settings, Harness::builder());
        assert_eq!(showing(&harness), "Party/one.jpg");
    }

    #[test]
    fn photos_without_scores_are_all_shown() {
        let (folder, settings) = library(|settings| settings.seconds = 1);
        fs::remove_file(folder.path().join("photos").join(SCORES_FILE)).unwrap();
        let mut harness = harness(&folder, settings, Harness::builder());
        let mut seen = HashSet::new();
        for turn in 0..5 {
            until(&mut harness, |show| show.at == turn && show.arrived);
            seen.insert(showing(&harness));
        }
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn a_caption_names_every_folder() {
        let photo = |path: &str| {
            let mut photo = Photo::default();
            (photo.path, photo.date) = (path.into(), "2011-10-03".parse().ok());
            photo
        };
        assert_eq!(caption(&photo("Wedding/Guests/a.jpg"), None), "3 October 2011  |  Wedding  |  Guests");
        assert_eq!(caption(&photo("a.jpg"), None), "3 October 2011");
    }

    #[test]
    fn details_come_in_turn() {
        let (folder, settings) = library(|_| ());
        let mut harness = harness(&folder, settings, Harness::builder());
        for info in [Info::Caption, Info::Camera, Info::Scores, Info::Nothing] {
            press(&mut harness, Key::I);
            assert_eq!(harness.state().as_ref().unwrap().info, info);
        }
        let show = harness.state().as_ref().unwrap();
        let scores = show.scores(&show.photos[show.order[0].photo]);
        assert_eq!(scores[3], ("Aggregate Score".to_owned(), "9.0".to_owned()));
        assert_eq!(show.textures[&show.order[0].photo].details, [("Size".to_owned(), "1600 x 900".to_owned())]);
    }

    #[test]
    fn comparing_works_before_all_photos_are_found_and_without_scores() {
        let (folder, settings) = library(|settings| settings.facet = false);
        let mut harness = harness(&folder, settings, Harness::builder());
        harness.state_mut().as_mut().unwrap().complete = false;
        press(&mut harness, Key::C);
        until(&mut harness, |show| show.visible_pair().is_some());
        assert!(harness.state().as_ref().unwrap().metrics.is_empty(), "the scores file is ignored");
    }

    /// Where the photo's left edge and its middle, where red turns to blue, are drawn along the middle row.
    fn edges(harness: &mut Harness<Option<Show>>) -> (f32, f32) {
        let image = harness.render().unwrap();
        let row: Vec<[f32; 3]> =
            (0..image.width()).map(|x| image.get_pixel(x, 360).0).map(|p| [p[0], p[1], p[2]].map(f32::from)).collect();
        let red: f32 = row.iter().map(|p| p[0] / 220.0).sum();
        let blue: f32 = row.iter().map(|p| p[2] / 220.0).sum();
        // On black, the sums are the widths of the two halves, parts of pixels included.
        (640.0 - red, 640.0 + blue)
    }

    #[test]
    fn a_zoom_moves_by_parts_of_a_pixel() {
        let (folder, settings) = library(|settings| (settings.fit, settings.seconds) = (Fit::Bars, 100));
        let mut harness = harness(&folder, settings, Harness::builder().wgpu());
        press(&mut harness, Key::ArrowRight);
        until(&mut harness, |show| show.arrived);
        press(&mut harness, Key::Space);
        let mut last = None;
        for step in 0..20 {
            if let Some(shown) = &mut harness.state_mut().as_mut().unwrap().shown {
                (shown.seconds, shown.outwards) = (20.0 + step as f32 * 0.5, false);
            }
            harness.state_mut().as_mut().unwrap().symbol = None;
            harness.step();
            let now = edges(&mut harness);
            if let Some((left, right)) = last.replace(now) {
                // The photo is 480 wide and grows by 8% in 101 seconds, so each side moves 0.095 per half second.
                for moved in [left - now.0, now.1 - right] {
                    assert!((0.03..0.17).contains(&moved), "moved {moved} pixels in step {step}");
                }
            }
        }
    }

    /// Draws every screen to `temp/`, to be looked at: `cargo test pictures -- --ignored`.
    #[test]
    #[ignore = "makes pictures for a person to look at"]
    fn pictures() {
        fs::create_dir_all("temp").unwrap();
        for (name, fit, keys) in [
            ("blur", Fit::Blur, &[Key::ArrowRight, Key::I][..]),
            ("crop", Fit::Crop, &[Key::ArrowRight]),
            ("like", Fit::Bars, &[Key::ArrowUp]),
            ("dislike", Fit::Bars, &[Key::ArrowDown]),
            ("stars", Fit::Bars, &[Key::Num4]),
            ("pause", Fit::Bars, &[Key::Space]),
            ("undo", Fit::Bars, &[Key::Num1, Key::Z]),
            ("help", Fit::Blur, &[Key::H]),
            ("camera", Fit::Blur, &[Key::I, Key::I]),
            ("scores", Fit::Blur, &[Key::I, Key::I, Key::I]),
            ("viewer", Fit::Blur, &[Key::Enter]),
            ("pair", Fit::Blur, &[Key::I, Key::C]),
            ("choice", Fit::Blur, &[Key::C, Key::ArrowRight]),
            ("pair help", Fit::Blur, &[Key::C, Key::H]),
        ] {
            let (folder, settings) = library(|settings| settings.fit = fit);
            let mut harness = harness(&folder, settings, Harness::builder().wgpu());
            for _ in 0..12 {
                harness.step();
            }
            for key in keys {
                press(&mut harness, *key);
                until(&mut harness, |show| {
                    show.arrived && (show.mode != Mode::SideBySide || show.visible_pair().is_some())
                });
            }
            for _ in 0..if keys.contains(&Key::ArrowRight) { 12 } else { 1 } {
                harness.step();
            }
            harness.render().unwrap().save(format!("temp/{name}.png")).unwrap();
        }
    }
}
