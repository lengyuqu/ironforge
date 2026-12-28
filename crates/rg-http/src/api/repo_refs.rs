//! Create branches and tags from existing commits and manage their Git references.

use std::path::PathBuf;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use gix::{
    hash::ObjectId,
    refs::{
        transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog},
        FullName, Target,
    },
};
use rg_core::{branch_protection::service as protection, repo};
use rg_git::{protocol::receive_pack::RefUpdate, ref_updates::RefUpdateGuard};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::repo_content::{
    delete_branch_error, dry_run_requested, existing_repo_path, open_repo,
    resolve_and_check_write_access, run_blocking, validate_owner_repo,
};
use crate::{error::AppError, AppState};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Branch,
    Tag,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Branch => "refs/heads/",
            Self::Tag => "refs/tags/",
        }
    }

    fn full_name(self, name: &str) -> Result<FullName, AppError> {
        // Keep the suffix a Git ref name and bound filesystem component lengths.
        if name.is_empty()
            || name.len() > 1024
            || name.starts_with('-')
            || name == "HEAD"
            || name.chars().any(char::is_control)
            || name.split('/').any(|part| part.len() > 255)
        {
            return Err(AppError::bad_request("invalid Git reference name"));
        }
        format!("{}{name}", self.prefix())
            .try_into()
            .map_err(|_| AppError::bad_request("invalid Git reference name"))
    }
}

#[derive(Deserialize, ToSchema)]
pub struct CreateReferenceRequest {
    name: String,
    /// A full branch or tag reference, or a full commit ID.
    source: String,
}

