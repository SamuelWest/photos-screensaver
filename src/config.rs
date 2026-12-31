//! The settings window.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::{io, thread};

use egui::{Button, CentralPanel, Checkbox, DragValue, Grid, Label, ScrollArea, Ui, ViewportCommand};

use crate::library::{self, Metric, SCORES_FILE};
use crate::ratings::RATINGS_FILE;
use crate::scan_env::{self, ScanEnv};
use crate::settings::{Fit, LOG_FILE, Settings};

pub struct Config {
    settings: Settings,
    local: PathBuf,
    /// None when the scripts for Facet are not there.
    scan_env: Option<ScanEnv>,
    /// Whether the Facet folder holds Facet, as far as known.
    facet_found: bool,
    checking: Option<mpsc::Receiver<bool>>,
    metrics: Vec<Metric>,
    /// What was found in the photo folder.
    status: String,
    reading: Option<mpsc::Receiver<io::Result<Vec<Metric>>>>,
    /// Whether the photo folder cannot be opened.
    unreadable: bool,
    error: Option<String>,
    /// Set by "Save and start".
    pub start: bool,
    pub done: bool,
}

/// Reads the scores file's metrics, or none when the folder is there without one.
fn look_in(folder: &Path) -> io::Result<Vec<Metric>> {
    match library::read_metrics(&folder.join(SCORES_FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::read_dir(folder).map(|_| Vec::new()),
        found => found,
    }
}

/// Opens a text file for the user. Returns what went wrong, or `missing` if there is no such file.
fn open_text(file: &Path, missing: &str) -> Option<String> {
    if !file.exists() {
        return Some(missing.into());
    }
    // Windows has no program for .jsonl files.
    let opened = if cfg!(windows) { open::with_detached(file, "notepad") } else { open::that_detached(file) };
    opened.err().map(|e| format!("Cannot open {}: {e}", file.display()))
}

impl Config {
    pub fn new(
        settings: Settings,
        local: PathBuf,
        scan_env: Option<ScanEnv>,
        error: Option<String>,
        ctx: &egui::Context,
    ) -> Self {
        let mut config = Self {
            settings,
            local,
            scan_env,
            facet_found: true,
            checking: None,
            metrics: Vec::new(),
            status: String::new(),
            reading: None,
            unreadable: false,
            error,
            start: false,
            done: false,
        };
        config.read_folder(ctx);
        config.check_facet(ctx);
        config
    }

    /// Looks into the Facet folder in the background, because a folder on a lost network share answers late.
    fn check_facet(&mut self, ctx: &egui::Context) {
        let Some(env) = &self.scan_env else { return };
        let (sender, checking) = mpsc::channel();
        let (folder, ctx) = (env.facet_folder.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = sender.send(scan_env::is_facet(&folder));
            ctx.request_repaint();
        });
        self.checking = Some(checking);
    }

    fn read_folder(&mut self, ctx: &egui::Context) {
        if self.settings.photo_folder.as_os_str().is_empty() {
            self.status = "Choose the folder that holds your photos".into();
            return;
        }
        self.unreadable = false;
        self.status = "Looking for scores...".into();
        let (sender, reading) = mpsc::channel();
        let (folder, ctx) = (self.settings.photo_folder.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = sender.send(look_in(&folder));
            ctx.request_repaint();
        });
        self.reading = Some(reading);
    }

    fn collect(&mut self) {
        if let Some(found) = self.checking.as_ref().and_then(|checking| checking.try_recv().ok()) {
            (self.facet_found, self.checking) = (found, None);
        }
        let Some(found) = self.reading.as_ref().and_then(|reading| reading.try_recv().ok()) else { return };
        self.reading = None;
        self.status = match &found {
            Ok(metrics) if metrics.is_empty() => format!("No {SCORES_FILE} in this folder"),
            Ok(metrics) => format!("Found {} kinds of score", metrics.len()),
            Err(e) => format!("Cannot open this folder: {e}"),
        };
        self.unreadable = found.is_err();
        self.metrics = found.unwrap_or_default();
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        self.collect();
        let zoom = ui.input(|input| input.zoom_delta());
        self.settings.text_size = (self.settings.text_size * zoom).clamp(0.5, 3.0);
        ui.ctx().set_zoom_factor(self.settings.text_size);
        CentralPanel::default().show(ui, |ui| {
            ScrollArea::both().max_height(ui.available_height() - 60.0).show(ui, |ui| {
                Grid::new("settings").num_columns(2).spacing([24.0, 12.0]).show(ui, |ui| self.rows(ui));
            });
            ui.separator();
            ui.horizontal(|ui| {
                let ready = !self.settings.photo_folder.as_os_str().is_empty();
                let save = ui.add_enabled(ready, Button::new("Save")).clicked();
                let start = ui.add_enabled(ready, Button::new("Save and start")).clicked();
                if save || start {
                    let scan_env = self.scan_env.as_ref().map(|env| env.save(&self.settings.photo_folder));
                    match self.settings.save(&self.local).and(scan_env.unwrap_or(Ok(()))) {
                        Ok(()) => (self.start, self.done) = (start, true),
                        Err(e) => self.error = Some(format!("Could not save: {e}")),
                    }
                }
                self.done |= ui.button("Cancel").clicked();
                if ui.button("Open log").clicked() {
                    self.error = open_text(&self.local.join(LOG_FILE), "There is no log until a show has run");
                }
                if ui.button("Open ratings").clicked() {
                    let file = self.settings.photo_folder.join(RATINGS_FILE);
                    self.error = open_text(&file, "There are no ratings in the photo folder yet");
                }
            });
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
        if self.done {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn rows(&mut self, ui: &mut Ui) {
        let title = ui.label("Photo folder");
        ui.vertical(|ui| {
            if folder_field(ui, title.id, &mut self.settings.photo_folder) {
                self.read_folder(ui.ctx());
            }
            if self.unreadable {
                ui.colored_label(ui.visuals().error_fg_color, &self.status);
            } else {
                ui.weak(&self.status);
            }
        });
        ui.end_row();

        let found = !self.metrics.is_empty();
        if let Some(env) = &mut self.scan_env {
            let title = ui.label("Facet folder");
            let changed = ui.vertical(|ui| {
                let changed = folder_field(ui, title.id, &mut env.facet_folder);
                if !self.facet_found {
                    ui.colored_label(ui.visuals().error_fg_color, "There is no facet.py in this folder");
                } else {
                    ui.weak("For scoring photos. After a change, run Create or update task.cmd in scripts/facet");
                }
                changed
            });
            if changed.inner {
                self.check_facet(ui.ctx());
            }
            ui.end_row();
        }
        ui.label("Facet scores");
        ui.vertical(|ui| {
            ui.add_enabled(found, Checkbox::new(&mut self.settings.facet, "Use them to choose and order photos"));
            if !found || !self.settings.facet {
                ui.weak("Photos play in random order");
            }
        });
        ui.end_row();
        let scored = found && self.settings.facet;
        ui.add_enabled(scored, Label::new("Sideways photos"));
        ui.add_enabled(scored, Checkbox::new(&mut self.settings.fix_rotation, "Turn them upright, judged by faces"));
        ui.end_row();
        ui.add_enabled(scored, Label::new("Best photos have"));
        ui.add_enabled_ui(scored, |ui| ui.vertical(|ui| self.priorities(ui)));
        ui.end_row();

        let settings = &mut self.settings;
        ui.add_enabled(scored, Label::new("Order"));
        ui.add_enabled_ui(scored, |ui| {
            ui.vertical(|ui| {
                ui.radio_value(&mut settings.randomise, true, "Random, with better photos more often");
                ui.radio_value(&mut settings.randomise, false, "Best first");
            })
        });
        ui.end_row();
        ui.add_enabled(scored, Label::new("Memories"));
        ui.add_enabled_ui(scored, |ui| ui.vertical(|ui| memories(ui, settings)));
        ui.end_row();

        number(ui, "Seconds per photo", &mut settings.seconds, 2..=3600);
        ui.label("Movement");
        ui.checkbox(&mut settings.zoom, "Slow zoom towards faces or the subject");
        ui.end_row();
        ui.label("Around the photo");
        ui.horizontal(|ui| {
            for (fit, name) in
                [(Fit::Blur, "Blurred background"), (Fit::Bars, "Black bars"), (Fit::Crop, "None, crop to fill")]
            {
                ui.radio_value(&mut settings.fit, fit, name);
            }
        });
        ui.end_row();
        ui.label("Captions");
        ui.checkbox(&mut settings.captions, "Show the date and folders");
        ui.end_row();
        ui.label("Folders to skip");
        ui.vertical(|ui| self.skipped_folders(ui));
        ui.end_row();
        let settings = &mut self.settings;
        number(ui, "Photos loaded ahead", &mut settings.ahead, 1..=20);
        number(ui, "Photos kept behind", &mut settings.behind, 0..=20);
    }

    /// The scores that decide which photos are best, in an order the user can drag.
    fn priorities(&mut self, ui: &mut Ui) {
        let chosen = &mut self.settings.priorities;
        let name = |column: &str| {
            self.metrics
                .iter()
                .find(|metric| metric.column == column)
                .map_or(column, |metric| metric.label.as_str())
                .to_owned()
        };
        if chosen.is_empty() {
            ui.weak(match self.metrics.first() {
                Some(first) => format!("High {}, until you add others", first.label),
                None => "Needs a scores file".into(),
            });
        }
        let (mut moved, mut removed) = (None, None);
        for (i, column) in chosen.iter().enumerate() {
            let row = ui.horizontal(|ui| {
                ui.dnd_drag_source(ui.scope_id().with(column), i, |ui| {
                    ui.label(format!("☰  {}. High {}", i + 1, name(column)));
                });
                if ui.small_button("❌").on_hover_text("Remove").clicked() {
                    removed = Some(i);
                }
            });
            if let Some(from) = row.response.dnd_release_payload::<usize>() {
                moved = Some((*from, i));
            }
        }
        if let Some((from, to)) = moved {
            let column = chosen.remove(from);
            chosen.insert(to, column);
        }
        if let Some(i) = removed {
            chosen.remove(i);
        }
        ui.add_enabled_ui(!self.metrics.is_empty(), |ui| {
            ui.menu_button("Add a score...", |ui| {
                for metrics in self.metrics.chunk_by(|a, b| a.group == b.group) {
                    ui.menu_button(&metrics[0].group, |ui| {
                        for metric in metrics {
                            let priorities = &mut self.settings.priorities;
                            let new = !priorities.contains(&metric.column);
                            if ui.add_enabled(new, Button::new(&metric.label)).clicked() {
                                priorities.push(metric.column.clone());
                            }
                        }
                    });
                }
            });
        });
    }

    fn skipped_folders(&mut self, ui: &mut Ui) {
        let settings = &mut self.settings;
        let mut removed = None;
        for (i, folder) in settings.skip_folders.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(folder);
                if ui.small_button("❌").on_hover_text("Remove").clicked() {
                    removed = Some(i);
                }
            });
        }
        if let Some(i) = removed {
            settings.skip_folders.remove(i);
        }
        if ui.button("Add a folder...").clicked()
            && let Some(folder) = rfd::FileDialog::new().set_directory(&settings.photo_folder).pick_folder()
        {
            match folder.strip_prefix(&settings.photo_folder) {
                Ok(inside) if !inside.as_os_str().is_empty() => {
                    let names: Vec<_> = inside.iter().map(|name| name.to_string_lossy()).collect();
                    settings.skip_folders.push(names.join("/"));
                    self.error = None;
                }
                _ => self.error = Some("Choose a folder inside the photo folder".into()),
            }
        }
    }
}

