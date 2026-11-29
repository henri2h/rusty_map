# rusty_map

Offline-first map app for France (Rust, freya UI, own vector map renderer), desktop + Android.
`src/` app (pages/, components/), `crates/map_component/` map rendering and input,
`AndroidApp/` Gradle wrapper + `MainActivity.kt`, `tools/tiles/` tile build (server side).

## Build and check
- `cargo build --features touch-preview` — desktop app sized as on a phone. Use the repo's
  `target/`.
- `cd AndroidApp && just check` — Android type-check; `just build` makes the APK.
- A fresh target dir (worktree, `CARGO_TARGET_DIR`) can't download Skia from the sandbox: set
  `SKIA_BINARIES_URL="file://$HOME/.cache/skia-binaries/skia-binaries-{key}.tar.gz"`.
- `.cargo/config.toml` (untracked) patches freya to `../freya` (relative): in a worktree,
  copy it with an absolute path or the build fetches freya from git.
- See a UI change: the `screenshot` skill (`.claude/skills/screenshot/app.sh`).

## Rules
- Don't add tests; verify by building and running the app. Existing tests stay.
- Never install/launch/tap on the phone; read-only `adb screencap` only when asked.
- Several Claude sessions edit this tree at once: before editing, check recent mtimes and
  `ListAgents`; edit only your own regions; never revert others' work, never `cargo fmt` whole
  files, never commit unless the user asks, never commit `Cargo.lock` or `.cargo/`.
- Comments explain why, in full sentences; match the surrounding style.

## Work queue
`TODO.md` is the shared task list — see its header for how items are claimed and dispatched.
