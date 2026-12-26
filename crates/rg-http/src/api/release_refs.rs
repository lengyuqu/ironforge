//! Conditional release edits and release-first Git tag cleanup.

use std::path::{Path as FsPath, PathBuf};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use gix::{
    refs::{FullName, TargetRef},
    ObjectId,
};
use rg_core::release::{ref_changes, service};
use rg_db::entities::release::{self, Model as Release};
use rg_git::ref_updates::RefUpdateGuard;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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

#[derive(Serialize, ToSchema)]
pub struct CleanupResult {
    release_deleted: bool,
    release_id: i64,
    tag_name: String,
    expected_tag_object_sha: Option<String>,
    tag_status: &'static str,
    tag_http_status: Option<u16>,
    hint: Option<&'static str>,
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
        let repo = rg_core::repo::service::find_repo_by_owner_name_on(db, self.owner, self.name)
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

/// A historical release may store the literal tag or a revision expression
/// based on that tag. A canonical commit ID is independent of the tag name.
async fn require_unshared_release_tag<C: ConnectionTrait>(
    db: &C,
    repo_id: i64,
    release_id: i64,
    name: &str,
) -> Result<(), AppError> {
    let uses_tag = |target: &str| {
        [name, &format!("refs/tags/{name}")].iter().any(|base| {
            target
                .strip_prefix(base)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(['^', '~', ':', '@']))
        })
    };
    let others = release::Entity::find()
        .select_only()
        .column(release::Column::TagName)
        .column(release::Column::TargetCommitish)
        .filter(release::Column::RepoId.eq(repo_id))
        .filter(release::Column::Id.ne(release_id))
        .into_tuple::<(String, String)>()
        .all(db)
        .await?;
    if others
        .iter()
        .any(|(tag, target)| tag == name || uses_tag(target.trim()))
    {
        return Err(AppError::conflict(
            "another release uses this tag; inspect the dependent release and keep the tag",
        ));
    }
    Ok(())
}

fn require_unshared_git_tag(
    git: &gix::Repository,
    tag: &FullName,
    id: ObjectId,
) -> Result<(), AppError> {
    let refs = git.references().map_err(anyhow::Error::from)?;
    for reference in refs.all().map_err(anyhow::Error::from)? {
        let reference = reference.map_err(anyhow::Error::from)?;
        if reference.name() == tag.as_ref() {
            continue;
        }
        let shared = match reference.target() {
            TargetRef::Symbolic(name) => name == tag.as_ref(),
            TargetRef::Object(target) if reference.name().as_bstr().starts_with(b"refs/tags/") => {
                let mut object = target.to_owned();
                loop {
                    if object == id {
                        break true;
                    }
                    let data = git.find_object(object).map_err(anyhow::Error::from)?;
                    let Ok(annotation) = data.try_into_tag() else {
                        break false;
                    };
                    object = annotation
                        .target_id()
                        .map_err(anyhow::Error::from)?
                        .detach();
                    // A distinct annotated tag can point to the same commit
                    // independently. Only a shared direct or nested tag object
                    // counts as an alias here.
                    if object == id && git.find_commit(id).is_ok() {
                        break false;
                    }
                }
            }
            _ => false,
        };
        if shared {
            return Err(AppError::conflict(
                "another Git ref uses this tag or its object; inspect the shared refs and keep the tag",
            ));
        }
    }
    Ok(())
}

fn inspect_cleanup_tag(path: &FsPath, release: &Release) -> Result<Option<TagObject>, AppError> {
    let git = repo_content::open_repo(path)?;
    let reference = repo_refs::tag_ref(&release.tag_name)?;
    let tag = tag_object(&git, &reference)?;
    if let Some(tag) = &tag {
        let recorded = rg_core::repo::refs::resolve_ref_commit(&git, &release.target_commitish)
            .map_err(|_| {
                AppError::conflict(
                    "release target cannot be resolved; verify its history and keep the tag",
                )
            })?;
        if tag.commit_sha != recorded.to_string() {
            return Err(AppError::conflict(
                "Git tag disagrees with the release target; inspect both objects and keep the tag",
            ));
        }
        let id = ObjectId::from_hex(tag.object_sha.as_bytes()).map_err(anyhow::Error::from)?;
        require_unshared_git_tag(&git, &reference, id)?;
    }
    Ok(tag)
}

async fn inspect_cleanup<C: ConnectionTrait>(
    db: &C,
    release: &Release,
    actor: i64,
    path: &FsPath,
) -> Result<ReleaseRefSnapshot, AppError> {
    ref_changes::require_no_proofs(db, release.id).await?;
    let repository_path = path.to_owned();
    let candidate = release.clone();
    let tag = super::repo_content::run_blocking(move || {
        Ok(inspect_cleanup_tag(&repository_path, &candidate))
    })
    .await??;
    if tag.is_some() {
        repo_refs::check_tag(db, release.repo_id, actor, &release.tag_name).await?;
        require_unshared_release_tag(db, release.repo_id, release.id, &release.tag_name).await?;
    }
    Ok(snapshot(release, tag))
}

