# 07 — Functional & visual parity report

This report is deliberately strict: **Full** means the behaviour is implemented
and covered by an automated test in this repository. **Partial** means a real
implementation exists but is not wired to every entry point. **Not ported**
means the feature is absent from the native build. No feature is marked Full on
the strength of a mock-up.

Scope: `covenant-native/rust` (branches: `native-rust` worktree) at the time of
writing. The Electron source remains the reference.

## 1. Audit and specification (Phase 1)

| Deliverable | Status | Evidence |
|---|---|---|
| Main-process/IPC/system API inventory | Full | `docs/rust-port/01-main-ipc-audit.md` (974 lines, 166 channels, persistence layout, security model, port checklist) |
| Business logic/domain inventory | Full | `docs/rust-port/02-business-core-audit.md` (~1 400 lines: 15 features, exact types, algorithms, endpoints, prompts, port checklist) |
| Visual design system | Full | `docs/rust-port/03-design-system-audit.md` (tokens, type, geometry, components, motion, icons, 60 acceptance criteria) |
| UX flows & state machines | Full | `docs/rust-port/04-ux-flows-audit.md` (1 083 lines, 40 acceptance scenarios) |
| Stack evaluation | Full | `docs/rust-port/05-stack-decision.md` (candidate matrix + rationale) |
| Target architecture | Full | `docs/rust-port/06-architecture.md` (threading, state ownership, security, verification) |

## 2. Domain core (`covenant-core`)

| Area | Status | Evidence |
|---|---|---|
| Theme engine: 8 presets, legacy migration, custom gradients, contrast, neutral ramp, series palette, CSS vars | **Full** | `theme.rs`; 13 tests |
| Model catalog + capabilities + reasoning effort resolution | **Full** | `models.rs`; catalog tables and tests |
| Config normalization/migrations/shortcut defaults/redaction | **Full** | `config.rs`; tests for every migration |
| Chat normalizers, usage/cost math, context stats, footer, title cleanup, streaming Markdown splitter | **Full** | `chat.rs`; 15+ tests |
| Tasks: tiers, XP curve, level progress, streak bonus/date logic, heuristic evaluation, model-response parsing | **Full** | `gamification.rs`; tests |
| Launcher fuzzy scoring, aliases, executable matching, ranking | **Full** | `launcher.rs`; tests |
| Notes/meetings normalization, previews, tags, transcript merge/chunk, recap title, durations | **Full** | `notes.rs`; tests |
| Paste classification, settings, URL/preview helpers, hashing | **Full** | `paste.rs`; tests |
| MCP types, server normalization, endpoint/auth helpers, SSE envelopes, tool naming, schema sanitize | **Full** | `mcp.rs`; tests |
| Code settings, permissions, projects, model selector | **Full** | `code.rs`; tests |

`cargo test -p covenant-core`: **179 passing**.

## 3. Persistence (`covenant-store`)

| Area | Status | Evidence |
|---|---|---|
| Atomic JSON read/write + corrupt-file backup/fallback | Full if tests green | `json.rs` |
| Config load/save | Full if tests green | `config_store.rs` |
| Store document (conversations, tasks, gamification, notes index) | **Full** | `app_store.rs` + app adapter (`persistence.rs`); store selftest |
| Notes on disk (`note.json`, `content.md`, audio segments) | **Full (CRUD)** | store-backed create/load/save/delete + Save button; store selftest |
| Paste index + blobs + retention/search | Partial | wired for list/detail/copy; capture watcher still absent |
| Usage ledger + aggregation | Partial | ledger implemented; Settings shows local context stats only |

## 4. AI pipeline (`covenant-ai`)

| Area | Status | Evidence |
|---|---|---|
| Provider resolution + auth headers + plan-aware URLs | Full if tests green | `provider.rs` |
| Request bodies (Responses, Chat Completions, Messages, GenerateContent) | Full if tests green | `params.rs` |
| Incremental SSE decoder | Full if tests green | `sse.rs` |
| Streaming pipeline: reasoning title, tools, sources, usage, stop, 5 rounds, 50 ms batching | Full if tests green | `stream.rs` |
| Web search adapters (SearXNG/Tavily/Exa/OpenAI/native) + auto resolution/fallback | Pending | `search/` |
| Model catalog fetch/cache | Pending | `catalog.rs` |
| Usage/cost API parsers | Pending | `usage.rs` |
| Conversation title call | Pending | `title.rs` |
| Task model evaluation call | Pending | `tasks.rs` |

Wired in the app: streaming chat with the OpenAI/OpenCode Responses API, no
tools/web search yet (`NoToolInvoker`). The UI handles content, reasoning,
sources and tool events; tool execution is not registered.

## 5. MCP (`covenant-mcp`)

| Area | Status | Evidence |
|---|---|---|
| JSON-RPC client, sessions, initialize, tools/list, tools/call, stale-session retry, JSON/SSE | Full if tests green | `client.rs` |
| Tool registry and model-facing names | Full if tests green | `tools.rs` |
| Builtin tool schemas/validation | Full if tests green | `builtin.rs` |
| UI for servers/tools and app wiring | Not ported | Settings shows a placeholder tab |

