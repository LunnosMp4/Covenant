//! Chat image attachments, ported from the renderer's paste handler in
//! `src/renderer/src/App.tsx`, `src/renderer/src/app/constants.ts` and
//! `ChatMessageImage` in `src/shared/chat/chat.ts`.
//!
//! The renderer turns a pasted `File` into a data URL with `FileReader`; the
//! main process must assume the payload is hostile. This module owns the policy
//! (which types, how large, how many) and the pure conversions between the
//! three shapes the attachment travels in: a raw base64 string, a `data:` URL,
//! and the `{ type: "input_image", image_url }` content part.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

use crate::chat::ChatMessageImage;

/// `SUPPORTED_IMAGE_TYPES` — what the paste handler accepts.
pub const SUPPORTED_IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
/// `MAX_ATTACHED_IMAGES` — attachment cap per message.
pub const MAX_ATTACHED_IMAGES: usize = 10;
/// Largest single image accepted (OpenAI's per-image request limit is 20 MB).
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// Name used when the clipboard exposes no file name.
pub const DEFAULT_IMAGE_FILE_NAME: &str = "Pasted image";
/// Mime assumed when neither the payload nor the field says otherwise.
pub const DEFAULT_IMAGE_MIME: &str = "image/png";
/// Prefix used by every attachment data URL.
pub const DATA_URL_PREFIX: &str = "data:";

/// Why an attachment was rejected. Messages are user-visible.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ImageError {
    #[error("Unsupported image type: {0}. Use PNG, JPEG, WebP or GIF.")]
    UnsupportedMime(String),
    #[error("This image is empty.")]
    Empty,
    #[error("This image is not valid base64.")]
    InvalidBase64,
    #[error("This image is {actual_mb:.1} MB. Attach one under {max_mb} MB.")]
    TooLarge { actual_mb: f64, max_mb: usize },
    #[error("You can attach up to {MAX_ATTACHED_IMAGES} images per message.")]
    TooManyImages,
}

/// `item.type.toLowerCase().trim()`, with any `; charset=…` parameter dropped.
pub fn normalize_mime(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.split(';').next().unwrap_or(trimmed).trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_ascii_lowercase())
    }
}

/// Whether a mime type is one the paste handler accepts.
pub fn is_supported_image_mime(mime: &str) -> bool {
    match normalize_mime(mime) {
        Some(normalized) => SUPPORTED_IMAGE_TYPES.contains(&normalized.as_str()),
        None => false,
    }
}

/// File extension for a supported mime type.
pub fn extension_for_mime(mime: &str) -> Option<&'static str> {
    match normalize_mime(mime)?.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// `data:<mime>;base64,<payload>`.
pub fn build_data_url(mime: &str, payload: &str) -> String {
    let mime = normalize_mime(mime).unwrap_or_else(|| DEFAULT_IMAGE_MIME.to_string());
    format!("{DATA_URL_PREFIX}{mime};base64,{payload}")
}

/// Splits a `data:` URL into `(mime, payload)`; `None` for anything else.
pub fn split_data_url(value: &str) -> Option<(String, &str)> {
    let trimmed = value.trim();
    let rest = trimmed.strip_prefix(DATA_URL_PREFIX)?;
    let (meta, payload) = rest.split_once(',')?;
    let (mime, encoding) = match meta.split_once(';') {
        Some((mime, encoding)) => (mime, Some(encoding)),
        None => (meta, None),
    };
    if let Some(encoding) = encoding {
        if !encoding.trim().eq_ignore_ascii_case("base64") {
            return None;
        }
    }
    let mime = normalize_mime(mime)?;
    Some((mime, payload))
}

/// The base64 payload of a value that may or may not be a data URL.
pub fn base64_payload(value: &str) -> &str {
    match split_data_url(value) {
        Some((_, payload)) => payload,
        None => value.trim(),
    }
}

/// Mime carried by the payload itself, when it is a data URL.
pub fn mime_of(value: &str) -> Option<String> {
    split_data_url(value).map(|(mime, _)| mime)
}

