SHELL := /bin/bash
.DEFAULT_GOAL := ci

CARGO ?= cargo
PYTHON ?= python3
REPO_ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/..)
include $(dir $(lastword $(MAKEFILE_LIST)))../scripts/cargo-cache.mk
# Cargo already resolves the root workspace's target from here. Exporting this would add an
# absolute CARGO_* variable to every rustc environment, which sccache hashes, so Workcell builds
# could never reuse the root Makefile's cache entries. An inherited override is still exported.
CARGO_TARGET_DIR ?= $(REPO_ROOT)/target
JS_GUEST_ROOT ?= $(CARGO_TARGET_DIR)/js-guest
export WORKCELL_JS_GUEST_WASM ?= $(JS_GUEST_ROOT)/js-guest.wasm
export WORKCELL_TYPESCRIPT_JS_GZ ?= $(JS_GUEST_ROOT)/typescript.js.gz
SYNTAX_GUEST_ROOT ?= $(CARGO_TARGET_DIR)/syntax-guest
export WORKCELL_SYNTAX_GUEST_WASM ?= $(SYNTAX_GUEST_ROOT)/syntax-guest.wasm

.PHONY: help js-guest syntax-guest fmt fmt-check check check-native clippy test ci clean

# Cargo wants one comma-separated `--features` value; Make can only build that from a word list.
comma := ,
empty :=
space := $(empty) $(empty)
# Tool groups exposed by the `workcell` embedding facade, each gating one optional dependency.
NATIVE_GROUPS := files web shell source-code-graph environment host-contract snapshots
NATIVE_FEATURES := $(subst $(space),$(comma),$(NATIVE_GROUPS))
# Tool crates whose default features (`index`, `git`) are optional, so each must build without them.
OPTIONAL_FEATURE_CRATES := workcell-mcp-files workcell-mcp-source-code-graph workcell-source-code-graph

help:
	@printf '%s\n' \
		'Workcell library targets:' \
		'  make js-guest      Build the QuickJS guest wasm that workcell-js-runtime embeds' \
		'  make syntax-guest  Build the tree-sitter guest wasm that workcell-syntax-runtime embeds' \
		'  make fmt           Format the Rust workspace' \
		'  make fmt-check     Verify formatting without changing files' \
		'  make check         Type-check all Workcell targets' \
		'  make check-native  Type-check every facade group and optional default feature' \
		'  make clippy        Run Clippy with warnings denied' \
		'  make test          Run all Workcell tests with the root lockfile' \
		'  make ci            Run the complete local CI verification' \
		'  make clean         Remove Cargo build artifacts'

# workcell-js-runtime embeds the guest and TypeScript at compile time through
# WORKCELL_JS_GUEST_WASM and WORKCELL_TYPESCRIPT_JS_GZ.
js-guest:
	$(PYTHON) "$(REPO_ROOT)/scripts/build-js-guest.py" \
		--root "$(JS_GUEST_ROOT)" --target-dir "$(CARGO_TARGET_DIR)/js-guest-build"

# workcell-syntax-runtime embeds the tree-sitter guest through WORKCELL_SYNTAX_GUEST_WASM.
syntax-guest:
	$(PYTHON) "$(REPO_ROOT)/scripts/build-syntax-guest.py" \
		--root "$(SYNTAX_GUEST_ROOT)" --target-dir "$(CARGO_TARGET_DIR)/syntax-guest-build"

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all --check

check: js-guest syntax-guest
	$(CARGO) check --package 'workcell*' --all-targets --locked

# The facade checks cover each group's feature gates, and the per-crate checks keep the optional
# default features optional.
check-native: js-guest syntax-guest
	@for group in $(NATIVE_GROUPS); do \
		printf '%s\n' "checking facade group: $$group"; \
		$(CARGO) check --locked --package workcell --no-default-features --features "$$group" || exit 1; \
	done
	$(CARGO) check --locked --package workcell --no-default-features \
		--features "$(NATIVE_FEATURES)"
	@for crate in $(OPTIONAL_FEATURE_CRATES); do \
		printf '%s\n' "checking crate without default features: $$crate"; \
		$(CARGO) check --locked --package "$$crate" --no-default-features || exit 1; \
	done
	$(CARGO) clippy --locked --package workcell --no-default-features \
		--features "$(NATIVE_FEATURES)" -- -D warnings
	@tree=$$($(CARGO) tree --locked --package workcell --no-default-features \
		--features files --prefix none) || exit 1; \
	if printf '%s\n' "$$tree" | grep -q '^mlua '; then \
		printf '%s\n' 'the native index facade reaches a Lua interpreter'; \
		exit 2; \
	fi
	@test ! -e crates/mcp-files/src/index/lua.rs \
		&& test ! -e crates/mcp-files/src/index/lua/indexer.lua \
		|| { printf '%s\n' 'the native index contains bundled Lua implementation assets'; exit 2; }
	@printf '%s\n' 'every facade group builds, and every optional default feature is optional'

clippy: js-guest syntax-guest
	$(CARGO) clippy --package 'workcell*' --all-targets --locked -- -D warnings

test: js-guest syntax-guest
	$(CARGO) test --package 'workcell*' --locked

ci: fmt-check check check-native clippy test

clean:
	$(CARGO) clean
