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
WEB_UI_FEATURES := $(if $(filter 1,$(WEB_UI)),--features caudra-serve/web-ui)

include scripts/cargo-cache.mk

# Cargo targets share one host-wide jobserver (scripts/host-jobserver.py) unless JOBSERVER is empty
# or the caller already set CARGO_MAKEFLAGS. The flags are computed once, on the first Cargo target.
JOBSERVER ?= 1
CARGO_TARGETS := build check run test test-all test-mcp-servers test-ui-hosts lint lint-all lint-fix install \
	install-fast gen-docs gen-docs-check workcell-build workcell-run workcell-release \
	workcell-check-native workcell-doc-test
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
JS_GUEST_MANIFEST := workcell/crates/js-guest/Cargo.toml
# What the mobile transport must never pull into an Android build: the workspace-hack's
# desktop crates.
ANDROID_TARGET := aarch64-linux-android
ANDROID_FORBIDDEN := aws-lc-sys|aws-lc-rs|crossterm|image|hyper

.PHONY: help hooks js-guest incremental-sweep jobserver-status jobserver-reset install install-fast build check run test test-all test-mcp-servers test-ui-hosts lint lint-all lint-fix fmt-check fmt pylint distribution-tests formats-lint formats-check features-lint standalone-check gen-docs gen-docs-check sync-pstack sync-mattpocock sync-emil workcell-build workcell-run workcell-release workcell-check-native workcell-doc-test machete hakari web web-dev ci

help:
	@printf '%s\n' \
		'Caudra development targets:' \
		'  make build          Build Caudra' \
		'  make run            Run Caudra (Cargo flags via ARGS)' \
		'  make install        Install Caudra' \
		'  make install-fast   Install using the release-fast profile' \
		'  make hooks          Install the repository git hooks for every worktree' \
		'  make js-guest       Build the QuickJS guest wasm without building Caudra' \
		'  make incremental-sweep  Trim incremental caches to INCREMENTAL_CACHE_SIZE (default 25G)' \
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
		'  make workcell-build Build the standalone Workcell server' \
		'  make workcell-run   Run Workcell (server flags via ARGS)' \
		'  make workcell-release  Build the release Workcell server' \
		'  make workcell-check-native  Check native Workcell features' \
		'  make workcell-doc-test  Run Workcell doctests' \
		'  make machete        Check unused dependencies' \
		'  make hakari         Check the workspace-hack is current' \
		'  make web            Build and test the web UI that Make builds embed (needs bun)' \
		'  make web-dev        Serve the web UI with hot reload against a running caudra serve' \
		'  make mobile-check   Typecheck and test the mobile app, and check the packages it shares with the web' \
		'  make mobile-android Build the debug Android APK and check it holds no Google Play services code' \
		'  make mobile-android-test  Run the Android push and intents modules'"'"' JVM unit tests' \
		'  make mobile-android-install  Install the debug APK on the device ANDROID_SERIAL names' \
		'  make mobile-android-dev  Build the release-like dev APK, signed with the key keystore.properties names' \
		'  make mobile-android-arm64  Build and check the release-like dev APK for an arm64 phone' \
		'  make mobile-page-size-check  Check the native libraries of MOBILE_APK load on 16 KB pages' \
		'  make mobile-e2e     Run the Maestro flows against a fresh server on the device ANDROID_SERIAL names' \
		'  make mobile-e2e-release  Install the dev APK and run the Maestro flows on it; MOBILE_PREVIOUS_APK adds the upgrade check' \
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

incremental-sweep:
	$(PYTHON) scripts/sweep-incremental.py

jobserver-status:
	$(PYTHON) scripts/host-jobserver.py status

jobserver-reset:
	$(PYTHON) scripts/host-jobserver.py reset

install: js-guest incremental-sweep
	$(CARGO) install --locked --path . --force $(WEB_UI_FEATURES)

install-fast: js-guest incremental-sweep
	$(CARGO) install --locked --path . --force --profile release-fast $(WEB_UI_FEATURES)

build: js-guest incremental-sweep
	$(CARGO) build $(WEB_UI_FEATURES) $(ARGS)

check: js-guest incremental-sweep
	$(CARGO) check --workspace --tests $(WEB_UI_FEATURES) $(ARGS)

run: js-guest incremental-sweep
	$(CARGO) run --package caudra $(WEB_UI_FEATURES) $(ARGS)

test: export CARGO := $(CARGO)
test: js-guest incremental-sweep
	$(CARGO) nextest run --workspace --no-run $(WEB_UI_FEATURES) $(ARGS)
	$(PYTHON) scripts/changed-tests.py $(WEB_UI_FEATURES) $(ARGS)

