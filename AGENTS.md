Caudra is an agent harness and meta harness for developers, knowledge workers, and agents: steerable subagents, built-in token savings, a workbench, and a history you can revert, plus a web workspace, a phone app, linked machines, and agents that hand each other work, designed together in one native binary. It coordinates models, tools, plugins, and subagents while keeping execution visible and under user control. Caudra is an independent fork at `github.com/caudra/caudra`; the hard-break release line starts at `0.1.0`.

## Code guidelines

- No trivial comments
- Minimal bloat (KISS, DRY, SRP)
- No unnecessary state (variables, fields, arguments)
- Each line of code should justify its existence
- Follow Rust idioms and best practices
- Latest Rust features can be used
- Descriptive variable and function names
- No wildcard imports
- Import types at top of file and use short names everywhere (e.g. `use std::sync::Arc;` then `Arc<T>`, never `std::sync::Arc<T>` inline)
- Keep consts at top of file, right after imports
- Explicit error handling with `Result<T, E>` over panics
- Use `color_eyre` when the specific error is not as important
- Use custom error types using `thiserror` for domain-specific errors
- Place unit tests in the same file using `#[cfg(test)]` modules
- Add dependencies to global `Cargo.toml`, and then set workspace=true in specific package
- Try solving with existing dependencies before adding new ones
- Prefer well-maintained crates from crates.io
- Be mindful of allocations in hot paths
- Prefer structured logging (wide logs with a bunch of useful fields)
- Provide helpful error messages
- Use #[test_case] when writing tests, and use snake_case for naming the tests
- No need for bullshit tests (e.g. tautology)
- Make sure tests are not flaky (no weird sleeps)
- No inline magic numbers or strings
- In tests const error/status messages and assert against the shared constant
- Add #[derive(Copy)] only on structs with 1 primitive field
- Gate test hooks that other crates' tests call with `#[cfg(debug_assertions)]`, never with a feature that a dev-dependency turns on. Such a feature builds the crate and every crate above it twice
- NO TRIVIAL COMMENTS

## Testing

Cheapest first, and scope to the crate you touched while iterating:

- `make check` (or `cargo check -p <crate> --tests`)
- `make lint` - Clippy with warnings denied on the crates that own changed files; `make lint-all` runs `cargo clippy --all --tests -- -D warnings`
- `cargo nextest run -p <crate> -E 'test(/<pattern>/)'` while iterating
- `make test` before handoff. It builds every test binary, then runs the tests of the crates you changed and of every crate that depends on them
- `make test-all` - `cargo nextest run --workspace`, for CI and integration gates
- `python3 scripts/runner-check.py build` or `e2e <spec>...` - the test build or browser specs under a GitHub runner's limits (4 CPUs, the 16 GB memory budget, loaded CPUs, the workflow's bun and the runner's fonts), before pushing a change that CI alone has failed on
- `bun scripts/where.ts < crash.txt` in `caudra-serve/web` - finds the source lines a web crash names, from what `Copy details` copied or a console stack. Run it at the commit the crashed build came from. Browser specs import `test` from `e2e/test.ts`, which fails when a page crashes. Pass a browser that a spec starts itself to its `watchCrashes`
- `make fuzz-grammars` - libFuzzer with ASan and UBSan over every grammar the syntax guest ships (`FUZZ_SECONDS`, `GRAMMARS=`), after changing a grammar or the guest's `Cargo.lock`. It needs clang 18 with compiler-rt and compiles no Rust
- `make syntax-parity` - Clippy and the suite that checks every grammar in the syntax guest against native tree-sitter over this repository's files, after changing the guest, its `Cargo.lock`, or `workcell-syntax-runtime`. `workcell/crates/syntax-parity` is the only crate that links native tree-sitter. It sits outside the workspace with its own `Cargo.lock` and `target/syntax-parity/`, and pins the grammar versions the guest's lock resolves, which `make features-lint` checks along with the root `Cargo.lock` resolving no `tree-sitter` crate. Its path dependencies inherit the root `[workspace.dependencies]`, so after changing one of their entries there, update its lock with `cargo update --manifest-path workcell/crates/syntax-parity/Cargo.toml -p <crate>`