/// A box for a folder's path, with a button to choose one. Returns whether the folder changed.
fn folder_field(ui: &mut Ui, title: egui::Id, folder: &mut PathBuf) -> bool {
    ui.horizontal(|ui| {
        let mut text = folder.display().to_string();
        let field = ui.text_edit_singleline(&mut text).labelled_by(title);
        // Spaces at the end stay until the name is finished, because more may follow.
        let trim = field.lost_focus() && text.trim() != text;
        let typed = field.changed() || trim;
        if typed {
            // "Copy as path" in Windows adds quotes.
            let text = text.trim_matches('"');
            *folder = if trim { text.trim() } else { text }.into();
        }
        let chosen = ui.button("Browse...").clicked().then(|| rfd::FileDialog::new().pick_folder()).flatten();
        let changed = typed || chosen.is_some();
        if let Some(chosen) = chosen {
            *folder = chosen;
        }
        changed
    })
    .inner
}

/// Which memories to show, and how often.
fn memories(ui: &mut Ui, settings: &mut Settings) {
    ui.checkbox(&mut settings.on_this_day, "On this day");
    ui.checkbox(&mut settings.years_ago, "Years ago this week");
    ui.add_enabled_ui(settings.on_this_day || settings.years_ago, |ui| {
        ui.radio_value(&mut settings.memories_every, 0, "Only as the first photos");
        ui.horizontal(|ui| {
            let again = settings.memories_every > 0;
            if ui.radio(again, "Also every").clicked() && !again {
                settings.memories_every = 20;
            }
            let mut every = if again { settings.memories_every } else { 20 };
            let field = DragValue::new(&mut every).range(2..=1000).suffix(" photos");
            if ui.add_enabled(again, field).on_hover_text("Drag, or click to type").changed() {
                settings.memories_every = every;
            }
        });
    });
}

