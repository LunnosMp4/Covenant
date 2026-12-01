> **Note:** this matrix tracks the Slint exploration in `rust/`. The verified egui implementation and its evidence are in `07-parity-report.md` and `08-verification.md`.

# 05 — Matrice de parité Electron → Rust

Statut au dernier commit de travail. Légende :

| Symbole | Sens |
|---|---|
| ✅ | Implémenté et testé dans le crate Rust |
| 🟡 | Cœur métier fait, couche d'intégration/UI partielle |
| ⏳ | Conception faite, implémentation reportée (documentée ci-dessous) |
| ❌ | Volontairement abandonné (justifié) |

Colonne « preuve » : fichier Rust + nombre de tests quand il y en a.

---

## 1. Socle

| Domaine | État | Preuve / notes |
|---|---|---|
| Thèmes (8 presets, dégradés custom, migration legacy, CSS vars) | ✅ | `covenant-core/src/theme.rs`, 1 208 l., tests golden sur les 8 palettes |
| Config (`AppConfig`, défauts, normalisation, migrations) | ✅ | `covenant-core/src/config.rs` + `settings.rs` (19 tests) |
| Catalogue de modèles (2 OpenAI + 19 OpenCode, pricing exact) | ✅ | `covenant-core/src/models.rs` (20 tests) |
| Persistance `config.json` / `preprompts.json` (écriture atomique, corruption, mtime cache) | ✅ | `covenant-store` (52 tests) |
| Secrets (keychain + fallback chiffré ChaCha20-Poly1305) | ✅ | `covenant-store/src/secrets.rs`, `covenant-platform` (adaptateur) |
| Protocole IPC → bus typé | ✅ | `covenant-core/src/protocol.rs`, table `covenant-app/src/ipc_map.rs` |

## 2. Chat

| Fonction | État | Preuve / notes |
|---|---|---|
| Types + normalizers (`ChatMessage`, `ChatUsage`, sources, reasoning steps, conversations) | ✅ | `covenant-core/src/chat.rs` (41 tests) |
| Stream events (13 types) + coalescing 16 ms | ✅ | `covenant-core/src/stream.rs` (16 tests) |
| Découpage Markdown sûr pendant le stream | ✅ | `covenant-core/src/text.rs` (91 tests avec terminal/fuzzy) |
| Providers OpenAI Responses / OpenCode (responses, chat-completions) | 🟡 | `covenant-ai` (en cours) ; `messages`/`generate-content` : payload + deltas texte seulement |
| Boucle d'outils (5 rounds), MCP tools, terminal tools, UI générative | 🟡 | types et validation faits ; exécution branchée dans `covenant-app` |
| Titres automatiques | 🟡 | `covenant-ai/src/title.rs` |
| Transcription vocale | ⏳ | endpoints + types prêts ; capture micro non branchée |
| Rendu du transcript (bulles, raisonnement, blocs de code, tableaux, typage) | 🟡 | `covenant-ui/ui/surfaces/chat.slint` ; tableaux rendus en texte tabulé (grille native à venir) |
| LaTeX / KaTeX | ⏳ | parseur minimal + rendu `Path` prévu ; aujourd'hui le TeX est affiché tel quel |
| UI générative rendue (Stack/Metric/Chart/Table/…) | ⏳ | contrat + validation faits ; composants Slint à écrire |
| Sources, tool-cards, bouton stop, copie | 🟡 | structure présente, interactions partielles |

## 3. Barre de commandes & navigation

| Fonction | État | Preuve |
|---|---|---|
| Géométrie exacte (750×70, radius 16, gradient 135°, ombre, 8 px padding, 18/28 px) | ✅ | `covenant-ui/ui/command_bar.slint` |
| Placeholders par mode (`What can I help you with today?`, terminal, code) | ✅ | `covenant-ui/ui/app.slint` |
| États hover/focus/pressed/disabled + animations cubic-bezier | ✅ | `components.slint`, `command_bar.slint` |
| Liste de résultats (44 px, radius 10, badge, icônes) | ✅ | `covenant-ui/ui/results.slint` |
| Routage des inputs (`/`, `>`, `@`, mode terminal), fuzzy launcher, sélection clavier | 🟡 | `covenant-app/src/search.rs` + `covenant-core/src/launcher.rs` (scoring identique) |
| Historique de conversations (recherche, groupes, suppression) | 🟡 | helpers purs faits (`conversation.rs`), UI à brancher |
| Mentions `@instructions` | 🟡 | parseur fait (`text.rs`), popover UI à faire |
| Pièces jointes (images) | 🟡 | validation faite (`attachments.rs`), popover UI à faire |

## 4. Fonctionnalités métier

