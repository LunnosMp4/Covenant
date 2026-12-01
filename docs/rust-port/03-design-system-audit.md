# 03 — Design system & animation audit (Electron → Rust GPU)

Source of truth: `src/renderer/src/assets/index.css` (2217 lines), `code-theme.css`,
`tailwind.config.js`, `src/renderer/src/constants/{theme,motion,terminalFonts}.ts`,
`src/shared/theme/theme.ts` (696 lines), `src/renderer/src/utils/themeDom.ts`,
`src/renderer/index.html`, `App.tsx` (3922 lines), `Settings.tsx` (1570 lines),
`src/main/windows/index.ts`, and every component under `src/renderer/src/**`.

Legend: values are exact source values. A native renderer must copy them, not
approximate them.

---

## 1. Theme tokens

### 1.1 Layers

1. Static CSS variables in `index.css` (`:root,[data-theme='dark']`, `[data-theme='light']`):
   neutrals, semantic ramps, shadows, `--ui-fg`, `--on-danger`.
2. Runtime variables injected by `getThemeCssVars()` on `document.documentElement`:
   chat/accent palette, tinted neutrals (`--n-*`), `--ui-*` visual tokens.
3. Tailwind aliases (`tailwind.config.js`): `white → --ui-fg`, `neutral → --n-*`,
   `success/emerald → --success-*`, `warning/amber → --warning-*`,
   `danger/red → --danger-*`.

```js
const withOpacity = (v) => `rgb(var(${v}) / <alpha-value>)`
const ramp = (prefix) => [50,100,200,300,400,500,600,700,800,900,950]
  .map(s => withOpacity(`--${prefix}-${s}`))
```

### 1.2 Static dark block

```css
:root, [data-theme='dark'] {
  color-scheme: dark;
  --ui-fg: 255 255 255; --on-danger: 255 255 255;
  --chat-accent: #e6e6e3; --chat-accent-soft: rgba(230,230,227,0.12);
  --chat-accent-strong: rgba(230,230,227,0.26); --chat-on-accent: #151515;
  --n-50: 250 250 250; --n-100: 245 245 245; --n-200: 229 229 229;
  --n-300: 212 212 212; --n-400: 163 163 163; --n-500: 115 115 115;
  --n-600: 82 82 82; --n-700: 64 64 64; --n-800: 38 38 38;
  --n-900: 23 23 23; --n-950: 10 10 10;
  --surface-shadow: 0 12px 32px -12px rgba(0,0,0,.55), 0 2px 6px rgba(0,0,0,.28);
  --modal-shadow: 0 24px 64px -16px rgba(0,0,0,.65), 0 4px 12px rgba(0,0,0,.35);
}
```

### 1.3 Static light block

```css
[data-theme='light'] {
  color-scheme: light;
  --ui-fg: 17 17 17; --on-danger: 255 255 255;
  --chat-accent: #1f1f1f; --chat-accent-soft: rgba(31,31,31,.06);
  --chat-accent-strong: rgba(31,31,31,.16); --chat-on-accent: #ffffff;
  --n-50: 10 10 10; --n-100: 23 23 23; --n-200: 38 38 38; --n-300: 64 64 64;
  --n-400: 82 82 82; --n-500: 115 115 115; --n-600: 163 163 163;
  --n-700: 212 212 212; --n-800: 229 229 229; --n-900: 245 245 245;
  --n-950: 250 250 250;
  --surface-shadow: 0 12px 32px -14px rgba(35,30,25,.18), 0 2px 6px rgba(35,30,25,.06);
  --modal-shadow: 0 24px 64px -18px rgba(35,30,25,.22), 0 4px 12px rgba(35,30,25,.08);
}
```

**Critical:** the neutral ramp is reversed in light mode. `neutral-100` means
"primary text" in both modes. The native port stores roles, never raw hex.

### 1.4 Neutral roles

