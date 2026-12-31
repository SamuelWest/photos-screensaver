"""Run in Facet's folder with Facet's Python: python -m pytest path/to/tests/test_import_ratings.py"""

import os
import sqlite3
import sys
from pathlib import Path

import pytest

sys.path[:0] = [str(Path(__file__).parents[1]), os.getcwd()]
import import_ratings

schema = pytest.importorskip('db.schema', reason='needs Facet')


def line(second: int, action: str, **values) -> str:
    fields = ''.join(f',"{name}":"{value}"' if isinstance(value, str) else f',"{name}":{value}'
                     for name, value in values.items())
    return f'{{"time":"2026-01-01T00:00:{second:02}Z","action":"{action}"{fields}}}'


def test_ratings_of_two_computers_reach_the_database(tmp_path):
    db = str(tmp_path / 'library.db')
    schema.init_database(db)
    with sqlite3.connect(db) as conn:
        for name in 'abcd':
            conn.execute('INSERT INTO photos (path, filename, category, is_favorite) VALUES (?, ?, ?, ?)',
                         (str(tmp_path / 'trip' / f'{name}.jpg'), f'{name}.jpg', 'portrait', name == 'b'))
    stars = line(3, 'stars', photo='trip/a.jpg', stars=4)
    file = tmp_path / 'facet-scores.ratings.jsonl'
    file.write_text('\n'.join([
        line(5, 'dislike', photo='trip/b.jpg'), line(6, 'compare', photo='trip/c.jpg', other='trip/a.jpg', winner='photo'),
        line(7, 'dislike', photo='trip/d.jpg'), line(1, 'like', photo='trip/a.jpg'), line(2, 'dislike', photo='trip/a.jpg'),
        line(9, 'undo', undone='2026-01-01T00:00:02Z'), stars, '{"time":"unf', stars, line(4, 'like', photo='trip/d.jpg'),
        line(8, 'dislike', photo='elsewhere.jpg')]), encoding='utf-8')

    assert import_ratings.apply(import_ratings.read_actions(file), tmp_path, db) == (6, 1)
    with sqlite3.connect(db) as conn:
        labels = {row[0][0]: row[1:] for row in conn.execute(
            'SELECT filename, is_favorite, star_rating, is_rejected FROM photos')}
        votes = conn.execute('SELECT photo_a_path, winner, category, source FROM comparisons').fetchall()
    assert labels['a'] == (1, 4, 0)
    assert labels['b'] == (0, 0, 1)
    assert labels['d'] == (0, 0, 1), 'the later line decides'
    assert votes == [(str(tmp_path / 'trip' / 'a.jpg'), 'b', 'portrait', 'vote')]
