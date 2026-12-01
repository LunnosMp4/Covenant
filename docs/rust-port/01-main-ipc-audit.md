# 01 — Main process & preload audit (Electron → Rust port)

Scope: everything under `src/main`, `src/preload/index.ts`, build/release config.
Source baseline: `covenant@1.14.2`, Electron 41, Node 22.
All paths below are relative to the repo root unless absolute.

## 0. Bootstrap order (must be replicated)

| # | Step | File:line | Notes |
|---|---|---|---|
| 1 | `protocol.registerSchemesAsPrivileged([covenant-paste, covenant-note])` | `src/main/index.ts:38` | Must run **before** `app.whenReady()`; privileges `standard`, `secure`, `supportFetchAPI`, `stream`. |
| 2 | `dotenv.config({ path: join(process.cwd(), '.env') })` | `src/main/index.ts:49` | Reads `.env` from the *launch cwd*, not the app dir. |
| 3 | `setupLogger()` | `src/main/index.ts:51` | `electron-log/main`; file level `info`, console `warn` packaged / `debug` dev. |
| 4 | `app.requestSingleInstanceLock()` | `src/main/index.ts:55` | No lock → `app.quit()`. Lock → `second-instance` → `showWindow()`. |
| 5 | `setBroadcastProviders({ main, settings })` | `src/main/index.ts:68` | Wires WebContents getters into the broadcast bus. |
| 6 | `registerIpc()` | `src/main/index.ts:73` | Runs before ready; every handler registered. |
| 7 | `whenReady` → macOS `app.dock.hide()` | `src/main/index.ts:75-83` | Dev parity for `LSUIElement`. |
| 8 | read config, `setAppUserModelId('com.covenant.app')` on Windows | `src/main/index.ts:85-91` | Required for Windows notifications. |
| 9 | MCP client/proxy + session proxy | `src/main/index.ts:93-95` | Proxy resolved from `config.proxyUrl` then env. |
| 10 | `setupAutoUpdater(() => readConfig().autoUpdate === true)` | `src/main/index.ts:97` | 10 s delayed check when enabled. |
| 11 | Login item settings | `src/main/index.ts:100-110` | Windows/macOS only; `openAtLogin`, `openAsHidden:true`, `path:process.execPath`. |
| 12 | `createWindow()` + `createTray()` | `src/main/index.ts:112-113` | Window starts hidden. |
| 13 | `configureMeetingAudioCapture()` + `registerNotesProtocol()` | `src/main/index.ts:114-115` | Display-media handler + `covenant-note`. |
| 14 | `markInterruptedMeetings()` | `src/main/index.ts:116` | Rewrites meetings stuck in recording/transcribing/summarizing to `error`. |
| 15 | `new PasteManager(...)` + `init()` + `registerPasteProtocol()` | `src/main/index.ts:120-135` | `baseDir = userData/paste`. |
| 16 | `new CodeService()` + `init()` + `createCodeActivityTracker()` | `src/main/index.ts:139-142` | Optional `autoStart` connects immediately. |
| 17 | `registerShortcuts(config)` | `src/main/index.ts:147` | Global shortcuts. |
| 18 | `activate` → recreate window+tray if none | `src/main/index.ts:149-154` | macOS behavior. |

Shutdown:

| Event | Behavior | File:line |
|---|---|---|
| `window-all-closed` | Quit **only on macOS**; Windows/Linux stay alive in tray | `src/main/index.ts:157-163` |
| `before-quit` | `destroyTray()` (avoid Windows ghost icon) | `src/main/index.ts:165-168` |
| `will-quit` | `globalShortcut.unregisterAll()`, `flushAiUsage()`, dispose paste, code activity, code service, all PTYs, meeting recording, tray | `src/main/index.ts:170-188` |

---

## 1. IPC inventory

Registration order: window → config → ai → usage → mcp → store → terminal → dialog → excalidraw → paste → notes → chat → ui → code (`src/main/ipc/index.ts:16-31`).

Conventions:
- `invoke` = `ipcMain.handle` → promise; `send` = `ipcMain.on` → no reply; `event` = main → renderer `webContents.send`.
- Code-domain handlers use `{ success: true, ... } / { success: false, error: string }`.
- All renderer payloads are untrusted and normalized in main.

### 1.1 Window (`src/main/ipc/window.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `renderer-ready-to-show` | send | none | — | resolves the 160 ms `waitForRendererReady()` gate | `window.notifyReadyToShow()` |
| `renderer-exit-complete` | send | none | — | `completeHide()` (native hide now) | `window.notifyExitComplete()` |
| `hide-window` | send | none | — | starts two-phase hide | `window.hideWindow()` |
| `report-view` | send | `WindowView` | — | updates `currentView` only while visible | `window.reportView(view)` |
| `set-pinned` | send | `boolean` | — | `isPinned` (gates blur-hide) | `window.setPinned(bool)` |
| `set-ignore-mouse-events` | send | `boolean` | — | macOS only, `setIgnoreMouseEvents(ignore,{forward:true})` | `window.setIgnoreMouseEvents(bool)` |
| `set-interactive-regions` | send | `regions: unknown`, `viewport: unknown` | — | sender must be main window; sanitizes ≤128 rects; Windows hit-test | `window.setInteractiveRegions(regions, viewport)` |
| `set-pointer-down` | send | `boolean` | — | sender check; pauses Windows click-through while dragging | `window.setPointerDown(bool)` |
| `open-settings` | send | `tab?: string` | — | create/focus settings, navigate tab | `window.openSettings(tab?)` |
| `close-settings` | send | none | — | `settingsWindow.close()` | `window.closeSettings()` |
| `minimize-settings` | send | none | — | `settingsWindow.minimize()` | `window.minimizeSettings()` |

### 1.2 Config (`src/main/ipc/config.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `get-config` | invoke | none | `AppConfig` with `apiKey:''`, `adminApiKey:''` | none | `config.getConfig()` |
| `save-api-key` | send | `string` | — | trims, writes `apiKey` (plaintext config) | `config.saveApiKey(key)` |
| `save-openai-settings` | invoke | `{apiKey?, proxyUrl?, adminApiKey?}` | `undefined` | patches only present fields; re-applies MCP/session proxy | `config.saveOpenAISettings(settings)` |
| `mark-onboarded` | send | none | — | `hasOnboarded = true` | `config.markOnboarded()` |
| `update-auto-update` | send | `unknown` | — | `autoUpdate = (v===true)`; manual check if true | `config.updateAutoUpdate(bool)` |
| `check-for-updates` | invoke | none | `UpdateStatus` | triggers check | `config.checkForUpdates()` |
| `get-update-status` | invoke | none | `UpdateStatus` | none | `config.getUpdateStatus()` |
| `install-update` | send | none | — | `quitAndInstallUpdate()` | `config.installUpdate()` |
| `update-theme` | send | `string` | — | normalizes gradient; broadcast `theme-updated` | `config.updateTheme(gradientClass)` |
| `update-terminal-font` | send | `string` | — | normalize to first family; broadcast `terminal-font-updated` | `config.updateTerminalFont(font)` |
| `get-terminal-fonts` | invoke | none | `string[]` | OS font enumeration, persisted cache; injects saved font | `config.getTerminalFonts()` |
| `update-preferred-shell` | send | `string` | — | trim or `undefined` | `config.updatePreferredShell(shell)` |
| `update-startup-setting` | send | `boolean` | — | writes config + `app.setLoginItemSettings` on Win/mac | `config.updateStartupSetting(bool)` |
| `update-button-visibility` | send | partial `{workflow,tasks,notes,code}` | — | patches booleans; broadcast | `config.updateButtonVisibility(patch)` |
| `update-launcher-show-system-apps` | send | `boolean` | — | writes config, clears/warms app cache, broadcast | `config.updateLauncherShowSystemApps(bool)` |
| `update-chat-model` | send | `string` | — | routes to `opencodeChatModel` if provider=opencode else `chatModel`; broadcast | `config.updateChatModel(model)` |
| `update-chat-provider` | send | `unknown` | — | normalizes; broadcasts provider + effective model | `config.updateChatProvider(provider)` |
| `update-opencode-chat-model` | send | `string` | — | writes model; broadcasts opencode model and, if active, chat model | `config.updateOpencodeChatModel(model)` |
| `update-opencode-plan` | send | `unknown` | — | `go` / `payg`; broadcast | `config.updateOpencodePlan(plan)` |
| `update-web-search-settings` | send | partial settings object | — | per-field normalization; timeout clamp 3 s–120 s; broadcast | `config.updateWebSearchSettings(settings)` |
| `update-reasoning-effort` | send | `string` | — | normalized token or `low`; broadcast | `config.updateReasoningEffort(effort)` |
| `update-web-search` | send | `boolean` | — | `enableWebSearch` | `config.updateWebSearch(bool)` |
| `update-auto-collapse-reasoning` | send | `boolean` | — | writes + broadcast | `config.updateAutoCollapseReasoning(bool)` |
| `update-generative-ui` | send | `boolean` | — | `enableGenerativeUi` | `config.updateGenerativeUi(bool)` |
| `update-generated-ui` | send | `boolean` | — | `enableGeneratedUi` | `config.updateGeneratedUi(bool)` |
| `update-texture-intensity` | send | `number` | — | clamp 0–100; broadcast | `config.updateTextureIntensity(n)` |
| `update-notes-settings` | send | partial `NotesSettings` | — | merge + `normalizeNotesSettings`; broadcast | `config.updateNotesSettings(patch)` |
| `update-shortcuts` | send | unknown | — | normalize, write, re-register shortcuts, broadcast | `config.updateShortcuts(shortcuts)` |

### 1.3 AI (`src/main/ipc/ai.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `ai:list-models` | invoke | `provider: unknown` | `{ok:true, models: AiModelOption[]}` | OpenCode catalog fetch (cached) or static OpenAI list | `ai.listModels(provider)` |
| `ai:refresh-models` | invoke | none | `{ok:true, models}` | clears OpenCode cache, force fetch | `ai.refreshModels()` |
| `ai:key-status` | invoke | none | `{openai:{configured,source:'config'/'env'/'none'}, admin:{configured}, opencode:{configured}, search:{searxng,tavily,exa}}` | reads secrets only to test presence | `ai.getKeyStatus()` |
| `ai:opencode-key:set` | invoke | `string` | `{ok:true}` or `{ok:false,error}` | safeStorage → `userData/code/auth.enc`; clears model cache | `ai.setOpencodeKey(key)` |
| `ai:opencode-key:clear` | invoke | none | `{ok:true}` | deletes `auth.enc`; clears model cache | `ai.clearOpencodeKey()` |
| `ai:opencode-key:test` | invoke | none | `{ok:boolean,error?}` | 20 s Responses request, model `gpt-6-luna`, `max_output_tokens:2` | `ai.testOpencodeKey()` |
| `ai:web-search:set-secret` | invoke | `{provider, secret}` | `{ok:true}` / `{ok:false,error}` | safeStorage → `userData/ai/search-<provider>.enc`; rejects `openai`/`native` | `ai.setSearchSecret(provider, secret)` |
| `ai:web-search:clear-secret` | invoke | `provider` | `{ok:true}` / `{ok:false,error}` | deletes secret file | `ai.clearSearchSecret(provider)` |
| `ai:web-search:test` | invoke | `provider?` | `{ok, message, resultCount?}` | one live query `"Covenant web search test"` | `ai.testWebSearch(provider?)` |

### 1.4 Usage (`src/main/ipc/usage.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `usage:get-metrics` | invoke | `{rangeDays?, projectId?, provider?}` | `UsageMetricsResult` or `{ok:false,code,message}` | OpenAI org costs + completions in parallel; `provider:'opencode'` always rejected | `usage.getMetrics(rangeDays?, projectId?, provider?)` |
| `usage:get-opencode` | invoke | `{rangeDays?}` | `OpenCodeUsageResult` | live Console API fan-out | `usage.getOpenCodeUsage(rangeDays?)` |
| `usage:get-projects` | invoke | none | `{ok:true,projects}` or error | OpenAI org projects | `usage.getProjects()` |
| `update-usage-project` | send | `unknown` | — | `usageProjectId` normalized trim | `config.updateUsageProject(id)` |

