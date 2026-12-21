FROM ubuntu:24.04
LABEL ai.caudra.computer.vnc="5901" \
      ai.caudra.computer.a11y="/usr/local/bin/caudra-a11y" \
      ai.caudra.computer.user="ubuntu" \
      ai.caudra.computer.title="Ubuntu desktop" \
      ai.caudra.computer.windows="1" \
      ai.caudra.computer.memory="2048"
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    xfce4 xfce4-terminal xfce4-notifyd libnotify-bin dbus dbus-x11 dbus-daemon dbus-system-bus-common libglib2.0-bin \
    gsettings-desktop-schemas tigervnc-standalone-server tigervnc-tools \
    xdotool xclip xauth x11-xserver-utils xfonts-base mousepad procps \
    at-spi2-core python3-pyatspi python3-xlib gir1.2-atspi-2.0 libatk-adaptor libgail-common \
    fonts-noto-core fonts-noto-color-emoji ca-certificates curl sudo debian-archive-keyring \
    && rm -rf /var/lib/apt/lists/* \
    && truncate -s 0 /etc/machine-id \
    && echo 'ubuntu ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ubuntu && chmod 440 /etc/sudoers.d/ubuntu \
    && rm -f /var/lib/dbus/machine-id && ln -s /etc/machine-id /var/lib/dbus/machine-id \
    && ln -sf /usr/bin/Xtigervnc /usr/local/bin/Xvnc \
    && update-alternatives --set x-terminal-emulator /usr/bin/xfce4-terminal.wrapper \
    && printf 'TerminalEmulator=xfce4-terminal\n' > /etc/xdg/xfce4/helpers.rc
# Ubuntu ships Chromium only as a snap, so it comes from Debian, pinned below Ubuntu's own packages.
RUN printf 'deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] http://deb.debian.org/%s main\n' \
        'debian bookworm' 'debian-security bookworm-security' >/etc/apt/sources.list.d/debian.list \
    && printf 'Package: *\nPin: origin deb.debian.org\nPin-Priority: 100\n' >/etc/apt/preferences.d/debian \
    && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends chromium \
    && rm -rf /var/lib/apt/lists/* \
    && chromium --version
ENV DISPLAY=:1 XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus \
    GTK_MODULES=gail:atk-bridge NO_AT_BRIDGE=0 QT_ACCESSIBILITY=1 ACCESSIBILITY_ENABLED=1
COPY --chmod=755 desktop/start-desktop desktop/caudra-a11y /usr/local/bin/
EXPOSE 5901
CMD ["/usr/local/bin/start-desktop"]
