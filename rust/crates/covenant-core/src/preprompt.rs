//! Preprompts and global instructions.
//!
//! Ported from `src/shared/domain/preprompt.ts` and
//! `src/main/features/preprompts.ts`. Preprompts are selectable system prompts
//! / `@mentions`; global instructions are appended to every chat and recap
//! instruction. Persistence lives in the store crate.

use serde::{Deserialize, Serialize};

/// Exact user-visible error raised by `savePreprompt`.
pub const PREPROMPT_FIELDS_REQUIRED: &str = "Preprompt title and content are required.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preprompt {
    pub id: String,
    pub title: String,
    pub content: String,
}

/// Untrusted renderer payload for `save-preprompt`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepromptInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrepromptError {
    #[error("Preprompt title and content are required.")]
    FieldsRequired,
}

/// Trims both fields and rejects empty ones.
pub fn normalize_preprompt_input(
    input: &PrepromptInput,
) -> Result<(String, String), PrepromptError> {
    let title = input
        .title
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();
    let content = input
        .content
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();
    if title.is_empty() || content.is_empty() {
        return Err(PrepromptError::FieldsRequired);
    }
    Ok((title, content))
}

/// `savePreprompt`: updates the preprompt with the same id, otherwise appends a
/// new one. A non-empty unknown id is a no-op, like the TS helper.
pub fn save_preprompt(
    preprompts: &[Preprompt],
    input: &PrepromptInput,
    new_id: impl Into<String>,
) -> Result<Vec<Preprompt>, PrepromptError> {
    let (title, content) = normalize_preprompt_input(input)?;
    let existing_id = input.id.as_deref().unwrap_or_default().trim();

    if !existing_id.is_empty() {
        return Ok(preprompts
            .iter()
            .map(|item| {
                if item.id == existing_id {
                    Preprompt {
                        id: item.id.clone(),
                        title: title.clone(),
                        content: content.clone(),
                    }
                } else {
                    item.clone()
                }
            })
            .collect());
    }

    let mut next = preprompts.to_vec();
    next.push(Preprompt {
        id: new_id.into(),
        title,
        content,
    });
    Ok(next)
}

/// `deletePreprompt`: unknown or blank ids are a no-op.
pub fn delete_preprompt(preprompts: &[Preprompt], id: &str) -> Vec<Preprompt> {
    let normalized_id = id.trim();
    if normalized_id.is_empty() {
        return preprompts.to_vec();
    }
    preprompts
        .iter()
        .filter(|item| item.id != normalized_id)
        .cloned()
        .collect()
}

/// `getGlobalInstructions` / `saveGlobalInstructions`: always a trimmed string.
pub fn normalize_global_instructions(value: &str) -> String {
    value.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn preprompt(id: &str, title: &str, content: &str) -> Preprompt {
        Preprompt {
            id: id.into(),
            title: title.into(),
            content: content.into(),
        }
    }

    #[test]
    fn titles_and_content_are_trimmed() {
        let (title, content) = normalize_preprompt_input(&PrepromptInput {
            title: Some("  Review  ".into()),
            content: Some("\n Be strict. \n".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(title, "Review");
        assert_eq!(content, "Be strict.");
    }

    #[test]
    fn empty_fields_are_rejected() {
        let empty_title = normalize_preprompt_input(&PrepromptInput {
            title: Some("   ".into()),
            content: Some("body".into()),
            ..Default::default()
        });
        assert_eq!(empty_title, Err(PrepromptError::FieldsRequired));
        assert_eq!(
            empty_title.unwrap_err().to_string(),
            "Preprompt title and content are required."
        );

        let missing = normalize_preprompt_input(&PrepromptInput::default());
        assert_eq!(missing, Err(PrepromptError::FieldsRequired));
    }

    #[test]
    fn saving_updates_in_place() {
        let existing = vec![
            preprompt("a", "First", "one"),
            preprompt("b", "Second", "two"),
        ];
        let updated = save_preprompt(
            &existing,
            &PrepromptInput {
                id: Some(" b ".into()),
                title: Some(" Updated ".into()),
                content: Some(" changed ".into()),
            },
            "new-id",
        )
        .unwrap();
        assert_eq!(updated.len(), 2);
        assert_eq!(updated[1], preprompt("b", "Updated", "changed"));

        // An unknown id is a no-op: no append, no creation.
        let untouched = save_preprompt(
            &existing,
            &PrepromptInput {
                id: Some("ghost".into()),
                title: Some("X".into()),
                content: Some("Y".into()),
            },
            "new-id",
        )
        .unwrap();
        assert_eq!(untouched, existing);
    }

    #[test]
    fn saving_appends_with_the_injected_id() {
        let existing = vec![preprompt("a", "First", "one")];
        let created = save_preprompt(
            &existing,
            &PrepromptInput {
                title: Some("Second".into()),
                content: Some("two".into()),
                ..Default::default()
            },
            "uuid-2",
        )
        .unwrap();
        assert_eq!(created.len(), 2);
        assert_eq!(created[1].id, "uuid-2");
        assert_eq!(created[1].title, "Second");
    }

    #[test]
    fn deleting_ignores_unknown_ids() {
        let existing = vec![preprompt("a", "First", "one")];
        assert_eq!(delete_preprompt(&existing, "").len(), 1);
        assert_eq!(delete_preprompt(&existing, "zzz").len(), 1);
        assert!(delete_preprompt(&existing, " a ").is_empty());
    }

    #[test]
    fn global_instructions_are_trimmed() {
        assert_eq!(normalize_global_instructions("  be nice  "), "be nice");
        assert_eq!(normalize_global_instructions(" \n\t "), "");
    }

    #[test]
    fn preprompts_serialize_as_plain_objects() {
        let value = serde_json::to_value(preprompt("a", "First", "one")).unwrap();
        assert_eq!(
            value,
            json!({ "id": "a", "title": "First", "content": "one" })
        );
        let parsed: Preprompt =
            serde_json::from_value(json!({ "id": "a", "title": "First", "content": "one" }))
                .unwrap();
        assert_eq!(parsed, preprompt("a", "First", "one"));
    }
}
