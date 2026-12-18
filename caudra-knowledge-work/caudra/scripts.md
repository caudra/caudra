# Running a skill's scripts in Caudra

A few knowledge-work skills ship scripts, such as the Python scripts of `knowledge-work/bio-research/scvi-tools`. They are pages of this skill, not files on disk. To run one:

1. Load each script you need as a page, such as `knowledge-work/bio-research/scvi-tools/scripts/train_model.py`, and every page it imports, such as a sibling `utils/` package. A skill directory's listing, such as `knowledge-work/bio-research/nextflow-development/scripts`, names them all.
2. Write them with `file_write` under the scratch directory (the `Scratch directory` path in the Environment block, `$TMPDIR` in shell commands), keeping their paths below the skill: `$TMPDIR/knowledge-work/<area>/<skill>/scripts/...`.
3. Run them with `shell` from there. Install a missing dependency only after asking the user, into a virtual environment in the scratch directory, never into the system Python.

`code` runs JavaScript and TypeScript. `host.environment()` describes the shell host. If the user wants a separate Linux environment, load `caudra-computers` before using `computer` in `code`. Check which computer holds the inputs. Its disk and permissions are separate. Ask before moving private data, and never use a computer to bypass a refusal.

Write outputs the user keeps into the project or the folder the user named, not the scratch directory.
