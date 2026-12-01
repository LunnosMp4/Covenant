//! Shared settings blocks and their normalizers.
//!
//! Replaces the settings half of `src/shared/config.ts` (`ButtonVisibility`,
//! `ShortcutConfig`, `NotesSettings`) and `src/shared/code/codeNormalizers.ts`
//! (`CodeSettings`, `CodePermissionSettings`).
//!
//! Every normalizer consumes raw JSON: `config.json` is user-editable and
//! renderer payloads are untrusted, so missing, partial or wrongly-typed values
//! must fall back to the documented default instead of failing.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Clipboard-history settings and their normalizer belong to the paste domain
/// (`crate::paste`); they are re-exported here so a whole config block can be
/// read, normalized and tested from a single module.
pub use crate::paste::{normalize_paste_manager_settings, PasteManagerSettings};

fn as_object(raw: Option<&Value>) -> Option<&Map<String, Value>> {
    raw.and_then(Value::as_object)
}

fn boolean(obj: &Map<String, Value>, key: &str, fallback: bool) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

/// Truncates to `max` Unicode scalar values, mirroring `String#slice`.
fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

// ---------------------------------------------------------------------------
// Button visibility
// ---------------------------------------------------------------------------

/// Which command-bar buttons the renderer shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ButtonVisibility {
    pub workflow: bool,
    pub tasks: bool,
    pub notes: bool,
    pub code: bool,
}

impl Default for ButtonVisibility {
    fn default() -> Self {
        Self {
            workflow: true,
            tasks: true,
            notes: true,
            code: true,
        }
    }
}

impl ButtonVisibility {
    /// Everything visible, the shipped default.
    pub const fn all_visible() -> Self {
        Self {
            workflow: true,
            tasks: true,
            notes: true,
            code: true,
        }
    }
}

/// Reads `buttonVisibility`; unknown keys are ignored and a missing or
/// non-boolean key keeps the default (`true`).
pub fn normalize_button_visibility(raw: Option<&Value>) -> ButtonVisibility {
    let Some(obj) = as_object(raw) else {
        return ButtonVisibility::default();
    };
    let defaults = ButtonVisibility::default();
    ButtonVisibility {
        workflow: boolean(obj, "workflow", defaults.workflow),
        tasks: boolean(obj, "tasks", defaults.tasks),
        notes: boolean(obj, "notes", defaults.notes),
        code: boolean(obj, "code", defaults.code),
    }
}

// ---------------------------------------------------------------------------
// Global shortcuts
// ---------------------------------------------------------------------------

/// The default accelerator for the paste-manager view.
pub const DEFAULT_OPEN_PASTE_SHORTCUT: &str = "Alt+V";
/// The accelerator used before the paste manager shipped its own default; it
/// is migrated on read so users keep a working shortcut.
pub const LEGACY_OPEN_PASTE_SHORTCUT: &str = "Ctrl+Alt+V";

/// Global accelerator per command-bar entry. Empty strings mean "unbound".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShortcutConfig {
    pub open_app: String,
    pub open_last_conversation: String,
    pub open_app_terminal: String,
    pub open_tasks: String,
    pub open_paste: String,
    pub open_notes: String,
    pub open_code: String,
    pub toggle_code_mode: String,
    pub toggle_pin: String,
}

impl Default for ShortcutConfig {
    fn default() -> Self {
        Self {
            open_app: "Alt+Space".to_string(),
            open_last_conversation: "Ctrl+Alt+Space".to_string(),
            open_app_terminal: "Alt+T".to_string(),
            open_tasks: "Alt+L".to_string(),
            open_paste: DEFAULT_OPEN_PASTE_SHORTCUT.to_string(),
            open_notes: "Alt+N".to_string(),
            open_code: "Alt+C".to_string(),
            toggle_code_mode: "Alt+M".to_string(),
            toggle_pin: "Alt+P".to_string(),
        }
    }
}

