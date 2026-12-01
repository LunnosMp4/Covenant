# 05 — Rust stack decision

Status: **decided and implemented** in `covenant-native/`.
Companion audits: `01-main-ipc-audit.md`, `02-business-core-audit.md`,
`03-design-system-audit.md`, `04-ux-flows-audit.md`.

## 1. Constraints that drive the choice

The Electron product is not a web page; it is a floating, frameless, transparent
command bar with a handful of dense surfaces. The audit found:

| Constraint | Measured in the Electron source |
|---|---|
| Always-visible shell | 750 × 70 px bar, 16 px radius, 135° theme gradient, 1 px border, 2-layer shadow, film grain |
| Content that must not move | bar grows upward over a panel pinned to a reserved 78 px footprint |
| Panels | chat/code 300 px body, notes/paste/terminal body+80, measured enter/exit |
| Motion | 25 files use framer-motion; 6 motion tokens (0.14/0.16/0.22/0.24/0.28/0.32 s), critically damped springs, exact `cubic-bezier(0.22,1,0.36,1)` |
| Transparency | native window fully transparent; only bar/panels paint |
| Hit testing | Windows click-through driven by interactive rectangles and a 40 ms cursor poll |
| Text | 8–24 px UI text, system font stack, monospace chat/code/terminal, rich Markdown, KaTeX, ECharts, Excalidraw |
| No CSS-only effects to preserve | no backdrop filters except one 6 px panel backdrop and one history-menu blur; no WebGL |

The last row matters: a web renderer is **not required** for visual fidelity.
Everything is rounded rectangles, gradients, text, vector icons, simple charts,
and springs.

## 2. Candidates

| Stack | Native GPU | Animation control | Exact CSS-like geometry | Compile/build | Binary & RAM | Verdict |
|---|---|---|---|---|---|---|
| **egui 0.37 + eframe (glow)** | yes (OpenGL/wgpu) | manual springs, full control every frame | immediate-mode absolute rects → exact | fast (~1–2 min incremental) | small, low RAM | **chosen** |
| Slint 1.13 | yes (femtovg) | declarative `animate`, cubic-bezier | good, but layout language resists absolute overlap/measured clipping | heavy dependency tree (usvg/harfrust/ICU/zbus; the probe exceeded a 15 min budget and its build tree filled the 3.9 GB `/tmp`) | small | strong fallback |
| Iced 0.13 | yes (wgpu) | limited custom paint | layout tree, hard to reproduce overlapping bar/panel | heavy | medium | rejected |
| Makepad | yes | shader-first | excellent perf, immature widget/text ecosystem | heavy | small | rejected (risk) |
| GPUI | yes | good | Zed-specific, Linux support immature | very heavy | medium | rejected |
| Floem | yes (wgpu) | reactive | small ecosystem, no rich text | medium | small | rejected |
| Tauri/Dioxus (webview) | web engine | CSS exact by definition | perfect | fast build, ships WebView2/WebKitGTK | process split, 100–300 MB RAM | rejected: violates 100 % native and the perf goal |

## 3. Why egui

1. **Pixel control.** The design is a composition of absolutely positioned,
   overlapping rounded rects. Immediate mode lets the port draw the bar at
   `bottom - 20`, reserve 78 px, draw the panel above it, and clip/scroll without
   fighting a layout engine. There is no "CSS approximation" layer.
2. **Motion.** The audit's springs are critically damped (bounce 0). A 10-line
   closed-form integrator at frame rate reproduces them more faithfully than a
   declarative animation DSL, and allows retargeting mid-flight (e.g. search
   expanding 32→280 px while a stream arrives).
3. **Native transparency & always-on-top.** `eframe` viewports map directly to
   winit window attributes: transparent, decorations off, always-on-top, skip
   taskbar, no shadow.
4. **Text.** egui's layout supports fractional font sizes, letter spacing,
   wrapping, selection, IME and clipboard. System UI/mono fonts are loaded via
   `fontdb`, so typography can match the platform stack instead of bundling a
   web font.
5. **Build economics.** The whole workspace (core + store + AI + MCP + platform
   + UI + app) compiles in minutes, which keeps the verification loop honest.
   Slint's transitive tree (resvg/ICU/harfrust/zbus) is an order of magnitude
   larger for the same result here.
