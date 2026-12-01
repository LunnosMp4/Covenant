> **Note:** this document evaluates the Slint-based parallel exploration in `rust/`. The verified native port delivered in `native/` uses egui/eframe; its decision record is `05-stack-decision.md`.

# 00 — Décision de stack et architecture cible

Statut : **accepté** · Portée : UI native GPU, runtime async, persistence, intégrations OS.
Références d'audit : `01-main-ipc-audit.md`, `02-business-core-audit.md`, `03-design-system-audit.md`, `04-ux-flows-audit.md`.

---

## 1. Contraintes qui décident (issues de l'audit)

| # | Contrainte | Preuve dans le dépôt | Conséquence sur le choix |
|---|---|---|---|
| C1 | Fidélité visuelle au pixel : 2 217 lignes de CSS, 8 presets de thème, dégradés, ombres, grain, verre | `assets/index.css`, `shared/theme/theme.ts` | Le toolkit doit exposer rayon, ombre floutée, dégradés, clip, opacité, transformations, texte stylé **avec les mêmes unités** |
| C2 | Animations 60+ FPS, springs framer-motion, transitions interrompues | `03-design-system-audit.md` §5, `framer-motion` | Boucle de rendu GPU, animation par propriété, easing cubic-bezier, pas de relayout complet |
| C3 | Chat riche : markdown, code, tableaux, LaTeX, raisonnement, tool-cards | `ChatTranscript.tsx`, `react-markdown`, `katex` | Rendu de texte riche natif (blocs, inline styles) + mesure de texte correcte |
| C4 | Terminal, éditeur de code, notes markdown live | `TerminalView.tsx` (xterm), CodeMirror 6 | Besoin de monospace, sélection, IME, scroll virtualisé ; l'éditeur peut être un composant natif dédié |
| C5 | Fenêtre flottante : transparente, sans cadre, always-on-top, click-through partiel, multi-écrans/DPI | `windows/index.ts` | Contrôle direct du `winit::Window` (attributs, régions de hit-test, positionnement par moniteur) |
| C6 | Tray + raccourcis globaux + presse-papiers + PTY + notifications | `01-main-ipc-audit.md` §2-3 | Accès OS bas niveau, hors logique métier |
| C7 | Démarrage/mémoire/CPU : cible « maximales performances » | Electron ≈ 200-400 Mo RSS, bundle Chromium ≈ 150 Mo | Pas de moteur web, pas de JS, binaire < 30 Mo, RSS < 80 Mo |
| C8 | Parité de données : `userData/*.json` lisibles par les deux versions | `01-main-ipc-audit.md` §4 | Sérialisation serde alignée sur les noms TS (camelCase) |
| C9 | Vérifiabilité ici : machine sans serveur X/Wayland | environnement d'exécution | Le toolkit doit pouvoir rendre **hors écran** pour des tests golden |

---

## 2. Évaluation des candidats

Notation de 1 (rédhibitoire) à 5 (excellent). Poids : fidélité ×3, animations ×3, texte riche ×2, OS/plateforme ×2, testabilité headless ×2, maturité ×2, perf ×2, écosystème ×1.

