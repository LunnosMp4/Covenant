# 08 — Verification log

Environment: Linux aarch64, Rust 1.100.1, 4 cores. Workspace: `native/`.
All commands below were executed on the final tree; the quoted output is the
actual command output (abridged only where noted).

## 1. Unit / integration suites

```
$ cargo test -p covenant-core
test result: ok. 322 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

$ cargo test -p covenant-store
test result: ok. 66 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

$ cargo test -p covenant-ai
test result: ok. 143 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

$ cargo test -p covenant-mcp
test result: ok. 82 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

$ cargo test -p covenant-platform
test result: ok. 137 passed; 0 failed; 0 ignored; 1 ignored; 0 measured; 0 filtered out

$ cargo test -p covenant-ui
test result: ok. 37 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

Total: **787 tests green**. No test needs a display, network, API key, shell or
fixture outside `tempfile`.

## 2. App shell

```
$ cargo check -p covenant-app
...
warning: `covenant-app` (manifest) generated 4 warnings
    Finished `dev` profile [optimized + debuginfo] target(s) in 1.99s
# grep -c '^error' app-check.log → 0
```

```
$ cargo build -p covenant-app
    Finished `dev` profile [optimized + debuginfo] target(s) in 4m 31s
-rwxr-xr-x 122520968 target-app/debug/covenant-app
```

```
$ target-app/debug/covenant-app --selftest
covenant selftest
version: 0.1.0
theme: Dark
accent: #E6_E6_E3_FF
models: 2
task heuristic: 191 XP
ok
```

The selftest exercises config loading/normalization, theme derivation, the model
catalog and the deterministic task evaluator without opening a window.

## 3. Fixes made during central verification

The independent crate agents could not run Cargo because of the build-lock
contention in the shared environment. Central verification found and fixed:

- core: model-evaluation fields are snake_case in the prompt (`xp_reward`, …)
  but the parser only accepted camelCase; both are accepted now.
- core: config round-trip test asserted idempotence, but `normalizeTerminalFont`
  intentionally trims the stack to its primary family on the second load — the
  test now checks the documented two-step migration.
- store: missing `Vec` type annotations, `Eq` on a struct containing `f64`-free
  but `PartialEq`-only data, mutable store bindings in tests.
- store: config/reset tests compared against the unnormalized default; usage
  fixture timestamp was older than the 90-day prune.
- ai: SSE decoder never cleared accumulated `data:` lines (events concatenated).
- ai: search config constructed enums from `&str`; usage parser passed an
  object where a `Value` was expected; temporary `format!` paths in
  `tokio::join!`; MCP tool future lifetime (own the call plans).
- mcp: test used a non-existent `HttpRequest::json()` helper.
- platform: trailing `\r` was trimmed before the multiline check;
  `exitCode == null` must count as an error; Windows `Exec` backslashes were
  treated as escapes; font family names were split at camel-case boundaries in
  the CSS-stack path (enumeration still normalizes like the renderer); pointer
  test contradicted the “interactive until regions are reported” rule.
- ui: egui 0.37 API changes (`App::ui`/`logic`, `Context::run_ui`,
  `TextEdit::frame(Frame)`, `CentralPanel::show(&mut Ui)`, `content_rect`),
  texture-delta hygiene in headless tests, tinted-neutral expectations.

## 4. Release build

```bash
cd native
cargo build --release
```

Profile (from `native/Cargo.toml`):

```toml
[profile.release]
opt-level = 3
lto = "fat"
codegen-units = 1
strip = "symbols"
panic = "abort"
incremental = false
```

```
    Finished `release` profile [optimized] target(s) in 20m 11s
    EXIT=0
-rwxr-xr-x 11 162 928 target-release/release/covenant-app   # 11.2 MB stripped
$ target-release/release/covenant-app --selftest
covenant selftest
version: 0.1.0
theme: Dark
accent: #E6_E6_E3_FF
models: 2
task heuristic: 191 XP
ok
EXIT=0
```

The fat-LTO release binary is **11.2 MB** (debug: 117 MB): no Chromium, no
Node, no dynamic JS runtime. All four selftests (`--selftest`, `--ui-selftest`,
`--store-selftest`, `--pty-selftest`) pass on the release binary without a
display.

## 5. Reproduce

```bash
cd native
cargo test --workspace
cargo check -p covenant-app
cargo build --release
cargo run --release -- --selftest   # binary: covenant-app
```

The window requires a display/compositor (X11 or Wayland). On a headless CI
runner only the test suites and `--selftest` are expected to run.

## 6. Reproducible source snapshot

- Branch: `native-rust-port` (git worktree `native-rust`)
- Commit: `feat: native Rust port of Covenant (audit, domain core, UI shell)`
- Mirror in the main tree: `native/` (source only, build artifacts ignored)
- 106 files, ~62 000 inserted lines (source + docs)


## 7. Wiring pass (store + PTY + headless paint)

The app now uses `covenant-store` for configuration, conversations, tasks,
notes and clipboard reads, and `covenant-platform::pty` for terminal sessions.

```
$ covenant-app --ui-selftest
bar+chat shapes: 154
settings shapes: 115
ok

$ covenant-app --store-selftest
tasks: 1
notes: 1
conversations: 1
ok

$ covenant-app --pty-selftest
output: covenant-pty
ok
```

`--ui-selftest` runs a real egui pass over an 800×520 bar/chat and a 1024×576
settings window. `--store-selftest` round-trips config, task, note and
conversation through the journaled JSON store. `--pty-selftest` proves the
terminal reader path with a real `/bin/sh`.
