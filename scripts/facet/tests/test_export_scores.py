"""Run in Facet's folder with Facet's Python: python -m pytest path/to/tests/test_export_scores.py"""

import json
import os
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

import numpy as np
import pytest

sys.path[:0] = [str(Path(__file__).parents[1]), os.getcwd()]
pq = pytest.importorskip('pyarrow.parquet')
pytest.importorskip('db.schema', reason='needs Facet')
from db.file_state import FileState
from db.schema import init_database
from export_scores import export_scores
from tests.conftest import insert_photo

MENU = {'General': [{'column': 'aggregate', 'label': 'Aggregate Score'}, {'column': 'date_taken', 'label': 'Date Taken'},
                    {'column': 'liqe_score', 'label': 'LIQE Score'}]}


@pytest.fixture
def library(tmp_path):
    """A database with four photos in ``photos`` and one elsewhere."""
    folder = tmp_path / 'photos'
    (folder / 'trip').mkdir(parents=True)
    db = str(tmp_path / 'library.db')
    init_database(db)
    size = {'image_width': 1000, 'image_height': 500}
    with closing(sqlite3.connect(db)) as conn, conn:
        for path, columns in {
            folder / 'trip' / 'faces.jpg': {'aggregate': 8.5, 'date_taken': '2015:11:03 08:15:00', 'burst_group_id': 4,
                                            'is_burst_lead': 1, 'tags': 'beach,sunset', 'face_count': 2,
                                            'subject_bbox': '[0, 0, 0.2, 0.2]', **size},
            folder / 'subject.jpg': {'aggregate': 7.0, 'subject_bbox': '[0.5, 0.2, 1.0, 0.4]', 'is_rejected': 1},
            folder / 'plain.jpg': {'aggregate': None},
            folder / 'gone.jpg': {'aggregate': 9.0},
            tmp_path / 'photos-other' / 'x.jpg': {'aggregate': 9.0},
        }.items():
            insert_photo(conn, {'path': str(path), 'filename': path.name, **columns})
        for index, box in enumerate([(100, 100, 200, 200), (700, 300, 900, 400)]):
            conn.execute('INSERT INTO faces (photo_path, face_index, embedding, bbox_x1, bbox_y1, bbox_x2, bbox_y2) '
                         'VALUES (?, ?, ?, ?, ?, ?, ?)', (str(folder / 'trip' / 'faces.jpg'), index, b'', *box))
        conn.execute('INSERT INTO photo_file_state (photo_path, state) VALUES (?, ?)',
                     (str(folder / 'gone.jpg'), FileState.TRASHED.value))
    return db, folder


def test_the_file_holds_the_photos_of_its_folder(library):
    db, folder = library
    output = folder / 'scores.parquet'
    assert export_scores(db, output, MENU) == (3, 1)
    table = pq.read_table(output)
    rows = {row['path']: row for row in table.to_pylist()}
    assert set(rows) == {'trip/faces.jpg', 'subject.jpg', 'plain.jpg'}

    faces, subject, plain = rows['trip/faces.jpg'], rows['subject.jpg'], rows['plain.jpg']
    assert (faces['date'], faces['group'], faces['aggregate'], faces['rejected']) == ('2015-11-03', 'burst4', 8.5, False)
    assert (faces['tags'], faces['faces'], faces['best_of_group']) == ('beach,sunset', 2, True)
    assert plain['best_of_group'] is None
    assert (faces['focus_x'], faces['focus_y']) == pytest.approx((0.5, 0.5))
    assert (subject['focus_x'], subject['focus_y']) == pytest.approx((0.75, 0.3))
    assert subject['rejected'] is True
    assert (plain['focus_x'], plain['aggregate'], plain['date']) == (None, None, None)
    assert json.loads(table.schema.metadata[b'metrics']) == [
        {'group': 'General', 'label': 'Aggregate Score', 'column': 'aggregate'}]


@pytest.mark.parametrize(('width', 'mouth', 'rotation'), [
    (1000, (0, 50), 0),
    (1000, (50, 0), 90),
    (1000, (-50, 0), 270),
    (1000, (40, 40), 0),
    (400, (50, 0), 0),
], ids=['upright', 'head to the left', 'head to the right', 'leaning', 'lying in a tall photo'])
def test_a_sideways_photo_says_how_to_turn_it(library, width, mouth, rotation):
    db, folder = library
    points = np.zeros((106, 2), np.float32)
    points[52:72] = mouth
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.execute('UPDATE photos SET image_width = ?', (width,))
        conn.execute('UPDATE faces SET landmark_2d_106 = ?', (points.tobytes(),))
    output = folder / 'scores.parquet'
    export_scores(db, output, MENU)
    assert {r['path']: r['rotation'] for r in pq.read_table(output).to_pylist()}['trip/faces.jpg'] == rotation


def test_a_new_export_replaces_the_old_file(library):
    db, folder = library
    output = folder / 'scores.parquet'
    output.write_bytes(b'old')
    export_scores(db, output, MENU)
    assert pq.read_table(output).num_rows == 3
    assert sorted(p.name for p in folder.iterdir()) == ['scores.parquet', 'trip']


def test_a_folder_without_scored_photos_keeps_its_file(library, tmp_path):
    db, _ = library
    output = tmp_path / 'empty' / 'scores.parquet'
    output.parent.mkdir()
    output.write_bytes(b'old')
    with pytest.raises(ValueError, match='no scored photo'):
        export_scores(db, output, MENU)
    assert output.read_bytes() == b'old'