test-all: js-guest incremental-sweep
	$(CARGO) nextest run --workspace $(WEB_UI_FEATURES) $(ARGS)

test-ui-hosts: js-guest incremental-sweep
	CAUDRA_UI_TEST_HOST=slots $(CARGO) nextest run -p caudra-ui $(ARGS)
	CAUDRA_UI_TEST_HOST=native $(CARGO) nextest run -p caudra-ui $(ARGS)

test-mcp-servers: export CARGO := $(CARGO)
test-mcp-servers: js-guest incremental-sweep
	$(PYTHON) scripts/mcp-servers.py test $(ARGS)

lint: export CARGO := $(CARGO)
lint: js-guest incremental-sweep
	$(PYTHON) scripts/build-js-guest.py --lint
	$(PYTHON) scripts/changed-lint.py $(WEB_UI_FEATURES)

lint-all: js-guest incremental-sweep
	$(PYTHON) scripts/build-js-guest.py --lint
	$(CARGO) clippy --all --tests $(WEB_UI_FEATURES) -- -D warnings

lint-fix: js-guest incremental-sweep
	$(CARGO) clippy --all --tests --fix $(WEB_UI_FEATURES)

fmt-check:
	$(CARGO) fmt --all -- --check
	$(CARGO) fmt --manifest-path $(JS_GUEST_MANIFEST) -- --check
	stylua --check $(LUA_SOURCES)
	ruff format --check scripts/

fmt:
	$(CARGO) fmt --all
	$(CARGO) fmt --manifest-path $(JS_GUEST_MANIFEST)
	stylua $(LUA_SOURCES)
	ruff format scripts/

pylint:
	ruff check scripts/
	ty check scripts/

distribution-tests:
	$(PYTHON) scripts/test-ci-runners.py
	$(PYTHON) scripts/test-sweep-incremental.py
	$(PYTHON) scripts/test-time-command.py
	$(PYTHON) scripts/test-make.py
	$(PYTHON) scripts/test-nextest.py
	$(PYTHON) scripts/test-changed-tests.py
	$(PYTHON) scripts/test-changed-lint.py
	$(PYTHON) scripts/test-host-jobserver.py
	$(PYTHON) scripts/test-build-js-guest.py
	$(PYTHON) scripts/test-build-attribution.py
	$(PYTHON) scripts/test-install.py
	$(PYTHON) scripts/test-release.py
	$(PYTHON) scripts/test-persisted-formats.py
	$(PYTHON) scripts/test-feature-parity.py
	$(PYTHON) scripts/test-web-ui-stamp.py
	$(PYTHON) scripts/test-githooks.py

formats-lint:
	$(PYTHON) scripts/persisted-formats.py lint

formats-check:
	$(PYTHON) scripts/persisted-formats.py check

features-lint:
	$(PYTHON) scripts/feature-parity.py

standalone-check: incremental-sweep
	$(CARGO) check -p caudra-h3 --lib --tests
	$(CARGO) check -p caudra-mobile-transport --lib --tests
	$(CARGO) tree -p caudra-mobile-transport --target $(ANDROID_TARGET) -e normal,build --prefix none \
		| { ! grep -E '^($(ANDROID_FORBIDDEN)) '; }

gen-docs: js-guest incremental-sweep
	$(CARGO) run -p caudra-docgen

gen-docs-check: js-guest incremental-sweep
	$(CARGO) run -p caudra-docgen -- --check

sync-pstack:
	$(PYTHON) scripts/sync-skillpack.py pstack $(ARGS)

sync-mattpocock:
	$(PYTHON) scripts/sync-skillpack.py mattpocock $(ARGS)

sync-emil:
	$(PYTHON) scripts/sync-skillpack.py emil $(ARGS)

workcell-build: js-guest incremental-sweep
	$(CARGO) build $(if $(filter --locked,$(ARGS)),,--locked) --package workcell-mcp $(ARGS)

workcell-run: js-guest incremental-sweep
	$(CARGO) run --locked --package workcell-mcp -- $(ARGS)

workcell-release: js-guest incremental-sweep
	$(CARGO) build --locked --release --package workcell-mcp

workcell-check-native: js-guest incremental-sweep
	$(MAKE) -C workcell check-native

workcell-doc-test: js-guest incremental-sweep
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