| Toolkit | Fidélité CSS-like | Animations | Texte riche | OS (tray/hit-test/transparence) | Headless | Maturité | Perf | Verdict |
|---|---|---|---|---|---|---|---|---|
| **Slint 1.19** | 5 — `border-radius`, `drop-shadow` (blur/spread), `inner-shadow`, `@linear-gradient`, `clip`, `transform-*`, `opacity`, états `states` + `animate` par propriété avec `cubic-bezier` | 4 — animation déclarative par propriété, transitions interrompues, pas de spring natif (implémentable au tick) | 5 — `StyledText` + `@markdown(...)` natif, sélection, liens | 5 — backend winit, `Window.transparent`/`always-on-top`/`no-frame`, tray intégré (`system-tray`), contrôle du `winit::Window` | 5 — renderer **software** officiel + `slint::platform::software_renderer` → PNG hors écran | 5 — 1.19, API stable depuis 1.0, LTS commerciale | 5 — femtovg/Skia, rendu par régions sales | **Retenu** |
| Iced 0.14 | 2 — styling par `StyleSheet`/thèmes, pas de blur ni dégradés riches par widget | 2 — animations manuelles via subscriptions | 2 — texte simple, pas de markdown | 3 — winit, mais tray/hit-test à faire | 4 — `iced_test`/snapshot récents | 4 | 4 | Rejeté : C1/C3 |
| Makepad | 4 — shaders, très fluide | 4 | 2 — shaping limité | 3 | 2 | 2 — API instable | 5 | Rejeté : C3 + risque |
| GPUI (Zed) | 5 | 5 | 3 | 4 | 1 | 2 — pas de release crates.io stable | 5 | Rejeté : non publiable |
| Floem | 3 | 2 | 2 | 2 | 1 | 2 | 4 | Rejeté |
| egui | 2 — immédiat, look non contrôlable au pixel | 2 | 2 | 3 | 4 | 5 | 4 | Rejeté : C1 |
| Xilem/Vello | 3 | 4 | 2 | 2 | 2 | 1 (recherche) | 5 | Rejeté : maturité |
| Tauri 2 + frontend React existant | 5 (web) | 5 (web) | 5 (web) | 5 | 1 (pas de webview headless ici) | 5 | 3 (WebView) | Rejeté comme cible : ce n'est pas un rendu Rust natif et la fidélité dépend de 3 moteurs web différents (WebKitGTK/WebView2/WKWebView) |
| Dioxus (desktop/webview) | 5 | 5 | 5 | 4 | 1 | 4 | 3 | Rejeté pour la même raison |

### Pourquoi Slint et pas un renderer web

1. **La fidélité est calculable.** Les tokens de l'audit (`03-design-system-audit.md` §1-3) sont des nombres : rayons, blur, offsets, durées, courbes. Slint les accepte presque mot pour mot (`border-radius`, `drop-shadow-blur`, `animate { duration; easing: cubic-bezier(...) }`). Un moteur web apporterait `backdrop-filter`, mais au prix de trois implémentations différentes selon l'OS — donc de trois fidélités différentes.
2. **Le texte riche est natif.** `StyledText` + `@markdown()` couvre le rendu du transcript sans embarquer de moteur HTML. LaTeX/tableaux complexes sont traités par des blocs dédiés (voir §6.3).
3. **La vérification est possible sans écran.** Le renderer software permet des tests golden PNG en CI : chaque écran est rendu dans un buffer, comparé à une référence. C'est ce qui rend la contrainte « fidélité visuelle » mesurable plutôt que déclarative.
4. **Le budget perf est atteignable** : pas de Chromium, pas de GC, pas de pont IPC sérialisé. Un binaire Slint typique démarre en < 100 ms et tient en 30-80 Mo.

### Ce que Slint ne fait pas (et comment on le couvre)

| Manque | Couverture |
|---|---|
| `backdrop-filter` (flou de ce qui est derrière la fenêtre) | Vibrancy native par OS : `NSVisualEffectView` (macOS), `DwmSetWindowAttribute` + acrylic (Windows 10/11), fallback opaque (Linux). Le flou *interne* (cartes surélevées) est rendu par `drop-shadow`. |
| Springs framer-motion | `Spring` Rust (masse/raideur/amortissement, intégration semi-implicite à 120 Hz) piloté par un `slint::Timer`, écrit dans les propriétés animées. Mêmes paramètres perceptuels (stiffness 300-500, damping 30-40). |
| Canvas type Excalidraw | `Path` Slint + modèle de scène Rust (`SceneGraph`) pour le dessin ; outils (sélection, formes, texte) en Rust. Pas de webview. |
| Graphiques ECharts | `covenant-core::ui::chart` produit déjà un modèle sémantique ; le renderer dessine axes/barres/lignes avec `Path`/`Rectangle` + `Text`. |
| Éditeur CodeMirror | Composant natif `CodeEditor` (tree-sitter pour la coloration, `fontdb`+`swash` pour le shaping, roping par lignes) dans `covenant-ui`. |
| Webview Excalidraw embarquée dans l'app Electron | **Hors périmètre Phase 3** : remplacée par le canvas natif ; l'export/import de scènes `.excalidraw` reste compatible (JSON). |

