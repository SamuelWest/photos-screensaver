//! Which photos were shown lately, so that the next shows favour others.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

const HISTORY_FILE: &str = "shown.txt";
const DAY: f32 = 86_400.0;
/// Older entries hardly change a photo's chance.
const KEPT_DAYS: f32 = 90.0;

/// Notes that a photo is shown now.
pub fn add(local: &Path, path: &str) -> io::Result<()> {
    fs::create_dir_all(local)?;
    let line = format!("{}\t{path}\n", chrono::Utc::now().timestamp());
    OpenOptions::new().create(true).append(true).open(local.join(HISTORY_FILE))?.write_all(line.as_bytes())
}

/// How many days ago each photo was last shown. Also drops lines that no longer matter from the file.
pub fn load(local: &Path) -> HashMap<String, f32> {
    let file = local.join(HISTORY_FILE);
    let Ok(text) = fs::read_to_string(&file) else { return HashMap::new() };
    let now = chrono::Utc::now().timestamp();
    let days = |time: i64| (now - time).max(0) as f32 / DAY;
    let lines = text.lines().filter_map(|line| line.split_once('\t'));
    // Later lines replace earlier ones.
    let mut last: HashMap<&str, i64> = lines.filter_map(|(time, path)| Some((path, time.parse().ok()?))).collect();
    last.retain(|_, time| days(*time) < KEPT_DAYS);
    let kept: String = last.iter().map(|(path, time)| format!("{time}\t{path}\n")).collect();
    if kept.len() < text.len()
        && let Err(e) = fs::write(&file, kept)
    {
        log::warn!("cannot shorten {}: {e}", file.display());
    }
    last.into_iter().map(|(path, time)| (path.to_owned(), days(time))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_time_of_each_photo_is_kept() {
        let folder = tempfile::tempdir().unwrap();
        assert!(load(folder.path()).is_empty());
        let now = chrono::Utc::now().timestamp();
        let ago = |days: i64, path: &str| format!("{}\t{path}\n", now - days * 86_400);
        let lines = ago(100, "old.jpg") + &ago(9, "a.jpg") + &ago(2, "a.jpg");
        fs::write(folder.path().join(HISTORY_FILE), lines).unwrap();
        add(folder.path(), "b.jpg").unwrap();
        let shown = load(folder.path());
        assert_eq!((shown.len(), shown["a.jpg"].round(), shown["b.jpg"].round()), (2, 2.0, 0.0));
        assert_eq!(fs::read_to_string(folder.path().join(HISTORY_FILE)).unwrap().lines().count(), 2);
    }
}