MOBILE_DIR := caudra-mobile
ANDROID_HOME ?= $(HOME)/Android/sdk
MOBILE_ABIS ?= x86_64
MOBILE_DEBUG_APK := $(MOBILE_DIR)/android/app/build/outputs/apk/debug/app-debug.apk
MOBILE_DEV_APK := $(MOBILE_DIR)/android/app/build/outputs/apk/release/app-release.apk
MOBILE_APK ?= $(MOBILE_DEBUG_APK)
MOBILE_PREVIOUS_APK ?=
MOBILE_BUILD = $(shell git rev-parse --short=9 HEAD 2>/dev/null)
GOOGLE_PROPRIETARY_CLASSES := ^C .*[[:space:]](com\.google\.firebase|com\.google\.android\.gms)\.

.PHONY: mobile-check mobile-android mobile-android-test mobile-android-dev mobile-android-arm64 mobile-apk-check mobile-release-permissions-check mobile-page-size-check mobile-android-install mobile-e2e mobile-e2e-release
mobile-check:
	cd $(WEB_DIR) && $(BUN) install --frozen-lockfile
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && $(BUN) run scripts/check-shared-deps.ts && $(BUN) run typecheck && $(BUN) test && $(BUN) run test:components

mobile-android:
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && APP_VARIANT=debug $(BUN) x expo prebuild --platform android --no-install
	cd $(MOBILE_DIR)/android && CAUDRA_MOBILE_BUILD=$(MOBILE_BUILD) ANDROID_HOME=$(ANDROID_HOME) ./gradlew assembleDebug -PreactNativeArchitectures=$(MOBILE_ABIS)
	$(MAKE) mobile-apk-check

mobile-android-test:
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && APP_VARIANT=debug $(BUN) x expo prebuild --platform android --no-install
	cd $(MOBILE_DIR)/android && ANDROID_HOME=$(ANDROID_HOME) ./gradlew :push:testDebugUnitTest :intents:testDebugUnitTest

mobile-android-dev:
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && APP_VARIANT=dev $(BUN) x expo prebuild --platform android --no-install
	cd $(MOBILE_DIR)/android && APP_VARIANT=dev CAUDRA_MOBILE_BUILD=$(MOBILE_BUILD) ANDROID_HOME=$(ANDROID_HOME) ./gradlew assembleRelease -PreactNativeArchitectures=$(MOBILE_ABIS)
	$(MAKE) mobile-apk-check mobile-page-size-check mobile-release-permissions-check MOBILE_APK=$(MOBILE_DEV_APK)

mobile-android-arm64:
	$(MAKE) mobile-android-dev MOBILE_ABIS=arm64-v8a
	mkdir -p target/mobile
	cp $(MOBILE_DEV_APK) target/mobile/caudra-dev-arm64.apk

mobile-release-permissions-check:
	@"$(ANDROID_HOME)/cmdline-tools/latest/bin/apkanalyzer" manifest print "$(MOBILE_APK)" | $(PYTHON) $(MOBILE_DIR)/scripts/check-release-permissions.py

mobile-apk-check:
	@test -f "$(MOBILE_APK)" || { echo "$(MOBILE_APK) is missing; build the APK first"; exit 1; }
	@dex=$$("$(ANDROID_HOME)/cmdline-tools/latest/bin/apkanalyzer" dex packages --defined-only "$(MOBILE_APK)") || exit $$?; \
	classes=$$(grep -cE '$(GOOGLE_PROPRIETARY_CLASSES)' <<< "$$dex" || true); \
	if [ "$$classes" -ne 0 ]; then echo "$(MOBILE_APK) holds $$classes Firebase or Google Play services classes"; exit 1; fi; \
	echo "$(MOBILE_APK) holds no Firebase or Google Play services classes"

mobile-page-size-check:
	$(PYTHON) $(MOBILE_DIR)/scripts/check-android-page-size.py "$(MOBILE_APK)"

mobile-e2e:
	ANDROID_HOME=$(ANDROID_HOME) $(BUN) $(MOBILE_DIR)/scripts/e2e.ts

mobile-e2e-release:
	MOBILE_E2E_APK=$(abspath $(MOBILE_DEV_APK)) MOBILE_E2E_PREVIOUS_APK=$(if $(MOBILE_PREVIOUS_APK),$(abspath $(MOBILE_PREVIOUS_APK))) MOBILE_APP_ID=ai.caudra.app.dev MOBILE_SCHEME=caudra-dev \
		ANDROID_HOME=$(ANDROID_HOME) $(BUN) $(MOBILE_DIR)/scripts/e2e.ts

mobile-android-install:
	$(ANDROID_HOME)/platform-tools/adb install -r $(MOBILE_DEBUG_APK)

ci: fmt-check lint-all pylint formats-lint distribution-tests workcell-check-native test-all workcell-doc-test gen-docs-check machete hakari features-lint standalone-check
