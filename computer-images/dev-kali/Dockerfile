FROM oven/bun:1.4.5 AS bun

FROM scratch AS gems
ADD --checksum=sha256:e97a826a12f6e7c5847e983e5826f277d61035317d352ec339b079537f2fa466 \
    https://rubygems.org/downloads/bindata-3.0.1.gem /
ADD --checksum=sha256:86e17d54bf3b89a234e9265946f591ee35bc2ca5b6357ab23ee7158d8c1c32d9 \
    https://rubygems.org/downloads/elftools-2.2.0.gem /
ADD --checksum=sha256:198b16f086f3acf52b48452d3c346f1654d9a265339c51c92c3347f5ee44177b \
    https://rubygems.org/downloads/one_gadget-2.1.1.gem /

FROM kalilinux/kali-last-release
LABEL ai.caudra.computer.user="kali" \
      ai.caudra.computer.title="Kali for security testing"
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    kali-linux-headless nuclei feroxbuster httpx-toolkit dnsx subfinder massdns chisel ligolo-ng \
    dnscat2 iodine tor ncat sshuttle rizin proxychains4 mitmproxy tmux screen busybox-static \
    impacket-scripts python3-pwntools peass linux-exploit-suggester pacu \
    $([ "$(dpkg --print-architecture)" != amd64 ] || echo pspy) \
    build-essential pkg-config git curl ca-certificates openssh-client less nano zsh \
    python3 python3-venv python3-pip nodejs npm golang-go rustc cargo yarnpkg \
    ripgrep jq unzip xz-utils procps sudo locales \
    && rm -rf /var/lib/apt/lists/* \
    && ln -s /usr/bin/yarnpkg /usr/local/bin/yarn && yarn --version \
    && truncate -s 0 /etc/machine-id \
    && useradd --create-home --uid 1000 --user-group --shell /usr/bin/zsh kali \
    && echo 'kali ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/kali && chmod 440 /etc/sudoers.d/kali \
    && mkdir -p /usr/share/doc/bun
RUN --mount=type=bind,source=kali/requirements.txt,target=/tmp/requirements.txt \
    apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    python3-venv python3-colorama python3-prompt-toolkit python3-pygments \
    python3-flask python3-click litecli python3-semver python3-tabulate python3-requests \
    python3-packaging python3-setuptools python3-pexpect \
    python3-pefile python3-yara python3-capstone python3-pycryptodome \
    && rm -rf /var/lib/apt/lists/* \
    && python3 -m venv --system-site-packages /opt/frida \
    && /opt/frida/bin/pip install --no-cache-dir --no-deps --require-hashes --only-binary :all: \
        -r /tmp/requirements.txt \
    && ln -s /opt/frida/bin/frida* /opt/frida/bin/objection /opt/frida/bin/vol /opt/frida/bin/volshell \
        /usr/local/bin/ \
    && frida --version && objection version && vol -h >/dev/null
RUN --mount=type=bind,from=gems,target=/tmp/gems \
    gem install --local --no-document /tmp/gems/bindata-3.0.1.gem /tmp/gems/elftools-2.2.0.gem \
        /tmp/gems/one_gadget-2.1.1.gem \
    && one_gadget --version
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
ADD --chmod=644 --checksum=sha256:362fe32c954ec829240bd7429c53d705eef08c6bfa45ffc2d02005f857cba4dd \
    https://raw.githubusercontent.com/oven-sh/bun/bun-v1.4.5/LICENSE.md /usr/share/doc/bun/LICENSE.md
RUN ln -s /usr/local/bin/bun /usr/local/bin/bunx
USER kali
WORKDIR /home/kali
CMD ["sleep", "infinity"]
