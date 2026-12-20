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
    fonts-noto-core fonts-noto-color-emoji ca-certificates curl unzip sudo \
    libasound2t64 libgbm1 libnss3 libgtk-3-0t64 libxss1 libxshmfence1 libvulkan1 \
    && rm -rf /var/lib/apt/lists/* \
    && truncate -s 0 /etc/machine-id \
    && echo 'ubuntu ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ubuntu && chmod 440 /etc/sudoers.d/ubuntu \
    && rm -f /var/lib/dbus/machine-id && ln -s /etc/machine-id /var/lib/dbus/machine-id \
    && ln -sf /usr/bin/Xtigervnc /usr/local/bin/Xvnc \
    && update-alternatives --set x-terminal-emulator /usr/bin/xfce4-terminal.wrapper \
    && printf 'TerminalEmulator=xfce4-terminal\n' > /etc/xdg/xfce4/helpers.rc
ARG CHROME_VERSION=159.0.8154.59
RUN curl --retry 3 -fsSL "https://storage.googleapis.com/chrome-for-testing-public/$CHROME_VERSION/linux64/chrome-linux64.zip" -o /tmp/chrome.zip \
    && unzip -q /tmp/chrome.zip -d /opt && rm /tmp/chrome.zip \
    && chmod 4755 /opt/chrome-linux64/chrome_sandbox \
    && ln -s /opt/chrome-linux64/chrome /usr/local/bin/chromium && chromium --version
ENV DISPLAY=:1 XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus \
    GTK_MODULES=gail:atk-bridge NO_AT_BRIDGE=0 QT_ACCESSIBILITY=1 ACCESSIBILITY_ENABLED=1
COPY --chmod=755 start-desktop caudra-a11y /usr/local/bin/
EXPOSE 5901
CMD ["/usr/local/bin/start-desktop"]