/// Reads `shortcuts`: every key is independent, non-strings are ignored and
/// the legacy `openPaste` default migrates to [`DEFAULT_OPEN_PASTE_SHORTCUT`].
pub fn normalize_shortcuts(raw: Option<&Value>) -> ShortcutConfig {
    let defaults = ShortcutConfig::default();
    let Some(obj) = as_object(raw) else {
        return defaults;
    };
    let read = |key: &str, fallback: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_string()
    };
    let open_paste = read("openPaste", &defaults.open_paste);
    let open_paste = if open_paste == LEGACY_OPEN_PASTE_SHORTCUT {
        DEFAULT_OPEN_PASTE_SHORTCUT.to_string()
    } else {
        open_paste
    };
    ShortcutConfig {
        open_app: read("openApp", &defaults.open_app),
        open_last_conversation: read("openLastConversation", &defaults.open_last_conversation),
        open_app_terminal: read("openAppTerminal", &defaults.open_app_terminal),
        open_tasks: read("openTasks", &defaults.open_tasks),
        open_paste,
        open_notes: read("openNotes", &defaults.open_notes),
        open_code: read("openCode", &defaults.open_code),
        toggle_code_mode: read("toggleCodeMode", &defaults.toggle_code_mode),
        toggle_pin: read("togglePin", &defaults.toggle_pin),
    }
}

// ---------------------------------------------------------------------------
// Notes / meeting recorder
// ---------------------------------------------------------------------------

/// Longest accepted ISO-639-1 hint for transcription.
pub const MAX_TRANSCRIPTION_LANGUAGE_LENGTH: usize = 12;
/// Longest accepted custom recap prompt, in characters.
pub const MAX_SUMMARY_PROMPT_LENGTH: usize = 20_000;
/// Meeting transcription model used when none is configured.
pub const DEFAULT_TRANSCRIPTION_MODEL_ID: &str = "gpt-4o-transcribe-diarize";

/// Transcription model selectable in the Notes settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TranscriptionModel {
    /// Transcribes and identifies speakers; the default for meetings.
    #[default]
    #[serde(rename = "gpt-4o-transcribe-diarize")]
    Gpt4oTranscribeDiarize,
    /// Higher accuracy, no speaker labels.
    #[serde(rename = "gpt-4o-transcribe")]
    Gpt4oTranscribe,
    /// Legacy model, no speaker labels.
    #[serde(rename = "whisper-1")]
    Whisper1,
}

impl TranscriptionModel {
    /// Every selectable model, in picker order.
    pub const ALL: [TranscriptionModel; 3] = [
        TranscriptionModel::Gpt4oTranscribeDiarize,
        TranscriptionModel::Gpt4oTranscribe,
        TranscriptionModel::Whisper1,
    ];

    /// The persisted id (`transcriptionModel`).
    pub const fn as_str(self) -> &'static str {
        match self {
            TranscriptionModel::Gpt4oTranscribeDiarize => "gpt-4o-transcribe-diarize",
            TranscriptionModel::Gpt4oTranscribe => "gpt-4o-transcribe",
            TranscriptionModel::Whisper1 => "whisper-1",
        }
    }

    /// Parses a stored id; anything unknown falls back to the default.
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("gpt-4o-transcribe") => TranscriptionModel::Gpt4oTranscribe,
            Some("whisper-1") => TranscriptionModel::Whisper1,
            Some("gpt-4o-transcribe-diarize") => TranscriptionModel::Gpt4oTranscribeDiarize,
            _ => TranscriptionModel::default(),
        }
    }

    /// Human label for the settings picker.
    pub const fn label(self) -> &'static str {
        match self {
            TranscriptionModel::Gpt4oTranscribeDiarize => "GPT-4o Transcribe Diarize",
            TranscriptionModel::Gpt4oTranscribe => "GPT-4o Transcribe",
            TranscriptionModel::Whisper1 => "Whisper v1",
        }
    }

    /// One-line description for the settings picker.
    pub const fn description(self) -> &'static str {
        match self {
            TranscriptionModel::Gpt4oTranscribeDiarize => {
                "Transcribes and identifies who is speaking. Recommended for meetings."
            }
            TranscriptionModel::Gpt4oTranscribe => "Higher accuracy without speaker labels.",
            TranscriptionModel::Whisper1 => "Legacy transcription model without speaker labels.",
        }
    }
}