`make test` diffs against the merge base with `TEST_BASE`. When `TEST_BASE` is unset, it uses the branch's upstream, else `main`. It also counts uncommitted and untracked files. It runs every test when the change touches `Cargo.lock`, a `Cargo.toml`, a `build.rs`, a `clippy.toml`, a `rust-toolchain.toml`, `.cargo/`, `.config/`, `scripts/`, `workcell/crates/js-guest/`, or `workcell/crates/syntax-guest/`. Its `rdeps` filter follows Cargo dependencies, so it misses tests that reach code only at run time, such as the web e2e specs that spawn the binary and tests that read `docs/content`. `make test-all` still runs them.

On Unix, nextest gives each run fresh `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, and `XDG_CACHE_HOME` under one temporary root (`scripts/nextest-dirs.py`), so tests never open your session database, config, or cached model catalog. A test binary run by hand puts each of these that is unset under `$TMPDIR/caudra-test-<pid>/`, and refuses one that names your own directory below `HOME` (`caudra-storage/src/paths.rs`). That fallback covers only the test binary. Outside nextest, a `caudra` binary that a test starts resolves your own directories unless the test passes it others.

Read `Makefile` for more. It requires GNU Make, Bash, and Python 3. On Windows, use Git Bash and install GNU Make separately. Python defaults to `python3`, overridable with `make PYTHON=python <target>`. Pass Cargo flags through `ARGS='...'`, such as `make build ARGS='--release'`. `run` passes arguments to Cargo, so use `make run ARGS='-- auth login'` for Caudra arguments.

Cargo-compiling targets depend on `js-guest` automatically: it builds the QuickJS guest wasm and fetches the pinned `typescript.js`, both cached by fingerprint under `target/js-guest/`, and Make exports `WORKCELL_JS_GUEST_WASM` and `WORKCELL_TYPESCRIPT_JS_GZ` to name them. They also depend on `syntax-guest`, which builds the tree-sitter guest wasm into `target/syntax-guest/` and exports `WORKCELL_SYNTAX_GUEST_WASM`. And they depend on `msb-agentd`, which fetches microsandbox's pinned guest agent into `target/msb-agentd/` and exports `MSB_EMBED_AGENTD_PATH`, so `caudra-computer` can embed it. Before plain Cargo, run `make js-guest syntax-guest msb-agentd` once and export the four as `$PWD/target/js-guest/js-guest.wasm`, `$PWD/target/js-guest/typescript.js.gz`, `$PWD/target/syntax-guest/syntax-guest.wasm` and `$PWD/target/msb-agentd/agentd-$(uname -m)` (`aarch64` for `arm64`). Keep build logic in Cargo and Python.

Make targets build with `--features caudra-serve/web-ui`, so they need bun on `PATH` or a stamped `CAUDRA_WEB_UI_DIST`. `WEB_UI=0` builds without the web UI. Pass the same feature to plain Cargo, or it builds `caudra-serve` and the `caudra` crate a second time.

Dev and test builds share one profile, so never add settings under `[profile.test]`: any difference compiles every crate twice. Workspace crates build incrementally with line tables in split debuginfo; dependencies are optimized and cached by `sccache`. Cargo never deletes a unit a later build superseded, so compiling Make targets first trim `target/` to `TARGET_CACHE_SIZE` (default 40G per target dir; `make target-sweep`). For a debugger, set `CARGO_PROFILE_DEV_DEBUG=2`; to debug into a dep, set `[profile.dev.package.<name>] debug = true`. Any `CARGO_PROFILE_DEV_*` or `CARGO_INCREMENTAL` setting rebuilds every workspace crate into new directories.

On a `*-linux-gnu` host, Make writes `.cargo/dev-dylib.toml` (`scripts/dev-dylib.py`), which `.cargo/config.toml` includes, so plain Cargo picks it up too. It names the rustc wrapper in `scripts/dev-dylib/`, which Cargo runs only for workspace members. For host builds the wrapper sets the `caudra_dev_dylib` cfg and the linker wrapper beside it. Never move either into `rustflags` or a `linker` key: those reach every dependency, which then rebuilds and misses sccache. Under that cfg the test binaries of crates above caudra-agent load caudra-agent, caudra-computer and their dependencies from one shared library, the `dev-dylib` crate, instead of carrying a copy each, which cuts the disk writes of an edit-test cycle by a third. A test target joins with `#[cfg(all(test, caudra_dev_dylib))] extern crate dev_dylib;`; without it, the target links statically. Those binaries run on the system allocator, because a `#[global_allocator]` in an executable does not reach code in a Rust dylib. Release builds never link the library. `DEV_DYLIB=0 make <target>` removes the file, and adding or removing it rebuilds the workspace members once.

