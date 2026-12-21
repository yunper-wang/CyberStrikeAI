use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use uuid::Uuid;

use crate::server::{ApiError, AppState};

fn key_cache() -> &'static Mutex<HashMap<PathBuf, [u8; 32]>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, [u8; 32]>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_or_create_key(workspace: &Path) -> Result<[u8; 32], ApiError> {
    let mut cache = key_cache()
        .lock()
        .map_err(|_| ApiError::Internal("secret key cache lock poisoned".into()))?;
    if let Some(key) = cache.get(workspace) {
        return Ok(*key);
    }
    std::fs::create_dir_all(workspace).map_err(|error| ApiError::Internal(error.to_string()))?;
    let path = workspace.join("secrets.key");
    let raw = if path.exists() {
        std::fs::read_to_string(&path).map_err(|error| ApiError::Internal(error.to_string()))?
    } else {
        let mut key = String::new();
        for _ in 0..2 {
            key.push_str(Uuid::new_v4().simple().to_string().as_str());
        }
        std::fs::write(&path, &key).map_err(|error| ApiError::Internal(error.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| ApiError::Internal(error.to_string()))?;
        }
        key
    };
    let decoded = hex::decode(raw.trim())
        .map_err(|_| ApiError::Internal("secret key file is invalid".into()))?;
    let key: [u8; 32] = decoded
        .try_into()
        .map_err(|_| ApiError::Internal("secret key must be 32 bytes".into()))?;
    cache.insert(workspace.to_path_buf(), key);
    Ok(key)
}

fn random_nonce() -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce.copy_from_slice(&Uuid::new_v4().into_bytes()[..12]);
    nonce
}

pub fn encrypt_for_state(state: &AppState, plaintext: &str) -> Result<String, ApiError> {
    let key = load_or_create_key(Path::new(&state.config.agent.workspace_root_dir))?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("failed to initialize secret cipher".into()))?;
    let nonce = random_nonce();
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext.as_bytes())
        .map_err(|_| ApiError::Internal("failed to encrypt secret".into()))?;
    Ok(format!(
        "v1:{}:{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(nonce),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(encrypted)
    ))
}

pub fn decrypt_for_state(state: &AppState, ciphertext: &str) -> Result<String, ApiError> {
    let key = load_or_create_key(Path::new(&state.config.agent.workspace_root_dir))?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::Internal("failed to initialize secret cipher".into()))?;
    let mut parts = ciphertext.split(':');
    if parts.next() != Some("v1") {
        return Err(ApiError::Internal("unsupported secret ciphertext".into()));
    }
    let nonce = parts
        .next()
        .and_then(|value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(value)
                .ok()
        })
        .filter(|value| value.len() == 12)
        .ok_or_else(|| ApiError::Internal("invalid secret nonce".into()))?;
    let encrypted = parts
        .next()
        .and_then(|value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(value)
                .ok()
        })
        .ok_or_else(|| ApiError::Internal("invalid secret ciphertext".into()))?;
    if parts.next().is_some() {
        return Err(ApiError::Internal("invalid secret ciphertext".into()));
    }
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce), encrypted.as_ref())
        .map_err(|_| ApiError::Internal("failed to decrypt secret".into()))?;
    String::from_utf8(plaintext)
        .map_err(|_| ApiError::Internal("decrypted secret must be utf-8".into()))
}
