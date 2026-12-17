---
title: "Shell parsing"
description: "How Caudra parses shell lines to scope permission rules, and when it falls back to asking."
---

Shell parsing determines whether you can [save a scope for each command](/docs/permissions/patterns/#per-command-scopes) or must review the [whole line](#lines-caudra-cannot-check).

## Commands and working directories

Caudra can offer separate scopes for commands that run in different working directories.

- Commands joined by `&&`, `||`, `;`, and pipes get a row each when Caudra can tell when and where each command runs.
- A reusable argument pattern needs one known working directory.
- When the working directory is unknown or ambiguous, Caudra asks you to review the exact call rather than guess a directory or learn a template for the sequence.
- Quotes keep argument boundaries. A wildcard in a rule matches complete arguments, or the rest of one argument after a [path component](#path-components), never arbitrary text.
- An allow for `git status *` excludes `/usr/bin/git status --short`. Deny and ask rules [match the executable by name](/docs/permissions/rules/#what-deny-and-ask-rules-see).

## Derived prefixes

Without a [suggested pattern](/docs/permissions/patterns/#suggested-patterns), a permission prompt starts on a prefix derived from the command if one exists.

| Command | Derived prefix | Rule |
|---|---|---|
| `rg needle src/` | `rg *` | A family whose first operand is data keeps the operand out of the rule |
| `npm run build` | `npm run build *` | A family whose subcommand sits behind a namespace token keeps both |
| `git commit -m "message"` | `git commit *` | Any other command offers its leading lowercase words |
| `docker -H tcp://host run nginx` | No prefix | A derived prefix never reaches past a flag |
| `git status` | No prefix | A prefix from the leading words must name more than the executable and leave at least one operand behind |
| `git checkout main` | No `git checkout main *` | A prefix that overlaps a built-in ask family would silence the `git checkout *` ask |

You can select other token prefixes, longest first. The prompt never starts on these alternatives.

- Unlike the derived prefix, they can include flags. A flag keeps its value when the value is not a flag and holds no `/` or `.`. `rustfmt --edition 2024 --check f.rs` offers `rustfmt --edition 2024 --check *`, `rustfmt --edition 2024 *`, and `rustfmt *`, and starts on the exact command.
- An extra prefix for the program alone is broad. It needs [confirmation](/docs/permissions/#confirming-broad-grants) and lasts at most this conversation while planning.
- The program alone is never offered for shells, interpreters, wrappers, or privileged and indirect commands such as `bash`, `python3`, `env`, `sudo`, and `eval`, because any use of those can run any code.
- Prefixes that overlap a built-in ask family are left out, so `git log -1` offers `git log -1 *` and `git log *` but not `git *`.

## Lines Caudra cannot check

When Caudra cannot check individual commands, the prompt shows one protected request and a `⚠` warning. Choose `Yes, run it once` (`Yes, run them once` for a batch) or `No, and tell the agent what to do instead`.

| Cause | Examples | Warning | Auto |
|---|---|---|---|
| Loops and conditions | `for`, `while`, `if`, `case`, functions | `Uses loops or conditions that rules can't check` | Screened |
| File redirects | `> out.txt`, or data in a heredoc such as `cat <<'EOF'` | `Redirects input or output in ways rules can't check` | Screened |
| Words built at run time | `$(…)`, `<(…)`, `$((…))`, `$HOME`, assignments, declarations such as `export A=1`, `cd` to a computed path, globs such as `*.rs` or `~/x*`, `unset PATH`, `set` options other than the [inert ones](#inert-variable-builtins) | `Builds part of the command only when it runs` | Screened |
| Wrappers | `env`, `time`, `xargs`, `command`, `builtin`, `coproc`, `exec`, `bash script.sh`, `setsid`, `flock`, a [runner](#runners) that hides its command such as `watch` or `strace`, a flag that runs a command such as `find -exec` | `Runs a command through another program` | Screened |
| Inline scripts | A heredoc or here-string fed to an interpreter, `python3 -c`, `node -e`, `bash -c` | `Runs inline Python that Caudra can't check`, naming the language | Screened |
| Indirect code | `eval`, `source`, `.` | `Runs code through eval or source` | Always asks |
| Privilege | `sudo`, `su`, `doas`, `runuser`, `pkexec`, `run0`, `sg`, `setpriv` | `Runs with elevated privileges` | Always asks |
| Unreadable | Syntax errors, an executable that is not literal, a subscript or computed name in `unset` or a declaration such as `unset 'a[$i]'`, a builtin that evaluates its words such as `let`, `read`, `printf -v`, `test -v`, `wait -p`, `mapfile -C`, `compgen -C`, or `declare -i`, also when `command` or `builtin` runs it, a `printf` format built at run time, other unsupported syntax | `Caudra couldn't read this command line` | Always asks |

Only [enforced Auto screening](/docs/permissions/auto-mode/#what-auto-runs) can approve lines marked `Screened` in the table. Without it, Auto asks.

- The most severe cause names the line, so `eval` in a loop always asks.
- A redirect to `/dev/null` or between descriptors, such as `2>&1`, keeps a line checkable.
- Caudra finds the commands inside loops, conditions, and substitutions, `[ … ]` tests included. It also parses literal shell code given to `bash -c` or fed to `bash` or `sh` on standard input, up to two shells deep. Code that is not literal, or nested deeper, is unreadable. [What deny and ask rules see](/docs/permissions/rules/#what-deny-and-ask-rules-see) covers how rules match such lines.
- Even when parsing succeeds, Caudra skips [pattern suggestions](/docs/permissions/patterns/#suggested-patterns) for interpreted code and suspicious values.

### Globs that stay checkable

A glob stays checkable when it starts with a letter, digit, `.`, `_`, `/`, `+`, `@`, `:`, `,`, or `=`, and holds nothing but those characters, `-`, the wildcards `*` and `?`, and bracket classes such as `[0-9]`.

`ls src/*` then gets a row and a ladder like any other command, a rule for `ls *` covers it, and deny and ask rules see it too. Any other glob is a word built at run time. A leading wildcard could expand to a name that reads as a flag, so write `./*.rs` rather than `*.rs`.

### Protected commands and broad grants

Only the unrestricted grants `any shell command` and `any command in this folder` cover [protected commands](#lines-caudra-cannot-check).

These grants already allow commands such as `tee` and interpreters reading scripts from standard input.

- Selecting one needs [confirmation](/docs/permissions/#confirming-broad-grants).
- Deny rules still apply.
- Built-in command-family asks do not reach protected commands, so a broad grant also silences those asks for them.

## Routine probes

Literal name lookups and the version checks below count as read-only and run without prompting by default.

- A name lookup qualifies when every name is literal, as in `command -v rg`, `type -t cargo`, or `which jq`.
- A version check qualifies when its only argument is one of these:

| Executables | Version argument |
|---|---|
| `python` | `--version`, `-V` |
| `node`, `npm`, `pnpm`, `yarn`, `perl` | `--version`, `-v` |
| `cargo`, `rustc`, `rustup` | `--version`, `-V` |
| `java` | `-version`, `--version` |
| `go` | `version` |
| `deno`, `bun`, `ruby`, `gcc`, `clang`, `make`, `cmake`, `git`, `just`, `rg`, `jq`, `uv`, `pip`, `pip3`, `nix`, `docker` | `--version` |

- Versioned names such as `python3.12` count as their interpreter.
- `python -v` starts a verbose interpreter and `ruby -v` reads a program from standard input, so neither is listed.
- A path-qualified executable such as `/usr/bin/python3 --version` still asks.

## Runners

A runner only changes how a command runs, so Caudra reads the runner's options and checks the command it starts.

`cargo test *` covers `timeout 60 cargo test`, and a `git push *` ask or deny reaches `nohup git push`. A rule learned from such a line names the command, so approving `timeout 60 cargo test` offers `cargo test *` and never `timeout 60 *`.

| Kind | Programs | Allows for the command | Deny and ask rules |
|---|---|---|---|
| Runner | `timeout`, `nohup`, `nice`, `stdbuf`, `ionice`, `chrt`, `taskset`, `chronic`, `ifne`, `unbuffer`, `caffeinate`, `eatmydata`, `xvfb-run`, `busybox`, `toybox` | Cover it | See the command |
| Wrapper that starts the command in a new session, under a lock, or in place of the shell | `setsid`, `flock`, `exec` | Do not reach past it | See the command |
| Wrapper that starts the command somewhere the line does not show, such as another root, namespace, schedule, tracer, or benchmark | `watch`, `strace`, `ltrace`, `valgrind`, `script`, `unshare`, `fakeroot`, `chroot`, `systemd-run`, `at`, `batch`, `nsenter`, `bwrap`, `firejail`, `entr`, `prlimit`, `numactl`, `hyperfine`, `flatpak-spawn`, `toolbox`, `distrobox-enter` | Do not reach past it | See [what deny and ask rules see](/docs/permissions/rules/#what-deny-and-ask-rules-see) |

Edge cases:

- `busybox` and `toybox` are multi-call binaries, so their first operand names the command they run.
- An option that writes a file or changes what the command sees turns a runner into a wrapper. `xvfb-run`'s `-e`, `-f`, `-l`, `-s`, and their long forms write an error or authority file, open the display to the network, or pass the X server any arguments, so `echo *` does not cover `xvfb-run -e run.log echo ok`.
- `nohup` writes `nohup.out` only when its output is a terminal. Caudra runs commands without one, so `nohup` stays a runner.
- In `timeout "$LIMIT" cargo test`, Caudra recognises the command but [flags the operand as built at run time](#lines-caudra-cannot-check). It could be an option that takes arguments. Deny and ask rules check every later word as a possible command, so `timeout "$V" 60 git push` matches a `git push *` deny.
- A value the shell may split or glob into several words hides where the command starts. `timeout $LIMIT cargo test` and `nice -n 1* cargo test` count as wrappers, and an allow for the command does not cover them.
- A runner whose options Caudra cannot read, or one given a shell string as in `flock build.lock -c make`, counts as a wrapper.

These lists are not exhaustive. Caudra checks a program it does not list as a command of its own, so a deny rule does not see what that program runs.

### Flags that run commands

Some flags make a program run another command, or write or delete the files it lists. A rule for the program does not cover them, so a line that uses one counts as a wrapper:

| Program | Flags |
|---|---|
| `find` | `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`, `-fls`, `-fprint`, `-fprint0`, `-fprintf` |
| `fd`, `fdfind` | `-x`, `--exec`, `-X`, `--exec-batch` |
| `rg` | `--pre`, `--hostname-bin` |
| `sort` | `--compress-program` |
| `tar` | `-I`, `--use-compress-program`, `--to-command`, `--checkpoint-action`, `-F`, `--info-script`, `--new-volume-script`, `--rsh-command`, `--rmt-command` |
| `rsync` | `-e`, `--rsh`, `--rsync-path` |
| `git` | `-c`, `--config-env`, and `--exec-path=` before the subcommand |

The read-only check refuses the flags in the table. `find *` still covers `find . -name x`.

## Inert variable builtins

Clearing a variable or setting an error option counts as read-only, so `unset FOO; set -euo pipefail; cargo test` gets one row, for `cargo test`. Configured ask and deny rules for `unset` and `set` still apply.

| Builtin | Counts as read-only when |
|---|---|
| `unset` | Every operand is a plain name and none is a variable Bash itself reads: `PATH`, `HOME`, `CDPATH`, `PWD`, `OLDPWD`, `IFS`, `ENV`, or `BASH_ENV` |
| `set` | It only turns `-e`, `-u`, `-x`, `pipefail`, `errexit`, `nounset`, or `xtrace` on or off |

Without `PATH`, for example, Bash looks commands up in the working directory, so `unset PATH; make` runs `./make`.

Other variable builtins:

- A declaration that sets or marks a variable, such as `export A=1`, `export A`, `declare -x A`, `readonly A`, or `local x=1`, builds the command at run time. Any variable can change what a later program does, as `GIT_SSH_COMMAND` and `LD_PRELOAD` do.
- Bash evaluates a subscript such as `a[$(id)]` as arithmetic, so a name that is not plain makes the line unreadable.
- A form that only prints variables, such as bare `set`, `export -p`, or `declare -p HOME`, gets a row like `printenv`, because its output can show credentials.

## How approved commands run

Caudra runs the reviewed command text unchanged. An approved command can still reach files, the network, and inherited environment variables: the initial working directory is context, not confinement.

- On Unix, Caudra starts an absolute Bash path with `--noprofile --norc -c`, so it loads no login files or shell startup hooks. It still forwards `PATH`, proxy settings, and a few basic variables. This does not isolate the commands or their own configuration. [Shell host configuration](/docs/cli/#shell-host-configuration) covers which Bash runs.
- Caudra may shorten completed output before the model receives it. The TUI shows raw output while the command runs, then a labelled filtered view that you can switch back to raw.

The built-in read-only check is strict about mutation flags, executable paths, expansions, and named file operands.

- `git branch -D`, tag creation, and reflog expiration do not get read-only authority.
- A path-qualified executable such as `./cat` does not get the built-in reader allowance.
- An explicitly named protected operand such as `.env` needs review.
- Build and test commands are not read-only.
- The check does not contain recursive reads, program configuration, or repository code.

`execution_environment`, which a snippet calls as `host.environment()`, needs approval under normal prompting policy. Its fixed probes can run sudo policy hooks or refresh credentials. A remembered exact grant avoids repeated prompts without treating the tool as a pure read. Plan mode asks before running it as well, and [Plan mode](/docs/permissions/#plan-mode) describes which grants apply there.

## Path components

The [scope ladder](/docs/permissions/patterns/#per-command-scopes) offers prefixes within a word after `/`, `=`, `:`, or `@`, where `Ctrl+W` also stops in the composer.

A dot, a dash, or an underscore never cuts a word, so `file.tar.gz` and `kebab-case` stay whole. Each cut is offered twice: `gh api repos/acme/*` allows one word under `repos/acme/` with nothing after it, and `gh api repos/acme/* *` also allows any arguments after that word. `gh api repos/acme/tool/issues` climbs like this:

```
this exact command
gh api repos/acme/tool/*
gh api repos/acme/tool/* *
gh api repos/acme/*
gh api repos/acme/* *
gh api repos/*
gh api repos/* *
gh api *
gh *
```

- Cuts never change where the row starts.
- A word followed by more words offers only the rungs ending in ` *`, so `docker -H tcp://host run nginx` offers `docker -H tcp://* *`.
- A flag value is cut too, so `gh pr list --repo=acme/tool` offers `gh pr list --repo=acme/*` and `gh pr list --repo=*`, and still starts on `gh pr list *`.
- A word offers at most its eight deepest cuts.
- Shells, interpreters, wrappers, and privileged and indirect commands get no cuts, because the start of their word can be the start of the code they run.
- Cuts that overlap a built-in ask family are left out, as prefixes are.
- An older Caudra cannot open permission state that remembers a cut, as [Storage and recovery](/docs/permissions/rules/#storage-and-recovery) describes.

The open part of the word must reach the command exactly as written. It cannot hold a blank, a `..` component, or anything the shell would expand or read as an operator, so `gh api repos/acme/*` covers neither `gh api repos/acme/../other` nor `gh api repos/acme/$(id)`. Quoting is fine, so `gh api 'repos/acme/tool?state=open'` is covered.
