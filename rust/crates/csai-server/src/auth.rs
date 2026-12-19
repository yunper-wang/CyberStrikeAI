use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::db::{Database, DatabaseError};

pub const ALL_PERMISSIONS: &[&str] = &[
    "plugins:read",
    "plugins:use",
    "plugins:manage",
    "auth:self",
    "dashboard:read",
    "chat:read",
    "chat:write",
    "chat:delete",
    "agent:execute",
    "agent:local-execute",
    "hitl:read",
    "hitl:write",
    "assessments:read",
    "assessments:write",
    "assessments:delete",
    "tasks:read",
    "tasks:write",
    "tasks:delete",
    "project:read",
    "project:write",
    "project:delete",
    "vulnerability:read",
    "vulnerability:write",
    "vulnerability:delete",
    "asset:read",
    "asset:write",
    "asset:delete",
    "webshell:read",
    "webshell:write",
    "webshell:delete",
    "c2:read",
    "c2:write",
    "c2:delete",
    "mcp:read",
    "mcp:execute",
    "mcp:external:execute",
    "mcp:write",
    "knowledge:read",
    "knowledge:write",
    "knowledge:delete",
    "skills:read",
    "skills:write",
    "skills:delete",
    "agents:read",
    "agents:write",
    "agents:delete",
    "roles:read",
    "roles:write",
    "roles:delete",
    "workflow:read",
    "workflow:execute",
    "workflow:write",
    "workflow:delete",
    "config:read",
    "config:write",
    "storage:read",
    "storage:write",
    "terminal:execute",
    "audit:read",
    "audit:delete",
    "rbac:read",
    "rbac:write",
    "notification:read",
    "notification:write",
    "robot:read",
    "robot:write",
    "files:read",
    "files:write",
    "files:delete",
    "attackchain:read",
    "attackchain:write",
    "fofa:execute",
    "openapi:read",
    "update:read",
    "update:apply",
    "monitor:read",
    "monitor:write",
    "monitor:delete",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUser {
    pub id: String,
    pub username: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub token: String,
    pub expires_at: String,
    pub user: SessionUser,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    pub permission_scopes: BTreeMap<String, String>,
    pub scope: String,
    #[serde(skip)]
    pub permission_set: HashSet<String>,
    #[serde(skip)]
    pub expires_unix: u64,
}

impl Session {
    pub fn has_permission(&self, permission: &str) -> bool {
        self.permission_set.contains(permission)
    }
}

#[derive(Clone)]
pub struct AuthService {
    db: Database,
    duration_hours: u64,
    version: String,
    sessions: Arc<RwLock<HashMap<String, Session>>>,
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid username or password")]
    InvalidCredentials,
    #[error("user is disabled")]
    Disabled,
    #[error("current password is incorrect")]
    WrongPassword,
    #[error("new password must contain at least 8 characters")]
    WeakPassword,
    #[error("new password must differ from the current password")]
    SamePassword,
    #[error("database error: {0}")]
    Database(#[from] DatabaseError),
    #[error("password hashing failed: {0}")]
    Hash(String),
}

impl AuthService {
    pub fn new(db: Database, duration_hours: u64, version: impl Into<String>) -> Self {
        Self {
            db,
            duration_hours: duration_hours.max(1),
            version: version.into(),
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn session_duration_hours(&self) -> u64 {
        self.duration_hours
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub async fn bootstrap_admin(
        &self,
        requested_password: Option<&str>,
    ) -> Result<Option<String>, AuthError> {
        let generated = requested_password
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()));
        let password = generated.trim();
        if password.len() < 8 {
            return Err(AuthError::WeakPassword);
        }
        let hash = bcrypt::hash(password, 12).map_err(|error| AuthError::Hash(error.to_string()))?;
        let created = self
            .db
            .bootstrap_admin("admin", &hash, ALL_PERMISSIONS)
            .await?;
        Ok(created.then_some(generated))
    }

    pub async fn reset_admin_password(
        &self,
        requested_password: Option<&str>,
    ) -> Result<String, AuthError> {
        let generated = requested_password
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()));
        let password = generated.trim();
        if password.len() < 8 {
            return Err(AuthError::WeakPassword);
        }
        let hash = bcrypt::hash(password, 12)
            .map_err(|error| AuthError::Hash(error.to_string()))?;
        if !self
            .db
            .update_builtin_admin_password_hash(&hash)
            .await?
        {
            self.db
                .bootstrap_admin("admin", &hash, ALL_PERMISSIONS)
                .await?;
        }
        self.revoke_all_sessions();
        Ok(generated)
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<Session, AuthError> {
        let username = username.trim();
        let row = self
            .db
            .find_user_for_auth(username)
            .await?
            .ok_or(AuthError::InvalidCredentials)?;
        if !verify_password(password, &row.password_hash) {
            return Err(AuthError::InvalidCredentials);
        }
        if !row.enabled {
            return Err(AuthError::Disabled);
        }

        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expires_unix = unix_now() + self.duration_hours.saturating_mul(3600);
        let expires_at = DateTime::<Utc>::from_timestamp(expires_unix as i64, 0)
            .unwrap_or_else(Utc::now)
            .to_rfc3339();
        let permission_set = row.permissions.into_iter().collect::<HashSet<_>>();
        let permissions = {
            let mut values = permission_set.iter().cloned().collect::<Vec<_>>();
            values.sort();
            values
        };
        let permission_scopes = permissions
            .iter()
            .map(|permission| (permission.clone(), row.scope.clone()))
            .collect::<BTreeMap<_, _>>();
        let session = Session {
            token: token.clone(),
            expires_at,
            user: SessionUser {
                id: row.id,
                username: row.username,
                display_name: row.display_name,
            },
            roles: row.roles,
            permissions,
            permission_scopes,
            scope: row.scope,
            permission_set,
            expires_unix,
        };
        self.sessions
            .write()
            .map_err(|_| AuthError::Hash("session lock poisoned".into()))?
            .insert(token, session.clone());
        Ok(session)
    }

    pub fn validate(&self, token: &str) -> Option<Session> {
        let mut sessions = self.sessions.write().ok()?;
        let session = sessions.get(token)?.clone();
        if session.expires_unix <= unix_now() {
            sessions.remove(token);
            return None;
        }
        Some(session)
    }

    pub fn logout(&self, token: &str) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.remove(token);
        }
    }

    pub fn revoke_user_sessions(&self, user_id: &str) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.retain(|_, session| session.user.id != user_id);
        }
    }

    pub fn revoke_all_sessions(&self) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.clear();
        }
    }

    pub async fn change_password(
        &self,
        session: &Session,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), AuthError> {
        let new_password = new_password.trim();
        if new_password.len() < 8 {
            return Err(AuthError::WeakPassword);
        }
        if new_password == old_password.trim() {
            return Err(AuthError::SamePassword);
        }
        let row = self
            .db
            .find_user_for_auth(&session.user.username)
            .await?
            .ok_or(AuthError::InvalidCredentials)?;
        if !verify_password(old_password, &row.password_hash) {
            return Err(AuthError::WrongPassword);
        }
        let hash =
            bcrypt::hash(new_password, 12).map_err(|error| AuthError::Hash(error.to_string()))?;
        self.db.update_password_hash(&row.id, &hash).await?;
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.retain(|_, current| current.user.id != row.id);
        }
        Ok(())
    }
}

pub fn verify_password(password: &str, encoded: &str) -> bool {
    let password = password.trim();
    if encoded.starts_with("$2a$") || encoded.starts_with("$2b$") || encoded.starts_with("$2y$") {
        return bcrypt::verify(password, encoded).unwrap_or(false);
    }
    let mut parts = encoded.split('$');
    if parts.next() != Some("sha256") {
        return false;
    }
    let Some(salt) = parts.next().and_then(|value| hex::decode(value).ok()) else {
        return false;
    };
    let Some(expected) = parts.next().and_then(|value| hex::decode(value).ok()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let mut hasher = Sha256::new();
    hasher.update(&salt);
    hasher.update(password.as_bytes());
    let actual = hasher.finalize();
    actual.as_slice().ct_eq(expected.as_slice()).into()
}

pub fn hash_password(password: &str) -> Result<String, AuthError> {
    let password = password.trim();
    if password.chars().count() < 8 {
        return Err(AuthError::WeakPassword);
    }
    bcrypt::hash(password, 12).map_err(|error| AuthError::Hash(error.to_string()))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}
