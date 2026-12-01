# Moth — working conventions

- **Clean-room.** Study existing mods for understanding only. Never vendor,
  paste, or transcribe third-party source (Sunbird is EUPL; Astral ships no
  licence). Mechanisms and binary facts are fine; their code is not.
- **Never commit** Discord account data, decrypted binaries, IPAs, or `.dylib`
  build outputs. See `.gitignore`.
- Run `cargo fmt`, `cargo clippy --all-targets`, and `cargo test` before
  committing. Keep the host build (and CI) green without any Discord binaries.
- The against-real-binaries validation is `#[ignore]` and env-driven; it must
  never require files that can't be in the repo.
- Plugins are TypeScript only; new capabilities go into `moth-api`, never into
  native per-plugin code.
- Locate code by signature, not absolute offset. Per-build offset tables are a
  stopgap and must verify bytes before writing.
- Keep one jailbreak-free path: prefer in-memory patching + pointer swaps over
  anything that needs a jailbreak.
