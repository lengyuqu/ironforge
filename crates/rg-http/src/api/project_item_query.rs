//! Convert the item-list query syntax into the existing authorized predicates.

use rg_core::project::{service, ItemFilter};

use super::{search_term, split_repo};
use crate::error::AppError;

pub(super) fn apply(filter: &mut ItemFilter, query: &str) -> Result<(), AppError> {
    if query.trim().is_empty() || query.chars().count() > 1000 {
        return Err(AppError::bad_request(
            "query must contain 1 to 1000 characters",
        ));
    }
    let mut terms = Vec::new();
    for term in tokenize(query)? {
        if term.starts_with('-') || term == "OR" {
            return Err(AppError::bad_request(
                "project item queries support AND; negation and OR are unsupported",
            ));
        }
        let Some((key, raw)) = term.split_once(':') else {
            terms.push(term);
            continue;
        };
        if raw.trim().is_empty() {
            return Err(AppError::bad_request(format!(
                "query qualifier '{key}' needs a value"
            )));
        }
        match (key, raw) {
            ("is", "issue" | "pr") | ("type", _) => {
                let value = service::normalize_object_type(raw)
                    .ok_or_else(|| AppError::bad_request("expected an issue or pr type"))?;
                combine(&mut filter.object_type, value, "type")?;
            }
            ("is", "open" | "closed" | "merged")
            | ("object-state" | "object_state", "open" | "closed" | "merged") => {
                combine(&mut filter.object_state, raw.to_owned(), "object-state")?;
            }
            ("status", _) => {
                let value = service::normalize_status(raw).ok_or_else(|| {
                    AppError::bad_request("query status must be todo, in_progress or done")
                })?;
                combine(&mut filter.status, value, "status")?;
            }
            ("assignee", _) => combine(&mut filter.assignee, raw.to_owned(), "assignee")?,
            ("label", _) => combine(&mut filter.label, raw.to_owned(), "label")?,
            ("repo" | "source-repo", _) => {
                combine(&mut filter.repo, split_repo(raw)?, "source-repo")?;
            }
            ("archived", "true" | "false") => {
                combine(&mut filter.archived, raw == "true", "archived")?;
            }
            _ => {
                return Err(AppError::bad_request(format!(
                    "unsupported project item qualifier '{key}:{raw}'"
                )));
            }
        }
    }
    if !terms.is_empty() {
        let phrase = terms.join(" ");
        if let Some(phrase) = search_term(Some(&phrase))? {
            combine(&mut filter.search, phrase.to_owned(), "search")?;
        }
    }
    filter.matching_counts = true;
    Ok(())
}

fn combine<T: PartialEq>(current: &mut Option<T>, value: T, name: &str) -> Result<(), AppError> {
    if current.as_ref().is_some_and(|existing| existing != &value) {
        return Err(AppError::bad_request(format!(
            "conflicting project item filters for '{name}'"
        )));
    }
    *current = Some(value);
    Ok(())
}

fn tokenize(query: &str) -> Result<Vec<String>, AppError> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut chars = query.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(delimiter), ch) if ch == delimiter => quote = None,
            (_, '\\') => {
                let escaped = chars.next().ok_or_else(|| {
                    AppError::bad_request("project item query ends with an escape")
                })?;
                token.push(escaped);
            }
            (None, '"' | '\'') => quote = Some(ch),
            (None, ch) if ch.is_whitespace() => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                }
            }
            _ => token.push(ch),
        }
    }
    if quote.is_some() {
        return Err(AppError::bad_request(
            "unterminated project item query quote",
        ));
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    if tokens.is_empty() {
        return Err(AppError::bad_request("project item query is empty"));
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combines_real_filters_and_preserves_quoted_values() {
        let mut filter = ItemFilter::default();
        apply(
            &mut filter,
            r#"is:issue is:open status:"In Progress" label:"needs review" assignee:@me source-repo:team/core release notes archived:false"#,
        )
        .unwrap();
        assert_eq!(filter.object_type.as_deref(), Some("issue"));
        assert_eq!(filter.object_state.as_deref(), Some("open"));
        assert_eq!(filter.status.as_deref(), Some("in_progress"));
        assert_eq!(filter.label.as_deref(), Some("needs review"));
        assert_eq!(filter.assignee.as_deref(), Some("@me"));
        assert_eq!(filter.repo, Some(("team".into(), "core".into())));
        assert_eq!(filter.search.as_deref(), Some("release notes"));
        assert_eq!(filter.archived, Some(false));
        assert!(filter.matching_counts);
    }

    #[test]
    fn refuses_unsupported_or_conflicting_predicates() {
        for query in [
            "-status:done",
            "is:open OR is:closed",
            "is:issue is:pr",
            "label:",
            "label:\"unfinished",
            "unknown:value",
            "source-repo:invalid",
        ] {
            assert!(apply(&mut ItemFilter::default(), query).is_err(), "{query}");
        }
        let mut filter = ItemFilter {
            status: Some("done".into()),
            ..Default::default()
        };
        assert!(apply(&mut filter, "status:todo").is_err());
    }
}
