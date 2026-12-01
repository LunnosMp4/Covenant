# 04 — UX Flows Audit (Renderer)

Status: complete · Scope: `src/renderer/src` (plus the main-process values that drive renderer behaviour)
Purpose: a native Rust UI must reproduce every user-visible interaction, state machine and timing below.
All line references are to the Electron sources at the time of audit; numbers are exact unless marked "~".

Conventions:

- "Bar" = the command bar composer (`contentEditable`, 750 px wide, bottom-anchored).
- "Surface" = the panel above the bar: `chat`, `code`, `paste`, `notes`.
- "Popup" = anchored panel above the bar: `workflow`, `settings` (model & effort), `tasks`.
- IPC channel names are the renderer-facing ones; a Rust port can map them 1:1 to its own bus.
- No sound effects exist anywhere in the renderer (verified: no `Audio`, `playSound` or beep call in
  `src/renderer`). Feedback is visual + tray/notification only.

---

## 1. Surface map

### 1.1 Window roots (hash routing)

`src/renderer/src/main.tsx:7-42` picks exactly one root from `window.location.hash`, lower-cased:

| Hash prefix | Root | Bundle | Notes |
|---|---|---|---|
| `#settings` or `#/settings` | `Settings` | lazy | `?tab=<id>` selects the initial tab |
| `#ui-lab` | `UiLab` (`ui/surface/UiLab.tsx`) | lazy | dev-only visual lab, no IPC shell |
| anything else (empty) | `App` | lazy | the command window |

`data-window="settings|main|lab"` is written on `<html>` and `<body>` before the root mounts.
`MotionConfig reducedMotion="user"` wraps every root: with OS "reduce motion", transforms/layout
animations are skipped, opacity/colour feedback is kept. StrictMode is development-only.

The settings window is a **separate native window** (1024×576, centered on the cursor display —
`src/main/windows/index.ts:45-46,132-136`), not a routing state of the main window.

### 1.2 The main command window

Native geometry (`src/main/windows/index.ts:42-116`): width = max(800, 80 % of work area), height =
max(520, 80 % of work area), bottom margin 48 px, repositioned under the cursor display on **every**
show. The native window never resizes with content; the renderer simulates growth (see §6.6).

Root layout (`App.tsx:2980-2986`): full-viewport flex, items-end, justify-center, `pb-5` (20 px),
transparent background, `select-none`, click handler = `handleOverlayClick`, key capture =
`handleRootKeyDownCapture`.

Renderer state that defines what is on screen:

| State | Type | Meaning |
|---|---|---|
| `mode` | `'ai' \| 'terminal'` | AI mode or terminal mode |
| `activeSurface` | `null \| 'chat' \| 'code' \| 'paste' \| 'notes'` | panel above the bar (AI mode only) |
| `activePopup` | `null \| 'workflow' \| 'settings' \| 'tasks'` | anchored popup (AI mode only) |
| `isExpanded` / `isWide` | boolean | vertical expansion / horizontal (wide) expansion |
| `visible` / `isAppVisible` / `enterReady` | boolean | show/hide animation + two-phase entry |
| `isHistoryOpen`, `showImagePanel`, `searchOpen` | boolean | local overlays |
| `showOnboarding` | boolean | first-run modal |

Derived flags: `isChatOpen`, `isCodeOpen`, `isNotesOpen`, `isFullSurface` (paste or notes),
`isWideChat = activeSurface==='chat' && isWide && mode==='ai'`, `barBusy = isCodeOpen ?
code.stream.busy : isLoading`.

### 1.3 Surface table

| Surface | How it is entered | How it is left | Geometry | Lazy chunk |
|---|---|---|---|---|
| Bar only | default; `applyView('bar')`; Esc; overlay click | — | 750 px, reserved 78 px column footprint | eager |
| Chat | send a prompt; `applyView('chat')` (Open Last Conversation, default `Ctrl+Alt+Space`); select conversation; Ctrl+Tab with history; surface toggle | Esc (close window), new chat, delete active conversation, switch mode | 750 px (wide: viewport−80, min 750; sidebar 240 + gap 12 + column max 800) | `ChatTranscript` |
| Code | `applyView('code')` (default `Alt+C`); header/notes button not needed | Esc closes whole window; shortcut repeat closes | same as chat | `CodePanel` |
| Paste | `applyView('paste')` (default `Alt+V`, only registered when Paste Manager enabled) | Esc hides window; copy hides window | full-bleed (`isFullSurface`) → bar hidden; height = surfaceBody + 80 | `PasteSurface` |
| Notes | `applyView('notes')` (default `Alt+N`); Notes bar button | Esc (own handler hides window) | forced `isExpanded && isWide`; height = max(fullSurface, viewport−80−banner) | `NotesSurface` |
| Terminal | `applyView('terminal')` (default `Alt+T`); Tab in AI mode; click composer while in terminal | Tab back to AI; Esc in terminal; shortcut repeat closes | floats above bar; width 750 / viewport−80; height body+80 | `TerminalView` (stays mounted) |
| Workflow popup | Workflows bar button | click outside, Esc, select | 460 px, anchored right (or left for settings) | eager |
| Model popup | Settings (gear) bar button | click outside, Esc | 320 px, anchored left | eager |
| Tasks popup | Tasks bar button / `Alt+L` | click outside, Esc | 360 px, anchored right | eager |
| Settings window | tray menu "Settings"; `window.openSettings(tab)` from the Code CTA and the workflow/popup "Add new…" | its own close button / IPC | separate 1024×576 window (min 800×450, 16:9, frameless except macOS traffic lights) | per-tab chunks |
| UI lab | `#ui-lab` hash | — | full page | `UiLab` |

### 1.4 View application (`applyView`, App.tsx:332-368)

| Requested view | Effects |
|---|---|
| `terminal` | remember current non-terminal conversation in `lastNonTerminalConversationRef`; `hasInitializedTerminal=true`; `mode='terminal'`; popup closed |
| `chat` | `mode='ai'`; resume `activeConversation ?? conversations[0]`; surface `chat` |
| `code` | `mode='ai'`; surface `code` |
| `paste` | `mode='ai'`; surface `paste` |
| `notes` | `mode='ai'`; surface `notes`; `isExpanded=true`; `isWide=true` |
| `tasks` | `mode='ai'`; surface `null`; popup `tasks` |
| `bar` / `popup` | `mode='ai'`; surface `null` |

`currentView` reported to main (`report-view`) in this precedence: terminal → tasks → any popup
(`'popup'`) → chat → code → paste → notes → `bar` (App.tsx:372-385). Main uses it to decide
"same view ⇒ close" vs "different view ⇒ switch" (`requestView`, windows/index.ts:577-592).

### 1.5 Mode and surface invariants

- Popups only open in AI mode (`togglePopup` returns early when `mode!=='terminal'`).
- `applyView` and `toggleMode` both close any popup.
- Terminal mode keeps the chat rail only in wide+expanded (`isExpanded && isWide`).
- Notes forces both expansion axes; leaving notes for chat/bar resets `isWide` (App.tsx:778-785).
- The terminal host is mounted once `hasInitializedTerminal || mode==='terminal'` and **never
  unmounted on hide**, so scrollback survives; its content is only interactive and visible when
  `mode==='terminal' && visible` (App.tsx:3792-3869).
- Full-bleed surfaces (paste/notes) hide the bar entirely (`!isFullSurface` guard); chat/code keep it.
- Blur-to-hide (main process): the window hides on `blur` **only when** it is visible, not pinned, not
  voice-recording, and no paste "Save image" dialog is open. Pinning is therefore the only way to keep
  the bar on screen across focus changes (`Alt+P` or the pin button).
- The settings window's first tab comes from the hash (`#settings?tab=<id>`), later requests use
  `navigate-settings-tab`; restoring a minimized window replays the entry animation.

### 1.6 Two-phase show/hide (native ↔ renderer)

| Phase | Main | Renderer |
|---|---|---|
| show | `setBounds(layout)`, send `toggle-visibility(true, view, 'prepare')`, wait for ready (timeout **160 ms**), `show()+focus()`, send `(…, 'animate')` | `visible=true`, `enterReady=false`, apply view; layout effect calls `notifyReadyToShow()` once the hidden entry frame committed; on `animate` sets `enterReady=true` |
| hide | send `toggle-visibility(false)`, arm **700 ms** safety timer, `completeHide()` | plays exit (0.16 s), `AnimatePresence.onExitComplete` clears input/surfaces/mode and calls `notifyExitComplete()` |

`RENDERER_READY_TIMEOUT_MS=160`, `RENDERER_EXIT_TIMEOUT_MS=700` (`windows/index.ts:49-50`).

---

## 2. State machines

### 2.1 Command bar

States (implicit, not a single reducer):

| State | Condition | Visible affordances |
|---|---|---|
| `empty` | `query=''`, no attachments, no busy | placeholder, mic, settings |
| `typing` | `query.trim() !== ''` | submit button appears; launcher may appear |
| `mention` | AI mode, `@query` at caret, no popup, not dismissed | InstructionPicker above bar; Tab applies |
| `launcher` | AI mode, no chat/code/popup/mention, query non-empty, ≥1 match | LauncherResults above bar |
| `loading` (AI) | `isLoading` | stop button replaces send; spinner in assistant row (typing dots) |
| `streaming` | `activeStreamId !== null` | stop button; live markdown; stop persists on hide |
| `busy` (Code) | `code.stream.busy` | stop button calls `code.stop()` |
| `error` | error text appended to the assistant message | message content `Error: …`; bar returns to `typing` |

