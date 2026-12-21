"""Finds the noground agent: the Linux program that runs inside the sandbox, next to the screen."""

from __future__ import annotations

import hashlib
import os
import urllib.request
from pathlib import Path

from . import __version__

ASSET = "noground-x86_64-unknown-linux-musl"
REPO = "tcmartin/noground"
# The SHA-256 of the released agent for this version, filled in when the release is made.
SHA256 = "f7ae4ed2b3bfc8d64b24deaff694cdc8bc317e78ecd106e99bf84ab00d8b7e34"


def agent_path(path: str | None = None) -> str:
    """The agent binary to put into sandboxes.

    In order: `path`, the NOGROUND_AGENT environment variable, a cached download, then a fresh download of the
    release that matches this package from GitHub, checked against the SHA-256 recorded in this package.
    The binary is static, so it runs on any x86-64 Linux.
    """
    for p in (path, os.environ.get("NOGROUND_AGENT")):
        if p:
            if not os.path.isfile(p):
                raise FileNotFoundError(f"noground agent not found at {p}")
            return p
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "noground" / f"{__version__}" / ASSET
    if cache.is_file():
        return str(cache)
    cache.parent.mkdir(parents=True, exist_ok=True)
    url = f"https://github.com/{REPO}/releases/download/v{__version__}/{ASSET}"
    tmp = cache.with_suffix(".part")
    h = hashlib.sha256()
    with urllib.request.urlopen(url, timeout=120) as r, open(tmp, "wb") as f:
        while chunk := r.read(1 << 20):
            h.update(chunk)
            f.write(chunk)
    if not SHA256 or h.hexdigest() != SHA256:
        tmp.unlink(missing_ok=True)
        raise RuntimeError(f"the downloaded noground agent does not match this package (sha256 {h.hexdigest()}); not using it")
    tmp.chmod(0o755)
    tmp.replace(cache)
    return str(cache)
