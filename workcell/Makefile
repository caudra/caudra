SHELL := /bin/bash
.DEFAULT_GOAL := ci

CARGO ?= cargo
DOCKER ?= docker
PYTHON ?= python3
REPO_ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/..)
include $(dir $(lastword $(MAKEFILE_LIST)))../scripts/cargo-cache.mk
# Cargo already resolves the root workspace's target from here. Exporting this would add an
# absolute CARGO_* variable to every rustc environment, which sccache hashes, so Workcell builds
# could never reuse the root Makefile's cache entries. An inherited override is still exported.
CARGO_TARGET_DIR ?= $(REPO_ROOT)/target
IMAGE ?= workcell-mcp
TAG ?= local
ROOT ?=
PORT ?= 3001
ARGS ?=
JS_GUEST_ROOT ?= $(CARGO_TARGET_DIR)/js-guest
export WORKCELL_JS_GUEST_WASM ?= $(JS_GUEST_ROOT)/js-guest.wasm
export WORKCELL_TYPESCRIPT_JS_GZ ?= $(JS_GUEST_ROOT)/typescript.js.gz
SYNTAX_GUEST_ROOT ?= $(CARGO_TARGET_DIR)/syntax-guest
export WORKCELL_SYNTAX_GUEST_WASM ?= $(SYNTAX_GUEST_ROOT)/syntax-guest.wasm

.PHONY: help js-guest syntax-guest fmt fmt-check check check-native clippy test build release release-fast ci install run run-web clean docker-build docker-smoke docker-run

# Cargo wants one comma-separated `--features` value; Make can only build that from a word list.
comma := ,
empty :=
space := $(empty) $(empty)
# Tool groups exposed by the `workcell` embedding facade, each gating one optional dependency.
NATIVE_GROUPS := files web shell code source-code-graph environment scm snapshots snapshot-store
NATIVE_FEATURES := $(subst $(space),$(comma),$(NATIVE_GROUPS))
# Tool crates whose default features (`index`, `git`) are optional, so each must build without them.
OPTIONAL_FEATURE_CRATES := workcell-mcp-files workcell-mcp-source-code-graph workcell-source-code-graph

help:
	@printf '%s\n' \
		'Workcell MCP targets:' \
		'  make js-guest      Build the QuickJS guest wasm that workcell-js-runtime embeds' \
		'  make syntax-guest  Build the tree-sitter guest wasm that workcell-syntax-runtime embeds' \
		'  make fmt           Format the Rust workspace' \
		'  make fmt-check     Verify formatting without changing files' \
		'  make check         Type-check all Workcell targets' \
		'  make check-native  Type-check every facade group, with no MCP SDK linked' \
		'  make clippy        Run Clippy with warnings denied' \
		'  make test          Run all Workcell tests with the root lockfile' \
		'  make build         Build the debug server with the root lockfile' \
		'  make release       Build the optimized binary with the lockfile' \
		'  make release-fast  Build an optimized binary without LTO for local iteration' \
		'  make ci            Run the complete local CI verification' \
		'  make install       Install workcell-mcp from this checkout' \
		'  make run ROOT=...  Run all tool groups over stdio' \
		'  make run-web       Run only web tools over stdio' \
		'  make docker-build  Build IMAGE:TAG (defaults to workcell-mcp:local)' \
		'  make docker-smoke  Verify the built container starts' \
		'  make docker-run ROOT=... WORKCELL_MCP_HTTP_TOKEN=...  Run hardened HTTP' \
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

# The MCP adapters live in workcell-mcp, so no tool crate, and so no native host, links `rmcp`. The
# facade checks cover each group's feature gates, and the per-crate checks keep the optional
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
		--features "$(NATIVE_FEATURES)" --edges normal --prefix none) || exit 1; \
	if printf '%s\n' "$$tree" | grep -q '^rmcp '; then \
		printf '%s\n' 'the native facade reaches rmcp; MCP code belongs in workcell-mcp'; \
		exit 2; \
	fi
	@tree=$$($(CARGO) tree --locked --package workcell --no-default-features \
		--features files --prefix none) || exit 1; \
	if printf '%s\n' "$$tree" | grep -q '^mlua '; then \
		printf '%s\n' 'the native index facade reaches a Lua interpreter'; \
		exit 2; \
	fi
	@test ! -e crates/mcp-files/src/index/lua.rs \
		&& test ! -e crates/mcp-files/src/index/lua/indexer.lua \
		|| { printf '%s\n' 'the native index contains bundled Lua implementation assets'; exit 2; }
	@printf '%s\n' 'every facade group builds without rmcp, and every optional default feature is optional'