---

## 3. Choix des crates

| Domaine | Crate | Justification |
|---|---|---|
| UI | `slint` 1.19 (`backend-winit`, `renderer-femtovg`, `renderer-software`, `accessibility`, `system-tray`) | §2. Skia activable par feature pour le rendu haute densité. |
| Async | `tokio` (multi-thread, `rt-multi-thread`, `process`, `fs`, `net`) | I/O réseau, PTY, timers. Aucune tâche bloquante sur le thread UI. |
| HTTP/SSE | `reqwest` (rustls, `stream`) + `futures-util` | Pas d'OpenSSL système ; streaming incrémental des deltas. |
| Sérialisation | `serde` + `serde_json` | Compatibilité exacte des fichiers `userData`. |
| Erreurs | `thiserror` (libs) / `anyhow` (binaire) | Erreurs typées dans le cœur, contexte dans l'app. |
| Logs | `tracing` + `tracing-subscriber` (env-filter) | Remplace `electron-log` : niveaux, cible fichier + console. |
| État partagé | `parking_lot::RwLock` + bus d'événements `tokio::sync::broadcast` | Le thread UI ne prend jamais de lock bloquant : il draine un `mpsc` non bloquant. |
| Persistance | JSON atomique (`write tmp` + `rename`), `dirs` pour `userData` | Même format que l'original. |
| Secrets | `keyring` (OS keychain) + fallback chiffré | Remplace `safeStorage`. |
| PTY | `portable-pty` + `vt100` | Remplace `node-pty` + xterm côté état. |
| Tray / hotkeys | `tray-icon`, `global-hotkey` (ou tray Slint) | API OS natives, même modèle que `Tray`/`globalShortcut`. |
| Clipboard | `arboard` (texte, HTML, image) | Remplace `clipboard` d'Electron. |
| Notifications | `notify-rust` / `tauri-winrt-notification` | Remplace `Notification`. |
| Fuzzy / texte | `unicode-segmentation`, `regex` | Scoring identique, découpage grapheme-aware. |
| Hash | `sha2` | Empreintes de paste identiques (hex). |
| Images | `image` (décodage) + `tiny-skia` (composition) | Aperçus, miniatures, OCR pipeline. |
| Tests | `insta` (golden) + renderer software | Snapshots PNG + snapshots JSON. |

---

## 4. Architecture cible

```
covenant-app        (binaire)  — boucle winit/Slint, runtime tokio, bus de commandes/événements
├── covenant-ui     (Slint)    — « renderer » : .slint + ViewModel + animations + golden tests
├── covenant-core   (pur)      — domaine : config, thèmes, chat, tasks, notes, paste, terminal, MCP, UI spec
├── covenant-store  (I/O)      — JSON atomique, index notes, paste store, ledger, secrets
├── covenant-ai     (réseau)   — providers OpenAI/OpenCode, SSE, tools, titres, web search, usage
├── covenant-mcp    (réseau)   — JSON-RPC MCP, sessions, registre d'outils
└── covenant-platform (OS)     — fenêtres/tray/hotkeys/clipboard/PTY/apps/polices/notifications
```

Règles de dépendance : `app → {ui, store, ai, mcp, platform} → core`. `core` ne dépend de rien d'autre que des crates génériques. Aucun module de `core` ne fait d'I/O.

### 4.1 Modèle de threads

