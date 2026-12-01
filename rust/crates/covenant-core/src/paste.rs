//! Clipboard-history domain.
//!
//! Ported from `src/shared/paste/paste.ts` and
//! `src/main/paste/clipboardCapture.ts`. The Electron clipboard reads and the
//! disk index live in the platform/store crates; this module owns the stored
//! shapes, the settings normalizer and the pure capture/hash helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PasteItemType {
    Text,
    Rich,
    Image,
    Link,
    File,
}

impl PasteItemType {
    pub const ALL: [PasteItemType; 5] = [
        PasteItemType::Text,
        PasteItemType::Rich,
        PasteItemType::Image,
        PasteItemType::Link,
        PasteItemType::File,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            PasteItemType::Text => "text",
            PasteItemType::Rich => "rich",
            PasteItemType::Image => "image",
            PasteItemType::Link => "link",
            PasteItemType::File => "file",
        }
    }

    pub fn is_paste_item_type(value: Option<&str>) -> bool {
        matches!(
            value,
            Some("text") | Some("rich") | Some("image") | Some("link") | Some("file")
        )
    }

    /// `normalizePasteItemType`: unknown values degrade to `text`.
    pub fn normalize(value: Option<&str>) -> Self {
        match value {
            Some("rich") => PasteItemType::Rich,
            Some("image") => PasteItemType::Image,
            Some("link") => PasteItemType::Link,
            Some("file") => PasteItemType::File,
            _ => PasteItemType::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PasteBehavior {
    /// Only `copy` exists today; the enum is reserved for a native paste mode.
    #[default]
    Copy,
}

/// `PasteManagerSettings` persisted under `config.pasteManager`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteManagerSettings {
    pub enabled: bool,
    /// Max unpinned items to retain.
    pub max_items: u64,
    /// Max age in days for unpinned items, `None` for unlimited.
    pub max_age_days: Option<u64>,
    pub capture_images: bool,
    pub capture_rich_text: bool,
    pub fetch_link_previews: bool,
    pub ocr_enabled: bool,
    pub paste_behavior: PasteBehavior,
}

impl Default for PasteManagerSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_items: 1000,
            max_age_days: None,
            capture_images: true,
            capture_rich_text: true,
            fetch_link_previews: true,
            ocr_enabled: false,
            paste_behavior: PasteBehavior::Copy,
        }
    }
}

pub const MIN_PASTE_ITEMS: u64 = 10;
pub const MAX_PASTE_ITEMS: u64 = 100_000;
pub const MIN_PASTE_AGE_DAYS: u64 = 1;
pub const MAX_PASTE_AGE_DAYS: u64 = 3650;
/// Text payloads at or below this size are stored inline in the index.
pub const PASTE_INLINE_TEXT_LIMIT: usize = 2048;
/// Preview length target.
pub const PASTE_PREVIEW_LENGTH: usize = 100;
/// Thumbnail width generated for image items (`paste/pasteManager.ts`).
pub const PASTE_THUMBNAIL_WIDTH: u32 = 480;
/// `OCR_PROMPT` from `src/main/paste/ocr.ts`. The network call itself lives in
/// the AI crate; only the prompt contract is part of the domain.
pub const OCR_PROMPT: &str = "Extract all readable text from this image. Return only the extracted text, preserving line breaks, with no commentary. If there is no text, return an empty string.";

/// Mirrors `Number(value)` for the persisted JSON subset, including strings,
/// booleans and `null` (`Number(null) === 0`). Non-numeric → `None`.
fn js_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Some(0.0)
            } else {
                trimmed.parse::<f64>().ok()
            }
        }
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    }
}

fn clamp_number(value: Option<&Value>, fallback: u64, min: u64, max: u64) -> u64 {
    let Some(value) = value else {
        return fallback;
    };
    match js_number(value) {
        Some(number) if number.is_finite() => {
            (number.round() as i64).clamp(min as i64, max as i64) as u64
        }
        _ => fallback,
    }
}