clippy: js-guest syntax-guest
	$(CARGO) clippy --package 'workcell*' --all-targets --locked -- -D warnings

test: js-guest syntax-guest
	$(CARGO) test --package 'workcell*' --locked

build: js-guest syntax-guest
	$(CARGO) build --package workcell-mcp --locked

release: js-guest syntax-guest
	$(CARGO) build --release --locked --package workcell-mcp

release-fast: js-guest syntax-guest
	$(CARGO) build --profile release-fast --locked --package workcell-mcp

ci: fmt-check check check-native clippy test release

install: js-guest syntax-guest
	$(CARGO) install --path . --locked

run: js-guest syntax-guest
	@test -n "$(ROOT)" || { printf '%s\n' 'ROOT is required, for example: make run ROOT=/absolute/workspace'; exit 2; }
	$(CARGO) run --locked --package workcell-mcp -- $(ARGS) "$(ROOT)"

run-web: js-guest syntax-guest
	$(CARGO) run --locked --package workcell-mcp -- --tool-group web $(ARGS)

clean:
	$(CARGO) clean

docker-build:
	$(DOCKER) build --file "$(REPO_ROOT)/workcell/Dockerfile" --tag "$(IMAGE):$(TAG)" "$(REPO_ROOT)"

docker-smoke: docker-build
	$(DOCKER) run --rm "$(IMAGE):$(TAG)" --version
	@printf '%s\n' 'executing code through the packaged MCP server'
	@output=$$(printf '%s\n' \
		'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"container-smoke","version":"1"}}}' \
		'{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}' \
		'{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"code","arguments":{"code":"return 1 + 2 + 3 + 4"}}}' \
		| $(DOCKER) run --rm --interactive "$(IMAGE):$(TAG)" --tool-group code); \
	printf '%s\n' "$$output" | grep -q '"outcome":"completed".*"result":10' \
		|| { printf '%s\n' 'packaged code execution failed'; exit 2; }
	@printf '%s\n' 'discovering and executing index through the packaged MCP server'
	@output=$$(printf '%s\n' \
		'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"container-smoke","version":"1"}}}' \
		'{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}' \
		'{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
		'{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"file_index","arguments":{"path":"LICENSE.md"}}}' \
		| $(DOCKER) run --rm --interactive "$(IMAGE):$(TAG)" --tool-group files \
			/usr/share/doc/workcell-mcp); \
	printf '%s\n' "$$output" | grep -q '"name":"file_index"' \
		|| { printf '%s\n' 'packaged index catalog is incomplete'; exit 2; }; \
	printf '%s\n' "$$output" | grep -q '"kind":"file".*"language":"markdown"' \
		|| { printf '%s\n' 'packaged index execution failed'; exit 2; }
	@printf '%s\n' 'ranking a tree through the packaged MCP server'
	@output=$$(printf '%s\n' \
		'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"container-smoke","version":"1"}}}' \
		'{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}' \
		'{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
		'{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"source_code_context","arguments":{"task":"workcell"}}}' \
		| $(DOCKER) run --rm --interactive "$(IMAGE):$(TAG)" --tool-group source_code \
			/usr/share/doc/workcell-mcp); \
	printf '%s\n' "$$output" | grep -q '"name":"source_code_refs"' \
		|| { printf '%s\n' 'packaged source-code catalog is incomplete'; exit 2; }; \
	printf '%s\n' "$$output" | grep -q '"graph":' \
		|| { printf '%s\n' 'packaged source-code execution failed'; exit 2; }

docker-run:
	@test -n "$(ROOT)" || { printf '%s\n' 'ROOT is required, for example: make docker-run ROOT=/absolute/workspace'; exit 2; }
	@test -n "$(WORKCELL_MCP_HTTP_TOKEN)" || { printf '%s\n' 'WORKCELL_MCP_HTTP_TOKEN is required'; exit 2; }
	$(DOCKER) run --rm \
		--read-only \
		--cap-drop ALL \
		--security-opt no-new-privileges \
		--pids-limit 128 \
		--tmpfs /tmp:rw,noexec,nosuid,size=16777216 \
		--mount "type=bind,src=$(abspath $(ROOT)),dst=/workspace" \
		--publish "127.0.0.1:$(PORT):3001" \
		--env WORKCELL_MCP_HTTP_TOKEN \
		"$(IMAGE):$(TAG)" \
		--transport http \
		--http-bind container \
		--allow-write \
		$(ARGS) \
		/workspace
