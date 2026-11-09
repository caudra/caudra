"""Nextest setup script: give the test run a cache directory of its own.

Caudra reads its model catalog, xAI catalog and version check from the cache directory, and a
test process that touches them would otherwise read the developer's: slower, and the results
would depend on what was cached. Nextest exports what this writes to `NEXTEST_ENV` to every test.
"""

import os
import tempfile


def main() -> None:
    cache = tempfile.mkdtemp(prefix="caudra-test-cache-")
    with open(os.environ["NEXTEST_ENV"], "a", encoding="utf-8") as env:
        env.write(f"XDG_CACHE_HOME={cache}\n")


if __name__ == "__main__":
    main()
