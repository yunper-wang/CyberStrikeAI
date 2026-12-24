use crate::auth::Session;
use crate::db::Database;
use crate::server::{ApiError, AppState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingResource {
    Reject,
    Allow,
    /// 空 id 视为未绑定/未筛选，放行；非空但不存在则显式报错。
    /// 用于可选的 project_id/conversation_id 字段：未知 id 不能静默
    /// 忽略后假成功（落悬空引用或返回空结果冒充筛选成功）。
    RejectIfPresent,
}

pub async fn ensure_conversation_access(
    state: &AppState,
    session: &Session,
    conversation_id: &str,
    scope: Option<&str>,
    missing: MissingResource,
) -> Result<(), ApiError> {
    ensure_conversation_access_db(
        &state.db,
        &session.user.id,
        scope.unwrap_or(&session.scope),
        conversation_id,
        missing,
    )
    .await
}

pub async fn ensure_conversation_access_db(
    db: &Database,
    user_id: &str,
    scope: &str,
    conversation_id: &str,
    missing: MissingResource,
) -> Result<(), ApiError> {
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() {
        return match missing {
            MissingResource::Allow | MissingResource::RejectIfPresent => Ok(()),
            MissingResource::Reject => Err(ApiError::NotFound("conversation not found".into())),
        };
    }
    if db.get_conversation(conversation_id, false).await?.is_none() {
        return match missing {
            MissingResource::Allow => Ok(()),
            MissingResource::Reject | MissingResource::RejectIfPresent => {
                Err(ApiError::NotFound("conversation not found".into()))
            }
        };
    }
    if db
        .user_can_access(user_id, scope, "conversation", conversation_id)
        .await?
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden("conversation access denied".into()))
    }
}

pub async fn ensure_project_access(
    state: &AppState,
    session: &Session,
    project_id: &str,
    scope: Option<&str>,
    missing: MissingResource,
) -> Result<(), ApiError> {
    ensure_project_access_db(
        &state.db,
        &session.user.id,
        scope.unwrap_or(&session.scope),
        project_id,
        missing,
    )
    .await
}

pub async fn ensure_project_access_db(
    db: &Database,
    user_id: &str,
    scope: &str,
    project_id: &str,
    missing: MissingResource,
) -> Result<(), ApiError> {
    let project_id = project_id.trim();
    if project_id.is_empty() {
        return match missing {
            MissingResource::Allow | MissingResource::RejectIfPresent => Ok(()),
            MissingResource::Reject => Err(ApiError::NotFound("project not found".into())),
        };
    }
    if db.get_project(project_id).await?.is_none() {
        return match missing {
            MissingResource::Allow => Ok(()),
            MissingResource::Reject | MissingResource::RejectIfPresent => {
                Err(ApiError::NotFound("project not found".into()))
            }
        };
    }
    if db
        .user_can_access_project(user_id, scope, project_id)
        .await?
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden("project access denied".into()))
    }
}
