//! Ratings, added as lines to one file beside the photos, which all computers share.
//!
//! A rating is first written to the local settings folder, so an offline share never loses one or delays the display.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const RATINGS_FILE: &str = "facet-scores.ratings.jsonl";
pub const PENDING: &str = "pending-ratings.jsonl";
const RETRY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Winner {
    Photo,
    Other,
    Tie,
}

/// What the user did.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Like {
        photo: String,
    },
    Dislike {
        photo: String,
    },
    Stars {
        photo: String,
        stars: u8,
    },
    Compare {
        photo: String,
        other: String,
        winner: Winner,
    },
    /// Cancels the line with this time.
    Undo {
        undone: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Line {
    time: String,
    #[serde(flatten)]
    action: Action,
}

pub struct Ratings {
    pending: PathBuf,
    wake: mpsc::Sender<()>,
}

impl Ratings {
    /// Starts sending what waits in `local` to the photo folder.
    pub fn new(local: &Path, photo_folder: &Path) -> Self {
        let pending = local.join(PENDING);
        let target = photo_folder.join(RATINGS_FILE);
        let (wake, woken) = mpsc::channel();
        let source = pending.clone();
        thread::spawn(move || {
            loop {
                let sent = send(&source, &target);
                let next = if sent.is_ok() {
                    woken.recv().map_err(|_| true)
                } else {
                    woken.recv_timeout(RETRY).map_err(|e| e == mpsc::RecvTimeoutError::Disconnected)
                };
                if next == Err(true) {
                    return;
                }
            }
        });
        Self { pending, wake }
    }

    /// Saves an action and returns its time, which an undo needs.
    pub fn add(&self, action: Action) -> io::Result<String> {
        let time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let mut line = serde_json::to_vec(&Line { time: time.clone(), action })?;
        line.push(b'\n');
        let mut file = lock(&self.pending)?;
        file.seek(SeekFrom::End(0))?;
        file.write_all(&line)?;
        drop(file);
        let _ = self.wake.send(());
        Ok(time)
    }
}

fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new().create(true).append(true).open(path)?.write_all(bytes)
}

/// Opens the pending file, which stays locked for every other copy of this program until it is closed.
fn lock(pending: &Path) -> io::Result<File> {
    if let Some(folder) = pending.parent() {
        fs::create_dir_all(folder)?;
    }
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(pending)?;
    file.lock()?;
    Ok(file)
}

/// The lines that wait for the share.
pub fn read_pending(pending: &Path) -> io::Result<Vec<u8>> {
    let mut lines = Vec::new();
    lock(pending)?.read_to_end(&mut lines)?;
    Ok(lines)
}

/// Moves the pending lines to the share. A stop half way can repeat lines, which readers drop by their time.
fn send(pending: &Path, target: &Path) -> io::Result<()> {
    let lines = read_pending(pending)?;
    if lines.is_empty() {
        return Ok(());
    }
    // The first line break ends a line that an earlier attempt left unfinished.
    append(target, &[b"\n", lines.as_slice()].concat())?;
    remove_sent(pending, &lines)
}

/// Takes the sent lines out of the pending file, unless another copy of this program already did.
fn remove_sent(pending: &Path, sent: &[u8]) -> io::Result<()> {
    let mut file = lock(pending)?;
    let mut lines = Vec::new();
    file.read_to_end(&mut lines)?;
    if let Some(newer) = lines.strip_prefix(sent) {
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(newer)?;
    }
    Ok(())
}

/// The actions in order of time, without repeated, unreadable and undone lines, and without the undos themselves.
fn actions(file: &[u8]) -> Vec<Action> {
    let lines = file.split(|byte| *byte == b'\n').filter_map(|text| serde_json::from_slice::<Line>(text).ok());
    let mut kept = BTreeMap::new();
    let mut cancelled = Vec::new();
    for line in lines {
        match line.action {
            Action::Undo { undone } => cancelled.push(undone),
            action => {
                kept.insert(line.time, action);
            }
        }
    }
    for time in cancelled {
        kept.remove(&time);
    }
    kept.into_values().collect()
}

/// Photos whose latest like or dislike, on any computer, is a dislike.
pub fn disliked(local: &Path, photo_folder: &Path) -> HashSet<String> {
    // The waiting file first, because its lines may move to the other at any moment.
    let pending = read_pending(&local.join(PENDING)).unwrap_or_default();
    let shared = fs::read(photo_folder.join(RATINGS_FILE)).unwrap_or_default();
    let mut disliked = HashSet::new();
    for action in actions(&[shared, pending].join(&b'\n')) {
        match action {
            Action::Dislike { photo } => {
                disliked.insert(photo);
            }
            Action::Like { photo } => {
                disliked.remove(&photo);
            }
            _ => {}
        }
    }
    disliked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratings_reach_the_share_and_an_undo_cancels_one() {
        let folder = tempfile::tempdir().unwrap();
        let (local, share) = (folder.path().join("local"), folder.path().join("share"));
        let ratings = Ratings::new(&local, &share);
        let dislike = |photo: &str| ratings.add(Action::Dislike { photo: photo.into() }).unwrap();
        dislike("a.jpg");
        let undone = dislike("b.jpg");
        ratings.add(Action::Undo { undone }).unwrap();
        assert_eq!(disliked(&local, &share), HashSet::from(["a.jpg".to_owned()]), "the share is offline");

        fs::create_dir(&share).unwrap();
        let target = share.join(RATINGS_FILE);
        append(&target, b"{\"time\":\"unfinis").unwrap();
        ratings.wake.send(()).unwrap();
        while !read_pending(&local.join(PENDING)).unwrap().is_empty() {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(disliked(&local, &share), HashSet::from(["a.jpg".to_owned()]), "the share is back");
    }

    #[test]
    fn a_second_copy_does_not_remove_newer_ratings() {
        let folder = tempfile::tempdir().unwrap();
        let pending = folder.path().join(PENDING);
        fs::write(&pending, "first\n").unwrap();
        remove_sent(&pending, b"first\n").unwrap();
        append(&pending, b"second\n").unwrap();
        remove_sent(&pending, b"first\n").unwrap();
        assert_eq!(read_pending(&pending).unwrap(), b"second\n");
    }

    #[test]
    fn lines_count_once_and_an_undo_cancels_only_its_own() {
        let file = [
            r#"{"time":"2","action":"like","photo":"other computer"}"#,
            r#"{"time":"1","action":"like","photo":"a"}"#,
            r#"{"time":"3","action":"undo","undone":"1"}"#,
            r#"{"time":"2","action":"like","photo":"other computer"}"#,
        ];
        assert_eq!(actions(file.join("\n").as_bytes()), [Action::Like { photo: "other computer".into() }]);
    }
}
