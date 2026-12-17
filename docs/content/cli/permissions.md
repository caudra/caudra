---
title: "Permission rules from the shell"
description: "Audit permission events, discover command patterns, inspect and rebind stored rules with caudra permissions."
---

`caudra permissions` audits permission events, proposes command patterns, lists stored rules, repairs review descriptions, and previews a permission transfer, all without starting an agent.

| Subcommand | Does | Output |
|------------|------|--------|
| `audit` | Summarize permission log events | JSON |
| `discover` | Propose command patterns from history for review | Human-readable, or `--json` |
| `inventory` | List persistent and conversation rules | Human-readable, or `--json` |
| `repair-review` | Recover review descriptions of stored rules | Human-readable, or `--json` |
| `rebind` | Preview, then apply, a transfer of rules from an old root to a new one | JSON |

The TUI's [`/permissions` manager](/docs/permissions/rules/#stored-rules) provides `New`, `Edit`, `Duplicate`, `Copy`, and `Revoke`. These actions have no CLI subcommands.

## Choose the database

`discover`, `inventory`, `repair-review`, and `rebind` take `--database <ABSOLUTE_CAUDRA_DB>` before or after the subcommand. `audit` rejects it.

- The path must name an existing canonical absolute `caudra.db` file. Symlink and hard-link aliases are rejected.
- Selecting a database creates no database or directories.
- Inventory, repair, and rebind reports name the selected database path. Discovery reports a hashed source identity.
- Without `--database`, commands use this build's data namespace. Development builds default to `caudra-debug`, not the production `caudra` namespace.
- Keep the same `--database` selection when you move from inspection to apply.

To preview a repair of the standard Linux production database with a development binary, select it explicitly, and use your own path if your state directory differs:

```bash
./target/debug/caudra permissions repair-review \
  --database "$HOME/.local/state/caudra/caudra.db" --json
```

## Audit permission events

`caudra permissions audit` summarizes a bounded sample of permission log events without printing their values.

```bash
caudra permissions audit
caudra permissions audit --log permission-sample.jsonl \
  --since 2026-09-14T00:00:00Z --max-bytes 8388608
```

| Flag | Effect |
|---|---|
| `--log <JSON_LOG>` | Read this existing regular file instead of the current canonical log |
| `--since <RFC3339>` | Include prompt and decision events at or after this timestamp, each kind on its own |
| `--max-bytes <BYTES>` | How much to read from the end of the log. Defaults to 8 MiB, clamped to 1 byte through 32 MiB |

- `audit` creates no directories, does not open the permission database, and does not scan rotated logs or session history.
- The sample is one file's bounded tail. `audit` processes at most 50,000 complete lines forward within it and skips lines larger than 64 KiB. The output reports skipped partial or oversized lines and complete bytes left unprocessed.
- Concurrent appends, rotation, or truncation can leave the sample incomplete.
- Counts are log events, not deduplicated requests. There is no total-invocation denominator, so they cannot establish a prompt rate.
- The output separates explicit decisions, rule settlements, policy denials, and abandoned waits.
- Time and sample boundaries can leave waits incomplete. Waits include unattended time and can overlap, so they do not measure active human time.
- Commands, resources, identifiers, and arbitrary log strings are never printed.

## Inventory stored rules

`caudra permissions inventory` lists persistent rules across projects and conversation rules from stored sessions, revoked rules included.

```bash
caudra permissions inventory
caudra permissions inventory --json
caudra permissions inventory --project /work/new --known-root /work/old
```

| Flag | Effect |
|---|---|
| `--project <PATH>` | The project to check bindings against. Defaults to the current directory |
| `--known-root <ABSOLUTE_PATH>` | A path that can supply hash-verified scope labels. Repeat for more |
| `--json` | Export the raw structured records, with constraints and digests |

- Human output shows full IDs, creation and revocation times, binding status, authority, and sanitized review descriptions. Missing inputs and scopes are marked unavailable.
- Binding eligibility is not a full policy evaluation. It does not decide whether a particular call is allowed.
- Inspection changes no rules or other stored data.

## Discovering patterns from history

`caudra permissions discover` reads a bounded sample of local stored tool calls and proposes command patterns for review. It never executes history, installs rules, or changes authorization, and it has no apply mode.

```bash
caudra permissions discover
caudra permissions discover --project /work/app --limit 10 \
  --since 2026-09-14T00:00:00Z --json
caudra permissions --database "$HOME/.local/state/caudra/caudra.db" \
  discover --project /work/app --limit 5
```

