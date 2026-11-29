# The QuickJS and tree-sitter guests are separate stages so that editing server sources does not
# rebuild them. Each resolves from its own lockfile, and the QuickJS stage also fetches the pinned
# TypeScript compiler.
#
# Build from the repository root: docker build -f workcell/Dockerfile .
FROM rust:1.100.0-trixie AS toolchain

RUN apt-get update \
    && apt-get upgrade --yes --no-install-recommends \
    && rm -rf /var/lib/apt/lists/*

FROM toolchain AS guest-toolchain

RUN apt-get update \
    && apt-get install --yes --no-install-recommends clang llvm python3 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY rust-toolchain.toml ./
RUN rustup target add wasm32-unknown-unknown
COPY scripts/wasm_guest_build.py scripts/wasm_guest_build.py

FROM guest-toolchain AS guest

COPY scripts/build-js-guest.py scripts/build-js-guest.py
COPY workcell/crates/js-guest workcell/crates/js-guest
RUN python3 scripts/build-js-guest.py --root /out --target-dir /build/target/js-guest-build

FROM guest-toolchain AS syntax-guest

COPY scripts/build-syntax-guest.py scripts/build-syntax-guest.py
COPY workcell/crates/syntax-guest workcell/crates/syntax-guest
COPY workcell/crates/syntax-runtime/src/abi.rs workcell/crates/syntax-runtime/src/abi.rs
RUN python3 scripts/build-syntax-guest.py --root /out --target-dir /build/target/syntax-guest-build

FROM toolchain AS builder

RUN apt-get update \
    && apt-get install --yes --no-install-recommends cmake python3 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
COPY . .
COPY --from=guest /usr/local/cargo/registry /usr/local/cargo/registry
COPY --from=syntax-guest /usr/local/cargo/registry /usr/local/cargo/registry
COPY --from=guest /out/js-guest.wasm /out/typescript.js.gz /js-guest/
COPY --from=syntax-guest /out/syntax-guest.wasm /syntax-guest/
ENV WORKCELL_JS_GUEST_WASM=/js-guest/js-guest.wasm \
    WORKCELL_SYNTAX_GUEST_WASM=/syntax-guest/syntax-guest.wasm \
    WORKCELL_TYPESCRIPT_JS_GZ=/js-guest/typescript.js.gz

# Built as a single package rather than `--workspace`, because the workspace build is only used
# for verification. Symbols are kept in the build for the diagnostics stage and stripped from the
# copy the runtime ships.
RUN cargo fetch --locked \
    && cargo fetch --locked --manifest-path workcell/crates/js-guest/Cargo.toml \
    && cargo fetch --locked --manifest-path workcell/crates/syntax-guest/Cargo.toml \
    && CARGO_PROFILE_RELEASE_STRIP=none cargo build --locked --release --package workcell-mcp \
    && mkdir -p /out/bin \
    && strip -o /out/bin/workcell-mcp target/release/workcell-mcp \
    && python3 scripts/build-attribution.py \
      --manifest-path Cargo.toml --package workcell-mcp \
      --target "$(rustc -vV | sed -n 's/^host: //p')" \
      --output-dir /out/licenses \
    && test -s /out/licenses/manifest.json

# The unstripped executable for symbolizing a crash, exported rather than run:
# `docker build -f workcell/Dockerfile --target diagnostics --output <directory> .`
FROM scratch AS diagnostics

COPY --from=builder /build/target/release/workcell-mcp /workcell-mcp
COPY --from=builder /out/licenses /licenses

FROM debian:13.7-slim AS runtime

RUN apt-get update \
    && apt-get upgrade --yes --no-install-recommends \
    && apt-get install --yes --no-install-recommends bash ca-certificates libgcc-s1 tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 workcell \
    && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /nonexistent \
      --shell /usr/sbin/nologin workcell

COPY --from=builder /out/bin/workcell-mcp /usr/local/bin/workcell-mcp
COPY --from=builder /out/licenses /usr/share/licenses/workcell-mcp
COPY workcell/LICENSE.md workcell/THIRD_PARTY.md THIRD_PARTY_LICENSES/RTK.txt THIRD_PARTY_LICENSES/TypeScript.txt THIRD_PARTY_LICENSES/TypeScriptThirdPartyNotices.txt /usr/share/doc/workcell-mcp/
COPY workcell/crates/output-filter/NOTICE /usr/share/doc/workcell-mcp/RTK-NOTICE

USER 10001:10001
EXPOSE 3001
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/workcell-mcp"]
CMD []