```
┌──────────────────────────── Thread principal (winit) ────────────────────────────┐
│ boucle d'événements · Slint (rendu + input) · ViewModel mutable (source unique)  │
│                                                                                  │
│  AppCommand  ───────────────►  mpsc::UnboundedReceiver<AppCommand> (drainé/tick) │
│  AppEvent    ◄───────────────  mpsc::UnboundedSender<AppEvent>  (depuis tokio)   │
└──────────────────────────────────────────────────────────────────────────────────┘
                    ▲ AppEvent (chat delta, tool, tasks, notes…)
                    │
┌───────────────────┴──────────── Runtime tokio (N workers) ───────────────────────┐
│ streaming SSE · MCP JSON-RPC · PTY reader · clipboard watcher · updater · timers  │
│  état persistant derrière Arc<RwLock<…>> — jamais touché depuis le thread UI      │
└──────────────────────────────────────────────────────────────────────────────────┘
```

Invariants :
1. **Aucune I/O dans la boucle UI.** Toute opération > 1 ms part en tâche tokio et revient par `AppEvent`.
2. **Un seul écrivain du ViewModel** (thread UI). Pas de lock pour peindre.
3. **Delta coalescing** : les tokens SSE sont agrégés par un `DeltaCoalescer` (16 ms) avant de toucher le ViewModel, exactement comme `deltaSender` côté Electron — mais sans sérialisation inter-process.
4. **Annulation** : chaque stream porte un `CancellationToken` (tokio-util) équivalent des `AbortController`.

### 4.2 Bus de commandes (remplace l'IPC)

L'IPC Electron (`covenant:*`, 14 domaines, ~120 canaux) devient un enum Rust unique :

```rust
pub enum AppCommand {           pub enum AppEvent {
    Window(WindowCommand),          Window(WindowEvent),
    Config(ConfigCommand),          Config(ConfigEvent),
    Chat(ChatCommand),              Chat(ChatEvent),      // delta, reasoning, tool, sources, ui-surface
    Tasks(TasksCommand),            Tasks(TasksEvent),
    Notes(NotesCommand),            Notes(NotesEvent),
    Paste(PasteCommand),            Paste(PasteEvent),
    Terminal(TerminalCommand),      Terminal(TerminalEvent),
    Mcp(McpCommand),                Mcp(McpEvent),
    Code(CodeCommand),              Code(CodeEvent),
    Usage(UsageCommand),            Usage(UsageEvent),
    Ui(UiCommand),                  Ui(UiEvent),
}
```
Un mapping 1:1 avec `01-main-ipc-audit.md` §1 est maintenu dans `covenant-app/src/ipc_map.rs` (table de correspondance documentée) pour garantir qu'aucun canal n'est perdu.

### 4.3 Rendu et animation

- **Slint `states`** pour hover/pressed/disabled/focus : chaque composant déclare ses états et `animate <property>` par propriété (opacity, background, border-width, scale) → transitions interrompues automatiquement, sans JS.
- **Easings** : `cubic-bezier(0.32, 0.72, 0, 1)` (défaut app), `ease-out`, `ease-in-out` repris tels quels de `constants/motion.ts`.
- **Springs** : `Spring` Rust pour l'ouverture des surfaces (hauteur), le popup de tâches et le toast XP.
- **60+ FPS** : femtovg redessine uniquement les régions sales ; les listes longues utilisent `for` sur `ModelRc` avec virtualisation (`ListView`).
- **Hit-test click-through** : les régions interactives sont recalculées à chaque changement de vue (même algorithme que `pointerRegions.ts`) et appliquées via `set_cursor_hittest`.

### 4.4 Compatibilité de données

