//! Covenant Code settings and selectors, ported from `src/shared/code/*`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CODE_PROVIDER_ID: &str = "opencode-go";
pub const LOCAL_CONNECTION_ID: &str = "local";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodePermissionEffect {
    Allow,
    Ask,
    Deny,
}

impl CodePermissionEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            CodePermissionEffect::Allow => "allow",
            CodePermissionEffect::Ask => "ask",
            CodePermissionEffect::Deny => "deny",
        }
    }

    fn normalize(value: Option<&Value>, fallback: Self) -> Self {
        match value.and_then(Value::as_str) {
            Some("allow") => CodePermissionEffect::Allow,
            Some("ask") => CodePermissionEffect::Ask,
            Some("deny") => CodePermissionEffect::Deny,
            _ => fallback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodePermissionSettings {
    pub edit: CodePermissionEffect,
    pub bash: CodePermissionEffect,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeSettings {
    pub auto_start: bool,
    pub default_model: String,
    pub default_variant: String,
    pub permission: CodePermissionSettings,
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

pub fn normalize_code_permissions(raw: Option<&Value>) -> CodePermissionSettings {
    let Some(obj) = raw.and_then(Value::as_object) else {
        return CodePermissionSettings::default();
    };
    let defaults = CodePermissionSettings::default();
    CodePermissionSettings {
        edit: CodePermissionEffect::normalize(obj.get("edit"), defaults.edit),
        bash: CodePermissionEffect::normalize(obj.get("bash"), defaults.bash),
        external_directory: CodePermissionEffect::normalize(
            obj.get("external_directory").or_else(|| obj.get("externalDirectory")),
            defaults.external_directory,
        ),
        webfetch: CodePermissionEffect::normalize(obj.get("webfetch"), defaults.webfetch),
    }
}

pub fn normalize_code_settings(raw: Option<&Value>) -> CodeSettings {
    let Some(obj) = raw.and_then(Value::as_object) else {
        return CodeSettings::default();
    };
    let defaults = CodeSettings::default();
    let server_port = match obj.get("serverPort") {
        Some(Value::Number(number)) => number
            .as_f64()
            .map(|value| value.round())
            .filter(|value| *value >= 0.0 && *value <= 65535.0)
            .map(|value| value as u16)
            .unwrap_or(0),
        _ => 0,
    };
    CodeSettings {
        auto_start: matches!(obj.get("autoStart"), Some(Value::Bool(true))),
        default_model: obj
            .get("defaultModel")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        default_variant: obj
            .get("defaultVariant")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        permission: normalize_code_permissions(obj.get("permission")),
        server_port,
        notify_on_awaiting: match obj.get("notifyOnAwaiting") {
            Some(Value::Bool(value)) => *value,
            _ => defaults.notify_on_awaiting,
        },
        notify_on_finish: match obj.get("notifyOnFinish") {
            Some(Value::Bool(value)) => *value,
            _ => defaults.notify_on_finish,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeProject {
    pub id: String,
    pub name: String,
    pub directory: String,
    pub connection_id: String,
    pub added_at: i64,
}

pub fn normalize_code_project(raw: &Value, now: i64) -> Option<CodeProject> {
    let obj = raw.as_object()?;
    let directory = obj
        .get("directory")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let trimmed_dir = directory.trim_end_matches(['/', '\\']);
    let fallback_name = trimmed_dir
        .rsplit(['/', '\\'])
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or(directory);
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_name);
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let connection_id = obj
        .get("connectionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(LOCAL_CONNECTION_ID);
    let added_at = obj
        .get("addedAt")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .map(|value| value as i64)
        .unwrap_or(now);
    Some(CodeProject {
        id: id.to_string(),
        name: name.to_string(),
        directory: directory.to_string(),
        connection_id: connection_id.to_string(),
        added_at,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    pub provider_id: String,
    pub id: String,
    pub variant: Option<String>,
}

impl ModelRef {
    pub fn to_selector(&self) -> String {
        match &self.variant {
            Some(variant) => format!("{}/{}#{}", self.provider_id, self.id, variant),
            None => format!("{}/{}", self.provider_id, self.id),
        }
    }
}

/// Parses `provider/model#variant`. Empty input yields the default provider and
/// an empty model id.
pub fn parse_model_selector(selector: Option<&str>) -> ModelRef {
    let Some(raw) = selector else {
        return ModelRef {
            provider_id: CODE_PROVIDER_ID.into(),
            id: String::new(),
            variant: None,
        };
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ModelRef {
            provider_id: CODE_PROVIDER_ID.into(),
            id: String::new(),
            variant: None,
        };
    }
    let (rest, variant) = match trimmed.split_once('#') {
        Some((rest, variant)) if !variant.trim().is_empty() => {
            (rest, Some(variant.trim().to_string()))
        }
        Some((rest, _)) => (rest, None),
        None => (trimmed, None),
    };
    match rest.split_once('/') {
        Some((provider, id)) if !provider.trim().is_empty() => ModelRef {
            provider_id: provider.trim().to_string(),
            id: id.trim().to_string(),
            variant,
        },
        _ => ModelRef {
            provider_id: CODE_PROVIDER_ID.into(),
            id: rest.trim().to_string(),
            variant,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_defaults_and_normalization() {
        let defaults = CodeSettings::default();
        assert!(!defaults.auto_start);
        assert_eq!(defaults.permission.webfetch, CodePermissionEffect::Allow);

        let settings = normalize_code_settings(Some(&json!({
            "autoStart": true,
            "defaultModel": " opencode-go/kimi-k3 ",
            "defaultVariant": " high ",
            "serverPort": 70000.4,
            "permission": {"edit": "deny", "bash": "nope", "webfetch": "ask"},
            "notifyOnFinish": false
        })));
        assert!(settings.auto_start);
        assert_eq!(settings.default_model, "opencode-go/kimi-k3");
        assert_eq!(settings.default_variant, "high");
        assert_eq!(settings.server_port, 0);
        assert_eq!(settings.permission.edit, CodePermissionEffect::Deny);
        assert_eq!(settings.permission.bash, CodePermissionEffect::Ask);
        assert_eq!(settings.permission.webfetch, CodePermissionEffect::Ask);
        assert!(!settings.notify_on_finish);
        assert!(settings.notify_on_awaiting);
    }

    #[test]
    fn port_is_clamped() {
        let port = normalize_code_settings(Some(&json!({"serverPort": 4096.6})));
        assert_eq!(port.server_port, 4097);
        let negative = normalize_code_settings(Some(&json!({"serverPort": -1})));
        assert_eq!(negative.server_port, 0);
    }

    #[test]
    fn projects_derive_names() {
        let project = normalize_code_project(
            &json!({"id": "p1", "directory": "/home/me/projects/covenant/", "addedAt": 10}),
            99,
        )
        .unwrap();
        assert_eq!(project.name, "covenant");
        assert_eq!(project.connection_id, LOCAL_CONNECTION_ID);
        assert_eq!(project.added_at, 10);
        assert!(normalize_code_project(&json!({"directory": "  "}), 0).is_none());
    }

    #[test]
    fn selector_parsing() {
        let parsed = parse_model_selector(Some("opencode-go/kimi-k3#high"));
        assert_eq!(parsed.provider_id, "opencode-go");
        assert_eq!(parsed.id, "kimi-k3");
        assert_eq!(parsed.variant.as_deref(), Some("high"));
        assert_eq!(parsed.to_selector(), "opencode-go/kimi-k3#high");

        let bare = parse_model_selector(Some("glm-5.3"));
        assert_eq!(bare.provider_id, "opencode-go");
        assert_eq!(bare.id, "glm-5.3");
        assert!(bare.variant.is_none());

        let empty = parse_model_selector(None);
        assert_eq!(empty.provider_id, "opencode-go");
        assert!(empty.id.is_empty());
    }
}
