//! Organization grant management and browser consent.

mod policy;
mod store;

pub use policy::GrantAccess;
pub(crate) use policy::{authenticate, ensure_repository};

use axum::{
    extract::{ConnectInfo, Extension, Path, Query, State},
    http::{header, HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, TimeDelta, Utc};
use rg_core::{agent::OwnerCap, auth::pat_scope, repo::service};
use rg_db::{
    entities::{
        access_token, organization, organization_grant as grant, organization_grant_event as event,
        organization_grant_request as request, repository, user,
    },
    ops::{org_ops, repo_ops, token_ops, user_ops},
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use utoipa::ToSchema;
use uuid::Uuid;

use super::auth;
use crate::{error::AppError, AppState};

const CLIENT: &str = "ifg";
const REVIEW_MINUTES: i64 = 15;
const MAX_REPOSITORIES: usize = 100;
const HISTORY_LIMIT: u64 = 100;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    None,
    Read,
    Write,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    permission: Permission,
    repository_ids: Vec<i64>,
    expires_at: DateTime<Utc>,
}

impl Bounds {
    fn normalize(mut self) -> Result<Self, AppError> {
        if self.repository_ids.len() > MAX_REPOSITORIES
            || self.repository_ids.iter().any(|id| *id <= 0)
        {
            return Err(AppError::bad_request(
                "invalid organization grant repository IDs",
            ));
        }
        self.expires_at = DateTime::from_timestamp(self.expires_at.timestamp(), 0)
            .ok_or_else(|| AppError::bad_request("invalid grant expiration"))?;
        if self.expires_at <= Utc::now() {
            return Err(AppError::bad_request(
                "grant expiration must be in the future",
            ));
        }
        self.repository_ids.sort_unstable();
        self.repository_ids.dedup();
        Ok(self)
    }

    fn subset_of(&self, previous: &Self) -> bool {
        self.permission <= previous.permission
            && self.expires_at <= previous.expires_at
            && self
                .repository_ids
                .iter()
                .all(|id| previous.repository_ids.contains(id))
    }

    fn encode(&self) -> Result<String, AppError> {
        serde_json::to_string(self).map_err(|error| AppError::from(anyhow::Error::new(error)))
    }
}

fn bounds(value: Option<&str>) -> Result<Option<Bounds>, AppError> {
    value
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| AppError::from(anyhow::Error::new(error)))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartRequest {
    bounds: Bounds,
    #[schema(value_type = Option<String>)]
    request_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Narrow {
    expected_version: i64,
    bounds: Bounds,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExpectedVersion {
    expected_version: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    approve: bool,
}

#[derive(Default, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    all: bool,
}

#[derive(Serialize, ToSchema)]
pub struct Capability {
    protocol_version: u8,
}

#[derive(Serialize, ToSchema)]
pub struct RepositoryAccess {
    id: i64,
    full_name: String,
    can_read: bool,
    can_write: bool,
}

#[derive(Serialize, ToSchema)]
pub struct VisibleBounds {
    permission: Permission,
    repository_ids: Vec<i64>,
    repositories: Vec<RepositoryAccess>,
    expires_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct GrantSummary {
    id: i64,
    org_id: i64,
    user_id: i64,
    client_id: String,
    version: i64,
    state: String,
    member: bool,
    bounds: Option<VisibleBounds>,
    revoked_at: Option<DateTime<Utc>>,
    approval_reference: Option<String>,
    effective: Vec<RepositoryAccess>,
    pending_request_id: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RequestView {
    id: String,
    grant_id: i64,
    organization: String,
    subject: String,
    client_id: String,
    state: String,
    base_version: i64,
    current: Option<VisibleBounds>,
    requested: VisibleBounds,
    review_expires_at: DateTime<Utc>,
    may_decide: bool,
}

#[derive(Serialize, ToSchema)]
pub struct EventView {
    action: String,
    actor_id: i64,
    approval_reference: Option<String>,
    previous: Option<VisibleBounds>,
    next: Option<VisibleBounds>,
    created_at: DateTime<Utc>,
    ip_address: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct GrantView {
    grant: GrantSummary,
    requests: Vec<RequestView>,
    history: Vec<EventView>,
}

struct Actor {
    id: i64,
    pat: Option<access_token::Model>,
}

impl Actor {
    async fn read(state: &AppState, headers: &HeaderMap) -> Result<Self, AppError> {
        let claims = auth::extract_claims(headers, &state.jwt_secret)
            .ok_or_else(|| AppError::unauthorized("authentication required"))?;
        let id = auth::validate_session(&state.db, &claims)
            .await
            .ok_or_else(|| AppError::unauthorized("session is no longer valid"))?;
        let pat = auth::session_access_token(&state.db, &claims).await?;
        if pat
            .as_ref()
            .is_some_and(|pat| !pat_scope::has_scope(&pat.scopes, "repo:read"))
        {
            return Err(AppError::forbidden("repository read scope required"));
        }
        Ok(Self { id, pat })
    }

    fn require_pat(&self) -> Result<&access_token::Model, AppError> {
        self.pat
            .as_ref()
            .ok_or_else(|| AppError::forbidden("a personal access token is required"))
    }

    async fn admin(&self, state: &AppState, id: i64, write: bool) -> Result<bool, AppError> {
        if self.pat.as_ref().is_some_and(|pat| {
            let scope = if write { "repo:write" } else { "repo:read" };
            !pat_scope::has_scope(&pat.scopes, scope)
                || pat.repo_allowlist.is_some()
                || pat.ref_allowlist.is_some()
        }) {
            return Ok(false);
        }
        Ok(rg_core::org::can_admin_org(&state.db, id, self.id).await?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Membership {
    subject: i64,
    owner: Option<i64>,
}

async fn membership(state: &AppState, org: i64, uid: i64) -> Result<Option<Membership>, AppError> {
    if user_ops::find_by_id(&state.db, uid)
        .await?
        .is_none_or(|user| !user.is_active)
    {
        return Ok(None);
    }
    let Some(subject) = org_ops::find_org_member(&state.db, org, uid).await? else {
        return Ok(None);
    };
    let owner = match rg_core::agent::owner_cap(&state.db, uid).await? {
        OwnerCap::None => None,
        OwnerCap::Owner(owner) => {
            let Some(member) = org_ops::find_org_member(&state.db, org, owner).await? else {
                return Ok(None);
            };
            Some(member.id)
        }
        OwnerCap::Denied => return Ok(None),
    };
    Ok(Some(Membership {
        subject: subject.id,
        owner,
    }))
}

async fn reviewer(state: &AppState, uid: i64) -> Result<Option<i64>, AppError> {
    Ok(match rg_core::agent::owner_cap(&state.db, uid).await? {
        OwnerCap::None => Some(uid),
        OwnerCap::Owner(owner) => Some(owner),
        OwnerCap::Denied => None,
    })
}

fn session_pat_valid(pat: &access_token::Model, uid: i64) -> bool {
    pat.user_id == uid && pat.expires_at.is_none_or(|at| at > Utc::now())
}

fn pat_allows_repo(pat: Option<&access_token::Model>, org: &str, repo: &str) -> bool {
    pat.and_then(|pat| pat.repo_allowlist.as_deref())
        .is_none_or(|allow| {
            pat_scope::repo_in_allowlist(org, repo, &pat_scope::parse_repo_allowlist(allow))
        })
}

async fn live_repo(
    state: &AppState,
    org_id: i64,
    id: i64,
) -> Result<Option<repository::Model>, AppError> {
    Ok(repo_ops::find_by_id(&state.db, id)
        .await?
        .filter(|repo| repo.deleted_at.is_none() && repo.org_id == Some(org_id)))
}

async fn repository_list(
    state: &AppState,
    org: &organization::Model,
    actor: &Actor,
    scope: &Bounds,
) -> Result<Vec<RepositoryAccess>, AppError> {
    let mut repos = Vec::new();
    for id in &scope.repository_ids {
        if let Some(repo) = live_repo(state, org.id, *id).await? {
            if pat_allows_repo(actor.pat.as_ref(), &org.name, &repo.name)
                && service::can_read_repo(&state.db, &repo, Some(actor.id)).await?
            {
                let can_read = scope.permission >= Permission::Read;
                let can_write = scope.permission == Permission::Write
                    && actor
                        .pat
                        .as_ref()
                        .is_none_or(|pat| pat_scope::has_scope(&pat.scopes, "repo:write"))
                    && service::can_write_repo(&state.db, &repo, Some(actor.id)).await?;
                repos.push(RepositoryAccess {
                    id: repo.id,
                    full_name: format!("{}/{}", org.name, repo.name),
                    can_read,
                    can_write,
                });
            }
        }
    }
    Ok(repos)
}

async fn project_bounds(
    state: &AppState,
    org: &organization::Model,
    actor: &Actor,
    range: Bounds,
) -> Result<VisibleBounds, AppError> {
    let repositories = repository_list(state, org, actor, &range).await?;
    Ok(VisibleBounds {
        permission: range.permission,
        repository_ids: repositories.iter().map(|repo| repo.id).collect(),
        expires_at: range.expires_at,
        repositories,
    })
}

async fn visible_bounds(
    state: &AppState,
    org: &organization::Model,
    actor: &Actor,
    raw: Option<&str>,
) -> Result<Option<VisibleBounds>, AppError> {
    match bounds(raw)? {
        Some(range) => Ok(Some(project_bounds(state, org, actor, range).await?)),
        None => Ok(None),
    }
}

async fn validate_proposal(
    state: &AppState,
    org: &organization::Model,
    uid: i64,
    pat: &access_token::Model,
    range: &Bounds,
) -> Result<(), AppError> {
    let covered_scope = match range.permission {
        Permission::None | Permission::Read => "repo:read",
        Permission::Write => "repo:write",
    };
    if !session_pat_valid(pat, uid)
        || !pat_scope::has_scope(&pat.scopes, covered_scope)
        || pat
            .expires_at
            .is_some_and(|expires| range.expires_at > expires)
    {
        return Err(AppError::forbidden("request exceeds the source credential"));
    }
    for id in &range.repository_ids {
        let repo = live_repo(state, org.id, *id)
            .await?
            .ok_or_else(|| AppError::not_found("repository not found"))?;
        if !pat_allows_repo(Some(pat), &org.name, &repo.name)
            || !service::can_read_repo(&state.db, &repo, Some(uid)).await?
        {
            return Err(AppError::not_found("repository not found"));
        }
        if range.permission == Permission::Write
            && !service::can_write_repo(&state.db, &repo, Some(uid)).await?
        {
            return Err(AppError::forbidden("repository write access required"));
        }
    }
    Ok(())
}

fn grant_missing() -> AppError {
    AppError::not_found("organization grant not found")
}

fn conflict() -> AppError {
    AppError::coded(
        StatusCode::CONFLICT,
        "ORG_GRANT_CONFLICT",
        "organization grant or request changed; inspect its current state",
    )
}

async fn visible_org(
    state: &AppState,
    name: &str,
    uid: i64,
) -> Result<organization::Model, AppError> {
    let org = org_ops::get_org_by_name(&state.db, name)
        .await?
        .ok_or_else(|| AppError::not_found("organization not found"))?;
    if !rg_core::org::can_read_org(&state.db, org.id, Some(uid)).await? {
        return Err(AppError::not_found("organization not found"));
    }
    Ok(org)
}

async fn find_grant(state: &AppState, id: i64, org_id: i64) -> Result<grant::Model, AppError> {
    grant::Entity::find_by_id(id)
        .one(&state.db)
        .await?
        .filter(|record| record.org_id == org_id && record.client_id == CLIENT)
        .ok_or_else(grant_missing)
}

async fn may_view(state: &AppState, actor: &Actor, record: &grant::Model) -> Result<(), AppError> {
    if actor.id == record.user_id
        || reviewer(state, record.user_id).await? == Some(actor.id)
        || actor.admin(state, record.org_id, false).await?
    {
        return Ok(());
    }
    Err(grant_missing())
}

async fn state_of(
    state: &AppState,
    record: &grant::Model,
    range: Option<&Bounds>,
) -> Result<(&'static str, bool), AppError> {
    let member = membership(state, record.org_id, record.user_id).await?;
    let status = if record.revoked_at.is_some() {
        "revoked"
    } else if let Some(range) = range {
        if member.is_none_or(|binding| {
            Some(binding.subject) != record.membership_id
                || binding.owner != record.owner_membership_id
        }) {
            "membership_ended"
        } else if range.expires_at <= Utc::now() {
            "expired"
        } else {
            "active"
        }
    } else {
        "pending"
    };
    Ok((status, member.is_some()))
}

async fn summary(
    state: &AppState,
    org: &organization::Model,
    actor: &Actor,
    record: grant::Model,
) -> Result<GrantSummary, AppError> {
    let range = bounds(record.bounds.as_deref())?;
    let (mut status, member) = state_of(state, &record, range.as_ref()).await?;
    let latest = request::Entity::find()
        .filter(request::Column::GrantId.eq(record.id))
        .filter(request::Column::BaseVersion.eq(record.version))
        .order_by_desc(request::Column::CreatedAt)
        .order_by_desc(request::Column::Id)
        .one(&state.db)
        .await?;
    let pending_request_id = latest
        .as_ref()
        .filter(|row| row.state == "pending" && row.review_expires_at > Utc::now())
        .map(|row| row.id.clone());
    if status == "pending" {
        status = match latest.as_ref() {
            Some(row) if row.state == "denied" => "denied",
            Some(row) if row.review_expires_at <= Utc::now() => "request_expired",
            _ => "pending",
        };
    }
    let effective = match range.as_ref() {
        Some(range) if status == "active" && record.user_id == actor.id => {
            repository_list(state, org, actor, range)
                .await?
                .into_iter()
                .filter(|repo| repo.can_read)
                .collect()
        }
        _ => Vec::new(),
    };
    let visible = match range {
        Some(range) => Some(project_bounds(state, org, actor, range).await?),
        None => None,
    };
    Ok(GrantSummary {
        id: record.id,
        org_id: record.org_id,
        user_id: record.user_id,
        client_id: record.client_id,
        version: record.version,
        state: status.into(),
        member,
        bounds: visible,
        revoked_at: record.revoked_at,
        approval_reference: record.approval_reference,
        effective,
        pending_request_id,
    })
}

async fn request_view(
    state: &AppState,
    org: &organization::Model,
    actor: &Actor,
    grant: &grant::Model,
    row: request::Model,
) -> Result<RequestView, AppError> {
    let request_state = if row.state != "pending" {
        row.state.as_str()
    } else if row.base_version != grant.version {
        "superseded"
    } else if row.review_expires_at <= Utc::now() {
        "expired"
    } else {
        "pending"
    };
    let subject = user_ops::find_by_id(&state.db, grant.user_id)
        .await?
        .ok_or_else(grant_missing)?;
    let mut requested = visible_bounds(state, org, actor, Some(&row.requested_bounds))
        .await?
        .ok_or_else(grant_missing)?;
    // Failing to display the complete proposed set must disable approval.
    let complete = requested.repository_ids.len()
        == bounds(Some(&row.requested_bounds))?.map_or(0, |range| range.repository_ids.len());
    let may_decide = request_state == "pending"
        && complete
        && actor.pat.is_none()
        && reviewer(state, grant.user_id).await? == Some(actor.id);
    // Display a ceiling in the reviewed diff, independent of the viewer's role.
    for entry in &mut requested.repositories {
        entry.can_write = false;
    }
    Ok(RequestView {
        id: row.id,
        grant_id: grant.id,
        organization: org.name.clone(),
        subject: subject.username,
        client_id: grant.client_id.clone(),
        state: request_state.into(),
        base_version: row.base_version,
        current: visible_bounds(state, org, actor, row.previous_bounds.as_deref()).await?,
        requested,
        review_expires_at: row.review_expires_at,
        may_decide,
    })
}

fn peer(addr: Option<Extension<ConnectInfo<SocketAddr>>>) -> Option<String> {
    addr.map(|Extension(ConnectInfo(addr))| addr.ip().to_string())
}

#[utoipa::path(get, path = "/org-grants/capabilities", tag = "Organizations",
    responses((status = 200, body = Capability)))]
pub async fn capabilities() -> Json<Capability> {
    Json(Capability {
        protocol_version: 1,
    })
}

#[utoipa::path(get, path = "/orgs/{name}/grants", tag = "Organizations",
    params(("name" = String, Path), ("all" = Option<bool>, Query)),
    responses((status = 200, body = [GrantSummary]), (status = 403), (status = 404)))]
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<GrantSummary>>, AppError> {
    let actor = Actor::read(&state, &headers).await?;
    let org = visible_org(&state, &name, actor.id).await?;
    let mut selection = grant::Entity::find().filter(grant::Column::OrgId.eq(org.id));
    if query.all {
        if !actor.admin(&state, org.id, false).await? {
            return Err(AppError::forbidden("organization admin required"));
        }
    } else {
        selection = selection.filter(grant::Column::UserId.eq(actor.id));
    }
    let mut results = Vec::new();
    for record in selection
        .order_by_asc(grant::Column::Id)
        .all(&state.db)
        .await?
    {
        results.push(summary(&state, &org, &actor, record).await?);
    }
    Ok(Json(results))
}

#[utoipa::path(get, path = "/orgs/{name}/grants/{id}", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)),
    responses((status = 200, body = GrantView), (status = 404)))]
pub async fn view(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, i64)>,
) -> Result<Json<GrantView>, AppError> {
    let actor = Actor::read(&state, &headers).await?;
    let org = visible_org(&state, &name, actor.id).await?;
    let record = find_grant(&state, id, org.id).await?;
    may_view(&state, &actor, &record).await?;
    let mut requests = Vec::new();
    for row in request::Entity::find()
        .filter(request::Column::GrantId.eq(id))
        .order_by_desc(request::Column::CreatedAt)
        .order_by_desc(request::Column::Id)
        .limit(HISTORY_LIMIT)
        .all(&state.db)
        .await?
    {
        requests.push(request_view(&state, &org, &actor, &record, row).await?);
    }
    let show_ip = actor.admin(&state, org.id, false).await?;
    let mut history = Vec::new();
    for entry in event::Entity::find()
        .filter(event::Column::GrantId.eq(id))
        .order_by_desc(event::Column::Id)
        .limit(HISTORY_LIMIT)
        .all(&state.db)
        .await?
    {
        history.push(EventView {
            action: entry.action,
            actor_id: entry.actor_id,
            approval_reference: entry.approval_reference,
            previous: visible_bounds(&state, &org, &actor, entry.previous_bounds.as_deref())
                .await?,
            next: visible_bounds(&state, &org, &actor, entry.new_bounds.as_deref()).await?,
            created_at: entry.created_at,
            ip_address: entry.ip_address.filter(|_| show_ip),
        });
    }
    Ok(Json(GrantView {
        grant: summary(&state, &org, &actor, record).await?,
        requests,
        history,
    }))
}

#[utoipa::path(post, path = "/orgs/{name}/grants/requests", tag = "Organizations",
    params(("name" = String, Path)), request_body = StartRequest,
    responses((status = 201, body = RequestView), (status = 403), (status = 409)))]
