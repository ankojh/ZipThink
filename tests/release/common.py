"""One release build, shared by the three tests.

`ZIPTHINK_CANDIDATE` names a candidate that is already built. Otherwise `dist/`
is used if it is of the current commit, and built if not."""

import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import release  # noqa: E402

# Planted where a careless package would pick them up, then searched for.
MARKERS = [
    "zt-planted-dotenv-8f3a",
    "zt-planted-settings-27bd",
    "zt-planted-capture-c650",
    "sk-ant-zt-planted-environment-e1d9",
]
_built: Path | None = None


def plant() -> list[Path]:
    """Local settings, a credential and captured data, as a developer's checkout
    might hold them. Returns the files made, to remove."""
    files = {
        ".env": f"ANTHROPIC_API_KEY={MARKERS[0]}\n",
        "config/local.yaml": f"token: {MARKERS[1]}\n",
        "docs/captured-planted.db": MARKERS[2],
    }
    made = []
    for name, text in files.items():
        path = ROOT / name
        if not path.exists():
            path.write_text(text)
            made.append(path)
    return made


def candidate() -> Path:
    global _built
    if _built:
        return _built
    if given := os.environ.get("ZIPTHINK_CANDIDATE"):
        _built = Path(given).resolve()
        return _built
    dist = ROOT / "dist"
    head = release.git("rev-parse", "HEAD")
    try:
        ready = json.loads((dist / "manifest.json").read_text())["revision"] == head
    except (OSError, ValueError, KeyError):
        ready = False
    if not ready:
        made = plant()
        try:
            environment = os.environ | {"ANTHROPIC_API_KEY": MARKERS[3]}
            subprocess.run(
                [sys.executable, ROOT / "scripts/release.py", "build", "--out", dist],
                env=environment,
                check=True,
            )
        finally:
            for path in made:
                path.unlink()
    _built = dist
    return _built
