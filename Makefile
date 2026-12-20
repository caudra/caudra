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
	install-fast gen-docs gen-docs-check syntax-parity workcell-check-native workcell-doc-test \
	mobile-transport-bindgen mobile-transport mobile-ios-transport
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
JS_GUEST_MANIFEST := workcell/crates/js-guest/Cargo.toml
SYNTAX_GUEST_MANIFEST := workcell/crates/syntax-guest/Cargo.toml
# Outside the workspace, with its own lockfile and target directory.
SYNTAX_PARITY := --locked --manifest-path workcell/crates/syntax-parity/Cargo.toml \
	--target-dir "$(CURDIR)/target/syntax-parity"
# What the mobile transport must never pull into an Android build: the workspace-hack's
# desktop crates. AWS-LC is allowed: it gives phones the post-quantum key exchange.
ANDROID_TARGET := aarch64-linux-android
ANDROID_FORBIDDEN := crossterm|image|hyper

.PHONY: help hooks js-guest syntax-guest msb-agentd dev-dylib syntax-parity fuzz-grammars target-sweep jobserver-status jobserver-reset install install-fast build check run test test-all test-mcp-servers test-ui-hosts lint lint-all lint-fix fmt-check fmt pylint distribution-tests formats-lint formats-check features-lint standalone-check gen-docs gen-docs-check sync-pstack sync-mattpocock sync-emil sync-knowledge-work workcell-check-native workcell-doc-test machete hakari web web-dev ci

help:
	@printf '%s\n' \
		'Caudra development targets:' \
		'  make build          Build Caudra' \
		'  make run            Run Caudra (Cargo flags via ARGS)' \
		'  make install        Install Caudra' \
		'  make install-fast   Install using the release-fast profile' \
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
		'  make mobile-check   Typecheck and test the mobile app, and check the packages it shares with the web' \
		'  make mobile-android Build the debug Android APK and check it holds no Google Play services code (MOBILE_GOOGLE_PUSH=0 leaves out Google push)' \
		'  make mobile-transport  Build the QUIC socket library for MOBILE_ABIS, its Kotlin bindings, and its notices' \
		'  make mobile-ios-transport  Build the QUIC socket library as an XCFramework with its Swift bindings (macOS)' \
		'  make mobile-android-test  Run the Android push, intents, quic and terminal-keys modules'"'"' JVM unit tests' \
		'  make mobile-android-install  Install the debug APK on the device ANDROID_SERIAL names' \
		'  make mobile-android-dev  Build the release-like dev APK, signed with the key keystore.properties names' \
		'  make mobile-android-arm64  Build and check the release-like dev APK for an arm64 phone' \
		'  make mobile-quic-apk-check  Check MOBILE_APK holds the QUIC socket library, JNA and their notices for each of MOBILE_ABIS' \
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

install: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) install --locked --path . --force $(WEB_UI_FEATURES)

install-fast: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) install --locked --path . --force --profile release-fast $(WEB_UI_FEATURES)

build: js-guest syntax-guest msb-agentd dev-dylib target-sweep
	$(CARGO) build $(WEB_UI_FEATURES) $(ARGS)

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
	$(PYTHON) scripts/test-ci-runners.py
	$(PYTHON) scripts/test-runner-check.py
	$(PYTHON) scripts/test-sweep-target.py
	$(PYTHON) scripts/test-dev-dylib.py
	$(PYTHON) scripts/test-time-command.py
	$(PYTHON) scripts/test-make.py
	$(PYTHON) scripts/test-nextest.py
	$(PYTHON) scripts/test-changed-tests.py
	$(PYTHON) scripts/test-changed-lint.py
	$(PYTHON) scripts/test-host-jobserver.py
	$(PYTHON) scripts/test-build-js-guest.py
	$(PYTHON) scripts/test-build-syntax-guest.py
	$(PYTHON) scripts/test-build-attribution.py
	$(PYTHON) scripts/test-install.py
	$(PYTHON) scripts/test-release.py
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

MOBILE_DIR := caudra-mobile
ANDROID_HOME ?= $(HOME)/Android/sdk
ANDROID_BUILD_NUMBER ?= 1

.PHONY: android-native android-native-dev android-native-test android-native-core
android-native-core:
	ANDROID_HOME=$(ANDROID_HOME) $(PYTHON) caudra-android/terminal-core/build.py $(foreach abi,$(MOBILE_ABI_LIST),--abi $(abi))

android-native android-native-dev: android-native-core
	cd caudra-android && ANDROID_HOME=$(ANDROID_HOME) ./gradlew -Pabis=$(MOBILE_ABIS) -PbuildNumber=$(ANDROID_BUILD_NUMBER) $(if $(filter android-native-dev,$@),assembleDev,assembleDebug)

