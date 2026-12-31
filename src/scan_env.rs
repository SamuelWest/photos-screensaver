//! The `.env` file of the scripts that score photos with Facet, when this program sits in the project's folder.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

pub struct ScanEnv {
    file: PathBuf,
    pub facet_folder: PathBuf,
}

impl ScanEnv {
    /// Looks for the scripts beside this program and in the folders above it.
    pub fn find() -> Option<Self> {
        let program = env::current_exe().ok()?;
        let scripts = program.ancestors().map(|folder| folder.join("scripts/facet"));
        scripts.into_iter().find(|folder| folder.join("scan.py").exists()).map(|folder| Self::read(folder.join(".env")))
    }

    pub fn read(file: PathBuf) -> Self {
        let text = fs::read_to_string(&file).unwrap_or_default();
        let facet_folder = text.lines().find_map(|line| line.strip_prefix("FACET_FOLDER=")).unwrap_or_default();
        Self { facet_folder: facet_folder.trim().into(), file }
    }

    /// What is wrong with the folder, if anything. An empty one is fine, because the scripts are optional.
    pub fn problem(&self) -> Option<&'static str> {
        let missing = !self.facet_folder.as_os_str().is_empty() && !self.facet_folder.join("facet.py").exists();
        missing.then_some("There is no facet.py in this folder")
    }

    /// Writes both folders and keeps the file's other lines.
    pub fn save(&self, photo_folder: &Path) -> io::Result<()> {
        let old = match fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.facet_folder.as_os_str().is_empty() => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let ours = |line: &&str| !line.starts_with("FACET_FOLDER=") && !line.starts_with("PHOTO_FOLDER=");
        let mut text: String = old.lines().filter(ours).map(|line| format!("{line}\n")).collect();
        text += &format!("FACET_FOLDER={}\nPHOTO_FOLDER={}\n", self.facet_folder.display(), photo_folder.display());
        fs::write(&self.file, text)
    }
}