Every member depends on the hakari-managed `workspace-hack` so `-p` and `--workspace` builds resolve the same dependency features. Hakari covers only third-party crates: a member that depends on another member takes the features `[workspace.dependencies]` declares and adds none, which `make features-lint` checks. After changing dependencies, run `cargo hakari generate` and `cargo hakari manage-deps`; a new member gets its line from `manage-deps`. `.config/hakari.toml` leaves out five members, and each must declare every feature it uses. `caudra-h3` and `caudra-mobile-transport` stay out so the mobile Rust library never pulls in crossterm, image, or hyper. `make standalone-check` checks them alone in CI and fails if the Android dependency tree holds any of those crates. The library does take AWS-LC, for TLS's post-quantum key exchange. `workcell-syntax-runtime`, `workcell-wasm-host` and `workcell-source-languages` stay out because the syntax parity crate, outside the workspace, depends on them by path. `make syntax-parity` builds them without the workspace-hack.

Make uses `sccache` when it is installed (`scripts/cargo-cache.mk`); `SCCACHE=` opts out. Never share `CARGO_TARGET_DIR` between worktrees.

Make's Cargo targets share one jobserver across every checkout on the host (`scripts/host-jobserver.py`, `BUILD_JOBS` tokens, default the CPU count). `JOBSERVER=` opts out, `make jobserver-status` shows free tokens, and `make jobserver-reset` restarts it, which applies a changed `BUILD_JOBS`. Tokens an interrupted build kept come back on the next Make target once no build has the pipe open (Linux). Plain Cargo ignores it unless you export `CARGO_MAKEFLAGS="$(python3 scripts/host-jobserver.py ensure)"`.

For long, serial mutation campaigns, measure speed and disk use, and clean up campaign-created caches. Test narrowly and fail fast, but run remaining relevant tests before declaring survivors.

## Nix

`nix develop` (dev shell), `nix build`, `nix fmt` (nixfmt), `nix flake check` (includes git-dep-hashes drift).

## Architecture

Rust workspace, key crates in root dir:

- caudra-ui: Uses ratatui for an interactive UI (elm like architecture)
- caudra-workbench: Full-screen explorer/editor/source-control/search overlay, owns its own ratatui rendering
- caudra-providers: Integration with LLM providers via APIs (e.g. Anthropic, Z.AI, xAI)
- caudra-agent: An async agent loop that runs on smol
- caudra-storage: Persistent state across runs (e.g. sessions, auth)
- caudra-config: User config
- caudra-h3: The HTTP/3 pieces serve and its clients share: frame-checked h3-quinn streams (`Bounded`), request streams that finish once acknowledged, the connect-host QUIC transport, and the RFC 9220 WebSocket client (Happy Eyeballs `connect`, a `Session` many sockets share, whose `send` returns a `Sent` once the request stream opened and `Sent::answer` reads the answer, `open_websocket` for a connection of its own). Outside workspace-hack
- caudra-mobile-transport: WebSockets over HTTP/3 for the mobile app through UniFFI (`QuicSocket`, `SocketListener`, `network_changed`): one endpoint and one pooled connection per host, which concurrent first opens share one dial for, with fallback to a platform WebSocket only while the opening never went out (the request stream did not open, or the open timed out before it did). Outside workspace-hack
- caudra-proxy: Explicit outbound proxy selection (`ProxyEnv`, `ProxyRoute`) and the `user_agent()` string for Caudra's own HTTP clients, and `tls::crypto_provider()`, the AWS-LC rustls provider (X25519MLKEM768 first) that every TLS config between Caudra endpoints names. Never install it as the process default. `caudra-mobile-transport` uses the same AWS-LC provider, and `caudra-link` uses aws-lc-rs for the handshake's ML-KEM-768 while keeping ring for HKDF, Ed25519 and Noise
- caudra-lua: Lua plugin system (API mirrored from neovim for plugin compatibility). `lua/caudra/` holds the embedded `require("caudra.*")` modules, `example/view_image.lua` is the example the plugin docs show, and `tests/lua/` holds the Lua specs
- caudra-acp: ACP ndjson stdio server
- caudra-computer: Computers, the microVMs agents and users drive together. On Linux the `caudra` binary is its own microsandbox runtime (`src/runtime/`): `dispatch_runtime`, first in `main`, runs the VMM, launch probe, or snapshot editor when the SDK executes it, and registers it as the SDK's runtime. `home` resolves the private microsandbox home and `kernel` offers the GPL libkrunfw as a pinned download, never linked. `ComputerBackend` (`src/backend.rs`) has a microsandbox implementation on an explicit `LocalContext` over that home and, in debug builds, an in-memory fake (`src/fake.rs`); `Computers` (`src/registry.rs`) joins a backend with the `caudra.db` records and the image catalog, and `caudra computer` (the root crate's `src/cmd/computer.rs`) drives it
- caudra-serve: The per-user web server behind `caudra serve`: axum on a tokio runtime thread of its own beside the smol agent side, the serve lock and `serve.json` record that keep one server per state directory, the secret, one-time login codes, and device tokens that authenticate `/api` (never a cookie), and the client a second `caudra serve` uses to reach the running one (over the state directory's Unix socket, checked by peer uid; TCP on Windows). Its React frontend lives in `caudra-serve/web` (Vite, Tailwind, shadcn/ui components added with the shadcn CLI into `web/src/components/ui/`; `@/` names the DOM-free client in `web/client/src/`, while `#web/` names `web/src/`; state in the one zustand store `web/client/src/store/`; chat state changes only through the pure `update` in `web/client/src/chat/machine/`, whose effects `web/client/src/store/chat-runtime.ts` runs, told in story tests, and logged to `window.__caudraActions` in dev builds or with localStorage `caudra-action-log` set to `1`); the `web-ui` feature embeds it, and a build without the feature serves a placeholder page.
- caudra-workcell: Native Workcell adapter, Caudra authorization integration, and tool-result presentation
- caudra-docs: The user docs as data: pages, section addresses, the model index, the TUI display text, and full-text search. It embeds nothing. The binary embeds `docs/content` and `docs/navigation.json` (`src/docs.rs`, root `build.rs`), installs the `caudra-docs` builtin skill, and hands the same `Library` to caudra-ui for the `/docs` modal
- caudra-hooks: The hook language on `workcell-js-runtime` (`Program` in `src/engine.rs`, handler declarations in `src/hooks.d.ts`; the `meta` header, the prompt or handler `spec`, args, events, untrusted values, the host ABI, validation, schedules, limits), the `snapshot` read model, and the `request` types. `skill/SKILL.md` is the `caudra-hooks` skill. The session runtime, its storage glue, and the permission checks live in `caudra-agent/src/hooks`, and the `code` tool's `hooks` module in `caudra-agent/src/code/hooks.rs`
- caudra-terminal-host: Everything Caudra tells the surrounding terminal: host detection (Herdr, then Orca, then the OSC 7501 probe), the pane status lane, OSC 9/BEL alerts, multiplexer wrapping, the routing table, and host worktrees and panes. A new host is one adapter module (`TerminalHost`, optionally `Workspaces`) plus one entry in `detect_from`. caudra-ui derives the `PaneStatus` and owns the stdout writer
- caudra-integrations: Bundled third-party services for the web UI (GitHub pull requests, GitLab merge requests, Gitea, Forgejo and Codeberg pull requests, their issues and repositories, Jira issues). An `Integration` (`src/integration.rs`) has a `Descriptor` the browser renders, whose `Capabilities` say what the UI shows, and optional capability traits with sync methods that callers run off the async runtime: `ChangeRequests`, `ChangeRequestReview`, `ChangeRequestEditing`, `ChangeRequestTriage`, `ChangeRequestBranches` (`src/change_requests.rs`), `IssueTracker`, `References`, `Repositories`, and `Media`. An accessor that answers `None` makes the hub answer `unsupported` without a call upstream. `src/registry.rs` lists the services, and only `src/github/`, `src/gitlab/`, `src/gitea/`, and `src/jira/` know a service. `src/gitea/` serves Gitea, Forgejo and Codeberg from one `Forge` with a `Flavor` for the product differences, and gates per-version routes on the server's `/version`. A `Descriptor` with a `fixed_host` (Codeberg) connects only to that host, and a host holds connections of one service only. `Integration::request_policy` sets a service's in-flight cap and answer freshness. Debug builds trust only the CA file `CAUDRA_INTEGRATIONS_CA_FILE` names, for live specs against local containers. `src/viewed_store.rs` keeps viewed-file marks on the hub, one owner-only file per connection, for a service whose `viewed_files` is `server` (GitLab, Gitea, Forgejo, Codeberg). `caudra-serve/src/remote_media.rs` serves images and video from service markdown: `POST /api/remote-media/tickets` mints stateless tickets sealed by `Auth::seal` (server secret, purpose, sign-out generation, minting device), and `GET /remote-media/{ticket}` streams the file through `Hub` media with the credential kept on the hub. `Hub` (`src/hub.rs`) owns connections, stored by `caudra-storage/src/integrations.rs` (secrets in owner-only files). It sends a credential only to its connection's host through `Transport` (`src/transport.rs`: proxied reqwest with ETag cache and per-connection limits). `ChangeRequestReview` has seven write methods, `create` among them, and stays one trait. Debug builds answer from `CAUDRA_INTEGRATIONS_FIXTURES` (`src/fixture.rs`, files in `caudra-serve/web/e2e/fixtures/integrations/`, a GraphQL file chosen by operation and optionally one variable). `caudra-serve/web/e2e/integrations-gitlab.pw.ts` runs the UI on GitLab fixtures, and `integrations-checkout.pw.ts` checks out pull requests with real git through a local bare remote. `caudra-serve/web/e2e/integrations-live.pw.ts` runs the UI against real GitHub only when `CAUDRA_E2E_GITHUB_LIVE_REPO` names a private repository it may write to, never in CI. `integrations-forge-live.pw.ts` does the same against a Gitea or Forgejo server that `CAUDRA_E2E_FORGE_LIVE_HOST` and `CAUDRA_E2E_FORGE_LIVE_TOKEN` name, and `e2e/forge-container.sh` starts a local one over HTTPS. Never point it at Codeberg. `caudra-serve/src/integrations.rs` serves it on the hub at `/api/integrations`. A refused service credential answers 403 with reason `unauthorized`, never 401, which the browser reads as signed out. The agent never calls the server's: apps open a read-only `Hub` of their own process on the same state directory (`caudra-agent/src/apps/mod.rs`) and call `Hub::app_request` and `Hub::app_issues` (`src/api.rs`), which reread the saved connections on every call, never use the answer cache, refuse headers outside an allow-list and redirects out of the API root, and send nothing past the call's `Cutoff` (`src/cutoff.rs`)
- caudra-android: The native Android app uses Kotlin and Jetpack Compose. `app/` owns navigation, chat, approvals, networking, notifications and terminal input and rendering. `terminal-core/` builds Alacritty and its UniFFI bindings outside the Cargo workspace. The app uses OkHttp WebSockets for chat and terminal connections. `caudra-serve/src/push/` sends Web Push. Android receives it through UnifiedPush, with an optional embedded Google push distributor. `make mobile-check` runs the Android checks.

Spaces cut across the crates. Every session works in one, and its limits say what it may use and spend. `caudra-storage/src/spaces.rs` holds the tree and what belongs to which space, `caudra-config/src/spaces.rs` the limits and the live `SpaceContext`. `caudra-agent/src/spaces.rs` decides which space a session enters, and `caudra-providers/src/spending.rs` books what each request spends. Pass `&SpaceContext` explicitly: a model request without a space is refused (`NO_SPACE`). Return every refusal through `SpaceContext::refuse`, so the web card can offer `Allow in <space>`. Someone who only has General must notice nothing, so a new refusal applies only once `SpaceTree::is_divided()`. A new tool or module call needs its row in `REACHES` in `tests/serve/spaces.rs`.

First-party Workcell tools are native Rust: file_read, file_glob, file_grep, file_write, file_edit, file_apply_patch, file_index, websearch, webfetch, shell, execution_environment, and the source-code pair source_code_context and source_code_refs.
JavaScript runs in Caudra's native `code` tool (`caudra-agent/src/tools/native/code.rs`,
its description the source of truth) on Workcell's `js-runtime` (`caudra-agent/src/code/js/`), always locally. Its gateway and
`HostModule` framework live in `caudra-agent/src/code/`: a module turns a call into a plan, and only the
gateway authorizes and runs it. MCP (`caudra-agent/src/mcp/code/`) and `history` are the modules. The
`history` module searches the FTS5 index in `caudra-storage/src/history_search/` through the rerank
funnel in `caudra-agent/src/history/`, which a UI history search can reuse.
Caudra owns authorization, registration, and presentation. Workcell owns protocol-neutral contracts,
validation, bounds, atomicity, network policy, subprocess cleanup, and the JavaScript runtime. Its crates live under `workcell/` in this workspace. Keep Workcell logic there rather than
duplicating it in `caudra-workcell`.

