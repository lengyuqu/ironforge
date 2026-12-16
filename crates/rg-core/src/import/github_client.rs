//! GitHub REST API v3 client for data migration import.
//!
//! Provides typed API calls to fetch repository data (issues, PRs,
//! labels, milestones, releases, wiki) from GitHub.com or GitHub
//! Enterprise Server instances.

use anyhow::{Context, Result};
use reqwest::{header, Client};
use serde::{Deserialize, Serialize};

/// GitHub API client.
pub struct GitHubClient {
    client: Client,
    base_url: String,
    #[allow(dead_code)]
    token: String,
}

/// Repository metadata from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRepo {
    pub id: i64,
    pub name: String,
    pub full_name: String,
    pub description: Option<String>,
    pub private: bool,
    pub visibility: Option<String>,
    #[serde(default)]
    pub internal: bool,
    pub default_branch: String,
    pub html_url: String,
    pub clone_url: String,
    pub owner: GitHubUser,
    /// Repository topics. Gitea omits the field on older versions.
    #[serde(default, deserialize_with = "vec_or_null")]
    pub topics: Vec<String>,
    /// Homepage URL. Gitea calls the same field `website`.
    #[serde(default, alias = "website")]
    pub homepage: Option<String>,
    /// License metadata. GitHub sends an object, Gitea a string or null.
    #[serde(default, deserialize_with = "deserialize_license")]
    pub license: Option<GitHubLicense>,
}

/// License object from a GitHub/Gitea repository response.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GitHubLicense {
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub spdx_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// User from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubUser {
    pub id: i64,
    pub login: String,
    pub email: Option<String>,
    pub avatar_url: Option<String>,
    #[serde(rename = "type")]
    pub user_type: Option<String>,
}

/// Issue from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubIssue {
    pub number: i64,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub labels: Vec<GitHubLabel>,
    pub milestone: Option<GitHubMilestone>,
    pub user: Option<GitHubUser>,
    #[serde(default, deserialize_with = "vec_or_null")]
    pub assignees: Vec<GitHubUser>,
    pub comments: i64,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub pull_request: Option<serde_json::Value>, // present if issue is a PR
}

/// Pull Request from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubPR {
    pub number: i64,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub merged: Option<bool>,
    pub merged_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
    pub user: Option<GitHubUser>,
    pub head: GitHubRef,
    pub base: GitHubRef,
    pub labels: Vec<GitHubLabel>,
    pub milestone: Option<GitHubMilestone>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
}

/// Git reference in a PR.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRef {
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub sha: String,
    pub label: Option<String>,
    pub repo: Option<GitHubRepo>,
}

/// Label from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubLabel {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

/// Milestone from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubMilestone {
    /// GitHub numbers milestones; Gitea does not. Nothing here reads it — the
    /// import maps milestones by title — but a required field made every Gitea
    /// milestone fail to deserialize, which took the whole migration down at
    /// the milestone stage. Found by running one against a real Gitea 1.22.
    #[serde(default)]
    pub number: i64,
    pub title: String,
    pub description: Option<String>,
    pub state: String,
    pub due_on: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
}

/// Release from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub id: i64,
    pub tag_name: String,
    pub name: Option<String>,
    pub body: Option<String>,
    pub prerelease: bool,
    pub draft: bool,
    /// Gitea sends `null` (and only has `published_at`); GitHub always sends a
    /// string. Nothing reads it, so an absent value is not worth defaulting to
    /// a fake timestamp.
    #[serde(default)]
    pub created_at: Option<String>,
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

/// Release asset from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub download_count: i64,
    #[serde(default)]
    pub browser_download_url: String,
    #[serde(default)]
    pub created_at: String,
    /// API URL of the asset (`.../releases/assets/{id}`); optional because
    /// Gitea sends a different shape.
    #[serde(default)]
    pub url: Option<String>,
}

/// Webhook configuration from a GitHub/Gitea repository response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubWebhook {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub active: bool,
    #[serde(default, deserialize_with = "vec_or_null")]
    pub events: Vec<String>,
    #[serde(default)]
    pub config: GitHubWebhookConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GitHubWebhookConfig {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
}

/// Issue/PR comment from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubComment {
    pub id: i64,
    pub body: Option<String>,
    pub user: Option<GitHubUser>,
    pub created_at: String,
    pub updated_at: String,
}

