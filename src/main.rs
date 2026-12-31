//! A screensaver that shows your best photos and lets you rate them.

#![windows_subsystem = "windows"]

mod config;
mod history;
mod library;
mod loader;
#[cfg(windows)]
mod preview;
mod ratings;
mod scan_env;
mod settings;
mod show;

use std::fs::{self, File};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, panic, process, thread};

use eframe::egui_wgpu::WgpuSetup;
use eframe::wgpu::Backends;
use eframe::{App, Frame, NativeOptions};
use egui::{Color32, Context, CursorIcon, Ui, ViewportBuilder, ViewportCommand, ViewportId};

use config::Config;
use scan_env::ScanEnv;
use settings::{LOG_FILE, Settings};
use show::{OPENING, Show};
use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};

const NAME: &str = "Photos Screensaver";
/// Time for the window to disappear before the program ends.
const HIDE: Duration = Duration::from_millis(100);
/// Mouse movement on a black screen, in points, that a nudged table does not cause.
const MOVEMENT_PER_FRAME: f32 = 3.0;

struct ShowWindow {
    show: Show,
    /// Screens other than the one with the photos, by number. None until the first frame.
    other_screens: Option<Vec<usize>>,
    /// Whether the user moved or clicked the mouse on one of the black screens.
    disturbed: Arc<AtomicBool>,
    opened: Instant,
}