### 1.5 MCP (`src/main/ipc/mcp.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `get-mcp-servers` | invoke | none | `McpServer[]` | reads config | `config.getMcpServers()` |
| `save-mcp-server` | invoke | `Partial<McpServer>` | `McpServer[]` | normalize, create UUID or update, write config | `config.saveMcpServer(server)` |
| `delete-mcp-server` | invoke | `serverId: string` | `McpServer[]` | forgets MCP session, removes server | `config.deleteMcpServer(id)` |
| `refresh-mcp-server-tools` | invoke | `serverId: string` | `McpServer[]` | JSON-RPC `tools/list`; on failure stores `lastError`/`lastSyncedAt` and throws | `config.refreshMcpServerTools(id)` |
| `test-mcp-server` | invoke | `{name,url,auth?,appendMcpSuffix?}` | `{ok,message,toolCount,lastError?}` | 15 s init+list, no persistence | `config.testMcpServer(payload)` |

### 1.6 Store / domain CRUD (`src/main/ipc/store.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `get-conversations` | invoke | none | `ChatConversation[]` | sorted `updatedAt` desc | `chat.getConversations()` |
| `save-conversation` | invoke | `Partial<ChatConversation>` | `ChatConversation[]` | normalize; keep newest 20 | `chat.saveConversation(conv)` |
| `delete-conversation` | invoke | `string` | `ChatConversation[]` | removes by id | `chat.deleteConversation(id)` |
| `generate-conversation-title` | invoke | `prompt: string, sessionId?: string` | `string` | AI call, `gpt-6-luna`, max 60 chars, fallback `New chat` | `chat.generateConversationTitle(prompt, sessionId?)` |
| `get-preprompts` | invoke | none | `Preprompt[]` | — | `store.getPreprompts()` |
| `save-preprompt` | invoke | `Partial<Preprompt>` | `Preprompt[]` | requires title+content; create UUID or update | `store.savePreprompt(p)` |
| `delete-preprompt` | invoke | `string` | `Preprompt[]` | remove | `store.deletePreprompt(id)` |
| `get-global-instructions` | invoke | none | `string` | — | `store.getGlobalInstructions()` |
| `save-global-instructions` | invoke | `string` | `string` | trim; write app store | `store.saveGlobalInstructions(v)` |
| `get-installed-apps` | invoke | none | `InstalledApp[]` | OS scan; honors `launcherShowSystemApps` | `installedApps.list()` |
| `get-app-icon` | invoke | `appPath: string` | `string` (data URL or `''`) | OS icon extraction, bounded 256-entry cache | `installedApps.icon(path)` |
| `get-workflows` | invoke | none | `Workflow[]` | — | `store.getWorkflows()` |
| `save-workflow` | invoke | `Partial<Workflow>` | `Workflow[]` | validates language/title/content/custom command | `store.saveWorkflow(w)` |
| `delete-workflow` | invoke | `string` | `Workflow[]` | remove | `store.deleteWorkflow(id)` |
| `get-tasks` | invoke | none | `Task[]` | — | `store.getTasks()` |
| `get-gamification` | invoke | none | `GamificationState` | recomputes level from lifetime XP | `store.getGamification()` |
| `add-task` | invoke | `string` | `Task[]` | heuristic evaluation; async AI refinement; emits `tasks:updated` | `store.addTask(title)` |
| `toggle-task` | invoke | `string` | `Task[]` | flips `done` | `store.toggleTask(id)` |
| `delete-task` | invoke | `string` | `Task[]` | remove | `store.deleteTask(id)` |
| `reorder-tasks` | invoke | `unknown` (string[]) | `Task[]` | keeps unknown ids at end | `store.reorderTasks(ids)` |
| `clear-completed-tasks` | invoke | none | `ClearCompletedResult` | computes XP/streak/level, persists gamification | `store.clearCompletedTasks()` |
| `execute-workflow` | invoke | `Partial<Workflow>` | `{success,error?}` | writes temp script, spawns runtime, streams `workflow-log` / `workflow-status-update`; on throw emits both | `executeWorkflow(workflow)` |

### 1.7 Terminal (`src/main/ipc/terminal.ts`)

`terminal:start`, `input`, `resize`, `kill`, `state`, `read`, `run-command`, `approval-reply`, `send-to-active-session` require `assertMainWindowSender` (main window only). Output is coalesced every **12 ms** per session.

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `terminal:start` | invoke | `{cols?,rows?}` | `TerminalStartResult` (`sessionId,pid,shell,created,error?`) | spawns PTY; subscribes sender | `terminal.startTerminal(size?)` |
| `terminal:input` | invoke | `{sessionId,input}` | `{success}` | sanitized ≤8192 chars, write PTY | `terminal.sendInput(id,data)` |
| `terminal:input` | send | same | — | fire-and-forget keystroke path; swallows sender errors | `terminal.typeInput(id,data)` |
| `terminal:resize` | invoke | `{sessionId,cols,rows}` | `{success}` | clamps dimensions | `terminal.resize(id,cols,rows)` |
| `terminal:kill` | invoke | `{sessionId}` | `{success}` | kills PTY, forgets approvals | `terminal.killTerminal(id)` |
| `terminal:report-active-session` | send | `string` | — | updates `lastActiveSessionId` | `terminal.reportActiveSession(id)` |
| `terminal:list-sessions` | invoke | none | `{sessionId,shell,cwd}[]` | no sender check | `terminal.listSessions()` |
| `terminal:state` | invoke | `{sessionId}` | `{success,state}` / `{success:false,error}` | tracker snapshot | `terminal.getState(id)` |
| `terminal:read` | invoke | `{sessionId,lines?}` | `{success,output}` / error | reads scrollback | `terminal.read(id,lines?)` |
| `terminal:run-command` | invoke | `{sessionId,command}` | `TerminalCommandResult & {sessionId}` / error | wraps command in sentinel; 60 s timeout; falls back to first session | `terminal.runCommand(id,cmd)` |
| `terminal:approval-reply` | invoke | `{requestId,reply:'once'/'always'/'reject'}` | `{success}` | resolves pending approval | `terminal.replyApproval(id,reply)` |
| `terminal:send-to-active-session` | invoke | `{code}` | `{success,sessionId?,created?,error?}` | uses last/first session or creates one; wraps multi-line in bracketed paste; sends `toggle-visibility(true,'terminal')` | `terminal.sendToActiveSession(code)` |

### 1.8 Dialog / shell (`src/main/ipc/dialog.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `get-favicon` | invoke | `url: unknown` | `string` data URL or `''` | GET `https://www.google.com/s2/favicons?domain=<hostname>&sz=32`; 5 s timeout; 200-entry cache | `getFavicon(url)` |
| `launch-app` | invoke | `{path?, arguments?}` | `{success,error?}` | spawn detached / `open -a` / `shell.openPath` for `.lnk`/`.url`; `explorer.exe` for `shell:` UWP | `launchApp(path,args)` |
| `open-external` | invoke | `url: unknown` | `{success}` | only `http:`/`https:`; `shell.openExternal` | `openExternal(url)` |

### 1.9 Excalidraw (`src/main/ipc/excalidraw.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `excalidraw:read-checkpoint` | invoke | `{serverId?, checkpointId?}` | `{ok,elements?,serverId?,error?}` | finds active Excalidraw MCP server, calls `read_checkpoint`; parses `{elements:[]}` | `excalidraw.readCheckpoint(serverId,id)` |
| `excalidraw:export` | invoke | `{serverId?, json?}` | `{ok,url?,serverId?,error?}` | max 5 MiB; calls `export_to_excalidraw`; response must match `^https://excalidraw.com/` | `excalidraw.exportToExcalidraw(serverId,json)` |
| `excalidraw:clear-storage` | invoke | none | `{ok}` | `session.defaultSession.clearStorageData({origin:'https://excalidraw.com', storages:['localstorage','indexdb','websql']})` | `excalidraw.clearStorage()` |

### 1.10 Paste (`src/main/ipc/paste.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `paste:list` | invoke | none | `PasteItemMeta[]` | pinned first, newest first | `paste.list()` |
| `paste:get-detail` | invoke | `id: unknown` | `PasteItemDetail / null` | lazy read `items/{id}.json` | `paste.getDetail(id)` |
| `paste:get-settings` | invoke | none | `PasteManagerSettings` | — | `paste.getSettings()` |
| `paste:update-settings` | invoke | `Partial<PasteManagerSettings>` | `PasteManagerSettings` | normalize, save, start/stop watcher, purge, re-register shortcuts, broadcast to both windows | `paste.updateSettings(patch)` |
| `paste:set-pinned` | invoke | `{id,pinned}` | `{success}` | reorders index | `paste.setPinned(id,pinned)` |
| `paste:delete` | invoke | `id: unknown` | `{success}` | deletes blobs/content/index entry | `paste.remove(id)` |
| `paste:clear` | invoke | `keepPinned: unknown` | `{removed:number}` | deletes in parallel (16 max), keeps pinned if true | `paste.clear(keepPinned)` |
| `paste:copy` | invoke | `{id,asPlainText?}` | `{success}` | writes clipboard; suppresses watcher hash; image path uses `writeImage` | `paste.copy(id,asPlainText?)` |
| `paste:save-image` | invoke | `id: unknown` | `{success,path?,canceled?}` | `dialog.showSaveDialog`; suppresses blur while open; copies blob | `paste.saveImage(id)` |
| `paste:ask-in-chat` | send | `text: unknown` | — | `requestView('chat')`, then `covenant:chat-prompt` to main window | `paste.askInChat(text)` |

### 1.11 Notes (`src/main/ipc/notes.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `notes:list` | invoke | none | `NoteMeta[]` | sorted pinned/updated | `notes.list()` |
| `notes:get` | invoke | `id: unknown` | `Note / null` | validates id, reads `notes/{id}/note.json` | `notes.get(id)` |
| `notes:create` | invoke | `NoteCreateInput` | `Note` | UUID, writes note + index, emits `notes:changed` | `notes.create(input)` |
| `notes:save` | invoke | `NoteSaveInput` | `Note / null` | merges title/content/pinned/tags; preserves meeting metadata | `notes.save(input)` |
| `notes:delete` | invoke | `id: unknown` | `NoteMeta[]` | `rm -rf notes/{id}`, updates index, emits | `notes.delete(id)` |
| `notes:get-settings` | invoke | none | `NotesSettings` | — | `notes.getSettings()` |
| `notes:meeting:start` | invoke | `{captureSystemAudio?}` | `Note` | creates meeting note, status `recording`, status events | `notes.meeting.start(input)` |
| `notes:meeting:segment` | invoke | `{noteId,index,durationMs,data}` | `{success,error?}` | max 24 MiB; `notes/{id}/audio/segment-0000.webm`; `fixWebmDuration`; queues OpenAI transcription | `notes.meeting.appendSegment(payload)` |
| `notes:meeting:finish` | invoke | `{noteId,durationMs?}` | `Note / null` | waits queue, merges transcript, deletes audio if `keepAudio=false`, status completed/error | `notes.meeting.finish(payload)` |
| `notes:meeting:cancel` | invoke | `noteId` | `void` | deletes meeting note | `notes.meeting.cancel(id)` |
| `notes:meeting:summarize` | invoke | `noteId` | `Note / null` | AI recap stream (`notes:meeting-event`, `recap-done`) | `notes.meeting.summarize(id)` |
| `notes:meeting:retranscribe` | invoke | `noteId` | `Note / null` | re-reads saved segments, re-transcribes, finalizes | `notes.meeting.retranscribe(id)` |
| `notes:meeting:active` | send | `boolean` | — | tray mic badge + powerSaveBlocker + disable background throttling | `notes.meeting.setActive(bool)` |
| `notes:ai` | invoke | `NoteAiRequest` | `{id}` | validates note, streams `notes:ai-event` (50 ms coalescing) | `notes.ai.run(request)` |
| `notes:ai-cancel` | send | `id` | — | aborts stream | `notes.ai.cancel(id)` |

