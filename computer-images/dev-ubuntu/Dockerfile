FROM oven/bun:1.4.5 AS bun

FROM ubuntu:24.04
LABEL ai.caudra.computer.user="ubuntu" \
      ai.caudra.computer.title="Ubuntu for development"
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential pkg-config git curl ca-certificates openssh-client less nano vim-tiny \
    python3 python3-venv python3-pip nodejs npm ripgrep jq unzip xz-utils procps sudo locales \
    && rm -rf /var/lib/apt/lists/* \
    && truncate -s 0 /etc/machine-id \
    && echo 'ubuntu ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ubuntu && chmod 440 /etc/sudoers.d/ubuntu \
    && mkdir -p /usr/share/doc/bun
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
ADD --chmod=644 --checksum=sha256:362fe32c954ec829240bd7429c53d705eef08c6bfa45ffc2d02005f857cba4dd \
    https://raw.githubusercontent.com/oven-sh/bun/bun-v1.4.5/LICENSE.md /usr/share/doc/bun/LICENSE.md
RUN ln -s /usr/local/bin/bun /usr/local/bin/bunx
USER ubuntu
WORKDIR /home/ubuntu
CMD ["sleep", "infinity"]