/// `normalizePasteManagerSettings`.
pub fn normalize_paste_manager_settings(raw: Option<&Value>) -> PasteManagerSettings {
    let Some(Value::Object(obj)) = raw else {
        return PasteManagerSettings::default();
    };

    let max_age_days = match obj.get("maxAgeDays") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(value) => js_number(value)
            .filter(|number| number.is_finite())
            .map(|number| {
                // The TS fallback argument is unused when the value is numeric.
                (number.round() as i64).clamp(MIN_PASTE_AGE_DAYS as i64, MAX_PASTE_AGE_DAYS as i64)
                    as u64
            }),
    };

    let boolean = |key: &str, fallback: bool| match obj.get(key) {
        Some(Value::Bool(value)) => *value,
        _ => fallback,
    };

    let defaults = PasteManagerSettings::default();
    PasteManagerSettings {
        enabled: boolean("enabled", defaults.enabled),
        max_items: clamp_number(
            obj.get("maxItems"),
            defaults.max_items,
            MIN_PASTE_ITEMS,
            MAX_PASTE_ITEMS,
        ),
        max_age_days,
        capture_images: boolean("captureImages", defaults.capture_images),
        capture_rich_text: boolean("captureRichText", defaults.capture_rich_text),
        fetch_link_previews: boolean("fetchLinkPreviews", defaults.fetch_link_previews),
        ocr_enabled: boolean("ocrEnabled", defaults.ocr_enabled),
        paste_behavior: PasteBehavior::Copy,
    }
}

/// `truncatePreview`: collapse whitespace, then cut with an ellipsis.
pub fn truncate_preview(text: &str, max_length: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_length {
        return collapsed;
    }
    let keep = max_length.saturating_sub(1);
    let mut out: String = collapsed.chars().take(keep).collect();
    while out.ends_with(char::is_whitespace) {
        out.pop();
    }
    out.push('…');
    out
}

/// `isProbablyUrl`: true only when the whole string is one http(s)/www URL.
pub fn is_probably_url(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    ["http://", "https://", "www."]
        .iter()
        .any(|prefix| lower.starts_with(prefix) && lower.len() > prefix.len())
}

/// `countWords`: whitespace-separated token count, `0` for blank input.
pub fn count_words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// `normalizeUrl`: adds `https://` to bare `www.` hosts, rejects every other
/// scheme and anything the URL parser refuses.
pub fn normalize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let has_scheme = lower
        .find("://")
        .map(|index| {
            index > 0
                && lower[..index]
                    .chars()
                    .next()
                    .map(|ch| ch.is_ascii_alphabetic())
                    .unwrap_or(false)
                && lower[..index]
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'))
        })
        .unwrap_or(false);
    if has_scheme && !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let candidate = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    // WHATWG URL serialization always ends with "/" for an empty path.
    Some(parsed.to_string())
}

/// `isImageFormat`: an `image/*` MIME type or a bare image extension.
pub fn is_image_format(format: &str) -> bool {
    let lower = format.to_lowercase();
    lower.starts_with("image/")
        || matches!(
            lower.as_str(),
            "png" | "bmp" | "tiff" | "tif" | "dib" | "jpeg" | "jpg" | "gif"
        )
}

/// A clipboard item as stored in the index (text payloads may be inline).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteItemMeta {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: PasteItemType,
    pub created_at: i64,
    pub preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_text: Option<String>,
    pub pinned: bool,
    /// Approximate payload size in bytes.
    pub size: u64,
    /// Fast content hash used for consecutive-duplicate detection.
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteItemDetail {
    pub meta: PasteItemMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

/// A raw clipboard snapshot, as produced by the platform layer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawClipboardSnapshot {
    pub formats: Vec<String>,
    pub text: String,
    pub html: String,
    pub file_paths: Vec<String>,
    pub image_buffer: Option<Vec<u8>>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
}

/// A classified clipboard payload (`CapturedClip`).
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedClip {
    pub kind: PasteItemType,
    pub text: Option<String>,
    pub html: Option<String>,
    pub image_buffer: Option<Vec<u8>>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub file_paths: Vec<String>,
    pub link_url: Option<String>,
    pub link_title: Option<String>,
    pub preview: String,
    pub size: u64,
    pub char_count: Option<u64>,
    pub word_count: Option<u64>,
}

impl CapturedClip {
    pub fn new(kind: PasteItemType, preview: impl Into<String>, size: u64) -> Self {
        Self {
            kind,
            text: None,
            html: None,
            image_buffer: None,
            image_width: None,
            image_height: None,
            file_paths: Vec::new(),
            link_url: None,
            link_title: None,
            preview: preview.into(),
            size,
            char_count: None,
            word_count: None,
        }
    }
}

/// `basename` from `clipboardCapture.ts`: split on `/` or `\`, take the tail.
fn basename(file_path: &str) -> &str {
    file_path.rsplit(['/', '\\']).next().unwrap_or(file_path)
}

/// UTF-16 code-unit length, matching JavaScript's `string.length`.
fn js_length(text: &str) -> u64 {
    text.encode_utf16().count() as u64
}

