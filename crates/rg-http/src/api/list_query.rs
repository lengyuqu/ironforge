//! Advanced repository list queries share search predicates and list row types.

use axum::http::{HeaderMap, StatusCode};
use rg_core::search::{
    filters::{Kind, SearchFilters},
    service,
};
use serde::Serialize;

use super::org_grants::GrantAccess;
use super::repo_access::require_scoped_read;
use crate::{
    error::AppError,
    pagination::{PaginatedResponse, PaginationParams},
    AppState,
};

pub(super) async fn within_budget<T>(
    work: impl std::future::Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    tokio::time::timeout(std::time::Duration::from_secs(30), work)
        .await
        .map_err(|_| {
            AppError::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "SCOPED_SEARCH_TIMEOUT",
                "advanced list query exceeded its server time budget",
            )
        })?
}

pub(super) fn filters<'a>(
    query: Option<&str>,
    kind: Kind,
    values: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    labels: impl IntoIterator<Item = &'a str>,
) -> Result<SearchFilters, AppError> {
    if query.is_some_and(|text| text.trim().is_empty() || text.len() > 4096) {
        return Err(AppError::bad_request("query must contain 1–4096 bytes"));
    }
    let mut filters = SearchFilters::parse_advanced(query.unwrap_or_default(), kind)
        .map_err(|error| AppError::bad_request(error.0))?;
    if filters.repo.is_some() || !filters.owners.is_empty() {
        return Err(AppError::bad_request(
            "repository and owner qualifiers are not allowed in repository list queries",
        ));
    }
    for (name, value) in values {
        if let Some(value) = value {
            filters
                .apply_explicit(name, value, kind)
                .map_err(|error| AppError::bad_request(error.0))?;
        }
    }
    for label in labels {
        filters
            .apply_explicit("label", label, kind)
            .map_err(|error| AppError::bad_request(error.0))?;
    }
    if filters.refinements.match_fields.is_some() && !filters.has_text() {
        return Err(AppError::bad_request("match requires search text"));
    }
    // Repository list tokens do not carry project authorization. The global
    // search route independently checks project grants and token scope.
    if filters.refinements.project.is_some() {
        return Err(AppError::bad_request(
            "project filters require global issue or PR search",
        ));
    }
    filters
        .validate(kind)
        .map_err(|error| AppError::bad_request(error.0))?;
    Ok(filters)
}

pub(super) struct Scope<'a> {
    pub state: &'a AppState,
    pub headers: &'a HeaderMap,
    pub owner: &'a str,
    pub name: &'a str,
    pub grant: Option<&'a GrantAccess>,
}

impl Scope<'_> {
    async fn verify_read(&self) -> Result<i64, AppError> {
        let repository =
            require_scoped_read(self.state, self.headers, self.owner, self.name).await?;
        super::org_grants::ensure_repository(self.grant, &repository)?;
        Ok(repository.id)
    }

    pub(super) async fn search(
        &self,
        kind: Kind,
        mut filters: SearchFilters,
        pagination: &PaginationParams,
    ) -> Result<QueryPage, AppError> {
        let guard = rg_core::repo::service::lock_repository_lifecycle().await;
        let repository_id = self.verify_read().await?;
        let actor = super::auth::extract_user_id(self.headers, &self.state.jwt_secret);
        super::search::resolve_me(&mut filters, actor, self.state)
            .await
            .map_err(AppError::bad_request)?;
        let (hits, total) = service::search_repository(
            &self.state.db,
            filters,
            kind,
            actor,
            repository_id,
            pagination.page,
            pagination.per_page,
        )
        .await?;
        Ok(QueryPage {
            repository_id,
            ids: hits.into_iter().map(|hit| hit.id).collect(),
            total: total as u64,
            _guard: guard,
        })
    }

    pub(super) async fn respond<T: Serialize>(
        &self,
        page: QueryPage,
        rows: Vec<T>,
        pagination: &PaginationParams,
    ) -> Result<axum::Json<serde_json::Value>, AppError> {
        if self.verify_read().await? != page.repository_id || rows.len() != page.ids.len() {
            return Err(scope_changed());
        }
        let mut body = serde_json::to_value(PaginatedResponse::new(rows, pagination, page.total))
            .map_err(AppError::internal)?;
        body["applied_filters"] = serde_json::json!(["advanced_query_v1"]);
        body["repository_id"] = serde_json::json!(page.repository_id);
        Ok(axum::Json(body))
    }
}

pub(super) struct QueryPage {
    pub repository_id: i64,
    pub ids: Vec<i64>,
    total: u64,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

pub(super) fn in_search_order<T>(
    rows: Vec<T>,
    get_id: impl Fn(&T) -> i64,
    page: &QueryPage,
) -> Result<Vec<T>, AppError> {
    let mut by_id: std::collections::HashMap<_, _> =
        rows.into_iter().map(|row| (get_id(&row), row)).collect();
    page.ids
        .iter()
        .map(|id| by_id.remove(id).ok_or_else(scope_changed))
        .collect()
}

fn scope_changed() -> AppError {
    AppError::coded(
        StatusCode::CONFLICT,
        "SEARCH_SCOPE_CHANGED",
        "advanced list changed during lookup; retry the whole list",
    )
}
