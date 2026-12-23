# Contributing to Caudra

Thank you for helping with Caudra. Bug reports, fixes, documentation, and new features are all welcome. This guide shows how to set up a checkout, which checks to run, and what a pull request needs. If something in it is wrong or unclear, an issue about that helps too.

Caudra is an independent fork, developed at [github.com/caudra/caudra](https://github.com/caudra/caudra). Issues and pull requests go there.

Everyone who takes part in the project follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Before you start

Search open and closed issues before you open a new one. Someone may already be working on it. Questions about setup or usage fit [Discussions Q&A](https://github.com/caudra/caudra/discussions/categories/q-a) better than an issue.

A good bug report names the version you run (`caudra --version`), your operating system and terminal, what you did, and what you expected instead. The issue forms ask for each of these. Logs help a lot, and `caudra logs` prints the latest records. Logs leave out prompt text, model output, and tool input. Provider error messages are kept in full, so read the log before you paste it into an issue.

Do not report a security vulnerability in a public issue. [SECURITY.md](SECURITY.md) explains how to report one privately.

For a larger change, open an issue first and describe your plan. That covers new features, new dependencies, and changes to permissions, stored data, or config formats. That way we can agree on the approach before you spend time on it.

## Set up a checkout

### With Nix

[Nix](https://nixos.org/download/) gives you everything in one step. `nix develop` opens a shell with the pinned Rust toolchain, rust-analyzer, and every tool the checks use. If you use [direnv](https://direnv.net), the `.envrc` in the repository loads that shell when you enter the directory.

### Without Nix

Install these yourself:

- [rustup](https://rustup.rs). `rust-toolchain.toml` pins Rust 1.100.1, and rustup fetches it with clippy, rustfmt, and the `wasm32-unknown-unknown` target the first time you build.
- clang with the WebAssembly backend, and `llvm-ar`, to build the QuickJS guest behind the `code` tool: `apt install clang llvm` or `brew install llvm`. On Windows, the LLVM installer's default location, `C:\Program Files\LLVM`, works.
- GNU Make and Bash for the targets in the `Makefile`, and [cargo-nextest](https://nexte.st) for the tests.
- Python 3, which runs the build helpers in `scripts/`, and [ripgrep](https://github.com/BurntSushi/ripgrep), which some tests call.
- [bun](https://bun.sh) 1.4.0 or newer for the web UI that the Make targets embed. Pass `WEB_UI=0` to build without it.
- [stylua](https://github.com/JohnnyMorganz/StyLua), [ruff](https://docs.astral.sh/ruff/), [ty](https://github.com/astral-sh/ty), and [cargo-machete](https://github.com/bnjbvr/cargo-machete) for the formatting and lint checks.

On Windows, run Make from Git Bash and install GNU Make separately. CI provisions GNU Make explicitly. The Makefile uses `python3` by default. If your Python 3 executable is named `python`, use `make PYTHON=python <target>`.

Build logic stays in Cargo and Python. A plain `cargo build` and docs generation do not require Bun, Node.js, or a website checkout. The Make targets that compile Caudra embed the web UI, so they run bun unless `CAUDRA_WEB_UI_DIST` names a stamped prebuilt one, as [Web UI](README.md#web-ui) describes.

### First build

```sh
git clone https://github.com/caudra/caudra
cd caudra
make run           # start a debug build
```

Cargo-compiling targets depend on `js-guest` automatically: `build`, `check`, `run`, `test`, `test-all`, `lint`, `install`, `install-fast`, `computer-node`, `gen-docs`, `gen-docs-check`, and the Workcell targets that compile Rust. It builds the QuickJS WebAssembly module and downloads the pinned TypeScript compiler that `workcell-js-runtime` embeds, so no manual bootstrap is needed. Later runs reuse both until their sources or the toolchain change. Run `make js-guest` for an optional warmup.

A debug build keeps its own config, sessions, sign-ins, and logs in `caudra-debug` directories, such as `~/.config/caudra-debug/`. Your everyday Caudra keeps using its own, and the two share only project `.caudra/` directories. Sign in once inside the debug build with `make run ARGS='-- auth login'`. The `run` target passes `ARGS` to Cargo, so arguments for Caudra go after the `--`. To choose another directory name, set `CAUDRA_NAMESPACE`.

### Caudra in a test computer

To try a change to the Caudra that runs [inside a computer](docs/content/computers/sessions.md), build it from your checkout, committed or not:

```bash
make computer-node COMPUTER=dev
```

It builds a static binary, packs it with its licenses, and hands it to your installed `caudra`, which restarts only Caudra in that computer. The first time, choose **Turn on** in the computer's **Sessions** tab, after `make computer-node` without `COMPUTER` staged a build. The first build downloads a pinned Zig, which compiles the C and C++ code for musl.

The first build compiles every dependency and takes much longer than the ones after it. Caudra's own crates are not optimized in this build, so it runs slower than a release.

The installed `caudra` needs no rebuild while its version, `WIRE_VERSION`, and `COMPUTER_PROTOCOL_VERSION` match the checkout's. `CAUDRA=path` picks another one. The target runs on x86-64 and ARM64 Linux.

When you change a message in `caudra-serve/src/link/computer/`, a test compares it with `samples-v1.json` there. Update the sample if no release has shipped the protocol version yet. Otherwise raise `COMPUTER_PROTOCOL_VERSION` and record the new samples.

### Git hooks

Run `make hooks` once per clone. It points `core.hooksPath` at `scripts/githooks/` in the main checkout, so every worktree of the clone uses the same hooks.

- `pre-push` refuses a push that adds a binary file over 256 KiB or any file over 8 MiB. It checks every commit in the push, so a file that a later commit deletes still counts. It skips objects that a remote-tracking branch already has. If a large file belongs in the repository, add its path or a glob to `scripts/large-files-allowlist.txt`, one per line. CI runs the same check on pull requests and on pushes to `main` and `release/**`, so `git push --no-verify` does not get a file past it.
- `post-checkout` runs when `git worktree add` creates a worktree. It copies `target/js-guest/` from the main checkout, so the new worktree neither rebuilds the QuickJS guest nor downloads TypeScript again. It also hard-links the build artifacts of registry crates from `target/debug/`.

## Everyday commands

The `Makefile` holds the commands that CI runs:

```sh
make check      # type-check every crate, without codegen
make lint       # clippy over the crates your changes touch, warnings are errors
make lint-all   # clippy over every crate
make test       # build every test, run the ones your changes reach
make test-all   # every test, under nextest
make fmt        # format the Rust, Lua, and Python sources
make gen-docs   # regenerate the generated docs
make ci         # most application CI checks in one go
```

Pass extra Cargo flags with `ARGS='...'`, such as `make build ARGS='--release'`, `make check ARGS='--all-targets'`, or `make test ARGS='--no-fail-fast'`.

On Apple Silicon, `make build` signs `caudra` with the hypervisor entitlement needed to run computers. After a plain Cargo build, run `python3 scripts/sign-macos.py target/debug/caudra`. Sign again after relinking or stripping the binary.

To boot a real test computer and download its Linux kernel, run `CAUDRA_COMPUTER_HVF=1 cargo nextest run -p caudra --test computer_runtime -E 'test(=caudra_runs_computers_as_its_own_runtime)'` on Apple Silicon. On Linux with KVM use `CAUDRA_COMPUTER_KVM=1` instead. Select only the cases you have images for. Set `CAUDRA_COMPUTER_DEV_IMAGE` and `CAUDRA_COMPUTER_DESKTOP_IMAGE` to native Ubuntu archives for the template and desktop cases.

To avoid downloading the kernel for each test, set `CAUDRA_COMPUTER_TEST_KERNEL` to the file that `caudra computer install-kernel` installed. Each test checks the file against the pinned digest before copying it into its own VM directory.

`make check` always covers the whole workspace, even if you add `-p` through `ARGS`. `make lint` runs Clippy on the crates that own your changed files, not on the crates that depend on them. If a change breaks a dependent, the `make test` build fails. A new warning in a dependent, such as a call to a function you deprecated, shows only in `make lint-all` and CI. It finds changed files the way `make test` does, and lints the whole workspace in the cases that run every test. `make lint-all` lints every crate, as CI does. `make test` builds every test binary, then runs the tests of the crates your branch changed and of every crate that depends on them. It compares against the merge base with the branch's upstream, else `main`, and counts uncommitted and untracked files. Set `TEST_BASE` to compare against another branch, as in `make test TEST_BASE=origin/main`. A change to `Cargo.lock`, a `Cargo.toml`, a `build.rs`, a `clippy.toml`, a `rust-toolchain.toml`, `.cargo/`, `.config/`, `scripts/`, or `workcell/crates/js-guest/` runs every test, and so does a branch with no changes. The selection follows Cargo dependencies, so it misses tests that reach code only at run time, such as the web e2e specs that start the binary. `make test-all` runs every test, as CI does. The full suite takes a while, so run Cargo directly while you work on one crate:

```sh
cargo check -p caudra-ui --tests
cargo clippy -p caudra-ui --tests -- -D warnings
cargo nextest run -p caudra-ui
```

The Make targets set `WORKCELL_JS_GUEST_WASM` and `WORKCELL_TYPESCRIPT_JS_GZ` to the files from `make js-guest`. Before using Cargo directly, run `make js-guest` if no Make build has prepared them yet, and export the same values in your shell. Then Cargo and Make build the same way, and switching between them does not trigger rebuilds. Without them, any build that includes `workcell-js-runtime` fails and names the fix:

```sh
export WORKCELL_JS_GUEST_WASM="$PWD/target/js-guest/js-guest.wasm"
export WORKCELL_TYPESCRIPT_JS_GZ="$PWD/target/js-guest/typescript.js.gz"
```

Make targets that run Cargo share one jobserver with every other checkout on the machine, so two worktrees building at once split the CPUs instead of each starting one job per CPU. The first of them starts a keeper process that holds `BUILD_JOBS` tokens, the CPU count by default. `make jobserver-status` shows how many tokens are free. A build stopped with Ctrl-C or killed keeps the tokens it held. On Linux the next Make target puts them back once no other build has the jobserver open. `make jobserver-reset` replaces the keeper at once, which also applies a changed `BUILD_JOBS`. `JOBSERVER=` turns the shared limit off for one command, and so does setting `CARGO_MAKEFLAGS` yourself. Windows has no shared limit. Cargo run directly ignores it unless you export the flags in your shell:

```sh
export CARGO_MAKEFLAGS="$(python3 scripts/host-jobserver.py ensure)"
```

Run tests with nextest rather than `cargo test`. nextest gives every test its own process, and some UI tests share global state that a single process would mix up.

Debug builds leave out debug info for dependencies and vendored C code, which keeps linking fast. Caudra's own crates keep it. To step into one dependency in a debugger, add `[profile.dev.package.<name>] debug = true` to `Cargo.toml`.

On Linux and macOS, `caudra` ends with `_exit` and skips the C runtime's exit handlers. Native libraries clean up in those handlers while other threads are still running, and aws-lc aborts any thread that starts a TLS handshake after its cleanup has run. Coverage and heap profilers write their results in those handlers, so set `CAUDRA_RUN_EXIT_HANDLERS=1` when running under one.

Before you ask for review, run `make ci`. CI also runs the macOS and Windows builds and the Nix build.

## MCP server tests

`make test-mcp-servers` runs the `code` tool against real MCP servers: server-everything, Executor, and Home Assistant, each pinned in a Dockerfile under `tests/mcp-servers/`. It needs Docker, and a remote daemon works through `DOCKER_HOST`. CI never runs these tests, and neither `make test` nor `make test-all` runs them. `scripts/mcp-servers.py` builds the images, starts and onboards Home Assistant, runs the tests, and then removes every container labelled `caudra-mcp-it`.

The tests in `caudra-workcell/tests/mcp_servers/` run fixed snippets through the `code` gateway. The ones in `tests/mcp_sessions/` drive the `caudra` binary over stream-json, as an SDK client would, and answer its permission prompts. Their model answers come from cassettes in `tests/mcp_sessions/cassettes/`, so they need no model and no credentials. When a change alters what Caudra asks the model, record them again with a real model:

```sh
CAUDRA_IT_RECORD=openai/gpt-6-luna CAUDRA_IT_LOGINS=~/.local/state/caudra-debug/auth make test-mcp-servers ARGS='-E "binary(mcp_sessions)"'
```

A recording copies the login a debug build saved from the directory `CAUDRA_IT_LOGINS` names, because tests never resolve your own state directory. Without it, an API key in the environment logs in. It copies the login only while it has at least 30 minutes left, because a copy that refreshed it would sign the original out. Only a test that passes replaces its cassettes. Underneath, `CAUDRA_PROVIDER_RECORD=<file>` and `CAUDRA_PROVIDER_REPLAY=<file>` make any Caudra process record or replay its model answers.

To work on one test, start the servers once with `eval "$(python3 scripts/mcp-servers.py up)"`, run `cargo nextest run` with `--run-ignored only`, and remove them with `python3 scripts/mcp-servers.py down`.

## Mobile app

`caudra-android/` is the native Android app. It uses Kotlin and Jetpack Compose, with a Rust terminal core in `caudra-android/terminal-core/`. The app has separate build and test targets. `make test` does not run them.

Use JDK 17, the repository's Rust toolchain, Bun, and the Android SDK in `ANDROID_HOME` (default `~/Android/sdk`). Install `platforms;android-37.0` and `build-tools;37.0.0` with `sdkmanager`. Gradle takes the diagram renderer and its licenses from the web UI's locked dependencies.

| Command | What it does |
|---------|--------------|
| `make mobile-check` | Builds the terminal bindings and host library, then runs the Android JVM tests without an emulator |
| `make mobile-android-test` | Runs the JVM tests and Android lint |
| `make mobile-android` | Builds a debug APK and checks native library alignment and push dependencies |
| `make mobile-android-dev` | Builds the unsigned tester APK and also checks its permissions. Sign it before installing |

For APKs, install `ndk;27.1.12297006` and the Android SDK command-line tools. Run `rustup target add x86_64-linux-android aarch64-linux-android`. `MOBILE_ABIS` defaults to `x86_64`. Use `MOBILE_ABIS=arm64-v8a` for an ARM64 phone or `MOBILE_ABIS=arm64-v8a,x86_64` for both. Set `ANDROID_BUILD_NUMBER` to the new version code. Use `MOBILE_GOOGLE_PUSH=0` to omit the embedded Google push distributor. Never commit a keystore.

## Where things live

| Path | What it holds |
|------|---------------|
| `src/` | The `caudra` binary: the command line, its subcommands, and startup |
| `caudra-*/` | The workspace crates, such as `caudra-agent` for the agent loop, `caudra-ui` for the terminal UI, and `caudra-providers` for model providers |
| `caudra-serve/web/` | The web UI that `caudra serve` embeds |
| `caudra-serve/web/client/src/` | The web UI's DOM-free client, imported through `@/`. `#web/` names the web UI's `src/` |
| `caudra-android/` | The native Android app and its terminal core |
| `docs/content/` | Canonical user docs, which also ship inside the binary |
| `docs/navigation.json` | Shared docs navigation groups and ordering |
| `docs/examples/` | Generated config examples, published at `/docs/*.example.toml` |
| `workcell/` | Workcell tools and supporting crates, built as local workspace members |
| `models/` | The model list bundled into every binary, pinned from [github.com/caudra/models](https://github.com/caudra/models) |
| `scripts/` | Build and maintenance scripts |
| `vendor/crossterm/` | A patched crossterm, kept until a release includes the fix that `Cargo.toml` describes |
| `tests/` | Integration tests for the binary |

The architecture section of [AGENTS.md](AGENTS.md) describes each crate in more detail.

## Writing code

[AGENTS.md](AGENTS.md) holds the full code guidelines. It is written for coding agents, and the same rules apply to everyone. In short:

- Write idiomatic Rust and keep it small. Every line should have a reason to be there, and a comment should explain only what the code cannot.
- Return `Result` instead of panicking. Use `thiserror` for domain errors, and `color_eyre` where the exact error matters less.
- Import types at the top of the file and use their short names. No wildcard imports.
- Put constants right after the imports, and avoid inline magic numbers and strings.
- Add a new dependency to the root `Cargo.toml` and use `workspace = true` in the crate. Check first whether an existing dependency already does the job.
- CI builds on Linux, macOS, and Windows, so keep platform-specific code behind `#[cfg(...)]`.

Put unit tests in a `#[cfg(test)]` module in the same file. Use `#[test_case]` for tables of cases, and give tests snake_case names. Test behavior and failure modes, and keep every test deterministic, which rules out sleeps. When a test checks an error or status message, compare it with a shared constant instead of a copied string.

## Things to keep in mind

- Work on an experimental feature stays behind its `[experimental]` switch. With the switch off, the feature shows no tools, commands, shortcuts, help entries, or status chips, and it does no work at startup.
- Do not add default key bindings that use Alt. By default, many macOS terminals do not send Option as Alt, so those keys would never arrive.
- Lua plugins are experimental too. When you change the Lua API, keep names close to Neovim's where that makes plugin code familiar. `make fmt` formats the Lua sources in `caudra-lua` with stylua.

## Docs

The user docs live in `docs/content/` as plain Markdown, with navigation in `docs/navigation.json`. The same pages are compiled into the binary for `/docs` and for the agent's `caudra-docs` skill. When a change alters what users see, update its page in the same pull request.

Some pages are generated by `caudra-docgen`: tools, providers, configuration, reference-configs, lua-api, plugins, keybindings, and commands. So are the `*.example.toml` files in `docs/examples/` and the text between `<!-- caudra-docgen:NAME -->` markers in other pages. Edit the source and run `make gen-docs`, never the output. For a new setting, the source is its metadata in `caudra-config`, which also feeds `caudra config example`. CI fails when the generated files are out of date.

Tests resolve every docs link and section anchor, so update the links when you rename a heading. [docs/AGENTS.md](docs/AGENTS.md) holds the voice, structure, and format rules. Source moves must preserve public `/docs/` URLs, example downloads, and section anchors.

The website at caudra.ai is built from these canonical sources. Native builds and offline docs read the checked-in sources directly.

## Keeping the model list current

Model prices, limits, defaults, and availability are data, kept in [github.com/caudra/models](https://github.com/caudra/models) rather than in this repository. Its [README](https://github.com/caudra/models#readme) explains how to change a model, refresh the models.dev import, audit the data, and run the daily `model-watch` automation. The data repository publishes a signed file to `https://models.caudra.ai/v1/models.json`, which running Caudra sessions check daily. The [Model list](https://caudra.ai/docs/providers/#model-list) docs describe what users see.

`caudra-models/` in this repository holds the file format, its validation and signing, and the `caudra-models` maintainer tool that the data repository builds from a pinned Caudra commit.

### Pin the bundled copy

Every Caudra binary bundles the model list from `models/bundled.json`. The build of `caudra-providers` compresses it into the binary. Before you prepare a release, pin the newest published file so new installs start from current data:

```sh
curl -fsSL --create-dirs -o target/models.json https://models.caudra.ai/v1/models.json
curl -fsSL -o target/models.json.sig https://models.caudra.ai/v1/models.json.sig
cargo run --locked -p caudra-models --features cli -- pin target/models.json models/bundled.json --sig target/models.json.sig
```

`pin` checks the signature against the keys built into Caudra, validates the file, and copies it byte for byte. It refuses a file whose `updated_at` is older than the current pin unless you pass `--allow-older`. The build of `caudra-providers` fails if the file does not validate, if its content hash does not match, or if it uses a `requires` token this build does not support. To pin a file you built locally in the data repository, pass `--unsigned` instead of `--sig`.

Unit tests in `caudra-providers` read their own frozen copy, `caudra-providers/src/model_data/fixture.json`, so a new pin does not change their expectations.

### Add a `requires` token

A provider or model entry that needs new Caudra code lists a token in its `requires`. A build that does not know the token hides the entry, and an explicit request for it fails with "needs a newer Caudra". A data change needs a token whenever an older build would misread the entry or send a different request. The format rules in the data repository's README give the details.

1. Add the support for the new data to Caudra.
2. In the same change, add the token to `SUPPORTED_REQUIREMENTS` in `caudra-models/src/lib.rs`.
3. Ship a Caudra release with it.
4. Use the token in the data repository.

A token that only a newer Caudra knows keeps the entry hidden from every older release, so do not use it before step 3.

## Keeping the skill packs current

Caudra bundles four skill packs: pstack in `caudra-pstack/`, from [cursor/plugins](https://github.com/cursor/plugins), mattpocock in `caudra-mattpocock/`, from [mattpocock/skills](https://github.com/mattpocock/skills), emil in `caudra-emil/`, from [emilkowalski/skills](https://github.com/emilkowalski/skills), and knowledge-work in `caudra-knowledge-work/`, from [anthropics/knowledge-work-plugins](https://github.com/anthropics/knowledge-work-plugins). Each crate's `upstream/` is a verbatim copy of the files Caudra bundles, chosen by its `pack.json`. Never edit it by hand: `make sync-pstack ARGS='--source <cursor/plugins checkout>'`, `make sync-mattpocock ARGS='--source <mattpocock/skills checkout>'`, `make sync-emil ARGS='--source <emilkowalski/skills checkout>'`, and `make sync-knowledge-work ARGS='--source <anthropics/knowledge-work-plugins checkout>'` rewrite it, all through `scripts/sync-skillpack.py`. The packs are written for Cursor, Claude Code, and other agents, so every file that names another agent's tool, path, model, command, or feature has a Caudra translation in the crate's `translated/`, which replaces the upstream page. The agent reads the translated pages as written and never maps names itself.

`translated/translations.json` records the upstream hash each translation was made from. After a sync, the script prints a line for each file that needs work: `TRANSLATE` when upstream changed a translated file, `NEW` when it added or changed one with no translation, `ORPHAN` when a translated file went away, and, for pstack, `PORT` when a script with a Rust port in `caudra-pstack/src/scripts/` changed. `cargo test -p caudra-pstack`, `cargo test -p caudra-mattpocock`, `cargo test -p caudra-emil`, and `cargo test -p caudra-knowledge-work` fail while any page still names a foreign term or any translation is stale. The `skillpack-translate` skill in `.caudra/skills/` holds the rules for translating, with a reference page per pack, and `make sync-<pack> ARGS='--mark <path>...'` records a finished translation.

The `pstack-sync` hook in `.caudra/hooks/` runs that routine once a day: it merges `main` into its own branch, pulls your cursor/plugins clone, syncs, retranslates with the skill, validates, and fast-forwards your local `main`. A hook belongs to the session that armed it and acts only while Caudra has that session open. To set it up:

1. In your global `caudra.toml`, set `max_continuations = 0` under `[autopilot]`, so one autopilot engagement lasts across days. The step goals do not count toward `[hooks] max_unattended_turns`, and each one that ends met resets that count, so only the landing request counts. When the main checkout stays busy, the third retry of the landing request waits until you send a message in the session.
2. Create its worktree: `git worktree add ../caudra-pstack-sync -b pstack-sync main`.
3. In that worktree, start `caudra --autopilot` in Build mode.
4. Ask the agent to arm the `pstack-sync` hook from `.caudra/hooks/pstack-sync.ts` with the path of your main checkout and of your cursor/plugins clone. The file's first lines hold the exact `hooks.arm` call, which the agent runs in the `code` tool. Autopilot arms it without asking, and so do YOLO, Auto, and an allow rule that names `hook:pstack-sync` or `hook:*`. Otherwise a permission prompt shows the whole registration first.

Each run writes its report to `target/pstack-sync/<date>.md` in the worktree and notifies you when it lands, or when something needs a person. A landing request that gets no reply is sent again an hour later, and the hook stops after four requests without a reply. An unknown arg or an out-of-range value disarms the hook, and the notification names it. `/hooks` shows the hook's next firing and last outcome, and pauses or disarms it. When a step stops, fix what the notification names, then ask the agent to arm `pstack-sync` again, which runs `hooks.arm("pstack-sync")` and retries the step. Resuming the session keeps the hook, but a new session starts without it, so arm it again there.

## Keeping a worktree current

The `sync-main` hook in `.caudra/hooks/` checks local `main` every 15 minutes, when armed, and when the session becomes idle. It spends no model turn while the worktree is current. When `main` moves, it asks an idle session to sync, and asks again after an hour while no reply comes. A working session gets one note to add `Sync with main` as its last todo and to end its turn there, so the sync request follows once the session is idle. The sync policy reads what arrived, adopts work that `main` already implements, merges at a safe point, and runs `make check`. It never pushes or changes the main checkout.

1. If this worktree branched before the hook landed, run one manual `git merge main` to get it.
2. In each worktree session, ask the agent to arm the `sync-main` hook from `.caudra/hooks/sync-main.ts`. The file's first lines hold the exact `hooks.arm` call.

The optional args are `base` (default `"main"`), `check` (`"make check"`), `brief_over` (`5` commits, from 0 to 10000), and `notice_hours` (`12` hours, from 1 to 168). An unknown arg or an out-of-range value disarms the hook, and the notification names it. A blocked sync notifies once per base SHA and waits until the base moves or you arm it again. `hooks.arm` reads the file once, so a change to it, including one a merge brings, acts only after you arm the hook again with the full call. `hooks.arm("sync-main")` arms the text it read before. Each new arming asks for approval unless your permission rules settle it. `/hooks` shows, pauses, and disarms the hook, and a new session starts without it.

## An hourly tick

A long autonomous run drifts from its plan. A prompt hook on an hourly schedule sends the session the same check every hour while Caudra has it open. Ask the agent to arm one such as this in the `code` tool, and disarm it in `/hooks` when the run ends:

```js
await hooks.arm({
  name: "hourly-tick",
  description: "Audits the run against its plan every hour",
  on: [{ kind: "schedule", cron: "0 * * * *", catch_up: "skip" }],
  action: { prompt: "Re-read the plan and audit the run against it. Fix drift now, judge every running task by what it changed, and report only what changed since the last tick." },
  limits: { max_turns_per_hour: 1 },
});
```

Each tick counts toward `[hooks] max_unattended_turns`, 3 by default, so with no message from you the fourth tick waits until you send one. For a run you leave alone longer, raise `max_unattended_turns` under `[hooks]` in your global `caudra.toml`, or send the session a message now and then.

pstack's `poteto-mode` playbooks arm the same kind of tick for their audits.

## Working on Workcell

The file, shell, web, code, and source-code tools come from [Workcell](https://github.com/caudra/caudra/tree/main/workcell). Its crates live under `workcell/` as local members of this Rust workspace and share the root `Cargo.lock`.

Edit Workcell in this checkout and use the same Cargo and Make commands as for Caudra. For example, check the adapter after a tool change:

```sh
cargo nextest run -p caudra-workcell
```

Development and release builds use the same Workcell source. There are no sibling checkout overrides or separate revision bumps. Keep protocol-neutral tool behavior in `workcell/` and Caudra authorization, registration, and presentation in `caudra-workcell/`.

## Nix

The flake supports x86_64 and aarch64 Linux, and Apple Silicon macOS. Intel macOS uses the native build because current nixpkgs no longer supports it.

CI checks the flake when the Nix files, the Rust or Lua sources, or the docs change. If you edit `flake.nix`, run the same checks locally:

```sh
nix build         # release build with the JavaScript runtime embedded
nix fmt           # format the Nix files
nix flake check   # includes the Git dependency hash check
```

## Releases

The first public release is `0.2.0-preview.1`, tagged `v0.2.0-preview.1`. Each preview gets a new numeric suffix. The 0.2 previews ended with `0.2.0-preview.17`, and no stable `0.2.0` shipped. `main` now works toward `0.3.0`, starting with `0.3.0-preview.1`. Release candidates may use `-rc.1` before a stable release. Published tags and binaries are never replaced. Versions follow the rules in [Versions and persisted formats](#versions-and-persisted-formats).

A release tag must match the workspace version exactly. Pushing it to the canonical repository authorizes CI to verify the exact commit, build all supported targets, stage a draft with installers and checksums, and publish automatically after every required check passes. Prereleases carry GitHub's pre-release flag and cannot become Latest. A failed job leaves publication incomplete rather than exposing a partial release. Ordinary pushes to `main` do not publish binaries.

A tag needs reviewed notes in `release-notes/<version>.md`, written as described in [Release notes](#release-notes).

Before you prepare a release, pin the newest published model list, as [Pin the bundled copy](#pin-the-bundled-copy) describes.

Set the GitHub Actions repository variable `CAUDRA_RUNNER_PROFILE` to select a reviewed runner mapping. An unset value defaults to `github`, using standard GitHub-hosted runners. `blacksmith` selects accelerated runners where supported. `ubicloud-blacksmith` selects Ubicloud for Linux and Blacksmith for Apple Silicon macOS and Windows. Intel macOS and lightweight control jobs remain on GitHub. The mappings live in `scripts/ci-runners.py`. Unknown profiles stop validation.

The hybrid profile requires the Ubicloud integration and account-level Premium Runners setting. Premium applies to x64. Ubicloud ARM runners use Ampere hardware, and workflow labels still use `ubicloud-standard-*`. Selecting a profile does not configure provider accounts or guarantee a particular delivered CPU. Changing the variable does not migrate running jobs.

To compare the four Linux test builds with a single shared build, run `gh workflow run ci-trial.yml --ref <tag>` once the release checks finish. The trial also builds and repackages the relay without publishing it. Start a fresh run for each comparison. Check the job summary for matching tests and results on each shard, at least 20% fewer runner-minutes and no more than a 5% increase in elapsed time. Repeat on comparable runners before changing the release checks. The trial never switches them automatically.

`CAUDRA_EXPANDED_ATTRIBUTION=false` or `0` selects compact attribution, also the default when unset. The installed bundle keeps readable licenses and notices plus a compressed evidence/source companion. `true` or `1` selects the expanded audit tree. Both modes perform the same license validation. The selected mode is recorded in artifacts and fixed for the release attempt. Installers follow the verified artifact rather than querying repository variables.

Release archives hold the `caudra` binary and its license bundle. Binary distribution clearance does not imply clearance to distribute every dependency source or build cache. Review the attribution evidence and unresolved exceptions before publication. Repository-level immutable releases and protected release tags are recommended operational settings, not guarantees made by the workflow.

Each GitHub release includes one signed Android APK for ARM64 and x86_64. The two public channels have separate package IDs and keys. Neither uses the local `ai.caudra.android.dev` key.

| Tags | Package | GitHub environment | Repository variable |
| --- | --- | --- | --- |
| Prereleases, including release candidates | `ai.caudra.android.preview` | `android-preview` | `ANDROID_PREVIEW_CERT_SHA256` |
| Stable | `ai.caudra.android` | `android-stable` | `ANDROID_STABLE_CERT_SHA256` |

Before the first release on each channel, protect its environment with tag restrictions and required reviewers. Back up a new single-key PKCS#12 keystore offline. Use the same password for the key and the store. Set the environment secrets `ANDROID_KEYSTORE_BASE64` and `ANDROID_KEYSTORE_PASSWORD`. Set the repository variable above to the signing certificate's SHA-256 fingerprint as 64 hex digits without separators. Losing the key prevents updates to installed copies.

The first APK in each channel has `versionCode` 1. Each new APK increments it and takes its `versionName` from the tag without `v`. If the Android inputs match the last published APK in the channel, CI verifies and reuses that APK byte for byte. The release page lists its original version. Publish tags in increasing version order within each channel. If another APK ships during a build, rerun the whole workflow so it can recalculate the version code.

Each release publishes a signed `ghcr.io/caudra/caudra-relay` image tagged with the version without `v`. CI pulls the Debian base and upgrades its packages every time. When the relay build inputs match the previous release in the same channel, CI verifies the signed image and copies only its relay binary. `caudra-relay --version` reports the original build version. The job summary lists both versions and the signed image digest to deploy. To force a fresh compile, set the repository variable `CAUDRA_RELAY_FORCE_REBUILD` to the exact tag, including `v`, before starting the release.

Each release also publishes the computer images that have a `release` version in `computer-images/catalog.json`, `dev-kali` and `desktop-kali`. CI builds each one on x86-64 and ARM64 runners and pushes it to `ghcr.io/caudra/computer-<id>`. It then writes the digests into the catalog that the release binaries embed. The checked-in catalog keeps `preview: true` and no digests, so builds from source and Nix hide these images. An image whose files and `release` version have not changed keeps its published digests and is not built again. To ship newer Kali packages, raise `release` for both images before you tag.

GitHub creates a new package as private. The first release of an image therefore stops in **Publish the computer images** with a link to the package's settings. Make the package public there, then re-run the failed jobs.

The website deploys separately. `.github/workflows/website-docs.yml` keeps it current: after a successful `Rust` run on `main` it proposes the new docs commit to the website, and after a successful release it sends the release identity there. Production docs always come from the latest published release. The workflow needs the `WEBSITE_APP_ID` variable and the `WEBSITE_APP_PRIVATE_KEY` secret of the website GitHub App. Self-updates use the installer attached to the selected GitHub Release.

### Versions and persisted formats

Caudra follows SemVer, and the version tells users whether an update can be undone:

- A **patch** (`X.Y.Z`) holds fixes only. It never changes a persisted format: the session database, config files, journals, credential and other stored records, or the protocol between running Caudra processes. Users can update and run `caudra rollback` freely within `X.Y`, and different patches can run side by side.
- A **minor** (`X.Y.0`) holds features and may migrate data one way. Its notes carry the upgrade alert described in [Release notes](#release-notes).
- A **major** release, after 1.0, means the user must act.
- **Prereleases** of `X.Y.0` may migrate between each other. Returning from one to the last stable release means restoring a backup from `backups/`.

`main` always works toward the next minor, as `X.Y.0-preview.N`. Patches come from `release/X.Y`, cut from the `vX.Y.0` tag. A fix lands on `main` first and is copied with `git cherry-pick -x`. After each patch tag, merge `release/X.Y` back into `main` so its release notes come along. On a `Cargo.toml` version conflict, keep the higher version from `main`.

`scripts/persisted-formats.toml` lists every integer `const` whose name holds `VERSION` or `FORMAT`, outside tests and `vendor/`. Each one is either tracked as a persisted format or exempt with a reason. `make formats-lint`, also run by CI, fails on a const that is missing from the list. When you add one, track it if it versions anything Caudra writes to disk or sends to another Caudra process, and exempt it otherwise. `make formats-check` compares the tracked values with `vX.Y.0` and fails when a patch changes, adds or removes one. It runs on pushes and pull requests to `release/**` and when a release tag is validated, and it skips prereleases of `X.Y.0`.

The check only sees version constants. A patch must also not write anything a `vX.Y.0` binary cannot read, such as a new serde field or enum variant that an older build rejects. Reviewers check this by hand.

### Release notes

Each release's notes live in `release-notes/<version>.md`. The same file is the GitHub release body, what Caudra shows after an update and in `/changelog`, and a section of the [Release notes](https://caudra.ai/docs/release-notes/) docs page, so it holds only what changed. The page is never checked in: Caudra builds it from the files for `/docs` and the `caudra-docs` skill, and the website builds its own, so branches that each add notes only conflict in the files they share.

Notes are written as changes land, not at release time. The draft is the newest file in `release-notes/` whose version has no tag yet. After a release, the first user-visible change starts the next file, such as `0.2.0-preview.7.md` after `v0.2.0-preview.6`. The workspace version is bumped only when the release is prepared, so the draft is usually ahead of it, and builds leave it out of `/changelog` until then. The Rust tests allow at most one file ahead of the workspace version.

When you draft:

- Update the draft in the same commit as the change. Leave out refactors, tests, CI and internal tooling.
- Write for someone updating: what they will notice and what they must do, not how it was built.
- Fold a follow-up into the bullet it refines, and remove the bullet of a reverted change.
- Keep the highlights in step as the release grows, so they still sum up the whole release.
- Size each bullet to its change. A headline change gets a full bullet. A small fix or a cosmetic change gets one sentence, or a clause in the bullet it belongs to. Before you add a bullet, look for one about the same work and extend it.
- Leave out how it was built and what a user does not notice: internal names, algorithms, every edge case, and the reasoning behind a fix. The docs link carries the details.
- Keep each bullet to one to three short sentences. The bold lead-in names what changed, usually as a sentence with the docs link in it, such as "**[Hooks](https://caudra.ai/docs/hooks/) run a prompt or handler** on a schedule." The sentences after it list what a user can do, not why it matters.
- Group bullets under `###` headings by product area, such as Caudra Serve, Agents and tools, or Changed defaults, rather than by kind of change.
- Write in the voice of [`docs/AGENTS.md`](docs/AGENTS.md): no em dashes, semicolons, or contractions outside code. Agents load the `pstack/unslop` skill and apply it to every line before committing.
- Use [`0.3.0-preview.1.md`](release-notes/0.3.0-preview.1.md) as the model for length and tone.
- Before the release, reread the whole file as someone updating would. Merge bullets about the same work, cut what no longer applies, and check that the highlights still sum up the release.

Every file follows the same format:

1. Start with a bullet list of the release's highlights: one plain line per headline change, no bold lead-in, about three to eight items. Nothing comes before it.
2. Put anything a user must do in a `> [!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]`, `[!NOTE]` or `[!TIP]` alert, and say when it applies, such as "Before you update" or "After you update, restart". A release that upgrades the session database says so in an alert like the one in `0.2.0-preview.6.md`.
3. Group changes under `###` headings, never `#` or `##`.
4. Start each bullet with a bold lead-in that names the change.
5. Leave out install and update steps. The pipeline adds a "New to Caudra?" section with the [Quick Start](https://caudra.ai/docs/quick-start/), and an "Updating from" section that names the previous release and the update command for its channel.

The Rust tests also hold every file to at most 8 highlights of up to 35 words each. From `0.3.0-preview.1` on, a bullet may have up to 80 words and the whole release up to 2,000. Older files keep the limits they shipped under: bullets of up to 180 words and 3,000 words for the release. These limits only catch bloat. Notes that follow the guidance above stay well under them. The test names each line over a limit.

The pipeline reads the file from the tagged commit and adds a status line. GitHub shows the title, tag and commit beside the notes, so the notes do not repeat them. Missing notes, unresolved placeholders, and notes that break these rules stop validation, and the Rust tests check every file in `release-notes/` the same way. The same content is used for draft creation and publication, so manual draft edits are not the authoring workflow.

The website reads `release-notes/*.md` from the commit it pins, alongside `docs/content/`, and relies on this contract:

- One file per release, named `<version>.md` with a SemVer version and no `v` prefix. Order releases by SemVer precedence, newest first.
- A file holds the body only, with no title. The title comes from the version, as `Caudra 0.2 Preview 4` for `0.2.0-preview.4`, and the tag is `v<version>`.
- Alerts use GitHub's `> [!KIND]` syntax, and links into the docs are absolute `https://caudra.ai/docs/` URLs. The Rust tests check that every docs link resolves.
- The newest file may be a draft for a release that has no tag yet. There is at most one.

## Commits and pull requests

Branch from `main` and open your pull request against `main`. Keep each pull request to one change, so it is easy to review and to revert.

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/) with a scope. Write the summary in the imperative and in lowercase, and use the body to explain why the change exists. A `!` marks a breaking change. Some examples from the history:

```text
feat(messaging): add consumer groups for topic work
fix(storage): keep SQLite's POSIX locks when opening caudra.db
docs(messaging): give cross-session messaging its own page
feat(ui)!: rename the default themes to caudra-dark and caudra-light
```

In the pull request, describe what changed and why, and link the issue. Say how you tested it. For a change to the terminal UI, a screenshot or a short recording helps a lot. If an AI agent wrote part of the change, say so and describe how you used it, with prompts where they help a reviewer follow the change. The pull request template has a section for each of these.

CI runs on every pull request. It checks Rust and Lua formatting, runs clippy and the tests, checks the generated docs and unused dependencies, and builds on Linux, macOS, and Windows. Changes to the Python scripts or the Nix files start their own workflows.

## What reviewers look for

- Behavior that is explicit, and code that is easy to inspect.
- A small fix rather than a new abstraction.
- Tests for behavior and failure modes instead of implementation details.
- Non-obvious tradeoffs, explained in the pull request.
- Changes to permissions, stored data, network use, or compatibility, called out in the description and never hidden in a cleanup commit.

## License and attribution

New first-party contributions intentionally submitted for inclusion in Caudra are accepted under the [Apache License, Version 2.0](LICENSE), subject to its contribution terms. If you intend different terms, state them explicitly before submitting so the maintainers can review them.

This policy applies going forward. Maki-derived code and prior MIT-licensed Caudra contributions retain their [MIT terms](THIRD_PARTY_LICENSES/Maki.txt). It does not change historical license grants or assert an Apache patent grant from prior MIT contributors. [NOTICE.md](NOTICE.md) records the transition and where the code comes from.

If you adapt code from another project, retain its license and copyright and attribution notices, including file-level notices. Add the license text to `THIRD_PARTY_LICENSES/` and a note to `NOTICE.md`. Third-party MIT, Apache-2.0, and other applicable terms remain in force.