| Shade | Dark RGB | Light RGB | Role |
|---|---|---|---|
| 50 | 250 250 250 | 10 10 10 | strongest text / hairlines |
| 100 | 245 245 245 | 23 23 23 | headings, primary text |
| 200 | 229 229 229 | 38 38 38 | body strong |
| 300 | 212 212 212 | 64 64 64 | body |
| 400 | 163 163 163 | 82 82 82 | secondary text/icons |
| 500 | 115 115 115 | 115 115 115 | muted text |
| 600 | 82 82 82 | 163 163 163 | disabled text |
| 700 | 64 64 64 | 212 212 212 | borders |
| 800 | 38 38 38 | 229 229 229 | raised surfaces |
| 900 | 23 23 23 | 245 245 245 | card surface |
| 950 | 10 10 10 | 250 250 250 | page/code well |

### 1.5 Semantic ramps

Dark (light is the reversed array):

| Shade | Success | Warning | Danger |
|---|---|---|---|
| 50 | 236 253 245 | 255 251 235 | 254 242 242 |
| 100 | 209 250 229 | 254 243 199 | 254 226 226 |
| 200 | 167 243 208 | 253 230 138 | 254 202 202 |
| 300 | 110 231 183 | 252 211 77 | 252 165 165 |
| 400 | 52 211 153 | 251 191 36 | 248 113 113 |
| 500 | 16 185 129 | 245 158 11 | 239 68 68 |
| 600 | 5 150 105 | 217 119 6 | 220 38 38 |
| 700 | 4 120 87 | 180 83 9 | 185 28 28 |
| 800 | 6 95 70 | 146 64 14 | 153 27 27 |
| 900 | 6 78 59 | 120 53 15 | 127 29 29 |
| 950 | 2 44 34 | 69 26 3 | 69 10 10 |

Light (exact reversal): success 6 78 59 → 236 253 245; warning 120 53 15 →
255 251 235; danger 127 29 29 → 254 242 242 (shade order 50→950).

### 1.6 Eight theme presets

Identity / gradient / accent:

| id | Label | Mode | gradient (from → to) | accent | soft | strong | onAccent | tint |
|---|---|---|---|---|---|---|---|---|
| dark-graphite | Graphite | dark | #1B1C1F → #161719 | #E6E6E3 | rgba(230,230,227,.12) | .26 | #151515 | #808080 @0 |
| dark-slate | Slate | dark | #1A1F25 → #15181C | #83A9DC | rgba(131,169,220,.14) | .30 | #0B1118 | #4A7FB5 @.04 |
| dark-clay | Clay | dark | #201C19 → #1A1816 | #D97757 | rgba(217,119,87,.16) | .32 | #1A0E0A | #B0633F @.04 |
| dark-moss | Moss | dark | #1B211C → #161A17 | #91B096 | rgba(145,176,150,.14) | .30 | #101710 | #5C8064 @.04 |
| light-porcelain | Porcelain | light | #FEFEFD → #F6F6F3 | #1F1F1F | rgba(31,31,31,.06) | .16 | #FFFFFF | #8A7A68 @.035 |
| light-mist | Mist | light | #FBFCFD → #EFF3F8 | #3D6E9E | rgba(61,110,158,.10) | .24 | #FFFFFF | #4A7FB5 @.035 |
| light-linen | Linen | light | #FCF9F3 → #F4EDE2 | #AA5233 | rgba(170,82,51,.10) | .24 | #FFFFFF | #B08262 @.035 |
| light-sage | Sage | light | #F7FAF5 → #EBF1E8 | #4F7359 | rgba(79,115,89,.10) | .24 | #FFFFFF | #5C8064 @.035 |

Bubbles / metadata:

