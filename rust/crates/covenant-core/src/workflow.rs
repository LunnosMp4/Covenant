//! Workflows: persisted shape, CRUD normalization and process commands.
//!
//! Ported from `src/shared/domain/workflow.ts`, `src/main/features/workflows.ts`
//! and `src/main/services/argParser.ts`. Spawning, temp files and IPC belong to
//! the app/platform crates; this module owns the validation and the exact
//! `(program, args)` each language resolves to.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowLanguage {
    Powershell,
    Cmd,
    Python,
    NodeJs,
    Shell,
    Custom,
}

impl WorkflowLanguage {
    pub const ALL: [WorkflowLanguage; 6] = [
        WorkflowLanguage::Powershell,
        WorkflowLanguage::Cmd,
        WorkflowLanguage::Python,
        WorkflowLanguage::NodeJs,
        WorkflowLanguage::Shell,
        WorkflowLanguage::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            WorkflowLanguage::Powershell => "powershell",
            WorkflowLanguage::Cmd => "cmd",
            WorkflowLanguage::Python => "python",
            WorkflowLanguage::NodeJs => "nodejs",
            WorkflowLanguage::Shell => "shell",
            WorkflowLanguage::Custom => "custom",
        }
    }

    /// `normalizeWorkflowLanguage`: trimmed, lowercased, validated.
    pub fn parse(value: Option<&str>) -> Result<Self, WorkflowError> {
        let normalized = value
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        match normalized.as_str() {
            "powershell" => Ok(WorkflowLanguage::Powershell),
            "cmd" => Ok(WorkflowLanguage::Cmd),
            "python" => Ok(WorkflowLanguage::Python),
            "nodejs" => Ok(WorkflowLanguage::NodeJs),
            "shell" => Ok(WorkflowLanguage::Shell),
            "custom" => Ok(WorkflowLanguage::Custom),
            _ => Err(WorkflowError::InvalidLanguage),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowStatus {
    Running,
    Success,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowLogType {
    Info,
    Error,
}

/// The persisted workflow array lives under `preprompts.json:workflows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    pub id: String,
    pub title: String,
    pub language: WorkflowLanguage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_command: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowStatusUpdatePayload {
    pub id: String,
    pub status: WorkflowStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowLogPayload {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: WorkflowLogType,
    pub text: String,
}

/// Untrusted renderer payload for `save-workflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub custom_command: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
}

/// A normalized workflow payload, ready to be persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedWorkflow {
    pub title: String,
    pub language: WorkflowLanguage,
    pub custom_command: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    #[error("Workflow language is invalid.")]
    InvalidLanguage,
    #[error("Workflow title is required.")]
    TitleRequired,
    #[error("Workflow content is required.")]
    ContentRequired,
    #[error("Custom command is required for custom workflows.")]
    CustomCommandRequired,
    #[error("Custom run command is required for custom workflows.")]
    CustomRunCommandRequired,
    #[error("CMD workflows are supported only on Windows.")]
    CmdWindowsOnly,
}

/// `saveWorkflow` checks the language before the title, then the content, then
/// the custom command, so the first error message matches the TS helper.
pub fn normalize_workflow_input(
    input: &WorkflowInput,
) -> Result<NormalizedWorkflow, WorkflowError> {
    let language = WorkflowLanguage::parse(input.language.as_deref())?;
    let title = input
        .title
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();
    // `content` is not trimmed: leading whitespace is meaningful in scripts.
    let content = input.content.clone().unwrap_or_default();
    let custom_command = input
        .custom_command
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();

    if title.is_empty() {
        return Err(WorkflowError::TitleRequired);
    }
    if content.trim().is_empty() {
        return Err(WorkflowError::ContentRequired);
    }
    if language == WorkflowLanguage::Custom && custom_command.is_empty() {
        return Err(WorkflowError::CustomCommandRequired);
    }

    Ok(NormalizedWorkflow {
        title,
        language,
        custom_command: (language == WorkflowLanguage::Custom).then_some(custom_command),
        content,
    })
}

/// `saveWorkflow`: replaces a workflow with the same id, otherwise appends a
/// new one. `new_id` is injected (the app passes a UUID v4).
pub fn save_workflow(
    workflows: &[Workflow],
    input: &WorkflowInput,
    new_id: impl Into<String>,
) -> Result<Vec<Workflow>, WorkflowError> {
    let normalized = normalize_workflow_input(input)?;
    let existing_id = input.id.as_deref().unwrap_or_default().trim();

    if !existing_id.is_empty() && workflows.iter().any(|item| item.id == existing_id) {
        return Ok(workflows
            .iter()
            .map(|item| {
                if item.id == existing_id {
                    Workflow {
                        id: item.id.clone(),
                        title: normalized.title.clone(),
                        language: normalized.language,
                        custom_command: normalized.custom_command.clone(),
                        content: normalized.content.clone(),
                    }
                } else {
                    item.clone()
                }
            })
            .collect());
    }

    let created = Workflow {
        id: if existing_id.is_empty() {
            new_id.into()
        } else {
            existing_id.to_string()
        },
        title: normalized.title,
        language: normalized.language,
        custom_command: normalized.custom_command,
        content: normalized.content,
    };

    let mut next = workflows.to_vec();
    next.push(created);
    Ok(next)
}

/// `deleteWorkflow`: unknown or blank ids are a no-op.
pub fn delete_workflow(workflows: &[Workflow], id: &str) -> Vec<Workflow> {
    let normalized_id = id.trim();
    if normalized_id.is_empty() {
        return workflows.to_vec();
    }
    workflows
        .iter()
        .filter(|item| item.id != normalized_id)
        .cloned()
        .collect()
}

/// File extension of the temp script for a language.
pub fn script_extension(language: WorkflowLanguage) -> &'static str {
    match language {
        WorkflowLanguage::Powershell => ".ps1",
        WorkflowLanguage::Cmd => ".bat",
        WorkflowLanguage::Python => ".py",
        WorkflowLanguage::NodeJs => ".js",
        WorkflowLanguage::Shell => ".sh",
        WorkflowLanguage::Custom => ".tmp",
    }
}

/// `covenant-workflow-<timestamp>-<unique><ext>`, written under the OS temp dir.
pub fn temp_script_file_name(
    timestamp_ms: i64,
    unique: &str,
    language: WorkflowLanguage,
) -> String {
    format!(
        "covenant-workflow-{timestamp_ms}-{unique}{}",
        script_extension(language)
    )
}

/// The runtime a workflow language resolves to, before the script path is
/// appended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRuntime {
    pub extension: &'static str,
    pub program: String,
    pub base_args: Vec<String>,
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// `resolveWorkflowRuntime`.
pub fn resolve_workflow_runtime(
    workflow: &Workflow,
    is_windows: bool,
) -> Result<WorkflowRuntime, WorkflowError> {
    let runtime = match workflow.language {
        WorkflowLanguage::Python => WorkflowRuntime {
            extension: ".py",
            program: "python".to_string(),
            base_args: Vec::new(),
        },
        WorkflowLanguage::NodeJs => WorkflowRuntime {
            extension: ".js",
            program: "node".to_string(),
            base_args: Vec::new(),
        },
        WorkflowLanguage::Powershell => WorkflowRuntime {
            extension: ".ps1",
            program: if is_windows { "powershell" } else { "pwsh" }.to_string(),
            base_args: if is_windows {
                owned(&["-ExecutionPolicy", "Bypass", "-File"])
            } else {
                owned(&["-File"])
            },
        },
        WorkflowLanguage::Cmd => {
            if !is_windows {
                return Err(WorkflowError::CmdWindowsOnly);
            }
            WorkflowRuntime {
                extension: ".bat",
                program: "cmd".to_string(),
                base_args: owned(&["/c"]),
            }
        }
        WorkflowLanguage::Shell => WorkflowRuntime {
            extension: ".sh",
            program: if is_windows { "bash" } else { "sh" }.to_string(),
            base_args: Vec::new(),
        },
        WorkflowLanguage::Custom => {
            let command = workflow
                .custom_command
                .as_deref()
                .unwrap_or_default()
                .trim();
            let tokens = parse_launch_arguments(command);
            let Some((program, base_args)) = tokens.split_first() else {
                return Err(WorkflowError::CustomRunCommandRequired);
            };
            WorkflowRuntime {
                extension: ".tmp",
                program: program.clone(),
                base_args: base_args.to_vec(),
            }
        }
    };
    Ok(runtime)
}

/// `build_command`: the program to spawn and the full argv (base args followed
/// by the temp script path).
pub fn build_command(
    workflow: &Workflow,
    script_path: &str,
    is_windows: bool,
) -> Result<(String, Vec<String>), WorkflowError> {
    if workflow.content.trim().is_empty() {
        return Err(WorkflowError::ContentRequired);
    }
    let runtime = resolve_workflow_runtime(workflow, is_windows)?;
    let mut args = runtime.base_args;
    args.push(script_path.to_string());
    Ok((runtime.program, args))
}

/// `parseLaunchArguments`: `"…"`, `'…'` or bare non-space tokens.
pub fn parse_launch_arguments(raw: &str) -> Vec<String> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    static TOKEN: OnceLock<Option<Regex>> = OnceLock::new();
    let pattern = TOKEN.get_or_init(|| Regex::new(r#""([^"]*)"|'([^']*)'|([^\s]+)"#).ok());
    let Some(pattern) = pattern.as_ref() else {
        return Vec::new();
    };

    pattern
        .captures_iter(raw)
        .map(|capture| {
            capture
                .get(1)
                .or_else(|| capture.get(2))
                .or_else(|| capture.get(3))
                .map(|group| group.as_str().to_string())
                .unwrap_or_default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn workflow(language: WorkflowLanguage) -> Workflow {
        Workflow {
            id: "wf-1".into(),
            title: "Build".into(),
            language,
            custom_command: None,
            content: "echo hi".into(),
        }
    }

    #[test]
    fn languages_parse_case_insensitively() {
        assert_eq!(
            WorkflowLanguage::parse(Some(" PowerShell ")),
            Ok(WorkflowLanguage::Powershell)
        );
        assert_eq!(
            WorkflowLanguage::parse(Some("nodejs")),
            Ok(WorkflowLanguage::NodeJs)
        );
        assert_eq!(
            WorkflowLanguage::parse(Some("nope")),
            Err(WorkflowError::InvalidLanguage)
        );
        assert_eq!(
            WorkflowLanguage::parse(None),
            Err(WorkflowError::InvalidLanguage)
        );
        assert_eq!(WorkflowLanguage::NodeJs.as_str(), "nodejs");
    }

    #[test]
    fn validation_messages_match_the_source() {
        let missing_title = save_workflow(
            &[],
            &WorkflowInput {
                title: Some("  ".into()),
                language: Some("python".into()),
                content: Some("print(1)".into()),
                ..Default::default()
            },
            "new",
        );
        assert_eq!(missing_title, Err(WorkflowError::TitleRequired));
        assert_eq!(
            missing_title.unwrap_err().to_string(),
            "Workflow title is required."
        );

        let missing_content = save_workflow(
            &[],
            &WorkflowInput {
                title: Some("Build".into()),
                language: Some("python".into()),
                content: Some("  \n".into()),
                ..Default::default()
            },
            "new",
        );
        assert_eq!(missing_content, Err(WorkflowError::ContentRequired));

        let missing_command = save_workflow(
            &[],
            &WorkflowInput {
                title: Some("Build".into()),
                language: Some("custom".into()),
                content: Some("echo".into()),
                ..Default::default()
            },
            "new",
        );
        assert_eq!(missing_command, Err(WorkflowError::CustomCommandRequired));

        // The language is validated before the title.
        let bad_language = save_workflow(
            &[],
            &WorkflowInput {
                title: Some(String::new()),
                language: Some("brainfuck".into()),
                ..Default::default()
            },
            "new",
        );
        assert_eq!(bad_language, Err(WorkflowError::InvalidLanguage));
    }

    #[test]
    fn saving_updates_or_appends() {
        let existing = vec![workflow(WorkflowLanguage::Python)];
        let updated = save_workflow(
            &existing,
            &WorkflowInput {
                id: Some(" wf-1 ".into()),
                title: Some(" Deploy ".into()),
                language: Some("shell".into()),
                custom_command: Some("ignored".into()),
                content: Some("echo deploy".into()),
            },
            "new",
        )
        .unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].title, "Deploy");
        assert_eq!(updated[0].language, WorkflowLanguage::Shell);
        assert_eq!(updated[0].custom_command, None);
        assert_eq!(updated[0].content, "echo deploy");

        let created = save_workflow(
            &existing,
            &WorkflowInput {
                title: Some("New".into()),
                language: Some("nodejs".into()),
                content: Some("console.log(1)".into()),
                ..Default::default()
            },
            "generated-id",
        )
        .unwrap();
        assert_eq!(created.len(), 2);
        assert_eq!(created[1].id, "generated-id");

        let remembered = save_workflow(
            &existing,
            &WorkflowInput {
                id: Some("kept-id".into()),
                title: Some("Custom".into()),
                language: Some("custom".into()),
                custom_command: Some("python3 -u".into()),
                content: Some("print(1)".into()),
            },
            "ignored",
        )
        .unwrap();
        assert_eq!(remembered[1].id, "kept-id");
        assert_eq!(remembered[1].custom_command.as_deref(), Some("python3 -u"));
    }

    #[test]
    fn deleting_ignores_unknown_ids() {
        let items = vec![workflow(WorkflowLanguage::Python)];
        assert_eq!(delete_workflow(&items, "  ").len(), 1);
        assert_eq!(delete_workflow(&items, "nope").len(), 1);
        assert!(delete_workflow(&items, " wf-1 ").is_empty());
    }

    #[test]
    fn commands_match_the_spawn_arguments() {
        let python = workflow(WorkflowLanguage::Python);
        assert_eq!(
            build_command(&python, "/tmp/a.py", false),
            Ok(("python".to_string(), vec!["/tmp/a.py".to_string()]))
        );
        assert_eq!(script_extension(WorkflowLanguage::Python), ".py");

        let node = workflow(WorkflowLanguage::NodeJs);
        assert_eq!(build_command(&node, "/tmp/a.js", false).unwrap().0, "node");

        let powershell = workflow(WorkflowLanguage::Powershell);
        assert_eq!(
            build_command(&powershell, "C:\\a.ps1", true),
            Ok((
                "powershell".to_string(),
                vec![
                    "-ExecutionPolicy".to_string(),
                    "Bypass".to_string(),
                    "-File".to_string(),
                    "C:\\a.ps1".to_string()
                ]
            ))
        );
        assert_eq!(
            build_command(&powershell, "/tmp/a.ps1", false),
            Ok((
                "pwsh".to_string(),
                vec!["-File".to_string(), "/tmp/a.ps1".to_string()]
            ))
        );

        let shell = workflow(WorkflowLanguage::Shell);
        assert_eq!(build_command(&shell, "/tmp/a.sh", false).unwrap().0, "sh");
        assert_eq!(build_command(&shell, "/tmp/a.sh", true).unwrap().0, "bash");

        let cmd = workflow(WorkflowLanguage::Cmd);
        assert_eq!(
            build_command(&cmd, "/tmp/a.bat", false),
            Err(WorkflowError::CmdWindowsOnly)
        );
        assert_eq!(
            build_command(&cmd, "C:\\a.bat", true),
            Ok((
                "cmd".to_string(),
                vec!["/c".to_string(), "C:\\a.bat".to_string()]
            ))
        );

        let custom = Workflow {
            custom_command: Some("python3 -u".into()),
            ..workflow(WorkflowLanguage::Custom)
        };
        assert_eq!(
            build_command(&custom, "/tmp/x.tmp", false),
            Ok((
                "python3".to_string(),
                vec!["-u".to_string(), "/tmp/x.tmp".to_string()]
            ))
        );

        let empty_custom = Workflow {
            custom_command: Some("   ".into()),
            ..workflow(WorkflowLanguage::Custom)
        };
        assert_eq!(
            build_command(&empty_custom, "/tmp/x.tmp", false),
            Err(WorkflowError::CustomRunCommandRequired)
        );

        let blank_content = Workflow {
            content: "  ".into(),
            ..workflow(WorkflowLanguage::Python)
        };
        assert_eq!(
            build_command(&blank_content, "/tmp/a.py", false),
            Err(WorkflowError::ContentRequired)
        );
    }

    #[test]
    fn launch_arguments_keep_quoted_tokens() {
        assert!(parse_launch_arguments("").is_empty());
        assert!(parse_launch_arguments("   ").is_empty());
        assert_eq!(
            parse_launch_arguments("--flag value extra"),
            vec!["--flag", "value", "extra"]
        );
        assert_eq!(
            parse_launch_arguments("open \"C:\\Program Files\\App\\app.exe\""),
            vec!["open", "C:\\Program Files\\App\\app.exe"]
        );
        assert_eq!(
            parse_launch_arguments("echo 'hello world'"),
            vec!["echo", "hello world"]
        );
        assert_eq!(
            parse_launch_arguments("--name \"John Doe\" --path 'a b'"),
            vec!["--name", "John Doe", "--path", "a b"]
        );
    }

    #[test]
    fn temp_script_names_follow_the_source() {
        assert_eq!(
            temp_script_file_name(1700000000000, "abc", WorkflowLanguage::Powershell),
            "covenant-workflow-1700000000000-abc.ps1"
        );
        assert_eq!(script_extension(WorkflowLanguage::Custom), ".tmp");
    }

    #[test]
    fn payloads_serialize_with_camel_case_keys() {
        let status = serde_json::to_value(WorkflowStatusUpdatePayload {
            id: "wf-1".into(),
            status: WorkflowStatus::Running,
        })
        .unwrap();
        assert_eq!(status, json!({ "id": "wf-1", "status": "running" }));

        let log = serde_json::to_value(WorkflowLogPayload {
            id: "wf-1".into(),
            kind: WorkflowLogType::Error,
            text: "boom".into(),
        })
        .unwrap();
        assert_eq!(
            log,
            json!({ "id": "wf-1", "type": "error", "text": "boom" })
        );

        let workflow = serde_json::to_value(workflow(WorkflowLanguage::Shell)).unwrap();
        assert_eq!(workflow["language"], "shell");
        assert!(workflow.get("customCommand").is_none());
    }
}