### 1.12 Chat / voice (`src/main/ipc/chat.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `covenant:chat-stream` | invoke | legacy `messages[]` **or** `{messages,terminalSessionId?,conversationId?}` | `{id}` | sanitizes; resolves provider; builds tools (web search/MCP/terminal/UI); streams `covenant:chat-stream-event`; records usage | `chat.askCovenantStream(messages,opts)` |
| `covenant:chat-cancel` | send | `streamId: string` | — | aborts matching `AbortController` (no sender ownership check) | `chat.cancelStream(id)` |
| `covenant:chat` | invoke | same message shape | `string` | non-streaming; uses MCP loop if tools exist, else Responses API | `chat.askCovenant(messages,opts)` |
| `voice:recording-active` | send | `boolean` | — | tray mic badge | `voice.setRecordingActive(bool)` |
| `voice:transcribe` | invoke | `ArrayBuffer` | `string` | OpenAI `gpt-4o-mini-transcribe`, `audio.webm`, `response_format:'text'`; requires OpenAI key | `voice.transcribe(buffer)` |

### 1.13 UI sandbox (`src/main/ipc/ui.ts`)

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `covenant:ui-sandbox-source` | invoke | none | `{charts:string,error?}` | reads `charts.js` from `out/renderer/sandbox` or `src/renderer/public/sandbox`; caches success only | `ui.getSandboxSource()` |

### 1.14 Covenant Code (`src/main/ipc/code.ts`)

Events: `code:event` sends every `CodeEngineEvent` to all subscribed senders; text/reasoning deltas coalesced per `sessionId/partId/messageId/type` every **50 ms**. `code:subscribe` attaches the sender; the service subscription is lazy/once.

| Channel | Kind | Request | Response | Side effects | Preload |
|---|---|---|---|---|---|
| `code:subscribe` | send | none | — | adds sender to broadcast set | `code.subscribe()` |
| `code:status` | invoke | none | `{success,status}` / `{success:false,error}` | reads runtime status | `code.getStatus()` |
| `code:auth:set` | invoke | `{key}` | `{success,status}` / error | safeStorage OpenCode key; clears model cache | `code.setApiKey(key)` |
| `code:auth:clear` | invoke | none | `{success,status}` / error | deletes key | `code.clearApiKey()` |
| `code:auth:test` | invoke | none | `{success,connected}` / error | connects + model listing | `code.testConnection()` |
| `code:models` | invoke | none | `{success,models}` / error | ensures connection, `listModels()` | `code.listModels()` |
| `code:agents:list` | invoke | none | `{success,agents}` / error | ensures connection | `code.listAgents()` |
| `code:agents:switch` | invoke | `{sessionId,agent}` | `{success}` / error | switches agent | `code.switchAgent(payload)` |
| `code:projects:list` | invoke | none | `{success,projects}` / error | reads app store | `code.listProjects()` |
| `code:projects:add` | invoke | `{directory,name?,connectionId?}` | `{success,projects}` / error | local `statSync` dir check, remote `statRemote`; max 50 | `code.addProject(dir,name?,conn?)` |
| `code:projects:remove` | invoke | `id` | `{success,projects}` / error | removes | `code.removeProject(id)` |
| `code:connections:list` | invoke | none | `{success,connections,activeConnectionId}` / error | local connection always first | `code.listConnections()` |
| `code:connections:add` | invoke | `{name?,host,port?,username,authMethod,privateKeyPath?}` | `{success,connections,activeConnectionId}` / error | max 50, UUID | `code.addConnection(payload)` |
| `code:connections:update` | invoke | `{id,patch}` | `{success,connections}` / error | normalizes patch; drops browse session | `code.updateConnection(id,patch)` |
| `code:connections:remove` | invoke | `id` | `{success,connections,activeConnectionId}` / error | deletes SSH credential + browse session; switches to local if active | `code.removeConnection(id)` |
| `code:connections:select` | invoke | `id` | `{success,activeConnectionId}` / error | tears down old runtime, activates new | `code.selectConnection(id)` |
| `code:connections:test` | invoke | `id` | `{success,status}` / error | SSH/runtime probe | `code.testMachine(id)` |
| `code:connections:set-credential` | invoke | `{id,password?,passphrase?}` | `{success}` / error | safeStorage `code/ssh.enc`; does **not** validate id exists | `code.setConnectionCredential(payload)` |
| `code:remote:browse` | invoke | `{connectionId,path?}` | `{success,...RemoteBrowseResult}` / error | SFTP list; retries once on stale session | `code.browseRemote(conn,path?)` |
| `code:pick-file` | invoke | none | `{success,path?}` / error | `dialog.showOpenDialog({openFile,showHiddenFiles})` | `code.pickFile()` |
| `code:pick-directory` | invoke | none | `{success,directory?}` / error | `dialog.showOpenDialog({openDirectory,createDirectory})` | `code.pickDirectory()` |
| `code:sessions:list` | invoke | `{directory?}` | `{success,sessions}` / error | ensures connection | `code.listSessions(dir?)` |
| `code:sessions:create` | invoke | `{directory,model?,agent?,title?}` | `{success,session}` / error | directory required; model defaults `opencode-go`, variant from settings | `code.createSession(payload)` |
| `code:sessions:delete` | invoke | `sessionId` | `{success}` / error | ensures connection | `code.deleteSession(id)` |
| `code:sessions:transcript` | invoke | `sessionId` | `{success,transcript}` / error | ensures connection | `code.getTranscript(id)` |
| `code:prompt` | invoke | `{sessionId,text}` | `{success,userMessageId?}` / error | ensures connection; trims text | `code.prompt(payload)` |
| `code:interrupt` | invoke | `sessionId` | `{success}` / error | aborts turn | `code.interrupt(id)` |
| `code:revert:stage` | invoke | `{sessionId,messageId}` | `{success} & EngineStageRevert` / error | stages rollback | `code.stageRevert(payload)` |
| `code:revert:clear` | invoke | `sessionId` | `{success}` / error | clears staged revert | `code.clearRevert(id)` |
| `code:switch-model` | invoke | `{sessionId,model}` | `{success}` / error | provider defaults `opencode-go` | `code.switchModel(payload)` |
| `code:permissions:list` | invoke | `sessionId` | `{success,requests}` / error | pending permission requests | `code.listPermissions(id)` |
| `code:permissions:reply` | invoke | `{sessionId,requestId,reply:'once'/'always'/'reject'}` | `{success}` / error | allowlist reply | `code.replyPermission(payload)` |
| `code:forms:list` | invoke | `sessionId` | `{success,forms}` / error | pending forms | `code.listForms(id)` |
| `code:forms:reply` | invoke | `{sessionId,formId,answer}` | `{success}` / error | normalizes values to string/number/boolean/string[] | `code.replyForm(payload)` |
| `code:forms:cancel` | invoke | `{sessionId,formId,message?}` | `{success}` / error | cancels form | `code.cancelForm(payload)` |
| `code:diff` | invoke | `sessionId` | `{success,diff}` / error | file diffs | `code.getDiff(id)` |
| `code:settings:get` | invoke | none | `{success,settings}` / error | reads `config.code` | `code.getSettings()` |
| `code:settings:set` | invoke | `Partial<CodeSettings>` | `{success,settings}` / error | merge + normalize + write + `applySettings` | `code.setSettings(patch)` |
| `code:logs:open` | invoke | none | `{success}` / error | `shell.showItemInFolder(log file)` | `code.openLogs()` |
| `code:runtime:restart` | invoke | none | `{success,status}` / error | dispose + reactivate + connect | `code.restartRuntime()` |
| `code:logs` | invoke | none | `{success,logs:string[]}` / error | runtime log buffer | `code.getLogs()` |
| `code:activity:ack` | invoke | none | `{success}` | marks all sessions seen, republishes activity | `code.ackActivity()` |

---

## 2. Window / tray / shortcut behavior

### 2.1 Main command window options

`src/main/windows/index.ts:179-263`

| Option | Value | Platform |
|---|---|---|
| size | `width=max(800, round(workArea.width*0.8))`, `height=max(520, round(workArea.height*0.8))` | all |
| position | centered horizontally; `y=workArea.y+workArea.height-height-48` | all |
| `show` | `false` | all |
| `frame` | `false` | all |
| `transparent` | `true` | all |
| `backgroundColor` | `rgba(0,0,0,0)` | all |
| `backgroundMaterial` | `'none'` on Windows, omitted elsewhere | Windows |
| `resizable` | `false` | all |
| `skipTaskbar` | `true` | all |
| `alwaysOnTop` | `true` | all |
| `hasShadow` | `false` | all |
| `thickFrame` | `false` | Windows |
| `icon` | `tray-icon-light.png` | all |
| `webPreferences.preload` | `out/preload/index.js` | all |
| `webPreferences.sandbox` | `false` | all |
| `webPreferences.contextIsolation` | `true` | all |
| `webPreferences.nodeIntegration` | `false` | all |
| `webPreferences.backgroundThrottling` | `true` | all |

Post-creation:
- Windows: `setBackgroundMaterial('none')` in try/catch; re-apply transparent background (`:217-226`).
- macOS: transparent background via `setBackgroundColor` (`:228-230`); **never vibrancy**.
- `did-finish-load` injects `html, body, #root, :root { background: transparent !important; }` (`:232-237`).
- `render-process-gone` resets pointer state and clears meeting/voice recording flags (`:239-243`).
- `ready-to-show` does nothing: window waits for a shortcut (`:245-247`).
- `blur` hides when visible, not pinned, not voice-recording, not paste-blur-suppressed (`:249-255`).
- `setWindowOpenHandler` opens every URL externally and denies in-app windows (`:257-260`).

### 2.2 Settings window

`src/main/windows/index.ts:265-333`

- Existing window: optional `navigate-settings-tab`; reposition; restore if minimized, else show; focus.
- New: 1024×576, min 800×450, title `Covenant Settings`, `show:false`, `transparent:true`, `autoHideMenuBar:true`, transparent background.
- macOS: `titleBarStyle:'hidden'`, `trafficLightPosition:{x:12,y:14}`; other OS: `frame:false`.
- `setAspectRatio(16/9)`.
- `ready-to-show` → show+focus; `show` → `settings-shown(false)`; `restore` → `settings-shown(true)`; `closed` → null.
- Position: anchor on visible main-window center, else cursor; `screen.getDisplayNearestPoint`; centered in work area, clamped to `x/y >= workArea`.
- Same `setWindowOpenHandler` externalize+deny.

### 2.3 Hash routing / renderer entry

`loadRendererWindow` (`src/main/windows/index.ts:140-164`):

| Mode | Main window | Settings |
|---|---|---|
| dev (`ELECTRON_RENDERER_URL`) | `loadURL(rendererUrl)` | `loadURL(<url>#/settings?tab=<encoded>)` |
| packaged | `loadFile(out/renderer/index.html)` | `loadFile(index.html,{hash:'settings?tab=<encoded>'})` or `hash:'settings'` |

Renderer routes by `location.hash` in `src/renderer/src/main.tsx`: `#settings` / `#/settings` → Settings, `#paste` → PasteManager, else App. No router library.

### 2.4 Show / hide / view state machine

State: `isVisible`, `isPinned`, `currentView`, `isMeetingRecording`, `isVoiceRecording`, `rendererReadyResolver`, `hideTimer`, pointer state.

