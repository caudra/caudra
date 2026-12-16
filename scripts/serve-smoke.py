#!/usr/bin/env python3
"""Check that a release binary serves the embedded web UI, not the placeholder.

Runs `caudra serve` in its own namespace and
temporary directories, and fetches `/`. A binary built without the web-ui
feature answers with the placeholder page and fails the check.
"""

import argparse
import os
import queue
import re
import subprocess
import sys
import tempfile
import threading
import urllib.request
from pathlib import Path

NAMESPACE = "serve-smoke"
ENV_PREFIX = "CAUDRA_"
# Short names keep the server's socket inside the 103 bytes macOS binds, once
# Caudra resolves the temp directory to /private/var/folders/...
XDG_HOMES = {
    "XDG_CONFIG_HOME": "config",
    "XDG_STATE_HOME": "state",
    "XDG_DATA_HOME": "data",
    "XDG_CACHE_HOME": "cache",
}
CONFIG_FILE = "caudra.toml"
GLOBAL_CONFIG = re.compile(r"^\s+global\s+\S+\s+(?P<path>.+)$")
CONFIG_VERSION = re.compile(r"^\s+format\s+version\s+(?P<version>\d+)$")
READY_LINE = "Caudra server ready"
ORIGIN = re.compile(r"http://[^/\s]+")
LINE_TIMEOUT_SECONDS = 60
EXIT_TIMEOUT_SECONDS = 30
WEB_UI_MARK = "/assets/"
PLACEHOLDER_MARK = "placeholder"


def isolated_env(home: Path) -> dict[str, str]:
    env = {
        name: value
        for name, value in os.environ.items()
        if not name.startswith(ENV_PREFIX)
    }
    env["CAUDRA_NAMESPACE"] = NAMESPACE
    for variable, name in XDG_HOMES.items():
        env[variable] = str(home / name)
    return env


def global_config(binary: str, home: Path, env: dict[str, str]) -> tuple[Path, str]:
    listing = subprocess.run(
        [binary, "config", "files"],
        cwd=home,
        env=env,
        capture_output=True,
        text=True,
        check=True,
    ).stdout.splitlines()
    section = listing[
        listing.index(next(l for l in listing if l.startswith(CONFIG_FILE))) :
    ]
    path = next(m["path"] for l in section if (m := GLOBAL_CONFIG.match(l)))
    version = next(m["version"] for l in section if (m := CONFIG_VERSION.match(l)))
    return Path(path.strip()), version


def served_origin(server: subprocess.Popen[str]) -> str:
    lines: queue.Queue[str] = queue.Queue()

    def read() -> None:
        assert server.stdout is not None
        for line in server.stdout:
            lines.put(line.rstrip("\n"))

    threading.Thread(target=read, daemon=True).start()
    ready = lines.get(timeout=LINE_TIMEOUT_SECONDS)
    if ready != READY_LINE:
        sys.exit(f"caudra serve printed {ready!r}, not {READY_LINE!r}")
    login = lines.get(timeout=LINE_TIMEOUT_SECONDS)
    origin = ORIGIN.search(login)
    if origin is None:
        sys.exit(f"caudra serve printed no sign-in link: {login!r}")
    return origin[0]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary", help="the caudra binary to check")
    binary = str(Path(parser.parse_args().binary).resolve())
    with tempfile.TemporaryDirectory() as directory:
        home = Path(directory)
        env = isolated_env(home)
        config, version = global_config(binary, home, env)
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(f"version = {version}\n")
        server = subprocess.Popen(
            [binary, "serve", "--port", "0"],
            cwd=home,
            env=env,
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            origin = served_origin(server)
            with urllib.request.urlopen(
                f"{origin}/", timeout=LINE_TIMEOUT_SECONDS
            ) as reply:
                page = reply.read().decode()
        finally:
            server.terminate()
            server.wait(timeout=EXIT_TIMEOUT_SECONDS)
    if WEB_UI_MARK not in page or PLACEHOLDER_MARK in page:
        sys.exit(f"{origin}/ served the placeholder page, not the web UI:\n{page}")
    print(f"{origin}/ serves the embedded web UI")


if __name__ == "__main__":
    main()
