//! AES-256-GCM secret store.
//!
//! Electron used `safeStorage` (OS keychain) for the OpenCode key and search
//! credentials. The native port keeps the same on-disk shape — base64 envelope,
//! one file per secret under `userData/` — but encrypts with a locally generated
//! AES-256 key so the store works headless and on every OS:
//!
//! * `secrets/master.key` — exactly 32 random bytes, created `0600` on Unix
//!   (best effort on Windows, where ACLs are inherited from the user profile);
//! * `secrets/<name>.enc` — JSON `{v,alg,nonce,ciphertext}` with base64 nonce
//!   and ciphertext. The secret name is authenticated as AEAD associated data,
//!   so a file cannot be moved to another name.
//!
//! Writes go through a same-directory temporary file plus `rename`; on Windows
//! the destination is removed first, a documented best-effort compromise.
//! Corrupted keys/envelopes return a typed error and are never regenerated or
//! logged: silently replacing the key would destroy every stored secret.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

/// AES-256 key length.
pub const KEY_LENGTH: usize = 32;
/// GCM nonce length.
pub const NONCE_LENGTH: usize = 12;
/// Envelope version.
pub const ENVELOPE_VERSION: u8 = 1;
/// Envelope algorithm marker.
pub const ENVELOPE_ALGORITHM: &str = "AES-256-GCM";
/// Default key file name inside the secret directory.
pub const KEY_FILE_NAME: &str = "master.key";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Why a secret operation failed.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("secret store I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("the secret name is invalid")]
    InvalidName,
    #[error("the secret key file must contain exactly 32 bytes")]
    InvalidKeyLength,
    #[error("the secret envelope is corrupted")]
    Corrupted,
    #[error("the secret envelope uses an unsupported version or algorithm")]
    Unsupported,
    #[error("the secret could not be encrypted")]
    EncryptionFailed,
    #[error("the secret could not be decrypted (wrong key or tampered data)")]
    AuthenticationFailed,
    #[error("the secret payload is not valid UTF-8")]
    InvalidUtf8,
}

#[derive(Debug, Serialize, Deserialize)]
struct SecretEnvelope {
    v: u8,
    alg: String,
    nonce: String,
    ciphertext: String,
}

fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
}

fn set_private_permissions(path: &Path) -> Result<(), SecretError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, permissions)?;
    }
    #[cfg(not(unix))]
    {
        // Windows: the file lives below the user's profile and inherits its
        // ACL. `safeStorage`-grade protection is not available without the OS
        // keychain, so this is documented rather than silently claimed.
        let _ = path;
    }
    Ok(())
}