`showWindow(view='bar')` (`:539-568`):
1. clear hide timer.
2. `mainWindow.setBounds(getMainWindowLayout())` — repositions under the cursor's display.
3. `resetPointerInteraction()` (starts interactive).
4. `isVisible=true`, `currentView=view`.
5. send `toggle-visibility(true, view, 'prepare')`.
6. wait for renderer `renderer-ready-to-show` **or 160 ms** (`RENDERER_READY_TIMEOUT_MS`).
7. `show()`, `focus()`, `startPointerTracking()`, send `toggle-visibility(true, view, 'animate')`.

`hideWindow()` (`:601-618`):
1. `stopPointerTracking(true)` (windows become click-through).
2. `pointerDown=false`.
3. send `toggle-visibility(false)`.
4. `isVisible=false`, `isPinned=false`, `currentView=null`.
5. `setTimeout(completeHide, 700)` (`RENDERER_EXIT_TIMEOUT_MS`); renderer can call `renderer-exit-complete` earlier.

`completeHide()` (`:528-537`): clears timer, no-op if visible/gone, resets pointer, `hide()`, `webContents.navigationHistory.clear()` (`scheduleSleepModeCleanup`, `:620-627`).

`requestView(view)` (`:577-592`):
- hidden → `showWindow(view)`
- same current view → `hideWindow()`
- different view → `currentView=view`, send `set-view(view)` (no close).

`reportView(view)` (`:597-599`): updates `currentView` only while visible; `popup` is a report-only sentinel.

### 2.5 Pin behavior

- `set-pinned` IPC sets `isPinned`.
- `togglePin` global shortcut (`:773-784`): hidden → `showWindow()` + `isPinned=true`; visible → flip. Sends `pinned-changed(boolean)`.
- Hide always clears `isPinned`.

### 2.6 Tray

`createTray` (`:980-1032`), `destroyTray` (`:1034-1044`).

- Idempotent: destroys existing `Tray` first (Windows ghost icons).
- Assets resolved from `out/main/assets` first, then `src/main/assets`.
- macOS: picks `tray-icon-dark.png` when `nativeTheme.shouldUseDarkColors`, else light; rebuilds on `nativeTheme 'updated'` (listener attached once). Other OS: always light.
- Icon built at runtime (`buildTrayIcon(state, recording)`):
  - 16 pt / 32 px @2x.
  - Activity dot bottom-right: `running` blue `#3B82F6`, `awaiting` amber `#F59E0B`, `finished` green `#22C55E`, `error` red `#EF4444`; ring white.
  - Recording mic badge top-right red `#EF4444` when meeting or voice recording.
- Tooltip: `Covenant — Meeting recording · Voice recording · Code: …`, else `Covenant - <openApp shortcut or Disabled>`.
- Context menu order:
  1. `Stop meeting recording` (if recording), separator
  2. `Stop voice recording` (if recording), separator
  3. disabled `Code: …` label (if activity), `Open Code`, separator
  4. `Open Covenant` → `showWindow()`
  5. `Open Notes` → `requestView('notes')`
  6. `Settings` → `createSettingsWindow()`
  7. separator
  8. `Check for Updates…`, `Open logs folder`
  9. separator
  10. `Quit Covenant` → `app.quit()`
- Left click toggles visibility.
- `before-quit`/`will-quit` destroy tray.

### 2.7 Global shortcuts

Defaults (`src/shared/config.ts:247-257`), normalized by `normalizeShortcuts` (`:267-287`) with migration `Ctrl+Alt+V → Alt+V` for `openPaste`.

| Config key | Default | Action | Registered when |
|---|---|---|---|
| `openApp` | `Alt+Space` | `requestView('bar')` | always |
| `openLastConversation` | `Ctrl+Alt+Space` | `requestView('chat')` | always |
| `openAppTerminal` | `Alt+T` | `requestView('terminal')` | always |
| `openTasks` | `Alt+L` | `requestView('tasks')` | always |
| `openPaste` | `Alt+V` | `requestView('paste')` | only if `pasteManager.enabled` |
| `openNotes` | `Alt+N` | `requestView('notes')` | always |
| `openCode` | `Alt+C` | `requestView('code')` | always |
| `toggleCodeMode` | `Alt+M` | sends `toggle-code-mode` (does **not** change view) | always |
| `togglePin` | `Alt+P` | show+toggle pinned | always |

`registerShortcuts` calls `globalShortcut.unregisterAll()` first, then registers each non-empty value, logs a warning on failure/exception, and updates tray tooltip with `openApp`. Re-run on `update-shortcuts` and `paste:update-settings`.

### 2.8 Click-through regions (Windows / macOS)

Problem: Electron's `setIgnoreMouseEvents(...,{forward:true})` installs a global `WH_MOUSE_LL` hook on Windows, which delays system-wide input. Solution: renderer reports interactive rectangles; main polls the cursor.

Algorithm (`src/main/windows/index.ts:640-730`, `pointerRegions.ts`):
1. Renderer sends `set-interactive-regions(regions, viewport)`; only accepted from the main window and only Windows + visible.
2. `normalizeInteractiveRegions`: array capped at **128**; each `x/y/width/height` must be finite numbers; drop `width<=0` or `height<=0`.
3. `normalizeInteractiveViewport`: finite positive `width/height`; malformed keeps previous viewport.
4. `hasInteractiveRegions=true`; immediately `tickPointer()`.
5. Every **40 ms** (`POINTER_POLL_MS`), if Windows+visible:
   - if no regions/viewport → force interactive (`setWindowsIgnore(false)`) so first frame is clickable.
   - `bounds = mainWindow.getContentBounds()` (DIPs).
   - `point = screen.getCursorScreenPoint()`.
   - `local = screenPointToViewportPoint(point,bounds,viewport)`:
     `scaleX = bounds.width / viewport.width`, `scaleY = bounds.height / viewport.height`,
     `x = (point.x - bounds.x)/scaleX`, `y = (point.y - bounds.y)/scaleY`.
   - `inside = pointerDown || isPointInInteractiveRegions(local.x,local.y,regions)`.
   - `setWindowsIgnore(!inside)` → `setIgnoreMouseEvents(ignore)`.
6. `set-pointer-down(true)` keeps the window interactive during drag/selection.
7. On hide/reset: stop timer, clear regions, `setIgnoreMouseEvents(false)`.
8. macOS: uses renderer-driven `set-ignore-mouse-events` with `{forward:true}`; Windows ignores that IPC to avoid fighting the poll.
9. Linux: `applyMouseIgnore` returns early — no click-through.

### 2.9 Custom protocols / deep links

| Scheme | Registration | URL shape | Handler |
|---|---|---|---|
| `covenant-paste` | privileged before ready (`index.ts:38-42`), `protocol.handle` in `registerPasteProtocol` (`windows/index.ts:344-372`) | `covenant-paste://thumb/<id>` or `covenant-paste://full/<id>` (hostname `thumb` → thumbnail, anything else → full) | `PasteManager.getImageFilePath`; `content-type` inferred from extension (jpg/jpeg, bmp, gif, webp, else png); `cache-control:no-cache`; 404/500 responses |
| `covenant-note` | privileged before ready (`index.ts:43-46`), `protocol.handle` in `registerNotesProtocol` (`notes/audioProtocol.ts:81-147`) | `covenant-note://audio/<noteId>/segment-0000.webm` | note id regex, file regex `/^segment-\d{1,6}\.webm$/`, path traversal check, lazy `fixWebmDuration`, HTTP Range (206/416), `audio/webm` |

There is **no** `covenant://` app deep-link, no `setAsDefaultProtocolClient`, no `open-url` handler. "Deep link" surface is limited to the two custom schemes above + `second-instance`.

### 2.10 Multi-display / DPI

- Main window always repositions on `showWindow()` to the display nearest the cursor (`getMainWindowLayout`, `:103-118`).
- Settings anchors to visible main window center or cursor (`getSettingsWindowPosition`, `:120-138`).
- Content bounds are DIPs; renderer viewport CSS pixels are mapped with independent X/Y scale for hit-testing (`screenPointToViewportPoint`).
- No saved window position; every show recomputes.

### 2.11 Renderer event broadcasts (`covenant:*` and UI events)

`safeSend` skips destroyed contents (`broadcast.ts:20-24`).

| Channel | Payload | Sender | Preload listener |
|---|---|---|---|
| `toggle-visibility` | `(visible:boolean, view?:WindowView, phase?:'prepare'/'animate')` | `showWindow` / `hideWindow` / terminal send-to-active | `window.onToggleVisibility` |
| `set-view` | `WindowView` | `requestView` | `window.onSetView` |
| `toggle-code-mode` | none | `toggleCodeMode` | `window.onToggleCodeMode` |
| `pinned-changed` | `boolean` | `togglePinnedWindow` | `window.onPinnedChanged` |
| `navigate-settings-tab` | `string` | `createSettingsWindow` | `window.onNavigateSettingsTab` |
| `settings-shown` | `boolean` (isRestore) | settings `show`/`restore` | `window.onSettingsShown` |
| `covenant:chat-prompt` | `string` | `paste:ask-in-chat` | `window.onChatPrompt` |
| `covenant:chat-stream-event` | `ChatStreamEvent` | `chat:stream` | `chat.onStreamEvent` |
| `code:event` | `CodeEngineEvent` | code IPC | `code.onEvent` |
| `code-activity-status` | `CodeActivitySummary` | code activity tracker | `code.onActivityStatus` |
| `notes:changed` | `NoteMeta[]` | notes feature | `notes.onChanged` |
| `notes:meeting-event` | `NoteMeetingEvent` | meeting recorder/recap | `notes.meeting.onEvent` |
| `notes:meeting-stop` | none | `stopMeetingRecording` | `notes.meeting.onStopRequest` |
| `notes:ai-event` | `NoteAiEvent` | notes AI | `notes.ai.onEvent` |
| `voice:stop-recording` | none | `stopVoiceRecording` | `voice.onStopRequest` |
| `terminal:data` | `{sessionId,chunk}` | terminal IPC | `terminal.onData` |
| `terminal:exit` | `TerminalExitPayload` | terminal IPC | `terminal.onExit` |
| `terminal:state-changed` | `{sessionId,state}` | terminal IPC | `terminal.onStateChanged` |
| `terminal:approval-request` | `TerminalApprovalRequest` | `terminal/approval.ts` | `terminal.onApprovalRequest` |
| `workflow-log` | `WorkflowLogPayload` | workflow execute | `onWorkflowLog` |
| `workflow-status-update` | `WorkflowStatusUpdatePayload` | workflow execute | `onWorkflowStatusUpdate` |
| `tasks:updated` | `Task[]` | tasks feature | `store.onTasksUpdated` |
| `update-status` | `UpdateStatus` | updater | `config.onUpdateStatus` |
| `theme-updated` | `string` | config IPC | `config.onThemeUpdated` |
| `terminal-font-updated` | `string` | config IPC | `config.onTerminalFontUpdated` |
| `button-visibility-updated` | `ButtonVisibility` | config IPC | `config.onButtonVisibilityUpdated` |
| `launcher-show-system-apps-updated` | `boolean` | config IPC | `config.onLauncherShowSystemAppsUpdated` |
| `chat-model-updated` | `string` | config IPC | `config.onChatModelUpdated` |
| `chat-provider-updated` | `string` | config IPC | `config.onChatProviderUpdated` |
| `opencode-chat-model-updated` | `string` | config IPC | `config.onOpencodeChatModelUpdated` |
| `opencode-plan-updated` | `string` | config IPC | **no listener exposed** |
| `web-search-settings-updated` | partial settings | config IPC | `config.onWebSearchSettingsUpdated` |
| `reasoning-effort-updated` | `string` | config IPC | `config.onReasoningEffortUpdated` |
| `auto-collapse-reasoning-updated` | `boolean` | config IPC | `config.onAutoCollapseReasoningUpdated` |
| `texture-intensity-updated` | `number` | config IPC | `config.onTextureIntensityUpdated` |
| `notes-settings-updated` | `NotesSettings` | config IPC | `config.onNotesSettingsUpdated` |
| `shortcuts-updated` | `ShortcutConfig` | config IPC | `config.onShortcutsUpdated` |
| `paste:changed` | none | paste manager | `paste.onChanged` |
| `paste:settings-updated` | `PasteManagerSettings` | paste IPC | `paste.onSettingsUpdated` |

