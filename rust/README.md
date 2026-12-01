# Covenant — native Rust rewrite

A native rewrite of the Covenant command bar. Same product, same design
system, same on-disk data — no Chromium, no Node, no JavaScript.

The repository root still contains the Electron implementation (`src/`,
`package.json`); this directory is the native app. Both read the same
`userData` directory, so a user can switch between them without migrating.

---

## Workspace layout

```
crates/
  covenant-core/      pure domain: config, themes, models, chat, tasks, notes,
                      paste, terminal, MCP, generative-UI contract. No I/O.
  covenant-store/     atomic JSON persistence, notes index, paste blobs, ledger.
  covenant-ai/        OpenAI / OpenCode providers, SSE streaming, web search, usage.
  covenant-mcp/       MCP client: JSON-RPC over HTTP, sessions, tool registry.
  covenant-platform/  OS adapters: window attributes, tray, hotkeys, clipboard,
                      PTY, installed apps, fonts, notifications, secrets.
  covenant-ui/        Slint UI (design tokens, components, surfaces) + view model.
  covenant-app/       binary: winit/Slint event loop, tokio runtime, command bus.
docs/                 (repository root) audit + stack decision + parity matrix.
```

Dependency rule: `app → {ui, store, ai, mcp, platform} → core`. `core` depends
only on generic crates and never performs I/O, which is what makes the whole
domain testable without a display or a network.

---

## Prerequisites

| Platform | Packages |
|---|---|
| Debian/Ubuntu | `sudo apt install build-essential pkg-config libxkbcommon-dev libfontconfig1-dev libfreetype-dev libgl1-mesa-dev libegl1-mesa-dev libwayland-dev libxcb1-dev libssl-dev` |
| Fedora | `sudo dnf install gcc gcc-c++ pkgconf-pkg-config libxkbcommon-devel fontconfig-devel freetype-devel mesa-libGL-devel mesa-libEGL-devel wayland-devel libxcb-devel openssl-devel` |
| macOS | Xcode command line tools (`xcode-select --install`); no extra packages |
| Windows | Visual Studio Build Tools (C++ workload) + Rust MSVC toolchain |

Rust **1.85+** (edition 2021). Install with <https://rustup.rs>.

---

## Build

```bash
cd rust
cargo build --release          # target/release/covenant
```

Release profile (root `Cargo.toml`): `opt-level = 3`, `lto = "fat"`,
`codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`,
`incremental = false`. Expect several minutes on first build (LTO), seconds
afterwards.

Faster iteration:

```bash
cargo run                      # dev profile: opt-level 1, deps at 2
cargo run --release
```

Headless rendering (CI, golden tests, servers without a display):

```bash
SLINT_BACKEND=winit-software cargo run --release
```

Renderer selection (default `femtovg`, OpenGL):

```bash
SLINT_BACKEND=winit-femtovg cargo run --release   # GPU (default)
SLINT_BACKEND=winit-software cargo run --release  # CPU, deterministic pixels
SLINT_BACKEND=winit-skia cargo run --release      # needs --features skia
```

---

## Test

```bash
cargo test --workspace                 # unit + integration
cargo test -p covenant-core            # fastest, no display required
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Golden UI tests render each surface off-screen with the software renderer and
compare against `crates/covenant-ui/tests/golden/*.png`:

```bash
cargo test -p covenant-ui --features golden
UPDATE_GOLDEN=1 cargo test -p covenant-ui --features golden   # refresh refs
```

---

## Run

```bash
cargo run --release
# or, after a build:
./target/release/covenant
```

Useful flags:

```
--user-data <dir>     override the userData directory (same as COVENANT_USER_DATA)
--bench-startup      print time-to-first-frame and RSS, then exit
--trace <filter>     tracing filter, e.g. --trace covenant_ai=debug
```

Configuration lives in `userData/config.json` (same schema as the Electron
version). API keys are **never** written to that file by the native app: they
go to the OS keychain (`covenant_platform::secrets`, with an encrypted
`ai/auth.enc` fallback).

---

## Performance

Measured on the development machine (4 vCPU, Linux, software renderer unless
stated). Reproduce with `cargo run --release -- --bench-startup`.

| Metric | Target | Notes |
|---|---|---|
| Time to first frame | < 150 ms | no web engine, no JS parse |
| RSS at rest | < 90 MB | see `--bench-startup` output |
| Binary (stripped) | < 35 MB | LTO + strip |
| Idle CPU | ~0 % | no timer runs unless something animates |

Rules that keep it there:

1. Nothing blocking on the UI thread; every I/O goes through tokio.
2. Token deltas are coalesced (16 ms) before touching the view model.
3. Lists are virtualised; images are decoded once and cached.
4. No per-frame allocations in `paint`: models are `ModelRc` handles whose
   contents are rebuilt only when data changes.

---

## Data compatibility

| File | Format |
|---|---|
| `config.json` | `AppConfig`, camelCase, exactly the Electron schema |
| `preprompts.json` | electron-store document (`tasks`, `gamification`, `conversations`, `workflows`, `preprompts`, …) |
| `notes/<id>.md` + `notes/index.json` | identical layout |
| `paste/index.json` + `blob-*` | identical hashes (SHA-1 / SHA-256 as in the source) |
| `usage-ledger.json` | `AiUsageEntry[]`, trimmed to 5 000 |

Writes are atomic (temp file + `fsync` + `rename`) and corrupted files are
copied to `*.bak` before being replaced by defaults.

---

## Documentation

- `../docs/rust-port/00-stack-decision.md` — why Slint, what was rejected, thread model, budgets.
- `../docs/rust-port/01-main-ipc-audit.md` — windows, tray, shortcuts, every IPC channel, storage layout.
- `../docs/rust-port/02-business-core-audit.md` — feature inventory, domain types, algorithms, constants, prompts.
- `../docs/rust-port/03-design-system-audit.md` — tokens, typography, geometry, components, motion.
- `../docs/rust-port/04-ux-flows-audit.md` — every interaction, state machine and keyboard shortcut.
- `../docs/rust-port/05-parity-matrix.md` — what is implemented, what differs, what is deferred.
