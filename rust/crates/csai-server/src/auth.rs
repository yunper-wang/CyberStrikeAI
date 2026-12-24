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
    "attackchain:delete", // BE-044
    "audit:write",
    "storage:delete",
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

    /// BE-012: 指定权限的 scope（缺失时回落 assigned，fail-closed）。
    pub fn scope_for(&self, permission: &str) -> &str {
        self.permission_scopes
            .get(permission)
            .map(String::as_str)
            .unwrap_or("assigned")
    }
}

#[derive(Clone)]
pub struct AuthService {
    db: Database,
    duration_hours: u64,
    version: String,
    sessions: Arc<RwLock<HashMap<String, Session>>>,
    /// BE-011: 已撤销 token 摘要黑名单（DB 删除失败也不复活，进程内）。
    revoked_digests: Arc<RwLock<HashMap<String, u64>>>,
    /// BE-011: 已撤销全部会话的用户（新登录后清除）。
    revoked_users: Arc<RwLock<HashSet<String>>>,
    // 登录失败限流落库（rbac_login_failures，见 db.rs）：进程内计数时
    // --reset-admin-password 独立进程清不掉运行中服务的锁定（2026-12-23）。
}

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid username or password")]
    InvalidCredentials,
    #[error("too many failed login attempts, try again later")]
    RateLimited,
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
            revoked_digests: Arc::new(RwLock::new(HashMap::new())),
            revoked_users: Arc::new(RwLock::new(HashSet::new())),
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
        let hash =
            bcrypt::hash(password, 12).map_err(|error| AuthError::Hash(error.to_string()))?;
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
        let hash =
            bcrypt::hash(password, 12).map_err(|error| AuthError::Hash(error.to_string()))?;
        if !self.db.update_builtin_admin_password_hash(&hash).await?
            && !self
                .db
                .bootstrap_admin("admin", &hash, ALL_PERMISSIONS)
                .await?
        {
            return Err(AuthError::Hash(
                "admin account not found; password was not reset".into(),
            ));
        }
        // 落库清除：运行中服务进程下一次登录即解锁（跨进程有效）。
        self.db.clear_login_failures("admin").await?;
        self.revoke_all_sessions().await;
        Ok(generated)
    }

    /// `client_ip` 为连接对端 IP（调用方从 ConnectInfo 取，不信
    /// X-Forwarded-For 等可伪造转发头；无对端信息时传空串落入未知桶）。
    /// 限速按 (username, client_ip) 组合：攻击者从自己 IP 猜错密码
    /// 只锁自己那一组，不再锁死 admin 本人从其他 IP 的登录。
    pub async fn login(
        &self,
        username: &str,
        password: &str,
        client_ip: &str,
    ) -> Result<Session, AuthError> {
        // BE-021: 与创建用户一致 lowercase 规范化
        let username = username.trim().to_ascii_lowercase();
        let client_ip = client_ip.trim();
        let now = unix_now();
        if self.db.login_locked_until(&username, client_ip).await? > now as i64 {
            return Err(AuthError::RateLimited);
        }
        let row = match self.db.find_user_for_auth(&username).await? {
            Some(row) => row,
            None => {
                // BE-021: 不存在用户也走 bcrypt，消除时序枚举
                let _ = bcrypt::verify(password, DUMMY_BCRYPT_HASH);
                self.record_login_failure(&username, client_ip).await;
                return Err(AuthError::InvalidCredentials);
            }
        };
        if !verify_password(password, &row.password_hash) {
            self.record_login_failure(&username, client_ip).await;
            return Err(AuthError::InvalidCredentials);
        }
        // BE-048: 旧 sha256 单轮哈希登录成功后自动升级 bcrypt（用实际
        // 校验通过的口令形态：原样优先，trim 回退命中则以 trim 后为准，
        // 与存量哈希口径一致，不改变用户下次输入习惯）。升级失败不阻断登录。
        if row.password_hash.starts_with("sha256$") {
            let effective = if verify_password_exact(password, &row.password_hash) {
                password
            } else {
                password.trim()
            };
            if effective.chars().count() >= 8
                && let Ok(upgraded) = bcrypt::hash(effective, 12)
            {
                let _ = self.db.update_password_hash(&row.id, &upgraded).await;
            }
        }
        // 成功登录只清零本 (username, client_ip) 组合计数。
        let _ = self
            .db
            .clear_login_failures_for(&username, client_ip)
            .await;
        if !row.enabled {
            return Err(AuthError::Disabled);
        }

        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expires_unix = unix_now() + self.duration_hours.saturating_mul(3600);
        let session = session_from_user(token.clone(), row, expires_unix);
        self.db
            .create_auth_session(&token_digest(&token), &session.user.id, expires_unix as i64)
            .await?;
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.retain(|_, session| session.expires_unix > now);
            sessions.insert(token.clone(), session.clone());
        }
        if let Ok(mut revoked) = self.revoked_digests.write() {
            revoked.retain(|_, expires| *expires > now);
        }
        let _ = self
            .db
            .delete_expired_auth_sessions(Utc::now().timestamp())
            .await;
        if let Ok(mut revoked) = self.revoked_users.write() {
            revoked.remove(&session.user.id);
        }
        Ok(session)
    }

    async fn record_login_failure(&self, username: &str, client_ip: &str) {
        // BE-021: 同一 (username, client_ip) 组合 5 分钟窗口内 10 次
        // 失败锁定该组合 5 分钟（落库，跨进程一致）。
        // 记录失败不改变本次登录结果（已是 InvalidCredentials）。
        let _ = self
            .db
            .record_login_failure(username, client_ip, unix_now() as i64)
            .await;
    }

    pub async fn validate(&self, token: &str) -> Option<Session> {
        // BE-011: 每次校验复查 DB 会话存在性、用户启用与最新权限/scope，
        // 缓存命中不再绕过禁用/权限回收；撤销黑名单优先。
        let now = unix_now();
        let digest = token_digest(token);
        if self
            .revoked_digests
            .read()
            .map(|set| set.contains_key(&digest))
            .unwrap_or(true)
        {
            return None;
        }
        let (user_id, expires_at) = self.db.find_auth_session(&digest).await.ok()??;
        if self
            .revoked_users
            .read()
            .map(|set| set.contains(&user_id))
            .unwrap_or(true)
        {
            return None;
        }
        if expires_at <= now as i64 {
            let _ = self.db.delete_auth_session(&digest).await;
            if let Ok(mut sessions) = self.sessions.write() {
                sessions.remove(token);
            }
            return None;
        }
        let row = self.db.find_user_for_auth_by_id(&user_id).await.ok()??;
        if !row.enabled {
            let _ = self.db.delete_auth_session(&digest).await;
            if let Ok(mut sessions) = self.sessions.write() {
                sessions.remove(token);
            }
            return None;
        }
        let session = session_from_user(token.to_owned(), row, expires_at as u64);
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.insert(token.to_owned(), session.clone());
        }
        Some(session)
    }

    pub async fn logout(&self, token: &str) {
        // BE-011: 先入黑名单，DB 删除失败 token 也不复活。
        let now = unix_now();
        let expires = self
            .sessions
            .read()
            .ok()
            .and_then(|sessions| sessions.get(token).map(|session| session.expires_unix))
            .unwrap_or_else(|| now.saturating_add(self.duration_hours.saturating_mul(3600)));
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.remove(token);
        }
        if let Ok(mut revoked) = self.revoked_digests.write() {
            revoked.retain(|_, expires_at| *expires_at > now);
            revoked.insert(token_digest(token), expires);
        }
        let _ = self.db.delete_auth_session(&token_digest(token)).await;
    }

    pub async fn revoke_user_sessions(&self, user_id: &str) {
        let now = unix_now();
        if let Ok(mut revoked) = self.revoked_users.write() {
            revoked.insert(user_id.to_owned());
        }
        if let Ok(mut sessions) = self.sessions.write() {
            let removed: Vec<(String, u64)> = sessions
                .iter()
                .filter(|(_, session)| session.user.id == user_id)
                .map(|(token, session)| (token_digest(token), session.expires_unix))
                .collect();
            if let Ok(mut digests) = self.revoked_digests.write() {
                digests.retain(|_, expires| *expires > now);
                digests.extend(removed);
            }
            sessions.retain(|_, session| session.user.id != user_id);
        }
        let _ = self.db.delete_auth_sessions_for_user(user_id).await;
    }

    pub async fn revoke_all_sessions(&self) {
        let now = unix_now();
        if let Ok(mut sessions) = self.sessions.write() {
            let removed: Vec<(String, u64)> = sessions
                .iter()
                .map(|(token, session)| (token_digest(token), session.expires_unix))
                .collect();
            let users: Vec<String> = sessions
                .values()
                .map(|session| session.user.id.clone())
                .collect();
            if let Ok(mut digests) = self.revoked_digests.write() {
                digests.retain(|_, expires| *expires > now);
                digests.extend(removed);
            }
            if let Ok(mut revoked) = self.revoked_users.write() {
                revoked.extend(users);
            }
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

pub(crate) fn session_from_user(
    token: String,
    row: crate::db::UserAuthRow,
    expires_unix: u64,
) -> Session {
    let expires_at = DateTime::<Utc>::from_timestamp(expires_unix as i64, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc3339();
    let permission_set = row.permissions.into_iter().collect::<HashSet<_>>();
    let permissions = {
        let mut values = permission_set.iter().cloned().collect::<Vec<_>>();
        values.sort();
        values
    };
    // BE-012: 使用每权限 scope，不再把最高 scope 赋给全部权限。
    let permission_scopes = if row.permission_scopes.is_empty() {
        permissions
            .iter()
            .map(|permission| (permission.clone(), row.scope.clone()))
            .collect::<BTreeMap<_, _>>()
    } else {
        row.permission_scopes.clone()
    };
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

/// BE-021 dummy bcrypt（cost 12，与真实哈希同量级）。
const DUMMY_BCRYPT_HASH: &str =
    "$2y$12$r1dIE1ws5ZrpWuCEwhg6ZOyn6TxXhqqEH7x3o4UN8skRwXOmLw/KW";

fn token_digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn verify_password(password: &str, encoded: &str) -> bool {
    // BE-021: 不再静默 trim；存量以 trim 后哈希的账号用 trim 回退兼容
    if verify_password_exact(password, encoded) {
        return true;
    }
    let trimmed = password.trim();
    trimmed != password && verify_password_exact(trimmed, encoded)
}

fn verify_password_exact(password: &str, encoded: &str) -> bool {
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

        let session = auth.login("admin", "admin-test-pass", "127.0.0.1").await.unwrap();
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
            .login("admin", "admin-test-pass", "127.0.0.1")
            .await
            .unwrap();
        after_logout
            .change_password(&second, "admin-test-pass", "changed-test-pass")
            .await
            .unwrap();
        let after_change = AuthService::new(database, 24, "test");
        assert!(after_change.validate(&second.token).await.is_none());
    }

    #[tokio::test]
    async fn reset_admin_password_updates_non_builtin_admin() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::connect(directory.path().join("reset.db"))
            .await
            .unwrap();
        let auth = AuthService::new(database.clone(), 24, "test");
        auth.bootstrap_admin(Some("old-admin-pass")).await.unwrap();
        sqlx::query("UPDATE rbac_users SET is_builtin = 0 WHERE username = 'admin'")
            .execute(database.pool())
            .await
            .unwrap();
        let generated = auth
            .reset_admin_password(Some("new-admin-pass"))
            .await
            .unwrap();
        assert_eq!(generated, "new-admin-pass");
        assert!(auth.login("admin", "old-admin-pass", "127.0.0.1").await.is_err());
        auth.login("admin", "new-admin-pass", "127.0.0.1").await.unwrap();
    }

    #[tokio::test]
    async fn reset_unlocks_rate_limit_across_processes_and_reenables_admin() {
        // 2026-12-23：限流原为进程内计数，--reset-admin-password 独立进程
        // 清不掉运行中服务的锁定，重置后新密码仍被拒；禁用态同理。
        let directory = tempfile::tempdir().unwrap();
        let database = Database::connect(directory.path().join("lock.db"))
            .await
            .unwrap();
        let server = AuthService::new(database.clone(), 24, "test");
        server.bootstrap_admin(Some("old-admin-pass")).await.unwrap();
        // 服务进程内 10 次失败触发锁定，正确密码也被拒（RateLimited）。
        for _ in 0..10 {
            assert!(server.login("admin", "wrong-pass-1", "127.0.0.1").await.is_err());
        }
        assert!(matches!(
            server.login("admin", "old-admin-pass", "127.0.0.1").await,
            Err(AuthError::RateLimited)
        ));
        // 独立进程（新 AuthService 实例）重置：清锁 + 重新启用禁用中的 admin。
        sqlx::query("UPDATE rbac_users SET enabled = 0 WHERE username = 'admin'")
            .execute(database.pool())
            .await
            .unwrap();
        let reset_process = AuthService::new(database.clone(), 24, "test");
        reset_process
            .reset_admin_password(Some("new-admin-pass"))
            .await
            .unwrap();
        // 原服务进程立即可用新密码登录（不再被旧锁定/禁用挡住）。
        server.login("admin", "new-admin-pass", "127.0.0.1").await.unwrap();
    }

    #[tokio::test]
    async fn login_rate_limit_is_per_username_and_ip() {
        // 攻击者 IP 猜错密码只锁 (admin, 攻击者IP) 组合，admin 本人
        // 从其他 IP 仍可登录；成功登录只清零本组合计数。
        let directory = tempfile::tempdir().unwrap();
        let database = Database::connect(directory.path().join("ip-lock.db"))
            .await
            .unwrap();
        let auth = AuthService::new(database.clone(), 24, "test");
        auth.bootstrap_admin(Some("admin-test-pass")).await.unwrap();
        let attacker_ip = "203.0.113.9";
        let admin_ip = "198.51.100.7";
        let seed_nine_failures = |ip: &'static str| {
            let database = database.clone();
            async move {
                sqlx::query(
                    "INSERT INTO rbac_login_failures \
                     (username, client_ip, fail_count, window_start, locked_until) \
                     VALUES ('admin', ?, 9, ?, 0) \
                     ON CONFLICT(username, client_ip) DO UPDATE SET \
                     fail_count = 9, window_start = excluded.window_start, \
                     locked_until = 0",
                )
                .bind(ip)
                .bind(unix_now() as i64)
                .execute(database.pool())
                .await
                .unwrap();
            }
        };
        // 成功登录清零本组合：9 次失败后登录成功，记录被清除。
        seed_nine_failures(attacker_ip).await;
        auth.login("admin", "admin-test-pass", attacker_ip)
            .await
            .unwrap();
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM rbac_login_failures \
             WHERE username = 'admin' AND client_ip = ?",
        )
        .bind(attacker_ip)
        .fetch_one(database.pool())
        .await
        .unwrap();
        assert_eq!(remaining, 0, "success must clear its own combination");
        // 再攒满 10 次：该组合锁定，正确密码也 429。
        seed_nine_failures(attacker_ip).await;
        assert!(
            auth.login("admin", "wrong-pass-1", attacker_ip)
                .await
                .is_err()
        );
        assert!(matches!(
            auth.login("admin", "admin-test-pass", attacker_ip).await,
            Err(AuthError::RateLimited)
        ));
        // 不同 IP 不受影响，正确密码可登录；且不替攻击者组合解套。
        auth.login("admin", "admin-test-pass", admin_ip)
            .await
            .unwrap();
        assert!(matches!(
            auth.login("admin", "admin-test-pass", attacker_ip).await,
            Err(AuthError::RateLimited)
        ));
    }

    #[tokio::test]
    async fn legacy_sha256_password_upgrades_to_bcrypt_be048() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::connect(directory.path().join("legacy.db"))
            .await
            .unwrap();
        let auth = AuthService::new(database.clone(), 24, "test");
        auth.bootstrap_admin(Some("admin-test-pass")).await.unwrap();
        // 构造旧 sha256$salt$hash 口令并写入 admin。
        let salt = [7u8; 8];
        let mut hasher = Sha256::new();
        hasher.update(salt);
        hasher.update(b"legacy-pass-1");
        let legacy = format!(
            "sha256${}${}",
            hex::encode(salt),
            hex::encode(hasher.finalize())
        );
        sqlx::query("UPDATE rbac_users SET password_hash = ? WHERE username = 'admin'")
            .bind(&legacy)
            .execute(database.pool())
            .await
            .unwrap();
        assert!(auth.login("admin", "wrong-pass-1", "127.0.0.1").await.is_err());
        auth.login("admin", "legacy-pass-1", "127.0.0.1").await.unwrap();
        let stored: String =
            sqlx::query_scalar("SELECT password_hash FROM rbac_users WHERE username = 'admin'")
                .fetch_one(database.pool())
                .await
                .unwrap();
        assert!(stored.starts_with("$2"), "upgraded hash: {stored}");
        // 升级后仍可登录。
        auth.login("admin", "legacy-pass-1", "127.0.0.1").await.unwrap();
    }

    #[test]
    fn dummy_bcrypt_hash_is_valid_and_uses_cost_12() {
        let hash = DUMMY_BCRYPT_HASH;
        assert_eq!(hash.len(), 60);
        assert!(!bcrypt::verify("wrong-pass-1", hash).expect("dummy hash must verify"));
    }
}