| id | userText | userBg | userBorder | assistantText | assistantBg | assistantBorder | metaText |
|---|---|---|---|---|---|---|---|
| Graphite | #F6F6F4 | rgba(255,255,255,.07) | rgba(255,255,255,.10) | #F1F1EF | rgba(255,255,255,.035) | rgba(255,255,255,.08) | #9A9A98 |
| Slate | #F3F7FB | rgba(255,255,255,.07) | rgba(160,190,225,.14) | #EEF2F7 | rgba(255,255,255,.035) | rgba(150,180,215,.12) | #98A2AC |
| Clay | #FAF3ED | rgba(255,244,236,.07) | rgba(230,195,175,.14) | #F5EFEA | rgba(255,255,255,.04) | rgba(220,185,165,.12) | #A39A92 |
| Moss | #F4F8F4 | rgba(255,255,255,.07) | rgba(185,210,188,.14) | #EFF4EF | rgba(255,255,255,.035) | rgba(170,200,175,.12) | #99A39A |
| Porcelain | #1C1C1A | rgba(0,0,0,.045) | rgba(0,0,0,.075) | #262624 | rgba(255,255,255,.55) | rgba(0,0,0,.06) | #6B6B68 |
| Mist | #1B2735 | rgba(20,40,60,.05) | rgba(35,65,95,.10) | #24303C | rgba(255,255,255,.58) | rgba(35,60,85,.08) | #66707A |
| Linen | #2B211A | rgba(80,50,30,.05) | rgba(95,65,40,.10) | #2E2620 | rgba(255,255,255,.58) | rgba(90,60,40,.08) | #746A5F |
| Sage | #202B23 | rgba(40,70,50,.05) | rgba(50,85,60,.10) | #26312A | rgba(255,255,255,.58) | rgba(50,80,60,.08) | #667066 |

Scrollbar thumb: dark `rgba(255,255,255,.16)` / hover `.26`; light
`rgba(0,0,0,.16)` / `.26`.

Gamification tier colors — dark: TRIVIAL #9CA3AF, EASY #8FB4DC, MEDIUM #D9B36C,
HARD #D98A63, EPIC #D87C8A. Light: #6B7280, #4A7FAF, #9A6B1F, #A85234, #A63D52.
Level and streak colors = accent.

Full palette values and the exact derivation algorithm are implemented in
`rust/crates/covenant-core/src/theme.rs` (tested against these tables).

### 1.7 Custom gradients

Regex: `^from-\[#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})\] to-\[#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})\]$`.
Default `from-[#1B1C1F] to-[#161719]`. Twelve legacy gradients migrate.

Derivation:
- mode = average luma of both stops ≥ .5 → light.
- accent = channel midpoint, scaled by `255/max` when luma < 90; light mode
  blends toward black in 5% steps until contrast ≥ 4.5.
- soft/strong alpha dark .16/.36, light .10/.26; onAccent `#111111` / `#FFFFFF`.
- neutral tint = accent at .04 dark / .035 light.
- `buildNeutralScale = blend(ramp[i], tint, strength)`.

### 1.8 Derived `--ui-*` tokens

| Token | Dark | Light |
|---|---|---|
| `--ui-surface` | #1B1C1F | #FFFFFF |
| `--ui-surface-strong` | #232428 | #F4F4F2 |
| `--ui-positive` | #7FB08C | #2F7D4F |
| `--ui-negative` | #D08A7D | #A63D52 |
| `--ui-grid` | rgba(255,255,255,.08) | rgba(0,0,0,.08) |
| `--ui-axis` | metaText | metaText |
| `--ui-series-1..6` | `buildSeriesPalette(accent, mode)` | same |
| space 2xs/xs/sm/md/lg/xl | 2/4/8/12/16/24 px | same |
| radius sm/md/lg/pill | 6/10/14/999 px | same |
| font size xs/sm/md/lg | 10.5/11.5/13/15 px | same |
| weights | 400/500/600 | same |
| leading tight/normal | 1.25/1.5 | same |

Series palette: HSL of accent; lightness clamp dark [.60,.82], light [.34,.58];
delta +1/−1. Saturation <.14 → hues [212,24,148,268,42,190], sat .20/.30,
lightness `L + delta*(i%3)*.07`. Otherwise hue offsets [0,+28,−26,+52,−48,+12],
sat multipliers [1,.92,.94,.68,.72,.52], lightness offsets
[0,+.09,−.08,+.15,+.16,−.14] × delta.

### 1.9 Code syntax theme (`code-theme.css`)