To turn a proposal into a rule, choose [`Create permission` in `Discover`](/docs/permissions/patterns/#suggested-patterns) in the TUI. Check the current binding and review the draft before you choose `Save`. A matching live [approval prompt](/docs/permissions/patterns/#argument-pattern-inspector) can also grant a scope.

| Flag | Effect |
|---|---|
| `--project <ABSOLUTE_PATH>` | Match sessions whose current stored project cwd equals this path. Defaults to the current directory |
| `--limit <COUNT>` | Maximum proposals. Defaults to 10, clamped to 1 through 64 |
| `--since <RFC3339>` | Include history records created at or after this timestamp |
| `--json` | Emit pattern definitions, retained literal values, evidence, per-session counts, analysis diagnostics, assumptions, exclusions, and limits |
| `--database <ABSOLUTE_CAUDRA_DB>` | Read this database instead of the active data namespace |

Inputs:

- Use an absolute UTF-8 project path of at most 4,096 bytes, without parent components or control characters.
- Historical paths are read as written, without resolving them through today's filesystem. A session's current stored cwd only approximates its historical project.
- Timestamps describe when history was created, not when a command ran. Invalid, missing, or future dates are excluded.

### What a proposal means

Reports label every proposal as imported, with unknown outcomes and an unverified historical execution context.

- `context_verified` means analysis succeeded under these assumptions: standard Bash startup, no aliases, functions, traps, or command-not-found hook, standard builtins and directory variables, empty `CDPATH`, `lastpipe` off, and a logical `PWD` that matches the initial cwd. It does not prove the old command ran in that environment.
- A proposal keeps the executable, fixed arguments, argument count, and workdir bound.
- Variable slots start with the observed literal values and their observed joint combinations, without wildcards.
- An argument of unknown role after a fixed flag can select a program operation, so its position does not prove it is data. See the [argument pattern inspector](/docs/permissions/patterns/#argument-pattern-inspector) before you widen a slot.
- A proposal needs at least two observations across two independent parent sessions. Subagents do not count as independent parent sessions.
- Check the reported capacity exclusions. Input order can affect which proposals and evidence you see.
- A matching pattern does not establish full-call authorization. Source and operator obligations and unassessed program effects can remain outside the match. Counts and matches cannot establish a safe-approval percentage.
- Totals for omitted commands, source and effect obligations, and incomplete source or context cover all analysed calls. Use each proposal's own counts to judge its support.

### What the scan reads

`caudra permissions discover` considers native shell calls, including those in native batches.

- A call that permissions refused before it ran is skipped, including a refused command inside a batch. Reports count it as the `refused_call` exclusion. History saved by earlier versions does not record refusals, so its refused calls still count.
- Tool names alone do not authenticate historical identity.
- Text, tool outputs, MCP calls, unsupported expressions, sensitive-looking values, and interpreted payloads are excluded.
- Archives and deleted history are not scanned.
- Repeated history IDs count once, and conflicting copies are excluded.
- Support counts describe sampled records, not authoritative execution or success statistics.

The scan samples recent sessions first, within these limits. `--limit` changes the proposal cap, not these limits.

| Limit | Value |
|-------|-------|
| Sessions | 256 |
| History rows | 10,000 |
| History bytes | 16 MiB |
| Rows per parent session, main and subagent history together | 128 |
| Calls | 4,096 |
| Command analysis | 4 MiB |
| One row | 256 KiB |
| One command | 8 KiB |
| Time budget reported as `max_elapsed_ms` | 2,000 ms |

- Duplicates, invalid records, and skipped rows count toward the caps.
- The per-parent cap skips that session's remaining rows. The byte, call, and time limits can end the scan earlier.
- Reports show row and byte counts and cutoff flags for each parent sampled, plus the number of parents cut short. The sample is not representative and does not count every omitted row.
- A timeout leaves partial results. Cancellation discards every proposal.
- Conflicting access or an incomplete database can make storage unavailable. For older offline databases, close other readers before scanning.
- Check the reported phase limits, timeout, storage availability, and exclusions before you draw conclusions.

Retained literals can still contain private information, so inspect JSON before you share it. The TUI's [background discovery and Suggested list](/docs/permissions/patterns/#suggested-patterns) use imported proposals too and never grant them automatically.

## Repairing review descriptions

`caudra permissions repair-review` recovers the review descriptions of stored rules from local session history. It runs as a read-only dry run unless you add `--apply`.

```bash
caudra permissions repair-review
caudra permissions repair-review --json
caudra permissions repair-review --retry-unavailable --json
caudra permissions repair-review --apply
```

| Flag | Effect |
|---|---|
| `--retry-unavailable` | Also retry typed unavailable reviews and incomplete recovered reviews. Approved reviews stay untouched |
| `--apply` | Back up the database and apply the repairs |
| `--json` | Print aggregate counts only, never history or candidate values. The path is in `database` |

- The repair reads old review metadata across all persistent rules and stored conversation rules. It scans bounded local session history for tool inputs and resource candidates, and verifies them against the existing constraints before it stores sanitized descriptions.
- It never executes recovered commands, resolves historical paths through the current filesystem, or changes authorization. IDs, lifetimes, effects, revocations, and project bindings stay unchanged.
- Already typed reviews are skipped unless you add `--retry-unavailable`. Existing verified labels stay when the new scan still cannot recover those fields.
- The report gives the database path and counts of retried, repaired, recovered, and unavailable reviews, missing scope labels and inputs, scan limits, truncation, and invalid history rows.
- A recovered review can still have unavailable fields. History limits, redaction, and missing history can prevent full recovery. The command does not invert hashes or invent missing values.

To apply a repair:

1. Run the dry run, with `--retry-unavailable` if you want it, and check the counts.
2. Stop every Caudra session and close every storage reader that uses this database, including old Caudra versions and sessions in other projects.
3. Run `caudra storage path` with the production binary to locate its database, and compare it with the database path in the report.
4. Run the same command with `--apply`, keeping `--retry-unavailable` and the same `--database` selection.
5. Restart Caudra with the updated version, and inspect `/permissions` or `caudra permissions inventory` against the same database.

- `--apply` needs exclusive administrative access and checks that the stored metadata still matches. If access fails, close the remaining readers and repeat the dry run before applying.
- When there are reviews to repair, apply first creates an owner-only, checked SQLite backup named `caudra.db.permission-review-<ID>.bak` in the `backups/` directory beside the database. Human output prints its path after `SQLite backup:`, and JSON output reports it in `backup`. An apply with nothing to repair creates no backup.
- Keep the backup private. It holds the full database, including the old metadata, session history, messages, and decision records.
- A metadata-only repair needs no permission re-approval.

## Rebinding stored rules

`caudra permissions rebind` transfers permission rules from an old root to a new one. It runs as a read-only preview and selects nothing on its own.

```bash
caudra permissions rebind --old-root /work/old --new-root /work/new
caudra permissions rebind --old-root /work/old --new-root /work/new \
  --candidates candidates.json --select FULL_RULE_ID
```

| Flag | Effect |
|---|---|
| `--old-root <HISTORICAL_ABSOLUTE_PATH>` | The normalized historical absolute root. Its current symlink is never followed |
| `--new-root <CANONICAL_DIRECTORY>` | An existing canonical destination directory |
| `--candidates <JSON_FILE>` | Explicit hash candidates, at most 1 MiB |
| `--select <FULL_RULE_ID>` | A rule to transfer. Repeat for each rule, including affected global rules and restrictive rules you intend to transfer |
| `--apply` | Apply the selected replacements. Needs `--select` and `--confirm` |
| `--confirm <PREVIEW_FINGERPRINT>` | The top-level `confirmation` value of the reviewed preview, not the inventory fingerprint |

The candidate file has this shape:

```json
{"paths":["/work/old","/work/old/src"],"values":["git status --short"]}
```

- `paths` supplies historical absolute filesystem or workdir spellings. `values` supplies exact non-path resource text, such as a reviewed command.
- Candidates must match the stored hashes. They are never executed or kept as recovered display metadata.
- Root paths alone cannot identify arbitrary descendant hashes. There is no automatic history recovery, hash inversion, or rewriting of paths inside command text.
- Exact-input and selected-input constraints need fresh grants.

The preview classifies each row as verifiable, needs candidate, unaffected, unsupported, or restrictive-policy blocker. Review the old and new authority, the reasons, `partial_policy_transfer`, and `can_apply`.

- Unresolved or unselected affected deny and ask rules block related allows.
- A selected restrictive rule is copied, and its original stays active at the source. Only replaced allow originals are retired.
- A subset transfer is not the same as moving the whole policy.

To apply a transfer:

1. Close every session and storage reader that uses this database, including sessions in other projects.
2. Run the reviewed command again with the same roots, candidates, and selections, and add:

```bash
--apply --confirm PREVIEW_FINGERPRINT
```

- Apply rechecks the preview fingerprint, destination identity, resource aliases, and database access. A changed inventory or destination identity needs a fresh preview.
- Replacements record their source rules and stay bound to the destination path, not to a particular file at that path.
- The transfer is fresh destination authorization. It never transfers project-config trust or YOLO, and it never rebinds stored grants through symlinks. See [Permissions](/docs/permissions/) for runtime matching and prompt behavior.
- The TUI manager's `Copy` action leaves every source rule active. Revoking a copied source is a separate reviewed action.
