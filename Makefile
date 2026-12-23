SHELL := bash
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

CARGO ?= cargo
PYTHON ?= python3
ARGS ?=
LUA_SOURCES := caudra-lua/lua caudra-lua/example caudra-lua/tests/lua
WEB_DIR := caudra-serve/web
BUN := bun --no-env-file
WEB_UI ?= 1
FUZZ_SECONDS ?= 60
GRAMMARS ?=
WEB_UI_FEATURES := $(if $(filter 1,$(WEB_UI)),--features caudra-serve/web-ui)

include scripts/cargo-cache.mk

# Cargo targets share one host-wide jobserver (scripts/host-jobserver.py) unless JOBSERVER is empty
# or the caller already set CARGO_MAKEFLAGS. The flags are computed once, on the first Cargo target.
JOBSERVER ?= 1
CARGO_TARGETS := build check run test test-all test-mcp-servers test-ui-hosts lint lint-all lint-fix install \
	install-fast computer-node gen-docs gen-docs-check syntax-parity workcell-check-native workcell-doc-test
ifeq ($(origin CARGO_MAKEFLAGS),undefined)
ifneq ($(JOBSERVER),)
ifneq ($(OS),Windows_NT)
JOBSERVER_FLAGS = $(eval JOBSERVER_FLAGS := $$(shell $$(PYTHON) scripts/host-jobserver.py ensure))$(JOBSERVER_FLAGS)
$(CARGO_TARGETS): export CARGO_MAKEFLAGS = $(JOBSERVER_FLAGS)
endif
endif
endif

export WORKCELL_JS_GUEST_WASM := $(CURDIR)/target/js-guest/js-guest.wasm
export WORKCELL_TYPESCRIPT_JS_GZ := $(CURDIR)/target/js-guest/typescript.js.gz
export WORKCELL_SYNTAX_GUEST_WASM := $(CURDIR)/target/syntax-guest/syntax-guest.wasm
# The microsandbox guest agent caudra-computer embeds, for this machine's CPU.
MSB_AGENTD_ARCH := $(patsubst arm64,aarch64,$(shell uname -m))
export MSB_EMBED_AGENTD_PATH := $(CURDIR)/target/msb-agentd/agentd-$(MSB_AGENTD_ARCH)
ifeq ($(shell uname -s)-$(MSB_AGENTD_ARCH),Darwin-aarch64)
SIGN_MACOS = $(PYTHON) scripts/sign-macos.py
endif
ifneq ($(SIGN_MACOS),)
# Let Cargo name the executable even with a custom target directory or profile.
SIGN_BUILD = --message-format=json-render-diagnostics | $(SIGN_MACOS) --cargo
run: export CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER := $(SIGN_MACOS) --run
INSTALL_ROOT = "$${CARGO_INSTALL_ROOT:-$${CARGO_HOME:-$$HOME/.cargo}}"
CAUDRA_INSTALL_FLAGS = --root $(INSTALL_ROOT)
SIGN_INSTALL = $(SIGN_MACOS) $(INSTALL_ROOT)/bin/caudra
endif
JS_GUEST_MANIFEST := workcell/crates/js-guest/Cargo.toml
SYNTAX_GUEST_MANIFEST := workcell/crates/syntax-guest/Cargo.toml
# Outside the workspace, with its own lockfile and target directory.
SYNTAX_PARITY := --locked --manifest-path workcell/crates/syntax-parity/Cargo.toml \
	--target-dir "$(CURDIR)/target/syntax-parity"
# What the mobile transport must never pull into an Android build: the workspace-hack's
# desktop crates. AWS-LC is allowed: it gives phones the post-quantum key exchange.
ANDROID_TARGET := aarch64-linux-android
ANDROID_FORBIDDEN := crossterm|image|hyper

.PHONY: help hooks js-guest syntax-guest msb-agentd dev-dylib syntax-parity fuzz-grammars target-sweep jobserver-status jobserver-reset install install-fast computer-node build check run test test-all test-mcp-servers test-ui-hosts lint lint-all lint-fix fmt-check fmt pylint distribution-tests formats-lint formats-check features-lint standalone-check gen-docs gen-docs-check sync-pstack sync-mattpocock sync-emil sync-knowledge-work workcell-check-native workcell-doc-test machete hakari web web-dev ci