Dark → light: fg #d4d4d4→#24292f, comment #8b949e→#6e7781, punctuation
#c9ccd1→#4b5563, tag #e58e8e→#b42318, function #8fb4e0→#1d4ed8, number
#e0b080→#9a3412, keyword #c792ea→#6d28d9, string #a6d189→#047857, operator
#c9ccd1→#374151, property #e0b080→#9a3412, inserted #34d399→#047857, deleted
#f87171→#b91c1c. Code font: `'Cascadia Mono', 'Fira Code', 'SFMono-Regular',
monospace`, line-height 1.5, tab-size 4, `white-space: pre`.

### 1.10 Application

`applyThemeToDocument` sets `data-theme` and every variable on `<html>`.
`main.tsx` sets `data-window` (`main`/`settings`/`lab`). The terminal scopes
itself back to `data-theme="dark"`. Texture opacity =
`textureIntensity / 100 * 0.22` (default 0, max .22).

### 1.11 Film grain

`.texture-surface::after`: inline SVG `feTurbulence` 140×140,
`baseFrequency="0.85"`, `numOctaves="4"`, `stitchTiles="stitch"`, saturate 0;
`mix-blend-mode: soft-light` (dark) / `normal` (light); opacity
`var(--texture-opacity, 0)`; transition .2s ease; inherits parent radius.

---

## 2. Typography

| Context | Exact stack |
|---|---|
| body | `system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif` |
| `font-sans` (settings) | `ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", Arial, "Noto Sans", sans-serif, "Apple Color Emoji", "Segoe UI Emoji", "Segoe UI Symbol", "Noto Color Emoji"` |
| `--ui-font` | `ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif` |
| code | `'Cascadia Mono', 'Fira Code', 'SFMono-Regular', monospace` |
| terminal default | `Cascadia Mono, Consolas, "Courier New", monospace` (13 px, line-height 1.2) |

Tailwind mapping used: xs 12/16, sm 14/20, base 16/24, lg 18/28, xl 20/28,
2xl 24/32. Arbitrary sizes set font-size only.

Key sizes: 8 (image badge), 9 (diff count), 10 (Kbd/uppercase labels, tracking
.08–.14em), 10.5 (surface captions), 11 (meta/badges), 11.5 (surface table),
12/12.5 (reasoning/surface text), 13 (chat bubbles, 1.625), 14 (settings), 15
(metric value / markdown h3), 16 (markdown h2 / card title), 18 (input / h1),
19–22 (notes headings), 24/600/−.02em (settings page title).

Chat bubble: 13/1.625. Reasoning: 12/1.5, body border-left 2px at 12% fg,
padding-left 14, margin-left 2, top 6. Inline code 12, pad 0 4, radius 6, bg
`n-950/45`. Code block 12, pad 10/12, radius 12, bg `n-950/55`; header 11
uppercase tracking .08em. Markdown h1 18, h2 16, h3 15, 600, margin 12 0 6; p
6 0; lists 6 0 6 18; li 4 0.

---

## 3. Geometry

### 3.1 Windows

| Window | Size | Flags |
|---|---|---|
| Main | `max(800, .8*workW) × max(520, .8*workH)`, centered X, `y = workY + workH − height − 48` | frameless, transparent, non-resizable, always-on-top, no shadow, skip taskbar |
| Settings | 1024×576, min 800×450, aspect 16:9 | macOS hidden titlebar (traffic lights 12,14); other OS frameless, transparent |

Root: `w-screen h-screen flex items-end justify-center pb-5`, transparent.

### 3.2 Command bar

```
MAX_COMMAND_BAR_LINES 4; LINE_HEIGHT 28; INPUT_PADDING 24; CONTENT_HEIGHT 52;
COLLAPSED_HEIGHT 70; GAP 8; MAX_INPUT_HEIGHT 136;
RESERVED_HEIGHT 78; TOP_OFFSET 98
```

Bar: 750 px, max-w-full, radius 16, padding 8, 1 px white/10 border, 135°
theme gradient, surface shadow, texture, `items-end`. Height 8+52+8+2 = 70.
Input 18/28, padding 16/12, caret accent, max 136 then scroll. Toolbar buttons
32×32, radius 8, margin-bottom 10. Submit has margin-right 4. Expanded bar
grows upward only; panel above never moves. Wide surfaces:
`max(750, viewportWidth − 80)`; bar stays 750.

### 3.3 Surfaces

| Surface | Width | Height | Padding |
|---|---|---|---|
| chat/code/paste | 750 or wide | body 300 collapsed; expanded `max(300, vh−210−banner)`; +80 for full-bleed | p-4; p-2 full |
| notes | 750/wide | `max(full, vh−80−banner)` expanded | p-2 |
| terminal | 750/wide | body+80 | outer p-2, inner radius 12 |
| visual expand | min(920,100%) | max 86vh | 18/20, radius 16, bg ui-surface |

