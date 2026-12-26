//! Conditional release target edits.

use std::path::{Path as FsPath, PathBuf};

use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use gix::refs::FullName;
use rg_core::release::{ref_changes, service};
use rg_db::entities::release::Model as Release;
use rg_git::ref_updates::RefUpdateGuard;
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::{auth, releases::UpdateReleaseRequest, repo_content, repo_refs};
use crate::{error::AppError, AppState};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
struct TagObject {
    object_sha: String,
    commit_sha: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct ReleaseRefSnapshot {
    repo_id: i64,
    release_id: i64,
    tag_name: String,
    target_commitish: String,
    is_draft: bool,
    tag: Option<TagObject>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TargetQuery {
    target: String,
}

#[derive(Serialize, ToSchema)]
pub struct TargetPreview {
    expected: ReleaseRefSnapshot,
    commit_sha: String,
}

#[derive(Deserialize, ToSchema)]
pub struct EditTargetRequest {
    expected: ReleaseRefSnapshot,
    target: String,
    expected_commit_sha: String,
    #[serde(flatten)]
    edit: UpdateReleaseRequest,
}

struct RepoScope<'a> {
    state: &'a AppState,
    headers: &'a HeaderMap,
    owner: &'a str,
    name: &'a str,
}

impl RepoScope<'_> {
    async fn authorize<C: ConnectionTrait>(&self, db: &C) -> Result<(i64, i64), AppError> {
        let secret = &self.state.jwt_secret;
        let selected = auth::extract_claims(self.headers, secret)
            .ok_or_else(|| AppError::unauthorized("authentication required"))?;
        let actor = selected
            .sub
            .parse::<i64>()
            .map_err(|_| AppError::unauthorized("invalid token subject"))?;
        let bearer = auth::extract_bearer_claims(self.headers, secret);
        if self
            .headers
            .contains_key(super::audit::ACCESS_TOKEN_ID_HEADER)
            && bearer.is_none()
        {
            return Err(AppError::forbidden("access token is no longer valid"));
        }
        for claims in [Some(selected), bearer].into_iter().flatten() {
            if auth::validate_session(db, &claims).await.is_none() {
                return Err(AppError::forbidden("session is no longer valid"));
            }
            if let Some(token) = auth::session_access_token(db, &claims).await? {
                use rg_core::auth::pat_scope;
                if !pat_scope::has_scope(&token.scopes, "repo:write")
                    || token.ref_allowlist.is_some()
                    || token.repo_allowlist.as_deref().is_some_and(|stored| {
                        let allow = pat_scope::parse_repo_allowlist(stored);
                        !pat_scope::repo_in_allowlist(self.owner, self.name, &allow)
                    })
                {
                    return Err(AppError::forbidden("access token scope denied"));
                }
            }
        }
        let repo = rg_core::repo::service::find_repo_by_owner_name(db, self.owner, self.name)
            .await?
            .ok_or_else(|| AppError::not_found("repository not found"))?;
        rg_core::repo::service::require_current_write(db, &repo, actor).await?;
        Ok((repo.id, actor))
    }

    async fn lock(&self) -> Result<(i64, i64, PathBuf, RefUpdateGuard), AppError> {
        repo_content::validate_owner_repo(self.owner, self.name)?;
        let initial = self.authorize(&self.state.db).await?;
        let path = repo_content::existing_repo_path(self.state, self.owner, self.name)?;
        let order = RefUpdateGuard::acquire(&path).await;
        if self.authorize(&self.state.db).await? != initial {
            return Err(AppError::conflict(
                "repository or actor changed; re-read the release",
            ));
        }
        Ok((initial.0, initial.1, path, order))
    }

    async fn recheck<C: ConnectionTrait>(
        &self,
        db: &C,
        repo_id: i64,
        actor: i64,
    ) -> Result<(), AppError> {
        if self.authorize(db).await? != (repo_id, actor) {
            return Err(AppError::conflict(
                "repository or actor changed; re-read the release",
            ));
        }
        Ok(())
    }
}

fn tag_object(git: &gix::Repository, reference: &FullName) -> Result<Option<TagObject>, AppError> {
    let Some(id) = repo_refs::read_target(git, reference)? else {
        return Ok(None);
    };
    let commit = git
        .find_object(id)
        .map_err(anyhow::Error::from)?
        .peel_to_commit()
        .map_err(|_| {
            AppError::conflict("release tag does not point to a commit; use a different tag")
        })?;
    Ok(Some(TagObject {
        object_sha: id.to_string(),
        commit_sha: commit.id.to_string(),
    }))
}