6. **Memory & idle CPU.** egui only repaints on input or while an animation is
   active. The command bar is idle most of the time; the target is 0 % CPU when
   hidden and <1 % when idle visible. A webview cannot reach that.

Trade-offs accepted and mitigated:
- No CSS engine: the port owns every pixel; the design audit is the contract.
- Rich Markdown/KaTeX/Excalidraw/ECharts are re-implemented as native renderers
  (block parser + runs; math layout is a documented gap; charts are native paths;
  Excalidraw scenes render natively read-only, editing is a documented gap).
- No built-in accessibility tree parity with Chromium; egui exposes accesskit.

## 4. Crate graph

```
covenant-core      pure domain: config, theme math, models, chat, notes, paste,
                   tasks, launcher, MCP types, code settings, protocol helpers
      │
      ├── covenant-store     atomic JSON + note/paste/usage persistence
      ├── covenant-ai        provider params, SSE, streaming, search, usage, catalog
      ├── covenant-mcp       JSON-RPC client, sessions, tool registry, builtins
      ├── covenant-platform  geometry, pointer regions, accelerators, PTY/shell,
      │                      ANSI, proxy, apps, fonts, secrets, paths
      └── covenant-ui        theme, motion, fonts, icons, widgets, surfaces
                                  │
                            covenant-app  eframe window, tray, global shortcuts,
                                          tokio runtime, wiring, event bus
```

Hard rules:
- `core` has no I/O and no async; every algorithm is unit-tested.
- Each integration crate depends only on `core` (plus its external crates), so
  they can be tested headlessly and compiled in parallel.
- `ui` never touches the filesystem or network; it renders a view model and
  emits `UiAction`s.
- `app` is the only crate that owns threads, windows, tray, PTY and HTTP.

## 5. Performance targets (from the Electron baseline and the brief)

| Metric | Electron baseline | Native target | How verified |
|---|---|---|---|
| Cold start to visible bar | seconds (Chromium + bundle) | < 150 ms | `covenant-app --bench-startup` timestamp log |
| Idle RAM (visible bar) | 150–400 MB | < 60 MB | process RSS after 10 s idle |
| Idle CPU | 0.5–3 % | < 0.5 % | no repaint when no animation |
| Input → result | one React commit (~16 ms budget) | < 2 ms (fuzzy over <2k apps) | criterion-free micro-bench in `core` tests |
| Streaming | 20 commits/s, full Markdown reparse | 20 UI updates/s, only tail re-parsed | `DeltaBatcher` + block splitter |
| Animation | 60 fps | 60+ fps, frame-time budget 16.6 ms | `--bench-frames` counter |

Release profile: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`,
`strip = "symbols"`, `panic = "abort"`, `incremental = false`.

## 6. Dependencies

| Concern | Crate | Why |
|---|---|---|
| Async runtime | tokio (rt-multi-thread, sync, time, process) | mature, low overhead, PTY/process/std streams |
| HTTP | reqwest (rustls, gzip, stream) | HTTP/2, proxy support, SSE streaming; no OpenSSL |
| Serialization | serde + serde_json | exact JSON on-disk compatibility |
| Errors | thiserror in libraries, anyhow in the binary | typed vs context |
| Logging | tracing + tracing-subscriber | structured, file + stderr, no secrets |
| Time | chrono | local dates for streaks, RFC3339 for APIs |
| IDs | uuid v4 | matches Electron `crypto.randomUUID` |
| Persistence | hand-written atomic JSON (no DB) | the Electron files are JSON; a DB would break migration |
| Secrets | aes-gcm + random 256-bit key file 0600 | `safeStorage` equivalent without a keyring daemon; documented deviation |
| Clipboard | arboard | text/HTML/image, cross-platform |
| PTY | portable-pty + vt100 | ConPTY/POSIX pty + terminal grid |
| Tray / hotkeys | tray-icon + global-hotkey | native tray and OS-level accelerators |
| Fonts | fontdb | enumerate/load system families for fidelity |
| Diffs | similar | tool diff rendering |
| UI | eframe/egui 0.37 (glow) | native GPU, immediate mode |
| Notifications | notify-rust | desktop notifications for Code/notes |

No JavaScript runtime, no WebView, no Node.js, no Chromium.