---

## 3. System API surface

### 3.1 Electron main

| API | Reference | Use |
|---|---|---|
| `app` | `src/main/index.ts:1`, `:55`, `:61`, `:75`, `:81`, `:90`, `:100`, `:149`, `:157`, `:165`, `:170` | lifecycle, lock, dock, login item, AppUserModelID, quit |
| `app.getPath('userData')` | `config/configStore.ts:81`; `index.ts:121`; `features/notes.ts:21`; `paste` base; `fontManager.ts:178`; credentials dirs | persistence root |
| `app.getAppPath()` | `ipc/ui.ts:15`; `code/opencodeBinary.ts:59` | dev sandbox assets / bundled CLI |
| `app.getVersion()` | `index.ts:93`; `ai/provider.ts:87`; `updater.ts:56` | User-Agent, MCP client, update status |
| `app.isPackaged` | `logger.ts:14` | console log level |
| `app.requestSingleInstanceLock` | `index.ts:55` | single instance |
| `app.setLoginItemSettings` | `index.ts:102`; `ipc/config.ts:127` | startup |
| `app.setAppUserModelId` | `index.ts:90` | Windows notifications |
| `app.dock.hide` | `index.ts:82` | macOS background app |
| `app.getFileIcon` | `installedApps.ts:572`, `:599` | Windows/Linux icons |
| `BrowserWindow` | `windows/index.ts:182`, `:283`; `updater.ts:65`; `ipc/code.ts:359` | windows, broadcast, dialog parent |
| `BrowserWindow.fromWebContents` | `ipc/code.ts:359`, `:375` | dialog parent |
| `webContents.send` | `windows/index.ts`; `broadcast.ts:23`; IPC modules | renderer events |
| `webContents.insertCSS` | `windows/index.ts:234` | transparent roots |
| `webContents.setWindowOpenHandler` | `windows/index.ts:257`, `:327` | externalize links |
| `webContents.setBackgroundThrottling` | `windows/index.ts:420` | keep meeting capture alive |
| `webContents.navigationHistory.clear()` | `windows/index.ts:626` | drop history while hidden |
| `webContents.mainFrame` | `windows/index.ts:389` | display-media request origin check |
| `ipcMain.handle/on` | `src/main/ipc/*` | IPC registration |
| `contextBridge.exposeInMainWorld` | `src/preload/index.ts:962` | `window.api` |
| `ipcRenderer.send/invoke/on/removeListener` | `src/preload/index.ts` (247 call sites) | bridge |
| `clipboard.writeText` | `src/preload/index.ts:785` | preload direct clipboard write |
| `protocol.registerSchemesAsPrivileged` | `src/main/index.ts:38` | custom schemes |
| `protocol.handle` | `windows/index.ts:346`; `notes/audioProtocol.ts:83` | serve paste images / note audio |
| `screen.getCursorScreenPoint` | `windows/index.ts:104`, `:122`, `:672` | positioning + hit-test |
| `screen.getDisplayNearestPoint` | `windows/index.ts:105`, `:131` | multi-display |
| `globalShortcut.register/unregisterAll` | `windows/index.ts:872-977`; `index.ts:171` | shortcuts |
| `Tray` | `windows/index.ts:59`, `:1010` | tray |
| `Tray.setImage/setToolTip/setContextMenu/destroy` | `windows/index.ts:855-857`, `:1036` | tray UI |
| `Menu.buildFromTemplate` | `windows/index.ts:849` | tray menu |
| `nativeImage.createFromPath/createFromBitmap/createThumbnailFromPath` | `trayIcon.ts:64`, `:70`, `:145`; `installedApps.ts:459`, `:474`; `pasteManager.ts:115`, `:258` | icons |
| `nativeTheme.shouldUseDarkColors` / `on('updated')` | `trayIcon.ts:56`; `windows/index.ts:1017` | macOS tray art |
| `powerSaveBlocker.start/isStarted/stop` | `windows/index.ts:425-431`, `:475-476` | prevent suspension during meeting |
| `desktopCapturer.getSources({types:['screen']})` | `windows/index.ts:395` | system audio loopback |
| `session.defaultSession.setDisplayMediaRequestHandler` | `windows/index.ts:381` | meeting capture |
| `session.defaultSession.clearStorageData` | `ipc/excalidraw.ts:70` | reset excalidraw.com |
| `session.defaultSession.setProxy` + `app.on('login')` | `proxy.ts:65`, `:77`, `:45` | mirror proxy to Chromium |
| `Notification.isSupported` / `new Notification().show()` | `updater.ts:89-95`; `code/codeActivity.ts:263-268` | update/code notifications |
| `shell.openExternal` | `windows/index.ts:258`, `:328`; `ipc/dialog.ts:75`; `updater.ts:178`, `:318` | open links/releases |
| `shell.openPath` | `logger.ts:41`; `features/appLauncher.ts:59` | logs folder / `.lnk` launch |
| `shell.showItemInFolder` | `ipc/code.ts:630` | reveal log file |
| `shell.readShortcutLink` | `installedApps.ts:175`, `:561` | resolve Windows `.lnk` |
| `dialog.showOpenDialog` | `ipc/code.ts:361-378` | file/dir pickers |
| `dialog.showSaveDialog` | `ipc/paste.ts:88-89` | save clipboard image |
| `safeStorage.isEncryptionAvailable/encryptString/decryptString` | `code/codeCredentials.ts:20-60`; `ai/search/credentials.ts:17-50`; `code/ssh/sshCredentials.ts:28-55` | encrypted secrets |
| `systemPreferences` | — | **not used** |
| `powerMonitor` | — | **not used** |

### 3.2 Node / runtime

| API | Reference | Use |
|---|---|---|
| `fs` sync (`existsSync`, `mkdirSync`, `readFileSync`, `writeFileSync`, `statSync`, `rmSync`) | `config/configStore.ts`; credentials; `codeService.ts`; `windows/index.ts:171-176` | config/secrets/assets |
| `fs.promises` (`readFile`, `writeFile`, `mkdir`, `rm`, `readdir`, `copyFile`, `rename`, `stat`, `unlink`) | `paste/pasteStore.ts`; `features/notes.ts`; `notes/audioProtocol.ts`; `notes/meetingRecorder.ts`; `installedApps.ts`; `fontManager.ts`; `workflows.ts` | persistence |
| `path` (`join`, `resolve`, `relative`, `dirname`, `extname`) | throughout main | path safety |
| `os.homedir()` | `installedApps.ts:115` | `~/Applications` |
| `os.tmpdir()` | `installedApps.ts:455`; `workflows.ts:257`; `code/ssh/remoteBinary.ts:76` | temp icons/scripts/binaries |
| `crypto.randomUUID` | `ipc/chat.ts:92`; `paste/pasteStore.ts:199`; `features/*`; `code` | ids |
| `crypto.createHash('sha1')` | `paste/clipboardCapture.ts:152` | clipboard hash |
| `child_process.execFile` | `fontManager.ts:7`, `:113`, `:140`, `:153` | font enumeration |
| `child_process.spawn` | `installedApps.ts:440`; `workflows.ts:267`; `features/appLauncher.ts:11`; `code/opencodeRuntime.ts:96`; `terminalManager.ts:178` (node-pty) | processes |
| `child_process.execFileSync` | `code/opencodeBinary.ts:107`; `code/ssh/remoteBinary.ts:84` | version/tar |
| `spawn('taskkill', ['/pid',pid,'/t','/f'])` | `code/opencodeRuntime.ts:186` | Windows runtime kill |
| `node-pty` (`spawn`, `onData`, `onExit`, `write`, `resize`, `kill`) | `terminalManager.ts:56`, `:178-247`, `:407-425` | PTY |
| `ssh2` (`Client`, exec, SFTP) | `code/ssh/sshClient.ts:139-178`; `code/ssh/remoteBrowse.ts`; `code/ssh/sshCodeRuntime.ts` | remote code |
| `undici` `ProxyAgent` / `Agent` | `services/proxyDispatcher.ts:56-68` | proxy/TLS |
| `undici` `Dispatcher` | `services/mcpClient.ts:2`, `:22` | MCP HTTP |
| `fetch` / `AbortController` | `ipc/dialog.ts:31`; `paste/linkPreview.ts:74`; `ai/search/http.ts:75`; `ai/modelCatalog.ts:153`; `ai/opencodeUsageClient.ts:58`; `services/usageClient.ts:56`; `updater.ts:139` | HTTP |
| `File`, `Blob`, `Buffer` | `ipc/chat.ts:281`; `notes/transcription.ts:32`; `paste` | uploads |
| `process.env` | `OPENAI_API_KEY` (`ai/provider.ts:54`), `OPENAI_PROXY_URL/HTTPS_PROXY/HTTP_PROXY` (`proxy.ts:5-8`), `SHELL` (`terminalManager.ts:112`), `APPDATA/ProgramData` (`installedApps.ts:121-122`), `USERPROFILE` (`terminalManager.ts:175`), `ELECTRON_RENDERER_URL` (`windows/index.ts:145`) | env |
| `process.cwd()` | `index.ts:49`; `terminalManager.ts:176` | `.env`, default PTY cwd |
| `process.execPath` | `index.ts:105` | login item |
| `process.resourcesPath` | `code/opencodeBinary.ts:48` | bundled OpenCode CLI |
| `process.platform` | throughout | OS branches |
| `stream.Readable.toWeb` / `createReadStream` | `notes/audioProtocol.ts:77-78` | audio streaming |
| `node:vm` | `src/main/ui/generatedValidation.ts` (not in this scope but main) | sandbox validation |
| `parse5` | main UI validation | HTML parsing |

### 3.3 Libraries initialized in main

| Library | Where | Purpose |
|---|---|---|
| `electron-log/main` | `logger.ts` | file/console logging, crash handlers |
| `electron-store` | `store/appStore.ts`, `notesIndexStore.ts`, `usageStore.ts` | JSON persistence with schema |
| `electron-updater` | `updater.ts:42` | Windows auto-update; lazy-loaded |
| `dotenv` | `index.ts:49` | `.env` at cwd |
| `@electron-toolkit/utils` `is.dev` | `windows/index.ts:17`, `:145` | dev URL branch |
| `openai` SDK | `openai/sdk.ts`, `openai/client.ts` | Responses/audio |
| `@opencode/client` | `code/localCodeEngine.ts`, `codeEngine.ts` | OpenCode SDK |
| `ssh2` | `code/ssh/*` | SSH/SFTP |
| `node-pty` | `terminalManager.ts` | PTY |
| `undici` | proxy dispatcher/MCP | HTTP dispatcher |
| `postcss` | main UI validation | CSS parsing |

---

## 4. Persistence layout

Root: `app.getPath('userData')` (Electron resolves per OS: Windows `%APPDATA%\Covenant`, macOS `~/Library/Application Support/Covenant`, Linux `$XDG_CONFIG_HOME/Covenant` or `~/.config/Covenant`).

