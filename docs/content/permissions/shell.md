---
title: "Shell parsing"
description: "How Caudra parses shell lines to scope permission rules, and when it falls back to asking."
---

Bash analysis starts from the normalized initial working directory and tracks the possible directory at each command. Basic `&&`, `||`, `;`, and pipeline expressions can receive per-command scopes when control flow and context are proven. Reusable argument patterns require one known effective workdir. Unknown or ambiguous context falls back to manual exact-call review instead of assuming a directory or learning a sequence template.

The parser preserves executable directory prefixes for allow matching. `/usr/bin/git status --short` therefore does not inherit `git status *` authority. Deny and ask rules also check the normalized executable name, so `rm *` still restricts `/bin/rm`. Quotes keep argument boundaries, and a wildcard consumes complete arguments, or the rest of one argument after a [path component](#path-components), rather than arbitrary text.

A shell prompt can offer a token prefix derived from the reviewed command. A curated table names the families whose first operand is data rather than a subcommand, so `rg needle src/` offers `rg *` and keeps the search term out of the rule. The table also names the families whose subcommand sits behind a namespace token, so `npm run build` offers `npm run build *`. Outside the table the leading lowercase words become the prefix, so `git commit -m "message"` offers `git commit *`. This prefix heuristic is separate from generic argument-pattern recognition.

A derived prefix never reaches past a flag, so `docker -H tcp://host run nginx` offers no prefix. A prefix taken from outside the table must name more than the executable and must leave at least one operand behind, which is why `git status` offers no prefix. Caudra also avoids deriving prefixes that overlap a default ask family, because storing `git checkout main *` would silence the `git checkout *` ask.

A command's ladder also offers its other token prefixes, from the longest to the shortest, though a row never starts on one. Unlike the derived prefix, they can include flags. A flag keeps its value when the value is not a flag and holds no `/` or `.`, so `rustfmt --edition 2024 --check f.rs` offers `rustfmt --edition 2024 --check *`, `rustfmt --edition 2024 *`, and `rustfmt *`, and starts on the exact command. The shortest prefix names the program alone and is broad. It needs [confirmation](/docs/permissions/#confirming-broad-grants) and lasts this conversation at most while planning. It is never offered for shells, interpreters, wrappers, or privileged and indirect commands such as `bash`, `python3`, `env`, `sudo`, and `eval`, because any use of those can run any code. Prefixes that overlap a default ask family are left out, so `git log -1` offers `git log -1 *` and `git log *` but not `git *`.

Some lines cannot be checked command by command. Caudra then reviews the whole line as one protected request, names the cause in a `⚠` line, and offers only `Yes, run it once` and `No`:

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

The most severe cause names the line, so `eval` in a loop always asks. A redirect to `/dev/null` or between descriptors, such as `2>&1`, keeps a line checkable. Caudra looks inside loops, conditions, and substitutions for the commands they run, `[ … ]` tests included. It also parses literal shell code given to `bash -c` or fed to `bash` or `sh` on standard input, up to two shells deep. Code that is not literal, or nested deeper, is unreadable. [Auto mode](/docs/permissions/auto-mode/) describes screening.

A glob stays checkable when it starts with a letter, digit, `.`, `_`, `/`, `+`, `@`, `:`, `,`, or `=`, and holds nothing but those characters, `-`, the wildcards `*` and `?`, and bracket classes such as `[0-9]`. `ls src/*` then gets a row and a ladder like any other command, a rule for `ls *` covers it, and deny and ask rules see it too. Any other glob is built at run time. A leading wildcard could expand to a name that reads as a flag, so write `./*.rs` rather than `*.rs`.

Interpreted payloads and sensitivity guards also prevent argument-pattern suggestions. Successful parsing alone does not establish reusable authority.

Configured allows, scope allows, and command patterns never cover a protected command. The two unrestricted shell authorities do, because they already authorize any command the user can write, including `tee` and an interpreter reading a script from standard input. Selecting one needs [confirmation](/docs/permissions/#confirming-broad-grants). Deny rules still apply. Builtin command-family asks do not reach protected commands, so a broad grant also silences those asks for them.

Routine probes count as read-only, so they do not ask. A name lookup qualifies when every name is literal, as in `command -v rg`, `type -t cargo`, or `which jq`. A version check qualifies when its only argument is one of these:

| Executables | Version argument |
|---|---|
| `python` | `--version`, `-V` |
| `node`, `npm`, `pnpm`, `yarn`, `perl` | `--version`, `-v` |
| `cargo`, `rustc`, `rustup` | `--version`, `-V` |
| `java` | `-version`, `--version` |
| `go` | `version` |
| `deno`, `bun`, `ruby`, `gcc`, `clang`, `make`, `cmake`, `git`, `just`, `rg`, `jq`, `uv`, `pip`, `pip3`, `nix`, `docker` | `--version` |

Versioned names such as `python3.12` count as their interpreter. `python -v` starts a verbose interpreter and `ruby -v` reads a program from standard input, so neither is listed. A path-qualified executable such as `/usr/bin/python3 --version` still asks.

## Runners

Some programs only change how a command runs: `timeout`, `nohup`, `nice`, `stdbuf`, `ionice`, `chrt`, `taskset`, `chronic`, `ifne`, `unbuffer`, `caffeinate`, `eatmydata`, `xvfb-run`, `busybox`, and `toybox`. `busybox` and `toybox` are multi-call binaries, so their first operand names the command they run. Caudra reads the options of each runner and checks the command it starts. `cargo test *` covers `timeout 60 cargo test`, and a `git push *` ask or deny reaches `nohup git push`. A rule learned from such a line names the command, so approving `timeout 60 cargo test` offers `cargo test *` and never `timeout 60 *`.

An option that writes a file or changes what the command sees makes a runner a wrapper, so an allow for the command does not cover it. These are `xvfb-run`'s `-e`, `-f`, `-l`, `-s`, and their long forms, which write an error or authority file, open the display to the network, or pass the X server any arguments, so `echo *` does not cover `xvfb-run -e run.log echo ok`. `nohup` writes `nohup.out` only when its output is a terminal. Caudra runs commands without one, so `nohup` stays a runner.

A runner's operand built at run time keeps the line checkable when Caudra still finds the command, so `timeout "$LIMIT" cargo test` counts as a word built at run time. Such a word may also be an option that takes the next words, so deny and ask rules check a command at every word after it, and `timeout "$V" 60 git push` matches a `git push *` deny. A value the shell may split or glob into several words hides where the command starts, so `timeout $LIMIT cargo test` and `nice -n 1* cargo test` count as wrappers, and an allow for the command does not cover them. A runner whose options Caudra cannot read, or one given a shell string as in `flock build.lock -c make`, also counts as a wrapper.

`setsid`, `flock`, and `exec` start the command they name, but in a new session, while holding a lock, or in place of the shell, so they count as wrappers. Deny and ask rules see the command behind them, and allows do not reach past them.

These runners start their command somewhere the line does not show, such as another root, namespace, schedule, tracer, or benchmark, so they count as wrappers: `watch`, `strace`, `ltrace`, `valgrind`, `script`, `unshare`, `fakeroot`, `chroot`, `systemd-run`, `at`, `batch`, `nsenter`, `bwrap`, `firejail`, `entr`, `prlimit`, `numactl`, `hyperfine`, `flatpak-spawn`, `toolbox`, and `distrobox-enter`.

These lists are not exhaustive. Caudra checks a program it does not list as a command of its own, so a deny rule does not see what that program runs.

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

`find *` still covers `find . -name x`, and the read-only check refuses the same flags.

## Inert variable builtins

Clearing a variable or setting an error option also counts as read-only, so `unset FOO; set -euo pipefail; cargo test` gets one row, for `cargo test`. `unset` qualifies when every operand is a plain name and none is a variable Bash itself reads: `PATH`, `HOME`, `CDPATH`, `PWD`, `OLDPWD`, `IFS`, `ENV`, or `BASH_ENV`. Without `PATH`, for example, Bash looks commands up in the working directory, so `unset PATH; make` runs `./make`. `set` qualifies when it only turns `-e`, `-u`, `-x`, `pipefail`, `errexit`, `nounset`, or `xtrace` on or off. Configured ask and deny rules for `unset` and `set` still apply.

Declarations that set or mark a variable, such as `export A=1`, `export A`, `declare -x A`, `readonly A`, and `local x=1`, build the command at run time, because any variable can change what a later program does, as `GIT_SSH_COMMAND` and `LD_PRELOAD` do. Bash evaluates a subscript such as `a[$(id)]` as arithmetic, so a name that is not plain makes the line unreadable. Forms that only print variables, such as bare `set`, `export -p`, and `declare -p HOME`, get a row like `printenv`, because their output can show credentials.

Caudra executes the reviewed command text unchanged. Workcell may reduce completed shell output before the model receives it. The TUI shows raw output while the command runs, then switches to a labelled filtered view that the user can toggle back to raw.

On Unix, Workcell launches a host-bound absolute Bash executable with `--noprofile --norc -c`. It does not implicitly load login files or shell startup hooks. The existing environment allowlist still forwards `PATH`, proxy settings, and selected basic variables. This startup contract does not isolate the commands or their own configuration. See [Shell host configuration](/docs/cli/#shell-host-configuration) for executable selection.

The initial working directory is context, not confinement. An approved shell command can still access files, the network, and inherited environment variables.

The builtin read-only classifier is conservative about mutation flags, executable paths, expansions, and named file operands. For example, `git branch -D`, tag creation, and reflog expiration do not receive read-only authority. A path-qualified executable such as `./cat` does not inherit the builtin reader allowance, and an explicitly named protected operand such as `.env` requires review. These checks do not guarantee containment of recursive reads, program configuration, or repository code. Build and test commands are not read-only exemptions.

`execution_environment`, which a snippet calls as `host.environment()`, still requires explicit approval under normal prompting policy. Its fixed probes can invoke sudo policy hooks or refresh credentials. A remembered exact grant can avoid repeated prompts without treating the tool as a pure read. Plan mode asks before running it as well, and [Plan mode](/docs/permissions/#plan-mode) describes which grants apply there.

## Path components

Between two token prefixes, a ladder also cuts the word they differ by wherever a path component ends. It cuts after `/`, `=`, `:`, or `@`, where `Ctrl+W` also stops in the composer. A dot, a dash, or an underscore never cuts a word, so `file.tar.gz` and `kebab-case` stay whole. Each cut is offered twice. `gh api repos/acme/*` allows one word under `repos/acme/` with nothing after it, and `gh api repos/acme/* *` also allows any arguments after that word. `gh api repos/acme/tool/issues` climbs like this:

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

Cuts never change where the row starts. A word followed by more words offers only the rungs ending in ` *`, so `docker -H tcp://host run nginx` offers `docker -H tcp://* *`. A flag value is cut too, so `gh pr list --repo=acme/tool` offers `gh pr list --repo=acme/*` and `gh pr list --repo=*`, and still starts on `gh pr list *`. A word offers at most its eight deepest cuts.

The open part of the word must reach the command exactly as written. It cannot hold a blank, a `..` component, or anything the shell would expand or read as an operator, so `gh api repos/acme/*` covers neither `gh api repos/acme/../other` nor `gh api repos/acme/$(id)`. Quoting is fine, so `gh api 'repos/acme/tool?state=open'` is covered. Shells, interpreters, wrappers, and privileged and indirect commands get no cuts, because the start of their word can be the start of the code they run. Cuts that overlap a default ask family are left out, as prefixes are. Older binaries cannot open permission state that remembers a cut, as [Storage and recovery](/docs/permissions/rules/#storage-and-recovery) describes.