/// `classifyClipboard`: files > image > rich text > link > plain text.
///
/// The two booleans are the `ClassifyOptions` of the TS helper.
pub fn classify_clipboard(
    snapshot: &RawClipboardSnapshot,
    capture_images: bool,
    capture_rich_text: bool,
) -> Option<CapturedClip> {
    let file_paths: Vec<String> = snapshot
        .file_paths
        .iter()
        .filter(|path| !path.trim().is_empty())
        .cloned()
        .collect();

    if !file_paths.is_empty() {
        let text = file_paths.join("\n");
        let first = basename(&file_paths[0]);
        let preview_base = if file_paths.len() == 1 {
            first.to_string()
        } else {
            format!("{} +{}", first, file_paths.len() - 1)
        };
        let mut clip = CapturedClip::new(
            PasteItemType::File,
            truncate_preview(&preview_base, PASTE_PREVIEW_LENGTH),
            text.len() as u64,
        );
        clip.text = Some(text);
        clip.file_paths = file_paths;
        return Some(clip);
    }

    if capture_images {
        if let Some(buffer) = &snapshot.image_buffer {
            if !buffer.is_empty() {
                let dims = match (snapshot.image_width, snapshot.image_height) {
                    (Some(width), Some(height)) if width > 0 && height > 0 => {
                        format!("{width}×{height}")
                    }
                    _ => "Image".to_string(),
                };
                let mut clip = CapturedClip::new(
                    PasteItemType::Image,
                    truncate_preview(&dims, PASTE_PREVIEW_LENGTH),
                    buffer.len() as u64,
                );
                clip.image_buffer = Some(buffer.clone());
                clip.image_width = snapshot.image_width;
                clip.image_height = snapshot.image_height;
                return Some(clip);
            }
        }
    }

    let text = snapshot.text.as_str();
    let html = snapshot.html.as_str();

    if capture_rich_text && !html.trim().is_empty() && !text.trim().is_empty() {
        let mut clip = CapturedClip::new(
            PasteItemType::Rich,
            truncate_preview(text, PASTE_PREVIEW_LENGTH),
            (text.len() + html.len()) as u64,
        );
        clip.text = Some(text.to_string());
        clip.html = Some(html.to_string());
        clip.char_count = Some(js_length(text));
        clip.word_count = Some(count_words(text) as u64);
        return Some(clip);
    }

    if !text.trim().is_empty() {
        if is_probably_url(text) {
            let url = normalize_url(text).unwrap_or_else(|| text.trim().to_string());
            let mut clip = CapturedClip::new(
                PasteItemType::Link,
                truncate_preview(&url, PASTE_PREVIEW_LENGTH),
                url.len() as u64,
            );
            clip.text = Some(url.clone());
            clip.link_url = Some(url);
            return Some(clip);
        }

        let mut clip = CapturedClip::new(
            PasteItemType::Text,
            truncate_preview(text, PASTE_PREVIEW_LENGTH),
            text.len() as u64,
        );
        clip.text = Some(text.to_string());
        clip.char_count = Some(js_length(text));
        clip.word_count = Some(count_words(text) as u64);
        return Some(clip);
    }

    None
}

/// Minimal SHA-1, byte-compatible with Node's `createHash('sha1')` used by
/// `hashClip`. The workspace only ships `sha2`, and a full crypto dependency
/// would not be justified for a duplicate-detection fingerprint.
fn sha1_hex(parts: &[&[u8]]) -> String {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];

    let mut message: Vec<u8> = Vec::new();
    for part in parts {
        message.extend_from_slice(part);
    }
    let bit_len = (message.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    h.iter().map(|word| format!("{word:08x}")).collect()
}

/// `hashClip`: stable hash of a captured clip, so a "copy again" action can
/// suppress the watcher from re-capturing our own clipboard write.
pub fn hash_clip(clip: &CapturedClip) -> String {
    // `None` and `Some("")` hash identically, exactly like the TS `if` guards.
    let text = clip.text.as_deref().unwrap_or("");
    let html = clip.html.as_deref().unwrap_or("");
    let file_paths = clip.file_paths.join("\n");
    let mut parts: Vec<&[u8]> = vec![
        clip.kind.as_str().as_bytes(),
        b"\0",
        text.as_bytes(),
        b"\0",
        html.as_bytes(),
        b"\0",
        file_paths.as_bytes(),
        b"\0",
    ];
    if let Some(image) = &clip.image_buffer {
        parts.push(image);
    }
    sha1_hex(&parts)
}