pub async fn start(
    State(state): State<AppState>,
    addr: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(input): Json<StartRequest>,
) -> Result<impl IntoResponse, AppError> {
    let actor = Actor::read(&state, &headers).await?;
    let pat = actor.require_pat()?;
    let org = visible_org(&state, &name, actor.id).await?;
    let member = membership(&state, org.id, actor.id)
        .await?
        .ok_or_else(|| AppError::forbidden("organization membership required"))?;
    let id = input.request_id.unwrap_or_else(Uuid::new_v4).to_string();
    let range = input.bounds;
    let existing = store::find_slot(&state, org.id, actor.id).await?;
    // Retry the original request even after its review period expires.
    if let Some(record) = &existing {
        if let Some(row) = store::replay(&state, &id, record.id, &range, pat.id).await? {
            return Ok((
                StatusCode::CREATED,
                Json(request_view(&state, &org, &actor, record, row).await?),
            ));
        }
    }
    let range = range.normalize()?;
    validate_proposal(&state, &org, actor.id, pat, &range).await?;
    let record = match existing {
        Some(record) => record,
        None => store::get_or_create(&state, org.id, actor.id).await?,
    };
    let current = bounds(record.bounds.as_deref())?;
    let previous = match current {
        Some(previous) if state_of(&state, &record, Some(&previous)).await?.0 == "active" => {
            if range.subset_of(&previous) {
                return Err(AppError::bad_request(
                    "requested bounds are already granted; use narrow for a strict subset",
                ));
            }
            record.bounds.clone()
        }
        _ => None,
    };
    let row = store::request(
        &state,
        &record,
        store::Proposal {
            id,
            range: &range,
            previous,
            member,
            pat_id: pat.id,
            ip: peer(addr),
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(request_view(&state, &org, &actor, &record, row).await?),
    ))
}