The source-code group is read-only and constructed separately from the writable file group, so its
limits clamp to the file group's. Envelope bounding uses Workcell's own `fit`/`Shrinkable`, and a
`GraphPhaseSink` bridges `GraphProgress` phases to `ToolLive::Annotation` for build feedback. A
`SelectorRefusal` is a successful call that returned no rows, not a tool error.

Web tools are built with `production_with_proxy`. `ambient_proxy()` reads `HTTP(S)_PROXY`,
`ALL_PROXY`, and `NO_PROXY` through `global_env_value`, so a project `.env` cannot set them. An
unparseable value degrades to direct dialling with a warning that never logs the URL.

Every reqwest client Caudra builds for its own traffic starts from
`caudra_config::client::builder(&caudra_config::proxy_route(&url))` (or `https_proxy_route()` for fixed
public HTTPS endpoints), never a bare `reqwest::Client::builder()`: it turns off reqwest's environment
lookup before setting the route, and `client::HttpClient` runs requests from smol code on the shared
runtime. `caudra-proxy` owns the selection: per-scheme variable,
then `ALL_PROXY`, uppercase first, numeric loopback always direct, and the bypass list always set.
A `curl` child gets the same settings through `ProxyEnv::configure_command`.

`workcell/crates/js-guest` is QuickJS-NG on rquickjs, built for `wasm32-unknown-unknown` by
`scripts/build-js-guest.py` from its own `Cargo.lock`, outside the workspace. Building it needs that
rustup target and a clang with the WebAssembly backend. Caudra's unsafe code lives in four places:
the JavaScript guest's `src/abi.rs` and the syntax guest's `src/exports.rs` and `src/allocator.rs`
(a global allocator that hands out zeroed memory), each guarded by its own
`[lints]` and the wasm32 Clippy run in `make lint`; one `#[allow(unsafe_code)]` function in
`workcell-wasm-host`'s `src/lib.rs` that calls `Module::deserialize` for both runtimes; and three
`#[allow(unsafe_code)]` items in `caudra-computer/src/runtime/`: the `.msbver` static in `mod.rs`,
the `machine_cmd` module vendored from microsandbox's CLI, which adopts the descriptors the SDK
hands the VMM, and the `loader` in `static_kernel.rs`, which maps the guest kernel for the VMM in
musl builds, where a static executable has no `dlopen`. Both crates' `[lints]` lower `unsafe_code` from forbid to deny.
`workcell-js-runtime` embeds the guest and the gzipped `typescript.js`. Its `build.rs` compiles the
guest with wasmtime for the build's `TARGET` into `OUT_DIR`, and the crate embeds that too. Each
process loads the precompiled guest once and keeps it in memory, never on disk. If the engine refuses
the artifact (another wasmtime version, engine configuration, or missing CPU feature), the process
compiles the embedded wasm instead. Engine settings that change the compiled code belong in
`src/compilation.rs`, which `build.rs` shares. `build.rs` also runs the TypeScript prelude in the
guest on the build machine and embeds the guest memory, zstd-compressed, as the checker's TypeScript
snapshot. The checker restores it at first use, and prepares it from `typescript.js` instead when
its key does not match the embedded guest and TypeScript. What goes into the snapshot belongs in
`src/typescript.rs` and `src/splitmix.rs`, which `build.rs` shares, and a test checks that the
embedded snapshot is byte for byte the one the checker would prepare. Declaration snapshots live
only in memory. Never commit any of these artifacts: Nix builds the guest and TypeScript as
`packages.js-guest` and `packages.typescript-js`, and CI through `.github/actions/js-guest`.