fn number<N: egui::emath::Numeric>(ui: &mut Ui, name: &str, value: &mut N, range: std::ops::RangeInclusive<N>) {
    let title = ui.label(name);
    ui.add(DragValue::new(value).range(range)).labelled_by(title.id);
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use egui_kittest::{Harness, HarnessBuilder};

    use super::*;

    /// The settings window for the sample scores file, once it has read the file.
    fn window(local: &Path) -> Harness<'static, Option<Config>> {
        window_from(Harness::builder(), local)
    }

    fn window_from(builder: HarnessBuilder<Option<Config>>, local: &Path) -> Harness<'static, Option<Config>> {
        let photos = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let settings = Settings {
            photo_folder: photos,
            priorities: vec!["sharpness".into(), "aggregate".into()],
            ..Settings::default()
        };
        let local = local.to_owned();
        let builder = builder.with_size([680.0, 760.0]);
        let mut window = builder.build_ui_state(
            move |ui, config: &mut Option<Config>| {
                config
                    .get_or_insert_with(|| {
                        let scan_env = Some(ScanEnv::read(local.join(".env")));
                        Config::new(settings.clone(), local.clone(), scan_env, None, ui.ctx())
                    })
                    .ui(ui);
            },
            None,
        );
        while window.state().as_ref().is_none_or(|config| config.reading.is_some() || config.checking.is_some()) {
            window.step();
            thread::sleep(std::time::Duration::from_millis(5));
        }
        window.run();
        window
    }

    #[test]
    fn a_pasted_folder_is_checked_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let mut window = window(folder.path());
        for (text, status) in [("missing", "Cannot open this folder"), ("", "No facet-scores.parquet in this folder")] {
            let pasted = format!("\"{}\"", folder.path().join(text).display());
            window.get_by_label("Photo folder").focus();
            window.run();
            window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
            window.event(egui::Event::Paste(pasted));
            window.step();
            while window.state().as_ref().unwrap().reading.is_some() {
                window.step();
            }
            window.run();
            window.get_by_label_contains(status);
        }
        assert_eq!(window.state().as_ref().unwrap().settings.photo_folder, folder.path().join(""));
    }

    #[test]
    fn a_folder_with_spaces_can_be_typed() {
        let folder = tempfile::tempdir().unwrap();
        let mut window = window(folder.path());
        window.get_by_label("Photo folder").focus();
        window.run();
        window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        for letter in "My Photos ".chars() {
            window.event(egui::Event::Text(letter.into()));
            window.step();
        }
        assert_eq!(window.state().as_ref().unwrap().settings.photo_folder, Path::new("My Photos "));
        window.get_by_label("Facet folder").focus();
        window.run_steps(3);
        assert_eq!(window.state().as_ref().unwrap().settings.photo_folder.as_os_str(), "My Photos");
    }

    #[test]
    fn the_facet_folder_is_saved_for_the_scripts() {
        let folder = tempfile::tempdir().unwrap();
        let env = folder.path().join(".env");
        std::fs::write(&env, "# Mine\nFACET_FOLDER=old\n").unwrap();
        let mut window = window(folder.path());
        window.get_by_label("There is no facet.py in this folder");
        std::fs::write(folder.path().join("facet.py"), "").unwrap();
        window.get_by_label("Facet folder").focus();
        window.run();
        window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        window.event(egui::Event::Paste(folder.path().display().to_string()));
        window.step();
        while window.state().as_ref().unwrap().checking.is_some() {
            window.step();
        }
        window.run();
        assert!(window.query_by_label("There is no facet.py in this folder").is_none());
        window.get_by_label("Save").click();
        window.run_steps(3);
        let photos = window.state().as_ref().unwrap().settings.photo_folder.display().to_string();
        let saved = std::fs::read_to_string(env).unwrap();
        assert_eq!(saved, format!("# Mine\nFACET_FOLDER={}\nPHOTO_FOLDER={photos}\n", folder.path().display()));
    }

    #[test]
    fn ctrl_and_scroll_change_the_text_size() {
        let folder = tempfile::tempdir().unwrap();
        let mut window = window(folder.path());
        window.event(egui::Event::Zoom(1.5));
        window.run();
        assert_eq!(window.state().as_ref().unwrap().settings.text_size, 1.5);
    }

    #[test]
    fn changes_are_saved() {
        let local = tempfile::tempdir().unwrap();
        let mut window = window(local.path());
        window.get_by_label("Found 2 kinds of score");
        window.get_by_label("Also every").click();
        window.run();
        window.get_by_label_contains("High Sharpness");
        window.get_by_label("Show the date and folders").click();
        window.run();
        window.get_by_label("Save").click();
        window.run_steps(3);
        let saved = Settings::load(local.path()).unwrap();
        assert!(saved.captions);
        assert_eq!(saved.memories_every, 20);
        assert_eq!(saved, window.state().as_ref().unwrap().settings);
    }

    #[test]
    fn scores_can_be_dragged_into_order() {
        let local = tempfile::tempdir().unwrap();
        let mut window = window(local.path());
        let from = window.get_by_label_contains("2. High").rect().center();
        let to = window.get_by_label_contains("1. High").rect().center();
        window.drag_at(from);
        window.step();
        window.hover_at(to);
        window.run_steps(3);
        window.drop_at(to);
        window.run_steps(3);
        assert_eq!(window.state().as_ref().unwrap().settings.priorities, ["aggregate", "sharpness"]);
    }

    /// Draws the window to `temp/`, to be looked at: `cargo test pictures -- --ignored`.
    #[test]
    #[ignore = "makes pictures for a person to look at"]
    fn pictures() {
        let local = tempfile::tempdir().unwrap();
        std::fs::create_dir_all("temp").unwrap();
        window_from(Harness::builder().wgpu(), local.path()).render().unwrap().save("temp/settings.png").unwrap();
    }
}
