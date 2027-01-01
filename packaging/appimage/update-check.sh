#!/usr/bin/env bash
# packaging/update_check.py on a clean Ubuntu 24.04 with a virtual screen. Run it as root in ubuntu:24.04:
#   docker run --rm -v "$PWD/files:/files:ro" -v "$PWD:/src:ro" ubuntu:24.04 \
#     /src/packaging/appimage/update-check.sh /files --version 0.1.86 --channel linux-x86_64
set -euo pipefail
here=$(dirname "$(realpath "$0")")
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends python3 ca-certificates procps \
  squashfs-tools xvfb xauth dbus libxtst6 libgl1 libegl1 libgl1-mesa-dri libglx-mesa0 libx11-6 libx11-xcb1 \
  libxcb1 libfontconfig1 libfreetype6 libasound2t64 libexpat1 libgbm1 libwayland-client0 libxcb-dri3-0 \
  fonts-dejavu-core >/dev/null
# The window has no window manager and keeps its own size, so the screen is larger than it.
# No exec: xvfb-run hangs as the first process of a container.
xvfb-run -a -s "-screen 0 1280x1660x24" \
  dbus-run-session --config-file="$here/../../tools/dbus/session.conf" -- \
  python3 "$here/../update_check.py" "$@" --throwaway