Development and release builds use the same local Workcell workspace members and root `Cargo.lock`.
Edit `workcell/` directly. There are no sibling checkout overrides or separate Workcell revision bumps.

For runtime or release changes, run the production execution test (`caudra-workcell/tests/js_runtime.rs`)
with the built guest, not only a catalog check. Release smoke tests must fail when `code` is reserved
but unavailable: release jobs run `js-runtime-smoke`, which exits non-zero unless a snippet runs
through the `code` tool.

Caudra's own tools are native Rust in `caudra-agent/src/tools/native`, registered from
`CAUDRA_NATIVE_TOOL_NAMES`: session work, orchestration, and interactive surfaces such as task,
code, tool_output, and view_image. They emit structured `ToolOutput` so the UI renders and
restores them in Rust, with no Lua round-trip on session load, click, or theme change.
`src/cmd::register_builtin_tools` is the single registration choke point for both native families.

Caudra ships no Lua plugins: every built-in tool is native Rust. `DEFAULT_BUILTINS` lists the
`[plugins.<name>]` config keys that still configure those tools. The Lua host and its API are fully
supported for external plugins. Cover a Lua API change with a small inline plugin in
`caudra-lua/tests/` or a case in `caudra-lua/tests/lua/`.

## Config files

User-authored TOML configs upgrade themselves like `caudra.db` does (`caudra-config/src/migration/`):