| Path | Format | Writer | Notes |
|---|---|---|---|
| `config.json` | pretty JSON (2 spaces) | `config/configStore.ts:258-270` | `AppConfig`; rewritten on every `updateConfig`; normalized on read |
| `preprompts.json` | electron-store JSON | `store/appStore.ts` | app domain store (`name:'preprompts'`), schema below |
| `notes-index.json` | electron-store JSON | `store/notesIndexStore.ts` | `{notes: NoteMeta[]}`, seeded once from legacy `preprompts.notes` |
| `ai-usage.json` | electron-store JSON | `store/usageStore.ts` | `{aiUsageEntries: AiUsageEntry[]}`, seeded once from legacy `preprompts.aiUsageEntries` |
| `terminal-fonts.json` | JSON | `fontManager.ts:197-205` | `{generatedAt:number, fonts:string[]}`, TTL 7 days |
| `paste/index.json` | JSON | `paste/pasteStore.ts` | `{version:1, entries: PasteItemMeta[]}` |
| `paste/items/{uuid}.json` | JSON | `pasteStore.add` | `{text?, html?}` for large/rich payloads |
| `paste/blobs/{uuid}.{png/jpg/bmp}` | binary | `pasteStore.add` | image bytes, never base64 in index |
| `paste/blobs/{uuid}.thumb.png` | binary | `pasteStore.add` | ≤480 px wide thumbnail |
| `notes/{noteId}/note.json` | compact JSON | `features/notes.ts:99-106` | full `Note` incl. meeting metadata |
| `notes/{noteId}/audio/segment-0000.webm` | binary WebM | `notes/meetingRecorder.ts:163-169` | `segment-\d{1,6}.webm`, max 24 MiB each |
| `code/auth.enc` | safeStorage blob | `code/codeCredentials.ts` | OpenCode Go API key |
| `code/ssh.enc` | safeStorage blob | `code/ssh/sshCredentials.ts` | encrypted JSON map `{connectionId:{password?,passphrase?}}` |
| `ai/search-{searxng,tavily,exa}.enc` | safeStorage blob | `ai/search/credentials.ts` | per-provider search secret |
| `code/opencode/config/opencode/opencode.json` | pretty JSON | `code/codeService.ts:273-285` | managed OpenCode config |
| `code/opencode/...` | runtime data | `code/opencodeRuntime.ts:73` | XDG-style runtime root |
| `code/remote-bin/{target}` | binary | `code/ssh/remoteBinary.ts:34` | downloaded remote OpenCode binary |
| `logs/main.log` (electron-log default) | text | `logger.ts` | path exposed via `code:logs:open` / tray |

### 4.1 `config.json` keys, defaults, normalization

`DEFAULT_CONFIG` (`src/main/config/configStore.ts:41-78`); `AppConfig` (`src/shared/config.ts:296-336`).

| Key | Default | Normalization / validation |
|---|---|---|
| `apiKey` | `''` | any string; **plaintext**; trimmed on save |
| `adminApiKey` | `''` | `normalizeAdminApiKey`: string trim else `''` |
| `usageProjectId` | `''` | string trim else `''` |
| `themeGradient` | `from-[#1B1C1F] to-[#161719]` | `normalizeThemeGradient`: legacy migration map, allowlist or `CUSTOM_GRADIENT_PATTERN`, else default |
| `proxyUrl` | `''` | trim; empty → default |
| `launchOnStartup` | `true` | boolean else default |
| `terminalFont` | `Cascadia Mono, Consolas, "Courier New", monospace` | `normalizeTerminalFont` extracts first family, strips quotes; empty → default |
| `preferredShell` | `undefined` | string trim if non-empty |
| `mcpServers` | `[]` | `normalizeStoredMcpServers`: drop invalid, assign UUID, normalize auth/headers/tools |
| `buttonVisibility` | `{workflow:true,tasks:true,notes:true,code:true}` | each boolean else default |
| `chatModel` | `gpt-6-luna` | `normalizeChatModelId`; legacy `gpt-5.6-luna→gpt-6-luna`, `gpt-5.6-terra→gpt-6.1-sol` |
| `chatProvider` | `openai` | `normalizeChatProvider` allowlist (`openai`/`opencode`) |
| `opencodeChatModel` | `gpt-6-luna` | string trim else default |
| `opencodePlan` | `go` | `normalizeOpenCodePlan` (`go`/`payg`) |
| `webSearchProvider` | `auto` | `normalizeWebSearchProvider`; one-time migration if marker absent and old value undefined/`openai` |
| `webSearchSearxngUrl` | `undefined` | string trim or `undefined` |
| `webSearchSearxngAuthType` | `none` | `none`/`basic`/`bearer` |
| `webSearchSearxngUsername` | `''` | string trim |
| `webSearchSearxngAllowInsecure` | `false` | `=== true` |
| `webSearchBypassProxyForLocal` | `true` | boolean else `true` |
| `webSearchFallbackProvider` | `none` | `none` or provider allowlist |
| `webSearchTimeoutMs` | `45000` | finite number clamped 3000–120000, rounded |
| `webSearchProviderMigrated` | `true` | `=== true` or migration happened |
| `reasoningEffort` | `low` | `normalizeReasoningEffort` or default |
| `enableWebSearch` | `true` | boolean else default |
| `autoCollapseReasoning` | `true` | boolean else default |
| `enableGenerativeUi` | `true` | boolean else default |
| `enableGeneratedUi` | `true` | boolean else default |
| `launcherShowSystemApps` | `false` | boolean else default |
| `shortcuts` | table in §2.7 | `normalizeShortcuts`, plus `Ctrl+Alt+V→Alt+V` migration |
| `textureIntensity` | `0` | numeric clamp 0–100, rounded |
| `pasteManager` | see §4.2 | `normalizePasteManagerSettings` |
| `notes` | `{captureSystemAudio:true,keepAudio:true,transcriptionModel:'gpt-4o-transcribe-diarize',transcriptionLanguage:'',summaryModel:'',summaryPrompt:''}` | model allowlist; language trim ≤12; summary prompt ≤20 000 |
| `code` | `{autoStart:false,defaultModel:'',defaultVariant:'',permission:{edit:'ask',bash:'ask',external_directory:'ask',webfetch:'allow'},serverPort:0,notifyOnAwaiting:true,notifyOnFinish:true}` | `normalizeCodeSettings`: permission allowlist, port 0–65535 else 0 |
| `hasOnboarded` | `false` | boolean else `false` |
| `autoUpdate` | `true` | boolean else `true` |

`readConfig` cache behavior (`configStore.ts:217-306`):
- In-memory cache; validates file `mtimeMs` at most once per **1000 ms**.
- Missing file → `writeConfig(DEFAULT_CONFIG)`.
- Parse error → overwrite with defaults.
- First successful read per process rewrites the normalized config to align schema.
- `updateConfig` = read + `normalizeConfig({...current,...patch})` + write.

### 4.2 `PasteManagerSettings` (`src/shared/paste/paste.ts:65-147`)

| Key | Default | Rules |
|---|---|---|
| `enabled` | `true` | boolean |
| `maxItems` | `1000` | clamp 10–100 000 |
| `maxAgeDays` | `null` | null/undefined/'' → null; else clamp 1–3650 |
| `captureImages` | `true` | boolean |
| `captureRichText` | `true` | boolean |
| `fetchLinkPreviews` | `true` | boolean |
| `ocrEnabled` | `false` | boolean |
| `pasteBehavior` | `'copy'` | forced `'copy'` (reserved) |

Paste item metadata (`PasteItemMeta`): `id`, `type` (`text/rich/image/link/file`), `createdAt`, `preview` ≤100 chars, `searchText?`, `pinned`, `size`, `hash`, `sourceApp?`, `linkTitle?`, `linkUrl?`, `ocrText?`, `charCount?`, `wordCount?`, `imageWidth?`, `imageHeight?`, `blobFile?`, `thumbFile?`, `contentFile?`, `inlineText?`, `filePaths?`.
- Text ≤ `PASTE_INLINE_TEXT_LIMIT` (2048) and no HTML → `inlineText`.
- HTML or longer text → `items/{id}.json`.
- Index flush debounce **1000 ms**, atomic write via `{file}.{pid}.{Date.now()}.tmp` then rename; serialized write chain.
- Sort: pinned first, then `createdAt` desc.
- Retention: unpinned only; age first, then `maxItems`; pinned never purged.
- Watcher: poll 800 ms, self-scheduling; slow poll (>200 ms) doubles delay up to 3000 ms; image probe every 2nd tick; self-write suppression TTL 5000 ms; max 64 suppression hashes; `suppressNextImage` for images.

### 4.3 electron-store `preprompts.json`

Store name `preprompts`; defaults (`src/main/store/appStore.ts:30-44`) and schema (`:45-340`).

| Key | Default | Schema |
|---|---|---|
| `preprompts` | `[]` | array of `{id,title,content}` required, `additionalProperties:false` |
| `globalInstructions` | `''` | string |
| `workflows` | `[]` | `{id,title,language enum(powershell/cmd/python/nodejs/shell/custom),customCommand?,content}` required `id,title,language,content` |
| `conversations` | `[]` | `ChatConversation`; required `id,title,createdAt,updatedAt,messages`; messages require `id,role,content,createdAt`; optional `systemPrompt`, `terminalSessionId`, `reasoning`, `reasoningTitle`, `model`, `stopped`, `sources`, `steps`, `usage`, `parts` (surface envelope) |
| `tasks` | `[]` | required `id,title,done,createdAt`; optional `evaluating,tier,xpReward,estimatedMinutes,categoryTag,actionType,rationale` with enums |
| `gamification` | `{currentLevel:1,currentXP:0,totalLifetimeXP:0,streakDays:0,lastActiveDate:null}` | all five required; `lastActiveDate` string/null |
| `notes` | `[]` | legacy notes metadata; `NoteMeta` schema (same as notes-index) |
| `codeProjects` | `[]` | required `id,name,directory,addedAt`; optional `connectionId` |
| `codeConnections` | `[]` | required `id,kind,name,createdAt`; kind `local/ssh`; optional host/port/username/authMethod/privateKeyPath/hostKeyFingerprint |
| `codeActiveConnectionId` | `'local'` | string |
| `aiUsageEntries` | `[]` | legacy usage ledger; now `ai-usage.json` |

Limits enforced in code, not schema: conversations **20**, code projects **50**, code connections **50**, usage entries **10 000** / **90 days**.

### 4.4 Notes on disk

`notes/{noteId}/note.json` — `Note` (`src/shared/notes/note.ts`):
- `id` canonicalized to folder name; `title` ≤200; `content` ≤2 000 000; `tags` ≤20, each ≤40, deduped case-insensitively; `pinned` bool; `kind` `note/meeting`.
- Meeting: `status recording/transcribing/summarizing/completed/error`, `startedAt`, `endedAt?`, `durationMs?`, `sources{microphone,system}`, `segments[{index,file,durationMs,transcript,error?}]`, `transcript`, `recap?`, `transcriptionModel` default `gpt-4o-transcribe-diarize`, `summaryModel?`, `error?`.
- Note ids: `/^[a-zA-Z0-9-]{1,80}$/`; validated before filesystem use.
- Per-note serialized write queue; autosave writes compact JSON.
- `notes-index.json` holds only `NoteMeta` (preview 150 chars), seeded from legacy `preprompts.notes` once.
- `notes:delete` removes `notes/{id}` recursively then rebuilds index.
- On startup, meetings in recording/transcribing/summarizing are rewritten to `error` with a user-facing message.

### 4.5 Usage ledger

`ai-usage.json` (`{aiUsageEntries: AiUsageEntry[]}`):
- Entry: `id`, `timestamp`, `provider` (`openai/opencode`), `model`, `kind` (`chat/note/recap/ocr`), `promptTokens`, `cachedPromptTokens?`, `cacheWritePromptTokens?`, `completionTokens`, `reasoningTokens?`, `totalTokens?`, `cost?`, `listCost?`, `allowance?`, `billingSource?`.
- Prune: timestamp older than **90 days**; keep last **10 000**; persist debounce **2000 ms**; `flushAiUsage()` on quit.
- Legacy `preprompts.aiUsageEntries` read once if new store empty.

### 4.6 Code / secret layout

