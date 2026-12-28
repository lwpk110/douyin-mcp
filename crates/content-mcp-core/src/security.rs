use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use aes_gcm::{
    aead::{Aead, KeyInit, OsRng},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};

/// Environment variable storing a 32-byte master key (64-char hex or base64).
pub const ENV_MASTER_KEY: &str = "CONTENT_MCP_MASTER_KEY";

const CIPHER_PREFIX: &str = "v1:";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

/// AES-256-GCM authenticated cipher for encrypting sensitive cookies and credentials at rest.
#[derive(Clone)]
pub struct SecretCipher {
    key: [u8; KEY_LEN],
}

impl std::fmt::Debug for SecretCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretCipher")
            .field("key", &"[REDACTED]")
            .finish()
    }
}

impl SecretCipher {
    /// Construct from a raw 32-byte key.
    pub fn from_bytes(key: [u8; KEY_LEN]) -> Self {
        Self { key }
    }

    /// Generate a fresh random 32-byte key.
    pub fn generate() -> Self {
        let mut key = [0u8; KEY_LEN];
        let generated = Aes256Gcm::generate_key(&mut OsRng);
        key.copy_from_slice(&generated);
        Self { key }
    }

    /// Parse a key from 64-character hex or standard base64 encoding.
    pub fn from_encoded(encoded: &str) -> CoreResult<Self> {
        let trimmed = encoded.trim();
        let bytes =
            if trimmed.len() == KEY_LEN * 2 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                hex::decode(trimmed)
                    .map_err(|e| CoreError::Security(format!("invalid hex master key: {e}")))?
            } else {
                BASE64
                    .decode(trimmed)
                    .map_err(|e| CoreError::Security(format!("invalid base64 master key: {e}")))?
            };
        if bytes.len() != KEY_LEN {
            return Err(CoreError::Security(format!(
                "master key must be {KEY_LEN} bytes, got {}",
                bytes.len()
            )));
        }
        let mut key = [0u8; KEY_LEN];
        key.copy_from_slice(&bytes);
        Ok(Self { key })
    }

    /// Load master key from `CONTENT_MCP_MASTER_KEY` env var, or load/create a `0600` local key file.
    pub fn load_or_create(key_file_path: &Path) -> CoreResult<Self> {
        if let Ok(env_val) = std::env::var(ENV_MASTER_KEY) {
            if !env_val.trim().is_empty() {
                return Self::from_encoded(&env_val);
            }
        }

        if key_file_path.exists() {
            let content = fs::read_to_string(key_file_path).map_err(|e| {
                CoreError::Security(format!(
                    "failed to read key file '{}': {e}",
                    key_file_path.display()
                ))
            })?;
            return Self::from_encoded(&content);
        }

        let cipher = Self::generate();
        let encoded = hex::encode(cipher.key);
        write_private_file(key_file_path, encoded.as_bytes())?;
        Ok(cipher)
    }

    /// Encrypt plaintext bytes into a versioned `v1:<base64(nonce || ciphertext)>` string.
    pub fn encrypt(&self, plaintext: &[u8]) -> CoreResult<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|e| CoreError::Security(format!("cipher init failed: {e}")))?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        use aes_gcm::aead::rand_core::RngCore;
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|e| CoreError::Security(format!("encryption failed: {e}")))?;

        let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);
        Ok(format!("{CIPHER_PREFIX}{}", BASE64.encode(blob)))
    }

    /// Decrypt a `v1:<base64(nonce || ciphertext)>` envelope back to plaintext bytes.
    pub fn decrypt(&self, envelope: &str) -> CoreResult<Vec<u8>> {
        let encoded = envelope
            .strip_prefix(CIPHER_PREFIX)
            .ok_or_else(|| CoreError::Security("unsupported ciphertext version".to_string()))?;
        let blob = BASE64
            .decode(encoded)
            .map_err(|e| CoreError::Security(format!("invalid ciphertext encoding: {e}")))?;
        if blob.len() <= NONCE_LEN {
            return Err(CoreError::Security("ciphertext too short".to_string()));
        }
        let (nonce_bytes, ciphertext) = blob.split_at(NONCE_LEN);
        let cipher = Aes256Gcm::new_from_slice(&self.key)
            .map_err(|e| CoreError::Security(format!("cipher init failed: {e}")))?;
        cipher
            .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
            .map_err(|_| CoreError::Security("decryption failed (bad key or tampered)".to_string()))
    }
}

/// SHA-256 hex digest used for API key hashing and media deduplication.
pub fn hash_api_key(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// Create a directory and enforce `0700` permissions on Unix.
pub fn ensure_private_dir(path: &Path) -> CoreResult<()> {
    fs::create_dir_all(path).map_err(|e| {
        CoreError::Security(format!(
            "failed to create directory '{}': {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| {
            CoreError::Security(format!(
                "failed to set 0700 permissions on '{}': {e}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

/// Write a file atomically with `0600` permissions on Unix.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp_path = path.with_extension("tmp");
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp_path).map_err(|e| {
        CoreError::Security(format!(
            "failed to open temp file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    file.write_all(bytes).map_err(|e| {
        CoreError::Security(format!(
            "failed to write temp file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|e| {
        CoreError::Security(format!(
            "failed to sync temp file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            CoreError::Security(format!(
                "failed to set 0600 permissions on '{}': {e}",
                tmp_path.display()
            ))
        })?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        CoreError::Security(format!(
            "failed to move temp file to '{}': {e}",
            path.display()
        ))
    })?;
    Ok(())
}

/// Redact sensitive headers, cookies, bearer tokens, and secret query/key-value fields from logs.
pub fn redact_sensitive(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for line in input.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        if let Some((key, _val)) = line.split_once(':') {
            let key_lower = key.trim().to_ascii_lowercase();
            if matches!(
                key_lower.as_str(),
                "cookie"
                    | "set-cookie"
                    | "authorization"
                    | "proxy-authorization"
                    | "x-api-key"
                    | "x-csrf-token"
                    | "x-xsrf-token"
                    | "x-auth-token"
            ) {
                let suffix = if line.ends_with('\n') { "\n" } else { "" };
                out.push_str(key);
                out.push_str(": [REDACTED]");
                out.push_str(suffix);
                continue;
            }
        }
        if lower.contains("bearer ")
            || lower.contains("sessionid=")
            || lower.contains("api_key=")
            || lower.contains("token=")
        {
            out.push_str(&redact_inline_kv(line));
        } else {
            out.push_str(line);
        }
    }
    out
}

fn redact_inline_kv(line: &str) -> String {
    let mut result = String::with_capacity(line.len());
    let mut rest = line;
    let markers = [
        "Bearer ",
        "bearer ",
        "sessionid=",
        "api_key=",
        "token=",
        "access_token=",
    ];
    while !rest.is_empty() {
        let mut earliest: Option<(usize, &str)> = None;
        for marker in markers {
            if let Some(pos) = rest.find(marker) {
                if earliest.is_none_or(|(best, _)| pos < best) {
                    earliest = Some((pos, marker));
                }
            }
        }
        let Some((pos, marker)) = earliest else {
            result.push_str(rest);
            break;
        };
        result.push_str(&rest[..pos + marker.len()]);
        result.push_str("[REDACTED]");
        let after = &rest[pos + marker.len()..];
        let end = after
            .find(|c: char| {
                c.is_whitespace() || c == '&' || c == ';' || c == '"' || c == '\'' || c == ','
            })
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    result
}