#[utoipa::path(get, path = "/orgs/{name}/grants/requests/{request_id}", tag = "Organizations",
    params(("name" = String, Path), ("request_id" = String, Path)),
    responses((status = 200, body = RequestView), (status = 404)))]
pub async fn get_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, Uuid)>,
) -> Result<Json<RequestView>, AppError> {
    let actor = Actor::read(&state, &headers).await?;
    let org = visible_org(&state, &name, actor.id).await?;
    let (record, row) = get_request_record(&state, org.id, id).await?;
    may_view(&state, &actor, &record).await?;
    Ok(Json(
        request_view(&state, &org, &actor, &record, row).await?,
    ))
}

async fn get_request_record(
    state: &AppState,
    org_id: i64,
    id: Uuid,
) -> Result<(grant::Model, request::Model), AppError> {
    let row = request::Entity::find_by_id(id.to_string())
        .one(&state.db)
        .await?
        .ok_or_else(grant_missing)?;
    let record = find_grant(state, row.grant_id, org_id).await?;
    Ok((record, row))
}

#[utoipa::path(post, path = "/orgs/{name}/grants/requests/{request_id}/decision", tag = "Organizations",
    params(("name" = String, Path), ("request_id" = String, Path)), request_body = Decision,
    responses((status = 200, body = RequestView), (status = 403), (status = 404), (status = 409)))]