/// `fingerprintText`: cheap change detector that avoids hashing large strings.
pub fn fingerprint_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 256 {
        return text.to_string();
    }
    let head: String = chars[..128].iter().collect();
    let tail: String = chars[chars.len() - 128..].iter().collect();
    format!("{}:{head}:{tail}", chars.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_match_the_source() {
        let settings = PasteManagerSettings::default();
        assert!(settings.enabled);
        assert_eq!(settings.max_items, 1000);
        assert_eq!(settings.max_age_days, None);
        assert!(settings.capture_images);
        assert!(settings.capture_rich_text);
        assert!(settings.fetch_link_previews);
        assert!(!settings.ocr_enabled);
        assert_eq!(settings.paste_behavior, PasteBehavior::Copy);
    }

    #[test]
    fn settings_normalization_clamps_and_coerces() {
        let raw = json!({
            "enabled": false,
            "maxItems": "5000",
            "maxAgeDays": 12.6,
            "captureImages": false,
            "captureRichText": "yes",
            "fetchLinkPreviews": true,
            "ocrEnabled": true,
            "pasteBehavior": "paste"
        });
        let settings = normalize_paste_manager_settings(Some(&raw));
        assert!(!settings.enabled);
        assert_eq!(settings.max_items, 5000);
        assert_eq!(settings.max_age_days, Some(13));
        assert!(!settings.capture_images);
        assert!(settings.capture_rich_text);
        assert!(settings.ocr_enabled);
        assert_eq!(settings.paste_behavior, PasteBehavior::Copy);

        let clamped =
            normalize_paste_manager_settings(Some(&json!({"maxItems": 1, "maxAgeDays": 99999})));
        assert_eq!(clamped.max_items, MIN_PASTE_ITEMS);
        assert_eq!(clamped.max_age_days, Some(MAX_PASTE_AGE_DAYS));

        let invalid = normalize_paste_manager_settings(Some(
            &json!({"maxItems": "lots", "maxAgeDays": "lots"}),
        ));
        assert_eq!(invalid.max_items, 1000);
        assert_eq!(invalid.max_age_days, None);

        let unlimited = normalize_paste_manager_settings(Some(&json!({"maxAgeDays": ""})));
        assert_eq!(unlimited.max_age_days, None);
        let week = normalize_paste_manager_settings(Some(&json!({"maxAgeDays": 7})));
        assert_eq!(week.max_age_days, Some(7));
        assert_eq!(
            normalize_paste_manager_settings(None),
            PasteManagerSettings::default()
        );
    }

    #[test]
    fn item_type_helpers() {
        assert!(PasteItemType::is_paste_item_type(Some("image")));
        assert!(!PasteItemType::is_paste_item_type(Some("bogus")));
        assert_eq!(PasteItemType::normalize(Some("rich")), PasteItemType::Rich);
        assert_eq!(PasteItemType::normalize(Some("bogus")), PasteItemType::Text);
        assert_eq!(PasteItemType::normalize(None), PasteItemType::Text);
    }

    #[test]
    fn previews_collapse_and_truncate() {
        assert_eq!(truncate_preview("  hello\n  world  ", 100), "hello world");
        assert_eq!(truncate_preview("abcdefghij", 5), "abcd…");
        assert_eq!(truncate_preview("a b c", 3), "a…");
        assert_eq!(
            truncate_preview("  hello\n world ", PASTE_PREVIEW_LENGTH),
            "hello world"
        );
        let long = truncate_preview(&"a".repeat(200), 20);
        assert!(long.chars().count() <= 20);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn url_detection_requires_a_single_url() {
        assert!(is_probably_url("https://example.com/a"));
        assert!(is_probably_url("www.example.com/path"));
        assert!(!is_probably_url("see https://example.com"));
        assert!(!is_probably_url("https://a.com https://b.com"));
        assert!(!is_probably_url("hello"));
        assert!(!is_probably_url("https://"));
        assert!(!is_probably_url("   "));
    }

    #[test]
    fn url_normalization() {
        assert_eq!(
            normalize_url("www.example.com"),
            Some("https://www.example.com/".into())
        );
        assert_eq!(
            normalize_url("https://example.com/a?b=1"),
            Some("https://example.com/a?b=1".into())
        );
        assert_eq!(
            normalize_url("https://example.com/x"),
            Some("https://example.com/x".into())
        );
        assert_eq!(normalize_url("ftp://example.com"), None);
        assert_eq!(normalize_url(""), None);
        assert_eq!(normalize_url("not a url"), None);
    }

    #[test]
    fn word_counting() {
        assert_eq!(count_words(""), 0);
        assert_eq!(count_words("  "), 0);
        assert_eq!(count_words("hello   world\nagain"), 3);
    }

    #[test]
    fn image_format_detection() {
        assert!(is_image_format("image/png"));
        assert!(is_image_format("PNG"));
        assert!(is_image_format("jpg"));
        assert!(!is_image_format("text/plain"));
        assert!(!is_image_format(""));
    }

    #[test]
    fn clipboard_classification_precedence() {
        let empty = RawClipboardSnapshot::default();
        assert!(classify_clipboard(&empty, true, true).is_none());

        let files = RawClipboardSnapshot {
            file_paths: vec!["C:/a/report.pdf".into()],
            text: "ignored".into(),
            image_buffer: Some(vec![1, 2, 3]),
            image_width: Some(4),
            image_height: Some(4),
            ..Default::default()
        };
        let clip = classify_clipboard(&files, true, true).unwrap();
        assert_eq!(clip.kind, PasteItemType::File);
        assert_eq!(clip.preview, "report.pdf");
        assert_eq!(clip.file_paths, vec!["C:/a/report.pdf".to_string()]);
        assert_eq!(clip.text.as_deref(), Some("C:/a/report.pdf"));

        let many = RawClipboardSnapshot {
            file_paths: vec!["/tmp/a.png".into(), "/tmp/b.txt".into()],
            ..Default::default()
        };
        assert_eq!(
            classify_clipboard(&many, true, true).unwrap().preview,
            "a.png +1"
        );

        let image = RawClipboardSnapshot {
            image_buffer: Some(vec![1, 2, 3, 4]),
            image_width: Some(100),
            image_height: Some(50),
            ..Default::default()
        };
        let clip = classify_clipboard(&image, true, true).unwrap();
        assert_eq!(clip.kind, PasteItemType::Image);
        assert_eq!(clip.size, 4);
        assert_eq!(clip.preview, "100×50");

        // Images are ignored when capture is disabled and there is no text.
        assert!(classify_clipboard(&image, false, true).is_none());

        let rich = RawClipboardSnapshot {
            text: "Hello world".into(),
            html: "<b>Hello</b> world".into(),
            ..Default::default()
        };
        let clip = classify_clipboard(&rich, true, true).unwrap();
        assert_eq!(clip.kind, PasteItemType::Rich);
        assert_eq!(clip.html.as_deref(), Some("<b>Hello</b> world"));
        assert_eq!(clip.word_count, Some(2));
        assert_eq!(
            classify_clipboard(&rich, true, false).unwrap().kind,
            PasteItemType::Text
        );

        let link = RawClipboardSnapshot {
            text: "https://example.com/a".into(),
            ..Default::default()
        };
        let clip = classify_clipboard(&link, true, true).unwrap();
        assert_eq!(clip.kind, PasteItemType::Link);
        assert_eq!(clip.link_url.as_deref(), Some("https://example.com/a"));

        let plain = RawClipboardSnapshot {
            text: "just some notes".into(),
            ..Default::default()
        };
        let clip = classify_clipboard(&plain, true, true).unwrap();
        assert_eq!(clip.kind, PasteItemType::Text);
        assert_eq!(clip.char_count, Some(15));
    }

    #[test]
    fn sha1_matches_the_reference_vectors() {
        assert_eq!(sha1_hex(&[]), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            sha1_hex(&[b"abc"]),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha1_hex(&[b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"]),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn clip_hashes_are_deterministic_and_content_sensitive() {
        let mut a = CapturedClip::new(PasteItemType::Text, "a", 5);
        a.text = Some("hello".into());
        let clip_b = a.clone();
        assert_eq!(hash_clip(&a), hash_clip(&clip_b));
        assert_eq!(hash_clip(&a).len(), 40);

        let mut other = a.clone();
        other.text = Some("world".into());
        assert_ne!(hash_clip(&a), hash_clip(&other));

        let mut left = CapturedClip::new(PasteItemType::Image, "i", 2);
        left.image_buffer = Some(vec![1, 2]);
        let mut right = CapturedClip::new(PasteItemType::Image, "i", 2);
        right.image_buffer = Some(vec![2, 1]);
        assert_ne!(hash_clip(&left), hash_clip(&right));
    }

    #[test]
    fn fingerprints_short_and_long_text() {
        assert_eq!(fingerprint_text("hi"), "hi");
        let long = "a".repeat(1000);
        let fingerprint = fingerprint_text(&long);
        assert!(fingerprint.starts_with("1000:"));
        assert_eq!(fingerprint.len(), "1000:".len() + 128 + 1 + 128);
    }
}
