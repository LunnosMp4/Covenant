# 06 — Target architecture

## 1. Process & threading model

```
┌──────────────────────────── main thread (winit) ────────────────────────────┐
│ eframe/egui update loop                                                      │
│  • input, command-bar state machine, animations, painting (glow, 60+ fps)    │
│  • tray/hotkey event polling (Windows/macOS; X11 thread on Linux)            │
│  • reads snapshots from AppState (Arc<RwLock<…>>), emits UiAction            │
└───────────────┬───────────────────────────────────────────┬─────────────────┘
                │ actions (mpsc)                            │ snapshots
┌───────────────▼──────────────────┐          ┌─────────────▼─────────────────┐
│ tokio runtime (worker threads)   │          │ persistence worker            │
│  • chat streams + tool loop      │          │  • atomic JSON writes         │
│  • web search                    │          │  • note/paste blob flush      │
│  • MCP requests                  │          │  • usage ledger flush (2 s)   │
│  • model catalog / usage APIs    │          └───────────────────────────────┘
│  • PTY reader tasks (12 ms      │
│    output coalescing)            │
└───────────────┬──────────────────┘
                │ UiEvent (mpsc, bounded)
┌───────────────▼─────────────────────────────────────────────────────────────┐
│ reducer: applies events to AppState, schedules a repaint only when visible   │
└─────────────────────────────────────────────────────────────────────────────┘
```

Rules:
- The UI thread never performs I/O, never blocks on a lock longer than a clone,
  and never allocates large buffers per frame.
- Streaming deltas are batched at 50 ms before crossing to the UI, exactly like
  `createDeltaSender`; the UI only re-parses the markdown tail.
- Terminal output is coalesced at 12 ms per session.
- Idle: no repaint requested when nothing is animating or streaming.

## 2. Data flow: sending a message

1. `UiAction::Submit { text, attachments }` → app reducer creates the user
   message, persists the conversation, and spawns `ChatTask`.
2. `ChatTask` builds provider params (`covenant-ai::params`), opens the SSE
   stream through `HttpTransport`, and sends `ChatStreamEvent`s into the task's
   channel through `DeltaBatcher`.
3. Tool calls are dispatched to the registry: builtin tools first (sequential,
   original order), then MCP tools (concurrency 4). Results are appended as
   `function_call_output` and the loop continues, max 5 rounds.
4. On `done`, usage is recorded in the ledger and the message is persisted with
   `usage`, `model`, `sources`, `stopped`.
5. Cancellation drops the task's abort handle; the stream ends with
   `done{stopped:true}` and the partial message is kept.

## 3. State ownership

| State | Owner | Persisted |
|---|---|---|
| `AppConfig` | store worker (single writer) | `config.json` |
| conversations / messages | store | `preprompts.json` (electron-store layout) |
| tasks, gamification, workflows, preprompts | store | same store file |
| notes index + note files | store | `notes-index.json` + `notes/<id>/` |
| clipboard history | store | `paste/index.json` + blobs |
| usage ledger | store | `ai-usage.json` |
| window visibility/pin/view | app (runtime) | config (`hasOnboarded`, etc.) |
| stream buffers | app reducer | only on completion/stop |
| PTY sessions | platform `PtySession` | no |
| theme | core derivation from `themeGradient` | config |

Every persisted file is written atomically (temp + fsync + rename). Corrupt files
are backed up once and replaced by defaults; they never crash startup.

## 4. Security

- API keys and MCP tokens never enter the UI view model or logs. The config is
  redacted before any diagnostic output.
- Secrets at rest: `aes-256-gcm` with a 32-byte random key file `0600`
  (`userData/code/auth.enc` equivalent). Documented deviation: Electron
  `safeStorage` uses the OS keyring; the native port prefers not to require a
  keyring daemon, and exposes `--use-keyring` as a future option.
- All IPC-equivalent payloads (renderer → app) are treated as untrusted and
  normalized by `covenant-core` before use (same rules as `normalizeConfig`,
  `normalizeChatMessage`, `normalizeNote`, MCP server normalization).
- URLs opened externally are validated (`http`/`https` only) before `open`.
- MCP responses are size-capped and error text is sanitized.

## 5. Rendering fidelity strategy

- Theme: exact palette math from `core::theme`; every surface receives a
  `UiTheme` snapshot. No hard-coded colors in views except semantic overlays
  derived from tokens.
- Geometry: constants ported from `app/constants.ts` and `windows/index.ts`
  (bar 750×70, reserve 78, top offset 98, chat 300, settings 1024×576, etc.).
- Text: system UI/mono fonts via `fontdb`; exact px sizes/weights/letter-spacing
  from the design audit; Markdown is parsed into styled runs (headings, bold,
  italic, code, lists, links, tables, code blocks with copy/send actions).
- Motion: all transitions driven by `motion::Spring` / `ease_out`; no platform
  animation APIs. Reduced-motion support reads the OS preference when available.
- Icons: vector paths painted at device-pixel scale, tinted with the current
  text color, stroke widths from the source SVGs.
- Images: tray icons and clipboard thumbnails decoded to `ColorImage` and cached
  by content hash; no per-frame uploads.

## 6. Verification plan

1. `cargo test` for every crate (pure logic, protocol, persistence, geometry).
2. `cargo clippy --workspace --all-targets -- -D warnings`.
3. `cargo build --release` (LTO) and a startup/RSS measurement harness.
4. Headless UI tests: `egui::Context::run` paints each surface and asserts shape
   counts/rect positions; snapshot hashes for theme tokens.
5. Manual parity scenarios from `04-ux-flows-audit.md` §7 on a machine with a
   display (documented as the remaining manual step in this environment).

The parity report (`07-parity-report.md`) lists every Electron feature and its
native status with the evidence (test or file) that proves it.