| Fichier | Format | Stratégie |
|---|---|---|
| `userData/config.json` | `AppConfig` camelCase | `serde` identique, `normalize_config` tolérant, écriture atomique |
| `userData/preprompts.json` | electron-store (une racine `{...}`) | même schéma, clés conservées |
| `userData/notes/*.md` + index | fichiers + JSON | même arborescence, même front-matter |
| `userData/paste/` | blobs + `index.json` | mêmes noms `blob-<id>`, hash sha256 |
| `userData/usage-ledger.json` | NDJSON/JSON | même format, trim à 5 000 entrées |

Un utilisateur peut lancer la version Rust sur un `userData` existant sans migration destructive.

---

## 5. Budget de performance (cibles contractuelles)

| Métrique | Electron (référence) | Cible Rust | Mesure |
|---|---|---|---|
| Démarrage à chaud (fenêtre visible) | ~1 200-2 500 ms | **< 150 ms** | `covenant --bench-startup` (trace `Instant`) |
| RSS au repos | 200-400 Mo | **< 90 Mo** | `/proc/self/status` VmRSS |
| RSS avec chat de 200 messages | 350-600 Mo | **< 140 Mo** | idem |
| Frame time pendant un stream | 8-16 ms (JS + layout) | **< 4 ms** | instrumentation `slint::Timer` + histogramme |
| Taille installée | ~180 Mo | **< 35 Mo** | `cargo build --release` + `du` |
| CPU idle | 0,5-2 % | **≈ 0 %** | pas de timer si aucune animation |

Profils : `release` = `opt-level=3`, `lto="fat"`, `codegen-units=1`, `strip="symbols"`, `panic="abort"`. `dev` = `opt-level=1` + deps en `opt-level=2` (itérations rapides sans rendre l'UI saccadée).

---

## 6. Décisions annexes

### 6.1 Rendu du markdown
`StyledText` + `@markdown()` pour le corps ; blocs spécialisés pour : fences de code (coloration via un tokenizer Rust), tableaux (grille native), LaTeX (rendu `Path` à partir d'un parseur minimal ou image pré-rendue), UI générative (nœuds Slint générés depuis le `UiSpec`).

### 6.2 Coloration syntaxique
Tokenizer Rust (`logos`-style à la main) pour les langages du thème `code-theme.css`, mêmes couleurs que les tokens existants. Pas de Prism.

### 6.3 Ce qui est explicitement différé
- Excalidraw complet (scène, collaboration) → canvas natif en Phase 4.
- OCR local → l'API OpenAI Vision est conservée (même comportement, moins de code).
- Mise à jour auto : `self-replace` + manifeste GitHub Releases, Phase 4 ; l'UI et les états sont présents.

---

## 7. Critères d'acceptation de la fidélité

1. Les 8 presets de thème produisent les **mêmes valeurs RGB** que `getThemeCssVars` (test existant dans `theme.rs`).
2. Chaque écran listé dans `04-ux-flows-audit.md` §1 a un golden PNG de référence et un test qui échoue si un pixel diffère de plus de 2/255 en moyenne.
3. Toutes les transitions listées dans `03-design-system-audit.md` §5 ont une durée/easing identiques (test unitaire sur la table de motion).
4. Les raccourcis clavier de `04-ux-flows-audit.md` §3 sont couverts par des tests d'intégration `winit` (événements synthétiques).
5. Aucun `unwrap()`/`expect()`/`panic!` hors tests ; `clippy -D warnings` vert.

---

## 8. Alternatives écartées (résumé)

- **Tauri/Dioxus + React existant** : gains réels (mémoire, démarrage) mais la fidélité devient dépendante du moteur web de chaque OS et le rendu n'est pas Rust. Rejeté au regard de la contrainte « 100 % natif si possible ».
- **Iced/egui** : productivité élevée mais impossible d'atteindre C1 (ombres floutées, dégradés, états fins) sans réécrire des widgets from scratch.
- **GPUI** : techniquement le meilleur candidat pour les animations, mais pas de version publiable et une intégration macOS/Windows non documentée.
- **Makepad** : performances excellentes, mais le shaping de texte et la stabilité ne permettent pas C3/C4.
