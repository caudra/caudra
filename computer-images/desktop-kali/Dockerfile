FROM kalilinux/kali-last-release
ARG REA_VERSION=7.2.0
LABEL ai.caudra.computer.vnc="5901" \
      ai.caudra.computer.a11y="/usr/local/bin/caudra-a11y" \
      ai.caudra.computer.user="kali" \
      ai.caudra.computer.title="Kali desktop" \
      ai.caudra.computer.windows="1" \
      ai.caudra.computer.memory="2048" \
      ai.caudra.computer.update-hosts="registry.npmjs.org"
COPY desktop-kali/mcp.toml /etc/skel/.config/caudra/mcp.toml
RUN chmod -R u=rwX,go=rX /etc/skel/.config && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    kali-linux-headless burpsuite wireshark zaproxy ghidra chromium zsh \
    massdns dnscat2 iodine busybox-static linux-exploit-suggester pacu \
    xfce4 xfce4-terminal xfce4-notifyd libnotify-bin dbus dbus-x11 dbus-daemon dbus-system-bus-common libglib2.0-bin \
    gsettings-desktop-schemas tigervnc-standalone-server tigervnc-tools \
    xdotool xclip xauth x11-xserver-utils xfonts-base mousepad procps \
    at-spi2-core python3-pyatspi python3-xlib gir1.2-atspi-2.0 libatk-adaptor libgail-common \
    fonts-noto-core fonts-noto-color-emoji ca-certificates curl sudo \
    kali-themes kali-menu xfce4-whiskermenu-plugin xfce4-genmon-plugin xfce4-cpugraph-plugin \
    nodejs npm \
    && rm -rf /var/lib/apt/lists/* \
    && truncate -s 0 /etc/machine-id \
    && useradd --create-home --uid 1000 --user-group --shell /usr/bin/zsh kali \
    && echo 'kali ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/kali && chmod 440 /etc/sudoers.d/kali \
    && rm -f /var/lib/dbus/machine-id && ln -s /etc/machine-id /var/lib/dbus/machine-id \
    && ln -sf /usr/bin/Xtigervnc /usr/local/bin/Xvnc \
    && update-alternatives --set x-terminal-emulator /usr/bin/xfce4-terminal.wrapper \
    && printf 'TerminalEmulator=xfce4-terminal\n' > /etc/xdg/xfce4/helpers.rc \
    && sed -i -e '/<value type="int" value="18"\/>/d' -e '/name="plugin-18" type="string" value="power-manager-plugin"/d' \
        /etc/xdg/xfce4/panel/default.xml \
    && ! grep -q power-manager /etc/xdg/xfce4/panel/default.xml \
    && chromium --version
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
RUN npm install --global --ignore-scripts --prefix /usr/local "rea-agents@$REA_VERSION" \
    && rm -rf /root/.npm \
    && setpriv --reuid=kali --regid=kali --clear-groups test -r /home/kali/.config/caudra/mcp.toml \
    && rea doctor --provider ghidra
COPY --chmod=755 upgrade.d/50-rea /etc/caudra/upgrade.d/
ENV DISPLAY=:1 XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus \
    GTK_MODULES=gail:atk-bridge NO_AT_BRIDGE=0 QT_ACCESSIBILITY=1 ACCESSIBILITY_ENABLED=1
COPY --chmod=755 desktop/start-desktop desktop/caudra-a11y /usr/local/bin/
EXPOSE 5901
CMD ["/usr/local/bin/start-desktop"]