| Path | Content |
|---|---|
| `code/auth.enc` | `safeStorage.encryptString(trimmed OpenCode key)` |
| `code/ssh.enc` | `safeStorage.encryptString(JSON.stringify({[connectionId]:{password?,passphrase?}}))` |
| `ai/search-searxng.enc`, `ai/search-tavily.enc`, `ai/search-exa.enc` | `safeStorage.encryptString(secret)` |
| `code/opencode/config/opencode/opencode.json` | `{$schema, autoupdate:false, share:'disabled', permission:{edit,bash,external_directory,webfetch}}` |
| `code/remote-bin/{target}` | remote OpenCode binary |
| `terminal-fonts.json` | `{generatedAt,fonts[]}` |

---

## 5. Security model

### 5.1 Secrets / redaction

| Value | Storage | Exposure |
|---|---|---|
| OpenAI API key | `config.json.apiKey` **plaintext**; fallback `process.env.OPENAI_API_KEY` | `get-config` returns `''`; `ai:key-status` returns `{configured,source}` only |
| OpenAI admin key | `config.json.adminApiKey` **plaintext** | `get-config` returns `''`; status only boolean |
| OpenCode key | `userData/code/auth.enc` via `safeStorage` | never returned; status boolean; test endpoint returns only ok/error |
| SearXNG/Tavily/Exa secrets | `userData/ai/search-*.enc` via `safeStorage` | status booleans only |
| SSH password/passphrase | `userData/code/ssh.enc` via `safeStorage` | never returned |
| MCP access tokens / custom headers | `config.json.mcpServers[].auth` **plaintext** | **leaked** by `get-config`, `get-mcp-servers`, `save-mcp-server` responses |
| SearXNG basic username | `config.json.webSearchSearxngUsername` plaintext | returned by `get-config` |
| SSH private key path | `config.json`/app store | returned to renderer |

`safeStorage` behavior:
- `isEncryptionAvailable()` is checked; unavailable → `saveGoApiKey`/`saveSearchSecret`/`writeAll` throw `"Secure credential storage is not available on this system"`.
- Decrypted values cached in memory; transient keychain failure not cached as missing.
- `clearGoApiKey`/`clearSearchSecret` overwrite cache with `undefined` and delete files.

### 5.2 Renderer sandbox / webPreferences

Both main and settings windows:
- `contextIsolation: true`
- `nodeIntegration: false`
- `sandbox: false` (preload uses Node `clipboard` and must run privileged)
- main window additionally `backgroundThrottling: true`

Preload exposes a hand-written `window.api` object via `contextBridge`; no raw `ipcRenderer` exposure. `process.platform` is exposed as `platform`.

### 5.3 CSP

Renderer (`src/renderer/index.html:5-8`):
```
default-src 'self';
img-src 'self' data: covenant-paste:;
media-src 'self' blob: covenant-note:;
script-src 'self';
style-src 'self' 'unsafe-inline';
frame-src 'self' https://excalidraw.com blob:
```
No explicit `connect-src`, so `default-src 'self'` applies to fetch/XHR/WebSocket (external network from renderer blocked).

Generated-surface frame (`src/shared/ui/frame.ts:25-35`, written to `sandbox/frame.html`):
```
default-src 'none';
script-src 'self' 'unsafe-inline';
style-src 'unsafe-inline';
img-src data: blob:;
font-src data:;
connect-src 'none';
form-action 'none';
base-uri 'none';
object-src 'none';
frame-src 'none'
```
Frame is `sandbox="allow-scripts"` (no same-origin) → opaque origin; cannot read host DOM/storage/cookies/preload. Runtime is inlined into `frame.html`; chart engine is served via IPC (`covenant:ui-sandbox-source`) rather than `fetch('file://')`.

### 5.4 IPC hardening

| Control | Reference |
|---|---|
| `get-config` redacts `apiKey`/`adminApiKey` | `ipc/config.ts:34-44` |
| `ai:key-status` returns presence/source only | `ipc/ai.ts:144-164` |
| `assertMainWindowSender` for terminal commands | `windows/index.ts:1046-1054`; `ipc/terminal.ts:123`, `:162`, `:170`, `:178`, `:201`, `:225`, `:234`, `:244`, `:262`, `:275` |
| Sender check for pointer regions / pointer down | `ipc/window.ts:48-56` |
| `open-external` allows only `http:`/`https:` | `ipc/dialog.ts:70-72` |
| `setWindowOpenHandler` denies all in-app windows and calls `shell.openExternal` (no protocol allowlist — custom schemes can reach OS handler) | `windows/index.ts:257-260`, `:327-330` |
| Excalidraw export URL must start `https://excalidraw.com/` | `ipc/excalidraw.ts:54` |
| Excalidraw export size ≤5 MiB | `ipc/excalidraw.ts:9`, `:47` |
| Paste protocol path comes from store id → file path; no arbitrary path | `windows/index.ts:346-368` |
| Note audio path traversal check + strict filename regex + note id regex | `notes/audioProtocol.ts:95-110` |
| `open-external` parses URL before `shell.openExternal` | `ipc/dialog.ts:63-75` |
| `readSandboxSource` reads only fixed `charts.js` from two dirs | `ipc/ui.ts:19-33` |
| Untrusted payloads normalized (table below) | various |

### 5.5 Untrusted-input normalization

| Helper | File | Applies to |
|---|---|---|
| `sanitizeMessages` | `openai/messages.ts:25` | chat messages: role allowlist, non-empty string, non-empty content array |
| `sanitizeTerminalDimension` | `shared/terminal/dimensions.ts:9` | terminal cols/rows: finite, integer, clamp |
| `sanitizeTerminalInput` | `shared/terminal/dimensions.ts:23` | terminal input: string, ≤8192 |
| `normalizeInteractiveRegions` | `windows/pointerRegions.ts:19` | ≤128 finite positive rects |
| `normalizeInteractiveViewport` | `windows/pointerRegions.ts:38` | finite positive viewport |
| `sanitizeCheckpointId` | `shared/chat/excalidraw.ts:14` | Excalidraw checkpoint id |
| `normalizeStoredMeta` | `paste/pasteStore.ts:54` | paste index entries; drops invalid id/createdAt, coerces fields |
| `normalizePasteManagerSettings` | `shared/paste/paste.ts:114` | clamp/cast paste settings |
| `normalizeNote`, `normalizeNoteId` | `shared/notes/note.ts:228`; `features/notes.ts:27` | note fields, id pattern |
| `normalizeRequest` | `notes/ai.ts:20` | note AI action allowlist, message roles, content caps |
| `normalizeSegmentData` | `notes/meetingRecorder.ts:36` | ArrayBuffer/TypedArray → Buffer |
| `normalizeCodeSettings/Project/Connection` | `shared/code/codeNormalizers.ts` | code domain |
| `normalizeMcpAuth/Headers/Tools/StoredServer` | `services/mcpNormalizers.ts` | MCP persistence |
| `normalizeConfig` | `config/configStore.ts:116` | whole config |
| `normalizeShortcuts` | `shared/config.ts:267` | shortcut map |
| `normalizeThemeGradient` | `shared/theme/theme.ts:343` | theme allowlist/custom regex |
| `normalizeChatProvider/OpenCodePlan/ReasoningEffort/WebSearchProvider/TextureIntensity` | `shared/ai/models.ts`, `shared/config.ts` | settings |
| `normalizeUsageProjectId/AdminApiKey` | `shared/config.ts:259-265` | usage config |
| `normalize` in `ipc/paste.ts` / `ipc/notes.ts` / `ipc/code.ts` | per-handler | type checks, defaults, allowlists |

### 5.6 Known security deviations (for the port decision)

1. **OpenAI key stored plaintext** in `config.json`; only OpenCode/search/SSH use `safeStorage`.
2. **MCP bearer tokens/custom headers stored plaintext** and returned to the renderer by `get-config`/`get-mcp-servers`.
3. `sandbox:false` on both windows; preload has full Node access by design.
4. `setWindowOpenHandler` calls `shell.openExternal(details.url)` without an `http/https` allowlist; a renderer link with `file:`/custom scheme can reach the OS handler.
5. `covenant:chat-cancel` accepts any stream id from any renderer (no sender ownership).
6. `terminal:list-sessions` and `terminal:report-active-session` lack sender checks.
7. `get-favicon` performs an outbound Google request keyed by an arbitrary hostname (no allowlist).
8. `launch-app` can spawn any existing path; trust relies on renderer being uncompromised.
9. `readConfig` overwrites the config with defaults on any parse error (data-loss risk).
10. `paste:copy` with `asPlainText=true` on an image item writes an empty string (no image fallback).
11. `notes:meeting:retranscribe` fails if `keepAudio=false` already deleted segments.
12. `get-config` returns `webSearchSearxngUsername` and SSH `privateKeyPath` (not secret but sensitive).

---

## 6. Port checklist (Rust)

Numbered modules/traits; platform-specific items called out.