Transitions:

| From | Trigger | Guard | Side effects | To |
|---|---|---|---|---|
| any | `Enter` (no Shift, not composing) | — | if code surface → `handleCodeSubmit()`; else `handleSubmit()` | loading/streaming |
| any | `Shift+Enter` | not composing | browser inserts line break; `onInput` refreshes `query` | typing |
| typing | input event | — | clears empty block markup, `setQuery(getEditableText())`, mention sync | typing |
| any | `Escape` | image panel open | closes image panel | previous |
| any | `Escape` | history open | closes history | previous |
| any | `Escape` | popup open | closes popup | previous |
| any | `Escape` (composer) | none of the above | `handleClose()` (mode→ai, hide window, unpin) | hidden |
| mention | `Tab` / `Enter` | item selected | inserts chip, sets conversation system prompt, focuses input at 0 ms | typing |
| mention | `Esc` | — | dismiss until query changes | typing |
| launcher | `ArrowUp/Down` | — | wrap selection | launcher |
| launcher | `Enter` | — | app: dismiss, launch, hide on success; AI row: submit | hidden/loading |
| launcher | `Esc` | — | `launcherDismissed=true` (bar stays, user can still send to AI) | typing |
| typing | submit success | — | new/updated conversation, title generated async | streaming |
| streaming | `done` | conversation still active | persist, clear stream, optional 900 ms reasoning collapse | typing |
| streaming | `error` event | — | content overwritten with error, stream cleared | typing |
| streaming | stop click / `handleCancel` | stream id present | IPC cancel; main emits `done{stopped:true}` | typing |

`handleSubmit` guards: `!rawPrompt || isLoading` returns immediately (App.tsx:1952-1954).
New-conversation rule: `forceNewConversationRef || (terminalLinked ? !activeMatchesLink : !isChatOpen)`.
A new conversation inherits a system prompt only if the composer holds an `@` chip
(`resolveSubmitSystemPrompt`).

Close path (`handleClose`, App.tsx:1021-1030): popup null → mode ai → visible false → pinned false →
`setPinned(false)` → `hideWindow()`. On exit-complete: clear input, collapse both axes, clear Alt
state, clear loading **only if no active stream**, surface null, history closed, mode ai, popup null.

### 2.2 Chat streaming lifecycle

| Step | Trigger | Renderer action | Persistence |
|---|---|---|---|
| 1 submit | Enter / send / surface action / launcher AI / paste-manager handoff | append user message; `normalizeMessageOrder`; open chat (unless terminal); close history; clear composer; `isLoading=true` | save conversation immediately (upsert + persist) |
| 2 placeholder | before IPC | append empty assistant message; claim `activeStreamMessageId`/`ConversationId`; `streamBuffer={content:'',reasoning:''}` | upsert |
| 3 negotiate | `chat.askCovenantStream(messages, {terminalSessionId?, conversationId})` | awaits `{id}`; restores `isLoading` (window may have hidden mid-negotiation) and sets all stream refs + `keepLoading=true` | — |
| 4 delta | `covenant:chat-stream-event` with `type:'content'` | append delta to message content and stream buffer | not persisted until done |
| 5 reasoning start | `reasoning-start` | `thinkingOpenById[messageId]=true` | — |
| 6 reasoning title | `reasoning-title` | set `reasoningTitle` | — |
| 7 reasoning delta | `reasoning-delta` | append to `message.reasoning` and to last `reasoning` step (new step if last is another type) | — |
| 8 sources | `sources` | attach `message.sources`; mark matching `web_search` step done (by `itemId`, else last `searching`) | — |
| 9 tool start | `tool-start` | `ui` → ignored; `web_search` → push searching step; `mcp`/`terminal` → push running tool step (terminal labels `Terminal › run/read/state`) | — |
| 10 tool query | `tool-query` | fill step query if empty | — |
| 11 tool result | `tool-result` | status running/done/error + content | — |
| 12 visual | `ui-surface` | warm `SurfaceRenderer` chunk; append part (replace same surface id), cap 3 (`UI_LIMITS.maxSurfacesPerAnswer`) | — |
| 13 error | `error` | content ← `Error: …`; loading false; clear stream refs; close reasoning; clear buffer | NOT persisted |
| 14 done | `done` | copy buffered content/reasoning; attach usage, model, stopped; `markSurfacesReady`; close stale searching/running steps; persist; clear loading/stream; optional auto-collapse timer **900 ms** | save + upsert |
| 15 cancel | stop button (or the same button in Code busy state, which targets Code instead) | `chat.cancelStream(streamId)` | main aborts → `done{stopped:true}` |

Delta cadence: main coalesces `content` and `reasoning-delta` per **50 ms**
(`STREAM_DELTA_FLUSH_MS`, `src/main/ipc/chat.ts:46`); every non-delta event flushes pending text
first, preserving order (`deltaSender.ts:59-79`). Effective renderer commit rate ≈ 20/s.

Mid-hide behaviour: `AnimatePresence.onExitComplete` keeps `isLoading` when
`activeStreamIdRef.current` is set; a stream that finishes while hidden still writes to
`activeConversationRef.current` only if ids match (otherwise it is discarded from the UI but the
buffered content is lost — a known limitation to preserve or improve deliberately).

Title generation: fire-and-forget `generateConversationTitle(prompt, id)`; result trimmed and
truncated to `MAX_CONVERSATION_TITLE_LENGTH=48`; fallback title = first line truncated to 45 + `...`
(`createConversationTitle`). Failure keeps the fallback.

Normalize order: stable sort by `createdAt`, ties broken by role order `system < user < assistant`.

### 2.3 Attachment flow

| State | Trigger | Result |
|---|---|---|
| empty | — | image button hidden |
| has images | clipboard paste of `image/png`, `image/jpeg`, `image/webp`, `image/gif`, or (no file picker in bar) | FileReader → data URL; appended `{id: uuid, base64, fileName, mimeType}`; cap **10** (`MAX_ATTACHED_IMAGES`), extras silently dropped |
| panel closed | image button click | badge count on the icon |
| panel open | image button click / click outside / Esc | 280 px popover above the bar (`bottom-full right-0 mb-3`), header "Attachments (n)", list max height 240 px, each row 40 px thumb + name + remove |
| remove | X on a row | filter by id |
| send | submit | images copied into the message (`base64`, `fileName`, `mimeType`); composer images cleared; message renders "N image(s)" meta under the user text |

Pasted text: if ≤5 lines **and** ≤300 chars → `execCommand('insertText')` inline; otherwise a
non-editable chip `[Pasted ~N lines]` is inserted and the full text is kept in
`pasteBlocksRef` (`Map<uuid, text>`); `getFullPrompt()` substitutes the block when submitting.
Backspace/Delete with a collapsed caret adjacent to a chip removes both chip and map entry.

### 2.4 Instruction mention (`@`) flow

Detection (`parseMentionTrigger`): regex `/(^|\s)@([^\s@]*)$/` on the text node before the caret.
Mentions close at the first space; `foo@bar` never matches.

| State | Trigger | Result |
|---|---|---|
| hidden | no trigger, or mode terminal, or code surface, or popup open | picker absent |
| visible | trigger present, not dismissed, (`items>0` or no instructions saved) | picker lists `filterInstructionMentions` (empty query = saved order; else title score, content score ×0.6, title tiebreak); index reset on query/start change |
| navigate | ↑/↓ wraps; Shift+Tab wraps backwards | highlighted row |
| apply | Tab or Enter with selection | replaces trigger with a `contenteditable=false` chip `@Title` + NBSP; removes any previous chip; sets `selectedSystemPrompt`; re-serializes query; refocus at 0 ms; closes picker |
| empty list | Tab/Enter | dismisses picker |
| dismiss | Esc, or click/typing changes query | dismissed until query changes; Escape sets `instructionMentionDismissed` |
| remove | Backspace at chip start, or X in chat header | chip removed; conversation system prompt cleared |

Selecting an instruction from the **bare bar** prepares the next conversation only; while chat is
open it also persists the new `systemPrompt` on the active conversation.

### 2.5 Voice input flow

`useVoiceInput` (`app/hooks/useVoiceInput.ts`), states `idle | recording | transcribing | error`:

| Transition | Trigger | Side effects |
|---|---|---|
| idle→recording | mic click | bump session counter; state recording **before** awaiting device; tray mic badge on; `getUserMedia({audio:true})`; `MediaRecorder(audio/webm;codecs=opus).start(250)`; bar swaps composer for the dot-matrix visualiser (same height 52 px) |
| recording→transcribing | mic click (stop) | `recorder.stop()`; tracks stopped; `onstop` builds `audio/webm` blob → `voice.transcribe(buffer)`; state transcribing (spinner, button disabled) |
| transcribing→idle | transcript resolves | trimmed text appended to composer with a leading space if text exists; `query` refreshed; focus after **50 ms** |
| transcribing→error | transcription rejects | red mic for **400 ms**, then idle |
| any→idle | getUserMedia rejects | stop tracks, tray off, error for **400 ms** |
| recording→idle | tray "Stop voice recording" (`voice.onStopRequest`) or unmount | same stop path; unmount also releases tracks |
| recording (device still opening) | stop pressed before recorder exists | no transcription, tray off, idle |