/// Persisted `config.notes`: meeting capture + recap preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotesSettings {
    /// Capture system audio by default when starting a meeting.
    pub capture_system_audio: bool,
    /// Keep the recorded audio files after transcription.
    pub keep_audio: bool,
    pub transcription_model: TranscriptionModel,
    /// ISO-639-1 language code, or empty for auto-detection.
    pub transcription_language: String,
    /// Model used for the meeting recap; empty = current chat model.
    pub summary_model: String,
    /// Custom recap instructions; empty = built-in prompt.
    pub summary_prompt: String,
}

impl Default for NotesSettings {
    fn default() -> Self {
        Self {
            capture_system_audio: true,
            keep_audio: true,
            transcription_model: TranscriptionModel::default(),
            transcription_language: String::new(),
            summary_model: String::new(),
            summary_prompt: String::new(),
        }
    }
}

/// Reads `notes`: the language hint is trimmed and capped at 12 characters, the
/// recap prompt at 20 000 characters, and unknown transcription models fall back
/// to `gpt-4o-transcribe-diarize`.
pub fn normalize_notes_settings(raw: Option<&Value>) -> NotesSettings {
    let defaults = NotesSettings::default();
    let Some(obj) = as_object(raw) else {
        return defaults;
    };
    let transcription_language = obj
        .get("transcriptionLanguage")
        .and_then(Value::as_str)
        .map(|value| truncate_chars(value.trim(), MAX_TRANSCRIPTION_LANGUAGE_LENGTH))
        .unwrap_or_default();
    let summary_model = obj
        .get("summaryModel")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let summary_prompt = obj
        .get("summaryPrompt")
        .and_then(Value::as_str)
        .map(|value| truncate_chars(value, MAX_SUMMARY_PROMPT_LENGTH))
        .unwrap_or_default();
    NotesSettings {
        capture_system_audio: boolean(obj, "captureSystemAudio", defaults.capture_system_audio),
        keep_audio: boolean(obj, "keepAudio", defaults.keep_audio),
        transcription_model: TranscriptionModel::parse(
            obj.get("transcriptionModel").and_then(Value::as_str),
        ),
        transcription_language,
        summary_model,
        summary_prompt,
    }
}

// ---------------------------------------------------------------------------
// Covenant Code
// ---------------------------------------------------------------------------

/// How a Covenant Code tool call is gated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodePermissionEffect {
    Allow,
    #[default]
    Ask,
    Deny,
}

impl CodePermissionEffect {
    /// Every effect, weakest to strongest restriction.
    pub const ALL: [CodePermissionEffect; 3] = [
        CodePermissionEffect::Allow,
        CodePermissionEffect::Ask,
        CodePermissionEffect::Deny,
    ];

    /// The persisted value.
    pub const fn as_str(self) -> &'static str {
        match self {
            CodePermissionEffect::Allow => "allow",
            CodePermissionEffect::Ask => "ask",
            CodePermissionEffect::Deny => "deny",
        }
    }

    /// Parses a stored value; `None` when the token is unknown.
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value {
            Some("allow") => Some(CodePermissionEffect::Allow),
            Some("ask") => Some(CodePermissionEffect::Ask),
            Some("deny") => Some(CodePermissionEffect::Deny),
            _ => None,
        }
    }
}

/// Per-action permission defaults applied to new Code sessions.
///
/// The key keeps its historical `external_directory` spelling: it is persisted
/// verbatim, so renaming it would silently reset the user's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodePermissionSettings {
    pub edit: CodePermissionEffect,
    pub bash: CodePermissionEffect,
    #[serde(rename = "external_directory")]
    pub external_directory: CodePermissionEffect,
    pub webfetch: CodePermissionEffect,
}

impl Default for CodePermissionSettings {
    fn default() -> Self {
        Self {
            edit: CodePermissionEffect::Ask,
            bash: CodePermissionEffect::Ask,
            external_directory: CodePermissionEffect::Ask,
            webfetch: CodePermissionEffect::Allow,
        }
    }
}