Update banner 750/wide, mb 8, px 16 py 12, radius 16, bg neutral-900/95; icon
tile 32 radius 8; progress 4 px. Attachments popover 280, bottom-full mb 12,
radius 16, p 12; thumb 40 radius 8; list max 240.

### 3.4 Chat

Scroll container `overflow-y auto`, padding-right 8. Inner gap 12, max-width
800 wide. User right / assistant left. Bubble radius 16, border 1, padding
12×8, 13/1.625, max 78%, full width when parts or wide. History rail 240, gap
12, radius 12, bg white/3. History popover 320, top 10, radius 12,
bg neutral-950/85, blur 24. Search popover 320, max-height 208, radius 8.

Reasoning: margin-bottom 10; toggle 12, gap 6; chevron 10, rotate 90° in 160 ms;
body as above. Tool rows grid `auto 1fr`, gap 6, mb 6; result max-height 120,
11 px mono. Sources toggle 11 px, pad 4/10, radius 8; count pill 18×18, 10/600,
accent; panel radius 10, list max-height 200, favicon 14 radius 2.

### 3.5 Code

Header icons 32; title 13/500; project 11. Body 300 or `max(300, vh−210)`,
mt 12, radius 12. Wide: projects 208, center flex, changes 256, gaps 12.
Bubbles 13/1.625. Tool rows 12; target 11 mono; state 10 uppercase .08em; args
max 200 pad 8/10 radius 8 mono 11. Diff max 320, mono 11/1.5, gutter 18, add
success/10, del danger/10, hunk n-50/4.

### 3.6 Terminal

Outer radius 12, border white/10, bg neutral-950/30; light scrim
`linear-gradient(165deg, rgba(30,30,35,.80), rgba(12,12,15,.94))`. Header px 12
py 8; buttons 32. Tabs px 10 py 4, 12 px, active bg white/10. Host px 8 py 8.
Rail 30%, 300–420, ml 8, radius 12. xterm 13/1.2, scrollback 10 000, cursor
blink, bg transparent, fg #e6e6e6, cursor #e6e6e6, selection #f8fafc33;
scrollbar 8, thumb white/15 → /25.

### 3.7 Notes

Header buttons 32; title 14/500. Body radius 12, border white/5, bg
neutral-950/20. List 290, border-right white/5, rows px 10 py 8 radius 8,
active bg white/6 ring white/10. Editor px 16 py 12; title 20/600; headings
22/19/16/14/12, h5/h6 uppercase .08em; line-height 1.7. AI panel 330, border-l,
messages 12/1.625, composer 36–112 radius 8. Meeting panel radius 12 p 12.

### 3.8 Paste

Header pin 32, title 14/500, count 11. Body radius 12 border white/5 bg
neutral-950/20. List 320; search pad 8/12; filters 11 px; rows px 10 py 8
radius 8 gap 10; icon tile 32 radius 6; footer 10 uppercase .08em pad 12/8.
Detail header/body/footer px 20; type chip 11 uppercase; preview radius 8.

### 3.9 Settings

Shell 1024×576, radius 12, border neutral-800/85, gradient + texture. Title bar
40, border-bottom, bg neutral-900/40, label 12 neutral-500; mac left 76, else
px 16; controls 28 radius 6, right 12. Body `calc(100% − 40px)`.

Sidebar 256, border-r neutral-800, bg neutral-950/85, p 16; nav groups gap 20;
group label 11/500 neutral-500 px 12 pb 8; items radius 12 border px 12 py 10,
14, gap 12; active border neutral-700 bg neutral-800 text neutral-100; idle
text neutral-400 hover bg neutral-800/60; active dot 6 accent.

Main p 32; eyebrow 12; title 24/600/−.02em mt 8; header mb 24; content gap 24.
Section card radius 16, border neutral-800, bg neutral-900/70, p 20; title
16/600; description 14/400 mt 4; content mt 16. Toggle row label 14/500,
description 12 mt 4. Inputs radius 12, border neutral-700, bg neutral-950,
px 12 py 10, 14. Primary/secondary buttons height 36 radius 12 px 16 14/500.
Scrollbars hidden; text selection disabled except fields.