help:
	@printf '%s\n' \
		'Caudra development targets:' \
		'  make build          Build Caudra' \
		'  make run            Run Caudra (Cargo flags via ARGS)' \
		'  make install        Install Caudra' \
		'  make install-fast   Install using the release-fast profile' \
		'  make computer-node  Build this checkout for computers and install it (COMPUTER=name to restart Caudra in one)' \
		'  make hooks          Install the repository git hooks for every worktree' \
		'  make js-guest       Build the QuickJS guest wasm without building Caudra' \
		'  make syntax-guest   Build the tree-sitter guest wasm without building Caudra' \
		'  make msb-agentd     Fetch the microsandbox guest agent that computers embed' \
		'  make syntax-parity  Run Clippy and the suite that checks the syntax guest against native tree-sitter' \
		'  make fuzz-grammars  Fuzz every shipped tree-sitter grammar for FUZZ_SECONDS each (GRAMMARS= to pick)' \
		'  make dev-dylib      Link test binaries against one shared library on Linux (DEV_DYLIB=0 to opt out)' \
		'  make target-sweep   Trim build units and incremental caches to TARGET_CACHE_SIZE (default 40G)' \
		'  make jobserver-status  Show the free tokens of the build jobserver every checkout shares' \
		'  make jobserver-reset   Restart the shared build jobserver with BUILD_JOBS tokens' \
		'  make check          Type-check workspace tests' \
		'  make lint           Run Clippy with warnings denied on the packages a change touches' \
		'  make lint-all       Run workspace Clippy with warnings denied' \
		'  make lint-fix       Apply Clippy fixes' \
		'  make test           Build every test, then run those of changed crates and their dependents' \
		'  make test-all       Run every workspace test with nextest' \
		'  make test-mcp-servers  Run the MCP server tests against pinned servers in Docker' \
		'  make test-ui-hosts  Run the caudra-ui tests with tabs in their slots, then across native channels' \
		'  make fmt            Format Rust, Lua, and Python' \
		'  make fmt-check      Check Rust, Lua, and Python formatting' \
		'  make pylint         Check Python lint and types' \
		'  make distribution-tests  Test build and distribution helpers' \
		'  make formats-lint   Check every versioned const is listed in scripts/persisted-formats.toml' \
		'  make formats-check  Check a patch keeps the persisted formats of its vX.Y.0' \
		'  make features-lint  Check no dev-dependency turns on features of a workspace crate' \
		'  make standalone-check  Check the crates outside workspace-hack build on the features they declare' \
		'  make gen-docs       Regenerate canonical documentation' \
		'  make gen-docs-check Check generated documentation' \
		'  make sync-pstack    Refresh the bundled pstack (ARGS="--source <cursor/plugins checkout>")' \
		'  make sync-mattpocock  Refresh the bundled mattpocock skills (ARGS="--source <mattpocock/skills checkout>")' \
		'  make sync-emil      Refresh the bundled emil skills (ARGS="--source <emilkowalski/skills checkout>")' \
		'  make sync-knowledge-work  Refresh the bundled knowledge-work skills (ARGS="--source <anthropics/knowledge-work-plugins checkout>")' \
		'  make workcell-check-native  Check native Workcell features' \
		'  make workcell-doc-test  Run Workcell doctests' \
		'  make machete        Check unused dependencies' \
		'  make hakari         Check the workspace-hack is current' \
		'  make web            Build and test the web UI that Make builds embed (needs bun)' \
		'  make web-dev        Serve the web UI with hot reload against a running caudra serve' \
		'  make mobile-check   Run the Android app'"'"'s JVM unit tests (needs no NDK)' \
		'  make mobile-android-test  Run the Android app'"'"'s JVM unit tests and lint' \
		'  make mobile-core    Build the terminal core for MOBILE_ABIS, its Kotlin bindings, and its notices (needs the NDK)' \
		'  make mobile-android Build and check the debug APK (MOBILE_GOOGLE_PUSH=0 leaves out Google push)' \
		'  make mobile-android-dev  Build and check the unsigned release-like dev APK' \
		'  make mobile-android-install  Install the debug APK on the device ANDROID_SERIAL names' \
		'  make mobile-apk-check  Check MOBILE_APK holds no Firebase or Google Play services classes' \
		'  make mobile-google-push-apk-check  Check MOBILE_APK holds Google push exactly when MOBILE_GOOGLE_PUSH is 1' \
		'  make mobile-page-size-check  Check the native libraries of MOBILE_APK load on 16 KB pages' \
		'  make mobile-release-permissions-check  Check MOBILE_APK requests no permission a release must not' \
		'  make ci             Run local application CI checks' \
		'Cargo flags: make build ARGS="--release"' \
		'Program arguments: make run ARGS="-- auth login"' \
		'Test base: make test diffs against TEST_BASE, else the upstream branch, else main' \
		'Web UI: Make builds embed it with bun, or from CAUDRA_WEB_UI_DIST; opt out with WEB_UI=0' \
		'Compiler cache: Cargo runs through sccache when installed; opt out with SCCACHE=' \
		'Build jobs: Cargo targets share BUILD_JOBS (default: CPU count) jobs across checkouts; opt out with JOBSERVER='

