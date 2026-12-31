"""Score photos with Facet while nobody uses this Windows PC and its graphics card, and keep the scores file fresh.

Start it with Facet's Python, or let `Create or update task.cmd` do so. It reads two folders from the .env file beside it:
FACET_FOLDER, and PHOTO_FOLDER for the photos. A .env file in Facet's folder is passed on to Facet.
Facet skips photos that already have scores, so a stopped scan loses only the last few minutes.
"""

import ctypes
import os
import subprocess
import sys
import time
from collections import defaultdict, deque
from pathlib import Path

import psutil
from env_file import read_env

HERE = Path(__file__).parent
LOCAL = HERE / 'local'
PAUSED = LOCAL / 'paused'
# One job per line: a folder inside PHOTO_FOLDER, or an option of facet.py. Without this file: all photos, then faces.
JOBS = LOCAL / 'jobs.txt'
# The number of the job to go on with after a restart.
PLACE = LOCAL / 'place'
DEFAULT_JOBS = ['.', '--retry-failed', '--cluster-faces-incremental']

AWAY_SECONDS = 10 * 60
# Use of the graphics card by other programs, in percent, measured once a minute.
FREE_BELOW, FREE_MINUTES = 10, 5
BUSY_ABOVE, BUSY_MINUTES = 25, 2
# The screensaver may draw while the scan runs.
IGNORED_PROGRAMS = ('photos-screensaver',)

TIME = '%Y-%m-%d %H:%M:%S'
CHECK_SECONDS = 5
EXPORT_SECONDS = 60 * 60
RETRY_SECONDS = 10 * 60
ROUND_SECONDS = 24 * 60 * 60
PAUSE_SECONDS = 6 * 60 * 60
# Facet's exit codes for a folder that cannot be read, and for another Facet job that is busy.
UNREADABLE, BUSY = 5, 75

GPU_COMMAND = r"""$found = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples
if (-not $found) { exit 1 }
$found | Where-Object CookedValue -gt 0 | ForEach-Object { "$($_.InstanceName) $([int]$_.CookedValue)" }"""


class LastInput(ctypes.Structure):
    """Windows' LASTINPUTINFO."""

    _fields_ = [('size', ctypes.c_uint), ('tick', ctypes.c_uint)]


def idle_seconds() -> float:
    """How long ago the mouse or keyboard was last used."""
    last = LastInput(ctypes.sizeof(LastInput))
    ctypes.windll.user32.GetLastInputInfo(ctypes.byref(last))
    return ((ctypes.windll.kernel32.GetTickCount() - last.tick) & 0xFFFFFFFF) / 1000


def busiest_engine(lines: list[str], ignored: set[int]) -> int:
    """The use in percent of the busiest part of the graphics card, without the ignored processes.

    A line looks like ``pid_42_luid_0x0_0xc1_phys_0_eng_3_engtype_3d 17``.
    """
    engines = defaultdict(int)
    for line in lines:
        name, use = line.rsplit(' ', 1)
        _, pid, engine = name.split('_', 2)
        if int(pid) not in ignored:
            engines[engine] += int(use)
    return max(engines.values(), default=0)


def others_gpu_use(scan: psutil.Process | None) -> int:
    """How busy other programs keep the graphics card, in percent. 100 when Windows does not say."""
    result = subprocess.run(['powershell', '-NoProfile', '-Command', GPU_COMMAND], capture_output=True, text=True,
                            creationflags=subprocess.CREATE_NO_WINDOW, check=False)
    if result.returncode:
        return 100
    ignored = {p.pid for p in psutil.process_iter(['name']) if (p.info['name'] or '').startswith(IGNORED_PROGRAMS)}
    return busiest_engine(result.stdout.splitlines(), ignored | {p.pid for p in family(scan)})


def reason_to_wait(running: bool, idle: float, gpu: list[int]) -> str | None:
    """Why the scan must not run now, or None. ``gpu`` holds the use by others in the latest minutes, newest last."""
    if running:
        if idle < CHECK_SECONDS * 2:
            return 'somebody is using the PC'
        if len(gpu) >= BUSY_MINUTES and min(gpu[-BUSY_MINUTES:]) > BUSY_ABOVE:
            return 'another program needs the graphics card'
        return None
    if idle < AWAY_SECONDS:
        return f'the PC was used in the last {AWAY_SECONDS // 60} minutes'
    if len(gpu) < FREE_MINUTES or max(gpu[-FREE_MINUTES:]) >= FREE_BELOW:
        return f'the graphics card has not been free for {FREE_MINUTES} minutes'
    return None


def paused() -> bool:
    """Whether the user paused the scan. A pause ends by itself, in case it is forgotten."""
    try:
        if time.time() - PAUSED.stat().st_mtime < PAUSE_SECONDS:
            return True
        PAUSED.unlink()
    except FileNotFoundError:
        pass
    return False


def family(process: psutil.Process | None) -> list[psutil.Process]:
    """A process and everything it started, as far as they still run."""
    try:
        return [process, *process.children(recursive=True)] if process else []
    except psutil.NoSuchProcess:
        return []


def stop(process: psutil.Process) -> None:
    """End a scan at once. Its database and its lock survive that."""
    processes = family(process)
    for one in processes:
        try:
            one.kill()
        except psutil.NoSuchProcess:
            pass
    psutil.wait_procs(processes, timeout=30)