### 3.10 Modals / popups / z-order

Modal backdrop z 100, p 16, black/60; contained black/45 radius 16; content
max-w-xl. Confirm max-w-sm, card radius 16 p 16, icon 36 circle. Onboarding
max-w-md p 24. Forms radius 16 p 20. Module popup bottom-full mb 12 z 30 p 12;
width settings 320, tasks 360, workflow 460/92vw. Launcher bottom-full z 40 p 8;
rows py 8 pl 14 pr 12 radius 12; selected bg white/6 ring white/10; accent bar
2 px inset 6; footer 10 uppercase. Select menu top-full mt 4 z 50, rows 36.
Surface visual backdrop z 90 black/50 blur 6.

Z layers: −10 voice matrix, 2 expand, 10 toast, 20 terminal/history/search, 30
bar/popups, 40 launcher, 50 select, 90 visual, 100 modal.

Radii: 4,5,6,7,8,10,12,16,999. Shadows: surface/modal tokens plus Tailwind
sm/lg/xl/2xl. Inset kbd `inset 0 -1px 0 rgba(255,255,255,.06)`.

---

## 4. Component inventory (states)

- **App**: visible/prepare/exiting, busy/idle, light/dark, wide/narrow, surfaces
  chat/code/paste/notes/terminal/popups.
- **Chat**: empty/streaming/complete; latest-row enter; copy/send states;
  reasoning collapse; tool running/error; source panel.
- **Launcher**: selected/hover row with accent bar; footer hints.
- **Tasks**: empty/list/done/evaluating; drag; tier chips; XP toast; progress.
- **Notes**: no note/note/meeting; recording/transcribing/summarizing/error;
  AI panel empty/streaming/error; list empty/hover/pinned.
- **Paste**: disabled/empty/no match/selected/loading detail; image/text/link.
- **Terminal**: no shell/dead tab/active; tabs; approval modal.
- **Code**: disconnected/no key/no project/no session/active/error; permission
  modal; diff add/del/hunk/meta.
- **Settings**: 13 tabs in 5 groups (Application: General, Appearance,
  Shortcuts, Terminal; AI: Providers & Keys, Web Search, Instructions, MCP
  Servers, Workflows; Covenant Code; Tools: Clipboard, Notes & Meetings;
  Account: Usage & Billing).
- **Primitives**: ToggleSwitch 28×48 track / 24 knob; Kbd 20 min radius 5;
  ExpandButton 32; ModalOverlay; CustomSelect; SecretField; shortcut recorder.

Every focusable control: `outline: 2px solid rgb(var(--ui-fg)/.7); offset 2`.
Pressable: 140 ms `cubic-bezier(.22,1,.36,1)`, active scale .96; soft rows scale
.995 + 8% fill. Primary hover brightness 1.06, disabled opacity .5. Progress
animates transform scaleX 300 ms.

---

## 5. Motion

```ts
EASE_OUT = [0.22, 1, 0.36, 1]
SPRING_UI      = { spring, bounce: 0, duration: 0.28 }
SPRING_SURFACE = { spring, bounce: 0, duration: 0.32 }
SPRING_POPOVER = { spring, bounce: 0, duration: 0.24 }
FADE_FAST      = { duration: 0.14, ease: EASE_OUT }
PANEL_TRANSITION      = { duration: 0.22, ease: EASE_OUT }
PANEL_EXIT_TRANSITION = { duration: 0.16, ease: EASE_OUT }
WINDOW_ENTER = 0.22 EASE_OUT; WINDOW_EXIT = 0.16 EASE_OUT
```

Critically damped mapping for Rust: ω = 2π/duration; k = ω²; c = 2ω.
UI 22.44 / 503.5 / 44.9; surface 19.63 / 385.4 / 39.3; popover 26.18 / 685.4 /
52.4. Integrate semi-implicit at 120–240 Hz or use the closed form.

Framer variants:
- Bar: opacity 0→1, y 24→0, scale .97→1 (spring surface); exit opacity 0,
  y 18, scale .98 (0.16).