/// Pull Request review from GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubReview {
    pub id: i64,
    pub user: Option<GitHubUser>,
    pub state: String, // "APPROVED", "CHANGES_REQUESTED", "COMMENTED"
    pub body: Option<String>,
    pub submitted_at: Option<String>,
}

impl GitHubClient {
    /// Create a new GitHub API client.
    ///
    /// `base_url` should be `https://api.github.com` for GitHub.com
    /// or `https://<hostname>/api/v3` for GitHub Enterprise Server.
    pub fn new(token: String, base_url: Option<String>) -> Self {
        let base = base_url.unwrap_or_else(|| "https://api.github.com".to_string());
        let mut headers = header::HeaderMap::new();
        if !token.is_empty() {
            headers.insert(
                header::AUTHORIZATION,
                header::HeaderValue::from_str(&format!("Bearer {token}")).expect("invalid token"),
            );
        }
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/vnd.github.v3+json"),
        );
        headers.insert(
            "X-GitHub-Api-Version",
            header::HeaderValue::from_static("2022-11-28"),
        );

        let client = Client::builder()
            .default_headers(headers)
            .user_agent("IronForge/0.1")
            .build()
            .expect("failed to build HTTP client");

        Self {
            client,
            base_url: base,
            token,
        }
    }

    /// Get repository metadata.
    pub async fn get_repo(&self, owner: &str, repo: &str) -> Result<GitHubRepo> {
        let url = format!("{}/repos/{}/{}", self.base_url, owner, repo);
        let resp = self.client.get(&url).send().await.context("get repo")?;
        Self::handle_response(resp).await
    }

    /// List all labels for a repository.
    pub async fn list_labels(&self, owner: &str, repo: &str) -> Result<Vec<GitHubLabel>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/labels?per_page=100",
                self.base_url, owner, repo
            ),
        )
        .await
    }

    /// List milestones for a repository.
    pub async fn list_milestones(&self, owner: &str, repo: &str) -> Result<Vec<GitHubMilestone>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/milestones?state=all&per_page=100",
                self.base_url, owner, repo
            ),
        )
        .await
    }

    /// List all issues (excluding pull requests) for a repository.
    pub async fn list_issues(&self, owner: &str, repo: &str) -> Result<Vec<GitHubIssue>> {
        // GitHub's /issues endpoint returns both issues and PRs.
        // We filter out PRs on our side since PRs are fetched separately.
        let raw: Vec<GitHubIssue> = Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/issues?state=all&per_page=100",
                self.base_url, owner, repo
            ),
        )
        .await?;
        // Filter out pull requests (they have a pull_request field)
        Ok(raw
            .into_iter()
            .filter(|i| i.pull_request.is_none())
            .collect())
    }

    /// List pull requests for a repository.
    pub async fn list_pull_requests(&self, owner: &str, repo: &str) -> Result<Vec<GitHubPR>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/pulls?state=all&per_page=100",
                self.base_url, owner, repo
            ),
        )
        .await
    }

    /// List comments for an issue.
    pub async fn list_issue_comments(
        &self,
        owner: &str,
        repo: &str,
        issue_number: i64,
    ) -> Result<Vec<GitHubComment>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/issues/{}/comments?per_page=100",
                self.base_url, owner, repo, issue_number
            ),
        )
        .await
    }

    /// List reviews for a pull request.
    pub async fn list_pr_reviews(
        &self,
        owner: &str,
        repo: &str,
        pr_number: i64,
    ) -> Result<Vec<GitHubReview>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/pulls/{}/reviews?per_page=100",
                self.base_url, owner, repo, pr_number
            ),
        )
        .await
    }

    /// List releases for a repository.
    pub async fn list_releases(&self, owner: &str, repo: &str) -> Result<Vec<GitHubRelease>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/releases?per_page=100",
                self.base_url, owner, repo
            ),
        )
        .await
    }

    /// List repository webhooks.
    pub async fn list_webhooks(&self, owner: &str, repo: &str) -> Result<Vec<GitHubWebhook>> {
        Self::paginate_all(
            &self.client,
            &format!(
                "{}/repos/{}/{}/hooks?per_page=100",
                self.base_url, owner, repo
            ),
        )
        .await
    }

    /// Download one release asset. GitHub and GitHub Enterprise serve the API
    /// asset endpoint with `Accept: application/octet-stream`; Gitea uses the
    /// browser download URL instead.
    pub async fn download_release_asset(
        &self,
        owner: &str,
        repo: &str,
        asset: &GitHubAsset,
    ) -> Result<Vec<u8>> {
        let (url, accept) = if self.base_url.contains("/api/v1") {
            if asset.browser_download_url.is_empty() {
                anyhow::bail!("release asset has no download URL");
            }
            (asset.browser_download_url.clone(), None)
        } else {
            (
                format!(
                    "{}/repos/{}/{}/releases/assets/{}",
                    self.base_url, owner, repo, asset.id
                ),
                Some("application/octet-stream"),
            )
        };
        let mut request = self.client.get(&url);
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT, accept);
        }
        let resp = request.send().await.context("download release asset")?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(super::upstream_api_error("GitHub", status, &body));
        }
        let bytes = resp.bytes().await.context("read release asset")?;
        if bytes.len() > MAX_RELEASE_ASSET_BYTES {
            anyhow::bail!("release asset exceeds the import size limit");
        }
        Ok(bytes.to_vec())
    }

    /// Check if the repository has a wiki.
    pub async fn has_wiki(&self, owner: &str, repo: &str) -> Result<bool> {
        let url = format!("{}/repos/{}/{}", self.base_url, owner, repo);
        let repo_meta: serde_json::Value = self.client.get(&url).send().await?.json().await?;
        Ok(repo_meta["has_wiki"].as_bool().unwrap_or(false))
    }

    // ── helpers ─────────────────────────────────────────────────────────

    /// Handle a response, returning the parsed body or an error.
    async fn handle_response<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
        let status = resp.status();
        if status.is_success() {
            resp.json().await.context("parse response body")
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(super::upstream_api_error("GitHub", status, &body))
        }
    }

    /// Fetch all pages of a paginated GitHub API endpoint.
    async fn paginate_all<T: serde::de::DeserializeOwned>(
        client: &Client,
        initial_url: &str,
    ) -> Result<Vec<T>> {
        let mut results = Vec::new();
        let mut url = initial_url.to_string();

        loop {
            let resp = client.get(&url).send().await?;
            let status = resp.status();

            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(super::upstream_api_error("GitHub", status, &body));
            }

            // Extract Link header BEFORE consuming resp
            let link_header = resp
                .headers()
                .get(header::LINK)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            let has_next = link_header.contains("rel=\"next\"");
            let next_url = if has_next {
                extract_next_link(&link_header)
            } else {
                None
            };

            let page: Vec<T> = resp.json().await?;
            results.extend(page);

            if !has_next {
                break;
            }

            url = next_url.ok_or_else(|| anyhow::anyhow!("next page link not found"))?;
        }

        Ok(results)
    }
}

