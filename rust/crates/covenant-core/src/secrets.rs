//! Secret-storage contract, ported from `src/main/code/codeCredentials.ts`,
//! `src/main/code/ssh/sshCredentials.ts` and `src/main/ai/search/credentials.ts`.
//!
//! The Electron app leans on `safeStorage` (the OS keychain). The native port
//! keeps the same *behaviour* — availability probe, in-memory cache, transient
//! failures never cached as "missing", deletion clears the cache — but the
//! cipher itself lives behind [`SecretStore`], which the platform crate
//! implements (`aes-256-gcm` with a `0600` key file, per
//! `docs/rust-port/06-architecture.md` §4).
//!
//! Everything in this module is pure: key naming, the on-disk envelope codec,
//! the cache policy and redaction. No filesystem, no keychain, no clock.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Characters kept at each end by [`redact_secret`].
pub const REDACT_KEEP: usize = 4;

/// Nonce length of both AES-GCM and ChaCha20-Poly1305 (96-bit).
pub const SECRET_NONCE_LENGTH: usize = 12;
/// Raw key length for AES-256-GCM.
pub const SECRET_KEY_LENGTH: usize = 32;
/// Magic prefix of the encrypted-file envelope written by the platform crate.
pub const SECRET_ENVELOPE_MAGIC: [u8; 4] = *b"CVS1";

/// Why a secret could not be read, written or deleted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    /// `safeStorage.isEncryptionAvailable()` returned false.
    #[error("Secure credential storage is not available on this system")]
    StorageUnavailable,
    /// The value was blank (`saveSearchSecret` / `saveGoApiKey` reject that).
    #[error("{label} is required")]
    Empty {
        /// User-visible name of the credential, e.g. `OpenAI API key`.
        label: String,
    },
    /// Everything else (I/O, decrypt failure). Messages are already user-facing.
    #[error("{0}")]
    Failed(String),
}

impl SecretError {
    /// `new Error('Search credential is required')` and friends.
    pub fn empty(label: impl Into<String>) -> Self {
        SecretError::Empty {
            label: label.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        SecretError::Failed(message.into())
    }
}

/// Which credential file a secret belongs to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SecretKey {
    /// `userData/code/auth.enc` — the OpenCode Go API key.
    OpenCodeApiKey,
    /// `userData/code/ssh.enc` — the `{connectionId: {password?, passphrase?}}` map.
    SshCredentials,
    /// `userData/ai/search-<provider>.enc` — SearXNG / Tavily / Exa secrets.
    SearchSecret(String),
}

impl SecretKey {
    /// Stable cache key (never the plaintext).
    pub fn cache_key(&self) -> String {
        match self {
            SecretKey::OpenCodeApiKey => "code:auth".to_string(),
            SecretKey::SshCredentials => "code:ssh".to_string(),
            SecretKey::SearchSecret(provider) => format!("search:{}", sanitize_id(provider)),
        }
    }

    /// File name inside the owning directory (`auth.enc`, `search-searxng.enc`).
    pub fn file_name(&self) -> String {
        match self {
            SecretKey::OpenCodeApiKey => "auth.enc".to_string(),
            SecretKey::SshCredentials => "ssh.enc".to_string(),
            SecretKey::SearchSecret(provider) => {
                format!("search-{}.enc", sanitize_id(provider))
            }
        }
    }

    /// Provider id for the search credentials, `None` for the others.
    pub fn provider_id(&self) -> Option<&str> {
        match self {
            SecretKey::SearchSecret(provider) => Some(provider.as_str()),
            _ => None,
        }
    }
}

/// `providerId.replace(/[^a-z0-9_-]/gi, '_')`, lowercased for stability on
/// case-insensitive filesystems.
pub fn sanitize_id(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            let lower = ch.to_ascii_lowercase();
            if lower.is_ascii_alphanumeric() || lower == '_' || lower == '-' {
                lower
            } else {
                '_'
            }
        })
        .collect()
}

/// `value.trim()`, or `None` when nothing is left.
pub fn normalize_secret(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|trimmed| !trimmed.is_empty())
        .map(str::to_string)
}

/// `Boolean(key?.trim())` — the "configured" boolean every status endpoint
/// exposes instead of the secret itself.
pub fn is_secret_configured(value: Option<&str>) -> bool {
    normalize_secret(value).is_some()
}