/// Persisted `config.code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodeSettings {
    pub auto_start: bool,
    pub default_model: String,
    pub default_variant: String,
    pub permission: CodePermissionSettings,
    /// Local OpenCode server port; `0` lets the runtime pick one.
    pub server_port: u16,
    pub notify_on_awaiting: bool,
    pub notify_on_finish: bool,
}

impl Default for CodeSettings {
    fn default() -> Self {
        Self {
            auto_start: false,
            default_model: String::new(),
            default_variant: String::new(),
            permission: CodePermissionSettings::default(),
            server_port: 0,
            notify_on_awaiting: true,
            notify_on_finish: true,
        }
    }
}

fn normalize_effect(value: Option<&Value>, fallback: CodePermissionEffect) -> CodePermissionEffect {
    CodePermissionEffect::parse(value.and_then(Value::as_str)).unwrap_or(fallback)
}

/// Reads `code.permission`; invalid or missing effects keep their default.
pub fn normalize_code_permissions(raw: Option<&Value>) -> CodePermissionSettings {
    let defaults = CodePermissionSettings::default();
    let Some(obj) = as_object(raw) else {
        return defaults;
    };
    CodePermissionSettings {
        edit: normalize_effect(obj.get("edit"), defaults.edit),
        bash: normalize_effect(obj.get("bash"), defaults.bash),
        external_directory: normalize_effect(
            obj.get("external_directory"),
            defaults.external_directory,
        ),
        webfetch: normalize_effect(obj.get("webfetch"), defaults.webfetch),
    }
}

/// Reads `code`: the port is rounded and must be a number in `0..=65535`
/// (anything else becomes `0`), model ids are trimmed.
pub fn normalize_code_settings(raw: Option<&Value>) -> CodeSettings {
    let defaults = CodeSettings::default();
    let Some(obj) = as_object(raw) else {
        return defaults;
    };
    CodeSettings {
        auto_start: boolean(obj, "autoStart", defaults.auto_start),
        default_model: obj
            .get("defaultModel")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string(),
        default_variant: obj
            .get("defaultVariant")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string(),
        permission: normalize_code_permissions(obj.get("permission")),
        server_port: normalize_code_port(obj.get("serverPort")),
        notify_on_awaiting: boolean(obj, "notifyOnAwaiting", defaults.notify_on_awaiting),
        notify_on_finish: boolean(obj, "notifyOnFinish", defaults.notify_on_finish),
    }
}