pub async fn decide(
    State(state): State<AppState>,
    addr: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    uri: Uri,
    Path((name, id)): Path<(String, Uuid)>,
    Json(input): Json<Decision>,
) -> Result<Json<RequestView>, AppError> {
    let actor = browser_actor(&state, &headers, &uri).await?;
    let org = visible_org(&state, &name, actor.id).await?;
    let (mut record, row) = get_request_record(&state, org.id, id).await?;
    if reviewer(&state, record.user_id).await? != Some(actor.id) {
        return Err(grant_missing());
    }
    let decision = if input.approve { "approved" } else { "denied" };
    if row.state == decision {
        return Ok(Json(
            request_view(&state, &org, &actor, &record, row).await?,
        ));
    }
    let proposal = request_view(&state, &org, &actor, &record, row.clone()).await?;
    if proposal.state != "pending" {
        return Err(conflict());
    }
    if input.approve {
        if !proposal.may_decide {
            return Err(AppError::forbidden(
                "request includes unavailable repositories",
            ));
        }
        let binding = membership(&state, org.id, record.user_id).await?;
        if binding
            != Some(Membership {
                subject: row.membership_id,
                owner: row.owner_membership_id,
            })
        {
            return Err(conflict());
        }
        let pat = token_ops::find_by_id(&state.db, row.source_pat_id)
            .await?
            .ok_or_else(|| AppError::forbidden("source credential revoked"))?;
        let range = bounds(Some(&row.requested_bounds))?.ok_or_else(grant_missing)?;
        if range.expires_at <= Utc::now() {
            return Err(conflict());
        }
        validate_proposal(&state, &org, record.user_id, &pat, &range).await?;
    }
    let row = store::decide(&state, &record, row, actor.id, input.approve, peer(addr)).await?;
    record = find_grant(&state, record.id, org.id).await?;
    Ok(Json(
        request_view(&state, &org, &actor, &record, row).await?,
    ))
}