fn open_private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Reads the key, distinguishing "missing" from "corrupt".
fn read_key_file(path: &Path) -> Result<Option<[u8; KEY_LENGTH]>, SecretError> {
    match fs::read(path) {
        Ok(bytes) => {
            if bytes.len() != KEY_LENGTH {
                return Err(SecretError::InvalidKeyLength);
            }
            let mut key = [0u8; KEY_LENGTH];
            key.copy_from_slice(&bytes);
            Ok(Some(key))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SecretError::Io(error)),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), SecretError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("secret");
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{counter}",
        std::process::id()
    ));

    let write_result = (|| -> Result<(), SecretError> {
        let mut file = open_private_file(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);

        #[cfg(windows)]
        {
            // `rename` does not replace on Windows; this is the documented
            // best-effort fallback (the file is private and short-lived).
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        fs::rename(&temp_path, path)?;
        set_private_permissions(path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

/// AES-256-GCM store rooted at one directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretStore {
    directory: PathBuf,
    key_path: PathBuf,
}

impl SecretStore {
    /// Store directly inside `directory` with the default key file name.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        let key_path = directory.join(KEY_FILE_NAME);
        Self {
            directory,
            key_path,
        }
    }

    /// Store at `<user_data>/secrets`.
    pub fn at(user_data: impl Into<PathBuf>) -> Self {
        Self::new(user_data.into().join("secrets"))
    }

    /// Store with a custom key location (tests, migration).
    pub fn with_key_path(
        directory: impl Into<PathBuf>,
        key_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            directory: directory.into(),
            key_path: key_path.into(),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn key_path(&self) -> &Path {
        &self.key_path
    }

    /// Path of one secret (`<name>.enc`).
    pub fn secret_path(&self, name: &str) -> Result<PathBuf, SecretError> {
        if !valid_secret_name(name) {
            return Err(SecretError::InvalidName);
        }
        Ok(self.directory.join(format!("{name}.enc")))
    }

    pub fn exists(&self, name: &str) -> bool {
        self.secret_path(name)
            .map(|path| path.is_file())
            .unwrap_or(false)
    }

    /// Loads the key, creating it on first use.
    ///
    /// A key file of the wrong length is an error, never a reason to generate a
    /// new key (that would make every existing secret undecryptable).
    pub fn ensure_key(&self) -> Result<[u8; KEY_LENGTH], SecretError> {
        if let Some(key) = read_key_file(&self.key_path)? {
            return Ok(key);
        }
        fs::create_dir_all(&self.directory)?;

        let mut key = [0u8; KEY_LENGTH];
        rand::rng().fill_bytes(&mut key);

        match open_private_file(&self.key_path) {
            Ok(mut file) => {
                file.write_all(&key)?;
                file.sync_all()?;
                drop(file);
                set_private_permissions(&self.key_path)?;
                Ok(key)
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                read_key_file(&self.key_path)?.ok_or(SecretError::InvalidKeyLength)
            }
            Err(error) => Err(SecretError::Io(error)),
        }
    }

    fn load_key(&self) -> Result<[u8; KEY_LENGTH], SecretError> {
        read_key_file(&self.key_path)?.ok_or(SecretError::InvalidKeyLength)
    }

    /// Encrypts and atomically persists `secret` under `name`.
    pub fn save(&self, name: &str, secret: &[u8]) -> Result<(), SecretError> {
        let path = self.secret_path(name)?;
        let key = self.ensure_key()?;
        let cipher =
            Aes256Gcm::new_from_slice(&key).map_err(|_| SecretError::InvalidKeyLength)?;

        let mut nonce_bytes = [0u8; NONCE_LENGTH];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: secret,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| SecretError::EncryptionFailed)?;

        let envelope = SecretEnvelope {
            v: ENVELOPE_VERSION,
            alg: ENVELOPE_ALGORITHM.to_string(),
            nonce: BASE64.encode(nonce_bytes),
            ciphertext: BASE64.encode(ciphertext),
        };
        let encoded = serde_json::to_vec(&envelope).map_err(|_| SecretError::Corrupted)?;
        atomic_write(&path, &encoded)
    }

    /// Decrypts a stored secret. `Ok(None)` when the name does not exist.
    pub fn load(&self, name: &str) -> Result<Option<Vec<u8>>, SecretError> {
        let path = self.secret_path(name)?;
        let encoded = match fs::read(&path) {
            Ok(encoded) => encoded,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(SecretError::Io(error)),
        };

        let envelope: SecretEnvelope =
            serde_json::from_slice(&encoded).map_err(|_| SecretError::Corrupted)?;
        if envelope.v != ENVELOPE_VERSION || envelope.alg != ENVELOPE_ALGORITHM {
            return Err(SecretError::Unsupported);
        }
        let nonce_bytes = BASE64
            .decode(envelope.nonce.as_bytes())
            .map_err(|_| SecretError::Corrupted)?;
        if nonce_bytes.len() != NONCE_LENGTH {
            return Err(SecretError::Corrupted);
        }
        let ciphertext = BASE64
            .decode(envelope.ciphertext.as_bytes())
            .map_err(|_| SecretError::Corrupted)?;

        let key = self.load_key()?;
        let cipher =
            Aes256Gcm::new_from_slice(&key).map_err(|_| SecretError::InvalidKeyLength)?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plain = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &ciphertext,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| SecretError::AuthenticationFailed)?;
        Ok(Some(plain))
    }

    /// Removes a secret. Returns `true` when a file was deleted.
    pub fn delete(&self, name: &str) -> Result<bool, SecretError> {
        let path = self.secret_path(name)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(SecretError::Io(error)),
        }
    }

    /// UTF-8 convenience wrapper around [`save`](Self::save).
    pub fn save_string(&self, name: &str, secret: &str) -> Result<(), SecretError> {
        self.save(name, secret.as_bytes())
    }

    /// UTF-8 convenience wrapper around [`load`](Self::load).
    pub fn load_string(&self, name: &str) -> Result<Option<String>, SecretError> {
        match self.load(name)? {
            Some(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| SecretError::InvalidUtf8),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn store(directory: &TempDir) -> SecretStore {
        SecretStore::new(directory.path().join("secrets"))
    }

    #[test]
    fn round_trip_binary_and_string_secrets() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);

        let payload = b"opencode-key\x00\xff\x01";
        store.save("opencode", payload).expect("save");
        assert_eq!(store.load("opencode").expect("load"), Some(payload.to_vec()));

        store.save_string("search", "tavily-secret").expect("save");
        assert_eq!(
            store.load_string("search").expect("load"),
            Some("tavily-secret".to_string())
        );
        assert!(store.exists("opencode"));
        assert!(!store.exists("missing"));
        assert_eq!(store.load("missing").expect("missing"), None);
    }

    #[test]
    fn key_file_is_exactly_32_bytes_and_private_on_unix() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        let key = store.ensure_key().expect("key");
        assert_eq!(key.len(), KEY_LENGTH);
        assert_eq!(
            fs::read(store.key_path()).expect("read key").len(),
            KEY_LENGTH
        );
        // Repeated calls return the same key.
        assert_eq!(store.ensure_key().expect("key again"), key);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.key_path())
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn secret_files_are_private_and_do_not_contain_plaintext() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        store
            .save_string("search", "super-secret-token")
            .expect("save");
        let path = store.secret_path("search").expect("path");
        let encoded = fs::read_to_string(&path).expect("read");
        assert!(!encoded.contains("super-secret-token"));
        let envelope: SecretEnvelope = serde_json::from_str(&encoded).expect("envelope");
        assert_eq!(envelope.v, ENVELOPE_VERSION);
        assert_eq!(envelope.alg, ENVELOPE_ALGORITHM);
        assert!(BASE64.decode(envelope.nonce).is_ok());
        assert!(BASE64.decode(envelope.ciphertext).is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn overwriting_a_secret_uses_a_fresh_nonce() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        store.save_string("token", "first").expect("save");
        let first: SecretEnvelope = serde_json::from_slice(
            &fs::read(store.secret_path("token").expect("path")).expect("read"),
        )
        .expect("envelope");

        store.save_string("token", "second").expect("save");
        let second: SecretEnvelope = serde_json::from_slice(
            &fs::read(store.secret_path("token").expect("path")).expect("read"),
        )
        .expect("envelope");
        assert_ne!(first.nonce, second.nonce);
        assert_eq!(
            store.load_string("token").expect("load"),
            Some("second".to_string())
        );
    }

    #[test]
    fn delete_is_idempotent() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        store.save_string("token", "x").expect("save");
        assert!(store.delete("token").expect("delete"));
        assert!(!store.delete("token").expect("delete again"));
        assert_eq!(store.load("token").expect("load"), None);
    }

    #[test]
    fn invalid_names_cannot_escape_the_store() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        let long_name = "x".repeat(129);
        for name in ["", ".", "..", "../auth", "a/b", "a\\b", long_name.as_str()] {
            assert!(matches!(
                store.secret_path(name),
                Err(SecretError::InvalidName)
            ));
        }
        assert!(store.save("../auth", b"x").is_err());
        assert!(matches!(
            store.delete("a/b"),
            Err(SecretError::InvalidName)
        ));
    }

    #[test]
    fn a_corrupt_key_is_an_error_not_a_new_key() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        fs::create_dir_all(store.directory()).expect("dir");
        fs::write(store.key_path(), b"too-short").expect("write");
        assert!(matches!(
            store.ensure_key(),
            Err(SecretError::InvalidKeyLength)
        ));
        assert_eq!(
            fs::read(store.key_path()).expect("unchanged"),
            b"too-short".to_vec()
        );
    }

    #[test]
    fn a_corrupt_envelope_is_reported_without_panicking() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        store.save_string("token", "value").expect("save");
        fs::write(store.secret_path("token").expect("path"), b"{not json")
            .expect("write");
        assert!(matches!(store.load("token"), Err(SecretError::Corrupted)));
    }

    #[test]
    fn tampered_ciphertext_fails_authentication() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        store.save_string("token", "value").expect("save");
        let path = store.secret_path("token").expect("path");
        let encoded = fs::read(&path).expect("read");
        let mut envelope: SecretEnvelope =
            serde_json::from_slice(&encoded).expect("envelope");
        let mut ciphertext = BASE64
            .decode(envelope.ciphertext.as_bytes())
            .expect("ciphertext");
        if let Some(byte) = ciphertext.first_mut() {
            *byte ^= 0x01;
        }
        envelope.ciphertext = BASE64.encode(ciphertext);
        fs::write(&path, serde_json::to_vec(&envelope).expect("json")).expect("write");
        assert!(matches!(
            store.load("token"),
            Err(SecretError::AuthenticationFailed)
        ));
    }

    #[test]
    fn different_stores_cannot_decrypt_each_other() {
        let first_dir = TempDir::new().expect("tempdir");
        let second_dir = TempDir::new().expect("tempdir");
        let first = store(&first_dir);
        let second = store(&second_dir);
        first.save_string("token", "value").expect("save");
        second.ensure_key().expect("second key");

        let encoded = fs::read(first.secret_path("token").expect("path")).expect("read");
        fs::create_dir_all(second.directory()).expect("dir");
        fs::write(second.secret_path("token").expect("path"), encoded).expect("copy");
        assert!(matches!(
            second.load("token"),
            Err(SecretError::AuthenticationFailed)
        ));
    }

    #[test]
    fn unsupported_envelopes_are_rejected() {
        let directory = TempDir::new().expect("tempdir");
        let store = store(&directory);
        store.save_string("token", "value").expect("save");
        let path = store.secret_path("token").expect("path");
        let mut envelope: SecretEnvelope =
            serde_json::from_slice(&fs::read(&path).expect("read")).expect("envelope");
        envelope.alg = "AES-128-CBC".to_string();
        fs::write(&path, serde_json::to_vec(&envelope).expect("json")).expect("write");
        assert!(matches!(store.load("token"), Err(SecretError::Unsupported)));
    }
}