fn snapshot(release: &Release, tag: Option<TagObject>) -> ReleaseRefSnapshot {
    ReleaseRefSnapshot {
        repo_id: release.repo_id,
        release_id: release.id,
        tag_name: release.tag_name.clone(),
        target_commitish: release.target_commitish.clone(),
        is_draft: release.is_draft,
        tag,
    }
}

fn change_conflict() -> AppError {
    AppError::conflict_because(
        "RELEASE_REF_CHANGED",
        false,
        "the release, tag object, or selected commit changed",
        Value::Null,
        "Inspect the current release and Git refs, then start a new operation if the new values are intended.",
    )
}

async fn inspect_target<C: ConnectionTrait>(
    db: &C,
    release: &Release,
    path: &FsPath,
    requested: &str,
    guard: Option<&EditTargetRequest>,
) -> Result<TargetPreview, AppError> {
    let reference = repo_refs::tag_ref(&release.tag_name)?;
    let path = path.to_owned();
    let target = requested.to_owned();
    let (tag, commit_sha) = tokio::task::spawn_blocking(move || -> Result<_, AppError> {
        let git = repo_content::open_repo(&path)?;
        let tag = tag_object(&git, &reference)?;
        let commit = ref_changes::resolve_edit_target(&git, &target)?;
        Ok((tag, commit.to_string()))
    })
    .await
    .map_err(AppError::internal)??;
    let expected = snapshot(release, tag);
    if guard.is_some_and(|request| {
        request.expected != expected || request.expected_commit_sha != commit_sha
    }) {
        return Err(change_conflict());
    }
    if expected
        .tag
        .as_ref()
        .is_some_and(|tag| tag.commit_sha != commit_sha)
    {
        return Err(AppError::conflict(
            "target differs from the existing Git tag; select the tagged commit or create a release under a new tag",
        ));
    }
    if release.target_commitish != commit_sha {
        if !release.is_draft {
            return Err(AppError::conflict(
                "published release targets are fixed; create a draft under a new tag",
            ));
        }
        ref_changes::require_no_proofs(db, release.id).await?;
    }
    Ok(TargetPreview {
        expected,
        commit_sha,
    })
}

#[utoipa::path(
    get, path = "/repos/{owner}/{name}/releases/{id}/target", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path), TargetQuery),
    responses((status = 200, body = TargetPreview), (status = 409, body = crate::error::ErrorResponse))
)]
pub async fn preview_target(
    State(state): State<AppState>,
    Path((owner, name, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Query(query): Query<TargetQuery>,
) -> Result<Json<TargetPreview>, AppError> {
    let scope = RepoScope {
        state: &state,
        headers: &headers,
        owner: &owner,
        name: &name,
    };
    let (repo_id, _, path, _order) = scope.lock().await?;
    let release = service::get_release(&state.db, repo_id, id).await?;
    Ok(Json(
        inspect_target(&state.db, &release, &path, &query.target, None).await?,
    ))
}

#[utoipa::path(
    patch, path = "/repos/{owner}/{name}/releases/{id}/target", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path)),
    request_body = EditTargetRequest,
    responses((status = 200, body = Value), (status = 409, body = crate::error::ErrorResponse))
)]
pub async fn edit_target(
    State(state): State<AppState>,
    Path((owner, name, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(request): Json<EditTargetRequest>,
) -> Result<Json<Release>, AppError> {
    let scope = RepoScope {
        state: &state,
        headers: &headers,
        owner: &owner,
        name: &name,
    };
    let (repo_id, actor, path, _order) = scope.lock().await?;
    let tx = service::begin_locked_release(&state.db, repo_id).await?;
    let release = service::lock_release(&tx, repo_id, id).await?;
    let preview = inspect_target(&tx, &release, &path, &request.target, Some(&request)).await?;
    scope.recheck(&tx, repo_id, actor).await?;
    let commit = (release.target_commitish != preview.commit_sha).then_some(preview.commit_sha);
    let edit = request.edit;
    let (release, published) = service::update_release_in_tx(
        &tx,
        release,
        edit.title.as_deref(),
        edit.body.as_deref(),
        edit.is_draft,
        edit.is_prerelease,
        edit.is_latest,
        commit,
    )
    .await?;
    tx.commit().await?;
    service::notify_published(&state.db, &release, published).await;
    Ok(Json(release))
}