hooks:
	git config core.hooksPath "$$(dirname "$$(git rev-parse --path-format=absolute --git-common-dir)")/scripts/githooks"

js-guest:
	$(PYTHON) scripts/build-js-guest.py

syntax-guest:
	$(PYTHON) scripts/build-syntax-guest.py

msb-agentd:
	$(PYTHON) scripts/fetch-msb-agentd.py --arch $(MSB_AGENTD_ARCH)

# Nothing the parity crate builds embeds the JavaScript guest, so it needs only the syntax guest.
syntax-parity: WORKCELL_JS_GUEST_WASM :=
syntax-parity: WORKCELL_TYPESCRIPT_JS_GZ :=
syntax-parity: syntax-guest target-sweep
	$(CARGO) clippy $(SYNTAX_PARITY) --tests --examples -- -D warnings
	$(CARGO) nextest run $(SYNTAX_PARITY) $(ARGS)

fuzz-grammars:
	$(PYTHON) scripts/fuzz-grammars.py --seconds $(FUZZ_SECONDS) $(foreach grammar,$(GRAMMARS),--grammar $(grammar))

dev-dylib:
	$(PYTHON) scripts/dev-dylib.py

target-sweep:
	$(PYTHON) scripts/sweep-target.py

jobserver-status:
	$(PYTHON) scripts/host-jobserver.py status

jobserver-reset:
	$(PYTHON) scripts/host-jobserver.py reset

install-fast: INSTALL_PROFILE := --profile release-fast
install install-fast: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) install --locked --path . --force $(INSTALL_PROFILE) $(WEB_UI_FEATURES) $(CAUDRA_INSTALL_FLAGS)
	$(SIGN_INSTALL)

# The hub stays the installed CAUDRA, which only has to speak the same computer protocol.
CAUDRA ?= caudra
computer-node: export CARGO := $(CARGO)
computer-node: js-guest syntax-guest msb-agentd target-sweep
	$(PYTHON) scripts/computer-node.py --caudra $(CAUDRA) $(COMPUTER)

build: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) build $(WEB_UI_FEATURES) $(ARGS) $(SIGN_BUILD)

check: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) check --workspace --tests $(WEB_UI_FEATURES) $(ARGS)

run: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) run --package caudra $(WEB_UI_FEATURES) $(ARGS)

test: export CARGO := $(CARGO)
test: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) nextest run --workspace --no-run $(WEB_UI_FEATURES) $(ARGS)
	$(PYTHON) scripts/changed-tests.py $(WEB_UI_FEATURES) $(ARGS)

test-all: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) nextest run --workspace $(WEB_UI_FEATURES) $(ARGS)

test-ui-hosts: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	CAUDRA_UI_TEST_HOST=slots $(CARGO) nextest run -p caudra-ui $(ARGS)
	CAUDRA_UI_TEST_HOST=native $(CARGO) nextest run -p caudra-ui $(ARGS)

test-mcp-servers: export CARGO := $(CARGO)
test-mcp-servers: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(PYTHON) scripts/mcp-servers.py test $(ARGS)

lint: export CARGO := $(CARGO)
lint: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(PYTHON) scripts/build-js-guest.py --lint
	$(PYTHON) scripts/build-syntax-guest.py --lint
	$(PYTHON) scripts/changed-lint.py $(WEB_UI_FEATURES)

lint-all: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(PYTHON) scripts/build-js-guest.py --lint
	$(PYTHON) scripts/build-syntax-guest.py --lint
	$(CARGO) clippy --all --tests $(WEB_UI_FEATURES) -- -D warnings

lint-fix: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) clippy --all --tests --fix $(WEB_UI_FEATURES)

