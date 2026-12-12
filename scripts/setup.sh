#!/usr/bin/env bash
# One-time setup for building the ide spike on Debian/Ubuntu/WSL2.
set -euo pipefail

need() { command -v "$1" >/dev/null 2>&1; }

echo "==> System packages (needs sudo)"
if ! need cc || ! need pkg-config; then
  sudo apt-get update
  sudo apt-get install -y \
    build-essential cmake pkg-config clang perl \
    libfontconfig-dev libfreetype-dev \
    libxkbcommon-dev libxkbcommon-x11-dev \
    libwayland-dev wayland-protocols libgbm-dev \
    libx11-xcb-dev libxcb1-dev libxcb-randr0-dev libxcb-shape0-dev \
    libxcb-xfixes0-dev libxcb-icccm4-dev libxcb-keysyms1-dev libxcb-xkb-dev \
    libvulkan-dev mesa-vulkan-drivers libegl1-mesa-dev \
    libssl-dev libzstd-dev libgit2-dev \
    libasound2-dev libpulse-dev libsqlite3-dev
else
  echo "    C toolchain already present, skipping apt."
fi

echo "==> Rust toolchain"
if ! need cargo; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain stable
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
else
  echo "    cargo already installed: $(cargo --version)"
fi

echo "==> Language servers (optional, for the spike matrix)"
if ! need gopls && need go; then
  echo "    installing gopls ..."
  go install golang.org/x/tools/gopls@latest || true
fi
if ! need phpactor && need composer; then
  echo "    installing phpactor ..."
  composer global require phpactor/phpactor || true
fi

echo
echo "==> Done. Next:"
echo "    cargo test -p corvus-core"
echo "    bash scripts/run.sh"
echo
echo "    WSLg check:  echo \$DISPLAY \$WAYLAND_DISPLAY"
