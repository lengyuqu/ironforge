//! Repository archive download.
//!
//! GET /api/v1/repos/{owner}/{name}/archive/{sha}.zip
//! GET /api/v1/repos/{owner}/{name}/archive/{sha}.tar.gz

use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};

use crate::api::auth::{extract_ci_job_claims, extract_user_id};
use crate::error::AppError;

/// GET /api/v1/repos/{owner}/{name}/archive/{sha}.zip
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/archive/{archive}",
    tag = "Repositories",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("archive" = String, Path, description = "Archive filename (e.g. main.zip, v1.0.tar.gz)"),
    ),
    responses(
        (status = 200, description = "Archive binary stream", content_type = "application/zip"),
        (status = 400, description = "Unsupported archive format"),
        (status = 404, description = "Repository not found"),
    ),
)]
pub async fn download_archive(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, archive)): Path<(String, String, String)>,
) -> impl IntoResponse {
    // axum 0.8 allows only one parameter per path segment, so the filename
    // (`<sha>.<ext>`) arrives as a single `{archive}` segment that we split
    // here. `.tar.gz`/`.tgz` are checked before `.zip`.
    let (sha, ext) = if let Some(s) = archive.strip_suffix(".tar.gz") {
        (s.to_string(), "tar.gz")
    } else if let Some(s) = archive.strip_suffix(".tgz") {
        (s.to_string(), "tgz")
    } else if let Some(s) = archive.strip_suffix(".zip") {
        (s.to_string(), "zip")
    } else {
        return AppError::bad_request("Unsupported format").into_response();
    };

    let repo = match rg_core::repo::service::find_repo_by_owner_name(&state.db, &owner, &name).await
    {
        Ok(Some(repo)) => repo,
        Ok(None) => {
            return AppError::not_found("repository not found").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    };

    let actor_id = extract_user_id(&headers, &state.jwt_secret);
    match rg_core::repo::service::can_read_repo(&state.db, &repo, actor_id).await {
        Ok(true) => {}
        Ok(false)
            if actor_id.is_none()
                && extract_ci_job_claims(&headers, &state.jwt_secret, repo.id, "repo:read")
                    .is_some() => {}
        Ok(false) if repo.is_private && actor_id.is_none() => {
            return AppError::unauthorized("authentication required").into_response();
        }
        Ok(false) => {
            return AppError::forbidden("access denied").into_response();
        }
        Err(e) => {
            return AppError::internal(e).into_response();
        }
    }

    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, name));
    if !repo_path.exists() {
        return AppError::not_found("repository data not found").into_response();
    }

    let format_flag = match ext {
        "zip" => "zip",
        "tar.gz" | "tgz" => "tar.gz",
        _ => return AppError::bad_request("Unsupported format").into_response(),
    };

    let mime = match ext {
        "zip" => "application/zip",
        _ => "application/gzip",
    };

    let format = match format_flag {
        "zip" => rg_git::ops::ArchiveFormat::Zip,
        _ => rg_git::ops::ArchiveFormat::TarGz,
    };

    let sha_for_task = sha.clone();
    let output = match tokio::task::spawn_blocking(move || {
        rg_git::ops::archive(&repo_path, &sha_for_task, format)
    })
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return AppError::bad_request("Invalid ref or SHA").into_response(),
        Err(e) => return AppError::internal(e.to_string()).into_response(),
    };

    let label = sha
        .strip_prefix("refs/tags/")
        .or_else(|| sha.strip_prefix("refs/heads/"))
        .unwrap_or(&sha);
    let length = if matches!(label.len(), 40 | 64) && label.bytes().all(|b| b.is_ascii_hexdigit()) {
        7
    } else {
        64
    };
    let label: String = label
        .chars()
        .take(length)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let filename = format!("{}-{}.{}", name, label, ext);

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename=\"{}\"", filename),
            ),
        ],
        output,
    )
        .into_response()
}

/// GET /api/v1/repos/{owner}/{name}/releases/{id}/archive/{archive}
///
/// Source archive for a release's resolved target commit. The response
/// carries `x-commit-sha` with the exact commit the archive was built from.
#[utoipa::path(
    get,
    path = "/repos/{owner}/{name}/releases/{id}/archive/{archive}",
    tag = "Releases",
    params(
        ("owner" = String, Path, description = "Repository owner"),
        ("name" = String, Path, description = "Repository name"),
        ("id" = i64, Path, description = "Release id"),
        ("archive" = String, Path, description = "Archive filename (source.zip or source.tar.gz)"),
    ),
    responses(
        (status = 200, description = "Archive binary stream", content_type = "application/zip"),
        (status = 400, description = "Unsupported archive format"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Release or target not found"),
    ),
)]
pub async fn download_release_archive(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((owner, name, id, archive)): Path<(String, String, i64, String)>,
) -> impl IntoResponse {
    let ext = if archive.ends_with(".tar.gz") {
        "tar.gz"
    } else if archive.ends_with(".tgz") {
        "tgz"
    } else if archive.ends_with(".zip") {
        "zip"
    } else {
        return AppError::bad_request("Unsupported format").into_response();
    };
    let repo = match super::repo_access::require_read(&state, &headers, &owner, &name).await {
        Ok(repo) => repo,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = rg_core::platform::validate_repo_path(&owner) {
        return AppError::bad_request(e.to_string()).into_response();
    }
    if let Err(e) = rg_core::platform::validate_repo_path(&name) {
        return AppError::bad_request(e.to_string()).into_response();
    }

    let release = match rg_core::release::service::get_release(&state.db, repo.id, id).await {
        Ok(release) => release,
        Err(e) => return AppError::from(e).into_response(),
    };
    let repo_path = state.repo_root.join(format!("{}/{}.git", owner, name));
    if !repo_path.exists() {
        return AppError::not_found("repository data not found").into_response();
    }
    let commit_sha = match rg_core::release::service::resolve_release_target(
        &repo_path,
        &release.target_commitish,
    ) {
        Ok(sha) => sha,
        Err(e) => return AppError::from(e).into_response(),
    };
    let format = match ext {
        "zip" => rg_git::ops::ArchiveFormat::Zip,
        _ => rg_git::ops::ArchiveFormat::TarGz,
    };
    let mime = match ext {
        "zip" => "application/zip",
        _ => "application/gzip",
    };
    let archive_sha = commit_sha.clone();
    let repo_path_clone = repo_path.clone();
    let output = match tokio::task::spawn_blocking(move || {
        rg_git::ops::archive(&repo_path_clone, &archive_sha, format)
    })
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return AppError::internal("failed to build release archive").into_response(),
        Err(e) => return AppError::internal(e.to_string()).into_response(),
    };

    let short: String = commit_sha.chars().take(7).collect();
    let filename = format!("{}-{}.{}", name, short, ext);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", filename),
            ),
            (
                axum::http::HeaderName::from_static("x-commit-sha"),
                commit_sha.clone(),
            ),
        ],
        output,
    )
        .into_response()
}
