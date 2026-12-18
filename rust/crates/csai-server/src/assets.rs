use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

use crate::db::{sqlite_time_now, Database, DatabaseError};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Asset {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub port: i64,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub province: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub responsible_person: String,
    #[serde(default)]
    pub department: String,
    #[serde(default)]
    pub business_system: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub criticality: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_query: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub first_seen_at: String,
    #[serde(default)]
    pub last_seen_at: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_scan_conversation_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_scan_queue_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_scan_task_id: String,
    #[serde(default)]
    pub vulnerability_count: i64,
    #[serde(default)]
    pub risk_level: String,
}

#[derive(Debug, Clone, Default)]
pub struct AssetFilter {
    pub q: String,
    pub status: String,
    pub protocol: String,
    pub project_id: String,
    pub project_unassigned: bool,
    pub source: String,
    pub tag: String,
    pub risk_level: String,
    pub host: String,
    pub ip: String,
    pub domain: String,
    pub port: Option<i64>,
    pub sort_by: String,
    pub sort_order: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AssetImportResult {
    pub created: i64,
    pub updated: i64,
    pub skipped: i64,
}

#[derive(Debug, Clone, Default)]
pub struct AssetBulkPatch {
    pub status: Option<String>,
    pub responsible_person: Option<String>,
    pub department: Option<String>,
    pub business_system: Option<String>,
    pub environment: Option<String>,
    pub criticality: Option<String>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
}

impl Database {
    #[allow(clippy::too_many_arguments)]
    pub async fn list_assets(
        &self,
        user_id: &str,
        scope: &str,
        limit: i64,
        offset: i64,
        filter: &AssetFilter,
    ) -> Result<(Vec<Asset>, i64), DatabaseError> {
        let pattern = format!("%{}%", filter.q);
        let tag_pattern = format!("%\"{}\"%", filter.tag);
        let host = format!("%{}%", filter.host);
        let ip = format!("%{}%", filter.ip);
        let domain = format!("%{}%", filter.domain);
        let port = filter.port.unwrap_or(-1);
        let rows = sqlx::query(
            r#"
            SELECT a.*, COALESCE(p.name, '') AS project_name
            FROM assets a
            LEFT JOIN projects p ON p.id = a.project_id
            WHERE (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p2
                                    WHERE p2.id = a.project_id AND p2.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
              AND (? = '' OR LOWER(a.host) LIKE LOWER(?)
                   OR LOWER(a.ip) LIKE LOWER(?)
                   OR LOWER(a.domain) LIKE LOWER(?)
                   OR LOWER(a.title) LIKE LOWER(?)
                   OR LOWER(a.business_system) LIKE LOWER(?))
              AND (? = '' OR a.status = ?)
              AND (? = '' OR a.protocol = ?)
              AND (? = '' OR COALESCE(a.project_id, '') = ?)
              AND (? = 0 OR COALESCE(a.project_id, '') = '')
              AND (? = '' OR a.source = ?)
              AND (? = '' OR a.tags_json LIKE ?)
              AND (? = '' OR a.risk_level = ?)
              AND (? = '' OR LOWER(a.host) LIKE LOWER(?))
              AND (? = '' OR LOWER(a.ip) LIKE LOWER(?))
              AND (? = '' OR LOWER(a.domain) LIKE LOWER(?))
              AND (? < 0 OR a.port = ?)
            ORDER BY
                CASE WHEN ? = 'risk_score' AND ? = 'asc' THEN a.risk_score END ASC,
                CASE WHEN ? = 'risk_score' AND ? != 'asc' THEN a.risk_score END DESC,
                CASE WHEN ? = 'first_seen_at' AND ? = 'asc' THEN a.first_seen_at END ASC,
                CASE WHEN ? = 'first_seen_at' AND ? != 'asc' THEN a.first_seen_at END DESC,
                CASE WHEN ? = 'updated_at' AND ? != 'asc' THEN a.updated_at END DESC,
                CASE WHEN ? NOT IN ('risk_score','first_seen_at','updated_at') AND ? != 'asc'
                     THEN a.last_seen_at END DESC,
                a.created_at DESC
            LIMIT ? OFFSET ?
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(&filter.q)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&filter.status)
        .bind(&filter.status)
        .bind(&filter.protocol)
        .bind(&filter.protocol)
        .bind(&filter.project_id)
        .bind(&filter.project_id)
        .bind(i64::from(filter.project_unassigned))
        .bind(&filter.source)
        .bind(&filter.source)
        .bind(&filter.tag)
        .bind(&tag_pattern)
        .bind(&filter.risk_level)
        .bind(&filter.risk_level)
        .bind(&filter.host)
        .bind(&host)
        .bind(&filter.ip)
        .bind(&ip)
        .bind(&filter.domain)
        .bind(&domain)
        .bind(port)
        .bind(port)
        .bind(&filter.sort_by)
        .bind(&filter.sort_order)
        .bind(&filter.sort_by)
        .bind(&filter.sort_order)
        .bind(&filter.sort_by)
        .bind(&filter.sort_order)
        .bind(&filter.sort_by)
        .bind(&filter.sort_order)
        .bind(&filter.sort_by)
        .bind(&filter.sort_order)
        .bind(&filter.sort_by)
        .bind(&filter.sort_order)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool())
        .await?;
        let total = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT COUNT(*)
            FROM assets a
            WHERE (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p2
                                    WHERE p2.id = a.project_id AND p2.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
              AND (? = '' OR LOWER(a.host) LIKE LOWER(?)
                   OR LOWER(a.ip) LIKE LOWER(?)
                   OR LOWER(a.domain) LIKE LOWER(?)
                   OR LOWER(a.title) LIKE LOWER(?)
                   OR LOWER(a.business_system) LIKE LOWER(?))
              AND (? = '' OR a.status = ?)
              AND (? = '' OR a.protocol = ?)
              AND (? = '' OR COALESCE(a.project_id, '') = ?)
              AND (? = 0 OR COALESCE(a.project_id, '') = '')
              AND (? = '' OR a.source = ?)
              AND (? = '' OR a.tags_json LIKE ?)
              AND (? = '' OR a.risk_level = ?)
              AND (? = '' OR LOWER(a.host) LIKE LOWER(?))
              AND (? = '' OR LOWER(a.ip) LIKE LOWER(?))
              AND (? = '' OR LOWER(a.domain) LIKE LOWER(?))
              AND (? < 0 OR a.port = ?)
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(&filter.q)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .bind(&filter.status)
        .bind(&filter.status)
        .bind(&filter.protocol)
        .bind(&filter.protocol)
        .bind(&filter.project_id)
        .bind(&filter.project_id)
        .bind(i64::from(filter.project_unassigned))
        .bind(&filter.source)
        .bind(&filter.source)
        .bind(&filter.tag)
        .bind(&tag_pattern)
        .bind(&filter.risk_level)
        .bind(&filter.risk_level)
        .bind(&filter.host)
        .bind(&host)
        .bind(&filter.ip)
        .bind(&ip)
        .bind(&filter.domain)
        .bind(&domain)
        .bind(port)
        .bind(port)
        .fetch_one(self.pool())
        .await?;
        Ok((
            rows.into_iter().map(asset_from_row).collect(),
            total,
        ))
    }

    pub async fn get_asset(
        &self,
        id: &str,
        user_id: &str,
        scope: &str,
    ) -> Result<Option<Asset>, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT a.*, COALESCE(p.name, '') AS project_name
            FROM assets a
            LEFT JOIN projects p ON p.id = a.project_id
            WHERE a.id = ?
              AND (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p2
                                    WHERE p2.id = a.project_id AND p2.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
            "#,
        )
        .bind(id)
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(asset_from_row))
    }

