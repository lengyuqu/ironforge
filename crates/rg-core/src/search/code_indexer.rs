//! Code indexing service for code search.
//!
//! This module provides functionality to index Git repository contents
//! into the `code_fts` table for fast full-text search across all backends.
//!
//! # Usage
//!
//! ```rust,ignore
//! use rg_core::search::code_indexer::CodeIndexer;
//!
//! let indexer = CodeIndexer::new(db.clone());
//! indexer.index_repository(repo_id, repo_path, "main").await?;
//! ```

use anyhow::{Context, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::search::dialect::{code_fts_snippet_expr, fts_match, CODE_FTS_COLS};

/// Map file extensions to programming languages.
const EXTENSION_TO_LANGUAGE: &[(&str, &str)] = &[
    ("rs", "Rust"),
    ("py", "Python"),
    ("js", "JavaScript"),
    ("ts", "TypeScript"),
    ("jsx", "JavaScript (JSX)"),
    ("tsx", "TypeScript (TSX)"),
    ("go", "Go"),
    ("java", "Java"),
    ("c", "C"),
    ("h", "C"),
    ("cc", "C++"),
    ("cpp", "C++"),
    ("hpp", "C++"),
    ("cs", "C#"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("swift", "Swift"),
    ("kt", "Kotlin"),
    ("kts", "Kotlin"),
    ("sh", "Shell"),
    ("bash", "Shell"),
    ("zsh", "Shell"),
    ("sql", "SQL"),
    ("html", "HTML"),
    ("css", "CSS"),
    ("scss", "SCSS"),
    ("less", "LESS"),
    ("xml", "XML"),
    ("json", "JSON"),
    ("yaml", "YAML"),
    ("yml", "YAML"),
    ("toml", "TOML"),
    ("lock", "Lock file"),
    ("md", "Markdown"),
    ("txt", "Text"),
    ("rst", "reStructuredText"),
    ("lua", "Lua"),
    ("pl", "Perl"),
    ("pm", "Perl"),
    ("r", "R"),
    ("scala", "Scala"),
    ("clj", "Clojure"),
    ("cljs", "ClojureScript"),
    ("elm", "Elm"),
    ("ex", "Elixir"),
    ("exs", "Elixir"),
    ("erl", "Erlang"),
    ("hrl", "Erlang"),
    ("ml", "OCaml"),
    ("mli", "OCaml"),
    ("fs", "F#"),
    ("fsx", "F#"),
    ("hs", "Haskell"),
    ("lhs", "Haskell"),
    ("dart", "Dart"),
    ("vue", "Vue"),
    ("svelte", "Svelte"),
    ("astro", "Astro"),
];

/// Infer the programming language from a file path.
pub(crate) fn infer_language(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    for (extension, language) in EXTENSION_TO_LANGUAGE {
        if *extension == ext {
            return language.to_string();
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();

    match file_name.as_str() {
        "makefile" | "gnumakefile" => "Makefile".to_string(),
        "dockerfile" => "Dockerfile".to_string(),
        "cmakelists.txt" => "CMake".to_string(),
        "cargo.toml" => "TOML".to_string(),
        "package.json" => "JSON".to_string(),
        "tsconfig.json" => "JSON".to_string(),
        _ => "Text".to_string(),
    }
}

/// Check if a file should be indexed (not binary, not too large).
pub(crate) fn should_index(path: &Path, content: &[u8]) -> bool {
    if content.len() > 1_048_576 {
        return false;
    }
    if content.contains(&0u8) {
        return false;
    }

    let path_str = path.to_string_lossy().to_lowercase();
    let skip_extensions = [
        "lock", "min.js", "min.css", "map", "gz", "zip", "tar", "png", "jpg", "jpeg", "gif", "bmp",
        "ico", "woff", "woff2", "ttf", "eot", "mp3", "mp4", "avi", "mov", "pdf", "doc", "docx",
        "xls", "xlsx", "ppt", "pptx", "exe", "dll", "so", "dylib",
    ];

    for ext in skip_extensions.iter() {
        if path_str.ends_with(&format!(".{}", ext)) {
            return false;
        }
    }

    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            if let Some(name_str) = name.to_str() {
                if name_str.starts_with('.') {
                    return false;
                }
            }
        }
    }

    true
}

/// A code search result.
#[derive(Debug, serde::Serialize)]
pub struct CodeSearchResult {
    pub repo_id: i64,
    pub file_path: String,
    pub file_name: String,
    pub language: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_location: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeMatch {
    Content,
    Path,
    Both,
}

impl CodeMatch {
    pub fn parse(value: &str) -> Result<Self, crate::error::CoreError> {
        match value {
            "content" => Ok(Self::Content),
            "path" => Ok(Self::Path),
            "both" => Ok(Self::Both),
            _ => Err(crate::error::CoreError::invalid_input(
                "match must be content, path or both",
            )),
        }
    }
}

/// Structured filters shared by indexed search and explicit Git tree reads.
#[derive(Default)]
pub struct CodeFilters {
    pub path: Option<String>,
    pub filename: Option<String>,
    pub language: Option<String>,
    pub extension: Option<String>,
    pub size: Option<crate::search::filters::StarRange>,
    pub location: Option<CodeMatch>,
}

impl CodeFilters {
    fn matches(&self, file: &str, name: &str, language: &str) -> bool {
        self.path.as_ref().is_none_or(|p| {
            file == p
                || file
                    .strip_prefix(p)
                    .is_some_and(|rest| rest.starts_with('/'))
        }) && self.filename.as_ref().is_none_or(|n| n == name)
            && self.extension.as_deref().is_none_or(|ext| {
                Path::new(name)
                    .extension()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|actual| actual.eq_ignore_ascii_case(ext))
            })
            && self
                .language
                .as_ref()
                .is_none_or(|l| l.eq_ignore_ascii_case(language))
    }

    fn apply_sql(&self, predicate: &mut String, params: &mut Vec<Value>) {
        let mut add = |condition: &str| {
            if !predicate.is_empty() {
                predicate.push_str(" AND ");
            }
            predicate.push_str(condition);
        };
        if let Some(path) = &self.path {
            // The separator prevents "src" matching "src2". A literal prefix
            // comparison also handles paths containing SQL wildcards.
            add("(file_path = ? OR substr(file_path, 1, ?) = ?)");
            params.push(path.clone().into());
            params.push((path.chars().count() as i32 + 1).into());
            params.push(format!("{path}/").into());
        }
        if let Some(name) = &self.filename {
            add("file_name = ?");
            params.push(name.clone().into());
        }
        if let Some(language) = &self.language {
            add("lower(language) = ?");
            params.push(language.to_lowercase().into());
        }
    }
}

/// An explicit ref never reuses or overwrites the default branch index.
/// Bound both the tree walk and total bytes, and reject incomplete results.
pub fn search_git_tree(
    root: &Path,
    repo_id: i64,
    git_ref: &str,
    query: &str,
    filters: &CodeFilters,
    limit: u64,
    offset: u64,
) -> crate::error::CoreResult<(Vec<CodeSearchResult>, i64, String)> {
    use crate::error::CoreError;
    use rg_git::ops::{self, TreeFileKind};
    let needle = query.trim().to_lowercase();
    if git_ref.trim().is_empty() || needle.is_empty() {
        return Err(CoreError::invalid_input(
            "a Git ref and a search term are required",
        ));
    }
    // Peel annotated tags so the response identifies the commit whose tree
    // was searched rather than the tag object.
    let sha = ops::try_rev_parse(root, &format!("{git_ref}^{{commit}}"))?
        .ok_or_else(|| CoreError::not_found("unknown Git ref"))?;
    let listing = ops::list_tree_files(root, &sha, "", 10_000)?
        .ok_or_else(|| CoreError::not_found("Git tree not found"))?;
    if listing.truncated {
        return Err(CoreError::invalid_input(
            "Git search exceeds 10000 tree entries; use the default branch index",
        ));
    }
    let mut budget = 32 * 1024 * 1024u64;
    let mut files = Vec::new();
    for entry in listing.entries {
        if !matches!(entry.kind, TreeFileKind::File | TreeFileKind::Executable)
            || entry.size > 1_048_576
            || filters
                .size
                .as_ref()
                .is_some_and(|range| !(range.min as u64..=range.max as u64).contains(&entry.size))
        {
            continue;
        }
        let path = Path::new(&entry.path);
        let name = entry.path.rsplit('/').next().unwrap_or_default();
        let lang = infer_language(path);
        if !filters.matches(&entry.path, name, &lang) || !should_index(path, &[]) {
            continue;
        }
        budget = budget.checked_sub(entry.size).ok_or_else(|| {
            CoreError::invalid_input("Git search exceeds 32 MiB; narrow the file filters")
        })?;
        files.push((entry, lang));
    }
    let mut hits = Vec::new();
    let mut total = 0u64;
    for batch in files.chunks(64) {
        let ids: Vec<_> = batch.iter().map(|(f, _)| f.blob_sha.clone()).collect();
        for ((file, language), contents) in batch.iter().zip(ops::read_blobs(root, &ids)?) {
            if !should_index(Path::new(&file.path), &contents) {
                continue;
            }
            let mode = filters.location.unwrap_or(CodeMatch::Content);
            let text = String::from_utf8_lossy(&contents);
            let content = (mode != CodeMatch::Path)
                .then(|| {
                    text.lines()
                        .enumerate()
                        .find(|(_, line)| line.to_lowercase().contains(&needle))
                })
                .flatten();
            let path_matches =
                mode != CodeMatch::Content && file.path.to_lowercase().contains(&needle);
            if content.is_some() || path_matches {
                if total >= offset && (hits.len() as u64) < limit {
                    let report_position = filters.location.is_some()
                        || filters.extension.is_some()
                        || filters.size.is_some();
                    hits.push(CodeSearchResult {
                        repo_id,
                        file_path: file.path.clone(),
                        file_name: file.path.rsplit('/').next().unwrap_or_default().to_string(),
                        language: language.clone(),
                        snippet: content.map_or_else(
                            || file.path.chars().take(500).collect(),
                            |(_, line)| line.chars().take(500).collect(),
                        ),
                        match_location: report_position.then_some(
                            match (content.is_some(), path_matches) {
                                (true, true) => "both",
                                (true, false) => "content",
                                _ => "path",
                            },
                        ),
                        line: if report_position {
                            content.map(|(index, _)| index + 1)
                        } else {
                            None
                        },
                    });
                }
                total += 1;
            }
        }
    }
    Ok((hits, total as i64, sha))
}

/// Code indexer service.
pub struct CodeIndexer {
    db: DatabaseConnection,
}

/// Entry for batch FTS insertion.
struct IndexEntry {
    repo_id: i64,
    file_path: String,
    file_name: String,
    content: String,
    language: String,
}

impl CodeIndexer {
    /// Create a new code indexer.
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    /// Index a repository by traversing its Git tree.
    pub async fn index_repository(
        &self,
        repo_id: i64,
        repo_path: &Path,
        ref_name: &str,
    ) -> Result<usize> {
        // Preserve prior ordering: clear the existing index, then traverse the
        // tree, then insert the freshly collected entries.
        self.clear_index_for_repo(repo_id).await?;

        // All gix work is confined to a blocking task: `gix::Repository` is
        // `!Send` (it holds `RefCell`s internally), so it must not be held
        // across an `.await`. The closure owns its inputs and returns the
        // collected entries.
        let repo_path = repo_path.to_path_buf();
        let ref_name = ref_name.to_string();
        let entries = tokio::task::spawn_blocking(move || -> Result<Vec<IndexEntry>> {
            let repo = gix::open(&repo_path)
                .with_context(|| format!("Failed to open repository: {}", repo_path.display()))?;

            let commit_id = repo
                .rev_parse_single(ref_name.as_str())
                .with_context(|| format!("Failed to resolve ref: {}", ref_name))?;

            let commit = repo
                .find_commit(commit_id)
                .with_context(|| format!("Failed to find commit: {}", commit_id))?;

            let decoded = commit
                .decode()
                .with_context(|| "Failed to decode commit".to_string())?;
            let tree_oid = decoded.tree();

            let tree = repo
                .find_tree(tree_oid)
                .with_context(|| format!("Failed to find tree: {}", tree_oid))?;

            let mut entries: Vec<IndexEntry> = Vec::new();
            let mut visited = HashSet::new();
            Self::collect_tree_entries(
                &repo,
                &tree,
                repo_id,
                PathBuf::new(),
                &mut entries,
                &mut visited,
            )?;

            Ok(entries)
        })
        .await
        .context("Failed to join code indexing task")??;

        let count = entries.len();
        self.batch_insert_fts(&entries).await?;

        Ok(count)
    }

    /// Clear existing index for a repository.
    async fn clear_index_for_repo(&self, repo_id: i64) -> Result<()> {
        let backend = self.db.get_database_backend();
        self.db
            .execute_raw(Statement::from_sql_and_values(
                backend,
                rg_db::prepare_sql(backend, "DELETE FROM code_fts WHERE repo_id = ?"),
                [repo_id.into()],
            ))
            .await?;
        Ok(())
    }

    /// Collect indexable file entries by traversing the Git tree iteratively.
    fn collect_tree_entries(
        repo: &gix::Repository,
        tree: &gix::Tree<'_>,
        repo_id: i64,
        base_path: PathBuf,
        entries: &mut Vec<IndexEntry>,
        visited: &mut HashSet<gix::ObjectId>,
    ) -> Result<()> {
        let mut stack: Vec<(gix::ObjectId, PathBuf)> = Vec::new();
        Self::collect_tree(repo, tree, repo_id, base_path, entries, visited, &mut stack)?;
        while let Some((tree_oid, path)) = stack.pop() {
            if let Ok(object) = repo.find_object(tree_oid) {
                if let Ok(tree) = object.try_into_tree() {
                    Self::collect_tree(repo, &tree, repo_id, path, entries, visited, &mut stack)?;
                }
            }
        }
        Ok(())
    }

    /// Collect entries from a single tree into the entries Vec.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::clone_on_copy)]
    fn collect_tree(
        repo: &gix::Repository,
        tree: &gix::Tree<'_>,
        repo_id: i64,
        base_path: PathBuf,
        entries: &mut Vec<IndexEntry>,
        visited: &mut HashSet<gix::ObjectId>,
        stack: &mut Vec<(gix::ObjectId, PathBuf)>,
    ) -> Result<()> {
        for item in tree.iter() {
            let item = match item {
                Ok(i) => i,
                Err(_) => continue,
            };

            let name = String::from_utf8_lossy(item.filename());
            let path = base_path.join(name.as_ref());
            let mode = item.mode();

            if mode.is_tree() {
                let oid = item.oid().to_owned();
                if !visited.contains(&oid) {
                    visited.insert(oid.clone());
                    stack.push((oid, path));
                }
            } else if mode.is_blob() || mode.is_executable() {
                let oid = item.oid().to_owned();
                if let Ok(object) = repo.find_object(oid) {
                    if let Ok(blob) = object.try_into_blob() {
                        let content = &blob.data;
                        if should_index(&path, content) {
                            let file_path = path.to_string_lossy().to_string();
                            let file_name = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("")
                                .to_string();
                            let language = infer_language(&path);
                            let content_str = String::from_utf8_lossy(content).to_string();

                            entries.push(IndexEntry {
                                repo_id,
                                file_path,
                                file_name,
                                content: content_str,
                                language,
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Batch-insert index entries into the `code_fts` table using a
    /// parameterized multi-row INSERT. `rg_db::prepare_sql` converts portable
    /// bind markers to PostgreSQL's numbered form before execution.
    async fn batch_insert_fts(&self, entries: &[IndexEntry]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let backend = self.db.get_database_backend();
        for chunk in entries.chunks(100) {
            let mut placeholders = String::new();
            let mut params: Vec<Value> = Vec::with_capacity(chunk.len() * 5);
            for (i, entry) in chunk.iter().enumerate() {
                if i > 0 {
                    placeholders.push_str(", ");
                }
                placeholders.push_str("(?, ?, ?, ?, ?)");
                params.push(Value::from(entry.repo_id));
                params.push(Value::from(entry.file_path.clone()));
                params.push(Value::from(entry.file_name.clone()));
                params.push(Value::from(entry.content.clone()));
                params.push(Value::from(entry.language.clone()));
            }
            let sql = rg_db::prepare_sql(
                backend,
                &format!(
                "INSERT INTO code_fts(repo_id, file_path, file_name, content, language) VALUES {}",
                placeholders
            ),
            );
            self.db
                .execute_raw(Statement::from_sql_and_values(backend, &sql, params))
                .await?;
        }
        Ok(())
    }

    /// Search code using backend-appropriate full-text search.
    pub async fn search_code(
        &self,
        query: &str,
        repo_id: Option<i64>,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<CodeSearchResult>, i64)> {
        self.search_filtered(query, repo_id, limit, offset, &CodeFilters::default())
            .await
    }

    pub async fn search_filtered(
        &self,
        query: &str,
        repo_id: Option<i64>,
        limit: u64,
        offset: u64,
        filters: &CodeFilters,
    ) -> Result<(Vec<CodeSearchResult>, i64)> {
        let backend = self.db.get_database_backend();
        let raw = query.trim();
        let has_query = !raw.is_empty();

        let (match_pred, order_clause, query_values) = if raw.is_empty() {
            (String::new(), String::new(), Vec::new())
        } else {
            fts_match(backend, "code_fts", CODE_FTS_COLS, raw)
        };

        let snippet_expr = code_fts_snippet_expr(backend, "code_fts", has_query);

        let mut where_body = match (match_pred.is_empty(), repo_id.is_some()) {
            (true, true) => "repo_id = ?".to_string(),
            (true, false) => "1=1".to_string(),
            (false, true) => format!("{} AND repo_id = ?", match_pred),
            (false, false) => match_pred,
        };

        // Parameter order follows SQL order: match predicate, repo filter,
        // then the repeated ranking expression.
        let mut params: Vec<Value> = query_values
            .first()
            .cloned()
            .map(Value::from)
            .into_iter()
            .collect();
        if let Some(rid) = repo_id {
            params.push(Value::from(rid));
        }
        filters.apply_sql(&mut where_body, &mut params);
        let count_params = params.clone();
        if let Some(order_value) = query_values.get(1) {
            params.push(Value::from(order_value.clone()));
        }
        let order_clause = if order_clause.is_empty() {
            "ORDER BY file_path".to_string()
        } else {
            format!("{order_clause}, file_path")
        };

        let count_sql = rg_db::prepare_sql(
            backend,
            &format!("SELECT COUNT(*) as cnt FROM code_fts WHERE {}", where_body),
        );
        let count_result = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                &count_sql,
                count_params,
            ))
            .await?
            .with_context(|| "Failed to get count")?;
        let total: i64 = count_result.try_get_by_index(0)?;

        let results_sql = rg_db::prepare_sql(
            backend,
            &format!(
                "SELECT repo_id, file_path, file_name, language, {} as snippet \
             FROM code_fts \
             WHERE {} {} \
             LIMIT {} OFFSET {}",
                snippet_expr, where_body, order_clause, limit, offset
            ),
        );
        let rows = self
            .db
            .query_all_raw(Statement::from_sql_and_values(
                backend,
                &results_sql,
                params,
            ))
            .await?;

        let results = rows
            .into_iter()
            .map(|row| {
                Ok(CodeSearchResult {
                    repo_id: row.try_get_by_index(0)?,
                    file_path: row.try_get_by_index(1)?,
                    file_name: row.try_get_by_index(2)?,
                    language: row.try_get_by_index(3)?,
                    snippet: row.try_get_by_index(4)?,
                    match_location: None,
                    line: None,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok((results, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_infer_language() {
        assert_eq!(infer_language(Path::new("main.rs")), "Rust");
        assert_eq!(infer_language(Path::new("app.js")), "JavaScript");
        assert_eq!(infer_language(Path::new("README.md")), "Markdown");
        assert_eq!(infer_language(Path::new("unknown.xyz")), "Text");
    }

    #[test]
    fn test_should_index() {
        assert!(should_index(Path::new("src/main.rs"), b"fn main() {}"));
        assert!(!should_index(Path::new("image.png"), &[0u8; 100]));
        assert!(!should_index(Path::new("large_file.rs"), &[0u8; 2_000_000]));
    }

    #[test]
    fn test_fts_escape() {
        use crate::search::dialect::fts_phrase_escape;
        assert_eq!(fts_phrase_escape("hello world"), "\"hello world\"");
        assert_eq!(fts_phrase_escape("say \"hello\""), "\"say \"\"hello\"\"\"");
    }
}