impl ShowWindow {
    /// Keeps the other screens black.
    fn cover_other_screens(&mut self, ctx: &Context, frame: &Frame) {
        let screens = self.other_screens.get_or_insert_with(|| {
            let Some(window) = frame.winit_window() else { return Vec::new() };
            let ours = window.current_monitor();
            window
                .available_monitors()
                .enumerate()
                .filter(|(_, screen)| Some(screen) != ours.as_ref())
                .map(|(i, _)| i)
                .collect()
        });
        for screen in screens {
            let builder = ViewportBuilder::default()
                .with_title(NAME)
                .with_monitor(*screen)
                .with_active(false)
                .with_taskbar(false);
            let disturbed = self.disturbed.clone();
            ctx.show_viewport_deferred(ViewportId::from_hash_of(*screen), builder, move |ui, _| {
                ui.ctx().set_cursor_icon(CursorIcon::None);
                ui.painter().rect_filled(ui.ctx().viewport_rect(), 0.0, Color32::BLACK);
                if ui.input(|input| input.pointer.any_pressed() || input.pointer.delta().length() > MOVEMENT_PER_FRAME)
                {
                    disturbed.store(true, Ordering::Relaxed);
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
            });
        }
    }

    /// Hides every window first, then ends without waiting for reads that a slow or lost share still holds up.
    fn leave(&self, ctx: &Context) {
        for screen in self.other_screens.iter().flatten() {
            ctx.send_viewport_cmd_to(ViewportId::from_hash_of(*screen), ViewportCommand::Visible(false));
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        thread::spawn(|| {
            thread::sleep(HIDE);
            process::exit(0);
        });
    }
}

impl App for ShowWindow {
    fn ui(&mut self, ui: &mut Ui, frame: &mut Frame) {
        self.cover_other_screens(ui.ctx(), frame);
        // A black window can take the keyboard while it opens.
        if self.opened.elapsed() < OPENING / 2 && !ui.input(|input| input.focused) {
            ui.ctx().send_viewport_cmd(ViewportCommand::Focus);
        }
        self.show.ui(ui);
        if self.disturbed.swap(false, Ordering::Relaxed) {
            self.show.disturb("the mouse on a black screen");
        }
        if self.show.leaving {
            self.leave(ui.ctx());
        }
    }
}

/// The show without any input, inside another window.
#[cfg(windows)]
struct PreviewWindow {
    show: Show,
    parent: isize,
}

#[cfg(windows)]
impl App for PreviewWindow {
    fn ui(&mut self, ui: &mut Ui, frame: &mut Frame) {
        preview::attach(frame, self.parent);
        ui.input_mut(|input| input.events.clear());
        self.show.ui(ui);
        ui.ctx().set_cursor_icon(CursorIcon::Default);
    }
}

/// Shows the photos inside the window with the number `parent`.
#[cfg(windows)]
fn show_preview(parent: isize, settings: Settings, local: PathBuf) -> eframe::Result {
    preview::end_with(parent);
    let viewport = window(NAME).with_decorations(false).with_active(false).with_taskbar(false);
    let today = chrono::Local::now().date_naive();
    eframe::run_native(
        NAME,
        options(viewport),
        Box::new(move |cc| {
            Ok(Box::new(PreviewWindow { show: Show::new(settings, &local, today, &cc.egui_ctx), parent }))
        }),
    )
}

struct ConfigWindow(Config);

impl App for ConfigWindow {
    fn ui(&mut self, ui: &mut Ui, _: &mut Frame) {
        self.0.ui(ui);
        if self.0.start {
            self.0.start = false;
            if let Ok(program) = env::current_exe() {
                let _ = process::Command::new(program).arg("/s").spawn();
            }
        }
    }
}

/// Starts a new log for this show. A show without one still works.
fn start_log(folder: &Path) {
    let ours = ConfigBuilder::new().add_filter_allow_str(env!("CARGO_CRATE_NAME")).set_time_format_rfc3339().build();
    let file = fs::create_dir_all(folder).and_then(|()| File::create(folder.join(LOG_FILE)));
    if let Ok(file) = file {
        let _ = WriteLogger::init(LevelFilter::Info, ours, file);
        panic::set_hook(Box::new(|panic| log::error!("{panic}")));
    }
}

/// A window with the program's name and icon.
fn window(title: impl Into<String>) -> ViewportBuilder {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("the icon is a PNG file");
    ViewportBuilder::default().with_title(title).with_icon(icon)
}

/// Options for a window. Windows draws with DirectX, because Vulkan drivers may take over the whole display for a full
/// screen window, which turns it black for seconds and can switch HDR.
fn options(viewport: ViewportBuilder) -> NativeOptions {
    let mut options = NativeOptions { viewport, ..NativeOptions::default() };
    if cfg!(windows)
        && let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup
    {
        setup.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::DX12);
    }
    options
}

fn main() -> eframe::Result {
    // Windows starts a screensaver with /s to show it, /c to change its settings and /p for a tiny preview.
    let request = env::args().nth(1).unwrap_or_default().to_lowercase();
    let request = request.trim_start_matches(['/', '-']);
    let local = settings::folder();
    let (settings, error) = match Settings::load(&local) {
        Ok(settings) => (settings, None),
        Err(e) => (Settings::default(), Some(format!("The saved settings cannot be read: {e}"))),
    };
    if request.starts_with('p') {
        // Windows adds the number of the window to draw in.
        #[cfg(windows)]
        if let Some(parent) = env::args().nth(2).and_then(|number| number.parse().ok()) {
            return show_preview(parent, settings, local);
        }
        return Ok(());
    }
    if request.starts_with('s') && !settings.photo_folder.as_os_str().is_empty() {
        start_log(&local);
        log::info!("showing {}", settings.photo_folder.display());
        let viewport = window(NAME).with_fullscreen(true).with_decorations(false);
        let today = chrono::Local::now().date_naive();
        let result = eframe::run_native(
            NAME,
            options(viewport),
            Box::new(move |cc| {
                if let Some(graphics) = &cc.wgpu_render_state {
                    let info = graphics.adapter.get_info();
                    log::info!("drawing with {} and {:?}, driver {}", info.name, info.backend, info.driver_info);
                }
                let show = Show::new(settings, &local, today, &cc.egui_ctx);
                Ok(Box::new(ShowWindow {
                    show,
                    other_screens: None,
                    disturbed: Arc::default(),
                    opened: Instant::now(),
                }))
            }),
        );
        if let Err(e) = &result {
            log::error!("cannot draw: {e}");
        }
        return result;
    }
    let viewport = window(format!("{NAME} settings")).with_inner_size([680.0, 760.0]);
    let options = NativeOptions { centered: true, ..options(viewport) };
    eframe::run_native(
        NAME,
        options,
        Box::new(move |cc| {
            Ok(Box::new(ConfigWindow(Config::new(settings, local, ScanEnv::find(), error, &cc.egui_ctx))))
        }),
    )
}
