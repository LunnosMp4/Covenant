//! Secret storage: trait plus an encrypted file fallback.
//!
//! Production wires [`SecretStore`] to the OS keychain through
//! `covenant-platform` (Keychain on macOS, Credential Manager on Windows,
//! Secret Service on Linux). This module is the portable fallback used when no
//! keychain adapter is available, and it is fully offline and testable.
//!
//! # Security note
//!
//! `ai/auth.enc` is sealed with ChaCha20-Poly1305 ([`chacha20poly1305`]) under a
//! random 32-byte key stored in `ai/auth.key` with `0600` permissions. Because
//! the key sits next to the ciphertext, this only provides **at-rest
//! obfuscation**: it defeats backups, sync folders and casual inspection, not
//! an attacker who can read the user profile. The keychain adapter exists
//! precisely to remove that limitation; never present this fallback as
//! equivalent.
//!
//! Format: `CVS1` magic, 12-byte nonce, ciphertext + Poly1305 tag. The plaintext
//! is a JSON object of `{name: value}`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use parking_lot::Mutex;

use crate::atomic;
use crate::paths::StorePaths;
use crate::StoreError;

const MAGIC: &[u8; 4] = b"CVS1";
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
/// Poly1305 tag length, used for the truncation check.
const TAG_LEN: usize = 16;

/// Key/value secret storage (OS keychain adapter or [`FileSecretStore`]).
pub trait SecretStore: Send + Sync {
    /// Reads a secret; `None` when it has never been stored.
    fn get(&self, name: &str) -> Result<Option<String>, StoreError>;
    /// Stores or replaces a secret.
    fn set(&self, name: &str, value: &str) -> Result<(), StoreError>;
    /// Removes a secret; missing secrets are not an error.
    fn delete(&self, name: &str) -> Result<(), StoreError>;
}

/// Encrypted JSON map under `ai/auth.enc`.
pub struct FileSecretStore {
    secret_path: PathBuf,
    key_path: PathBuf,
    lock: Mutex<()>,
}

impl FileSecretStore {
    /// Store at `<userData>/ai/auth.enc` with its key in `ai/auth.key`.
    pub fn new(paths: &StorePaths) -> Self {
        let directory = paths.ai_dir();
        Self::from_files(directory.join("auth.enc"), directory.join("auth.key"))
    }

    /// Store at explicit paths (tests, portable installs).
    pub fn from_files(secret_path: impl Into<PathBuf>, key_path: impl Into<PathBuf>) -> Self {
        Self {
            secret_path: secret_path.into(),
            key_path: key_path.into(),
            lock: Mutex::new(()),
        }
    }

    /// Ciphertext file.
    pub fn secret_path(&self) -> &Path {
        &self.secret_path
    }

    /// Local key file.
    pub fn key_path(&self) -> &Path {
        &self.key_path
    }

    fn read_map(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let payload = match fs::read(&self.secret_path) {
            Ok(payload) => payload,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(error) => return Err(StoreError::io(&self.secret_path, error)),
        };
        let key = self.read_key()?;
        let plaintext = decrypt(&key, &payload)?;
        serde_json::from_slice(&plaintext).map_err(|error| {
            StoreError::Secret(format!(
                "secret payload at {} is not a JSON map: {error}",
                self.secret_path.display()
            ))
        })
    }

    fn write_map(&self, map: &BTreeMap<String, String>) -> Result<(), StoreError> {
        if map.is_empty() {
            return match fs::remove_file(&self.secret_path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(StoreError::io(&self.secret_path, error)),
            };
        }
        let key = self.load_or_create_key()?;
        let plaintext = serde_json::to_vec(map)
            .map_err(|error| StoreError::Secret(format!("cannot encode secret map: {error}")))?;
        let payload = encrypt(&key, &plaintext)?;
        atomic::write_bytes_atomic(&self.secret_path, &payload)?;
        restrict_permissions(&self.secret_path);
        Ok(())
    }

    fn read_key(&self) -> Result<[u8; KEY_LEN], StoreError> {
        let bytes = match fs::read(&self.key_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::Secret(format!(
                    "secret key file is missing: {}",
                    self.key_path.display()
                )));
            }
            Err(error) => return Err(StoreError::io(&self.key_path, error)),
        };
        key_from_slice(&bytes, &self.key_path)
    }

    fn load_or_create_key(&self) -> Result<[u8; KEY_LEN], StoreError> {
        match fs::read(&self.key_path) {
            Ok(bytes) => return key_from_slice(&bytes, &self.key_path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StoreError::io(&self.key_path, error)),
        }

        let key = random_key();
        if let Some(parent) = self.key_path.parent() {
            fs::create_dir_all(parent).map_err(|error| StoreError::io(parent, error))?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let created = options.open(&self.key_path).and_then(|mut file| {
            file.write_all(&key)?;
            file.sync_all()
        });
        match created {
            Ok(()) => {
                restrict_permissions(&self.key_path);
                Ok(key)
            }
            // Another process won the race: use its key.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => self.read_key(),
            Err(error) => Err(StoreError::io(&self.key_path, error)),
        }
    }
}

