"""Bring the ratings made in Photos Screensaver into Facet, then let Facet learn from them.

Run it in Facet's folder with Facet's Python: python path/to/import_ratings.py PHOTO_FOLDER
"""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

from env_file import read_env

RATINGS = 'facet-scores.ratings.jsonl'
IMPORTING = 'facet-scores.importing.jsonl'
IMPORTED = 'facet-scores.imported.jsonl'
LABELS = {
    'like': 'is_favorite = 1, is_rejected = 0',
    'dislike': 'is_rejected = 1, is_kept = 0, star_rating = 0, is_favorite = 0',
    'stars': 'star_rating = :stars',
}
# The later actions that make an earlier one pointless.
REPLACED_BY = {
    'like': ('like', 'dislike'),
    'dislike': ('like', 'dislike'),
    'stars': ('stars', 'dislike'),
    'compare': ('compare',),
}
WINNERS = {'photo': 'a', 'other': 'b', 'tie': 'tie'}


def read_lines(file: Path) -> dict[str, dict]:
    """The lines by their time, without repeated and unfinished ones. None are in a file that does not exist."""
    lines = {}
    for text in file.read_text(encoding='utf-8', errors='replace').split('\n') if file.exists() else []:
        try:
            line = json.loads(text)
            line['action'], lines.setdefault(line['time'], line)
        except (ValueError, KeyError, TypeError):
            continue
    return lines


def subject(line: dict) -> frozenset[str]:
    """The photo of a rating, or both photos of a comparison."""
    return frozenset(line[name] for name in ('photo', 'other') if name in line)


def read_actions(file: Path, imported: Path) -> list[dict]:
    """The new actions by time, without undone ones and those that a newer, already imported one replaced.

    A computer that was offline can deliver old ratings late.
    """
    new, old = read_lines(file), read_lines(imported)
    undone = {line['undone'] for line in [*new.values(), *old.values()] if line['action'] == 'undo'}
    latest = {}
    for time, line in sorted(old.items()):
        if time not in undone:
            latest[line['action'], subject(line)] = time

    def is_replaced(time: str, line: dict) -> bool:
        return any(latest.get((action, subject(line)), '') > time for action in REPLACED_BY[line['action']])

    return [line for time, line in sorted(new.items()) if line['action'] != 'undo' and time not in undone
            and time not in old and not is_replaced(time, line)]


def apply(actions: list[dict], folder: Path, db_path: str) -> tuple[int, int]:
    """Write the actions to Facet's database. Returns how many were written and how many had no scored photo."""
    from comparison.comparison_manager import ComparisonManager
    from db.connection import get_connection

    manager = ComparisonManager(db_path)
    written = 0
    with get_connection(db_path) as conn:
        photos = {os.path.normcase(row['path']): row for row in conn.execute('SELECT path, category FROM photos')}

        def find(name: str):
            return photos.get(os.path.normcase(os.path.join(folder, *name.split('/'))))

        for line in actions:
            photo = find(line['photo'])
            if line['action'] == 'compare':
                other = find(line['other'])
                if photo and other:
                    if not manager.submit_comparison(
                            photo['path'], other['path'], WINNERS[line['winner']], photo['category']):
                        raise RuntimeError('Facet could not save a comparison, see above. Run this again later.')
                    written += 1
            elif photo:
                values = {'path': photo['path'], 'stars': line.get('stars')}
                conn.execute(f"UPDATE photos SET {LABELS[line['action']]} WHERE path = :path", values)
                conn.commit()
                written += 1
    return written, len(actions) - written


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('photo_folder', type=Path, help='The folder that holds the scores file')
    folder = Path(os.path.abspath(parser.parse_args().photo_folder))
    sys.path.insert(0, os.getcwd())
    # Facet's own settings, such as another place for its database.
    os.environ.update(read_env(Path('.env')))
    from db.connection import DEFAULT_DB_PATH, accounts_in_use

    if accounts_in_use():
        sys.exit('Facet has user accounts, and this script cannot tell whose ratings these are. Nothing was imported.')
    # Renamed first, so that a rating made from now on starts a new file and waits for the next import. A file that an
    # unfinished import left behind goes first.
    # shortcut: undoing an already imported rating does nothing, until an import can restore what was there before.
    importing = folder / IMPORTING
    if not importing.exists():
        if not (folder / RATINGS).exists():
            sys.exit('There are no new ratings.')
        (folder / RATINGS).rename(importing)
    actions = read_actions(importing, folder / IMPORTED)
    written, unknown = apply(actions, folder, DEFAULT_DB_PATH)
    print(f'Imported {written} ratings. {unknown} were for photos that Facet does not know.')

    subprocess.run([sys.executable, 'facet.py', '--sync-label-comparisons'], check=True)
    # Facet declines to learn from too few ratings; they stay in its database for the next time.
    subprocess.run([sys.executable, 'facet.py', '--train-ranker'], check=False)
    subprocess.run([sys.executable, Path(__file__).with_name('export_scores.py'), folder], check=True)
    with (folder / IMPORTED).open('ab') as imported:
        imported.write(importing.read_bytes())
    importing.unlink()


if __name__ == '__main__':
    main()