1. **`core::bootstrap`** — replicate ordered startup: protocol scheme registration before ready, dotenv from cwd, logger, single-instance lock, broadcast provider wiring, IPC registration, ready tasks, `second-instance` show. Trait `AppLifecycle { fn setup(&mut self); fn run(...); fn shutdown(...) }`.
2. **`core::single_instance`** — OS-specific: Windows named mutex + `WM_COPYDATA`/second-process activation; macOS `NSApplication` delegate `applicationShouldHandleReopen`; Linux abstract socket/lock file. On second instance: show main window.
3. **`ipc::registry`** — one typed command enum per channel; generated/dispatched handler table; exact channel names and `invoke`/`send` direction; return `Result<T, ErrorDto>`; preserve code-domain `{success:false,error}` envelope.
4. **`ipc::window`** — `renderer-ready-to-show`, `renderer-exit-complete`, `hide-window`, `report-view`, `set-pinned`, `set-ignore-mouse-events`, `set-interactive-regions`, `set-pointer-down`, `open-settings`, `close-settings`, `minimize-settings`; sender identity checks.
5. **`ipc::config`** — all 29 channels in §1.2; config read/merge/normalize/write; broadcasts; `setLoginItemSettings`; updater triggers.
6. **`ipc::ai`** — model catalog, key status, OpenCode key set/clear/test, search secret set/clear/test; never return secret values.
7. **`ipc::usage`** — OpenAI org metrics/projects and OpenCode live usage; numeric bounds; `ADMIN_KEY_MISSING` / `UNKNOWN` codes.
8. **`ipc::mcp`** — CRUD, refresh tools, test with 15 s timeout; JSON-RPC over HTTP with `mcp-session-id`; URL suffix `/mcp` default.
9. **`ipc::store`** — conversations, preprompts, global instructions, installed apps/icons, workflows, tasks/gamification, workflow execution streams.
10. **`ipc::terminal`** — start/input/resize/kill/state/read/run-command/approval/send-to-active; main-window-only guard; 12 ms output coalescing; 60 s command timeout; bracketed paste for multi-line.
11. **`ipc::dialog`** — favicon fetch/cache, launch app (platform-specific), open external (http/https only).
12. **`ipc::excalidraw`** — checkpoint read, export URL allowlist, clear excalidraw.com storage.
13. **`ipc::paste`** — list/detail/settings/update/pin/delete/clear/copy/save-image/ask-in-chat; clipboard watcher; `covenant-paste` protocol.
14. **`ipc::notes`** — CRUD, meeting start/segment/finish/cancel/summarize/retranscribe, AI stream; `covenant-note` protocol; per-note write lock.
15. **`ipc::chat`** — streaming/non-streaming, cancel, voice transcribe; stream delta coalescing 50 ms; tool assembly (web search, MCP, terminal, UI).
16. **`ipc::ui`** — sandbox source read; frame CSP/document.
17. **`ipc::code`** — 40+ channels; OpenCode runtime lifecycle (local/SSH), projects/connections, sessions, prompts, permissions/forms, diffs, settings/logs; 50 ms delta coalescing; `code:event` fan-out.
18. **`config::store`** — `AppConfig` struct with serde defaults; `normalizeConfig` port; mtime cache (1 s TTL); once-per-process normalized rewrite; atomic-ish write; **do not** overwrite on parse error (recommend backup + error).
19. **`secrets::vault`** — trait `SecretStore { fn available(); fn put(id,&[u8]); fn get(id)->Option<String>; fn delete(id) }`. Platform: Windows DPAPI, macOS Keychain (`kSecClassGenericPassword`), Linux libsecret/Secret Service. Files: `code/auth.enc`, `code/ssh.enc`, `ai/search-*.enc` (or a single vault DB).
20. **`windows::layout`** — work-area formulas, 48 px bottom margin, 0.8 expansion, multi-display nearest cursor; settings 1024×576, min 800×450, 16:9, center clamp.
21. **`windows::main`** — frameless/transparent/always-on-top/skip-taskbar/no-shadow; Windows `thickFrame=false`, `backgroundMaterial=none`; macOS transparent background (no vibrancy); `did-finish-load` transparent-root CSS; window-open externalize+deny.
22. **`windows::settings`** — macOS hidden titlebar + traffic lights at (12,14); other OS frameless; aspect ratio; show/restore events.
23. **`windows::visibility`** — two-phase show/hide, 160 ms ready gate, 700 ms exit fallback, renderer callbacks, `navigationHistory.clear()`, blur rules (`pinned`, `voice`, `pasteBlurSuppressed`).
24. **`windows::pointer`** — Windows 40 ms cursor poll, 128-rect cap, DIP↔CSS scaling, pointer-down override, initial interactive; macOS `setIgnoreMouseEvents(forward)`; Linux no-op.
25. **`tray`** — 16 pt/32 px icon composition (four state dots + red mic badge), light/dark selection on macOS via `nativeTheme`, fixed light elsewhere; tooltip; exact menu items/order; left-click toggle; destroy on quit; nativeTheme listener cleanup.
26. **`shortcuts`** — register all nine; unregister-all on update; `openPaste` only when paste enabled; failure warnings; tray tooltip reflects `openApp`; migration `Ctrl+Alt+V→Alt+V`.
27. **`protocols`** — register privileged schemes before ready; `covenant-paste` full/thumb; `covenant-note` audio with Range/206/416 and `fixWebmDuration`; strict path validation.
28. **`paste`** — poll-based watcher (800 ms, backoff, image probe every 2nd tick), classification priority files > image > rich > link > text, SHA-1 hash, suppression map TTL 5 s, index format v1, atomic flush 1 s, retention, link title fetch (64 KiB/3.5 s), OCR via active provider, image save dialog.
29. **`terminal`** — PTY abstraction (`portable-pty` on Windows ConPTY, `nix`/`openpty` on Unix); shell candidate order: Windows `preferredShell -NoLogo` → `pwsh.exe` → `powershell.exe` → `cmd.exe`; macOS preferred → `/bin/zsh` → `/bin/bash` → `/bin/sh`; Linux `$SHELL` → `/bin/bash` → `/bin/sh`; env differences; `xterm-256color`; session tracker (OSC7 cwd, sentinel exit code, scrollback).
30. **`launcher::apps`** — macOS scan `/Applications`, `/System/Applications`, `/System/Applications/Utilities`, `/Applications/Utilities`, `~/Applications`; Windows Start Menu (user + ProgramData) depth ≤4, `.lnk`/`.url` filtering, ignored folders/names, PowerShell UWP `Get-StartApps`/`Get-AppxPackage`; Linux returns empty (decide whether to add `.desktop` support); icon extraction: macOS Quick Look → Info.plist/`sips`, Windows UWP logo → `.url IconFile` → `getFileIcon`, Linux `getFileIcon`; 256-entry cache.
31. **`launcher::spawn`** — macOS `.app` → `open -a ... --args`; Windows `shell:` → `explorer.exe`; Windows `.lnk`/`.url` → shell open; otherwise detached spawn with parsed args; `windowsHide`.
32. **`fonts`** — Windows PowerShell `SystemFontFamilies`/`InstalledFontCollection`; macOS `osascript -l JavaScript` `NSFontManager`; Linux `fc-list --format %{family}`; 8 s timeout; terminal-font regex list; fallback list; `terminal-fonts.json` TTL 7 days; first-family normalization.
33. **`updater`** — Windows: `electron-updater` equivalent (e.g. `self_update`/WinSparkle) with autoDownload, progress events, `update-status` broadcast, install on quit; macOS: GitHub Releases `latest` API + `isNewerVersion` + open download URL, no silent install; 10 s delayed check; notifications.
34. **`logging`** — electron-log equivalent; file `info`, console `warn` packaged/`debug` dev; uncaught exception/unhandled rejection; expose log path and open folder.
35. **`proxy`** — resolution order `config.proxyUrl` → `OPENAI_PROXY_URL` → `HTTPS_PROXY` → `HTTP_PROXY`; parse only http/https; default ports 80/443; session proxy `http=host:port;https=host:port`, bypass `<local>,localhost,127.0.0.1,[::1]`; proxy auth via login handler; cache by URL; shared dispatcher pool (max 8); loopback/self-signed agent for SearXNG.
36. **`notes`** — note JSON schema, per-note lock, index store, audio segment write + WebM duration patch, transcription (OpenAI always, `gpt-4o-transcribe-diarize` diarized JSON / `gpt-4o-transcribe` / `whisper-1`), recap stream, interrupted-meeting repair, audio protocol.
37. **`ai`** — provider selection (`openai`/`opencode`), OpenAI-compatible client with `baseURL` (`/inference/go/openai/v1` or `/inference/openai/v1`), `x-opencode-session`, User-Agent; web search resolution `auto` = SearXNG → OpenCode native → OpenAI; explicit providers win; OpenAI key needed for voice/transcription regardless of chat provider.
38. **`mcp`** — JSON-RPC HTTP, `/mcp` suffix, `mcp-session-id`, auth none/accessToken/customHeaders, tool schema sanitization, MCP tool name qualification `mcp_<server>_<tool>`, Excalidraw bridge.
39. **`code`** — OpenCode runtime (bundled binary in `resources/opencode-cli`, `COVENANT_OPENCODE_BIN` override), loopback port 0 bind, `serve --hostname 127.0.0.1 --port N`, managed `opencode.json`, local/SSH runtimes, SFTP browse, session/event mapping, permission/form DTOs, activity tracker + tray/notifications.
40. **`preload::bridge`** — reproduce `window.api` shape exactly (platform, window, config, ai, usage, chat, code, terminal, voice, store, clipboard, openExternal, ui, excalidraw, paste, notes, getFavicon, installedApps, launchApp, executeWorkflow, workflow listeners). If using Tauri/wry, map to a typed command surface and event listeners; keep unsubscribe functions.
41. **`platform` layer** — three implementations of: single instance, tray, global shortcuts, click-through, login item, notifications, icon extraction, font enumeration, shell open, PTY, secrets, updater, dock/taskbar behavior.
42. **Tests** — port existing Vitest suites to Rust unit tests: `pointerRegions`, `pasteStore`, `clipboardCapture`, `mcpNormalizers`, `mcpClient`, `usageLedger`, `terminal/ansi`, `terminal/sessionState`, `terminal/approval`, `shellIntegration`, `argParser`, `deltaSender`, `proxyDispatcher`, `taskEvaluator`, `version`, `codeCredentials`.

### 6.1 Platform difference matrix

| Behavior | Windows | macOS | Linux |
|---|---|---|---|
| Main window | frameless, transparent, always-on-top, skip taskbar, `thickFrame=false`, backgroundMaterial none | frameless, transparent, always-on-top, skip taskbar; background via `backgroundColor` (no vibrancy) | same Electron options; compositor support varies |
| Settings chrome | custom frameless | hidden titlebar + traffic lights (12,14) | custom frameless |
| Dock/taskbar | skip taskbar | `app.dock.hide()` + `LSUIElement` | skip taskbar |
| Tray art | always light | light/dark by `nativeTheme` | always light |
| Click-through | cursor poll 40 ms | `setIgnoreMouseEvents(forward:true)` renderer-driven | no-op |
| Global shortcuts | supported | supported | supported (Wayland may restrict) |
| Login item | `setLoginItemSettings(openAtLogin, openAsHidden, path)` | same | not configured |
| Notifications | requires AppUserModelID `com.covenant.app` | native | native |
| App update | electron-updater full download/install | GitHub Releases check + open download page | updater code path behaves like Windows (not specifically gated) |
| Window-all-closed | stays alive | quits | stays alive |
| Shell launch | `explorer.exe shell:AppsFolder\...`, `shell.openPath` for `.lnk/.url` | `open -a <app> --args` | `spawn(path,args)` |
| Fonts | PowerShell `SystemFontFamilies` | `osascript` JXA `NSFontManager` | `fc-list` |
| App scan | Start Menu + PowerShell Store apps | `/Applications` + system dirs | returns `[]` |
| Icons | UWP logo / `.url IconFile` / `getFileIcon` | Quick Look / `plutil` + `sips` / no `getFileIcon` (crash risk) | `getFileIcon` |
| PTY | ConPTY (`useConpty:true`), full `process.env`, cwd `USERPROFILE` | `openpty`, limited env, cwd `process.cwd()` | `openpty`, `$SHELL` candidate, cwd `process.cwd()` |
| Secrets | DPAPI via `safeStorage` | Keychain via `safeStorage` | libsecret; may be unavailable → secret saves throw |
| Meeting audio | WASAPI loopback via `desktopCapturer` + `audio:'loopback'` | CoreAudio tap (macOS 14.2+) | platform-dependent; handler still requests loopback |
| Tray ghost cleanup | destroy tray on `before-quit` | destroy tray | destroy tray |
| CMD workflows | supported | rejected | rejected |
| PowerShell workflows | `powershell.exe` | `pwsh` | `pwsh` |
| Shell workflows | `bash` | `sh` | `sh` |

### 6.2 Rust implementation traps

- `transparent:true` + `alwaysOnTop:true` + `show:false`: the first `show()` before a painted frame composites a blank/stale frame. Keep the two-phase gate (160 ms) and transparent-root CSS injection.
- Do not use Windows `SetWindowsHookEx(WH_MOUSE_LL)` for click-through; replicate the 40 ms cursor poll. `setIgnoreMouseEvents(forward)` is a system-wide hook and stalls input.
- Windows tray icons must be destroyed before exit or a ghost icon remains.
- macOS tray images must be resized to 16 pt @2x; status items do not auto-scale.
- `app.getFileIcon` on macOS can SIGTRAP; use Quick Look/`.icns` only.
- `safeStorage` is unavailable on headless Linux; surface an actionable error instead of silently dropping secrets.
- `window-all-closed` quits on macOS only — do not "fix" this without product sign-off.
- `readConfig` writes defaults on parse failure; in Rust prefer backup-and-fail or quarantine the corrupt file.
- `config.json` and `mcpServers` contain plaintext secrets; if the Rust port keeps the same file, migrate OpenAI/MCP secrets into the OS vault.
- Streaming coalescing windows are user-visible performance contracts: chat/notes 50 ms, terminal 12 ms, workflow logs 50 ms, code 50 ms.
- Preserve `code:event` delta keying `sessionId/partId/messageId/type`; merging by part alone reorders reasoning vs text.
- Terminal `run-command` relies on shell-specific sentinels; port `shellIntegration.ts` semantics, including the "unsupported shell" degraded result.
- Note audio must be finalized with `fixWebmDuration` before playback; Chromium cannot seek MediaRecorder WebM without it.
- Preserve the exact custom protocol URL shapes; the renderer already emits `covenant-paste://thumb/<id>` and `covenant-note://audio/<id>/segment-0000.webm`.