fn normalize_code_port(value: Option<&Value>) -> u16 {
    let Some(Value::Number(number)) = value else {
        return 0;
    };
    let Some(rounded) = number.as_f64().map(f64::round) else {
        return 0;
    };
    if rounded.is_finite() && (0.0..=65535.0).contains(&rounded) {
        rounded as u16
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn button_visibility_defaults_to_all_visible() {
        let defaults = normalize_button_visibility(None);
        assert_eq!(defaults, ButtonVisibility::all_visible());
        assert!(defaults.workflow && defaults.tasks && defaults.notes && defaults.code);
    }

    #[test]
    fn button_visibility_keeps_booleans_and_ignores_junk() {
        let normalized = normalize_button_visibility(Some(&json!({
            "workflow": false,
            "tasks": "yes",
            "notes": true
        })));
        assert!(!normalized.workflow);
        assert!(normalized.tasks);
        assert!(normalized.notes);
        assert!(normalized.code);
        assert_eq!(
            normalize_button_visibility(Some(&json!("nope"))),
            ButtonVisibility::default()
        );
    }

    #[test]
    fn shortcuts_defaults_and_gap_filling() {
        let defaults = normalize_shortcuts(None);
        assert_eq!(defaults, ShortcutConfig::default());
        assert_eq!(defaults.open_app, "Alt+Space");
        assert_eq!(defaults.open_last_conversation, "Ctrl+Alt+Space");
        assert_eq!(defaults.open_paste, "Alt+V");
        assert_eq!(normalize_shortcuts(Some(&Value::Null)), defaults);

        let normalized = normalize_shortcuts(Some(&json!({ "openApp": "Ctrl+Space" })));
        assert_eq!(normalized.open_app, "Ctrl+Space");
        assert_eq!(
            normalized.open_last_conversation,
            defaults.open_last_conversation
        );
        assert_eq!(normalized.toggle_pin, "Alt+P");
    }

    #[test]
    fn shortcuts_ignore_non_strings() {
        let normalized = normalize_shortcuts(Some(&json!({ "openApp": 42, "openTasks": "Alt+K" })));
        assert_eq!(normalized.open_app, "Alt+Space");
        assert_eq!(normalized.open_tasks, "Alt+K");
    }

    #[test]
    fn shortcuts_migrate_legacy_open_paste() {
        let normalized = normalize_shortcuts(Some(&json!({
            "openPaste": LEGACY_OPEN_PASTE_SHORTCUT,
            "togglePin": "Ctrl+Alt+P"
        })));
        assert_eq!(normalized.open_paste, "Alt+V");
        assert_eq!(normalized.toggle_pin, "Ctrl+Alt+P");

        // An explicit rebind is preserved.
        let rebound = normalize_shortcuts(Some(&json!({ "openPaste": "Ctrl+Shift+V" })));
        assert_eq!(rebound.open_paste, "Ctrl+Shift+V");
    }

    #[test]
    fn notes_settings_defaults() {
        let defaults = normalize_notes_settings(None);
        assert_eq!(defaults, NotesSettings::default());
        assert!(defaults.capture_system_audio);
        assert!(defaults.keep_audio);
        assert_eq!(
            defaults.transcription_model,
            TranscriptionModel::Gpt4oTranscribeDiarize
        );
        assert_eq!(
            defaults.transcription_model.as_str(),
            DEFAULT_TRANSCRIPTION_MODEL_ID
        );
        assert_eq!(defaults.transcription_language, "");
        assert_eq!(defaults.summary_model, "");
        assert_eq!(defaults.summary_prompt, "");
    }

    #[test]
    fn notes_settings_normalize_fields() {
        let normalized = normalize_notes_settings(Some(&json!({
            "captureSystemAudio": false,
            "keepAudio": "no",
            "transcriptionModel": "whisper-1",
            "transcriptionLanguage": "  fr-CA-extra  ",
            "summaryModel": "  gpt-6.1-sol  ",
            "summaryPrompt": 42
        })));
        assert!(!normalized.capture_system_audio);
        assert!(normalized.keep_audio);
        assert_eq!(normalized.transcription_model, TranscriptionModel::Whisper1);
        assert_eq!(normalized.transcription_language, "fr-CA-extra");
        assert_eq!(normalized.summary_model, "gpt-6.1-sol");
        assert_eq!(normalized.summary_prompt, "");
    }

    #[test]
    fn notes_settings_reject_unknown_transcription_model() {
        let normalized = normalize_notes_settings(Some(&json!({
            "transcriptionModel": "whisper-2"
        })));
        assert_eq!(
            normalized.transcription_model,
            TranscriptionModel::Gpt4oTranscribeDiarize
        );
        assert_eq!(TranscriptionModel::ALL.len(), 3);
        assert_eq!(
            TranscriptionModel::parse(Some("gpt-4o-transcribe")),
            TranscriptionModel::Gpt4oTranscribe
        );
    }

    #[test]
    fn notes_settings_truncate_long_strings() {
        let language = "a".repeat(40);
        let prompt = "b".repeat(MAX_SUMMARY_PROMPT_LENGTH + 25);
        let normalized = normalize_notes_settings(Some(&json!({
            "transcriptionLanguage": language,
            "summaryPrompt": prompt
        })));
        assert_eq!(
            normalized.transcription_language.chars().count(),
            MAX_TRANSCRIPTION_LANGUAGE_LENGTH
        );
        assert_eq!(
            normalized.summary_prompt.chars().count(),
            MAX_SUMMARY_PROMPT_LENGTH
        );
    }

    #[test]
    fn paste_settings_are_reachable_through_settings() {
        let settings = normalize_paste_manager_settings(None);
        assert_eq!(settings, PasteManagerSettings::default());
    }

    #[test]
    fn paste_settings_clamp_bounds() {
        let low = normalize_paste_manager_settings(Some(&json!({
            "maxItems": 1,
            "maxAgeDays": 0
        })));
        assert_eq!(low.max_items, 10);
        assert_eq!(low.max_age_days, Some(1));

        let high = normalize_paste_manager_settings(Some(&json!({
            "maxItems": 9_999_999,
            "maxAgeDays": 99_999
        })));
        assert_eq!(high.max_items, 100_000);
        assert_eq!(high.max_age_days, Some(3_650));

        let unlimited = normalize_paste_manager_settings(Some(&json!({
            "enabled": false,
            "maxAgeDays": null,
            "ocrEnabled": true
        })));
        assert!(!unlimited.enabled);
        assert_eq!(unlimited.max_age_days, None);
        assert!(unlimited.ocr_enabled);
        assert_eq!(unlimited.max_items, 1_000);
    }

    #[test]
    fn code_settings_defaults() {
        let defaults = normalize_code_settings(None);
        assert_eq!(defaults, CodeSettings::default());
        assert!(!defaults.auto_start);
        assert_eq!(defaults.default_model, "");
        assert_eq!(defaults.server_port, 0);
        assert!(defaults.notify_on_awaiting);
        assert!(defaults.notify_on_finish);
        assert_eq!(defaults.permission.edit, CodePermissionEffect::Ask);
        assert_eq!(defaults.permission.bash, CodePermissionEffect::Ask);
        assert_eq!(
            defaults.permission.external_directory,
            CodePermissionEffect::Ask
        );
        assert_eq!(defaults.permission.webfetch, CodePermissionEffect::Allow);
    }

    #[test]
    fn code_settings_normalize_fields_and_port() {
        let normalized = normalize_code_settings(Some(&json!({
            "autoStart": true,
            "defaultModel": "  opencode-go/gpt-6-luna  ",
            "defaultVariant": "  high  ",
            "serverPort": 4096,
            "permission": { "edit": "allow", "bash": "deny", "webfetch": "bogus" }
        })));
        assert!(normalized.auto_start);
        assert_eq!(normalized.default_model, "opencode-go/gpt-6-luna");
        assert_eq!(normalized.default_variant, "high");
        assert_eq!(normalized.server_port, 4096);
        assert_eq!(normalized.permission.edit, CodePermissionEffect::Allow);
        assert_eq!(normalized.permission.bash, CodePermissionEffect::Deny);
        assert_eq!(
            normalized.permission.external_directory,
            CodePermissionEffect::Ask
        );
        assert_eq!(normalized.permission.webfetch, CodePermissionEffect::Allow);

        for port in [
            json!(70_000),
            json!(-1),
            json!("8080"),
            json!(65_535.6),
            json!(null),
        ] {
            let settings = normalize_code_settings(Some(&json!({ "serverPort": port })));
            assert_eq!(settings.server_port, 0, "port value: {port}");
        }
        let rounded = normalize_code_settings(Some(&json!({ "serverPort": 8080.6 })));
        assert_eq!(rounded.server_port, 8081);
        let half = normalize_code_settings(Some(&json!({ "serverPort": 1.5 })));
        assert_eq!(half.server_port, 2);
        let max = normalize_code_settings(Some(&json!({ "serverPort": 65_535 })));
        assert_eq!(max.server_port, 65_535);
    }

    #[test]
    fn code_settings_serialize_with_persisted_key_names() {
        let value = serde_json::to_value(CodeSettings::default()).expect("serializes");
        assert!(value.get("serverPort").is_some());
        assert!(value.get("notifyOnAwaiting").is_some());
        assert!(value["permission"].get("external_directory").is_some());
        assert_eq!(value["permission"]["webfetch"], json!("allow"));
    }

    #[test]
    fn notes_settings_serialize_with_persisted_key_names() {
        let value = serde_json::to_value(NotesSettings::default()).expect("serializes");
        assert_eq!(
            value["transcriptionModel"],
            json!("gpt-4o-transcribe-diarize")
        );
        assert_eq!(value["captureSystemAudio"], json!(true));
        assert_eq!(value["keepAudio"], json!(true));
    }
}