class Scanner:
    """Runs the jobs one after another, whenever the PC is free."""

    def __init__(self, facet: Path, photos: Path):
        self.facet, self.photos = facet, photos
        self.python = Path(sys.executable).with_name('python.exe')
        self.process: psutil.Popen | None = None
        self.job = int(PLACE.read_text(encoding='utf-8')) if PLACE.exists() else 0
        self.not_before = 0.0
        self.gpu: deque[int] = deque(maxlen=FREE_MINUTES)
        self.gpu_checked = self.exported = 0.0
        self.new_scores = True
        self.state = ''

    def note(self, state: str) -> None:
        """Log a change of state. The last line of the log says what happens now."""
        if state != self.state:
            self.state = state
            with (LOCAL / 'scan-jobs.log').open('a', encoding='utf-8') as log:
                print(f'{time.strftime(TIME)} {state}', file=log)

    def jobs(self) -> list[str]:
        """The jobs of one round, read anew each time so that changes count at once."""
        lines = [j for j in JOBS.read_text(encoding='utf-8').splitlines() if j] if JOBS.exists() else DEFAULT_JOBS
        if '.' not in lines:
            return lines
        # Facet checks every file of a job before it scores the first, so one folder at a time saves an hour per start.
        folders = sorted(f.name for f in self.photos.iterdir() if f.is_dir() and f.name[0] not in '.@#$')
        whole = lines.index('.')
        return lines[:whole] + [f for f in folders if f not in lines] + lines[whole:]

    def start(self) -> None:
        """Start the next job, and keep the output of the one before."""
        jobs = self.jobs()
        self.job %= len(jobs)
        job = jobs[self.job]
        log = LOCAL / 'scan.log'
        if log.exists():
            log.replace(LOCAL / 'scan.previous.log')
        with log.open('w', encoding='utf-8') as out:
            self.process = psutil.Popen(
                [self.python, 'facet.py', job if job.startswith('--') else self.photos / job], cwd=self.facet,
                stdout=out, stderr=out, creationflags=subprocess.CREATE_NO_WINDOW | subprocess.IDLE_PRIORITY_CLASS)
        self.new_scores = True
        self.note(f'scanning: {job}')

    def finish(self, code: int) -> None:
        """Move on to the next job, or wait when Facet asks to try again."""
        self.process = None
        self.note(f'ended with code {code}')
        # An unreadable folder is worth another try only while all photos are away, or it would hold up the others.
        if code == BUSY or code == UNREADABLE and not self.photos.is_dir():
            self.not_before = time.time() + RETRY_SECONDS
            return
        self.job += 1
        if self.job >= len(self.jobs()):
            self.job = 0
            self.not_before = time.time() + ROUND_SECONDS
            self.exported = 0.0
        PLACE.write_text(str(self.job), encoding='utf-8')

    def export(self) -> None:
        """Write a new scores file if a scan ran since the last one."""
        if not self.new_scores or time.time() - self.exported < EXPORT_SECONDS or not self.photos.is_dir():
            return
        self.exported = time.time()
        result = subprocess.run([self.python, HERE / 'export_scores.py', self.photos], cwd=self.facet, text=True,
                                capture_output=True, encoding='utf-8', check=False,
                                creationflags=subprocess.CREATE_NO_WINDOW | subprocess.IDLE_PRIORITY_CLASS)
        with (LOCAL / 'export.log').open('w', encoding='utf-8') as log:
            print(time.strftime(TIME), result.stdout, result.stderr, file=log)
        # A running scan has more to add in an hour. A failed export is tried again then.
        self.new_scores = bool(self.process or result.returncode)

    def check_gpu(self, idle: float) -> None:
        """Measure once a minute, but only when the answer can matter."""
        if not self.process and idle < AWAY_SECONDS - FREE_MINUTES * 60:
            self.gpu.clear()
        elif time.time() - self.gpu_checked >= 60:
            self.gpu_checked = time.time()
            self.gpu.append(others_gpu_use(self.process))

    def step(self) -> None:
        """Look once at everything and act on it."""
        if self.process and (code := self.process.poll()) is not None:
            self.finish(code)
        idle = idle_seconds()
        self.check_gpu(idle)
        wait = 'you paused it' if paused() else reason_to_wait(bool(self.process), idle, list(self.gpu))
        if self.process and wait:
            stop(self.process)
            self.process = None
            self.gpu.clear()
            self.note(f'stopped: {wait}')
        elif not self.process:
            if time.time() < self.not_before:
                wait = f'the next look for photos is at {time.strftime(TIME, time.localtime(self.not_before))}'
            elif not wait and not self.photos.is_dir():
                wait = 'the photo folder cannot be reached'
            if wait:
                self.note(f'waiting: {wait}')
            else:
                self.start()
        self.export()


def main() -> None:
    LOCAL.mkdir(exist_ok=True)
    settings = read_env(HERE / '.env')
    for name in ('FACET_FOLDER', 'PHOTO_FOLDER'):
        if not settings.get(name):
            with (LOCAL / 'scan-jobs.log').open('a', encoding='utf-8') as log:
                print(f'{time.strftime(TIME)} cannot start: {name} is empty in {HERE / ".env"}', file=log)
            sys.exit(1)
    facet = Path(settings['FACET_FOLDER'])
    os.environ.update(read_env(facet / '.env'))
    (LOCAL / 'scan.pid').write_text(str(os.getpid()), encoding='utf-8')
    scanner = Scanner(facet, Path(settings['PHOTO_FOLDER']))
    while True:
        try:
            scanner.step()
        except Exception as error:  # Anything unexpected must not end weeks of scanning; the log tells.
            scanner.note(f'problem: {error!r}')
            time.sleep(60)
        time.sleep(CHECK_SECONDS)


if __name__ == '__main__':
    main()
