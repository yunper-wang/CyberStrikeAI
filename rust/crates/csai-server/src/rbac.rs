use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::auth::ALL_PERMISSIONS;
use crate::db::{Database, DatabaseError, sqlite_time_now};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RbacRole {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub scope: String,
    pub is_system: bool,
    pub permissions: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RbacUser {
    pub id: String,
    pub username: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    pub enabled: bool,
    pub is_builtin: bool,
    pub roles: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RbacAssignment {
    pub id: String,
    pub user_id: String,
    pub resource_type: String,
    pub resource_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RbacResource {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub resource_type: String,
}

pub fn permission_catalog() -> BTreeMap<&'static str, &'static str> {
    ALL_PERMISSIONS
        .iter()
        .map(|permission| (*permission, *permission))
        .collect()
}

impl Database {
    pub async fn list_rbac_roles(&self) -> Result<Vec<RbacRole>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, name, description, scope, is_system, created_at, updated_at
            FROM rbac_roles
            ORDER BY is_system DESC, name ASC
            "#,
        )
        .fetch_all(self.pool())
        .await?;
        let mut roles = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("id");
            let permissions = sqlx::query_scalar::<_, String>(
                "SELECT permission_key FROM rbac_role_permissions WHERE role_id = ? ORDER BY permission_key",
            )
            .bind(&id)
            .fetch_all(self.pool())
            .await?;
            roles.push(RbacRole {
                id,
                name: row.get("name"),
                description: row
                    .get::<Option<String>, _>("description")
                    .unwrap_or_default(),
                scope: row.get("scope"),
                is_system: row.get::<i64, _>("is_system") != 0,
                permissions,
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
            });
        }
        Ok(roles)
    }

    pub async fn get_rbac_role(&self, id: &str) -> Result<Option<RbacRole>, DatabaseError> {
        let Some(row) = sqlx::query(
            r#"
            SELECT id, name, description, scope, is_system, created_at, updated_at
            FROM rbac_roles WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?
        else {
            return Ok(None);
        };
        let permissions = sqlx::query_scalar::<_, String>(
            "SELECT permission_key FROM rbac_role_permissions WHERE role_id = ? ORDER BY permission_key",
        )
        .bind(id)
        .fetch_all(self.pool())
        .await?;
        Ok(Some(RbacRole {
            id: row.get("id"),
            name: row.get("name"),
            description: row
                .get::<Option<String>, _>("description")
                .unwrap_or_default(),
            scope: row.get("scope"),
            is_system: row.get::<i64, _>("is_system") != 0,
            permissions,
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }))
    }

    pub async fn create_rbac_role(
        &self,
        name: &str,
        description: &str,
        scope: &str,
        permissions: &[String],
    ) -> Result<RbacRole, DatabaseError> {
        let name = validate_role_name(name)?;
        let scope = validate_scope(scope)?;
        let permissions = validate_permissions(permissions)?;
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            INSERT INTO rbac_roles
                (id, name, description, scope, is_system, created_at, updated_at)
            VALUES (?, ?, ?, ?, 0, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(name)
        .bind(description.trim())
        .bind(scope)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(map_unique("role name already exists"))?;
        for permission in permissions {
            sqlx::query(
                r#"
                INSERT INTO rbac_role_permissions (role_id, permission_key, created_at)
                VALUES (?, ?, ?)
                "#,
            )
            .bind(&id)
            .bind(permission)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        self.get_rbac_role(&id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("created role not found".into()))
    }

    pub async fn update_rbac_role(
        &self,
        id: &str,
        name: &str,
        description: &str,
        scope: &str,
        permissions: &[String],
    ) -> Result<RbacRole, DatabaseError> {
        let current = self
            .get_rbac_role(id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("role not found".into()))?;
        if current.is_system {
            return Err(DatabaseError::Invalid(
                "system role cannot be modified".into(),
            ));
        }
        let name = validate_role_name(name)?;
        let scope = validate_scope(scope)?;
        let permissions = validate_permissions(permissions)?;
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            UPDATE rbac_roles
            SET name = ?, description = ?, scope = ?, updated_at = ?
            WHERE id = ? AND is_system = 0
            "#,
        )
        .bind(name)
        .bind(description.trim())
        .bind(scope)
        .bind(&now)
        .bind(id)
        .execute(&mut *transaction)
        .await
        .map_err(map_unique("role name already exists"))?;
        sqlx::query("DELETE FROM rbac_role_permissions WHERE role_id = ?")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        for permission in permissions {
            sqlx::query(
                r#"
                INSERT INTO rbac_role_permissions (role_id, permission_key, created_at)
                VALUES (?, ?, ?)
                "#,
            )
            .bind(id)
            .bind(permission)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        self.get_rbac_role(id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("role not found".into()))
    }

    pub async fn delete_rbac_role(&self, id: &str) -> Result<(), DatabaseError> {
        let result = sqlx::query("DELETE FROM rbac_roles WHERE id = ? AND is_system = 0")
            .bind(id)
            .execute(self.pool())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DatabaseError::Invalid(
                "system role cannot be deleted".into(),
            ));
        }
        Ok(())
    }

    pub async fn list_rbac_users(&self) -> Result<Vec<RbacUser>, DatabaseError> {
        let rows = sqlx::query(
            r#"
            SELECT id, username, display_name, enabled, is_builtin, created_at, updated_at
            FROM rbac_users ORDER BY username ASC
            "#,
        )
        .fetch_all(self.pool())
        .await?;
        let mut users = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("id");
            let roles = sqlx::query_scalar::<_, String>(
                "SELECT role_id FROM rbac_user_roles WHERE user_id = ? ORDER BY role_id",
            )
            .bind(&id)
            .fetch_all(self.pool())
            .await?;
            users.push(RbacUser {
                id,
                username: row.get("username"),
                display_name: row
                    .get::<Option<String>, _>("display_name")
                    .unwrap_or_default(),
                enabled: row.get::<i64, _>("enabled") != 0,
                is_builtin: row.get::<i64, _>("is_builtin") != 0,
                roles,
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
            });
        }
        Ok(users)
    }

    pub async fn get_rbac_user(&self, id: &str) -> Result<Option<RbacUser>, DatabaseError> {
        let Some(row) = sqlx::query(
            r#"
            SELECT id, username, display_name, enabled, is_builtin, created_at, updated_at
            FROM rbac_users WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?
        else {
            return Ok(None);
        };
        let roles = sqlx::query_scalar::<_, String>(
            "SELECT role_id FROM rbac_user_roles WHERE user_id = ? ORDER BY role_id",
        )
        .bind(id)
        .fetch_all(self.pool())
        .await?;
        Ok(Some(RbacUser {
            id: row.get("id"),
            username: row.get("username"),
            display_name: row
                .get::<Option<String>, _>("display_name")
                .unwrap_or_default(),
            enabled: row.get::<i64, _>("enabled") != 0,
            is_builtin: row.get::<i64, _>("is_builtin") != 0,
            roles,
            created_at: row.get("created_at"),
            updated_at: row.get("updated_at"),
        }))
    }

    pub async fn create_rbac_user(
        &self,
        username: &str,
        display_name: &str,
        password_hash: &str,
        enabled: bool,
        roles: &[String],
    ) -> Result<RbacUser, DatabaseError> {
        let username = username.trim().to_ascii_lowercase();
        if username.is_empty() || username.chars().count() > 64 {
            return Err(DatabaseError::Invalid(
                "username must contain 1-64 characters".into(),
            ));
        }
        let roles = self.validate_role_ids(roles).await?;
        let id = Uuid::new_v4().to_string();
        let now = sqlite_time_now();
        let display_name = display_name.trim();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            INSERT INTO rbac_users
                (id, username, display_name, password_hash, enabled, is_builtin, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, 0, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(&username)
        .bind(display_name)
        .bind(password_hash)
        .bind(i64::from(enabled))
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(map_unique("username already exists"))?;
        for role in roles {
            sqlx::query(
                "INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES (?, ?, ?)",
            )
            .bind(&id)
            .bind(role)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        self.get_rbac_user(&id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("created user not found".into()))
    }

    pub async fn update_rbac_user(
        &self,
        id: &str,
        display_name: &str,
        enabled: Option<bool>,
        roles: Option<&[String]>,
    ) -> Result<RbacUser, DatabaseError> {
        let current = self
            .get_rbac_user(id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("user not found".into()))?;
        if current.is_builtin && enabled == Some(false) {
            return Err(DatabaseError::Invalid(
                "built-in administrator cannot be disabled".into(),
            ));
        }
        let roles = match roles {
            Some(roles) => Some(self.validate_role_ids(roles).await?),
            None => None,
        };
        let now = sqlite_time_now();
        let mut transaction = self.pool().begin().await?;
        sqlx::query(
            r#"
            UPDATE rbac_users
            SET display_name = ?, enabled = COALESCE(?, enabled), updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(display_name.trim())
        .bind(enabled.map(i64::from))
        .bind(&now)
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        if let Some(roles) = roles {
            sqlx::query("DELETE FROM rbac_user_roles WHERE user_id = ?")
                .bind(id)
                .execute(&mut *transaction)
                .await?;
            for role in roles {
                sqlx::query(
                    "INSERT INTO rbac_user_roles (user_id, role_id, created_at) VALUES (?, ?, ?)",
                )
                .bind(id)
                .bind(role)
                .bind(&now)
                .execute(&mut *transaction)
                .await?;
            }
        }
        transaction.commit().await?;
        self.get_rbac_user(id)
            .await?
            .ok_or_else(|| DatabaseError::Invalid("user not found".into()))
    }

    pub async fn delete_rbac_user(&self, id: &str) -> Result<(), DatabaseError> {
        let result = sqlx::query("DELETE FROM rbac_users WHERE id = ? AND is_builtin = 0")
            .bind(id)
            .execute(self.pool())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DatabaseError::Invalid(
                "built-in administrator cannot be deleted".into(),
            ));
        }
        Ok(())
    }

    pub async fn list_rbac_assignments(
        &self,
        user_id: &str,
    ) -> Result<Vec<RbacAssignment>, DatabaseError> {
        let rows = if user_id.trim().is_empty() {
            sqlx::query(
                r#"
                SELECT id, user_id, resource_type, resource_id, created_at
                FROM rbac_resource_assignments ORDER BY created_at DESC
                "#,
            )
            .fetch_all(self.pool())
            .await?
        } else {
            sqlx::query(
                r#"
                SELECT id, user_id, resource_type, resource_id, created_at
                FROM rbac_resource_assignments
                WHERE user_id = ? ORDER BY created_at DESC
                "#,
            )
            .bind(user_id.trim())
            .fetch_all(self.pool())
            .await?
        };
        Ok(rows
            .iter()
            .map(|row| RbacAssignment {
                id: row.get("id"),
                user_id: row.get("user_id"),
                resource_type: row.get("resource_type"),
                resource_id: row.get("resource_id"),
                created_at: row.get("created_at"),
            })
            .collect())
    }

    pub async fn assign_rbac_resources(
        &self,
        user_id: &str,
        resource_type: &str,
        resource_ids: &[String],
        auto_detect: bool,
    ) -> Result<(u64, BTreeMap<String, String>), DatabaseError> {
        if self.get_rbac_user(user_id).await?.is_none() {
            return Err(DatabaseError::Invalid("user not found".into()));
        }
        let ids = resource_ids
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .collect::<BTreeSet<_>>();
        if ids.is_empty() {
            return Err(DatabaseError::Invalid(
                "at least one resource id is required".into(),
            ));
        }
        let now = sqlite_time_now();
        let mut created = 0u64;
        let mut effective_types = BTreeMap::new();
        for resource_id in ids {
            let resource_type = if auto_detect {
                let detected_type = self.detect_resource_type(resource_id).await?;
                if detected_type.is_none() {
                    continue;
                }
                detected_type.unwrap().to_owned()
            } else {
                validate_resource_type(resource_type)?;
                resource_type.to_owned()
            };
            let result = sqlx::query(
                r#"
                INSERT OR IGNORE INTO rbac_resource_assignments
                    (id, user_id, resource_type, resource_id, created_at)
                VALUES (?, ?, ?, ?, ?)
                "#,
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id)
            .bind(&resource_type)
            .bind(resource_id)
            .bind(&now)
            .execute(self.pool())
            .await?;
            if result.rows_affected() > 0 {
                created += 1;
            }
            effective_types.insert(resource_id.to_owned(), resource_type);
        }
        Ok((
            created,
            if auto_detect {
                effective_types
            } else {
                BTreeMap::new()
            },
        ))
    }

    pub async fn delete_rbac_assignment(&self, id: &str) -> Result<RbacAssignment, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT id, user_id, resource_type, resource_id, created_at
            FROM rbac_resource_assignments WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?
        .ok_or_else(|| DatabaseError::Invalid("resource assignment not found".into()))?;
        let assignment = RbacAssignment {
            id: row.get("id"),
            user_id: row.get("user_id"),
            resource_type: row.get("resource_type"),
            resource_id: row.get("resource_id"),
            created_at: row.get("created_at"),
        };
        sqlx::query("DELETE FROM rbac_resource_assignments WHERE id = ?")
            .bind(id)
            .execute(self.pool())
            .await?;
        Ok(assignment)
    }

    pub async fn list_rbac_resources(
        &self,
        resource_type: &str,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<RbacResource>, i64), DatabaseError> {
        let resource_type = resource_type.trim();
        let query = query.trim();
        let pattern = format!("%{}%", crate::db::escape_like(query));
        let rows = match resource_type {
            "" => sqlx::query(
                r#"
                SELECT id, name AS label, '' AS detail, 'project' AS resource_type
                FROM projects WHERE name LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\'
                UNION ALL
                SELECT id, title AS label, '' AS detail, 'conversation' AS resource_type
                FROM conversations WHERE title LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\'
                UNION ALL
                SELECT id, host AS label, COALESCE(ip, '') AS detail, 'asset' AS resource_type
                FROM assets WHERE host LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\'
                UNION ALL
                SELECT id, title AS label, COALESCE(target, '') AS detail, 'vulnerability' AS resource_type
                FROM vulnerabilities WHERE title LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\'
                UNION ALL
                SELECT id, name AS label, '' AS detail, 'workflow' AS resource_type
                FROM workflow_definitions WHERE name LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\'
                ORDER BY label COLLATE NOCASE LIMIT ? OFFSET ?
                "#,
            )
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(&pattern)
            .bind(limit + 1)
            .bind(offset)
            .fetch_all(self.pool())
            .await?,
            "project" | "conversation" | "asset" | "vulnerability" | "workflow" => {
                let (table, label, detail) = match resource_type {
                    "project" => ("projects", "name", "''"),
                    "conversation" => ("conversations", "title", "''"),
                    "asset" => ("assets", "host", "COALESCE(ip, '')"),
                    "vulnerability" => ("vulnerabilities", "title", "COALESCE(target, '')"),
                    _ => ("workflow_definitions", "name", "''"),
                };
                let sql = format!(
                    "SELECT id, {label} AS label, {detail} AS detail, ? AS resource_type \
                     FROM {table} WHERE {label} LIKE ? ESCAPE '\\' OR id LIKE ? ESCAPE '\\' \
                     ORDER BY {label} COLLATE NOCASE LIMIT ? OFFSET ?"
                );
                sqlx::query(&sql)
                    .bind(resource_type)
                    .bind(&pattern)
                    .bind(&pattern)
                    .bind(limit + 1)
                    .bind(offset)
                    .fetch_all(self.pool())
                    .await?
            }
            _ => {
                return Err(DatabaseError::Invalid(format!(
                    "unsupported resource type: {resource_type}"
                )));
            }
        };
        let resources = rows
            .iter()
            .map(|row| RbacResource {
                id: row.get("id"),
                label: row.get::<Option<String>, _>("label").unwrap_or_default(),
                detail: row.get::<Option<String>, _>("detail").unwrap_or_default(),
                resource_type: row.get("resource_type"),
            })
            .collect::<Vec<_>>();
        let total = self.count_rbac_resources(resource_type, query).await?;
        Ok((resources, total))
    }

    async fn count_rbac_resources(
        &self,
        resource_type: &str,
        query: &str,
    ) -> Result<i64, DatabaseError> {
        let pattern = format!("%{}%", crate::db::escape_like(query));
        let count = match resource_type {
            "" => {
                sqlx::query_scalar(
                    r#"
                SELECT
                    (SELECT COUNT(*) FROM projects WHERE name LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\') +
                    (SELECT COUNT(*) FROM conversations WHERE title LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\') +
                    (SELECT COUNT(*) FROM assets WHERE host LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\') +
                    (SELECT COUNT(*) FROM vulnerabilities WHERE title LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\') +
                    (SELECT COUNT(*) FROM workflow_definitions WHERE name LIKE ? ESCAPE '\' OR id LIKE ? ESCAPE '\')
                "#,
                )
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .bind(&pattern)
                .fetch_one(self.pool())
                .await?
            }
            "project" => count_table(self, "projects", "name", &pattern).await?,
            "conversation" => count_table(self, "conversations", "title", &pattern).await?,
            "asset" => count_table(self, "assets", "host", &pattern).await?,
            "vulnerability" => count_table(self, "vulnerabilities", "title", &pattern).await?,
            "workflow" => count_table(self, "workflow_definitions", "name", &pattern).await?,
            _ => {
                return Err(DatabaseError::Invalid(format!(
                    "unsupported resource type: {resource_type}"
                )));
            }
        };
        Ok(count)
    }

    async fn validate_role_ids(&self, roles: &[String]) -> Result<Vec<String>, DatabaseError> {
        let mut normalized = Vec::new();
        for role in roles {
            let role = role.trim();
            if role.is_empty() || normalized.iter().any(|value| value == role) {
                continue;
            }
            let exists: i64 =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rbac_roles WHERE id = ?)")
                    .bind(role)
                    .fetch_one(self.pool())
                    .await?;
            if exists == 0 {
                return Err(DatabaseError::Invalid(format!("unknown role: {role}")));
            }
            normalized.push(role.to_owned());
        }
        Ok(normalized)
    }

    async fn detect_resource_type(&self, id: &str) -> Result<Option<&'static str>, DatabaseError> {
        let found = sqlx::query_scalar::<_, String>(
            r#"
            SELECT resource_type FROM (
                SELECT 'project' AS resource_type FROM projects WHERE id = ?
                UNION ALL SELECT 'conversation' FROM conversations WHERE id = ?
                UNION ALL SELECT 'asset' FROM assets WHERE id = ?
                UNION ALL SELECT 'vulnerability' FROM vulnerabilities WHERE id = ?
                UNION ALL SELECT 'workflow' FROM workflow_definitions WHERE id = ?
            ) LIMIT 1
            "#,
        )
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(found.and_then(|value| match value.as_str() {
            "project" => Some("project"),
            "conversation" => Some("conversation"),
            "asset" => Some("asset"),
            "vulnerability" => Some("vulnerability"),
            "workflow" => Some("workflow"),
            _ => None,
        }))
    }
}

async fn count_table(
    database: &Database,
    table: &str,
    label: &str,
    pattern: &str,
) -> Result<i64, DatabaseError> {
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE {label} LIKE ? ESCAPE '\\' OR id LIKE ? ESCAPE '\\'");
    Ok(sqlx::query_scalar(&sql)
        .bind(pattern)
        .bind(pattern)
        .fetch_one(database.pool())
        .await?)
}

fn validate_role_name(value: &str) -> Result<&str, DatabaseError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 64 {
        Err(DatabaseError::Invalid(
            "role name must contain 1-64 characters".into(),
        ))
    } else {
        Ok(value)
    }
}

fn validate_scope(value: &str) -> Result<&'static str, DatabaseError> {
    // 空值沿用历史默认 assigned；非空未知值显式报错，不再静默降级，
    // 避免调用方以为设置了某种数据范围实际却落成另一种。
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "assigned" => Ok("assigned"),
        "all" => Ok("all"),
        "own" => Ok("own"),
        other => Err(DatabaseError::Invalid(format!(
            "scope must be all, assigned or own, got: {other}"
        ))),
    }
}

fn validate_permissions(values: &[String]) -> Result<Vec<String>, DatabaseError> {
    let mut permissions = BTreeSet::new();
    for value in values {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if !ALL_PERMISSIONS.contains(&value) {
            return Err(DatabaseError::Invalid(format!(
                "unknown permission: {value}"
            )));
        }
        permissions.insert(value.to_owned());
    }
    Ok(permissions.into_iter().collect())
}

fn validate_resource_type(value: &str) -> Result<(), DatabaseError> {
    match value.trim() {
        "project" | "conversation" | "asset" | "vulnerability" | "workflow" => Ok(()),
        _ => Err(DatabaseError::Invalid(format!(
            "unsupported resource type: {value}"
        ))),
    }
}

fn map_unique(message: &'static str) -> impl FnOnce(sqlx::Error) -> DatabaseError {
    move |error| {
        if error
            .as_database_error()
            .is_some_and(|database_error| database_error.is_unique_violation())
        {
            DatabaseError::Invalid(message.into())
        } else {
            DatabaseError::Sqlx(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::validate_scope;

    #[test]
    fn validate_scope_rejects_unknown_values() {
        assert_eq!(validate_scope("all").unwrap(), "all");
        assert_eq!(validate_scope(" assigned ").unwrap(), "assigned");
        assert_eq!(validate_scope("OWN").unwrap(), "own");
        assert_eq!(validate_scope("").unwrap(), "assigned");
        assert!(validate_scope("everything").is_err());
        assert!(validate_scope("admin").is_err());
    }
}