- Update banner / popover: opacity 0→1, y 8→0, scale .98→1.
- Panel: opacity 0→1, y 6→0, height 0→measured (0.22; exit 0.16).
- Surface swap: fade 0→1 (0.14).
- Search width 32↔280 (spring UI).
- Submit: opacity 0→1 scale .9→1; icon .7→1; tap .94.
- Image panel / popups: opacity 0→1, scale .96→1, y 10→0.
- Terminal height 0.24 EASE_OUT; panel width/opacity spring surface.
- Settings window: scale .96→1, y 8→0, 0.22/0.16.
- Modal card: y 10→0 scale .98→1 (popover); backdrop fade .14.
- Rows: y −4→0 (spring UI); XP toast y 10→0 scale .96→1.
- Workflow success scale [1,1.02,1] 0.4 s; error shake x [0,−3,3,−2,2,0] .3 s.
- Typing dots y 2→0/−2 .14 s.

CSS keyframes:
- chat message enter 180 ms `cubic-bezier(.22,1,.36,1)`, y 4→0.
- typing dot 1.1 s ease-in-out infinite, opacity .28→.85, delays 0/.14/.28.
- shimmer 1.5 s, background-position 200%→−200%, gradient n-50 .2/.5/.2.
- blink 1 s step-end. thinking pulse 1.4 s .35→.95.
- surface panel fade 120 ms; rise 140 ms y6 scale .995; surface enter 180 ms y2.
- spin 1 s linear; pulse 2 s.

Transitions: pressable 140 ms; thinking chevron 160 ms; code buttons 150 ms;
toggle 200 ms; select chevron 200 ms; chart opacity 160 ms; Excalidraw height
200 ms; terminal bg 200 ms; conversation row 150 ms; texture 200 ms.

Reduced motion: skip transforms/layout, keep opacity; disable shimmer/blink/
typing/panel animations; static dot-matrix frame.

---

## 6. Icons, assets, texture

All icons are inline SVG components (no library): `ui/icons.tsx` 24,
`settings/icons.tsx` 16 + 2 window controls, `code/icons.tsx` 9,
`paste/PasteIcons.tsx` 11, `ui/brands.tsx` 4, plus local inline icons. Sizes
10–22, stroke 1.5–2.5, `currentColor`, round caps/joins; solid icons use fill.

Raster: tray light/dark 256×256 PNG (32×32 @2x render); activity dot radius 4 pt
colors blue #3B82F6, amber #F59E0B, green #22C55E, red #EF4444; recording badge
top-right red. App icons ico/icns. No other raster assets.

Gradients: 135° theme gradient on every panel; preview 135°; light terminal
165° scrim; XP bar 90° level→level/.65. Noise: 140×140 fractal tile, soft-light.
Glows only timeline marker and audio thumb (`0 0 0 2/3px accent-soft`).

Dot matrix: 10 rows, 4 px pitch, radius 1.2, cell `min(4, h/10)`, columns
`max(2, floor(w/4))`, edge insets 30/40, fade 64, intro 280 ms sweep + 320 ms
dots = 600; attack 60 ms, release 270 ms, gain 9; 32 alpha levels; curve
`.6 sin(5xd+2.1t)+.3 sin(11xd−3.3t)+.15 sin(23xd+5t)`; amplitude
`(.07+.95*level)*sin(πx)*.85`; alpha buckets; min alpha .004.

---

## 7. Renderer map

```
root (transparent, items-end, pb 20)
├─ command-bar motion (750, column, pad-bottom 78)
│  ├─ update banner (750/wide)
│  ├─ panel (chat | code | notes | paste)  ← measured, 300 / expanded
│  └─ absolute bottom bar (750, gradient, p 8)
│     ├─ instruction picker (z40) / launcher (z40) / module popup (z30)
│     ├─ image panel (280, bottom-full right)
│     ├─ settings 32 / input 18px / voice 32 / submit 32 / images / module buttons
├─ terminal host (absolute, bottom 98, height body+80, z20)
├─ confirm delete / onboarding / code permissions / terminal approval
```

Settings: titlebar 40 → body flex → sidebar 256 + main p32 (eyebrow, 24px title,
tab content). `isFullSurface` (paste/notes) hides the bar entirely. `isWide`
adds the 240 rail and widens panels; `isExpanded` grows body heights.

---

## 8. Fidelity checklist (acceptance)

