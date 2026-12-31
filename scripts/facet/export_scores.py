"""Write the scores of the photos in Facet's database to one small file in the photo folder, for the screensaver.

Run it in Facet's folder with Facet's Python: python path/to/export_scores.py PHOTO_FOLDER
"""

import argparse
import json
import os
import sys
from collections import defaultdict
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
from env_file import read_env

SCORES = 'facet-scores.parquet'
MY_TASTE = {'column': 'learned_score', 'label': 'My Taste'}

# One photo of a set, burst or group of duplicates stands for all of them.
_GROUP_SQL = """CASE WHEN sequence_group_id IS NOT NULL THEN sequence_kind || sequence_group_id
    WHEN duplicate_group_id IS NOT NULL THEN 'duplicate' || duplicate_group_id
    WHEN burst_group_id IS NOT NULL THEN 'burst' || burst_group_id END"""

_BEST_SQL = """CASE WHEN sequence_group_id IS NOT NULL
        THEN COALESCE(is_sequence_lead, 0) OR COALESCE(sequence_ev_offset = 0, 0)
    WHEN duplicate_group_id IS NOT NULL THEN COALESCE(is_duplicate_lead, 0)
    WHEN burst_group_id IS NOT NULL THEN COALESCE(is_burst_lead, 0) END"""

# The eyes and the mouth among InsightFace's 106 points.
_EYES = [*range(33, 43), *range(87, 97)]
_MOUTH = [*range(52, 72)]

_FACES_SQL = """SELECT photo_path, MIN(bbox_x1) + MAX(bbox_x2) AS x, MIN(bbox_y1) + MAX(bbox_y2) AS y
    FROM faces WHERE bbox_x1 IS NOT NULL GROUP BY photo_path"""


def _focus(row):
    """The point to centre on, from 0 to 1 across and down: the faces, else the subject, else nothing."""
    if row['x'] is not None and row['image_width'] and row['image_height']:
        point = row['x'] / 2 / row['image_width'], row['y'] / 2 / row['image_height']
    elif row['subject_bbox']:
        left, top, right, bottom = json.loads(row['subject_bbox'])
        point = (left + right) / 2, (top + bottom) / 2
    else:
        return None, None
    return tuple(min(max(value, 0.0), 1.0) for value in point)


def _rotations(conn):
    """The clockwise turn, 90 or 270 degrees, that puts each sideways photo upright, by path.

    Only wide photos count: a tall one with a face on its side usually shows somebody lying down.
    """
    tilts = defaultdict(list)
    for path, landmarks in conn.execute(
            'SELECT photo_path, landmark_2d_106 FROM faces JOIN photos ON path = photo_path '
            'WHERE landmark_2d_106 IS NOT NULL AND image_width > image_height'):
        points = np.frombuffer(landmarks, np.float32).reshape(-1, 2)
        across, down = points[_MOUTH].mean(axis=0) - points[_EYES].mean(axis=0)
        tilts[path].append(np.degrees(np.arctan2(across, down)))
    middles = {path: np.median(angles) for path, angles in tilts.items()}
    return {path: 90 if angle > 0 else 270 for path, angle in middles.items() if 60 <= abs(angle) <= 120}


def _date(value):
    """An EXIF date (``2015:11:03 08:15:00``) as ``2015-11-03``, or None."""
    return value[:10].replace(':', '-') if value else None


def export_scores(source_db, output_path, sort_options):
    """Write the scores of the photos under the output file's folder, with paths relative to that folder.

    ``sort_options`` is ``viewer.sort_options``: its groups and labels go into the file's metadata.

    Returns:
        Tuple of (photos written, photos left out because they are in another folder).
    """
    from db.connection import get_connection
    from db.file_state import on_disk_sql
    from utils.held_files import replace_file

    output = Path(os.path.abspath(output_path))
    root = os.path.join(output.parent, '')
    with get_connection(source_db, read_only=True) as conn:
        numbers = {r['name'] for r in conn.execute('PRAGMA table_info(photos)') if r['type'] in ('REAL', 'INTEGER')}
        # My Taste comes last, because the first score is the default and My Taste only appears after a training.
        menu = [*((group, o) for group, options in sort_options.items() for o in options), ('My Taste', MY_TASTE)]
        metrics = [{'group': group, 'label': o['label'], 'column': o['column']}
                   for group, o in menu if o['column'] in numbers]
        names = [m['column'] for m in metrics]
        rows = conn.execute(
            f"SELECT path, date_taken, category, tags, face_count, is_rejected, image_width, image_height, subject_bbox, x, y, "
            f"{_GROUP_SQL} AS photo_group, {_BEST_SQL} AS best_of_group, {', '.join(names)} "
            f"FROM photos LEFT JOIN ({_FACES_SQL}) ON photo_path = path WHERE {on_disk_sql()} ORDER BY path").fetchall()
        rotations = _rotations(conn)

    inside = [r for r in rows if os.path.normcase(r['path']).startswith(os.path.normcase(root))]
    if not inside:
        raise ValueError(f'no scored photo is in {output.parent}, so nothing was written')
    focus = [_focus(r) for r in inside]
    columns = {
        'path': pa.array([r['path'][len(root):].replace(os.sep, '/') for r in inside], pa.string()),
        'date': pa.array([_date(r['date_taken']) for r in inside], pa.string()),
        'group': pa.array([r['photo_group'] for r in inside], pa.string()),
        'best_of_group': pa.array([None if r['best_of_group'] is None else bool(r['best_of_group']) for r in inside],
                                  pa.bool_()),
        'category': pa.array([r['category'] for r in inside], pa.string()),
        'tags': pa.array([r['tags'] for r in inside], pa.string()),
        'faces': pa.array([r['face_count'] for r in inside], pa.int32()),
        'rejected': pa.array([bool(r['is_rejected']) for r in inside], pa.bool_()),
        'rotation': pa.array([rotations.get(r['path'], 0) for r in inside], pa.int32()),
        'focus_x': pa.array([x for x, _ in focus], pa.float32()),
        'focus_y': pa.array([y for _, y in focus], pa.float32()),
    }
    scores = {name: pa.array([r[name] for r in inside], pa.float32(), from_pandas=True) for name in names}
    # A metric no photo has, such as My Taste before its first training, would only be a dead menu entry.
    scores = {name: values for name, values in scores.items() if values.null_count < len(values)}
    metadata = {'metrics': json.dumps([m for m in metrics if m['column'] in scores])}

    staging = output.with_name(output.name + '.tmp')
    try:
        pq.write_table(pa.table({**columns, **scores}, metadata=metadata), staging, compression='snappy')
        replace_file(staging, output)
    finally:
        staging.unlink(missing_ok=True)
    return len(inside), len(rows) - len(inside)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('photo_folder', type=Path, help='The folder to write the scores file to')
    output = parser.parse_args().photo_folder / SCORES
    sys.path.insert(0, os.getcwd())
    # Facet's own settings, such as another place for its database.
    os.environ.update(read_env(Path('.env')))
    from config_resolve import load_resolved
    from db.connection import DEFAULT_DB_PATH

    menu = load_resolved()['viewer']['sort_options']
    written, elsewhere = export_scores(DEFAULT_DB_PATH, output, menu)
    print(f'Wrote the scores of {written} photos to {output}. {elsewhere} photos are in other folders.')


if __name__ == '__main__':
    main()