    pub async fn upsert_assets(
        &self,
        owner_user_id: &str,
        assets: Vec<Asset>,
        source: &str,
        source_query: &str,
    ) -> Result<AssetImportResult, DatabaseError> {
        if assets.is_empty() || assets.len() > 100_000 {
            return Err(DatabaseError::Invalid(
                "assets count must be between 1 and 100000".into(),
            ));
        }
        let mut result = AssetImportResult::default();
        let now = sqlite_time_now();
        for mut asset in assets {
            normalize_asset(&mut asset);
            if asset.host.is_empty() && asset.ip.is_empty() && asset.domain.is_empty() {
                result.skipped += 1;
                continue;
            }
            if asset.source.is_empty() {
                asset.source = source.trim().to_owned();
            }
            if asset.source_query.is_empty() {
                asset.source_query = source_query.trim().to_owned();
            }
            let dedup_key = asset_dedup_key(&asset);
            let existing_id = sqlx::query_scalar::<_, String>(
                "SELECT id FROM assets WHERE dedup_key = ?",
            )
            .bind(&dedup_key)
            .fetch_optional(self.pool())
            .await?;
            if let Some(id) = existing_id {
                let updated = sqlx::query(
                    r#"
                    UPDATE assets
                    SET project_id = COALESCE(NULLIF(project_id, ''), NULLIF(?, '')),
                        host = CASE WHEN ? != '' THEN ? ELSE host END,
                        ip = CASE WHEN ? != '' THEN ? ELSE ip END,
                        port = CASE WHEN ? > 0 THEN ? ELSE port END,
                        domain = CASE WHEN ? != '' THEN ? ELSE domain END,
                        protocol = CASE WHEN ? != '' THEN ? ELSE protocol END,
                        title = CASE WHEN ? != '' THEN ? ELSE title END,
                        server = CASE WHEN ? != '' THEN ? ELSE server END,
                        country = CASE WHEN ? != '' THEN ? ELSE country END,
                        province = CASE WHEN ? != '' THEN ? ELSE province END,
                        city = CASE WHEN ? != '' THEN ? ELSE city END,
                        responsible_person = CASE WHEN ? != '' THEN ? ELSE responsible_person END,
                        department = CASE WHEN ? != '' THEN ? ELSE department END,
                        business_system = CASE WHEN ? != '' THEN ? ELSE business_system END,
                        environment = CASE WHEN ? != '' THEN ? ELSE environment END,
                        criticality = CASE WHEN ? != '' THEN ? ELSE criticality END,
                        source = CASE WHEN ? != '' THEN ? ELSE source END,
                        source_query = CASE WHEN ? != '' THEN ? ELSE source_query END,
                        status = CASE WHEN ? != '' THEN ? ELSE status END,
                        tags_json = CASE WHEN ? != '[]' THEN ? ELSE tags_json END,
                        last_seen_at = ?, updated_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(&asset.project_id)
                .bind(&asset.host)
                .bind(&asset.host)
                .bind(&asset.ip)
                .bind(&asset.ip)
                .bind(asset.port)
                .bind(asset.port)
                .bind(&asset.domain)
                .bind(&asset.domain)
                .bind(&asset.protocol)
                .bind(&asset.protocol)
                .bind(&asset.title)
                .bind(&asset.title)
                .bind(&asset.server)
                .bind(&asset.server)
                .bind(&asset.country)
                .bind(&asset.country)
                .bind(&asset.province)
                .bind(&asset.province)
                .bind(&asset.city)
                .bind(&asset.city)
                .bind(&asset.responsible_person)
                .bind(&asset.responsible_person)
                .bind(&asset.department)
                .bind(&asset.department)
                .bind(&asset.business_system)
                .bind(&asset.business_system)
                .bind(&asset.environment)
                .bind(&asset.environment)
                .bind(&asset.criticality)
                .bind(&asset.criticality)
                .bind(&asset.source)
                .bind(&asset.source)
                .bind(&asset.source_query)
                .bind(&asset.source_query)
                .bind(&asset.status)
                .bind(&asset.status)
                .bind(json!(asset.tags).to_string())
                .bind(json!(asset.tags).to_string())
                .bind(&now)
                .bind(&now)
                .bind(&id)
                .execute(self.pool())
                .await?;
                if updated.rows_affected() > 0 {
                    result.updated += 1;
                } else {
                    result.skipped += 1;
                }
                continue;
            }
            let id = Uuid::new_v4().to_string();
            let tags = json!(asset.tags).to_string();
            sqlx::query(
                r#"
                INSERT INTO assets
                    (id, dedup_key, project_id, host, ip, port, domain, protocol,
                     title, server, country, province, city, responsible_person,
                     department, business_system, environment, criticality, source,
                     source_query, status, tags_json, first_seen_at, last_seen_at,
                     created_at, updated_at, owner_user_id)
                VALUES (?, ?, NULLIF(?, ''), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                        ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&id)
            .bind(&dedup_key)
            .bind(&asset.project_id)
            .bind(&asset.host)
            .bind(&asset.ip)
            .bind(asset.port)
            .bind(&asset.domain)
            .bind(&asset.protocol)
            .bind(&asset.title)
            .bind(&asset.server)
            .bind(&asset.country)
            .bind(&asset.province)
            .bind(&asset.city)
            .bind(&asset.responsible_person)
            .bind(&asset.department)
            .bind(&asset.business_system)
            .bind(&asset.environment)
            .bind(&asset.criticality)
            .bind(&asset.source)
            .bind(&asset.source_query)
            .bind(&asset.status)
            .bind(&tags)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(owner_user_id)
            .execute(self.pool())
            .await?;
            result.created += 1;
        }
        Ok(result)
    }

    pub async fn update_asset(
        &self,
        id: &str,
        mut asset: Asset,
        user_id: &str,
        scope: &str,
    ) -> Result<Option<Asset>, DatabaseError> {
        if self.get_asset(id, user_id, scope).await?.is_none() {
            return Ok(None);
        }
        normalize_asset(&mut asset);
        let now = sqlite_time_now();
        sqlx::query(
            r#"
            UPDATE assets
            SET project_id = NULLIF(?, ''), host = ?, ip = ?, port = ?, domain = ?,
                protocol = ?, title = ?, server = ?, country = ?, province = ?, city = ?,
                responsible_person = ?, department = ?, business_system = ?,
                environment = ?, criticality = ?, source = ?, source_query = ?,
                status = ?, tags_json = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&asset.project_id)
        .bind(&asset.host)
        .bind(&asset.ip)
        .bind(asset.port)
        .bind(&asset.domain)
        .bind(&asset.protocol)
        .bind(&asset.title)
        .bind(&asset.server)
        .bind(&asset.country)
        .bind(&asset.province)
        .bind(&asset.city)
        .bind(&asset.responsible_person)
        .bind(&asset.department)
        .bind(&asset.business_system)
        .bind(&asset.environment)
        .bind(&asset.criticality)
        .bind(&asset.source)
        .bind(&asset.source_query)
        .bind(&asset.status)
        .bind(json!(asset.tags).to_string())
        .bind(now)
        .bind(id)
        .execute(self.pool())
        .await?;
        self.get_asset(id, user_id, scope).await
    }

    pub async fn bulk_update_assets(
        &self,
        ids: &[String],
        patch: &AssetBulkPatch,
        user_id: &str,
        scope: &str,
    ) -> Result<i64, DatabaseError> {
        let mut updated = 0;
        let now = sqlite_time_now();
        for id in ids {
            let Some(mut asset) = self.get_asset(id, user_id, scope).await? else {
                continue;
            };
            if let Some(value) = &patch.status {
                asset.status = value.trim().to_ascii_lowercase();
            }
            if let Some(value) = &patch.responsible_person {
                asset.responsible_person = value.trim().to_owned();
            }
            if let Some(value) = &patch.department {
                asset.department = value.trim().to_owned();
            }
            if let Some(value) = &patch.business_system {
                asset.business_system = value.trim().to_owned();
            }
            if let Some(value) = &patch.environment {
                asset.environment = value.trim().to_ascii_lowercase();
            }
            if let Some(value) = &patch.criticality {
                asset.criticality = value.trim().to_ascii_lowercase();
            }
            asset
                .tags
                .retain(|tag| !patch.remove_tags.iter().any(|removed| removed == tag));
            for tag in &patch.add_tags {
                if !tag.trim().is_empty() && !asset.tags.iter().any(|item| item == tag) {
                    asset.tags.push(tag.trim().to_owned());
                }
            }
            sqlx::query(
                r#"
                UPDATE assets
                SET status = ?, responsible_person = ?, department = ?,
                    business_system = ?, environment = ?, criticality = ?,
                    tags_json = ?, updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(&asset.status)
            .bind(&asset.responsible_person)
            .bind(&asset.department)
            .bind(&asset.business_system)
            .bind(&asset.environment)
            .bind(&asset.criticality)
            .bind(json!(asset.tags).to_string())
            .bind(&now)
            .bind(id)
            .execute(self.pool())
            .await?;
            updated += 1;
        }
        Ok(updated)
    }

    pub async fn delete_assets(
        &self,
        ids: &[String],
        user_id: &str,
        scope: &str,
    ) -> Result<i64, DatabaseError> {
        let mut deleted = 0;
        for id in ids {
            if self.get_asset(id, user_id, scope).await?.is_some() {
                sqlx::query("DELETE FROM assets WHERE id = ?")
                    .bind(id)
                    .execute(self.pool())
                    .await?;
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    pub async fn set_assets_project(
        &self,
        ids: &[String],
        project_id: &str,
        user_id: &str,
        scope: &str,
    ) -> Result<i64, DatabaseError> {
        let mut updated = 0;
        let now = sqlite_time_now();
        for id in ids {
            if self.get_asset(id, user_id, scope).await?.is_some() {
                sqlx::query(
                    "UPDATE assets SET project_id = NULLIF(?, ''), manually_unbound = 0, updated_at = ? WHERE id = ?",
                )
                .bind(project_id)
                .bind(&now)
                .bind(id)
                .execute(self.pool())
                .await?;
                updated += 1;
            }
        }
        Ok(updated)
    }

    pub async fn asset_stats(
        &self,
        user_id: &str,
        scope: &str,
        days: i64,
    ) -> Result<Value, DatabaseError> {
        let row = sqlx::query(
            r#"
            SELECT COUNT(*) AS total,
                   COUNT(DISTINCT NULLIF(a.ip, '')) AS ips,
                   COUNT(DISTINCT NULLIF(a.domain, '')) AS domains,
                   COUNT(DISTINCT CASE WHEN a.port > 0 THEN CAST(a.port AS TEXT) END) AS ports,
                   COALESCE(SUM(CASE WHEN datetime(a.last_seen_at) >= datetime('now','-7 days')
                                     THEN 1 ELSE 0 END), 0) AS recent,
                   COALESCE(SUM(CASE WHEN a.last_scan_at IS NOT NULL THEN 1 ELSE 0 END), 0) AS scanned,
                   COALESCE(SUM(CASE WHEN a.last_scan_at IS NULL THEN 1 ELSE 0 END), 0) AS never_scanned,
                   COALESCE(SUM(CASE WHEN a.status = 'active' THEN 1 ELSE 0 END), 0) AS active
            FROM assets a
            WHERE (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id)
                   OR (COALESCE(a.project_id, '') != ''
                       AND (EXISTS (SELECT 1 FROM projects p
                                    WHERE p.id = a.project_id AND p.owner_user_id = ?)
                            OR EXISTS (SELECT 1 FROM rbac_resource_assignments pa
                                       WHERE pa.user_id = ? AND pa.resource_type = 'project'
                                         AND pa.resource_id = a.project_id))))
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(self.pool())
        .await?;
        let rows = sqlx::query(
            r#"
            SELECT CASE WHEN protocol = '' THEN 'unknown' ELSE protocol END AS name,
                   COUNT(*) AS count
            FROM assets a
            WHERE (? = 'all'
                   OR COALESCE(a.owner_user_id, '') = ?
                   OR EXISTS (SELECT 1 FROM rbac_resource_assignments ra
                              WHERE ra.user_id = ? AND ra.resource_type = 'asset'
                                AND ra.resource_id = a.id))
            GROUP BY name ORDER BY count DESC LIMIT 8
            "#,
        )
        .bind(scope)
        .bind(user_id)
        .bind(user_id)
        .fetch_all(self.pool())
        .await?;
        let protocols = rows
            .into_iter()
            .map(|row| {
                json!({
                    "name": row.get::<String, _>("name"),
                    "count": row.get::<i64, _>("count"),
                })
            })
            .collect::<Vec<_>>();
        let total: i64 = row.get("total");
        let scanned: i64 = row.get("scanned");
        Ok(json!({
            "total": total,
            "ips": row.get::<i64, _>("ips"),
            "domains": row.get::<i64, _>("domains"),
            "ports": row.get::<i64, _>("ports"),
            "recent": row.get::<i64, _>("recent"),
            "protocols": protocols,
            "period_days": days,
            "coverage": {
                "scanned": scanned,
                "never_scanned": row.get::<i64, _>("never_scanned"),
                "active": row.get::<i64, _>("active"),
                "rate": if total == 0 { 0 } else { scanned * 100 / total },
            },
        }))
    }
}

fn normalize_asset(asset: &mut Asset) {
    asset.host = asset.host.trim().to_owned();
    asset.ip = asset.ip.trim().to_ascii_lowercase();
    asset.domain = asset.domain.trim().trim_end_matches('.').to_ascii_lowercase();
    asset.protocol = asset.protocol.trim().to_ascii_lowercase();
    asset.status = asset.status.trim().to_ascii_lowercase();
    if asset.status.is_empty() {
        asset.status = "active".into();
    }
    asset.source = asset.source.trim().to_owned();
    if asset.source.is_empty() {
        asset.source = "manual".into();
    }
    asset.environment = asset.environment.trim().to_ascii_lowercase();
    asset.criticality = asset.criticality.trim().to_ascii_lowercase();
    if let Some((scheme, host)) = asset.host.split_once("://") {
        if asset.protocol.is_empty() {
            asset.protocol = scheme.to_ascii_lowercase();
        }
        let authority = host.split('/').next().unwrap_or(host);
        let hostname = authority
            .rsplit_once('@')
            .map(|(_, value)| value)
            .unwrap_or(authority);
        let (name, port) = hostname
            .rsplit_once(':')
            .filter(|(_, raw)| raw.chars().all(|value| value.is_ascii_digit()))
            .map(|(name, raw)| (name, raw.parse::<i64>().ok()))
            .unwrap_or((hostname, None));
        if let Some(port) = port
            && asset.port == 0
        {
            asset.port = port;
        }
        if asset.ip.is_empty() && name.chars().all(|value| value.is_ascii_digit() || value == '.') {
            asset.ip = name.to_owned();
        }
        if asset.domain.is_empty()
            && !name.chars().all(|value| value.is_ascii_digit() || value == '.')
        {
            asset.domain = name.to_ascii_lowercase();
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    asset.tags = asset
        .tags
        .drain(..)
        .filter_map(|tag| {
            let tag = tag.trim().to_owned();
            (!tag.is_empty() && seen.insert(tag.clone())).then_some(tag)
        })
        .collect();
    asset.tags.truncate(30);
}

fn asset_dedup_key(asset: &Asset) -> String {
    let target = if !asset.domain.is_empty() {
        &asset.domain
    } else if !asset.ip.is_empty() {
        &asset.ip
    } else {
        &asset.host
    };
    let raw = format!(
        "{}|{}|{}",
        target.to_ascii_lowercase(),
        asset.port,
        asset.protocol.to_ascii_lowercase()
    );
    let digest = Sha256::digest(raw.as_bytes());
    hex::encode(digest)
}

fn asset_from_row(row: sqlx::sqlite::SqliteRow) -> Asset {
    let tags_raw = row.get::<String, _>("tags_json");
    Asset {
        id: row.get("id"),
        project_id: row.get::<Option<String>, _>("project_id").unwrap_or_default(),
        project_name: row.get("project_name"),
        host: row.get("host"),
        ip: row.get("ip"),
        port: row.get("port"),
        domain: row.get("domain"),
        protocol: row.get("protocol"),
        title: row.get("title"),
        server: row.get("server"),
        country: row.get("country"),
        province: row.get("province"),
        city: row.get("city"),
        responsible_person: row.get("responsible_person"),
        department: row.get("department"),
        business_system: row.get("business_system"),
        environment: row.get("environment"),
        criticality: row.get("criticality"),
        source: row.get("source"),
        source_query: row.get("source_query"),
        status: row.get("status"),
        tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
        first_seen_at: row.get("first_seen_at"),
        last_seen_at: row.get("last_seen_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        last_scan_at: row.get::<Option<String>, _>("last_scan_at"),
        last_scan_conversation_id: row.get("last_scan_conversation_id"),
        last_scan_queue_id: row.get("last_scan_queue_id"),
        last_scan_task_id: row.get("last_scan_task_id"),
        vulnerability_count: row.get("vulnerability_count"),
        risk_level: row.get("risk_level"),
    }
}