android-native-test:
	$(PYTHON) caudra-android/terminal-core/build.py kotlin
	cd caudra-android && ANDROID_HOME=$(ANDROID_HOME) ./gradlew :app:testDebugUnitTest :app:lintDebug

MOBILE_ABIS ?= x86_64
MOBILE_DEBUG_APK := $(MOBILE_DIR)/android/app/build/outputs/apk/debug/app-debug.apk
MOBILE_DEV_APK := $(MOBILE_DIR)/android/app/build/outputs/apk/release/app-release.apk
MOBILE_APK ?= $(MOBILE_DEBUG_APK)
MOBILE_PREVIOUS_APK ?=
MOBILE_BUILD = $(shell git rev-parse --short=9 HEAD 2>/dev/null)
GOOGLE_PROPRIETARY_CLASSES := ^C .*[[:space:]](com\.google\.firebase|com\.google\.android\.gms)\.
# Google push: UnifiedPush's embedded FCM distributor, no Google code. F-Droid builds pass MOBILE_GOOGLE_PUSH=0.
MOBILE_GOOGLE_PUSH ?= 1
APKANALYZER = $(ANDROID_HOME)/cmdline-tools/latest/bin/apkanalyzer
# The QUIC socket library the quic module loads, its UniFFI bindings, and its notices, all generated.
MOBILE_TRANSPORT := caudra-mobile-transport
MOBILE_TRANSPORT_LIB := $(subst -,_,$(MOBILE_TRANSPORT))
MOBILE_QUIC_ANDROID := $(MOBILE_DIR)/modules/quic/android/generated
MOBILE_QUIC_IOS := $(MOBILE_DIR)/modules/quic/ios/generated
MOBILE_MIN_SDK := 24
MOBILE_IOS_TARGETS := aarch64-apple-ios aarch64-apple-ios-sim
HOST_DYLIB := $(if $(filter Darwin,$(shell uname -s)),dylib,so)
MOBILE_TARGET_DIR := $(or $(CARGO_TARGET_DIR),target)
MOBILE_BINDGEN := $(MOBILE_TARGET_DIR)/debug/uniffi-bindgen generate $(MOBILE_TARGET_DIR)/debug/lib$(MOBILE_TRANSPORT_LIB).$(HOST_DYLIB) --no-format
comma := ,
MOBILE_ABI_LIST = $(subst $(comma), ,$(MOBILE_ABIS))
# The Rust target of an Android ABI.
android_triple = $(patsubst arm64-v8a,aarch64-linux-android,$(patsubst armeabi-v7a,armv7-linux-androideabi,$(patsubst x86_64,x86_64-linux-android,$(patsubst x86,i686-linux-android,$(1)))))
# Gradle builds the app with the NDK react-native's version catalog names, so cargo-ndk builds the library with it too.
MOBILE_NDK_CATALOG := $(MOBILE_DIR)/node_modules/react-native/gradle/libs.versions.toml
MOBILE_LICENSES := $(MOBILE_QUIC_ANDROID)/resources/licenses

.PHONY: mobile-check mobile-transport mobile-transport-bindgen mobile-transport-kotlin mobile-ios-transport mobile-android mobile-android-test mobile-android-dev mobile-android-arm64 mobile-apk-check mobile-google-push-apk-check mobile-quic-apk-check mobile-release-permissions-check mobile-page-size-check mobile-android-install mobile-e2e mobile-e2e-release
mobile-check:
	cd $(WEB_DIR) && $(BUN) install --frozen-lockfile
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && $(BUN) run scripts/check-shared-deps.ts && $(BUN) run typecheck && $(BUN) test && $(BUN) run test:components

# UniFFI reads the interface from a host build of the library, as the Android one is stripped.
mobile-transport-bindgen: target-sweep
	$(CARGO) build -p $(MOBILE_TRANSPORT) --features bindgen --lib --bin uniffi-bindgen

mobile-transport-kotlin: mobile-transport-bindgen
	rm -rf $(MOBILE_QUIC_ANDROID)/kotlin
	$(MOBILE_BINDGEN) --language kotlin --out-dir $(MOBILE_QUIC_ANDROID)/kotlin

