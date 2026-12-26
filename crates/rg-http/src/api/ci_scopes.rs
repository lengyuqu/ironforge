//! Organization CI configuration, environment secrets, and source diagnostics.

use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use rg_core::{auth::encryption, ci::scopes};
use rg_db::{
    entities::{ci_environment, ci_environment_secret, ci_org_config, repository},
    ops::{
        ci_environment_ops,
        ci_scope_ops::{self, Kind, OrgWrite, ScopeError},
    },
};
use sea_orm::{DatabaseTransaction, EntityTrait};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{auth::extract_user_id, repo_access::require_admin};
use crate::{error::AppError, AppState};

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryScope {
    visibility: Visibility,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repository_ids: Vec<i64>,
}

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum Visibility {
    All,
    Private,
    Selected,
}

impl Visibility {
    fn stored(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Private => "private",
            Self::Selected => "selected",
        }
    }

    fn parse(stored: &str) -> Result<Self, AppError> {
        match stored {
            "all" => Ok(Self::All),
            "private" => Ok(Self::Private),
            "selected" => Ok(Self::Selected),
            _ => Err(AppError::internal("invalid stored CI scope")),
        }
    }
}

impl RepositoryScope {
    fn validate(&mut self) -> Result<(), AppError> {
        if self.repository_ids.len() > 1000 || self.repository_ids.iter().any(|id| *id <= 0) {
            return Err(AppError::bad_request(
                "provide at most 1000 positive repository IDs",
            ));
        }
        self.repository_ids.sort_unstable();
        self.repository_ids.dedup();
        if matches!(self.visibility, Visibility::Selected) == self.repository_ids.is_empty() {
            return Err(AppError::bad_request(
                "selected visibility requires repository IDs, all and private do not accept IDs",
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutOrgConfiguration {
    value: String,
    scope: RepositoryScope,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutEnvironmentSecret {
    value: String,
}

#[derive(Serialize, ToSchema)]
pub struct ScopedSecretResponse {
    name: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<RepositoryScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct OrgVariableResponse {
    name: String,
    value: String,
    scope: RepositoryScope,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct EffectiveSource {
    name: String,
    kind: &'static str,
    scope: &'static str,
    effective: Option<bool>,
}

#[derive(Deserialize)]
pub struct EnvironmentQuery {
    environment: Option<String>,
}

fn input<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    body.map(|Json(body)| body)
        .map_err(|_| AppError::bad_request("invalid CI configuration request"))
}

fn storage_error(error: anyhow::Error) -> AppError {
    match error.downcast_ref::<ScopeError>() {
        Some(ScopeError::InvalidRepository) => AppError::bad_request(
            "selected repository is not an active repository in this organization",
        ),
        Some(ScopeError::ScopeMissing) => {
            AppError::not_found("CI configuration scope no longer exists")
        }
        None => AppError::internal("CI configuration storage failed"),
    }
}

fn validate_name(name: &str) -> Result<(), AppError> {
    if !scopes::valid_ci_name(name) {
        return Err(AppError::bad_request(
            "invalid or reserved CI configuration name",
        ));
    }
    Ok(())
}

fn encode(state: &AppState, kind: Kind, value: String) -> Result<String, AppError> {
    if value.len() > 65_536 || value.contains('\0') || (kind == Kind::Secret && value.len() < 4) {
        return Err(AppError::bad_request(
            "invalid CI configuration value length or format",
        ));
    }
    if kind == Kind::Secret {
        let key = encryption::derive_key(&state.jwt_secret);
        return encryption::encrypt(&value, &key)
            .map_err(|_| AppError::internal("CI Secret encryption failed"));
    }
    Ok(value)
}

async fn organization_admin(
    state: &AppState,
    headers: &HeaderMap,
    org: &str,
) -> Result<(i64, i64), AppError> {
    let actor = extract_user_id(headers, &state.jwt_secret)
        .ok_or_else(|| AppError::unauthorized("authentication required"))?;
    let model = rg_core::org::get_org_by_name(&state.db, org)
        .await?
        .ok_or_else(|| AppError::not_found("organization not found"))?;
    if !rg_core::org::can_read_org(&state.db, model.id, Some(actor)).await? {
        return Err(AppError::not_found("organization not found"));
    }
    if !rg_core::org::can_admin_org(&state.db, model.id, actor).await? {
        return Err(AppError::forbidden("organization admin access required"));
    }
    Ok((model.id, actor))
}

async fn environment(
    state: &AppState,
    repo: &repository::Model,
    name: &str,
) -> Result<ci_environment::Model, AppError> {
    ci_environment_ops::find_by_name(&state.db, repo.id, name)
        .await
        .map_err(storage_error)?
        .ok_or_else(|| AppError::not_found("environment not found"))
}

async fn scope(state: &AppState, row: &ci_org_config::Model) -> Result<RepositoryScope, AppError> {
    let visibility = Visibility::parse(&row.visibility)?;
    let repository_ids = if matches!(visibility, Visibility::Selected) {
        ci_scope_ops::repository_ids(&state.db, row.id)
            .await
            .map_err(storage_error)?
    } else {
        Vec::new()
    };
    Ok(RepositoryScope {
        visibility,
        repository_ids,
    })
}

async fn org_secret(
    state: &AppState,
    row: ci_org_config::Model,
) -> Result<ScopedSecretResponse, AppError> {
    let scope = scope(state, &row).await?;
    Ok(ScopedSecretResponse {
        name: row.name,
        created_at: row.created_at,
        updated_at: row.updated_at,
        scope: Some(scope),
        environment: None,
    })
}

async fn org_variable(
    state: &AppState,
    row: ci_org_config::Model,
) -> Result<OrgVariableResponse, AppError> {
    let scope = scope(state, &row).await?;
    Ok(OrgVariableResponse {
        name: row.name,
        value: row.payload,
        created_at: row.created_at,
        updated_at: row.updated_at,
        scope,
    })
}

fn env_secret(row: ci_environment_secret::Model, environment: &str) -> ScopedSecretResponse {
    ScopedSecretResponse {
        name: row.name,
        created_at: row.created_at,
        updated_at: row.updated_at,
        scope: None,
        environment: Some(environment.into()),
    }
}

// Dispatch-time checks alone are insufficient: a request can wait for
// another configuration writer while its actor loses the admin role.
async fn org_write(
    state: &AppState,
    id: i64,
    name: &str,
    actor: i64,
) -> Result<DatabaseTransaction, AppError> {
    let tx = ci_scope_ops::begin_org_write(&state.db, id)
        .await
        .map_err(storage_error)?;
    let current = rg_db::ops::org_ops::get_org_by_name(&tx, name)
        .await
        .map_err(storage_error)?;
    if current.is_none_or(|o| o.id != id) {
        return Err(AppError::not_found("organization not found"));
    }
    if !rg_core::org::can_admin_org(&tx, id, actor).await? {
        return Err(AppError::forbidden("organization admin access required"));
    }
    Ok(tx)
}

async fn environment_write(
    state: &AppState,
    repo: &repository::Model,
    env: &ci_environment::Model,
    actor: i64,
) -> Result<DatabaseTransaction, AppError> {
    let tx = ci_scope_ops::begin_environment_write(&state.db, env.id)
        .await
        .map_err(storage_error)?;
    let current = repository::Entity::find_by_id(repo.id)
        .one(&tx)
        .await?
        .filter(|r| {
            r.deleted_at.is_none()
                && r.owner_id == repo.owner_id
                && r.org_id == repo.org_id
                && r.name == repo.name
        })
        .ok_or_else(|| AppError::not_found("repository not found"))?;
    let current_env = ci_environment_ops::find_by_name(&tx, current.id, &env.name)
        .await
        .map_err(storage_error)?;
    if current_env.is_none_or(|row| row.id != env.id) {
        return Err(AppError::not_found("environment not found"));
    }
    if !rg_core::repo::service::can_admin_repo(&tx, &current, Some(actor)).await? {
        return Err(AppError::forbidden("repository admin access required"));
    }
    Ok(tx)
}

async fn put_org(
    state: &AppState,
    headers: &HeaderMap,
    org: &str,
    name: &str,
    kind: Kind,
    body: Result<Json<PutOrgConfiguration>, JsonRejection>,
) -> Result<ci_org_config::Model, AppError> {
    let (owner, actor) = organization_admin(state, headers, org).await?;
    validate_name(name)?;
    let mut body = input(body)?;
    body.scope.validate()?;
    let payload = encode(state, kind, body.value)?;
    ci_scope_ops::org_set_locked(
        org_write(state, owner, org, actor).await?,
        OrgWrite {
            owner,
            actor,
            kind,
            name,
            payload,
            visibility: body.scope.visibility.stored(),
            repositories: &body.scope.repository_ids,
        },
    )
    .await
    .map_err(storage_error)
}

async fn delete_org(
    state: &AppState,
    headers: &HeaderMap,
    org: &str,
    name: &str,
    kind: Kind,
) -> Result<StatusCode, AppError> {
    let (id, actor) = organization_admin(state, headers, org).await?;
    validate_name(name)?;
    if !ci_scope_ops::org_delete_locked(
        org_write(state, id, org, actor).await?,
        id,
        actor,
        kind,
        name,
    )
    .await
    .map_err(storage_error)?
    {
        return Err(AppError::not_found("CI configuration entry not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/orgs/{name}/actions/secrets", tag = "CI/CD",
    params(("name" = String, Path)), responses((status = 200, body = [ScopedSecretResponse])))]
pub async fn list_org_secrets(
    State(state): State<AppState>,
    Path(org): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<ScopedSecretResponse>>, AppError> {
    let (id, _) = organization_admin(&state, &headers, &org).await?;
    let mut entries = Vec::new();
    for row in ci_scope_ops::org_list(&state.db, id, Kind::Secret)
        .await
        .map_err(storage_error)?
    {
        entries.push(org_secret(&state, row).await?);
    }
    Ok(Json(entries))
}

#[utoipa::path(put, path = "/orgs/{name}/actions/secrets/{secret_name}", tag = "CI/CD", request_body = PutOrgConfiguration,
    params(("name" = String, Path), ("secret_name" = String, Path)),
    responses((status = 201, body = ScopedSecretResponse)))]
pub async fn put_org_secret(
    State(state): State<AppState>,
    Path((org, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<PutOrgConfiguration>, JsonRejection>,
) -> Result<Response, AppError> {
    let row = put_org(&state, &headers, &org, &name, Kind::Secret, body).await?;
    Ok((StatusCode::CREATED, Json(org_secret(&state, row).await?)).into_response())
}

#[utoipa::path(delete, path = "/orgs/{name}/actions/secrets/{secret_name}", tag = "CI/CD",
    params(("name" = String, Path), ("secret_name" = String, Path)), responses((status = 204)))]
pub async fn delete_org_secret(
    State(state): State<AppState>,
    Path((org, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    delete_org(&state, &headers, &org, &name, Kind::Secret).await
}

#[utoipa::path(get, path = "/orgs/{name}/actions/variables", tag = "CI/CD",
    params(("name" = String, Path)), responses((status = 200, body = [OrgVariableResponse])))]
pub async fn list_org_variables(
    State(state): State<AppState>,
    Path(org): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<OrgVariableResponse>>, AppError> {
    let (id, _) = organization_admin(&state, &headers, &org).await?;
    let mut entries = Vec::new();
    for row in ci_scope_ops::org_list(&state.db, id, Kind::Variable)
        .await
        .map_err(storage_error)?
    {
        entries.push(org_variable(&state, row).await?);
    }
    Ok(Json(entries))
}

#[utoipa::path(get, path = "/orgs/{name}/actions/variables/{variable_name}", tag = "CI/CD",
    params(("name" = String, Path), ("variable_name" = String, Path)),
    responses((status = 200, body = OrgVariableResponse)))]
pub async fn get_org_variable(
    State(state): State<AppState>,
    Path((org, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<OrgVariableResponse>, AppError> {
    let (id, _) = organization_admin(&state, &headers, &org).await?;
    validate_name(&name)?;
    let row = ci_scope_ops::org_get(&state.db, id, Kind::Variable, &name)
        .await
        .map_err(storage_error)?
        .ok_or_else(|| AppError::not_found("CI variable not found"))?;
    Ok(Json(org_variable(&state, row).await?))
}

#[utoipa::path(put, path = "/orgs/{name}/actions/variables/{variable_name}", tag = "CI/CD", request_body = PutOrgConfiguration,
    params(("name" = String, Path), ("variable_name" = String, Path)),
    responses((status = 201, body = OrgVariableResponse)))]
pub async fn put_org_variable(
    State(state): State<AppState>,
    Path((org, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<PutOrgConfiguration>, JsonRejection>,
) -> Result<Response, AppError> {
    let row = put_org(&state, &headers, &org, &name, Kind::Variable, body).await?;
    Ok((StatusCode::CREATED, Json(org_variable(&state, row).await?)).into_response())
}

#[utoipa::path(delete, path = "/orgs/{name}/actions/variables/{variable_name}", tag = "CI/CD",
    params(("name" = String, Path), ("variable_name" = String, Path)), responses((status = 204)))]
pub async fn delete_org_variable(
    State(state): State<AppState>,
    Path((org, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    delete_org(&state, &headers, &org, &name, Kind::Variable).await
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets",
    tag = "CI/CD", params(("owner" = String, Path), ("name" = String, Path), ("environment" = String, Path)),
    responses((status = 200, body = [ScopedSecretResponse])))]
pub async fn list_environment_secrets(
    State(state): State<AppState>,
    Path((owner, repo, name)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Json<Vec<ScopedSecretResponse>>, AppError> {
    let (repo, _) = require_admin(&state, &headers, &owner, &repo).await?;
    let env = environment(&state, &repo, &name).await?;
    let rows = ci_scope_ops::env_list(&state.db, env.id)
        .await
        .map_err(storage_error)?;
    Ok(Json(
        rows.into_iter()
            .map(|row| env_secret(row, &env.name))
            .collect(),
    ))
}

#[utoipa::path(put, path = "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets/{secret_name}",
    tag = "CI/CD", request_body = PutEnvironmentSecret,
    params(("owner" = String, Path), ("name" = String, Path), ("environment" = String, Path), ("secret_name" = String, Path)),
    responses((status = 201, body = ScopedSecretResponse)))]
pub async fn put_environment_secret(
    State(state): State<AppState>,
    Path((owner, repo, env, name)): Path<(String, String, String, String)>,
    headers: HeaderMap,
    body: Result<Json<PutEnvironmentSecret>, JsonRejection>,
) -> Result<Response, AppError> {
    let (repo, actor) = require_admin(&state, &headers, &owner, &repo).await?;
    validate_name(&name)?;
    let env = environment(&state, &repo, &env).await?;
    let encrypted = encode(&state, Kind::Secret, input(body)?.value)?;
    let row = ci_scope_ops::env_set_locked(
        environment_write(&state, &repo, &env, actor).await?,
        env.id,
        actor,
        &name,
        encrypted,
    )
    .await
    .map_err(storage_error)?;
    Ok((StatusCode::CREATED, Json(env_secret(row, &env.name))).into_response())
}

#[utoipa::path(delete, path = "/repos/{owner}/{name}/actions/environments/by-name/{environment}/secrets/{secret_name}",
    tag = "CI/CD",
    params(("owner" = String, Path), ("name" = String, Path), ("environment" = String, Path), ("secret_name" = String, Path)),
    responses((status = 204)))]
pub async fn delete_environment_secret(
    State(state): State<AppState>,
    Path((owner, repo, env, name)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let (repo, actor) = require_admin(&state, &headers, &owner, &repo).await?;
    validate_name(&name)?;
    let env = environment(&state, &repo, &env).await?;
    if !ci_scope_ops::env_delete_locked(
        environment_write(&state, &repo, &env, actor).await?,
        env.id,
        actor,
        &name,
    )
    .await
    .map_err(storage_error)?
    {
        return Err(AppError::not_found("CI environment Secret not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/repos/{owner}/{name}/actions/configuration/effective", tag = "CI/CD",
    params(("owner" = String, Path), ("name" = String, Path), ("environment" = Option<String>, Query)),
    responses((status = 200, body = [EffectiveSource])))]
pub async fn effective(
    State(state): State<AppState>,
    Path((owner, repo)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<EnvironmentQuery>,
) -> Result<Json<Vec<EffectiveSource>>, AppError> {
    let (repo, actor) = require_admin(&state, &headers, &owner, &repo).await?;
    let disclose_org = if let Some(id) = repo.org_id {
        use rg_core::auth::pat_scope;
        let mut unrestricted = true;
        let access = [
            super::auth::extract_claims(&headers, &state.jwt_secret),
            super::auth::extract_bearer_claims(&headers, &state.jwt_secret),
        ];
        for claims in access.into_iter().flatten() {
            if let Some(token) = super::auth::session_access_token(&state.db, &claims).await? {
                unrestricted &= token.repo_allowlist.is_none()
                    && token.ref_allowlist.is_none()
                    && pat_scope::has_scope(&token.scopes, "repo:read");
            }
        }
        unrestricted && rg_core::org::can_admin_org(&state.db, id, actor).await?
    } else {
        false
    };
    let env = match query.environment {
        Some(name) => Some(environment(&state, &repo, &name).await?),
        None => None,
    };
    let sources = scopes::describe(&state.db, &repo, env.as_ref(), disclose_org)
        .await
        .map_err(storage_error)?;
    Ok(Json(
        sources
            .into_iter()
            .map(|source| EffectiveSource {
                name: source.name,
                kind: source.kind,
                scope: source.scope,
                effective: source.effective,
            })
            .collect(),
    ))
}
