# CorvusIDE — agent notes

## Build and deploy after edits

After any code change in this repository, build the Windows release and copy it to the
user's Windows desktop. Use the `build-to-desktop` skill, or run its script directly:

```bash
cargo fmt --all
cargo check -p corvus-ide
bash .opencode/skills/build-to-desktop/scripts/deploy.sh
```

- Run `cargo test -p corvus-ide` too when logic changed.
- The script builds `x86_64-pc-windows-msvc` in release mode with `cargo xwin` and copies
  the result to the Windows desktop as `CorvusIDE.exe`.
- Do this automatically after edits unless the user says not to. Docs-only or formatting-only
  changes may skip the deploy.
- Finish the reply with the result: build status and the destination path. If the copy fails
  because the app is running on Windows, ask the user to close it and retry.

See `.opencode/skills/build-to-desktop/SKILL.md` for details and environment overrides.