| Fonction | État | Preuve / notes |
|---|---|---|
| Tâches + gamification (XP, niveaux, streaks, rangs, heuristique) | ✅ cœur | `covenant-core/src/tasks.rs` (60 tests) ; popup UI ⏳ |
| Workflows (validation, commande par langage, payloads) | ✅ cœur | `covenant-core/src/workflow.rs` ; exécution = `tokio::process` dans l'app 🟡 |
| Preprompts / instructions globales | ✅ cœur | `covenant-core/src/preprompt.rs`, `covenant-store` |
| Notes (normalisation, previews, tags, index, fichiers) | ✅ cœur + store | `notes.rs` (1 214 l.), `NotesStore` ; UI notes ⏳ |
| Réunions (segments webm, fusion transcripts, recap, `fix_webm_duration`) | ✅ cœur | `notes.rs` ; capture audio système/micro ⏳ (API spécifiques par OS) |
| Presse-papiers (classification, hash SHA-1, dédup, TTL, purge, recherche) | ✅ cœur + store | `paste.rs` + `paste_store.rs` ; watcher OS 🟡 (`covenant-platform`) |
| Terminal (ANSI, OSC7, sentinelle, états, approbations, dimensions, tools) | ✅ cœur | `terminal.rs` (1 442 l.) ; PTY 🟡 (`covenant-platform`) ; vue terminal ⏳ |
| MCP (normalisation, endpoint, SSE, JSON-RPC, noms qualifiés) | ✅ cœur | `mcp.rs` (1 096 l., 38 tests) ; client HTTP 🟡 (`covenant-mcp`) |
| Web search (sélection auto, fallback, timeout, normalisation) | ✅ cœur | `search.rs` ; adaptateurs HTTP 🟡 (`covenant-ai`) |
| Usage & billing (parseurs OpenAI/OpenCode, ledger, coûts) | ✅ cœur | `usage.rs`, `ledger.rs` ; clients HTTP 🟡 |
| Covenant Code (sessions, normalizers, activité, diffs, SSH) | 🟡 | types + normalisation faits (`code.rs`) ; moteur local/SSH ⏳ (dépend du CLI OpenCode) |
| Excalidraw | ⏳ | scène JSON compatible prévue ; canvas natif reporté |
| Mise à jour automatique | ⏳ | états UI prévus, `self-replace` reporté |
| Onboarding | ⏳ | écran à écrire |

## 5. Système & fenêtres

| Fonction | État | Preuve |
|---|---|---|
| Fenêtre principale (frameless, transparente, always-on-top, bottom-centrée, 800×520 min) | 🟡 | `ui/app.slint` + `covenant-platform/src/window.rs` |
| Fenêtre réglages (1024×576, min 800×450, 16:9) | ⏳ | composant à écrire |
| Tray (icônes light/dark, menu, clic) | 🟡 | `covenant-platform/src/tray.rs` |
| 9 raccourcis globaux (défauts + migration) | ✅ config / 🟡 enregistrement | `settings.rs` + `hotkeys.rs` |
| Click-through par régions | ✅ algorithme | `pointer_regions.rs` (tests) ; application OS 🟡 |
| Multi-écrans / DPI | 🟡 | helpers de positionnement |
| Notifications natives | 🟡 | `notify.rs` |
| Lancement d'applications installées | 🟡 | `apps.rs` (Windows/macOS/Linux) |

## 6. Écarts assumés (et pourquoi)

1. **Pas de webview.** Excalidraw, les graphiques ECharts et CodeMirror sont
   remplacés par des rendus natifs. Conséquence : l'export `.excalidraw` reste
   compatible, mais l'édition collaborative temps réel n'est pas portée.
2. **LaTeX.** Rendu natif minimal ; les formules complexes s'affichent en
   source tant que le moteur de rendu n'est pas écrit.
3. **Audio.** La capture système (ScreenCaptureKit / WASAPI loopback / PulseAudio
   monitor) est spécifique à chaque OS et n'est pas encore branchée ; la
   transcription OpenAI, les segments et le recap sont, eux, implémentés.
4. **Covenant Code.** Le moteur s'appuie sur le CLI OpenCode fourni dans
   `resources/opencode-cli` ; l'intégration Rust (spawn + protocole) est
   planifiée, les types et la normalisation sont faits.
5. **Mise à jour auto.** Les états et le manifeste GitHub Releases sont prévus ;
   le remplacement binaire sécurisé (`self-replace` + signature) reste à faire.

## 7. Comment vérifier

```bash
cd rust
cargo test --workspace                 # logique métier + store + UI
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release
./target/release/covenant --bench-startup
```

Les tests de `covenant-core` sont la copie exécutable des 57 suites Vitest de
l'application Electron : mêmes invariants, mêmes constantes.
