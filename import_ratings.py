"""Bring the ratings made in Photos Screensaver into Facet, then let Facet learn from them.

Run it in Facet's folder with Facet's Python: python path/to/import_ratings.py PHOTO_FOLDER
"""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

RATINGS = 'facet-scores.ratings.jsonl'
IMPORTING = 'facet-scores.importing.jsonl'
IMPORTED = 'facet-scores.imported.jsonl'
SCORES = 'facet-scores.parquet'
LABELS = {
    'like': 'is_favorite = 1, is_rejected = 0',
    'dislike': 'is_rejected = 1, is_kept = 0, star_rating = 0, is_favorite = 0',
    'stars': 'star_rating = :stars',
}
WINNERS = {'photo': 'a', 'other': 'b', 'tie': 'tie'}


def read_actions(file: Path) -> list[dict]:
    """The lines by time, without repeated, unfinished and undone ones."""
    lines = {}
    for text in file.read_text(encoding='utf-8', errors='replace').splitlines():
        try:
            line = json.loads(text)
            line['action'], lines.setdefault(line['time'], line)
        except (ValueError, KeyError, TypeError):
            continue
    undone = {line['undone'] for line in lines.values() if line['action'] == 'undo'}
    return [line for time, line in sorted(lines.items()) if time not in undone and line['action'] != 'undo']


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
                written += bool(photo and other and manager.submit_comparison(
                    photo['path'], other['path'], WINNERS[line['winner']], photo['category']))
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
    from db.connection import DEFAULT_DB_PATH, accounts_in_use

    if accounts_in_use():
        sys.exit('Facet has user accounts, and this script cannot tell whose ratings these are. Nothing was imported.')
    # Renamed first, so that a rating made from now on starts a new file and waits for the next import. A file that an
    # unfinished import left behind goes first.
    # shortcut: undoing an already imported rating does nothing, until imports read the imported lines too.
    importing = folder / IMPORTING
    if not importing.exists():
        if not (folder / RATINGS).exists():
            sys.exit('There are no new ratings.')
        (folder / RATINGS).rename(importing)
    actions = read_actions(importing)
    written, unknown = apply(actions, folder, DEFAULT_DB_PATH)
    print(f'Imported {written} ratings. {unknown} were for photos that Facet does not know.')

    subprocess.run([sys.executable, 'facet.py', '--sync-label-comparisons'], check=True)
    # Facet declines to learn from too few ratings; they stay in its database for the next time.
    subprocess.run([sys.executable, 'facet.py', '--train-ranker'], check=False)
    subprocess.run([sys.executable, 'database.py', '--export-viewer-scores', str(folder / SCORES)], check=True)
    with (folder / IMPORTED).open('ab') as imported:
        imported.write(importing.read_bytes())
    importing.unlink()


if __name__ == '__main__':
    main()