- Renaming, moving, retyping or removing a key is a format change: add a `Step` to that file's `ConfigFormat` and raise `latest` in the same commit. Never add a fix-it error stub or a serde alias for an old spelling. A new optional key that older builds can ignore needs no bump.
- Read a config file through `migration::read` / `upgrade_text`, never `toml::from_str` on the raw file, so every parser sees the latest shape.
- Write a global file only through `atomic_file`, after `migration::ensure_current`. Never rewrite a project `.caudra/` file except from `caudra config migrate --project`.
- Backups go through `caudra_storage::backups` into the state dir's `backups/`, never beside the original.
- A test that writes a global config back must declare the current `version`, or the write is refused as `Pending`.

## Docs

The website is maintained separately and consumes the canonical docs from this repository. Docs generation and a raw `cargo build` require no JavaScript tooling or website build. Only the `web-ui` cargo feature needs bun, and Make targets turn it on (`WEB_UI=0` opts out): `caudra-serve/build.rs` runs `bun install --frozen-lockfile` and `bun run build` in `caudra-serve/web`, unless `CAUDRA_WEB_UI_DIST` names a dist that `scripts/web-ui-stamp.py` stamped from the same sources (`caudra-serve/src/stamp.rs`). CI runs bun only in the `web-assets` job and hands the dist to every other job as an artifact. Nix builds it from a fixed-output derivation (`webUiDepsHash` in `flake.nix`). Never commit `web/dist`. `make web` builds and tests the frontend, and `make web-dev` serves it with hot reload against a running debug `caudra serve` (`CAUDRA_SERVE_URL` picks another).