/// Decoded byte length of a base64 payload, without allocating.
///
/// Accepts standard base64 with 0–2 trailing `=` characters. Returns `None`
/// when the payload is empty, mis-padded, or contains a character outside the
/// alphabet — the three cases where `atob`/`Buffer.from` would produce garbage
/// or throw.
pub fn decoded_length(payload: &str) -> Option<usize> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return None;
    }
    let padding = trimmed
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count();
    if padding > 2 {
        return None;
    }
    let data = &trimmed[..trimmed.len() - padding];
    if data.is_empty() {
        return None;
    }
    let remainder = data.len() % 4;
    let tail = match remainder {
        0 => 0,
        2 => 1,
        3 => 2,
        _ => return None,
    };
    if !data.bytes().all(is_base64_alphabet) {
        return None;
    }
    Some((data.len() / 4) * 3 + tail)
}

fn is_base64_alphabet(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/'
}

/// Decodes the payload for callers that need the bytes (thumbnails, OCR).
pub fn decode_image(payload: &str) -> Result<Vec<u8>, ImageError> {
    let data = base64_payload(payload);
    if data.is_empty() {
        return Err(ImageError::Empty);
    }
    STANDARD.decode(data).map_err(|_| ImageError::InvalidBase64)
}

/// Best-effort file name for an attachment that had none.
pub fn default_file_name(mime: &str, index: usize) -> String {
    match extension_for_mime(mime) {
        Some(extension) => format!("image-{}.{extension}", index + 1),
        None => DEFAULT_IMAGE_FILE_NAME.to_string(),
    }
}

/// Validates one attachment against the supported types and the size cap.
pub fn validate_image(image: &ChatMessageImage) -> Result<(), ImageError> {
    validate_image_with_limit(image, MAX_IMAGE_BYTES)
}

/// [`validate_image`] with an explicit byte budget (tests, or a stricter caller).
pub fn validate_image_with_limit(
    image: &ChatMessageImage,
    max_bytes: usize,
) -> Result<(), ImageError> {
    if !is_supported_image_mime(&image.mime_type) {
        return Err(ImageError::UnsupportedMime(
            image.mime_type.trim().to_string(),
        ));
    }
    let payload = base64_payload(&image.base64);
    let Some(length) = decoded_length(payload) else {
        return Err(if payload.trim().is_empty() {
            ImageError::Empty
        } else {
            ImageError::InvalidBase64
        });
    };
    if length > max_bytes {
        return Err(ImageError::TooLarge {
            actual_mb: length as f64 / (1024.0 * 1024.0),
            max_mb: max_bytes / (1024 * 1024),
        });
    }
    Ok(())
}

/// Builds `{ type: "input_image", image_url }` for a Responses API content array.
pub fn to_input_image_part(image: &ChatMessageImage) -> Value {
    json!({
        "type": "input_image",
        "image_url": ensure_data_url(image),
    })
}

/// The `image_url` value: the attachment's data URL, rebuilt when the stored
/// payload is bare base64 (older conversations persisted it that way).
pub fn ensure_data_url(image: &ChatMessageImage) -> String {
    let mime = normalize_mime(&image.mime_type).unwrap_or_else(|| DEFAULT_IMAGE_MIME.to_string());
    if split_data_url(&image.base64).is_some() {
        image.base64.trim().to_string()
    } else {
        build_data_url(&mime, base64_payload(&image.base64))
    }
}