/// Keeps the first and last [`REDACT_KEEP`] characters for logs and diagnostics.
///
/// Secrets of eight characters or fewer are masked entirely: half of a short
/// key is still a short key. Surrounding whitespace is trimmed first, so a
/// padded value never leaks its padding.
pub fn redact_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= REDACT_KEEP * 2 {
        return "…".to_string();
    }
    let head: String = chars[..REDACT_KEEP].iter().collect();
    let tail: String = chars[chars.len() - REDACT_KEEP..].iter().collect();
    format!("{head}…{tail}")
}

/// [`redact_secret`] for optional values; `None` stays `None` and blanks become
/// `None` too so a log line never contains an empty placeholder.
pub fn redact_optional_secret(secret: Option<&str>) -> Option<String> {
    normalize_secret(secret).map(|value| redact_secret(&value))
}

/// The result of probing the credential store once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretRead {
    /// The secret exists and decrypted cleanly.
    Value(String),
    /// The store answered and there is no secret (cached as "missing").
    Missing,
    /// A transient failure (keychain locked, decrypt error). Never cached.
    Unavailable,
}

/// Per-credential in-memory cache with the `credentials.ts` semantics:
/// successful reads and definite misses are cached, transient failures are not,
/// and saving/clearing a value overwrites the cache entry.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SecretCache {
    entries: BTreeMap<String, Option<String>>,
}

impl SecretCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Raw cache state: outer `None` = not cached, inner `None` = cached miss.
    pub fn peek(&self, key: &SecretKey) -> Option<Option<&str>> {
        self.entries
            .get(&key.cache_key())
            .map(|entry| entry.as_deref())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Reads through the cache, calling `load` only on a miss.
    pub fn resolve<F>(&mut self, key: &SecretKey, load: F) -> Option<String>
    where
        F: FnOnce() -> SecretRead,
    {
        let cache_key = key.cache_key();
        if let Some(cached) = self.entries.get(&cache_key) {
            return cached.clone();
        }
        match load() {
            SecretRead::Value(value) => {
                let trimmed = value.trim().to_string();
                let stored = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
                self.entries.insert(cache_key, stored.clone());
                stored
            }
            SecretRead::Missing => {
                self.entries.insert(cache_key, None);
                None
            }
            // A transient keychain failure must not be cached as "no secret".
            SecretRead::Unavailable => None,
        }
    }

    /// `saveX` also primes the cache with the value it just wrote.
    pub fn store(&mut self, key: &SecretKey, value: &str) {
        let normalized = normalize_secret(Some(value));
        self.entries.insert(key.cache_key(), normalized);
    }

    /// `clearX` overwrites the entry with `undefined`.
    pub fn clear(&mut self, key: &SecretKey) {
        self.entries.insert(key.cache_key(), None);
    }

    /// Drops every cached entry (test seam / keychain reset).
    pub fn reset(&mut self) {
        self.entries.clear();
    }
}

/// The storage adapter the platform crate implements.
///
/// Reading returns `Ok(None)` when the file is absent and `Err` on a transient
/// failure; writing an empty value is rejected so a blank secret can never
/// overwrite a working one.
pub trait SecretStore {
    fn is_available(&self) -> bool;
    fn read(&self, key: &SecretKey) -> Result<Option<String>, SecretError>;
    fn write(&self, key: &SecretKey, plaintext: &str) -> Result<(), SecretError>;
    fn delete(&self, key: &SecretKey) -> Result<(), SecretError>;
}

/// `saveSecret`: validates, probes availability, then writes.
pub fn save_secret<S: SecretStore>(
    store: &S,
    key: &SecretKey,
    label: &str,
    value: &str,
) -> Result<String, SecretError> {
    let Some(normalized) = normalize_secret(Some(value)) else {
        return Err(SecretError::empty(label));
    };
    if !store.is_available() {
        return Err(SecretError::StorageUnavailable);
    }
    store.write(key, &normalized)?;
    Ok(normalized)
}

/// `getSecret`: trims the decrypted value and maps a blank one to `None`.
pub fn read_secret<S: SecretStore>(
    store: &S,
    key: &SecretKey,
) -> Result<Option<String>, SecretError> {
    if !store.is_available() {
        return Ok(None);
    }
    Ok(store
        .read(key)?
        .and_then(|value| normalize_secret(Some(&value))))
}

