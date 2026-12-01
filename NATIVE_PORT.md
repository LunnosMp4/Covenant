# Covenant Native (verified Rust port)

100 % native Rust reimplementation of Covenant: no Node.js, no Chromium, no
WebView. The verified implementation is [`native/`](native/) (egui/eframe).
A parallel Slint exploration lives in `rust/` and is explicitly not the
verified deliverable.

- Audit & specs: [`docs/rust-port/`](docs/rust-port/)
  (`01`–`04` audits, `05` stack, `06` architecture, `07` parity, `08` evidence)

## Verified evidence

| Check | Result |
|---|---|
| `cargo test -p covenant-core` | **322 passed** |
| `cargo test -p covenant-store` | **66 passed** |
| `cargo test -p covenant-ai` | **143 passed** |
| `cargo test -p covenant-mcp` | **82 passed** |
| `cargo test -p covenant-platform` | **137 passed**, 1 ignored |
| `cargo test -p covenant-ui` | **37 passed** |
| **Total** | **787 tests green** |
| `cargo check -p covenant-app` | **0 errors** |
| `--selftest` | theme/models/task heuristic OK |
| `--ui-selftest` | **154** bar/chat shapes, **115** settings shapes |
| `--store-selftest` | config/task/note/conversation roundtrip OK |
| `--pty-selftest` | real `/bin/sh` output `covenant-pty` |
| `cargo build --release` | fat LTO, **11.2 MB** stripped binary, 20m11s |

## Reproduce

```bash
cd native
cargo test --workspace
cargo build --release
./target/release/covenant-app --selftest
./target/release/covenant-app --ui-selftest
./target/release/covenant-app --store-selftest
./target/release/covenant-app --pty-selftest
```

No display is needed for the four selftests; the window itself needs X11 or
Wayland plus a GL driver.

## Implemented

- Command bar 750×70, gradient/grain/shadows, states, focus ring, launcher.
- Eight themes + custom gradients, 51 vector icons, spring motion tokens.
- Chat: Markdown, reasoning, tools, sources, usage, OpenAI/OpenCode streaming.
- Settings 1024×576 with 13-tab sidebar (9 functional tabs).
- Tasks/XP/levels/streaks, notes CRUD, clipboard list/detail/copy.
- Store-backed config, conversations, tasks, notes, paste; atomic JSON writes.
- Live terminal via `portable-pty` + `vt100`.
- Global shortcuts, tray (Windows/macOS), AES-GCM secret store, MCP client,
  PTY/ANSI/shell primitives, proxy/app-discovery/font libraries.

## Not yet reproduced

Meetings/transcription, OCR, link previews, clipboard capture watcher,
Covenant Code local/SSH, workflow execution, Excalidraw, KaTeX, ECharts/
generative-UI rendering, voice dictation, Linux tray, click-through wiring,
auto-update, four placeholder settings tabs. Full list:
[`docs/rust-port/07-parity-report.md`](docs/rust-port/07-parity-report.md).

Source is committed on branch `native-rust-port`; `native/` mirrors it.