/// Normalizes one untrusted renderer payload (`{ base64, fileName, mimeType }`).
///
/// Returns `None` for junk: a non-object, a missing/blank payload, or an
/// unsupported type. Size is *not* enforced here — callers report the size
/// error separately so the UI can show a useful message.
pub fn normalize_image_attachment(raw: &Value) -> Option<ChatMessageImage> {
    let obj = raw.as_object()?;
    let base64 = obj.get("base64").and_then(Value::as_str)?.trim();
    if base64.is_empty() {
        return None;
    }
    let declared = obj
        .get("mimeType")
        .or_else(|| obj.get("mime_type"))
        .and_then(Value::as_str);
    let mime = match declared.and_then(normalize_mime) {
        Some(mime) => mime,
        None => mime_of(base64).unwrap_or_else(|| DEFAULT_IMAGE_MIME.to_string()),
    };
    if !is_supported_image_mime(&mime) {
        return None;
    }
    let file_name = obj
        .get("fileName")
        .or_else(|| obj.get("file_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_IMAGE_FILE_NAME)
        .to_string();
    Some(ChatMessageImage {
        base64: if split_data_url(base64).is_some() {
            base64.to_string()
        } else {
            build_data_url(&mime, base64)
        },
        file_name,
        mime_type: mime,
    })
}

/// Normalizes a renderer array, dropping junk and capping at
/// [`MAX_ATTACHED_IMAGES`] — the same silent truncation the renderer applies.
pub fn normalize_image_attachments(raw: Option<&Value>) -> Vec<ChatMessageImage> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(normalize_image_attachment)
        .take(MAX_ATTACHED_IMAGES)
        .collect()
}

/// Whether another image may be attached (`attachedImages.length < MAX`).
pub fn can_attach_more(attached: usize) -> bool {
    attached < MAX_ATTACHED_IMAGES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(mime: &str, base64: &str) -> ChatMessageImage {
        ChatMessageImage {
            base64: base64.to_string(),
            file_name: "shot.png".to_string(),
            mime_type: mime.to_string(),
        }
    }

    #[test]
    fn mime_normalization_matches_the_supported_set() {
        assert_eq!(
            normalize_mime(" Image/PNG ; charset=utf-8 "),
            Some("image/png".into())
        );
        assert_eq!(normalize_mime("   "), None);
        assert!(is_supported_image_mime("image/jpeg"));
        assert!(is_supported_image_mime("IMAGE/WEBP"));
        assert!(!is_supported_image_mime("image/svg+xml"));
        assert!(!is_supported_image_mime("text/plain"));
        assert!(!is_supported_image_mime(""));
        assert_eq!(extension_for_mime("image/jpeg"), Some("jpg"));
        assert_eq!(extension_for_mime("image/tiff"), None);
    }

    #[test]
    fn data_urls_round_trip() {
        assert_eq!(
            build_data_url("image/png", "AAAA"),
            "data:image/png;base64,AAAA"
        );
        let (mime, payload) = split_data_url("data:image/jpeg;base64,QUJD").unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(payload, "QUJD");
        assert_eq!(
            split_data_url("data:image/png,QUJD").map(|(mime, _)| mime),
            Some("image/png".to_string())
        );
        assert!(split_data_url("data:image/png;utf8,QUJD").is_none());
        assert!(split_data_url("https://x.test/a.png").is_none());
        assert_eq!(base64_payload("AAAA"), "AAAA");
        assert_eq!(base64_payload(" data:image/png;base64,AAAA "), "AAAA");
        assert_eq!(
            mime_of("data:image/gif;base64,AAAA").as_deref(),
            Some("image/gif")
        );
    }

    #[test]
    fn decoded_length_matches_the_base64_rules() {
        // "hello" -> aGVsbG8=
        assert_eq!(decoded_length("aGVsbG8="), Some(5));
        assert_eq!(decoded_length("AAAA"), Some(3));
        assert_eq!(decoded_length("AAA="), Some(2));
        assert_eq!(decoded_length("AA=="), Some(1));
        assert_eq!(decoded_length("AAAAAA"), Some(4));
        assert_eq!(decoded_length(""), None);
        assert_eq!(decoded_length("   "), None);
        assert_eq!(decoded_length("A"), None);
        assert_eq!(decoded_length("AAAAA"), None);
        assert_eq!(decoded_length("A==="), None);
        assert_eq!(decoded_length("AA*A"), None);
        assert_eq!(decoded_length("AA\nAA"), None);
        assert_eq!(decode_image("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_image("  ").unwrap_err(), ImageError::Empty);
        assert_eq!(decode_image("***").unwrap_err(), ImageError::InvalidBase64);
    }

    #[test]
    fn validation_rejects_types_and_oversized_payloads() {
        assert_eq!(validate_image(&image("image/png", "AAAA")), Ok(()));
        assert!(matches!(
            validate_image(&image("image/svg+xml", "AAAA")),
            Err(ImageError::UnsupportedMime(_))
        ));
        assert_eq!(
            validate_image(&image("image/png", "   ")),
            Err(ImageError::Empty)
        );
        assert_eq!(
            validate_image(&image("image/png", "not base64!!")),
            Err(ImageError::InvalidBase64)
        );
        // 4 base64 characters decode to 3 bytes; the budget is 2.
        assert!(matches!(
            validate_image_with_limit(&image("image/png", "AAAA"), 2),
            Err(ImageError::TooLarge { max_mb: 0, .. })
        ));
        assert_eq!(
            validate_image_with_limit(&image("image/png", "AAAA"), 3),
            Ok(())
        );
    }

    #[test]
    fn oversized_images_report_megabytes() {
        // 4 characters -> 3 bytes; use a 1 MiB budget and a ~4 MiB payload.
        let payload = "A".repeat(4 * 1024 * 1024);
        let error =
            validate_image_with_limit(&image("image/png", &payload), 1024 * 1024).unwrap_err();
        match error {
            ImageError::TooLarge { actual_mb, max_mb } => {
                assert!(actual_mb >= 2.9, "{actual_mb}");
                assert_eq!(max_mb, 1);
            }
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(
            ImageError::TooManyImages.to_string(),
            "You can attach up to 10 images per message."
        );
    }

    #[test]
    fn attachments_normalize_from_untrusted_json() {
        let normalized = normalize_image_attachment(&json!({
            "base64": "QUJD",
            "fileName": "  chart.png  ",
            "mimeType": "image/PNG"
        }))
        .unwrap();
        assert_eq!(normalized.base64, "data:image/png;base64,QUJD");
        assert_eq!(normalized.file_name, "chart.png");
        assert_eq!(normalized.mime_type, "image/png");
        assert_eq!(
            to_input_image_part(&normalized),
            json!({"type": "input_image", "image_url": "data:image/png;base64,QUJD"})
        );

        // Mime inferred from a data URL, name defaulted.
        let inferred = normalize_image_attachment(&json!({
            "base64": "data:image/gif;base64,QUJD"
        }))
        .unwrap();
        assert_eq!(inferred.mime_type, "image/gif");
        assert_eq!(inferred.file_name, DEFAULT_IMAGE_FILE_NAME);
        assert_eq!(inferred.base64, "data:image/gif;base64,QUJD");

        assert!(normalize_image_attachment(&json!({"base64": "  "})).is_none());
        assert!(normalize_image_attachment(
            &json!({"base64": "QUJD", "mimeType": "image/svg+xml"})
        )
        .is_none());
        assert!(normalize_image_attachment(&json!("QUJD")).is_none());

        let list = normalize_image_attachments(Some(&json!([
            {"base64": "QUJD", "mimeType": "image/png"},
            {"base64": "", "mimeType": "image/png"},
            7
        ])));
        assert_eq!(list.len(), 1);
        assert_eq!(normalize_image_attachments(None).len(), 0);
        assert_eq!(normalize_image_attachments(Some(&json!("nope"))).len(), 0);
    }

    #[test]
    fn attachment_cap_and_file_names() {
        assert!(can_attach_more(9));
        assert!(!can_attach_more(10));
        let many: Vec<Value> = (0..20)
            .map(|_| json!({"base64": "QUJD", "mimeType": "image/png"}))
            .collect();
        assert_eq!(normalize_image_attachments(Some(&json!(many))).len(), 10);
        assert_eq!(default_file_name("image/webp", 2), "image-3.webp");
        assert_eq!(default_file_name("image/tiff", 0), DEFAULT_IMAGE_FILE_NAME);
        let legacy = image("image/png", "QUJD");
        assert_eq!(ensure_data_url(&legacy), "data:image/png;base64,QUJD");
        let already = image("image/png", "data:image/png;base64,QUJD");
        assert_eq!(ensure_data_url(&already), "data:image/png;base64,QUJD");
    }
}
