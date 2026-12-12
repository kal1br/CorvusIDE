---
name: Build to Desktop
description: Build the Windows release exe of CorvusIDE and copy it to the Windows desktop
---

# Build to Desktop

Build CorvusIDE for Windows and put a ready-to-run exe on the Windows desktop.

Use this skill after code changes in this repository, or whenever the user asks to
build, run, test, or "залить на рабочий стол" the app.

## Workflow

1. Format and sanity-check the code:
   ```bash
   cargo fmt --all
   cargo check -p corvus-ide
   ```
   Run `cargo test -p corvus-ide` too when logic changed.

2. Run the deploy script from the repository root:
   ```bash
   bash .opencode/skills/build-to-desktop/scripts/deploy.sh
   ```
   It builds a Windows release (`x86_64-pc-windows-msvc`) and copies
   `target/x86_64-pc-windows-msvc/release/corvus-ide.exe` to the Windows desktop as
   `CorvusIDE.exe`.

3. Report the destination, file size and build result to the user. If copying fails
   because `CorvusIDE.exe` is running on Windows, ask the user to close it and rerun.

## Details

- The build uses `cargo xwin` because the source lives in WSL. A release build of
  `gpui-pre-d3d11` embeds precompiled HLSL shaders, so `GPUI_SHADERS_DIR` must point at a
  directory containing the `.cso` files (`quad_vs.cso`, `quad_ps.cso`, ...).
- The script finds that directory automatically, in order:
  1. `$GPUI_SHADERS_DIR`;
  2. `/mnt/c/Users/<user>/AppData/Local/Temp/ide-shaders/out`;
  3. any previous `target/x86_64-pc-windows-msvc/**/gpui-pre-d3d11/*/out`.
- If none exists, do one native Windows release build of `gpui-pre-d3d11` (or set
  `GPUI_SHADERS_DIR`) and rerun the script. Do not fall back to a Linux binary: it cannot
  run on the Windows desktop.
- Override the destination with `CORVUS_DESKTOP_DIR=/path/to/Desktop` and the Windows
  username with `WIN_USER=<name>` when the defaults do not fit.
