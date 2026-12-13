#!/usr/bin/env bash
# Build CorvusIDE for Windows and copy the release exe to the Windows desktop.
#
# Usage:
#   bash .opencode/skills/build-to-desktop/scripts/deploy.sh
#
# Environment overrides:
#   GPUI_SHADERS_DIR     directory with precompiled gpui-pre-d3d11 .cso shaders
#   CORVUS_DESKTOP_DIR   destination directory (default: the Windows desktop)
#   WIN_USER             Windows username for the default desktop lookup
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
cd "$ROOT_DIR"

# llvm-rc embeds the app icon and llvm-ar archives tree-sitter grammars. Some
# distros install them without an unversioned symlink, so add the newest LLVM
# bin directory to PATH when needed.
for tool in llvm-rc llvm-ar; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        candidate="$(ls /usr/lib/llvm-*/bin/"$tool" 2>/dev/null | sort -V | tail -n 1)"
        if [[ -n "$candidate" ]]; then
            export PATH="$(dirname "$candidate"):$PATH"
        fi
    fi
done

TARGET="x86_64-pc-windows-msvc"
PROFILE="release"
EXE="target/$TARGET/$PROFILE/corvus-ide.exe"

# Cross-compiling the release D3D11 renderer from Linux needs the .cso files
# produced by a Windows build of gpui-pre-d3d11.
find_shader_dir() {
    if [[ -n "${GPUI_SHADERS_DIR:-}" && -f "$GPUI_SHADERS_DIR/quad_vs.cso" ]]; then
        printf '%s\n' "$GPUI_SHADERS_DIR"
        return 0
    fi

    local candidate
    for candidate in \
        "/mnt/c/Users/${WIN_USER:-$USER}/AppData/Local/Temp/ide-shaders/out" \
        "$HOME/AppData/Local/Temp/ide-shaders/out"; do
        if [[ -f "$candidate/quad_vs.cso" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done

    candidate="$(
        find "target/$TARGET" -path '*/build/gpui-pre-d3d11/*/out/quad_vs.cso' \
            -printf '%h\n' 2>/dev/null | sort | tail -n 1
    )"
    if [[ -n "$candidate" ]]; then
        printf '%s\n' "$candidate"
        return 0
    fi

    return 1
}

if ! shader_dir="$(find_shader_dir)"; then
    echo "error: precompiled D3D11 shaders (.cso) not found" >&2
    echo "Set GPUI_SHADERS_DIR to a directory containing quad_vs.cso, or run one" >&2
    echo "native Windows release build of gpui-pre-d3d11 first." >&2
    exit 1
fi
export GPUI_SHADERS_DIR="$shader_dir"
echo "==> shaders: $shader_dir"

echo "==> building CorvusIDE ($PROFILE, $TARGET)"
python3 scripts/portable/pack.py
export CORVUS_TOOLS_MANIFEST="$ROOT_DIR/target/portable/manifest.json"
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-feature=+crt-static"
cargo xwin build -p corvus-ide --release --target "$TARGET"
python3 scripts/portable/pack.py "$ROOT_DIR/$EXE"
EXE=target/portable/CorvusIDE.exe

# The desktop belongs to Windows; resolve it through WSL. An explicit override
# wins, then the conventional WSL path, then %USERPROFILE% via cmd.exe.
desktop="${CORVUS_DESKTOP_DIR:-}"
if [[ -z "$desktop" ]]; then
    win_user="${WIN_USER:-$USER}"
    if [[ -d "/mnt/c/Users/$win_user/Desktop" ]]; then
        desktop="/mnt/c/Users/$win_user/Desktop"
    fi
fi
if [[ -z "$desktop" ]] && command -v cmd.exe >/dev/null 2>&1; then
    userprofile="$(cmd.exe /c 'echo %USERPROFILE%' 2>/dev/null | tr -d '\r\n')"
    if [[ -n "$userprofile" ]] && command -v wslpath >/dev/null 2>&1; then
        desktop="$(wslpath "$userprofile")/Desktop"
    fi
fi
if [[ -z "$desktop" || ! -d "$desktop" ]]; then
    echo "error: Windows desktop not found; set CORVUS_DESKTOP_DIR" >&2
    exit 1
fi

destination="$desktop/CorvusIDE.exe"
echo "==> copying to $destination"
if ! cp -f "$EXE" "$destination"; then
    echo "error: cannot overwrite $destination" >&2
    echo "Close CorvusIDE on Windows if it is running, then retry." >&2
    exit 1
fi

ls -lh "$destination"
echo "==> done"