1. Transparent root; only bar/panels paint.
2. Main window ≥800×520 and 80% of work area; bottom margin 48.
3. Bar 750×70, radius 16, border white/10, pad 8.
4. Bar grows upward; reserve 78; top offset 98.
5. Input 18/28, caret accent, 4 lines max (136) then scroll.
6. Toolbar 32×32 radius 8 mb 10; submit mr 4.
7. Pin active accent border/bg/text; idle white/10 + neutral-400.
8. Hover border white/20 + bg white/10; none when disabled.
9. Submit appears with text/busy; scale .9→1; tap .94; icon .7→1.
10. Voice replaces input with dot matrix, bar height unchanged.
11. Dot matrix: 10 rows, 4 pitch, 1.2 dots, 600 ms assembly, 60/270 ms envelope.
12. 135° gradient on every panel.
13. Grain 140×140 at ≤.22, soft-light dark / normal light.
14. Chat body 300 / `max(300, vh−210)`.
15. Gap 12; bubble radius 16, pad 12×8, 13/1.625, border 1.
16. User right 78%; assistant 78% or full with parts/wide.
17. Only latest row enters (180 ms y4).
18. Typing dots 5×5 gap 4, 1.1 s, opacity .28→.85.
19. Reasoning 12/1.5, rule 2 px 12% fg, pad-left 14.
20. Streaming title shimmer 200% 1.5 s; reduced motion plain.
21. Chevron 90° 160 ms; cursor blink 1 s step-end.
22. Tool rows `auto 1fr` gap 6, 12 px; result 120 max, 11 mono.
23. Sources 11 px radius 8, count 18×18 accent, list 200 max.
24. Markdown sizes 13/18/16/15, p 6, list indent 18.
25. Inline code 12 radius 6; block 12 radius 12, header 11 tracking .08em.
26. Copy/send 24×24 radius 6; sent success-400.
27. Meta 11 px mt 6, ` · ` separator.
28. Wide rail 240 + gap 12, column cap 800.
29. History 320, 85% black, blur 24.
30. Search 32→280 spring .28, count 11 tabular.
31. Code body 300/`max(300,vh−210)`; sidebars 208/256.
32. Terminal body+80; xterm 13/1.2 fg #e6e6e6 transparent.
33. Terminal rail 30% 300–420.
34. Light terminal 165° scrim.
35. Notes body radius 12 n-950/20; list 290; AI 330.
36. Notes headings 22/19/16/14/12; line-height 1.7.
37. Paste list 320; tiles 32; selected white/6 ring.
38. Paste detail px 20.
39. Settings radius 12, border neutral-800/85.
40. Settings titlebar 40, label 12; mac inset 76.
41. Sidebar 256 p 16 bg neutral-950/85.
42. Active item neutral-700/800/100 + 6 accent dot.
43. Main p 32; eyebrow 12; title 24/600.
44. Card radius 16 neutral-800 neutral-900/70 p 20.
45. Toggle 28×48, knob 24, translate 2→20, 200 ms.
46. Kbd 20 min radius 5 white/15 border.
47. Backdrop z100 black/60; contained black/45 radius 16.
48. Modal enter y10 scale .98 .24; backdrop .14.
49. Confirm max-w-sm; danger red tint.
50. Popup widths 320/360/460.
51. Launcher accent bar 2 px inset 6; footer 10 uppercase.
52. XP toast bottom 4 pill.
53. Focus ring 2 px ui-fg/70 offset 2.
54. Primary accent/on-accent, hover 1.06, disabled .5.
55. Press .96 (140 ms); soft .995 + 8% fill.
56. Progress scaleX 300 ms.
57. z: 20 < 30 < 40 < 50 < 90 < 100.
58. Light mode inverts neutral ramp; 100 remains primary.
59. Light semantic ramps reversed.
60. Reduced motion respected.

Hard-native effects and techniques: backdrop blur → offscreen blur pass or OS
material (source avoids vibrancy); gradient text → text mask + animated gradient;
grain → pre-baked tile + soft-light blend; rounded border + gradient + noise →
SDF rounded rect with analytic AA and clipped noise; measured height → clip rect
animation; spring → closed-form critically damped; xterm → GPU glyph grid;
charts → native path renderer using `--ui-series-*`; dot matrix → instanced quads
or alpha-bucket sprites.