async fn browser_actor(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
) -> Result<Actor, AppError> {
    let authority = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .or_else(|| uri.authority().map(|value| value.as_str()));
    if headers.contains_key(header::AUTHORIZATION)
        || headers
            .get("sec-fetch-site")
            .is_some_and(|site| site != "same-origin")
        || headers.get(header::ORIGIN).is_some_and(|origin| {
            let Ok(origin) = origin
                .to_str()
                .unwrap_or_default()
                .parse::<axum::http::Uri>()
            else {
                return true;
            };
            !matches!(origin.scheme_str(), Some("http" | "https"))
                || origin.authority().map(|value| value.as_str()) != authority
        })
    {
        return Err(AppError::forbidden("same-origin browser consent required"));
    }
    let actor = Actor::read(state, headers).await?;
    if actor.pat.is_some() || !rg_core::agent::is_human_account(&state.db, actor.id).await? {
        return Err(AppError::forbidden("human browser session required"));
    }
    Ok(actor)
}

#[utoipa::path(patch, path = "/orgs/{name}/grants/{id}", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)), request_body = Narrow,
    responses((status = 200, body = GrantSummary), (status = 403), (status = 409)))]
pub async fn narrow(
    State(state): State<AppState>,
    addr: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, i64)>,
    Json(input): Json<Narrow>,
) -> Result<Json<GrantSummary>, AppError> {
    let actor = Actor::read(&state, &headers).await?;
    let org = visible_org(&state, &name, actor.id).await?;
    let record = find_grant(&state, id, org.id).await?;
    if record.user_id != actor.id {
        return Err(grant_missing());
    }
    let previous = bounds(record.bounds.as_deref())?.ok_or_else(conflict)?;
    let next = input.bounds.normalize()?;
    if record.version != input.expected_version
        || state_of(&state, &record, Some(&previous)).await?.0 != "active"
    {
        return Err(conflict());
    }
    if previous == next || !next.subset_of(&previous) {
        return Err(AppError::bad_request(
            "requested bounds must be a strict subset",
        ));
    }
    if let Some(pat) = &actor.pat {
        validate_proposal(&state, &org, actor.id, pat, &next).await?;
    }
    store::narrow(&state, &record, next.encode()?, peer(addr)).await?;
    Ok(Json(
        summary(&state, &org, &actor, find_grant(&state, id, org.id).await?).await?,
    ))
}