Canonical user docs live in `docs/content/*.md`, with YAML titles/descriptions and shared ordering in `docs/navigation.json`. A large page splits into subpages under `docs/content/<page>/`, one level deep, as `docs/AGENTS.md` describes. Native builds and offline docs read these checked-in sources directly and must never depend on network access.

Canonical site and installer origin: `https://caudra.ai`. Configuration examples: `https://caudra.ai/docs/reference-configs/`.

Generated by `caudra-docgen` (`make gen-docs` / `make gen-docs-check`): tools, providers, configuration, reference-configs, lua-api, plugins, keybindings, and commands. It also writes `docs/examples/<stem>.example.toml` for every TOML config file (the references that reference-configs shows), and the text between `<!-- caudra-docgen:NAME -->` and `<!-- /caudra-docgen:NAME -->` markers in hand-written pages (`caudra-docgen/src/gen_regions.rs`): config key tables. Change the metadata in caudra-config (`example/`, `files.rs`, the `FIELDS` tables), never the generated text.

The release-notes page is never checked in. `ReleaseNotes::page` in caudra-docs builds it from `release-notes/*.md` when `src/docs.rs` and the caudra-docs tests load the library, and the website builds its own from the same files, which `scripts/update-website-docs.py` treats as publishing inputs.

Hand-written: quick-start, accounts, web-search, permissions, secrets, skills, mcp, cli, headless, acp, serve, board, connect, mobile, token-economy, context, memory, learning, sessions, review, workbench, worktrees, documents, presentations, system-prompts, queue, notifications, telemetry, markdown, hooks, integrations, code-intelligence, and the docs index.

Style, tone, structure, and canonical format rules: `docs/AGENTS.md`. Read it before writing any docs. Preserve public `/docs/` URLs and section anchors when moving sources.

## Release notes

A commit with a user-visible change (a feature, a fix, changed behaviour, or a step users must take) also updates the next release's notes: the newest `release-notes/*.md`, or a new file for the next version when `git tag -l v<its version>` shows the newest already shipped. Follow [Release notes](CONTRIBUTING.md#release-notes), with `release-notes/0.3.0-preview.1.md` as the model. Write for someone updating: what they will notice and what they must do, never how it was built. Extend the bullet about the same work before adding one. Load `pstack/unslop` and apply it to every line you add. Before a release, reread the whole file and tighten it. `cargo nextest run -p caudra-docs -E 'test(/release_notes/)'` only catches bloat. No `make gen-docs` is needed: the Release notes docs page is built from the files, never checked in.

<!-- caudra:learned -->
## Learned workspace facts

- `cargo nextest -p X --features caudra-serve/web-ui` fails unless caudra-serve is selected too. Add `-p caudra-serve`, or use `--workspace --features caudra-serve/web-ui -E 'package(X) & test(/.../)'`.
- On a feature branch without an upstream, `make test` and `make lint` find no diff once the branch is merged into `main`. Set `TEST_BASE=<pre-merge main commit>`.
- Recheck `wc -w` on the release notes after merging `main`. Both sides add bullets, and the total often passes the 2,000-word cap.
<!-- /caudra:learned -->