Guard: `toggleRecording` is a no-op while transcribing. Stale `getUserMedia` results are dropped via
the session counter. The visualiser (`VoiceDotMatrix` + `dotMatrix.ts`) is a 10-row LED grid, pitch
4 px, attack τ 0.06 s, release τ 0.27 s, level gain 9, intro sweep 280 ms + dot rise 320 ms = 600 ms
total, reduced-motion static frame at level 0.25.

### 2.6 Launcher (application search + AI fallback)

| State | Condition |
|---|---|
| hidden | mode ≠ ai, chat/code open, popup open, mention open, dismissed, empty query, 0 results |
| visible | up to **6** ranked installed apps (`rankLauncherItems(..., 6)`, `MIN_MATCH_SCORE=120`) |

Ranking: exact 1200; prefix 1000 − length delta (≤100); word-boundary substring 800 − index;
substring 600 − index; subsequence 200 − 2·gaps − length delta, floor 60. Executable name ×0.95,
aliases ×0.9. Ties: title localeCompare. Selection resets to 0 on every query change and is clamped
when the list shrinks. Icons load lazily per app path and are cached in `launcherIcons`.

Actions: Enter/click app → dismiss, `launchApp(path, args)`, on success `handleClose()`, on failure
append an assistant error message and keep the window; Enter/click AI row (when present) → submit
the query. Esc dismisses the launcher without sending. Footer advertises ↑↓ navigate, ↵ open,
Esc "ask AI" (Esc only closes the launcher; the query remains).

### 2.7 Workflow execution

| State | Trigger | UI |
|---|---|---|
| idle | — | neutral card, "Idle" |
| running | click card / Enter | amber card, spinner, "Show/Hide Logs" appears, logs cleared |
| success | `onWorkflowStatusUpdate{status:'success'}` | emerald card, pop 1→1.02→1 over 0.4 s; auto-reset to idle after **3000 ms**; logs panel closed on reset |
| error | status `error`, or `executeWorkflow` resolves `{success:false}`, or promise rejects | red card, shake 0.3 s, error line appended, logs auto-open |
| logs | Show Logs toggle | collapsed height animation 0.2 s, max height 128 px, logs capped at `MAX_WORKFLOW_LOG_LINES=200`, each line prefixed `[STDOUT|STDERR|ERROR]` |

Starting a run clears any pending success-reset timer for that workflow. Workflow selection does not
close the workflow popup (so logs stay visible); it refocuses the composer after 40 ms.

### 2.8 Task creation / completion

| Step | Trigger | Result |
|---|---|---|
| create | Enter in "Add a task…" or + button (disabled when blank) | input cleared; optimistic list from `addTask` with heuristic tier |
| evaluate | main: if an AI key exists | task carries `evaluating:true` and a heuristic reward; async refinement broadcasts `tasks-updated`; shimmer "Evaluating…" replaced by `TIER · +XP` and `~N m` |
| no key / failure | main | `evaluating:false`, heuristic tier stays |
| toggle | checkbox | strikethrough; no XP yet (XP is awarded on clear) |
| reorder | HTML5 drag from grip handle, drop on another row | array move, persisted order; dragged row 40 % opacity, target tinted |
| delete | trash (hover-visible) | removed immediately |
| clear completed | "Clear completed" (visible when ≥1 done) | completed removed; XP toast for **2800 ms** if count > 0 |

XP maths: `xpForLevel(L)=floor(100·L^1.45)`; tier ranges TRIVIAL 15-30, EASY 35-70, MEDIUM 75-150,
HARD 160-300, EPIC 320-500; streak bonus = +2 % per streak day capped at +20 %; rank titles from
level 1 Novice → 40 Grandmaster. Progress bar = `currentXP / (xpForLevel(L+1)-xpForLevel(L))`.

### 2.9 Meeting recording

Status enum: `idle | starting | recording | finalizing | transcribing | summarizing | completed | error`
(`notes/useMeetingRecorder.ts:5-13`).

| Transition | Trigger | Side effects |
|---|---|---|
| idle→starting | "Meet"/"Record meeting", or Notes popup "New meeting" | guard if already starting/recording; reset discard flag; capture microphone **and optionally system audio** (display-media request issued before awaiting the mic so user activation stays valid); merged through `AudioContext` (gain 0.8, analyser fft 512, smoothing 0.75) |
| starting→recording | main `notes.meeting.start` returns note | note selected; `noteId`, timer; segment #0 starts; tray mic badge; tick interval **250 ms** (elapsed + byte level ×3.2 clamped 1) |
| recording→recording | every **5 min** (`MEETING_SEGMENT_MS`) | recorder stops, segment uploaded, next segment starts with index+1 |
| recording→finalizing | "Stop & recap" or tray "Stop meeting recording" | level 0; timers cleared; waits for the in-flight segment; tracks stopped; tray off |
| finalizing→transcribing | segment flushed | `notes.meeting.finish({noteId,durationMs})` |
| transcribing→completed/error | finish resolves | status from note; transcript copied; error surfaced |
| completed→summarizing | transcript non-empty | `summarizeMeeting(note.id)`; status summarizing |
| summarizing→completed/error | summarize resolves | recap written by main; meeting event also pushes `recap-done` which selects the Recap tab |
| recording→(deleted) | "Discard" | discard flag set, current segment dropped, `notes.meeting.cancel(noteId)`, state reset to idle; note deleted by main |
| any | tray stop when no renderer | main clears badge after **4000 ms** fallback |
| error | mic/display permission failure, finish failure, bad note | error message in panel; "Retry transcription" offered when segments exist |

