<img src="assets/icon.svg" width="96" alt="">

# Photos Screensaver

A screensaver that shows your best photos and lets you rate them. It runs on Windows, and as a full-screen program on
Linux and macOS.

It works with any folder of photos. If the folder holds a scores file from [Facet](https://github.com/ncoevoet/facet),
better photos appear more often, and near-duplicates and rejected photos stay away. Without one, photos play in random
order.

## Install

Download the file for your system from the [releases page](https://github.com/SamuelWest/photos-screensaver/releases)
and unpack it into a folder where it can stay.

| System                       | Steps                                                                              |
| ---------------------------- | ---------------------------------------------------------------------------------- |
| Windows                      | Right-click `photos-screensaver.scr` and choose **Install**                        |
| Linux, macOS (Apple silicon) | Run `photos-screensaver` for the settings and `photos-screensaver -s` for the show |

Linux needs a Vulkan graphics driver. Without a graphics card, `mesa-vulkan-drivers` draws with the processor, as
Windows does by itself.

The program is not signed, so Windows and macOS may warn about an unknown publisher.

To build it yourself, install [Rust](https://rustup.rs) and run `cargo build --release`. On Windows, rename the
`photos-screensaver.exe` in `target/release` to `photos-screensaver.scr`.

The first start asks for the photo folder. It can be on a network share. If the share goes offline, the current photo
stays until the share is back.

## Settings

- **Memories** are photos of this day or this week in earlier years. They open the show, and can also return every so
  many photos.
- In random order, a photo shown lately is less likely to come up again. A week later it has half its usual chance.
  Memories follow this in any order.
- **Sideways photos** are turned upright on the screen when the scores file says so. The files stay as they are.
- Settings that need a scores file are grey without one, or when **Facet scores** is off.
- Hold `Ctrl` and scroll to change the text size of the settings window.
- The photo folder is checked while you type or paste it.
- **Open log** shows what the last show reported, such as files it could not read.

## Keys

| Key              | Photos                                                     | Side by side          |
| ---------------- | ---------------------------------------------------------- | --------------------- |
| `Left` / `Right` | Previous / next                                            | That photo is better  |
| `Up`             | Like                                                       | Previous pair         |
| `Down`           | Dislike: not shown again after a restart                   | Too close to call     |
| `1` to `5`       | Star rating                                                |                       |
| `Space`          | Pause or play                                              |                       |
| `Z`              | Undo last action                                           | Undo and go back      |
| `I`              | Caption, then camera details, then scores, then nothing    | The same              |
| `H`              | Show or hide the keys                                      | Show or hide the keys |
| `Enter`          | Open the viewer, which other keys and the mouse do not end |                       |
| `C`              | Compare two similar photos side by side                    |                       |
| `Esc`            | Exit                                                       | Back to the viewer    |

## Which files are shown

JPEG and PNG files, and RAW files through the preview that the camera stored in them. Videos, HEIC files and RAW files
without a large preview are skipped. Portrait photos in Canon's CR3 format lie on their side, because their previews do
not say which way is up.

## Scores

`facet-scores.parquet` belongs at the top of the photo folder. Facet can write it, and so can any other program.

### Exporting from Facet

1. Clone this repository on the computer that runs Facet. The script needs nothing installed beyond Facet itself.

1. Score the photos with Facet.

1. In Facet's folder, run the script with Facet's Python. On Windows:

   ```powershell
   venv\Scripts\python path\to\photos-screensaver\scripts\facet\export_scores.py PHOTO_FOLDER
   ```

   On Linux and macOS:

   ```bash
   venv/bin/python path/to/photos-screensaver/scripts/facet/export_scores.py PHOTO_FOLDER
   ```

Write `PHOTO_FOLDER` the way Facet scanned it. For example, if Facet scanned `\\server\photos`, a drive letter for the
same folder finds no photos. The script says how many photos it wrote.

Run it again after each scan. On Windows, the scheduled task [below](#scoring-photos-while-the-pc-is-free) does that by
itself.

### Writing the file yourself

The file is a Parquet table with these columns:

| Column               | Type         | Content                                                                       |
| -------------------- | ------------ | ----------------------------------------------------------------------------- |
| `path`               | text         | Path below the photo folder, with `/` between names                           |
| `date`               | text         | Day the photo was taken, such as `2015-11-03`                                 |
| `group`              | text         | The same text for photos that are nearly the same. Only the best one is shown |
| `best_of_group`      | yes/no       | Whether Facet chose this photo from its group, for `I`                        |
| `tags`               | text         | Tags with commas between them, for `I`                                        |
| `faces`              | whole number | Number of faces, for `I`                                                      |
| `rotation`           | whole number | Degrees to turn the photo clockwise to put it upright: 0, 90, 180 or 270      |
| `category`           | text         | Photos are compared side by side within a category                            |
| `rejected`           | yes/no       | Never shown if yes                                                            |
| `focus_x`, `focus_y` | number       | The point to zoom towards, from 0 to 1 across and down, before that turn      |
| any others           | number       | Scores, higher being better                                                   |

Only `path` is required. The `metrics` entry in the file's metadata lists the scores for the settings window, as JSON:
`[{"group": "General", "label": "Aggregate Score", "column": "aggregate"}]`. Use Snappy or no compression.

Settings order photos by rank, so scores of different scales mix well. The first score in the list counts fully, the
second half, the third a third, and so on.

## Ratings

Each rating becomes a line in `facet-scores.ratings.jsonl` beside the scores file, which all computers share. While the
folder is offline, ratings wait on the computer. **Open ratings** in the settings shows the file. Photos themselves are
never changed.

To bring the ratings into Facet, run this in Facet's folder:

```bash
python path/to/photos-screensaver/scripts/facet/import_ratings.py PHOTO_FOLDER
```

A like becomes a favourite, a dislike a rejection, and a comparison a vote. Facet then updates its "My Taste" score and
writes a new scores file. The imported lines move to `facet-scores.imported.jsonl`. Add "My Taste" to the list in the
settings to use it.

## Scoring photos while the PC is free

`scripts/facet` holds a scheduled task for a Windows PC that runs Facet. It scores photos while nobody uses the PC, and
writes a new scores file every hour that a scan runs. Fill in **Facet folder** in the settings, which writes `.env`, or
copy `.env.example` to `.env` yourself. Facet must be a copy of its repository with its Python environment in the folder
`venv`. Then double-click a shortcut:

| Shortcut                    | What it does                                                        |
| --------------------------- | ------------------------------------------------------------------- |
| `Create or update task.cmd` | Creates the task and starts it. Run it again after changing `.env`  |
| `Show task.cmd`             | Says what the scan is doing now, or why it waits                    |
| `Pause scan.cmd`            | Stops the scan for 6 hours, or until `Resume scan.cmd`              |
| `Resume scan.cmd`           | Ends a pause                                                        |
| `Delete task.cmd`           | Stops the scan and removes the task. Scores, settings and logs stay |

- The scan starts after 10 minutes without mouse or keyboard use, if other programs left the graphics card free for 5
  minutes. It stops when somebody is back, or when another program keeps the graphics card busy.
- The task starts when you sign in, because only then can it reach a network share.
- `local/jobs.txt` can list the folders to scan first, one per line. End it with the lines `.`, `--retry-failed` and
  `--cluster-faces-incremental`: all other folders, another try for failed photos, and grouping faces by person. Without
  the file, the scan does just these three.

## Releases

GitHub tests and builds every pull request. After a merge it raises the last part of the version, such as 0.1.0 to
0.1.1, and publishes the downloads. For a larger step, set `version` in `Cargo.toml` in the pull request and build once,
so that `Cargo.lock` follows.
