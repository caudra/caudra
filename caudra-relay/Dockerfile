# Build from the repository root: docker build -f caudra-relay/Dockerfile .
ARG BUILDER=rust:1.100.1-trixie
FROM ${BUILDER} AS builder

RUN apt-get update \
    && apt-get install --yes --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
COPY . .
RUN cargo build --locked --release --package caudra-relay \
    && mkdir -p /out \
    && strip -o /out/caudra-relay target/release/caudra-relay

FROM scratch AS relay-binary
COPY --from=builder /out/caudra-relay /caudra-relay

FROM debian:13.7-slim AS runtime

RUN apt-get update --error-on=any \
    && apt-get upgrade --yes --no-install-recommends \
    && apt-get install --yes --no-install-recommends ca-certificates libgcc-s1 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 relay \
    && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /nonexistent \
      --shell /usr/sbin/nologin relay

COPY --from=relay-binary --chmod=0755 /caudra-relay /usr/local/bin/caudra-relay

USER 10001:10001
EXPOSE 443
EXPOSE 443/udp
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/caudra-relay"]