# One attribution bundle per ABI under licenses/<abi>/, as each ABI's library has its own dependency graph. Each
# carries THIRD_PARTY_LICENSES, so JNA's license too.
mobile-transport: mobile-transport-kotlin
	rm -rf $(MOBILE_QUIC_ANDROID)/jniLibs $(MOBILE_QUIC_ANDROID)/resources
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile
	@ndk=$$(sed -n 's/^ndkVersion = "\(.*\)"$$/\1/p' $(MOBILE_NDK_CATALOG)); \
	test -n "$$ndk" || { echo "$(MOBILE_NDK_CATALOG) names no ndkVersion"; exit 1; }; \
	test -d "$(ANDROID_HOME)/ndk/$$ndk" || { echo "NDK $$ndk is missing from $(ANDROID_HOME)/ndk; install it with sdkmanager \"ndk;$$ndk\""; exit 1; }; \
	echo "cargo ndk with NDK $$ndk"; \
	ANDROID_HOME=$(ANDROID_HOME) ANDROID_NDK_HOME=$(ANDROID_HOME)/ndk/$$ndk $(CARGO) ndk --platform $(MOBILE_MIN_SDK) \
		$(foreach abi,$(MOBILE_ABI_LIST),-t $(abi)) -o $(MOBILE_QUIC_ANDROID)/jniLibs build --release -p $(MOBILE_TRANSPORT) --lib
	$(foreach abi,$(MOBILE_ABI_LIST),$(PYTHON) scripts/build-attribution.py --manifest-path Cargo.toml --package $(MOBILE_TRANSPORT) \
		--target $(call android_triple,$(abi)) --output-dir $(MOBILE_LICENSES)/$(abi) &&) true

mobile-ios-transport: mobile-transport-bindgen
	rm -rf $(MOBILE_QUIC_IOS)
	$(MOBILE_BINDGEN) --language swift --out-dir $(MOBILE_QUIC_IOS)/bindings
	mkdir -p $(MOBILE_QUIC_IOS)/headers
	mv $(MOBILE_QUIC_IOS)/bindings/*.swift $(MOBILE_QUIC_IOS)/
	mv $(MOBILE_QUIC_IOS)/bindings/$(MOBILE_TRANSPORT_LIB)FFI.h $(MOBILE_QUIC_IOS)/headers/
	mv $(MOBILE_QUIC_IOS)/bindings/$(MOBILE_TRANSPORT_LIB)FFI.modulemap $(MOBILE_QUIC_IOS)/headers/module.modulemap
	rmdir $(MOBILE_QUIC_IOS)/bindings
	$(CARGO) build --release -p $(MOBILE_TRANSPORT) --lib $(foreach target,$(MOBILE_IOS_TARGETS),--target $(target))
	xcodebuild -create-xcframework \
		$(foreach target,$(MOBILE_IOS_TARGETS),-library $(MOBILE_TARGET_DIR)/$(target)/release/lib$(MOBILE_TRANSPORT_LIB).a -headers $(MOBILE_QUIC_IOS)/headers) \
		-output $(MOBILE_QUIC_IOS)/CaudraMobileTransport.xcframework

mobile-android: mobile-transport
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && APP_VARIANT=debug CAUDRA_GOOGLE_PUSH=$(MOBILE_GOOGLE_PUSH) $(BUN) x expo prebuild --platform android --no-install
	cd $(MOBILE_DIR)/android && CAUDRA_MOBILE_BUILD=$(MOBILE_BUILD) ANDROID_HOME=$(ANDROID_HOME) ./gradlew assembleDebug -PreactNativeArchitectures=$(MOBILE_ABIS)
	$(MAKE) mobile-apk-check mobile-google-push-apk-check mobile-quic-apk-check

mobile-android-test: mobile-transport-kotlin
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && APP_VARIANT=debug CAUDRA_GOOGLE_PUSH=$(MOBILE_GOOGLE_PUSH) $(BUN) x expo prebuild --platform android --no-install
	cd $(MOBILE_DIR)/android && ANDROID_HOME=$(ANDROID_HOME) ./gradlew :push:testDebugUnitTest :intents:testDebugUnitTest :quic:testDebugUnitTest :terminal-keys:testDebugUnitTest

mobile-android-dev: mobile-transport
	cd $(MOBILE_DIR) && $(BUN) install --frozen-lockfile && APP_VARIANT=dev CAUDRA_GOOGLE_PUSH=$(MOBILE_GOOGLE_PUSH) $(BUN) x expo prebuild --platform android --no-install
	cd $(MOBILE_DIR)/android && APP_VARIANT=dev CAUDRA_MOBILE_BUILD=$(MOBILE_BUILD) ANDROID_HOME=$(ANDROID_HOME) ./gradlew assembleRelease -PreactNativeArchitectures=$(MOBILE_ABIS)
	$(MAKE) mobile-apk-check mobile-google-push-apk-check mobile-quic-apk-check mobile-page-size-check mobile-release-permissions-check MOBILE_APK=$(MOBILE_DEV_APK)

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

mobile-google-push-apk-check:
	$(PYTHON) $(MOBILE_DIR)/scripts/check-google-push-apk.py "$(APKANALYZER)" "$(MOBILE_APK)" $(MOBILE_GOOGLE_PUSH)

mobile-quic-apk-check:
	$(PYTHON) $(MOBILE_DIR)/scripts/check-quic-apk.py "$(MOBILE_APK)" $(MOBILE_ABI_LIST)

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