fmt-check:
	$(CARGO) fmt --all -- --check
	$(CARGO) fmt --manifest-path $(JS_GUEST_MANIFEST) -- --check
	$(CARGO) fmt --manifest-path $(SYNTAX_GUEST_MANIFEST) -- --check
	stylua --check $(LUA_SOURCES)
	ruff format --check scripts/

fmt:
	$(CARGO) fmt --all
	$(CARGO) fmt --manifest-path $(JS_GUEST_MANIFEST)
	$(CARGO) fmt --manifest-path $(SYNTAX_GUEST_MANIFEST)
	stylua $(LUA_SOURCES)
	ruff format scripts/

pylint:
	ruff check scripts/
	ty check scripts/

distribution-tests:
	$(PYTHON) scripts/test-ci-gate.py
	$(PYTHON) scripts/test-ci-runners.py
	$(PYTHON) scripts/test-runner-check.py
	$(PYTHON) scripts/test-sweep-target.py
	$(PYTHON) scripts/test-dev-dylib.py
	$(PYTHON) scripts/test-computer-node.py
	$(PYTHON) scripts/test-time-command.py
	$(PYTHON) scripts/test-make.py
	$(PYTHON) scripts/test-nextest.py
	$(PYTHON) scripts/test-nextest-trial.py
	$(PYTHON) scripts/test-changed-tests.py
	$(PYTHON) scripts/test-changed-lint.py
	$(PYTHON) scripts/test-host-jobserver.py
	$(PYTHON) scripts/test-build-js-guest.py
	$(PYTHON) scripts/test-build-syntax-guest.py
	$(PYTHON) scripts/test-build-attribution.py
	$(PYTHON) scripts/test-install.py
	$(PYTHON) scripts/test-release.py
	$(PYTHON) scripts/test-relay-inputs.py
	$(PYTHON) scripts/test-relay-release.py
	$(PYTHON) scripts/test-computer-images.py
	$(PYTHON) computer-images/test_update_system.py
	$(PYTHON) scripts/test-persisted-formats.py
	$(PYTHON) scripts/test-feature-parity.py
	$(PYTHON) scripts/test-check-syntax-locks.py
	$(PYTHON) scripts/test-fuzz-grammars.py
	$(PYTHON) scripts/test-web-ui-stamp.py
	$(PYTHON) scripts/test-githooks.py
	$(PYTHON) scripts/test-caudra-a11y.py

formats-lint:
	$(PYTHON) scripts/persisted-formats.py lint

formats-check:
	$(PYTHON) scripts/persisted-formats.py check

features-lint:
	$(PYTHON) scripts/feature-parity.py
	$(PYTHON) scripts/check-syntax-locks.py

standalone-check: target-sweep
	$(CARGO) check -p caudra-h3 --lib --tests
	$(CARGO) check -p caudra-mobile-transport --lib --tests
	$(CARGO) check -p caudra-mobile-transport --features bindgen --bin uniffi-bindgen
	$(CARGO) tree -p caudra-mobile-transport --target $(ANDROID_TARGET) -e normal,build --prefix none \
		| { ! grep -E '^($(ANDROID_FORBIDDEN)) '; }

gen-docs: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) run -p caudra-docgen

gen-docs-check: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) run -p caudra-docgen -- --check

sync-pstack:
	$(PYTHON) scripts/sync-skillpack.py pstack $(ARGS)

sync-mattpocock:
	$(PYTHON) scripts/sync-skillpack.py mattpocock $(ARGS)

sync-emil:
	$(PYTHON) scripts/sync-skillpack.py emil $(ARGS)

sync-knowledge-work:
	$(PYTHON) scripts/sync-skillpack.py knowledge-work $(ARGS)

workcell-check-native: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(MAKE) -C workcell check-native

workcell-doc-test: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) test --locked --doc --package 'workcell*'

machete:
	$(CARGO) machete

hakari:
	$(CARGO) hakari generate --diff
	$(CARGO) hakari manage-deps --dry-run

web:
	cd $(WEB_DIR) && $(BUN) install --frozen-lockfile && $(BUN) run typecheck && $(BUN) run test && $(BUN) run build

web-dev:
	cd $(WEB_DIR) && $(BUN) install --frozen-lockfile && $(BUN) run dev

.PHONY: web-e2e
web-e2e:
	cd $(WEB_DIR) && $(BUN) run build && $(BUN) e2e/run.ts

