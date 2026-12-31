//! The user's settings, kept in the system's normal settings folder.

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

/// What the last show reported, in the settings folder.
pub const LOG_FILE: &str = "log.txt";

/// What fills the screen around a photo of another shape.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    Blur,
    Bars,
    Crop,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub photo_folder: PathBuf,
    pub seconds: u32,
    pub zoom: bool,
    /// Score columns, most important first. Empty means the first score in the file.
    pub priorities: Vec<String>,
    pub randomise: bool,
    pub ahead: usize,
    pub behind: usize,
    pub fit: Fit,
    /// Folders to leave out, relative to the photo folder, with `/` between names.
    pub skip_folders: Vec<String>,
    pub captions: bool,
    pub on_this_day: bool,
    pub years_ago: bool,
    /// Shows such a memory again every so many photos. 0 shows them only at the start.
    pub memories_every: usize,
    /// Whether to use the scores file.
    pub facet: bool,
    /// Whether to turn the photos upright that the scores file calls sideways.
    pub fix_rotation: bool,
    /// Size of the text in the settings window.
    pub text_size: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            photo_folder: PathBuf::new(),
            seconds: 10,
            zoom: true,
            priorities: Vec::new(),
            randomise: true,
            ahead: 3,
            behind: 2,
            fit: Fit::Blur,
            skip_folders: Vec::new(),
            captions: false,
            on_this_day: true,
            years_ago: true,
            memories_every: 0,
            facet: true,
            fix_rotation: true,
            text_size: 1.0,
        }
    }
}

impl Settings {
    /// Reads the settings in `folder`. A missing file gives the defaults; a damaged one is an error.
    pub fn load(folder: &Path) -> io::Result<Self> {
        match fs::read(folder.join("settings.json")) {
            Ok(json) => Ok(serde_json::from_slice(&json)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        let staging = folder.join("settings.json.tmp");
        fs::write(&staging, serde_json::to_vec_pretty(self)?)?;
        fs::rename(staging, folder.join("settings.json"))
    }
}

/// Where this program keeps its settings.
pub fn folder() -> PathBuf {
    directories::ProjectDirs::from("", "", "photos-screensaver")
        .expect("this account has no home folder")
        .config_dir()
        .to_owned()
}