/// On-disk framing for an encrypted secret.
///
/// `CVS1 | nonce (12 bytes) | ciphertext`, so the platform crate can change the
/// cipher without guessing the layout. A future scheme bumps the magic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretEnvelope {
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl SecretEnvelope {
    pub fn new(nonce: Vec<u8>, ciphertext: Vec<u8>) -> Self {
        Self { nonce, ciphertext }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            SECRET_ENVELOPE_MAGIC.len() + 1 + self.nonce.len() + self.ciphertext.len(),
        );
        out.extend_from_slice(&SECRET_ENVELOPE_MAGIC);
        out.push(self.nonce.len() as u8);
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&self.ciphertext);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let magic_len = SECRET_ENVELOPE_MAGIC.len();
        if bytes.len() < magic_len + 1 {
            return None;
        }
        if bytes[..magic_len] != SECRET_ENVELOPE_MAGIC {
            return None;
        }
        let nonce_len = bytes[magic_len] as usize;
        if nonce_len == 0 || nonce_len > 32 {
            return None;
        }
        let nonce_start = magic_len + 1;
        let nonce_end = nonce_start.checked_add(nonce_len)?;
        if bytes.len() <= nonce_end {
            return None;
        }
        Some(Self {
            nonce: bytes[nonce_start..nonce_end].to_vec(),
            ciphertext: bytes[nonce_end..].to_vec(),
        })
    }
}