#[utoipa::path(
    get, path = "/repos/{owner}/{name}/releases/{id}/cleanup-tag", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path)),
    responses((status = 200, body = ReleaseRefSnapshot), (status = 409, body = crate::error::ErrorResponse))
)]
pub async fn preview_cleanup(
    State(state): State<AppState>,
    Path((owner, name, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Json<ReleaseRefSnapshot>, AppError> {
    let scope = RepoScope {
        state: &state,
        headers: &headers,
        owner: &owner,
        name: &name,
    };
    let (repo_id, actor, path, _order) = scope.lock().await?;
    let release = service::get_release(&state.db, repo_id, id).await?;
    Ok(Json(
        inspect_cleanup(&state.db, &release, actor, &path).await?,
    ))
}

async fn finish_cleanup(
    scope: &RepoScope<'_>,
    release: &Release,
    actor: i64,
    path: &FsPath,
    expected: &TagObject,
) -> Result<ObjectId, AppError> {
    let tx = service::begin_locked_release(&scope.state.db, release.repo_id).await?;
    scope.recheck(&tx, release.repo_id, actor).await?;
    repo_refs::check_tag(&tx, release.repo_id, actor, &release.tag_name).await?;
    require_unshared_release_tag(&tx, release.repo_id, release.id, &release.tag_name).await?;

    let path = path.to_owned();
    let tag = release.tag_name.clone();
    let expected = expected.object_sha.clone();
    // The repository lock remains held through the ref edit. The expected
    // value passed to gix is the raw tag object, including for annotations.
    let result =
        super::repo_content::run_blocking(move || Ok(remove_unshared_tag(&path, &tag, &expected)))
            .await?;
    if let Err(error) = tx.rollback().await {
        tracing::warn!(%error, "failed to release cleanup transaction");
    }
    result
}

fn remove_unshared_tag(path: &FsPath, name: &str, expected: &str) -> Result<ObjectId, AppError> {
    let reference = repo_refs::tag_ref(name)?;
    let git = repo_content::open_repo(path)?;
    let id = repo_refs::read_target(&git, &reference)?
        .ok_or_else(|| AppError::not_found("tag is absent"))?;
    if id.to_string() != expected {
        return Err(change_conflict());
    }
    require_unshared_git_tag(&git, &reference, id)?;
    repo_refs::remove_tag_at(path, reference, Some(expected), false)
}

fn tag_readback(path: &FsPath, name: &str, expected: &str) -> Result<&'static str, AppError> {
    let git = repo_content::open_repo(path)?;
    Ok(
        match repo_refs::read_target(&git, &repo_refs::tag_ref(name)?)? {
            None => "missing",
            Some(id) if id.to_string() == expected => "retained",
            Some(_) => "changed",
        },
    )
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/releases/{id}/cleanup-tag", tag = "Releases",
    params(("owner" = String, Path), ("name" = String, Path), ("id" = i64, Path)),
    request_body = ReleaseRefSnapshot,
    responses((status = 200, body = CleanupResult), (status = 409, body = crate::error::ErrorResponse))
)]
pub async fn delete_and_cleanup(
    State(state): State<AppState>,
    Path((owner, name, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
    Json(expected): Json<ReleaseRefSnapshot>,
) -> Result<Json<CleanupResult>, AppError> {
    let scope = RepoScope {
        state: &state,
        headers: &headers,
        owner: &owner,
        name: &name,
    };
    let (repo_id, actor, path, mut order) = scope.lock().await?;
    let tx = service::begin_locked_release(&state.db, repo_id).await?;
    let release = service::lock_release(&tx, repo_id, id).await?;
    if inspect_cleanup(&tx, &release, actor, &path).await? != expected {
        return Err(change_conflict());
    }
    scope.recheck(&tx, repo_id, actor).await?;
    service::delete_release_in_tx(&tx, id).await?;
    tx.commit().await?;

    let mut result = CleanupResult {
        release_deleted: true,
        release_id: id,
        tag_name: release.tag_name.clone(),
        expected_tag_object_sha: expected.tag.as_ref().map(|tag| tag.object_sha.clone()),
        tag_status: "absent",
        tag_http_status: None,
        hint: None,
    };
    if let Some(tag) = &expected.tag {
        match finish_cleanup(&scope, &release, actor, &path, tag).await {
            Ok(object) => {
                result.tag_status = "deleted";
                super::audit::record_write(
                    &state.db,
                    actor,
                    "repo.tag_delete",
                    "repo",
                    Some(repo_id),
                    &format!("{owner}/{name}"),
                    &headers,
                    json!({ "name": release.tag_name, "sha": object.to_string() }),
                )
                .await;
                let update = repo_refs::reference_update(
                    repo_refs::Kind::Tag,
                    &release.tag_name,
                    object,
                    false,
                );
                crate::spawn_post_push_hooks(
                    &mut order,
                    &state,
                    (&owner, &name),
                    path,
                    vec![update],
                    Some(actor),
                    Vec::new(),
                );
            }
            Err(error) => {
                let status = error.status();
                tracing::warn!(repo_id, release_id = id, %error, "release deleted but tag cleanup did not complete");
                result.tag_http_status = Some(status.as_u16());
                result.tag_status =
                    if matches!(status, StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) {
                        "forbidden"
                    } else {
                        tag_readback(&path, &release.tag_name, &tag.object_sha)
                            .unwrap_or("unconfirmed")
                    };
                result.hint = Some(
                    "Inspect the current Git tag and its object ID. If it is still the expected object and deletion is allowed, use the guarded tag-delete API with that ID. Do not rerun release deletion.",
                );
            }
        }
    }
    service::notify_deleted(&state.db, &release).await;
    Ok(Json(result))
}