Stale "recording" status without an active recorder is presented as an error ("Recording is no
longer active."). Live transcript hint says "updated every few minutes"; segments every 5 min.

### 2.10 Code (Covenant Code / OpenCode) session lifecycle

Owned by `useCodeSession` (1032 lines); the surface only renders.

| State | Condition | UI |
|---|---|---|
| disabled | `enable()` not yet called | nothing; runtime starts only when the surface opens (`activeSurface==='code'`) |
| runtime-progress | `progress` event with phase ≠ ready | `CodeRuntimeStatus` full-panel progress card + Retry |
| ready, no key | `status.hasApiKey === false` | CTA "Add your OpenCode Go API key in Settings → Code" + Open settings |
| ready, no project | projects empty for active connection | CTA "Add folder" (local picker or SFTP browser) |
| ready, no session | project present | CTA "New session" |
| session | active session chosen | transcript + composer |
| streaming | `stream.busy` | stop button in bar, "Working…" row until first content, live text/reasoning/tools/notes |
| permission | `permission` event | modal stacked per request; backdrop click does nothing; Deny / Always allow / Allow once |
| form | `form` event for the active session | `CodeQuestionCard` inline (chips, custom entries, Skip/Send) |
| reverted | `activeSession.revert.messageID` | transcript hides ids ≥ boundary; amber "Reverted to this point · Redo" pill |
| error | any failing API | red banner with dismiss X |

Session transitions:

- **create**: requires project; records model (`provider/id` + variant) and agent; clears
  transcript/stream/usage/cost/diffs/permissions/forms; prepends to session list.
- **select**: clears stream/usage/cost/permissions/forms; loads transcript + diff + permissions +
  forms in parallel; restores usage from the last transcript item that carries it; adopts the
  session's model/variant/agent.
- **submit**: trims text; auto-creates a session when none; appends optimistic user item; clears a
  staged revert locally; sets `stream.busy`; `code.prompt`; swaps the local temp id for the server
  `userMessageId`; failure sets `stream.error` and `busy:false`.
- **stop**: `code.interrupt(sessionId)` then `busy:false`.
- **restore**: confirmation modal → `stageRevert` → transcript reload → the reverted prompt is
  handed back as `restoreDraft` and the **bar is prefilled and focused** (`App.tsx:522-527`).
- **redo**: `clearRevert` → reload.
- **switch connection**: full reset (projects/sessions/transcript/diffs/permissions/forms/usage) then
  re-`enable()` against the new machine.
- **delete session**: removes it; if active, clears transcript/diffs/stream.
- **diff refresh**: debounced **600 ms** after file-edited/tool-success/tool-failed/`done`.
- **mode toggle** (`toggleMode`): cycles primary agents (build↔plan) only when ≥2; also exposed via
  global `Alt+M` while the surface is open; plan bubbles render dashed amber.
- **activity ack**: while the Code surface is visible, `code.ackActivity()` clears the tray badge.

### 2.11 Terminal session lifecycle

| State | Trigger | Behaviour |
|---|---|---|
| uninitialized | app start | host not mounted |
| mounting | first `applyView('terminal')` or Tab | `hasInitializedTerminal=true`; host animates in |
| rehydrate | terminal becomes active with no local tabs | `terminal.listSessions()`; each session gets its own xterm, seeded with `read(sessionId, 400)` lines; first session selected |
| fresh | no existing sessions | `startTerminal()`; tab labelled by shell basename |
| new tab | + button | `startTerminal({cols,rows})` copied from active terminal; new xterm; switched |
| switch | tab click | show that host, hide others, focus, `reportActiveSession`, notify App |
| exit | `terminal:exit` | tab marked dead (`line-through`, `(dead)`), active terminal appends `[terminal exited with code N]` |
| close tab | X (only when >1 tab) | kill PTY, dispose xterm, remove host; next tab = min(index, last) |
| linked conversation | active session id changes in terminal mode | active conversation = conversation whose `terminalSessionId` matches, else null; stream/sources cleared |
| approval | main `terminal:approval-request` | modal blocks until Deny / Always allow / Allow once; no backdrop dismissal |

Terminal options: xterm 10000 scrollback, fontSize 13, lineHeight 1.2, transparent background,
`convertEol`, blinking cursor. PTY keystrokes go through `typeInput` (fire-and-forget). Resize is
debounced **90 ms** through a `ResizeObserver`; initial fit on the next animation frame. Terminal
font changes apply live and refit.

### 2.12 Paste capture flow (renderer side)

`PasteSurface` list lifecycle: load on mount + on `paste:changed`; on activation (`active` flips
true) reset query, reload, focus search at 0 ms. Selection: first filtered item when none/invalid;
detail loads on selection and again whenever the list changes (so async link-title/OCR updates
appear); stale detail responses ignored. Search debounce **80 ms**; filter chips All/Text/Rich/Links/
Images/Files; scoring fields preview, link title ×1.05, search text, OCR text, URL; score > 0; sort
score desc then `createdAt` desc. Empty states: "Nothing copied yet." vs "No matches.".
Copy action (`Enter`, double-click, Copy button) writes to the clipboard **and hides the window**.
Image previews use `covenant-paste://thumb/<id>` and `covenant-paste://full/<id>` custom protocols.

### 2.13 MCP server connect flow (Settings)

1. Add server (manual or preset seed) → form.
2. Validate: name required, URL required and parseable (`new URL`), access token required when
   `accessToken`, at least one header name when `customHeaders`.
3. Save → main stores; if `active` and tool list empty, automatically refresh tools.
4. Toggle active: activating an empty-tool server triggers a refresh; failures keep the server
   active and surface `lastError` on the card.
5. "Test connection" posts `{name,url,auth,appendMcpSuffix}`; result message shown; failure also
   persists `lastError`.
6. Tool toggles and Enable all / Disable all persist per tool; filter is a case-insensitive
   substring on tool name.
7. Delete asks for confirmation (removes saved tools and credentials).

Connection chip states: `Connected` (has `lastSyncedAt`, no error), `Error` (`lastError`), `Not
synced`; relative time 5 s→"just now", <60 s→"Ns ago", <60 m→"Nm ago", <24 h→"Nh ago", else "Nd ago".

### 2.14 Notes autosave machine

| State | Trigger | Behaviour |
|---|---|---|
| clean | note loaded | no timer |
| dirty | title/content change, AI insert, pin save with drafts | debounce **650 ms** |
| saving | debounce fires or explicit flush | saves are **chained** in order; only reports clean if title+content are unchanged when the write returns |
| retry | save throws while dirty | retry after **1500 ms** if no timer pending |
| switched | select another note / back to list / new note / delete / unmount | `flushSave()` awaited before changing state |
| external update | `notes:meeting` event for the selected note | if dirty, only meeting metadata is replaced; otherwise the whole note (title/content) is reloaded and marked clean; `recap-done` switches to Recap |
| meeting tick | every 250 ms while recording | updates elapsed/level only; editor text is untouched |

Note AI panel: opens only when a note exists and (not a meeting **or** Recap tab); closes
automatically when unavailable; Esc closes the panel first, a second Esc hides the window; changing
note or closing cancels any active AI stream; Enter sends, Shift+Enter newline; "Insert into note"
inserts at the caret (or appends when no editor is mounted) and closes the panel.

---

## 3. Keyboard & mouse interactions

### 3.1 Global shortcuts (main process, OS-level)

Defaults from `src/shared/config.ts:247-257`; all are re-registrable and each is a toggle:

| Action | Default | Target view |
|---|---|---|
| Open App | `Alt+Space` | `bar` |
| Open Last Conversation | `Ctrl+Alt+Space` | `chat` |
| Open App in Terminal Mode | `Alt+T` | `terminal` |
| Open Tasks | `Alt+L` | `tasks` |
| Open Paste Manager | `Alt+V` (only if Paste Manager enabled) | `paste` |
| Open Notes & Meetings | `Alt+N` | `notes` |
| Open Covenant Code | `Alt+C` | `code` |
| Toggle Code Mode | `Alt+M` | sends `toggle-code-mode` (no-op unless Code surface open) |
| Toggle Pin | `Alt+P` | shows the window pinned if hidden, else flips pin |

Semantics (`requestView`): hidden → show on target; already on target → hide; other view → switch
without closing. Registration failures are logged and the shortcut stays unbound.

### 3.2 Root capture-phase key handling (`handleRootKeyDownCapture`)

Evaluation order (first match wins):

1. Target inside `.terminal-rail` → return (terminal assistant keeps its keys).
2. `activeSurface === 'notes'` → return (Notes owns its keys).
3. Instruction picker open and key is `Tab` → return (picker applies on Tab).
4. `mode==='ai'`, `Ctrl+F` (no Alt/Meta/Shift) → open chat if needed + open search.
5. `mode==='ai'`, history exists, `Ctrl+Tab` or `` Ctrl+` `` → toggle chat panel, close history.
6. `mode==='terminal'`, `Ctrl/Cmd+I` (no Alt/Shift) → expand both axes, focus composer after 40 ms.
7. `Tab` without Alt/Ctrl/Meta → unless focus is inside `.terminal-surface` in terminal mode, toggle
   AI↔terminal mode.
8. `Escape` in terminal mode with no popup → switch to AI and restore the last non-terminal thread.

`Alt+1` (physical `Digit1`/`Numpad1`, Alt only) is handled by a separate window-level **capture**
listener: only when a surface is open or terminal mode is active; toggles both axes; prevents
default/propagation (`App.tsx:1001-1019`).

Alt tracking: window `keydown`/`keyup` capture flag and window `blur` reset drive `isAltHeld`, which
switches `ExpandButton` to its horizontal variant.

### 3.3 Composer key precedence (`handleKeyDown`, App.tsx:2586-2740)

| Order | Key | Precondition | Action |
|---|---|---|---|
| 1 | ↑ / ↓ | instruction picker visible | move highlight with wrap |
| 2 | Tab / Shift+Tab | picker visible | apply highlighted (Tab) / move back (Shift+Tab); stop propagation |
| 3 | Enter | picker visible, not composing | apply highlighted (or dismiss if none) |
| 4 | Escape | picker visible | dismiss picker |
| 5 | ↑ / ↓ | launcher visible | move selection with wrap |
| 6 | Escape | launcher visible | dismiss launcher (query preserved) |
| 7 | Enter | launcher visible, not composing | open/launch selected item |
| 8 | Escape | image panel open → popup open → else | close one layer, else `handleClose()` |
| 9 | Enter | not composing | Shift+Enter: allow default newline; otherwise submit (Code surface → code submit) |
| 10 | Backspace/Delete | collapsed caret adjacent to paste/instruction chip | remove chip (and clear map / system prompt) without deleting a character |

IME: `compositionstart/end` gate Enter (never submit mid-composition) and mention syncing.

### 3.4 Escape layer order (whole window)

Composer handler runs first (bubbling), then the window-level listener (`App.tsx:1467-1491`) closes
image panel → history popover → popup. Notes has its own window listener: delete dialog → AI panel →
hide window. Paste surface: Esc hides window. Terminal mode: Esc returns to AI (unless a popup is
open, which is impossible in terminal mode). Modals: Esc closes only when `onClose` is provided
(permission/approval/onboarding modals deliberately have none). CustomSelect and Code menus close on
Esc via their own listeners.

### 3.5 Focus management

| Event | Delay | Target |
|---|---|---|
| window visible, AI mode | 80 ms | composer |
| after new chat | 40 ms | composer |
| terminal composer shortcut (`Ctrl+I`) | 40 ms | composer (after expand) |
| after Code restore draft | next animation frame | composer |
| after instruction apply | 0 ms | composer |
| after dictation inserts text | 50 ms | composer |
| chat search opened | 40 ms | search input |
| paste surface activated | 0 ms | paste search |
| notes surface activated | 60 ms | editor if a note is selected, else title input |
| new note created | 30 ms | title input (select all) |
| workflow picked | 40 ms | composer |
| modal mount | next animation frame | `[data-autofocus]`, else first focusable, else dialog |
| modal unmount | — | previously focused element |
| surface expand panel | immediate | panel container; restore on close |

Focus traps: `ModalOverlay` (Tab/Shift+Tab wrap, focusable selector excludes disabled and
zero-rect nodes), `SurfacePanel` (dialog focus + Esc, restores trigger). Backdrop is a portal into
`document.body`; contained modals measure `.command-surface` and re-measure on resize.

### 3.6 Mouse interactions

| Interaction | Behaviour |
|---|---|
| Root background click | popup → close popup; surface open → ignore; else hide window |
| Popup / image panel / history / select / code menus | `mousedown` outside closes; clicks inside ignore |
| Modal backdrop | `mousedown` on the backdrop closes **only if `onClose` exists**; content stops propagation |
| Expand button | click toggles vertical; Alt+click expands both from small, then toggles width; icon/label swaps while Alt is held |
| Pin button | toggles pinned; IPC `set-pinned`; unpinned on hide/exit |
| Chat header chip X | clear conversation instruction + remove composer chip |
| Message copy | visible only when finished and non-empty; 2000 ms check feedback |
| Code block | header shows language; Copy (2000 ms check); shell languages additionally Send to Terminal (2000 ms check, `terminal.sendToActiveSession`) |
| Table header | click cycles sort asc → desc → none; numeric-aware collator |
| Chart | "View data" disclosure; chart instance mounts within 400 px of viewport |
| Generated visual | "Text summary" disclosure; proposal Send/Dismiss |
| Task row | hover reveals grip + trash; drag reorders |
| Notes list row | hover/focus reveals pin + delete (always visible on active row in wide mode) |
| Conversation row | hover reveals delete; active row shows accent bar |
| Paste row | single click selects, double click copies + hides |
| Terminal tab | click switches; X stops propagation and closes when >1 |
| Audio player | click track seeks; drag scrubs via pointer capture; keyboard ←/→ ±5 s, Home/End, Space/Enter play/pause; only one segment plays at a time |
| Scrollbar | custom thin scrollbars (`chat-scrollbar`), overscroll contained in composer |

Hover tooltips (native `title` or CSS): ContextStatsDonut (token usage, cost, model/provider,
messages, in/out tokens), history/delete buttons, task grip ("Drag to reorder"), tool descriptions,
shortcut reset ("Reset to default (…)"), update buttons, Code connection/diff counts.

### 3.7 Editor keymap (Notes, CodeMirror 6)

| Key | Command |
|---|---|
| `Tab` | indent list lines by 2 spaces (no-op outside lists) |
| `Shift+Tab` | dedent up to 2 spaces |
| `Mod+B` / `Mod+I` | toggle bold `**` / italic `_` (wraps selection, unwraps if already wrapped) |
| default CodeMirror | Enter list continuation, Backspace markup deletion, undo/redo, word movement |
| toolbar | Bold, Italic, Heading, Bullet, Numbered, Inline code, Quote; `mousedown` prevented so the editor keeps selection |

### 3.8 Terminal keys

- Copy: `Ctrl+Shift+C` or `Cmd+C` (macOS, no Shift) **only when a selection exists**; the custom key
  handler returns `false` to stop xterm from also handling it.
- All other keys go to the PTY via xterm `onData`.
- Tab inside `.terminal-surface` does not toggle mode (root handler ignores it); Ctrl/Cmd+I focuses
  the linked assistant composer; Esc leaves terminal mode.

### 3.9 Modifier summary

| Modifier | Meaning |
|---|---|
| Enter | submit / confirm highlighted item |
| Shift+Enter | newline in composer and Note AI |
| Tab | apply instruction (picker); toggle AI↔terminal; indent list in editor |
| Shift+Tab | previous instruction; dedent list |
| Esc | close innermost layer, then window |
| Ctrl/Cmd+F | chat search |
| Ctrl+Tab / Ctrl+` | toggle chat panel (requires history) |
| Ctrl/Cmd+I | terminal: focus assistant composer |
| Alt (held) | ExpandButton horizontal mode |
| Alt+1 | toggle full/window size of the current surface |
| Alt+click expand | grow both axes, then toggle width |
| Ctrl/Cmd+Shift+C | terminal copy selection |

---

## 4. Chat transcript rendering rules

### 4.1 Row model

`ChatTranscript` maps `normalizeMessageOrder(messages)` to one memoised `ChatMessageRow` per message
(`chat/ChatTranscript.tsx`). There is **no author grouping**: consecutive messages by the same role
remain separate bubbles spaced by `space-y-3` (12 px). Empty transcript renders the surface-specific
empty label in 12 px neutral-500 text (`"No messages yet."` in chat, an invite sentence in the
terminal rail).

| Aspect | User | Assistant |
|---|---|---|
| Alignment | right (`justify-end`), left in full-width rail | left (`justify-start`) |
| Max width | 78 % (wide: 78 %; full-width rail: 100 %) | 78 %; 100 % in wide layout; 100 % when the bubble carries visuals |
| Bubble | `rounded-2xl border px-3 py-2 text-[13px] leading-relaxed`, preset `whitespace-pre-wrap` | same base, markdown-rendered content |
| Newest row | gets `chat-message-enter` entry animation | same |
| Selection | selectable text (`select-text`) | same |
| Images meta | "N image(s)" line with icon | — |

Wide layout adds a 240 px history rail (gap 12), the conversation column is capped at 800 px and the
assistant rows take the full column. Terminal rail uses `fullWidthBubbles` (Code-style full width).

### 4.2 Reasoning block

- Rendered only for assistant rows when there is reasoning text, at least one step, or a reasoning
  title; while streaming it is also shown when `thinkingOpenById[id]` is true.
- Header is a button: title = `reasoningTitle` trimmed or `Reasoning…`; chevron rotates when open;
  while streaming the title gets a shimmer/pulse class.
- Body order = `steps` order (reasoning paragraphs, web-search rows, tool rows interleaved). When
  there are no steps but legacy `reasoning` text exists, one paragraph. With neither, "Reasoning not
  available.".
- A `|` caret is appended to the last reasoning paragraph while streaming.
- Auto-collapse: on `done`, if the `autoCollapseReasoning` config is true, a **900 ms** timer sets
  the row closed; manually toggling within that window cancels the timer (so a user-opened block stays
  open). When the config is false, the row stays open.
- Manual toggle is per message id and survives re-renders.

### 4.3 Typing indicator

Shown only when: assistant, streaming, no reasoning block visible, content empty, no visual parts, no
sources. Three dots, `role="status"`, `aria-label="Assistant is typing"`, fade/slide 0.14 s. It
disappears the instant content, reasoning, a visual or sources arrive.

### 4.4 Tool activity cards

Reasoning-step rows (`AssistantMarkdown.tsx`):

| Step | Rendering |
|---|---|
| `web_search` | globe icon (pulses while searching); text `Searching/Searched web [via provider] for “query”`; when done and sources exist: first **3** favicon+domain chips, then `+N more` |
| `tool` | spinner while running, tool icon otherwise (red icon on error); label `serverName › name` (or plain name); query prefix "Using"; collapsed result block with content (error tone on failure) |

Code surface tool cards (`code/ToolActivity.tsx`): rows are grouped when consecutive read/search
tools ("Explored" + summary); each row expands on click only when it has details (input, output,
error, diff, metadata); edit tools show a diff header with `+additions/-deletions` and the patch.
Running rows show a spinner and `running` state; errors show `error`.

Diffs for Code are refreshed 600 ms after edit/tool/done events and are passed to both cards and the
Changes sidebar.

### 4.5 Sources

- Rendered when `message.sources.length > 0`: toggle button `Sources` + count badge.
- Expanded panel (measured collapse, 0.2 s) lists every source: favicon (28→null until loaded), title
  (falls back to formatted URL host/path), URL line; links open externally (`target="_blank"`,
  `noopener noreferrer`).
- Favicons are fetched once per URL via `window.api.getFavicon` and cached in a module-level promise
  map; no placeholder is shown while loading.
- Only one sources panel is open at a time (`sourcesPanelMessageId`).

### 4.6 Generative UI parts

- A message can carry up to **3** `UiPart`s (`UI_LIMITS.maxSurfacesPerAnswer`); a repeated surface id
  replaces the existing part.
- Parts render **above** the answer text and above sources.
- `SurfaceRenderer` validates the spec (`validateUiSpec`); invalid → `surface--invalid` text fallback;
  runtime errors are caught by an error boundary → same fallback. The fallback is `describeUiSpec`
  plain text.
- `interactive` is true only for the **latest** message and only when it is not streaming: row
  actions, "Expand" and generated "Send to Covenant" are disabled otherwise with the tooltip "Only
  the latest answer can act." / "Available once the answer finishes.".
- Expand opens a portal dialog (`surface-panel-backdrop`) with the same tree rendered a second time;
  Esc, backdrop click and the close button dismiss; focus returns to the trigger.
- Charts lazy-load ECharts within a 400 px viewport margin; `View data` builds an accessible table
  (numeric-aware sort, filter when >8 rows).
- Generated visuals run in `sandbox/frame.html` with `sandbox="allow-scripts"`, handshake protocol,
  startup timeout **5000 ms**, height clamped ≤480 px, torn down when >1600 px out of view and
  replayed from `sessionStorage` state (`covenant.ui.state.<identity>`, cap 16 384 chars).

### 4.7 Markdown pipeline

Plugins (module constants):

| Layer | Plugin | Purpose |
|---|---|---|
| remark | `remark-gfm` | tables, strikethrough, task lists, autolinks |
| remark | `remark-math` | `$…$`, `$$…$$` |
| rehype | `rehype-katex` | KaTeX rendering, `katex.min.css` |
| components | `a`, `pre`, `code` overrides | external links; code block header with copy/send; inline code class |

Pre-processing before parsing (`preprocessLatexDelimiters`): `\[` → `$$\n`, `\]` → `\n$$`, `\(` → `$`,
`\)` → `$`.

Code highlighting: Prism with bash, batch, json, javascript, typescript, powershell, python grammars
loaded. Unknown language → plain text. Language label shown in the block header; `language == null`
shows `code`. Shell send button only for `bash, sh, shell, zsh, powershell, ps1, cmd`.

Streaming split (`markdownStream.ts`): the content is cut into completed top-level blocks + a tail.
- A cut is only taken when: not line 0, current line non-blank, previous line blank, current line not
  inside a fenced code or `$$` math body, and the previous non-blank line is not a list item, a
  blockquote, or indented.
- Never splits when the document contains a reference link definition (`[label]: url`).
- `<3` lines or no safe cut → single tail (whole answer parsed on each commit).
- Completed blocks are memoised (`MarkdownChunk` keyed by index), so a streaming commit only parses
  the tail. Blocks + tail concatenated reproduce the input exactly.

Commit cadence: main flushes content/reasoning deltas every **50 ms** → ≈20 renders/s; each delta
appends to the last message only, other rows are memoised and skip re-parsing.

### 4.8 Auto-scroll

| Trigger | Behaviour |
|---|---|
| chat opened or conversation id changed | auto-scroll re-enabled |
| new message count or conversation change | smooth scroll to bottom (`behavior:'smooth'`) on the next animation frame |
| token growth inside the last message (same count) | instant jump (`behavior:'auto'`) so the smooth animation is not restarted per delta |
| user scroll within **24 px** of the bottom | auto-scroll re-enabled |
| user scroll farther than 24 px | auto-scroll disabled until they return |
| terminal rail | instant `scrollTop = scrollHeight` on every message/loading change (no smooth) |
| Code transcript | instant scroll while `autoScroll`; disabled beyond 24 px; re-enabled on session switch |

### 4.9 Footer, copy and other affordances

Footer meta on assistant rows: `Stopped` (only when `message.stopped`), model label, usage summary,
joined by ` · `; empty parts are dropped. Copy button appears only when the stream is finished and
the copy payload is non-empty; payload = message text + each surface's described spec separated by
blank lines; click writes to the clipboard and shows a check for **2000 ms**.

Inline chat selection copy is intercepted (`onCopy` on the scroll container) and forced to
`text/plain` when a non-collapsed selection exists.

Excalidraw checkpoints discovered in tool steps render an embed card below the answer: status dot
(amber resolving/loading, emerald ready, red error), `#id` prefix (8 chars), Copy ID (1800 ms),
Copy Link, Expand/Collapse (460 ↔ 750 px, 0.2 s), Open Browser; the iframe is the exported
`#json` URL; error state offers Retry and Copy Checkpoint ID.

Context meter: donut in the chat/code header, `fillPercent = totalTokens/maxTokens`; stroke turns
amber above 80 %, red above 95 %; tooltip lists `used / max tokens`, percent, model · provider,
cost, message count, input/output tokens.

---

## 5. Settings UX

### 5.1 Window and navigation

- Custom title bar 40 px: "Covenant Settings" label; draggable region; on Windows/Linux minimize and
  close buttons at the right (no buttons on macOS, which uses native traffic lights; left padding
  76 px).
- Sidebar 256 px with 5 groups (`settings/constants.ts`):
  Application (General, Appearance, Shortcuts, Terminal) · AI (Providers & Keys, Web Search,
  Instructions, MCP Servers, Workflows) · Covenant Code (Covenant Code) · Tools (Clipboard, Notes &
  Meetings) · Account (Usage & Billing).
- Active item: highlighted border/bg + accent dot; page header shows "Preferences" + tab title.
- Initial tab: `?tab=<id>` in the hash, validated against the 13 valid ids, else `general`
  (`getInitialTab`). IPC `navigate-settings-tab` switches the tab live (used by "Add new…" flows,
  e.g. `preprompts` / `workflow` / `code`).
- Tab content fades/slides 6 px over 0.14 s; every tab and modal is a lazy chunk, prefetched on idle
  after mount (requestIdleCallback with 2000 ms timeout, setTimeout 200 ms fallback).
- Close button triggers `isClosing=true`; the exit animation (0.16 s) then calls `closeSettings`.
  Restoring a hidden settings window replays the 0.22 s enter animation.
- Config load failures fall back to defaults and still render the UI (`isConfigLoaded` false disables
  secret fields until loaded).

### 5.2 Field-by-field

Persistence legend: **I** = immediate IPC write on change; **D(n)** = debounced n ms; **S** = explicit
Save button; **L** = local state only.

| Tab | Field | Control | Persistence | Validation / notes |
|---|---|---|---|---|
| General | Generative UI | toggle | I | `enableGenerativeUi` |
| General | Custom visual layouts | toggle | I | `enableGeneratedUi` |
| General | Launch on startup | toggle | I | |
| General | Automatically check for updates | toggle | I | |
| General | Update status + action | status panel + button | — | button = Download / Restart & install when available/downloaded, else Check for updates (disabled while checking/downloading); progress bar + bytes/s |
| General | Proxy URL | text | **D(300)** | free text, placeholder `http://proxy.company.local:8080`; empty = direct |
| Appearance | Theme | 2×N preview cards, grouped Dark/Light | I | `normalizeThemeGradient` whitelist; applies instantly to both windows |
| Appearance | Grain intensity | range 0-100 step 1 + `N%` badge | **D(120)** | clamped `MAX_TEXTURE_INTENSITY=100`; opacity = intensity/100 × `TEXTURE_MAX_OPACITY (0.22)` |
| Appearance | Workflows / Tasks / Notes bar buttons | 3 toggles | I | Settings button is always visible; Code button is not configurable |
| Appearance (Windows only) | Show Windows system apps | toggle | I | triggers installed-app reload in the App window |
| Shortcuts | 9 recorders (see §5.3) | recorder button + Reset | I | conflict warnings computed across pairs (openApp, openAppTerminal, openTasks, openPaste, openNotes, openCode, toggleCodeMode, togglePin) |
| Providers | Chat provider | 2-button segmented (OpenAI / OpenCode) | I | |
| Providers | OpenAI API key | SecretField | S (async) | disabled until config loaded; "Saved" vs "From environment" label; Remove key only when source = config |
| Providers | OpenCode API key | SecretField + Test + Disconnect | S / Test | save success triggers model refresh |
| Providers | OpenCode plan | select Go / Pay-as-you-go | I | |
| Providers | Open full console | button | — | opens `https://opencode.ai/console` externally |
| Providers | Model | select (OpenCode list, fallback static) | I | context line: `NK context · vision · tools · reasoning` |
| Providers | Refresh (OpenCode) | link button | — | refetches catalog |
| Providers | Reasoning effort | select (4 visible rows) | I | disabled with hint "Not supported by this model." / "This model uses a fixed reasoning setting." / "Applies to the next request." |
| Providers | Auto-collapse Reasoning | toggle | I | |
| Web Search | Enable web search | toggle | I | |
| Web Search | Provider | select | I | auto / searxng / native / tavily / exa / openai; native is labelled unavailable for non-native models; live line "Auto currently resolves to X." |
| Web Search | SearXNG endpoint | text | I | shown for searxng or auto+URL |
| Web Search | SearXNG auth | select None (LAN)/Basic/Bearer | I | Basic reveals username; non-none reveals SecretField (Save credential / Remove credential / Test) |
| Web Search | Allow self-signed certificate | toggle | I | |
| Web Search | Bypass proxy for local addresses | toggle | I | |
| Web Search | Tavily / Exa key | SecretField | S | shown when that provider selected |
| Web Search | Fallback provider | select (none/searxng/tavily/exa/openai) | I | native and auto excluded |
| Web Search | Timeout (ms) | number 3000-120000 step 1000 | I | |
| Web Search | Test search | button + inline result | — | disabled while testing; `auto` tests the resolved provider |
| Usage | OpenAI / OpenCode | 2-button segmented (defaults to chat provider, follows it) | L | |
| Usage | Admin key | SecretField | S | OpenAI panel |
| Usage | Project ID | text | I | OpenAI panel |
| Usage | OpenCode usage | read-only panels | — | real Console API; missing key → link to Providers |
| Terminal | Preferred shell | text | I | placeholder `/bin/zsh`; empty = auto-detect |
| Terminal | Terminal font | native select | I | live font list; preview line; selected font kept even if not in list |
| Workflows | List | cards (title, language badge, 50-char preview) + Edit/Delete | — | empty state "No workflows saved yet…"; Add opens modal |
| Instructions | Global instructions | textarea + Save | S | Save disabled until dirty or while saving; 20 000 char cap applied in main |
| Instructions | List | cards (title + content) + Edit/Delete | — | empty state; Add opens modal |
| MCP | Recommended presets | collapsible grid, 4 presets | localStorage flag | added presets render disabled with "Enabled — shown below" / "Added — shown below" |
| MCP | Server card | badges Active/Inactive, connection, tool summary, synced-ago; Expand; active toggle; ⋯ menu | I | menu = Test connection / Refresh tools / Edit… / Delete |
| MCP | Discovered tools | filter (when >1), Enable all / Disable all, per-tool toggle | I | description clamped to 2 lines above 160 chars with Show more/less |
| MCP | Add / Edit form | see §5.4 | S | |
| Clipboard | Enable Paste Manager | toggle | I | |
| Clipboard | Capture images / rich text / link previews / OCR | 4 toggles | I | |
| Clipboard | Maximum items | number 10-100000 | I | |
| Clipboard | Keep history for | select unlimited/1 d/1 w/1 m/3 m/6 m/1 y | I | range 1-3650 days |
| Clipboard | Clear unpinned / Clear everything | 2 danger buttons | — | feedback "Removed N items." / "Nothing to clear." for 2000 ms |
| Notes & Meetings | Missing OpenAI key | amber banner + link | — | transcription always OpenAI |
| Notes | Capture system audio by default | toggle | I | macOS permission note |
| Notes | Keep audio recordings | toggle | I | |
| Notes | Transcription model | select | I | default `gpt-4o-transcribe-diarize`; description under |
| Notes | Spoken language | select auto/en/fr/es/de/pt/it/nl/ja/zh | I | |
| Notes | Summary model | select "Use current chat model" + models | I | |
| Notes | Custom recap instructions | textarea 5 rows | I | optional; trimmed, 20 000 cap in normalizer |
| Notes | Reset note settings | button | I | writes DEFAULT_NOTES_SETTINGS (audio/transcription/recap only) |
| Code | Runtime status / version | read-only rows | — | "Runtime binary not found" / "Running" / "Stopped" |
| Code | Test connection / Restart runtime / Open logs | 3 buttons + inline result | — | restart also refreshes models/status |
| Code | Machines | list rows (name, `user@host:port` or "This computer") + Use/Test/Edit/Remove | I | only one active; SSH only for test/edit/remove |
| Code | Add machine over SSH | button → form | S | host + username required; port 1-65535; auth password / key file (+Browse) / agent; Save & test |
| Code | Account | status + "Manage API key" link | — | jumps to Providers |
| Code | Default model / Reasoning effort | 2 native selects | I | variant select disabled when the model has no variants |
| Code | Permission: File edits / Shell commands / External directories / Web fetch | 4 selects (`CODE_PERMISSION_EFFECTS`) | I | |
| Code | Start runtime on launch / Notify on input / Notify on finish | 3 toggles | I | |
| Code | Server port | number 0-65535 | I | 0 = automatic |

### 5.3 Shortcut recorder

- Idle: shows the current combo, or italic "Disabled" when empty.
- Click → recording state (amber, pulsing, "Press a key combo…").
- A capture-phase `keydown` listener prevents default and builds `Ctrl+Alt+Shift+Win+Key` in that
  fixed modifier order; pure modifier presses are ignored; `Escape` cancels; window `blur` cancels.
- Key normalisation: space → `Space`, single characters upper-cased, others verbatim.
- Accepting a combo writes it immediately (I) and re-registers global shortcuts in main.
- Reset restores the per-action default (tooltip names it).
- Conflict warnings are static strings shown under the recorder for the pairs listed in §5.2.

### 5.4 Forms and destructive confirmations

| Form | Validation | Buttons |
|---|---|---|
| Workflow | title required; content required; custom command required when language = Custom; Save disabled otherwise. Live Prism highlight, line numbers, min height 280 px | Cancel / Save |
| Instruction | title + content required | Cancel / Save |
| MCP server | name required; URL required + `new URL` valid; token required for accessToken; ≥1 header name for customHeaders. Test requires only a valid URL and shows a result message | Test Connection (left) / Cancel / Save |
| SSH machine | host + username required; Save & test persists first, then tests and reports version or error | Save & test / Cancel / Save |
| Delete workflow / instruction / MCP server / conversation / note / restore-to-message | modal copy names the item; confirm is destructive (red) except restore | Cancel / Confirm |

Feedback strings in settings clear after: 1600 ms (saved/removed/defaults), 1800 ms (MCP saved), 2000 ms
(paste cleared), 2500 ms (MCP tested).

---

## 6. Feedback loops

### 6.1 Toasts and transient messages

| Feedback | Where | Duration / behaviour |
|---|---|---|
| XP toast | Tasks popup, absolute bottom-center pill | visible **2800 ms**; shows `Level N` when levelling, `+XP`, `· N-day streak` when the bonus applied |
| Paste clear result | Clipboard tab | 2000 ms |
| MCP saved / refreshed / tested | MCP tab | 1600-2500 ms |
| Workflow/instruction saved or deleted | tab header line | 1600 ms |
| Global instructions saved | above textarea (emerald) | 1600 ms |
| Code errors | red banner inside Code panel | until dismissed or replaced |
| Meeting errors / warnings | amber/red strips in recorder panel and notes surface | until cleared/dismissed |
| Onboarding | modal | until Skip/Get started |
| Update notice | banner above the surface | while state is available/downloading/downloaded |

### 6.2 Workflow state feedback

Card colour: running amber, success emerald, error red, idle neutral. Success pop 1→1.02→1 over
0.4 s and resets to idle after 3000 ms; error shake 0.3 s and auto-opens logs; log lines prefixed by
type and capped at 200.

### 6.3 Notifications (native)

| Trigger | Text | Gate |
|---|---|---|
| Update available / downloaded / error | updater notification | auto-update setting / manual check |
| Code session awaiting input | "Covenant Code needs your input" | `notifyOnAwaiting` |
| Code session finished | "Covenant Code finished" | `notifyOnFinish` |
| Code session error | "Covenant Code stopped" | `notifyOnFinish` |

No renderer sound or vibration anywhere.

### 6.4 Tray

- Icon variant driven by Code activity state (`idle/running/awaiting/finished/error`) plus a mic badge
  when a meeting **or** dictation is recording.
- Tooltip: `Covenant — <labels>` where labels are `Meeting recording`, `Voice recording`,
  `Code: needs your input|session error|running|finished` (with counts when >1); otherwise
  `Covenant - <openApp shortcut or "Disabled">`.
- Menu (conditional first items): Stop meeting recording · Stop voice recording · Code status
  (disabled) + Open Code · separators · Open Covenant · Open Notes · Settings · Check for Updates… ·
  Open logs folder · Quit Covenant.
- Tray "Stop meeting/voice" is delivered to the renderer so media can be flushed before finalizing;
  if the renderer is gone the badge is cleared after 4000 ms.

### 6.5 Window height / content growth

The native window is fixed at show time. Growth is emulated:

| Element | Formula |
|---|---|
| Chat/Code body | `CHAT_SCROLL_HEIGHT=300` collapsed; expanded `max(300, viewportHeight − 210 − bannerOffset)` |
| Surface panel | measured pixel height animation (0-0.22 s), then `height:auto` (MeasuredPanel) |
| Terminal host | body + 80; bottom = `COMMAND_BAR_TOP_OFFSET (20+70+8=98) + bannerOffset` |
| Full-bleed (paste) | body + 80 |
| Notes | expanded: `max(fullSurface, viewportHeight − 80 − bannerOffset)` |
| Command bar | 750 px wide; reserves 78 px (`70 collapsed + 8 gap`) in flow; input grows to 4 lines × 28 px + 24 px padding = 136 px then scrolls |
| Wide width | `max(750, viewportWidth − 80)` |
| Update banner | measured with ResizeObserver; offset = height + 8 when visible |

Input height: `MAX_COMMAND_BAR_LINES=4`, line 28 px, padding 24 px, voice panel height 52 px.

### 6.6 Click-through region reporting

- **Windows**: renderer reports rectangles of `[data-interactive-surface]` at **10 Hz** (100 ms),
  on resize, and whenever the DOM node set changes (MutationObserver). Regions are clipped to the
  viewport, deduplicated, rounded, capped at **128**; the payload includes viewport size; identical
  payloads are skipped. Pointer down pauses toggling until pointer up/cancel/blur. Main polls the
  cursor every **40 ms** and toggles ignore state.
- **macOS**: `mousemove` (no buttons pressed) hit-tests with `elementFromPoint` at most once per
  animation frame; background/body/root targets make the window click-through, any element restores
  interactivity. Disabled while dragging; reset to interactive on cleanup.
- Every interactive surface (bar, panel, terminal, popups, modals, menus) carries
  `data-interactive-surface` so clicks on transparent margins fall through.

### 6.7 Onboarding

Shown at startup only when `config.hasOnboarded === false` (App.tsx:540-542). Modal lists the default
shortcuts (Alt+Space, Ctrl+Alt+Space, Alt+T, Alt+C, Ctrl+Tab, Esc), an optional OpenAI key field and
two actions:

- **Skip** → `markOnboarded()`, close, no key.
- **Get started** → trims the key; saves it only if non-empty; `markOnboarded()`; close.

The modal has no backdrop dismissal and no Esc close; focus lands on "Get started".

---

## 7. Acceptance scenarios

Each scenario is end-to-end and observable. Timings in the expectation are the contract; anything
faster is acceptable, anything materially slower is a regression.

1. **Cold open.** With the window hidden, press `Alt+Space`. Within 160 ms the renderer reports
   ready, the native window shows, and the bar animates from `opacity 0, y 24, scale .97` to rest in
   0.32 s. The composer is focused 80 ms after the window becomes visible.
2. **Shortcut toggling and view switching.** Press `Alt+Space` again while the bar is active: the window plays its 0.16 s exit and hides. From hidden, `Alt+T` opens terminal mode directly; `Alt+N` while chat is open switches to Notes (expanded and wide) instead of resurrecting the previous surface, and a following `Alt+Space` returns to the bare bar, then closes it.
3. **Tab mode switch.** In AI mode with focus in the composer, `Tab` switches to terminal mode and
   mounts the terminal surface; `Tab` again returns to AI and restores the previously active
   non-terminal conversation. `Tab` pressed inside the terminal emulator types a tab character
   instead of switching.
4. **Launcher.** Type `chr`. The launcher appears on the next render pass (one frame) with up to 6
   matches and the first row highlighted. `ArrowDown` moves the highlight (wrapping), `Enter` launches the app and hides the
   window on success, `Escape` dismisses the list but leaves the text. A query with no match shows no
   launcher.
5. **Submit latency.** Press `Enter` with a non-empty prompt. The user bubble appears immediately,
   the composer clears, and an assistant bubble with typing dots is inserted before the network call.
   The first streamed text appears within one flush window (≤~100 ms after the first token arrives).
6. **Stream smoothness.** A 20 kB answer streams with at most ~20 commits/s (50 ms coalescing), and
   scrolling the transcript remains responsive (completed markdown blocks are not re-parsed).
7. **Cancel.** Click the stop button mid-stream. The IPC cancel aborts the request, a `done` event
   with `stopped` persists the partial answer, the footer shows `Stopped · model · usage`, and the
   stop button reverts to send.
8. **Multiline.** `Shift+Enter` inserts a newline without submitting; `Enter` afterwards sends the
   whole multi-line prompt with line breaks preserved.
9. **Instruction mention.** Type `@` (optionally followed by a query) at a word boundary. The picker
    appears above the bar. `Tab` inserts an `@Title` chip, removes any previous chip, sets the
    conversation instruction and refocuses the composer. `Backspace` at the chip's left edge removes
    it and clears the instruction. Submitting keeps the instruction on the assistant request.
10. **Instruction isolation.** Select an instruction from the bare bar, then open a different existing
    conversation: the header chip shows that conversation's own instruction (or none), never the one
    picked for the next chat. Submitting a **new** conversation inherits the instruction only when
    the chip is still in the composer.
11. **Long paste.** Paste 12 lines of text: a `[Pasted ~12 lines]` chip is inserted instead of the
    text. Submitting expands the full 12 lines. `Backspace` at the chip start removes chip and stored
    text.
12. **Image attachments.** Paste a PNG: the image button appears with a `1` badge; the popover lists
    the thumbnail and filename; a second paste increments to 2; the 11th image is ignored. Submitting
    sends the images with the message, the user bubble shows "2 images", and the composer's
    attachments and badge disappear.
13. **Dictation.** Click the mic: the composer is replaced by the LED visualiser immediately, before
    the device opens. Click stop: the button shows a spinner, then the recognised text is appended
    with a separating space and the composer regains focus within 50 ms. A denied microphone shows a
    red mic for 400 ms and returns to idle.
14. **Reasoning lifecycle.** `reasoning-start` opens the block; deltas append with a trailing `|`
    caret; `done` collapses it after 900 ms when auto-collapse is on. Toggling it manually during
    that 900 ms keeps it open.
15. **Sources.** A web-search tool row shows `Searching web for “query”` then `Searched …` with up to
    3 favicon chips and `+N more`. The message's `Sources` toggle expands a panel listing every
    source; only one panel is open at a time.
16. **Visual answers.** A `ui-surface` event renders a chart above the answer text. A second surface
    adds a second block, a fourth is dropped (max 3). Row actions and Expand are enabled only on the
    latest message once streaming finished.
17. **Generated visual.** A sandboxed visual paints inside its iframe; interacting with it produces a
    proposal row whose Send button is disabled while the answer streams and enabled afterwards.
    Send posts the described settings as a new chat prompt. "Text summary" reveals the fallback text.
18. **Conversation persistence.** After `done`, the conversation is saved, the history list is sorted
    newest-first by `updatedAt`, and the title is replaced by the generated title (≤48 chars) when it
    arrives.
19. **New chat guard.** While streaming, the wide-layout "New chat" button is disabled. After the
    stream ends it clears the thread, closes search/history, and focuses the composer within 40 ms.
20. **Chat search.** `Ctrl+F` opens the search field. Typing highlights matches immediately and the
    grouped match list updates after 110 ms. `Enter` goes to the next match (wrapping), `Shift+Enter`
    previous; selecting a match switches conversation, merges/closes search and centers the message
    after 80 ms. `Esc` in the field closes search.
21. **History overlay.** Clicking the history button opens a 320 px popover grouped
    Today/Yesterday/Previous 7 days/Previous 30 days/Older. Clicking outside or pressing Esc closes
    it; the backdrop does not dim the conversation.
22. **Delete conversation.** Selecting delete opens a confirm modal; confirming removes it and, if it
    was active, closes the chat surface. Cancelling changes nothing.
23. **Workflow run.** Running a workflow shows "Running", clears logs, and opens logs on failure. A
    successful run turns emerald, then returns to idle exactly 3 s later with logs collapsed. Logs
    never exceed 200 lines.
24. **Task evaluation and reorder.** Adding a task shows it instantly with a heuristic tier; when an AI key is configured it shows a shimmering "Evaluating…" until the refined tier arrives. Clearing two completed tasks shows a "+XP" toast (with level/streak when applicable) for 2800 ms. Dragging a task by its grip onto another row reorders the list and the order survives reopening the popup.
25. **Meeting recording.** "Meet" moves starting→recording, the elapsed timer ticks 4×/s, a new audio
    segment is produced every 5 min, and "Stop & recap" moves finalizing→transcribing→summarizing→
    completed with the Recap tab selected. "Discard" deletes the meeting note and resets to idle.
26. **Meeting from tray.** With the window hidden during a recording, choosing "Stop meeting
    recording" from the tray flushes the current segment, finalizes the note, and clears the mic
    badge within 4 s at worst.
27. **Notes autosave.** Typing in a note persists 650 ms after the last keystroke; switching notes
    saves first, then loads; if the save fails while still dirty a retry happens after 1500 ms.
28. **Note AI.** Selecting text shows "Using N selected word(s)". `Enter` sends, `Shift+Enter` adds a
    line; the answer streams and "Insert into note" inserts at the caret then closes the panel. Esc
    closes the panel first, and a second Esc hides the window.
29. **Code first run.** Opening Code starts the runtime (progress card), then either asks for the API
    key (with a Settings link), for a project folder, or for a new session, in that order. Sending a
    prompt auto-creates a session when needed and streams text, reasoning and tool cards.
30. **Code permissions.** When a permission request arrives, the modal cannot be dismissed by
    backdrop or Esc. Deny/Always allow/Allow once each reply and remove the modal; the run resumes or
    stops accordingly.
31. **Code revert.** "Restore to this message" asks for confirmation, then hides later messages and
    shows the amber "Reverted to this point · Redo" pill; Redo restores the transcript. The reverted
    prompt is put back in the command bar, ready to edit.
32. **Code mode.** `Alt+M` while Code is open switches Build↔Plan; plan answers render with a dashed
    amber border. The toggle also works by clicking the segmented control.
33. **Terminal tabs.** `+` adds a tab and focuses it; closing with a single tab is impossible; a dead
    shell is struck through and labelled "(dead)" and its pane receives the exit line. Copy is
    enabled only when text is selected, and `Ctrl+Shift+C` copies it.
34. **Paste manager.** Opening with `Alt+V` focuses search, lists items newest-first, arrows move the
    selection (scrolling the row into view), `Enter` copies and hides the window, double-click copies,
    `Esc` hides. Type filters and the 80 ms search debounce behave as specified.
35. **Settings navigation.** `window.openSettings('code')` (or a tray/Code CTA) opens the settings
    window on the Covenant Code tab. The nav highlights the tab, the page title matches, and switching
    tabs is instant after the idle prefetch.
36. **Secrets.** Saving a key shows "Saved on this device.", clears the input, and flips the status
    label to "Saved"; Disconnect/Remove clears it. Keys are never rendered back into any field.
37. **Shortcut recorder.** Clicking a recorder and pressing `Ctrl+Shift+K` stores that combo
    immediately; `Esc` or blurring cancels without change; assigning the same combo to two actions
    shows the conflict warning; Reset restores the default.
38. **Update banner.** When an update becomes available, a banner appears above the surface with the
    version text and a Download/Restart button (or a percentage while downloading). The terminal and
    expanded surfaces shift down by the measured banner height + 8 px instead of overlapping it.
39. **Onboarding once.** On a profile with `hasOnboarded:false`, the welcome modal blocks interaction
    until Skip or Get started. Either action marks onboarding complete, so the next launch shows no
    modal.
40. **Click-through.** Clicking the transparent area around the bar passes the click to the app
    behind it, while every surface, popup, menu and modal remains clickable. Dragging a selection
    never makes the window transparent mid-gesture.

---

*End of audit. Source of truth: renderer components named in each section; timing constants quoted
verbatim. Anything not listed here (e.g. updater internals, OpenCode protocol details) is outside the
renderer UX surface and is covered by its own port document.*