/// Accepts exactly 32 bytes of key material (the `0600` key file payload).
pub fn normalize_key_material(bytes: &[u8]) -> Option<[u8; SECRET_KEY_LENGTH]> {
    if bytes.len() != SECRET_KEY_LENGTH {
        return None;
    }
    let mut key = [0u8; SECRET_KEY_LENGTH];
    key.copy_from_slice(bytes);
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemoryStore {
        available: bool,
        fail: bool,
        values: std::cell::RefCell<BTreeMap<String, String>>,
    }

    impl MemoryStore {
        fn available() -> Self {
            Self {
                available: true,
                fail: false,
                values: std::cell::RefCell::new(BTreeMap::new()),
            }
        }
    }

    impl SecretStore for MemoryStore {
        fn is_available(&self) -> bool {
            self.available
        }

        fn read(&self, key: &SecretKey) -> Result<Option<String>, SecretError> {
            if self.fail {
                return Err(SecretError::failed("keychain locked"));
            }
            Ok(self.values.borrow().get(&key.cache_key()).cloned())
        }

        fn write(&self, key: &SecretKey, plaintext: &str) -> Result<(), SecretError> {
            self.values
                .borrow_mut()
                .insert(key.cache_key(), plaintext.to_string());
            Ok(())
        }

        fn delete(&self, key: &SecretKey) -> Result<(), SecretError> {
            self.values.borrow_mut().remove(&key.cache_key());
            Ok(())
        }
    }

    #[test]
    fn file_names_match_the_electron_layout() {
        assert_eq!(SecretKey::OpenCodeApiKey.file_name(), "auth.enc");
        assert_eq!(SecretKey::SshCredentials.file_name(), "ssh.enc");
        assert_eq!(
            SecretKey::SearchSecret("searxng".into()).file_name(),
            "search-searxng.enc"
        );
        assert_eq!(
            SecretKey::SearchSecret("Ta vily/../x".into()).file_name(),
            "search-ta_vily____x.enc"
        );
        assert_eq!(
            SecretKey::SearchSecret("Tavily".into()).provider_id(),
            Some("Tavily")
        );
        assert_eq!(SecretKey::OpenCodeApiKey.provider_id(), None);
    }

    #[test]
    fn redaction_keeps_four_ends_and_masks_short_values() {
        assert_eq!(redact_secret("sk-proj-1234567890abcdef"), "sk-p…cdef");
        assert_eq!(redact_secret("  sk-proj-1234567890abcdef  "), "sk-p…cdef");
        assert_eq!(redact_secret("short"), "…");
        assert_eq!(redact_secret("12345678"), "…");
        assert_eq!(redact_secret("123456789"), "1234…6789");
        assert_eq!(redact_secret(""), "");
        assert_eq!(redact_secret("   "), "");
        assert_eq!(redact_optional_secret(Some("   ")), None);
        assert_eq!(
            redact_optional_secret(Some("abcdefghijkl")).as_deref(),
            Some("abcd…ijkl")
        );
    }

    #[test]
    fn normalized_secrets_drop_blanks() {
        assert_eq!(normalize_secret(Some("  abc ")), Some("abc".to_string()));
        assert_eq!(normalize_secret(Some("   ")), None);
        assert_eq!(normalize_secret(None), None);
        assert!(is_secret_configured(Some("key")));
        assert!(!is_secret_configured(Some("  ")));
        assert!(!is_secret_configured(None));
    }

    #[test]
    fn cache_keeps_misses_but_not_transient_failures() {
        let key = SecretKey::SearchSecret("tavily".into());
        let mut cache = SecretCache::new();
        assert_eq!(cache.resolve(&key, || SecretRead::Unavailable), None);
        assert!(cache.is_empty(), "transient failure must not be cached");

        assert_eq!(cache.resolve(&key, || SecretRead::Missing), None);
        assert_eq!(cache.peek(&key), Some(None));
        // A cached miss must not hit the loader again.
        let mut called = false;
        assert_eq!(
            cache.resolve(&key, || {
                called = true;
                SecretRead::Value("late".into())
            }),
            None
        );
        assert!(!called);

        cache.store(&key, "  fresh  ");
        assert_eq!(
            cache.resolve(&key, || SecretRead::Missing).as_deref(),
            Some("fresh")
        );
        cache.clear(&key);
        assert_eq!(cache.peek(&key), Some(None));
        cache.reset();
        assert!(cache.is_empty());
    }

    #[test]
    fn save_and_read_go_through_the_store() {
        let store = MemoryStore::available();
        let key = SecretKey::OpenCodeApiKey;
        let saved = save_secret(&store, &key, "OpenCode API key", "  sk-abc  ").unwrap();
        assert_eq!(saved, "sk-abc");
        assert_eq!(
            read_secret(&store, &key).unwrap().as_deref(),
            Some("sk-abc")
        );

        let error = save_secret(&store, &key, "OpenCode API key", "   ").unwrap_err();
        assert_eq!(error.to_string(), "OpenCode API key is required");

        let unavailable = MemoryStore {
            available: false,
            ..MemoryStore::available()
        };
        assert_eq!(
            save_secret(&unavailable, &key, "OpenCode API key", "x").unwrap_err(),
            SecretError::StorageUnavailable
        );
        assert_eq!(read_secret(&unavailable, &key).unwrap(), None);
    }

    #[test]
    fn envelope_round_trips_and_rejects_junk() {
        let envelope = SecretEnvelope::new(vec![7u8; SECRET_NONCE_LENGTH], vec![1, 2, 3, 4]);
        let encoded = envelope.encode();
        assert_eq!(&encoded[..4], b"CVS1");
        assert_eq!(SecretEnvelope::decode(&encoded), Some(envelope));

        assert_eq!(SecretEnvelope::decode(&[]), None);
        assert_eq!(SecretEnvelope::decode(b"nope"), None);
        assert_eq!(SecretEnvelope::decode(b"CVS1"), None);
        // Nonce length pointing past the buffer.
        assert_eq!(SecretEnvelope::decode(b"CVS1\x20short"), None);
        // Zero-length nonce.
        assert_eq!(SecretEnvelope::decode(b"CVS1\x00abc"), None);
        // Header without ciphertext.
        let mut empty_ciphertext = vec![b'C', b'V', b'S', b'1', 2, 9, 9];
        assert_eq!(SecretEnvelope::decode(&empty_ciphertext), None);
        empty_ciphertext.push(1);
        assert!(SecretEnvelope::decode(&empty_ciphertext).is_some());
    }

    #[test]
    fn key_material_is_exactly_32_bytes() {
        assert!(normalize_key_material(&[1u8; 32]).is_some());
        assert_eq!(normalize_key_material(&[1u8; 32]).unwrap()[31], 1);
        assert!(normalize_key_material(&[1u8; 31]).is_none());
        assert!(normalize_key_material(&[]).is_none());
    }
}
