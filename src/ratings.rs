//! Ratings, added as lines to one file beside the photos, which all computers share.
//!
//! A rating is first written to the local settings folder, so an offline share never loses one or delays the display.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const RATINGS_FILE: &str = "facet-scores.ratings.jsonl";
const PENDING: &str = "pending-ratings.jsonl";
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
    /// Held while the pending file changes, never while the share is used.
    lock: Arc<Mutex<()>>,
    wake: mpsc::Sender<()>,
}

impl Ratings {
    /// Starts sending what waits in `local` to the photo folder.
    pub fn new(local: &Path, photo_folder: &Path) -> Self {
        let pending = local.join(PENDING);
        let target = photo_folder.join(RATINGS_FILE);
        let lock = Arc::new(Mutex::new(()));
        let (wake, woken) = mpsc::channel();
        let (source, held) = (pending.clone(), lock.clone());
        thread::spawn(move || {
            loop {
                let sent = send(&source, &target, &held);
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
        Self { pending, lock, wake }
    }

    /// Saves an action and returns its time, which an undo needs.
    pub fn add(&self, action: Action) -> io::Result<String> {
        let time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let mut line = serde_json::to_vec(&Line { time: time.clone(), action })?;
        line.push(b'\n');
        let guard = self.lock.lock().unwrap();
        if let Some(folder) = self.pending.parent() {
            fs::create_dir_all(folder)?;
        }
        append(&self.pending, &line)?;
        drop(guard);
        let _ = self.wake.send(());
        Ok(time)
    }
}

fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    OpenOptions::new().create(true).append(true).open(path)?.write_all(bytes)
}

fn read_or_empty(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(Vec::new()) } else { Err(e) })
}

/// Moves the pending lines to the share. A stop half way can repeat lines, which readers drop by their time.
fn send(pending: &Path, target: &Path, lock: &Mutex<()>) -> io::Result<()> {
    let guard = lock.lock().unwrap();
    let lines = read_or_empty(pending)?;
    drop(guard);
    if lines.is_empty() {
        return Ok(());
    }
    // The first line break ends a line that an earlier attempt left unfinished.
    append(target, &[b"\n", lines.as_slice()].concat())?;
    let _guard = lock.lock().unwrap();
    let mut newer = read_or_empty(pending)?;
    // Shorter only if a second copy of this program sent them too.
    newer.drain(..lines.len().min(newer.len()));
    File::create(pending)?.write_all(&newer)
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
    let pending = fs::read(local.join(PENDING)).unwrap_or_default();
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
        while !fs::read(local.join(PENDING)).unwrap().is_empty() {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(disliked(&local, &share), HashSet::from(["a.jpg".to_owned()]), "the share is back");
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