#[utoipa::path(post, path = "/orgs/{name}/grants/{id}/revoke", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)), request_body = ExpectedVersion,
    responses((status = 200, body = GrantSummary), (status = 403), (status = 409)))]
pub async fn revoke(
    State(state): State<AppState>,
    addr: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, i64)>,
    Json(input): Json<ExpectedVersion>,
) -> Result<Json<GrantSummary>, AppError> {
    let actor = Actor::read(&state, &headers).await?;
    let org = visible_org(&state, &name, actor.id).await?;
    let record = find_grant(&state, id, org.id).await?;
    if record.user_id != actor.id && !actor.admin(&state, org.id, true).await? {
        return Err(grant_missing());
    }
    if record.version != input.expected_version {
        if record.revoked_at.is_some()
            && record.version.checked_sub(1) == Some(input.expected_version)
        {
            return Ok(Json(summary(&state, &org, &actor, record).await?));
        }
        return Err(conflict());
    }
    store::revoke(&state, &record, actor.id, peer(addr)).await?;
    Ok(Json(
        summary(&state, &org, &actor, find_grant(&state, id, org.id).await?).await?,
    ))
}

#[derive(Serialize, ToSchema)]
pub struct Session {
    access_token: String,
    expires_at: DateTime<Utc>,
}

