"""Reads the .env files of these scripts and of Facet."""

from pathlib import Path


def read_env(file: Path) -> dict[str, str]:
    """The settings in a .env file, or none without one."""
    if not file.exists():
        return {}
    lines = [line.strip() for line in file.read_text(encoding='utf-8').splitlines()]
    return dict(line.split('=', 1) for line in lines if '=' in line and not line.startswith('#'))