impl SecretStore for FileSecretStore {
    fn get(&self, name: &str) -> Result<Option<String>, StoreError> {
        let _guard = self.lock.lock();
        Ok(self.read_map()?.get(name).cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<(), StoreError> {
        if name.trim().is_empty() {
            return Err(StoreError::InvalidInput("secret name is required".into()));
        }
        let _guard = self.lock.lock();
        let mut map = self.read_map()?;
        map.insert(name.to_string(), value.to_string());
        self.write_map(&map)
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        let _guard = self.lock.lock();
        let mut map = self.read_map()?;
        if map.remove(name).is_none() {
            return Ok(());
        }
        self.write_map(&map)
    }
}

fn random_key() -> [u8; KEY_LEN] {
    let generated = ChaCha20Poly1305::generate_key(&mut OsRng);
    let mut key = [0u8; KEY_LEN];
    key.copy_from_slice(generated.as_slice());
    key
}

fn key_from_slice(bytes: &[u8], path: &Path) -> Result<[u8; KEY_LEN], StoreError> {
    bytes.try_into().map_err(|_| {
        StoreError::Secret(format!(
            "key file at {} must be {KEY_LEN} bytes",
            path.display()
        ))
    })
}

fn cipher(key: &[u8; KEY_LEN]) -> Result<ChaCha20Poly1305, StoreError> {
    ChaCha20Poly1305::new_from_slice(key)
        .map_err(|_| StoreError::Crypto("invalid secret key length".to_string()))
}

fn encrypt(key: &[u8; KEY_LEN], plaintext: &[u8]) -> Result<Vec<u8>, StoreError> {
    let cipher = cipher(key)?;
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|_| StoreError::Crypto("secret encryption failed".to_string()))?;

    let mut payload = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ciphertext.len());
    payload.extend_from_slice(MAGIC);
    payload.extend_from_slice(nonce.as_slice());
    payload.extend_from_slice(&ciphertext);
    Ok(payload)
}

fn decrypt(key: &[u8; KEY_LEN], payload: &[u8]) -> Result<Vec<u8>, StoreError> {
    if payload.len() < MAGIC.len() + NONCE_LEN + TAG_LEN {
        return Err(StoreError::Crypto("secret file is truncated".to_string()));
    }
    if &payload[..MAGIC.len()] != MAGIC {
        return Err(StoreError::Crypto(
            "unrecognised secret file format".to_string(),
        ));
    }
    let mut nonce_bytes = [0u8; NONCE_LEN];
    nonce_bytes.copy_from_slice(&payload[MAGIC.len()..MAGIC.len() + NONCE_LEN]);
    let nonce = Nonce::from(nonce_bytes);
    let cipher = cipher(key)?;
    cipher
        .decrypt(&nonce, &payload[MAGIC.len() + NONCE_LEN..])
        .map_err(|_| {
            StoreError::Crypto("secret decryption failed (wrong key or corrupt file)".to_string())
        })
}

fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(path) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o600);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(temp: &tempfile::TempDir) -> FileSecretStore {
        let paths = StorePaths::from_root(temp.path().join("user-data"));
        FileSecretStore::new(&paths)
    }

    #[test]
    fn round_trip_set_get_delete() {
        let temp = tempfile::tempdir().expect("tempdir");
        let secrets = store(&temp);
        assert_eq!(secrets.get("opencode").expect("get"), None);
        assert!(!secrets.secret_path().exists());
        assert!(!secrets.key_path().exists());

        secrets.set("opencode", "oc-key").expect("set");
        secrets.set("searxng", "sx-key").expect("set");
        assert_eq!(
            secrets.get("opencode").expect("get"),
            Some("oc-key".to_string())
        );
        assert_eq!(
            secrets.get("searxng").expect("get"),
            Some("sx-key".to_string())
        );

        secrets.delete("opencode").expect("delete");
        assert_eq!(secrets.get("opencode").expect("get"), None);
        assert_eq!(
            secrets.get("searxng").expect("get"),
            Some("sx-key".to_string())
        );

        secrets.delete("searxng").expect("delete");
        assert!(!secrets.secret_path().exists());
        assert!(secrets.key_path().exists());
    }

    #[test]
    fn plaintext_never_reaches_the_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let secrets = store(&temp);
        secrets.set("opencode", "super-secret-value").expect("set");
        let payload = std::fs::read(secrets.secret_path()).expect("read");
        assert!(!payload
            .windows("super-secret-value".len())
            .any(|window| window == b"super-secret-value".as_slice()));
        assert!(payload.starts_with(MAGIC));
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let secrets = store(&temp);
        secrets.set("opencode", "value").expect("set");

        let mut payload = std::fs::read(secrets.secret_path()).expect("read");
        let last = payload.len() - 1;
        payload[last] ^= 0xff;
        std::fs::write(secrets.secret_path(), &payload).expect("tamper");

        assert!(matches!(
            secrets.get("opencode"),
            Err(StoreError::Crypto(_))
        ));
    }

    #[test]
    fn a_different_key_cannot_decrypt() {
        let temp = tempfile::tempdir().expect("tempdir");
        let secrets = store(&temp);
        secrets.set("opencode", "value").expect("set");
        std::fs::write(secrets.key_path(), [7u8; KEY_LEN]).expect("replace key");
        assert!(matches!(
            secrets.get("opencode"),
            Err(StoreError::Crypto(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("tempdir");
        let secrets = store(&temp);
        secrets.set("opencode", "value").expect("set");
        for path in [secrets.key_path(), secrets.secret_path()] {
            let mode = std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{} is not 0600", path.display());
        }
    }
}
