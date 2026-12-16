# source_code_context retrieval eval

Measures how well `source_code_context` finds the code a real change touched. Give it a task, take
the ranked symbols, and score them against the files and definitions the change edited. Nothing
calls a model, so the same tool build and dataset always give the same numbers.

## Commands

```sh
# Once per shell: the build needs the guest artifacts (see AGENTS.md)
make js-guest syntax-guest
export WORKCELL_JS_GUEST_WASM=$PWD/target/js-guest/js-guest.wasm
export WORKCELL_TYPESCRIPT_JS_GZ=$PWD/target/js-guest/typescript.js.gz
export WORKCELL_SYNTAX_GUEST_WASM=$PWD/target/syntax-guest/syntax-guest.wasm

python3 scripts/source-code-eval/mine.py [--repos zed,codex] [--depth 400] [--per-repo 60]
python3 scripts/source-code-eval/run.py --label baseline [--split heldout] [--repos ...] [--jobs 2]
python3 scripts/source-code-eval/compare.py <cache>/results/baseline.jsonl <cache>/results/candidate.jsonl --split heldout
python3 scripts/source-code-eval/run.py --report <cache>/results/baseline.jsonl

# Optional Loc-Bench slice (needs network)
python3 scripts/source-code-eval/locbench.py fetch --n 20
python3 scripts/source-code-eval/run.py --dataset <cache>/datasets/locbench.jsonl --label locbench-baseline
```

`run.py` builds `workcell/crates/source-code-tools/examples/retrieval_eval.rs` in release and runs it
once per repository. To score another build, such as a clean checkout of `main` in its own worktree
and target directory, pass that build's binary with `--runner`. To run the runner by hand on one
repository:

```sh
cargo run --release --example retrieval_eval -p workcell-source-code-tools -- \
    --root <worktree> --instances <file.jsonl> --out <results.jsonl> [--limit 50]
```

The runner checks out each instance's parent revision in its root. When it finishes, it puts every
root back on the revision it started at.

## Caches

Everything lives under `$SOURCE_CODE_EVAL_CACHE`, which defaults to `~/.cache/caudra-source-code-eval`:

- `repos/<name>`: shallow clones (`--depth 400 --single-branch`)
- `worktrees/<name>`: the detached worktrees the runner checks out
- `datasets/mined.jsonl`, `datasets/mined.lock`: the mined instances, plus each repo's split, clone
  HEAD and counts
- `datasets/locbench.jsonl`, `locbench/`: Loc-Bench rows and one depth-1 checkout per instance
- `runs/<label>/`: each repo's instances, results and runner log
- `results/<label>.jsonl`: one result row per instance

## Dataset

`mine.py` keeps non-merge commits whose parent is in the shallow history. A kept commit:

- changes 1 to 3 production code files and at most 200 lines in them. Test files do not count
  toward either limit and are never gold.
- has a subject of at least 4 words that is not a merge, revert, release, bump, format, lint, typo,
  rename or changelog commit.

The task is the commit message, with trailers and `(#123)` references removed, capped at 2,000
characters. Gold files are the production files the commit modified; a file it added is never gold.
Each repo contributes at most `--per-repo` instances, chosen by the SHA-256 of the instance id.

The split is frozen and keeps repositories apart. A repo is held out when the first byte of
`sha256("caudra-sce-v1:" + name)` is below `0x60`, which today holds out zed and codex. If that
split ever lost Rust or TypeScript on either side, `FALLBACK_SPLIT` in `mine.py` would take over,
and `mined.lock` records which one was used. Tune on dev, and accept on held-out.

Loc-Bench instances use Ripwire's split (`ripwire-a7-v2`), and its train half is labelled `dev`.
Their gold definitions are Loc-Bench's `edit_functions`, with `Class.method` reduced to `method`.

## Metrics

Results are deduplicated by file, in rank order, to give the file ranking.

- `file@k` (k = 1, 3, 5, 10): any gold file is among the first k files.
- `file_all@10`: every gold file is among the first 10 files.
- `file_mrr`: 1 / rank of the first gold file, or 0 when none is among the results (default limit 50).
- `fn@k` (k = 5, 10): any gold definition (path and name) is among the first k results. Mined gold
  definitions are the innermost definitions at the parent whose lines overlap a hunk's old side. A
  pure insertion counts the line it follows. Only instances with at least one gold definition count
  toward `fn@k`, and `nfn` shows how many did.
- `med_bytes`, `med_ms`: the median rendered answer size, and the median wall time of the call,
  graph build included.

An instance that fails is recorded with its error. It counts as a miss on every file metric and is
left out of `fn@k`.

`compare.py` pairs instances by id and drops any that failed in either run. For each metric it shows
both means, the delta, and two 95% bootstrap intervals (10,000 draws, fixed seed): `repo_*`
resamples whole repositories, and `inst_*` resamples instances within each repository. Held-out has
two repositories, so `repo_*` there only spans their two deltas; gate on `inst_*` and read `repo_*`
as a check that neither repository regressed.

A ranking change is accepted when dev `file@10` or `fn@10` improves, and on held-out neither delta
is negative and `inst_low` on both is at least -0.030. With 120 held-out instances, one flipped
instance moves `file@10` by 0.008, so a tighter floor rejects changes that alter a handful of
rankings in either direction.
