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
        self.revoke_all_sessions().await;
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
        let session = session_from_user(token.clone(), row, expires_unix);
        self.db
            .create_auth_session(&token_digest(&token), &session.user.id, expires_unix as i64)
            .await?;
        let _ = self
            .db
            .delete_expired_auth_sessions(Utc::now().timestamp())
            .await;
        self.sessions
            .write()
            .map_err(|_| AuthError::Hash("session lock poisoned".into()))?
            .insert(token, session.clone());
        Ok(session)
    }

    pub async fn validate(&self, token: &str) -> Option<Session> {
        let now = unix_now();
        if let Ok(sessions) = self.sessions.read()
            && let Some(session) = sessions.get(token).cloned()
            && session.expires_unix > now
        {
            return Some(session);
        }

        let digest = token_digest(token);
        let (user_id, expires_at) = self.db.find_auth_session(&digest).await.ok()??;
        if expires_at <= now as i64 {
            let _ = self.db.delete_auth_session(&digest).await;
            if let Ok(mut sessions) = self.sessions.write() {
                sessions.remove(token);
            }
            return None;
        }
        let row = self
            .db
            .find_user_for_auth_by_id(&user_id)
            .await
            .ok()??;
        if !row.enabled {
            let _ = self.db.delete_auth_session(&digest).await;
            return None;
        }
        let session = session_from_user(token.to_owned(), row, expires_at as u64);
        self.sessions
            .write()
            .ok()?
            .insert(token.to_owned(), session.clone());
        Some(session)
    }

    pub async fn logout(&self, token: &str) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.remove(token);
        }
        let _ = self.db.delete_auth_session(&token_digest(token)).await;
    }

    pub async fn revoke_user_sessions(&self, user_id: &str) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.retain(|_, session| session.user.id != user_id);
        }
        let _ = self.db.delete_auth_sessions_for_user(user_id).await;
    }

    pub async fn revoke_all_sessions(&self) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.clear();
        }
        let _ = self.db.delete_all_auth_sessions().await;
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
        self.revoke_user_sessions(&row.id).await;
        Ok(())
    }
}

fn session_from_user(token: String, row: crate::db::UserAuthRow, expires_unix: u64) -> Session {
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
    Session {
        token,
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
    }
}

fn token_digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sessions_persist_across_restart_and_revoke_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::connect(directory.path().join("auth.db"))
            .await
            .unwrap();
        let auth = AuthService::new(database.clone(), 24, "test");
        assert!(
            auth.bootstrap_admin(Some("admin-test-pass"))
                .await
                .unwrap()
                .is_some()
        );

        let session = auth
            .login("admin", "admin-test-pass")
            .await
            .unwrap();
        let stored: String = sqlx::query_scalar("SELECT token_hash FROM rbac_sessions")
            .fetch_one(database.pool())
            .await
            .unwrap();
        assert_ne!(stored, session.token);
        assert_eq!(stored.len(), 64);

        let restarted = AuthService::new(database.clone(), 24, "test");
        let restored = restarted.validate(&session.token).await.unwrap();
        assert_eq!(restored.user.username, "admin");

        restarted.logout(&session.token).await;
        let after_logout = AuthService::new(database.clone(), 24, "test");
        assert!(after_logout.validate(&session.token).await.is_none());

        let second = after_logout
            .login("admin", "admin-test-pass")
            .await
            .unwrap();
        after_logout
            .change_password(
                &second,
                "admin-test-pass",
                "changed-test-pass",
            )
            .await
            .unwrap();
        let after_change = AuthService::new(database, 24, "test");
        assert!(after_change.validate(&second.token).await.is_none());
    }
}
