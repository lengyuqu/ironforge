//! Admission for opaque organization grant REST sessions.

use super::*;
use axum::{extract::MatchedPath, RequestExt};
use rg_db::entities::organization_grant_session as session;
use sea_orm::{ActiveModelTrait, Condition, Set};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const PREFIX: &str = "ifg_org_";
const SESSION_MINUTES: i64 = 10;

#[derive(Clone)]
pub struct GrantAccess {
    pub(super) org_id: i64,
    pub(super) user_id: i64,
    pub(super) pat: access_token::Model,
    pub(super) bounds: Bounds,
    pub(crate) can_write: bool,
    repo_id: Option<i64>,
}

fn hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

pub(super) async fn mint(
    state: &AppState,
    grant: &grant::Model,
    grant_expires_at: DateTime<Utc>,
    user: &user::Model,
    pat: &access_token::Model,
) -> Result<Session, AppError> {
    let now = Utc::now();
    let mut expires_at = (now + TimeDelta::minutes(SESSION_MINUTES)).min(grant_expires_at);
    if let Some(expiry) = pat.expires_at {
        expires_at = expires_at.min(expiry);
    }
    // The secret is random, never enters access_tokens, and is never logged.
    let raw = format!(
        "{PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    session::Entity::delete_many()
        .filter(session::Column::GrantId.eq(grant.id))
        .filter(
            Condition::any()
                .add(session::Column::ExpiresAt.lte(now))
                .add(session::Column::Version.lt(grant.version)),
        )
        .exec(&state.db)
        .await?;
    session::ActiveModel {
        token_hash: Set(hash(&raw)),
        grant_id: Set(grant.id),
        version: Set(grant.version),
        source_pat_id: Set(pat.id),
        user_token_version: Set(user.token_version),
        expires_at: Set(expires_at),
    }
    .insert(&state.db)
    .await?;
    Ok(Session {
        access_token: raw,
        expires_at,
    })
}

fn forbidden() -> AppError {
    AppError::forbidden("organization grant session does not authorize this request")
}

fn invalid_session() -> AppError {
    AppError::unauthorized("organization grant session is no longer valid")
}

pub(crate) async fn authenticate(
    state: &AppState,
    req: &mut axum::extract::Request,
) -> Result<bool, AppError> {
    let Some(token) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|raw| raw.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "))
        .filter(|token| token.starts_with(PREFIX))
    else {
        return Ok(false);
    };
    if req.headers().contains_key(header::COOKIE)
        || token.len() != PREFIX.len() + 64
        || !token[PREFIX.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(forbidden());
    }
    let session = session::Entity::find_by_id(hash(token))
        .one(&state.db)
        .await?
        .filter(|session| session.expires_at > Utc::now())
        .ok_or_else(invalid_session)?;
    let grant = grant::Entity::find_by_id(session.grant_id)
        .one(&state.db)
        .await?
        .filter(|grant| grant.version == session.version && grant.client_id == CLIENT)
        .ok_or_else(invalid_session)?;
    let range = bounds(grant.bounds.as_deref())?.ok_or_else(invalid_session)?;
    if state_of(state, &grant, Some(&range)).await?.0 != "active" {
        return Err(invalid_session());
    }
    let user = user_ops::find_by_id(&state.db, grant.user_id)
        .await?
        .filter(|user| user.is_active && user.token_version == session.user_token_version)
        .ok_or_else(invalid_session)?;
    let org = org_ops::get_org(&state.db, grant.org_id)
        .await?
        .ok_or_else(invalid_session)?;
    let pat = token_ops::find_by_id(&state.db, session.source_pat_id)
        .await?
        .filter(|pat| session_pat_valid(pat, user.id))
        .ok_or_else(invalid_session)?;
    let (repo_id, can_write) = allow_route(state, req, &org, &user, &range, &pat).await?;

    // Only this admitted request receives the normal internal JWT. All of the
    // original action checks still execute with the actual actor and PAT id.
    let jwt = rg_core::auth::jwt::generate_token_for(
        user.id,
        &user.username,
        &state.jwt_secret,
        1,
        user.token_version,
        Some(pat.id),
    )?;
    req.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {jwt}")
            .parse()
            .map_err(|_| invalid_session())?,
    );
    req.headers_mut().insert(
        crate::api::audit::ACCESS_TOKEN_ID_HEADER,
        pat.id.to_string().parse().map_err(|_| invalid_session())?,
    );
    req.extensions_mut().insert(GrantAccess {
        org_id: org.id,
        user_id: user.id,
        pat,
        bounds: range,
        can_write,
        repo_id,
    });
    Ok(true)
}

async fn allow_route(
    state: &AppState,
    req: &mut axum::extract::Request,
    org: &organization::Model,
    user: &user::Model,
    scope: &Bounds,
    pat: &access_token::Model,
) -> Result<(Option<i64>, bool), AppError> {
    use axum::http::Method;
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| crate::normalized_api_path(matched.as_str()));
    let write = match (method, route) {
        (Method::GET, Some("/orgs/{name}/grants/repositories")) => {
            let Path(name) = req
                .extract_parts::<Path<String>>()
                .await
                .map_err(|_| forbidden())?;
            if !pat_scope::has_scope(&pat.scopes, "repo:read")
                || org_ops::get_org_by_name(&state.db, &name)
                    .await?
                    .is_none_or(|candidate| candidate.id != org.id)
            {
                return Err(forbidden());
            }
            return Ok((None, false));
        }
        (Method::GET, Some("/repos/{owner}/{name}" | "/repos/{owner}/{name}/issues")) => false,
        (Method::POST, Some("/repos/{owner}/{name}/issues")) => true,
        _ => return Err(forbidden()),
    };
    let Path(parameters) = req
        .extract_parts::<Path<HashMap<String, String>>>()
        .await
        .map_err(|_| forbidden())?;
    let owner = parameters.get("owner").ok_or_else(forbidden)?;
    let name = parameters.get("name").ok_or_else(forbidden)?;
    if scope.permission < Permission::Read || !pat_scope::has_scope(&pat.scopes, "repo:read") {
        return Err(forbidden());
    }
    let repo = service::find_active_repo_by_owner_name(&state.db, owner, name)
        .await?
        .filter(|repo| repo.org_id == Some(org.id) && scope.repository_ids.contains(&repo.id))
        .ok_or_else(grant_missing)?;
    if !pat_allows_repo(Some(pat), &org.name, &repo.name)
        || !service::can_read_repo(&state.db, &repo, Some(user.id)).await?
    {
        return Err(grant_missing());
    }
    let can_write = scope.permission == Permission::Write
        && pat_scope::has_scope(&pat.scopes, "repo:write")
        && service::can_write_repo(&state.db, &repo, Some(user.id)).await?;
    if write
        && (!can_write
            || (pat.ref_allowlist.is_some()
                && !pat_scope::ref_limited_write_allowed(crate::normalized_api_path(
                    req.uri().path(),
                ))))
    {
        return Err(forbidden());
    }
    Ok((Some(repo.id), can_write))
}

pub(crate) fn ensure_repository(
    grant: Option<&GrantAccess>,
    repo: &repository::Model,
) -> Result<(), AppError> {
    if grant.is_some_and(|grant| {
        grant.repo_id != Some(repo.id)
            || repo.org_id != Some(grant.org_id)
            || repo.deleted_at.is_some()
    }) {
        return Err(grant_missing());
    }
    Ok(())
}
