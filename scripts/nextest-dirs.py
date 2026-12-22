"""Nextest setup script: give the test run per-user directories of its own.

Caudra keeps its config, session database, data and caches under the XDG base directories. A
test that resolved the developer's would read state that other Caudra processes change, migrate
the database, and depend on what was cached. Nextest exports what this writes to `NEXTEST_ENV`
to every test, so the whole run shares one fresh root.
"""

import os
import sys
import tempfile

BASES = {
    "XDG_CONFIG_HOME": "config",
    "XDG_DATA_HOME": "data",
    "XDG_STATE_HOME": "state",
    "XDG_CACHE_HOME": "cache",
}


def main() -> None:
    darwin = sys.platform == "darwin"
    root = tempfile.mkdtemp(
        prefix="caudra-test-", dir="/private/tmp" if darwin else None
    )
    with open(os.environ["NEXTEST_ENV"], "a", encoding="utf-8") as env:
        if darwin:
            env.write(f"TMPDIR={root}\n")
        env.writelines(
            f"{name}={os.path.join(root, role)}\n" for name, role in BASES.items()
        )


if __name__ == "__main__":
    main()
