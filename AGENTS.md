# AGENTS.md

Short, verified guidance for AI agents working in this repository.

## What this repo is

- **Aulity** is a lightweight cross-platform (macOS + Windows) menu-bar/tray audio app: a
  toggleable soundboard, a mic DSP chain ("Mic Studio"), per-app volume and mute, and
  per-device EQ. It is open source.
- **Early scaffold.** The Rust workspace and `aulity-engine` crate exist; there is no Tauri
  shell, frontend or CI yet. Do not assume UI or platform code exists.
- **Verified commands** (run from the repo root):
  - `cargo test -p aulity-engine` — all engine tests.
  - `cargo test -p aulity-engine mixer::tests::sign_is_preserved` — a single test.
  - `cargo clippy -p aulity-engine --all-targets -- -D warnings`
  - `cargo fmt --check` (or `cargo fmt` to apply)
  - `cargo run -p aulity-engine --example two_out -- --list` — enumerate audio devices.
    `--in/--out-a/--out-b "<name>" --seconds N` runs the M0 one-in/two-out spike.
  - `npm install` then `npm run dev` — Vite dev server on port 1420; `npm run build` writes `dist/`.
  - `npx tauri dev` — run the app (starts Vite and `cargo run`). Do not pass extra CLI flags
    through `--`; they go to `cargo run` and fail. **It restarts the app on every Rust edit**,
    so do not touch Rust sources while the maintainer is testing in the UI.
  - The soundboard library lives in `src-tauri/src/db.rs` (rusqlite, `bundled`) at
    `<app data dir>/aulity.db`. Clip IDs are SQLite rowids (`i64` in SQL, `u64` in Rust).
  - `./crates/aulity-tap-spike/package.sh` — build and sign the tap spike `.app` (identifier-only
    ad-hoc requirement, so rebuilds keep TCC grants). Run it through `open`, not directly:
    `open -W -n --stdout /tmp/tap.log --stderr /tmp/tap.log target/tap-spike/AulityTapSpike.app --args --list`
    (or `--pid <pid> --gain 0.2 --seconds 5`). `tccutil reset AudioCapture com.aulity.tapspike`
    clears its capture grant. **Quit FineTune before tap tests** — two taps re-render
    independently and mask each other's gain, so the test looks like it did nothing.
- **Workspace boundary:** members are `crates/aulity-engine` (runtime deps `symphonia` with the
  `all` feature, `rubato`, `cpal` and `rtrb`), `crates/aulity-tap-spike` (temporary macOS-only
  ObjC/cpal experiment, not the final platform module) and `src-tauri` (Tauri 2 shell, the only
  crate that may depend on Tauri). Engine modules: `format`, `decode`, `mixer`, `player`
  (single-clip + `OutputStage` resampling + `AudioHandle`), `soundboard` (multi-voice, lock-free
  command ring). Root `Cargo.toml` uses `resolver = "3"`; crates use edition 2024. Frontend is
  Vite 6 + Svelte 5 (runes) + TypeScript. **Symphonia 0.5.5 does not decode Opus.** Tauri dialog
  permission is `dialog:allow-open` (not `allow-open-file`).
- The full product spec is the master plan at `~/.opencode/plan/aulity-plan.md`, which is
  the maintainer's OpenCode plan directory outside this repo. Read it before any non-trivial
  task. If it is missing, rely on the decisions below and ask the user for anything else.

## Locked decisions

These supersede older plans and drafts. Do not re-litigate them.

- One codebase, three release builds: **macOS 15+ on Apple Silicon only** (arm64 DMG) and
  **Windows 11 x64 and ARM64** (two NSIS installers). Shell is **Tauri 2** (Rust) with a
  Vite/TypeScript UI (Svelte 5 preferred).
- The audio core lives in a shell-agnostic Rust crate (`aulity-engine`) with no Tauri
  dependencies. Platform-specific code (macOS process taps, Windows WASAPI sessions,
  EqualizerAPO integration) belongs in the Tauri platform module, never in the engine crate.
- The canonical audio format is 48 kHz stereo f32. No decoding, resampling or allocation
  inside audio callbacks.
- Per-app control is **volume, mute and meters only**, plus boost presets on macOS. There is
  no per-app EQ, no per-app routing, no soundboard EQ and no AutoEQ search.
- **No bundled or self-made audio drivers.** Virtual mic routing uses guided installs of
  BlackHole 2ch (macOS) and VB-Cable (Windows).
- **Never ship an ad-hoc-only macOS build.** Sign every build with one self-signed
  `Aulity Signing` certificate (or at minimum ad-hoc with
  `-r='designated => identifier "com.aulity.app"'`). TCC pins grants to the designated
  requirement; a bare ad-hoc `cdhash` changes on every build and silently drops the
  audio-capture permission after each update. Keep the bundle ID fixed too. The certificate
  gives no Gatekeeper trust, so first-run instructions are unchanged.
- License: MIT (Apache-2.0 acceptable).

## Never do

- Never bundle, link or fold in code from BlackHole (GPL-3.0), EqualizerAPO (GPL-2.0) or
  FineTune (GPL-3.0). EqualizerAPO is supported only by guiding its install and writing its
  config files. FineTune is a source of product ideas only.
- For macOS process taps, the permissively licensed reference is insidegui/AudioCap
  (BSD-2-Clause).

## Platform facts

These were verified against SDK headers and vendor documentation.

- macOS has **no documented per-app volume or mute API** other than process taps
  (`AudioHardwareCreateProcessTap`, macOS 14.2+). Taps need the
  `NSAudioCaptureUsageDescription` permission, which takes effect only after an app relaunch
  and has no public API to check or request it. The app's deployment target is **macOS 15.0**
  (`bundle.macOS.minimumSystemVersion`); macOS 26-only tap properties stay `#available`-gated.
- Windows per-app volume, mute and meters use documented WASAPI session APIs and are capped
  at 100%. System-wide EQ is only possible through EqualizerAPO, because a custom APO
  requires a signed driver package.
- Windows ARM64 is a first-class target (`aarch64-pc-windows-msvc`): VB-Cable, EqualizerAPO,
  WebView2 and Tauri all ship ARM64 support. Tauri's ARM64 NSIS installer stub is x86 and
  runs under emulation; the app itself is native. The maintainer has Windows on Arm hardware
  but **no x64 Windows machine**, so x64 stays CI-verified until one is available.

## Working rules (owner-mandated)

- Keep diffs small: implement only one function or vertical slice per turn.
- Prefer explicit types, flat control flow, and short functions over clever one-liners.
- Add brief comments explaining *why* non-obvious logic exists, not *what* the syntax does.
- Before editing code, list the exact files and functions you will touch and wait for approval.
- After every edit, summarize what changed and how data flows through the new code.

## Keeping this file current

When the Tauri shell, frontend or CI lands, add only verified facts: the exact commands,
required command order, and workspace boundaries, taken from manifests and CI config. Delete
stale notes such as the scaffold status above.
