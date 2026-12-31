"""Run with Facet's Python: python -m pytest path/to/tests/test_scan.py"""

import subprocess
import sys
from pathlib import Path

import psutil
import pytest

sys.path.insert(0, str(Path(__file__).parents[1]))
import scan

FREE = [0, 3, 9, 2, 0]


@pytest.mark.parametrize(('running', 'idle', 'gpu', 'runs'), [
    (False, 700, FREE, True),
    (False, 500, FREE, False),
    (False, 700, FREE[:4], False),
    (False, 700, [*FREE[:4], 12], False),
    (True, 700, [20] * 5, True),
    (True, 700, [0, 90], True),
    (True, 700, [90, 90], False),
    (True, 2, FREE, False),
], ids=['away and free', 'just left', 'not measured long enough', 'busy', 'light use', 'one spike', 'game', 'back'])
def test_the_scan_runs_only_while_nobody_needs_the_pc(running, idle, gpu, runs):
    assert (scan.reason_to_wait(running, idle, gpu) is None) == runs


def test_the_scan_does_not_count_as_a_busy_graphics_card():
    lines = ['pid_10_luid_0x0_0xc1_phys_0_eng_0_engtype_3d 95', 'pid_20_luid_0x0_0xc1_phys_0_eng_0_engtype_3d 6',
             'pid_30_luid_0x0_0xc1_phys_0_eng_0_engtype_3d 7', 'pid_30_luid_0x0_0xc1_phys_0_eng_1_engtype_copy 9']
    assert scan.busiest_engine(lines, {10}) == 13
    assert scan.busiest_engine([], set()) == 0


def test_stopping_ends_everything_the_scan_started():
    child = "import subprocess, sys; subprocess.run([sys.executable, '-c', 'import time; time.sleep(60)'])"
    process = psutil.Popen([sys.executable, '-c', child], stdout=subprocess.DEVNULL)
    while len(scan.family(process)) < 2:
        pass
    everything = scan.family(process)
    scan.stop(process)
    assert not any(one.is_running() for one in everything)


def use_folder(monkeypatch, folder):
    monkeypatch.setattr(scan, 'LOCAL', folder)
    monkeypatch.setattr(scan, 'JOBS', folder / 'jobs.txt')
    monkeypatch.setattr(scan, 'PLACE', folder / 'place')


def test_the_library_is_scanned_by_folder_and_a_restart_goes_on(tmp_path, monkeypatch):
    use_folder(monkeypatch, tmp_path)
    photos = tmp_path / 'photos'
    for name in ('b', 'a', '@eaDir'):
        (photos / name).mkdir(parents=True)
    scan.JOBS.write_text('b\n.\n--retry-failed\n', encoding='utf-8')
    scanner = scan.Scanner(tmp_path, photos)
    assert scanner.jobs() == ['b', 'a', '.', '--retry-failed']
    scanner.finish(0)
    assert scan.Scanner(tmp_path, photos).job == 1


@pytest.mark.parametrize(('code', 'reachable', 'job', 'waits'), [
    (0, True, 1, False), (1, True, 1, False), (75, True, 0, True), (5, False, 0, True), (5, True, 1, False),
], ids=['done', 'failed', 'busy', 'share away', 'one bad folder'])
def test_a_busy_or_missing_library_is_tried_again(tmp_path, monkeypatch, code, reachable, job, waits):
    use_folder(monkeypatch, tmp_path)
    scanner = scan.Scanner(tmp_path, tmp_path if reachable else tmp_path / 'away')
    scanner.finish(code)
    assert (scanner.job, scanner.not_before > 0) == (job, waits)