#[derive(Deserialize, ToSchema)]
pub struct RenameBranchRequest {
    name: String,
    new_name: String,
    expected_sha: Option<String>,
    dry_run: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
pub struct DeleteTagRequest {
    name: String,
    expected_sha: Option<String>,
    dry_run: Option<bool>,
}

#[derive(Serialize, ToSchema)]
pub struct ReferenceChange {
    pub(crate) name: String,
    /// Direct reference target. For an annotated tag, this is the tag object ID.
    pub(crate) sha: String,
    pub(crate) dry_run: bool,
}

async fn write_context(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(rg_db::entities::repository::Model, i64, PathBuf), AppError> {
    validate_owner_repo(owner, name)?;
    let (repo, user) = resolve_and_check_write_access(state, headers, owner, name).await?;
    let path = existing_repo_path(state, owner, name)?;
    Ok((repo, user.id, path))
}

pub(super) async fn check_branch_destination(
    state: &AppState,
    repo_id: i64,
    actor: i64,
    branch: &str,
) -> Result<(), AppError> {
    let rules = rg_core::branch_protection::organization::all_for_repo(&state.db, repo_id).await?;
    let target = format!("refs/heads/{branch}");
    if let Some((_, reason)) = protection::direct_push_rejections(&rules, Some(actor))
        .into_iter()
        .find(|(pattern, _)| protection::ref_matches_pattern(&target, pattern))
    {
        return Err(AppError::forbidden(reason));
    }
    if rules
        .iter()
        .any(|rule| rule.require_signed_commits && protection::rule_matches_ref(rule, &target))
    {
        return Err(AppError::forbidden(
            "this branch requires signed commits; create it with Git",
        ));
    }
    check_draft_reference(state, repo_id, branch).await
}

pub(super) async fn check_draft_reference(
    state: &AppState,
    repo_id: i64,
    branch: &str,
) -> Result<(), AppError> {
    let namespaces = rg_db::ops::agent_draft_ops::list_by_repo(&state.db, repo_id).await?;
    if namespaces.iter().any(|namespace| {
        namespace.prefix.trim_end_matches('/') == branch
            || repo::draft::namespace_covers(&namespace.prefix, branch)
    }) {
        return Err(AppError::forbidden(
            "manage draft references through the draft workflow",
        ));
    }
    Ok(())
}

pub(super) async fn check_tag<C: sea_orm::ConnectionTrait>(
    db: &C,
    repo_id: i64,
    actor: i64,
    name: &str,
) -> Result<(), AppError> {
    let rules = rg_db::ops::protected_tag_ops::list_by_repo_on(db, repo_id).await?;
    let full = format!("refs/tags/{name}");
    if let Some((_, reason)) = crate::tag_protection_rejected_refs(rules, Some(actor))
        .into_iter()
        .find(|(pattern, _)| protection::ref_matches_pattern(&full, pattern))
    {
        return Err(AppError::forbidden(reason));
    }
    Ok(())
}

fn object_id(value: &str) -> Option<ObjectId> {
    ObjectId::from_hex(value.as_bytes()).ok()
}

fn named_reference_commit(
    repo: &gix::Repository,
    full: &FullName,
) -> Result<Option<ObjectId>, AppError> {
    let mut reference = match repo
        .try_find_reference(full.as_ref())
        .map_err(|e| AppError::from(anyhow::Error::from(e)))?
    {
        Some(reference) => reference,
        None => return Ok(None),
    };
    reference
        .peel_to_commit()
        .map(|commit| Ok(Some(commit.id)))
        .map_err(|_| AppError::bad_request("source reference does not point to a commit"))?
}

fn find_commit(repo: &gix::Repository, source: &str) -> Result<ObjectId, AppError> {
    // Explicit full references are looked up verbatim and never fall back to
    // another namespace.
    for kind in [Kind::Branch, Kind::Tag] {
        if let Some(name) = source.strip_prefix(kind.prefix()) {
            let reference = kind.full_name(name)?;
            return named_reference_commit(repo, &reference)?
                .ok_or_else(|| AppError::not_found("source reference not found"));
        }
    }
    // A full commit ID names the object itself, even if a ref happens to
    // share its spelling.
    if let Some(id) = object_id(source) {
        return repo
            .find_commit(id)
            .map(|commit| commit.id)
            .map_err(|_| AppError::not_found("source commit not found"));
    }
    // A short name may be a branch or a tag. Both are tried; when both point
    // at different commits the caller must disambiguate with a full ref.
    if source.is_empty() || source.chars().any(char::is_control) {
        return Err(AppError::bad_request(
            "select a branch, tag, or full commit ID",
        ));
    }
    let branch = kind_full(Kind::Branch, source)?;
    let tag = kind_full(Kind::Tag, source)?;
    let branch_commit = named_reference_commit(repo, &branch)?;
    let tag_commit = named_reference_commit(repo, &tag)?;
    match (branch_commit, tag_commit) {
        (Some(left), Some(right)) if left != right => Err(AppError::bad_request(
            "source name is ambiguous: both a branch and a tag exist; pass refs/heads/... or refs/tags/...",
        )),
        (Some(id), _) | (None, Some(id)) => Ok(id),
        (None, None) => Err(AppError::not_found("source reference not found")),
    }
}

fn kind_full(kind: Kind, name: &str) -> Result<FullName, AppError> {
    kind.full_name(name)
        .map_err(|_| AppError::bad_request("select a branch, tag, or full commit ID"))
}

pub(super) fn read_target(
    repo: &gix::Repository,
    name: &FullName,
) -> Result<Option<ObjectId>, AppError> {
    repo.try_find_reference(name.as_ref())
        .map_err(|e| AppError::from(anyhow::Error::from(e)))?
        .map(|reference| {
            reference
                .try_id()
                .map(|id| id.detach())
                .ok_or_else(|| AppError::conflict("this reference is symbolic"))
        })
        .transpose()
}

pub(super) fn tag_ref(name: &str) -> Result<FullName, AppError> {
    Kind::Tag.full_name(name)
}

fn ensure_available(repo: &gix::Repository, full: &str) -> Result<(), AppError> {
    // Git forbids a reference both as a file and as the parent of another ref.
    // Look in the reference store so the same rule covers packed references.
    if repo
        .try_find_reference(full)
        .map_err(anyhow::Error::from)?
        .is_some()
    {
        return Err(AppError::conflict("the reference name is already in use"));
    }
    let refs = repo.references().map_err(anyhow::Error::from)?;
    if refs
        .prefixed(format!("{full}/").as_bytes())
        .map_err(anyhow::Error::from)?
        .next()
        .transpose()
        .map_err(anyhow::Error::from)?
        .is_some()
    {
        return Err(AppError::conflict("the reference name is already in use"));
    }
    for (separator, _) in full.match_indices('/').skip(2) {
        if repo
            .try_find_reference(&full[..separator])
            .map_err(anyhow::Error::from)?
            .is_some()
        {
            return Err(AppError::conflict("a parent reference already exists"));
        }
    }
    Ok(())
}

fn add_reference(name: FullName, id: ObjectId, message: &str) -> RefEdit {
    RefEdit {
        name,
        deref: false,
        change: Change::Update {
            expected: PreviousValue::MustNotExist,
            new: Target::Object(id),
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: message.into(),
            },
        },
    }
}

fn delete_reference(name: FullName, id: ObjectId) -> RefEdit {
    RefEdit {
        name,
        deref: false,
        change: Change::Delete {
            expected: PreviousValue::MustExistAndMatch(Target::Object(id)),
            log: RefLog::AndReference,
        },
    }
}

fn expected_target(
    expected: Option<&str>,
    current: ObjectId,
    dry_run: bool,
) -> Result<(), AppError> {
    let Some(expected) = expected else {
        return if dry_run {
            Ok(())
        } else {
            Err(AppError::bad_request(
                "a full expected reference ID is required",
            ))
        };
    };
    let id = object_id(expected)
        .ok_or_else(|| AppError::bad_request("invalid expected reference ID"))?;
    if id != current {
        return Err(AppError::conflict_because(
            "REF_ADVANCED",
            true,
            "the reference moved after preview",
            json!({ "current_sha": current.to_string(), "expected_sha": expected }),
            "preview the operation again",
        ));
    }
    Ok(())
}

async fn create_reference(
    state: &AppState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    kind: Kind,
    request: CreateReferenceRequest,
) -> Result<(StatusCode, Json<ReferenceChange>), AppError> {
    let (repository, actor, path) = write_context(state, headers, owner, name).await?;
    let target = kind.full_name(&request.name)?;
    let mut order = RefUpdateGuard::acquire(&path).await;
    match kind {
        Kind::Branch => {
            check_branch_destination(state, repository.id, actor, &request.name).await?
        }
        Kind::Tag => check_tag(&state.db, repository.id, actor, &request.name).await?,
    }
    if let Some(source) = request.source.strip_prefix(Kind::Branch.prefix()) {
        check_draft_reference(state, repository.id, source).await?;
    }
    let target_path = format!("{}{}", kind.prefix(), request.name);
    let source = request.source;
    let git_path = path.clone();
    let id =
        run_blocking(move || Ok(create_at(&git_path, target, &target_path, &source))).await??;
    announce_creation(
        &mut order,
        state,
        headers,
        (owner, name),
        repository.id,
        actor,
        path,
        kind,
        &request.name,
        id,
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(ReferenceChange {
            name: request.name,
            sha: id.to_string(),
            dry_run: false,
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn announce_creation(
    order: &mut RefUpdateGuard,
    state: &AppState,
    headers: &HeaderMap,
    (owner, name): (&str, &str),
    repo_id: i64,
    actor: i64,
    path: PathBuf,
    kind: Kind,
    reference_name: &str,
    id: ObjectId,
) {
    let event = match kind {
        Kind::Branch => "repo.branch_create",
        Kind::Tag => "repo.tag_create",
    };
    super::audit::record_write(
        &state.db,
        actor,
        event,
        "repo",
        Some(repo_id),
        &format!("{owner}/{name}"),
        headers,
        json!({ "name": reference_name, "sha": id.to_string() }),
    )
    .await;
    let update = reference_update(kind, reference_name, id, true);
    crate::spawn_post_push_hooks(
        order,
        state,
        (owner, name),
        path,
        vec![update],
        Some(actor),
        Vec::new(),
    );
}

fn create_at(
    path: &std::path::Path,
    target: FullName,
    target_path: &str,
    source: &str,
) -> Result<ObjectId, AppError> {
    let git = open_repo(path)?;
    ensure_available(&git, target_path)?;
    let id = find_commit(&git, source)?;
    if let Err(error) = git.edit_reference(add_reference(target, id, "create from web")) {
        ensure_available(&git, target_path)?;
        return Err(anyhow::Error::from(error).into());
    }
    Ok(id)
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/refs/branches", tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = CreateReferenceRequest, responses((status = 201, body = ReferenceChange))
)]
pub async fn create_branch(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<CreateReferenceRequest>,
) -> Result<(StatusCode, Json<ReferenceChange>), AppError> {
    create_reference(&state, &headers, &owner, &name, Kind::Branch, request).await
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/refs/tags", tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = CreateReferenceRequest, responses((status = 201, body = ReferenceChange))
)]
pub async fn create_tag(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<CreateReferenceRequest>,
) -> Result<(StatusCode, Json<ReferenceChange>), AppError> {
    create_reference(&state, &headers, &owner, &name, Kind::Tag, request).await
}

/// Write the Git ref once the caller holds the ref guard and checked the
/// existing branch policy. The issue API queues side effects after linking.
pub(super) async fn create_issue_branch_ref(
    path: &std::path::Path,
    branch: &str,
    base: &str,
) -> Result<ObjectId, AppError> {
    let path = path.to_owned();
    let target = Kind::Branch.full_name(branch)?;
    let target_path = format!("refs/heads/{branch}");
    let source = format!("refs/heads/{base}");
    run_blocking(move || Ok(create_at(&path, target, &target_path, &source))).await?
}

/// A failed link may only undo the ref this request wrote, at that exact SHA.
pub(super) async fn rollback_issue_branch(path: PathBuf, branch: &str, created: ObjectId) {
    let result = async {
        let full = Kind::Branch.full_name(branch)?;
        run_blocking(move || {
            let repo = open_repo(&path)?;
            repo.edit_reference(delete_reference(full, created))
                .map_err(|error| rg_core::error::CoreError::internal(error.to_string()))?;
            Ok(())
        })
        .await?;
        Ok::<(), AppError>(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "could not undo unlinked issue branch at its original SHA");
    }
}

fn rename_at(
    path: &std::path::Path,
    old: FullName,
    new: FullName,
    full_destination: &str,
    request: &RenameBranchRequest,
    dry_run: bool,
) -> Result<ObjectId, AppError> {
    let git = open_repo(path)?;
    if git.head_name().map_err(anyhow::Error::from)?.as_ref() == Some(&old) {
        return Err(delete_branch_error(
            repo::branch::DeleteBranchError::DefaultBranch,
        ));
    }
    let current =
        read_target(&git, &old)?.ok_or_else(|| AppError::not_found("branch not found"))?;
    expected_target(request.expected_sha.as_deref(), current, dry_run)?;
    ensure_available(&git, full_destination)?;
    if !dry_run {
        let edits = [
            add_reference(new, current, "rename branch from web"),
            delete_reference(old.clone(), current),
        ];
        if let Err(error) = git.edit_references(edits) {
            let now =
                read_target(&git, &old)?.ok_or_else(|| AppError::not_found("branch not found"))?;
            expected_target(request.expected_sha.as_deref(), now, false)?;
            ensure_available(&git, full_destination)?;
            return Err(anyhow::Error::from(error).into());
        }
    }
    Ok(current)
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/refs/branches/rename", tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = RenameBranchRequest, responses((status = 200, body = ReferenceChange))
)]
pub async fn rename_branch(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<RenameBranchRequest>,
) -> Result<Json<ReferenceChange>, AppError> {
    // A blocking Git edit can outlive a cancelled HTTP request. Keep the
    // ref guard and the link transaction alive until both steps complete.
    tokio::spawn(async move { rename_branch_inner(state, owner, name, headers, request).await })
        .await
        .map_err(anyhow::Error::from)?
}

async fn rename_branch_inner(
    state: AppState,
    owner: String,
    name: String,
    headers: HeaderMap,
    request: RenameBranchRequest,
) -> Result<Json<ReferenceChange>, AppError> {
    let (repository, actor, path) = write_context(&state, &headers, &owner, &name).await?;
    let old = Kind::Branch.full_name(&request.name)?;
    let new = Kind::Branch.full_name(&request.new_name)?;
    let dry_run = dry_run_requested(&headers, request.dry_run);
    let mut order = RefUpdateGuard::acquire(&path).await;
    let _safety = repo::ref_safety::lock_repositories(&[repository.id]).await;
    // Repository settings use this same lock when changing the default branch.
    let current = rg_db::ops::repo_ops::find_by_id(&state.db, repository.id)
        .await?
        .filter(|repo| {
            repo.org_id == repository.org_id
                && repo.owner_id == repository.owner_id
                && repo.name == repository.name
        })
        .ok_or_else(|| AppError::not_found("repository not found"))?;
    // The deletion preflight covers the old name, protection, and open PRs.
    repo::branch::delete_branch_locked(&state.db, &current, &path, &request.name, None, true)
        .await
        .map_err(delete_branch_error)?;
    check_draft_reference(&state, current.id, &request.name).await?;
    check_branch_destination(&state, current.id, actor, &request.new_name).await?;
    let full_destination = format!("refs/heads/{}", request.new_name);
    let links = rg_core::issue::stage_branch_links(
        &state.db,
        current.id,
        &request.name,
        Some(&request.new_name),
    )
    .await?;
    let previous_name = request.name.clone();
    let new_name = request.new_name.clone();
    let git_path = path.clone();
    let id = run_blocking(move || {
        Ok(rename_at(
            &git_path,
            old,
            new,
            &full_destination,
            &request,
            dry_run,
        ))
    })
    .await??;
    if let Some(tx) = links {
        if dry_run {
            tx.rollback().await?;
        } else {
            tx.commit().await?;
        }
    }
    if !dry_run {
        super::audit::record_write(
            &state.db,
            actor,
            "repo.branch_rename",
            "repo",
            Some(current.id),
            &format!("{owner}/{name}"),
            &headers,
            json!({ "previous_name": previous_name, "name": new_name, "sha": id.to_string() }),
        )
        .await;
        let updates = vec![
            reference_update(Kind::Branch, &previous_name, id, false),
            reference_update(Kind::Branch, &new_name, id, true),
        ];
        crate::spawn_post_push_hooks(
            &mut order,
            &state,
            (&owner, &name),
            path,
            updates,
            Some(actor),
            Vec::new(),
        );
    }
    Ok(Json(ReferenceChange {
        name: new_name,
        sha: id.to_string(),
        dry_run,
    }))
}

pub(super) fn remove_tag_at(
    path: &std::path::Path,
    name: FullName,
    expected: Option<&str>,
    dry_run: bool,
) -> Result<ObjectId, AppError> {
    let git = open_repo(path)?;
    let id = read_target(&git, &name)?.ok_or_else(|| AppError::not_found("tag not found"))?;
    expected_target(expected, id, dry_run)?;
    if !dry_run {
        if let Err(error) = git.edit_reference(delete_reference(name.clone(), id)) {
            let now =
                read_target(&git, &name)?.ok_or_else(|| AppError::not_found("tag not found"))?;
            expected_target(expected, now, false)?;
            return Err(anyhow::Error::from(error).into());
        }
    }
    Ok(id)
}

#[utoipa::path(
    post, path = "/repos/{owner}/{name}/refs/tags/delete", tag = "Repository Content",
    params(("owner" = String, Path), ("name" = String, Path)),
    request_body = DeleteTagRequest, responses((status = 200, body = ReferenceChange))
)]
pub async fn delete_tag(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<DeleteTagRequest>,
) -> Result<Json<ReferenceChange>, AppError> {
    let (repository, actor, path) = write_context(&state, &headers, &owner, &name).await?;
    let reference = Kind::Tag.full_name(&request.name)?;
    let dry_run = dry_run_requested(&headers, request.dry_run);
    let mut order = RefUpdateGuard::acquire(&path).await;
    check_tag(&state.db, repository.id, actor, &request.name).await?;
    if rg_db::ops::release_ops::find_by_repo_and_tag(&state.db, repository.id, &request.name)
        .await?
        .is_some()
    {
        return Err(AppError::conflict(
            "delete the release associated with this tag first",
        ));
    }
    let git_path = path.clone();
    let id = run_blocking(move || {
        Ok(remove_tag_at(
            &git_path,
            reference,
            request.expected_sha.as_deref(),
            dry_run,
        ))
    })
    .await??;
    if !dry_run {
        super::audit::record_write(
            &state.db,
            actor,
            "repo.tag_delete",
            "repo",
            Some(repository.id),
            &format!("{owner}/{name}"),
            &headers,
            json!({ "name": request.name, "sha": id.to_string() }),
        )
        .await;
        let update = reference_update(Kind::Tag, &request.name, id, false);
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
    Ok(Json(ReferenceChange {
        name: request.name,
        sha: id.to_string(),
        dry_run,
    }))
}

pub(super) fn reference_update(kind: Kind, name: &str, id: ObjectId, created: bool) -> RefUpdate {
    let zero = id.kind().null().to_string();
    let object = id.to_string();
    let (old_sha, new_sha) = if created {
        (zero, object)
    } else {
        (object, zero)
    };
    RefUpdate {
        old_sha,
        new_sha,
        refname: format!("{}{name}", kind.prefix()),
        status: "ok".to_string(),
        message: String::new(),
    }
}
