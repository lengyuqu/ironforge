use std::collections::HashMap;

use axum::{
    extract::{FromRequestParts, MatchedPath, Path, Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rg_core::repo::features::{self, Feature};

use crate::{error::AppError, AppState};

/// Match the route template and read decoded path parameters. Reading the raw
/// URI here would let differently encoded repository names miss the guard.
pub(crate) async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let feature = request.extensions().get::<MatchedPath>().and_then(|path| {
        let route = path.as_str();
        let route = route.strip_prefix("/api/v1").unwrap_or(route);
        if route == "/ai/repos/{owner}/{name}/issues" {
            return Some(Feature::Issues);
        }
        let suffix = route.strip_prefix("/repos/{owner}/{name}/")?;
        match suffix.split('/').next() {
            Some("issues" | "issue_templates" | "issue_config") => Some(Feature::Issues),
            Some("wiki") => Some(Feature::Wiki),
            _ => None,
        }
    });
    let Some(feature) = feature else {
        return next.run(request).await;
    };
    let (mut parts, body) = request.into_parts();
    let Path(path) =
        match Path::<HashMap<String, String>>::from_request_parts(&mut parts, &state).await {
            Ok(path) => path,
            Err(error) => return error.into_response(),
        };
    if let (Some(owner), Some(name)) = (path.get("owner"), path.get("name")) {
        let resolved = super::repo_access::resolve_repo(&state, owner, name).await;
        if let Ok(repo) = resolved {
            if let Err(error) = features::require(&state.db, repo.id, feature).await {
                // Preserve access checks for private repositories and CI callers.
                if let Err(access) =
                    super::repo_access::require_read(&state, &parts.headers, owner, name).await
                {
                    return access.into_response();
                }
                return AppError::from(error).into_response();
            }
        }
    }
    next.run(Request::from_parts(parts, body)).await
}