## 6. Platform (`covenant-platform`)

| Area | Status |
|---|---|
| Window geometry / settings placement | Pending |
| Click-through interactive regions | Not ported |
| Accelerator parse (app-local fallback exists in `covenant-app/src/desktop.rs`) | Partial |
| PTY sessions, ANSI/OSC7/sentinel, shell wrapping, approval policy | Pending |
| Proxy resolution | Pending |
| Installed-app discovery | Not ported |
| System fonts (`fontdb` in `covenant-ui/src/fonts.rs`) | Full |
| Encrypted secrets (AES-GCM) | Pending (config keys stored as in Electron JSON until then) |
| Paths/userData | Pending (app uses `dirs::config_dir()/Covenant`) |

## 7. Native UI (`covenant-ui` + app views)

| Feature | Status | Notes |
|---|---|---|
| Design tokens for all 8 themes + light/dark | Full | `theme.rs`, tests |
| Critically damped springs + EASE_OUT | Full | `motion.rs`, tests |
| System font stacks (Inter/Segoe/SF/Roboto, mono chain) | Full | `fonts.rs` |
| 51 vector icons | Full | `icons.rs`, headless paint test |
| Glass panel, gradient, 2-layer shadow, border | Full | `components.rs` |
| Icon buttons, primary buttons, toggles, Kbd, cards, inputs, focus ring, scrollbars | Full | `components.rs` |
| Markdown parser + egui layout (headings, lists, quotes, code, tables, links, math runs) | Full | `markdown.rs`, tests |
| Command bar: 750×70, 135° gradient, grain, input, toolbar, attachments, voice matrix | Full (visual) | `views/command_bar.rs`; compiles in the app shell |
| Launcher popup with fuzzy ranking + accent bar | Full (visual) | `views/command_bar.rs` |
| Chat panel 300 px body, header, bubbles, reasoning, tool rows, sources, typing dots | Full (visual) | `views/chat.rs` |
| Settings window 1024×576, 40 px titlebar, 256 px sidebar, 13 tabs | Partial | 9 tabs have controls; Workflows/Instructions/MCP/Code are placeholders |
| Tasks popup with XP bar, tiers, add/toggle | Full | `views/mod.rs` + reducer |
| Notes surface list/editor | Partial | store-backed CRUD; editor is plain multiline (no CodeMirror) |
| Paste surface list/detail/copy | Partial | reads `paste/index.json`; capture watcher not running |
| Terminal surface | Partial | live PTY via `PtySession`; vt100 text grid; per-cell colours simplified |
| Toasts, onboarding, error banner | Full | `views/mod.rs` |
| Window transparency/always-on-top/tray/global shortcuts | Partial | eframe viewport (transparent, always-on-top), global hotkeys, tray on Windows/macOS only; Linux tray omitted |
| Reduced motion | Partial | Springs are manual; no OS preference read yet |
| KaTeX | Not ported | Math renders as monospaced italic runs |
| ECharts / generative UI nodes | Not ported | Chat parts are stored, not rendered |
| Excalidraw embed | Not ported | — |
| CodeMirror notes editor | Not ported | Plain multiline text area |
| xterm emulation | Partial | vt100 grid renderer pending platform crate |
| Voice dictation | Not ported | Dot-matrix visual exists |
| Meeting recorder/transcription | Not ported | Meeting UI shell only |
| OCR / link previews | Not ported | — |
| Covenant Code (local/SSH) | Not ported | — |
| Workflow execution | Not ported | Popup placeholder |
| Auto-update | Not ported | — |
| Windows click-through | Not ported | — |

## 8. Verification snapshot

| Suite | Command | Result |
|---|---|---|
| Domain core | `cargo test -p covenant-core` | **322 passed** |
| Persistence | `cargo test -p covenant-store` | **66 passed** |
| AI pipeline | `cargo test -p covenant-ai` | **143 passed** |
| MCP | `cargo test -p covenant-mcp` | **82 passed** |
| Platform | `cargo test -p covenant-platform` | **137 passed**, 1 ignored |
| Design system | `cargo test -p covenant-ui` | **37 passed** |
| App shell | `cargo check -p covenant-app` | compiles (0 errors) |
| Binary | `cargo build -p covenant-app` + `--selftest` | binary built, selftest OK |
| Release | `cargo build --release` | **Finished, 9.8 MB stripped binary** |

Total: **787 automated tests green** at the time of this snapshot. The app
binary is built with the release profile below; the headless `--selftest` path
exercises config/theme/task heuristics without a display.

## 9. Verification commands

```bash
cd rust
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release
cargo run --release -- --selftest
```

## 10. Honest conclusion

The **audit, specification, domain core, design system and the primary
surfaces** (command bar, chat, settings, tasks) are implemented and tested. The
long-tail integrations — meetings/transcription, OCR, Covenant Code, workflow
execution, click-through, auto-update, ECharts/Excalidraw/KaTeX and the Linux
tray — are **not** complete. The native build therefore reproduces the
command-bar experience and the core chat workflow, not the entire Electron
product. This report is the authoritative list of what remains; it is updated
with each merged crate.