#[utoipa::path(post, path = "/orgs/{name}/grants/{id}/sessions", tag = "Organizations",
    params(("name" = String, Path), ("id" = i64, Path)), request_body = ExpectedVersion,
    responses((status = 200, body = Session), (status = 403), (status = 409)))]
pub async fn exchange(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((name, id)): Path<(String, i64)>,
    Json(input): Json<ExpectedVersion>,
) -> Result<impl IntoResponse, AppError> {
    if headers
        .get("x-ironforge-grant-exchange")
        .is_none_or(|v| v != "1")
    {
        return Err(AppError::forbidden(
            "organization grant exchange header required",
        ));
    }
    let actor = Actor::read(&state, &headers).await?;
    let pat = actor.require_pat()?;
    let org = visible_org(&state, &name, actor.id).await?;
    let record = find_grant(&state, id, org.id).await?;
    if record.user_id != actor.id {
        return Err(grant_missing());
    }
    let range = bounds(record.bounds.as_deref())?.ok_or_else(conflict)?;
    if record.version != input.expected_version
        || state_of(&state, &record, Some(&range)).await?.0 != "active"
    {
        return Err(conflict());
    }
    let user = user::Entity::find_by_id(actor.id)
        .one(&state.db)
        .await?
        .filter(|user| user.is_active)
        .ok_or_else(grant_missing)?;
    let session = policy::mint(&state, &record, range.expires_at, &user, pat).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(session)))
}

#[utoipa::path(get, path = "/orgs/{name}/grants/repositories", tag = "Organizations",
    params(("name" = String, Path)),
    responses((status = 200, body = [RepositoryAccess]), (status = 403)))]
pub async fn repositories(
    State(state): State<AppState>,
    access: Option<Extension<GrantAccess>>,
) -> Result<Json<Vec<RepositoryAccess>>, AppError> {
    let Extension(access) =
        access.ok_or_else(|| AppError::forbidden("organization grant session required"))?;
    let org = org_ops::get_org(&state.db, access.org_id)
        .await?
        .ok_or_else(grant_missing)?;
    let actor = Actor {
        id: access.user_id,
        pat: Some(access.pat),
    };
    Ok(Json(
        repository_list(&state, &org, &actor, &access.bounds)
            .await?
            .into_iter()
            .filter(|repo| repo.can_read)
            .collect(),
    ))
}