/// Extract the `rel="next"` URL from a GitHub Link header.
fn extract_next_link(link_header: &str) -> Option<String> {
    for part in link_header.split(',') {
        let trimmed = part.trim();
        if trimmed.contains("rel=\"next\"") {
            if let Some(start) = trimmed.find('<') {
                if let Some(end) = trimmed.find('>') {
                    return Some(trimmed[start + 1..end].to_string());
                }
            }
        }
    }
    None
}

/// Deserialize a list that the source may send as `null`.
///
/// Gitea sends `"assignees": null` where GitHub sends `[]`. A plain `Vec` field
/// rejects null, and the rejection surfaces as "invalid type: null, expected a
/// sequence" from deep inside the response body — one real migration died there
/// at the issues stage.
fn vec_or_null<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// Upper bound on one imported release asset held in memory.
pub const MAX_RELEASE_ASSET_BYTES: usize = 512 * 1024 * 1024;

/// GitHub sends a license object; Gitea sends a string (or null).
fn deserialize_license<'de, D>(deserializer: D) -> Result<Option<GitHubLicense>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(raw)) if raw.trim().is_empty() => None,
        Some(serde_json::Value::String(raw)) => Some(GitHubLicense {
            key: Some(raw.clone()),
            spdx_id: None,
            name: Some(raw),
        }),
        Some(value @ serde_json::Value::Object(_)) => {
            serde_json::from_value::<GitHubLicense>(value).ok()
        }
        Some(_) => None,
    })
}
