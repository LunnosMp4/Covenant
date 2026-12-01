# Covenant Native (Rust)

A 100 % native Rust port of the Covenant command bar. No Electron, no Node.js,
no WebView/Chromium: the window, renderer, AI pipeline, persistence, MCP client
and terminal are all Rust.

The exhaustive pre-port audit lives in [`../docs/rust-port/`](../docs/rust-port/):
main/IPC, business core, design system, UX flows, stack decision and target
architecture.

## Requirements

- Rust 1.85+ (edition 2021)
- Linux: X11 or Wayland development headers (`libxkbcommon`, `libGL`), a
  compositor for transparency; Windows: MSVC toolchain; macOS: Xcode CLT.
- No system GTK, Node, Python or browser runtime is required.

## Build

```bash
# debug
cargo build

# optimised release (fat LTO, codegen-units=1, stripped, panic=abort)
cargo build --release

# the binary
./target/release/covenant-app
```

The release profile is defined in `Cargo.toml`:

```toml
[profile.release]
opt-level = 3
lto = "fat"
codegen-units = 1
strip = "symbols"
panic = "abort"
incremental = false
```

## Run

```bash
cargo run --release
# headless smoke test (no display required)
cargo run --release -- --selftest
```

`--selftest` loads the theme and core configuration, prints the resolved
palette, and exits non-zero on failure. It is used by CI on headless runners.

## Test

```bash
cargo test --workspace          # unit + integration, no network required
cargo clippy --workspace --all-targets -- -D warnings
```

Tests are deterministic: HTTP is behind a `Transport` trait with recorded
fixtures, time is injected into normalizers, and filesystem tests use
`tempfile`. No test needs a display, network, API key or shell.

## Layout

```
crates/
  covenant-core/      pure domain (no I/O): config, theme math, chat, notes,
                      paste, gamification, launcher, MCP types, code settings
  covenant-store/     atomic JSON persistence, notes/paste blobs, usage ledger
  covenant-ai/        provider params, SSE, streaming, search, catalog, usage
  covenant-mcp/       JSON-RPC client, sessions, tool registry, builtins
  covenant-platform/  geometry, click-through, accelerators, PTY/ANSI, proxy,
                      installed apps, fonts, secrets, paths
  covenant-ui/        theme, motion springs, fonts, vector icons, widgets,
                      Markdown layout
  covenant-app/       eframe window, tray, global shortcuts, tokio runtime
```

## Performance

- The UI thread never performs I/O; all network/disk/PTY work runs on tokio.
- Streaming deltas are coalesced at 50 ms, terminal output at 12 ms.
- The app repaints only on input, stream activity or an active animation.
- Release binary uses fat LTO and `panic = "abort"`.

Measurement helpers:

```bash
# startup timestamp is logged: target "covenant", field startup_ms
RUST_LOG=covenant=info cargo run --release

# RSS after 10 s idle
/usr/bin/time -v ./target/release/covenant-app
```

## Platform notes

- Tray: Windows and macOS (native menu). Linux status-notifier is intentionally
  omitted; GTK/AppIndicator would require a second main loop next to winit.
- Global shortcuts: X11 on Linux, Win32 on Windows, Carbon on macOS.
- Window transparency and always-on-top depend on the compositor.
- `safeStorage` equivalent: AES-256-GCM with a `0600` key file (no keyring
  daemon required). This is documented as a deliberate deviation.

## Status

Current verification snapshot (`cargo test -p <crate>`):

| Crate | Tests |
|---|---|
| covenant-core | 322 |
| covenant-store | 66 |
| covenant-ai | 143 |
| covenant-mcp | 82 |
| covenant-platform | 137 (+1 ignored) |
| covenant-ui | 37 |
| **Total** | **787** |

The command bar, chat surface, settings, tasks, themes, motion, icons,
Markdown renderer, AI streaming pipeline, MCP client, PTY/ANSI primitives,
persistence and secret store are implemented. The app shell compiles with
`cargo check -p covenant-app`; the release build uses the profile above.

`docs/rust-port/07-parity-report.md` is the authoritative list of what remains
(meeting transcription, OCR, Covenant Code/SSH, workflow execution, Excalidraw,
KaTeX, ECharts, Linux tray, auto-update, click-through wiring).