ANDROID_DIR := caudra-android
ANDROID_HOME ?= $(HOME)/Android/sdk
ANDROID_BUILD_NUMBER ?= 1
MOBILE_ABIS ?= x86_64
comma := ,
MOBILE_ABI_LIST = $(subst $(comma), ,$(MOBILE_ABIS))
# Google push: UnifiedPush's embedded FCM distributor, no Google code. F-Droid builds pass MOBILE_GOOGLE_PUSH=0.
MOBILE_GOOGLE_PUSH ?= 1
MOBILE_APKS := $(ANDROID_DIR)/app/build/outputs/apk
MOBILE_DEBUG_APK := $(MOBILE_APKS)/debug/app-debug.apk
MOBILE_DEV_APK := $(MOBILE_APKS)/dev/app-dev-unsigned.apk
MOBILE_APK ?= $(MOBILE_DEBUG_APK)
MOBILE_APK_CHECKS := mobile-apk-check mobile-google-push-apk-check mobile-page-size-check
GOOGLE_PROPRIETARY_CLASSES := ^C .*[[:space:]](com\.google\.firebase|com\.google\.android\.gms)\.
APKANALYZER = $(ANDROID_HOME)/cmdline-tools/latest/bin/apkanalyzer
TERMINAL_CORE = ANDROID_HOME=$(ANDROID_HOME) $(PYTHON) $(ANDROID_DIR)/terminal-core/build.py
GRADLE = cd $(ANDROID_DIR) && ANDROID_HOME=$(ANDROID_HOME) MOBILE_GOOGLE_PUSH=$(MOBILE_GOOGLE_PUSH) \
	./gradlew -Pabis=$(MOBILE_ABIS) -PbuildNumber=$(ANDROID_BUILD_NUMBER)

.PHONY: mobile-check mobile-android-test mobile-core mobile-android mobile-android-dev mobile-android-install mobile-apk-check mobile-google-push-apk-check mobile-page-size-check mobile-release-permissions-check
mobile-check:
	$(TERMINAL_CORE) kotlin
	$(GRADLE) :app:testDebugUnitTest

mobile-android-test: mobile-check
	$(GRADLE) :app:lintDebug

mobile-core:
	$(TERMINAL_CORE) $(foreach abi,$(MOBILE_ABI_LIST),--abi $(abi))

mobile-android: mobile-core
	$(GRADLE) :app:assembleDebug
	$(MAKE) $(MOBILE_APK_CHECKS) MOBILE_APK=$(MOBILE_DEBUG_APK)

mobile-android-dev: mobile-core
	$(GRADLE) :app:assembleDev
	$(MAKE) $(MOBILE_APK_CHECKS) mobile-release-permissions-check MOBILE_APK=$(MOBILE_DEV_APK)

mobile-android-install:
	$(ANDROID_HOME)/platform-tools/adb install -r $(MOBILE_DEBUG_APK)

mobile-release-permissions-check:
	@"$(APKANALYZER)" manifest print "$(MOBILE_APK)" | $(PYTHON) $(ANDROID_DIR)/scripts/check-release-permissions.py

mobile-apk-check:
	@test -f "$(MOBILE_APK)" || { echo "$(MOBILE_APK) is missing; build the APK first"; exit 1; }
	@dex=$$("$(APKANALYZER)" dex packages --defined-only "$(MOBILE_APK)") || exit $$?; \
	classes=$$(grep -cE '$(GOOGLE_PROPRIETARY_CLASSES)' <<< "$$dex" || true); \
	if [ "$$classes" -ne 0 ]; then echo "$(MOBILE_APK) holds $$classes Firebase or Google Play services classes"; exit 1; fi; \
	echo "$(MOBILE_APK) holds no Firebase or Google Play services classes"

mobile-google-push-apk-check:
	$(PYTHON) $(ANDROID_DIR)/scripts/check-google-push-apk.py "$(APKANALYZER)" "$(MOBILE_APK)" $(MOBILE_GOOGLE_PUSH)

mobile-page-size-check:
	$(PYTHON) $(ANDROID_DIR)/scripts/check-android-page-size.py "$(MOBILE_APK)"

ci: fmt-check lint-all pylint formats-lint distribution-tests workcell-check-native test-all workcell-doc-test gen-docs-check machete hakari features-lint standalone-check
