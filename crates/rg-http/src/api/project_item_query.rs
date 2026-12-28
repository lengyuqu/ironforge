//! Parse item-list queries into predicates evaluated over visible items.

use rg_core::project::{
    query::{ItemPredicate, ItemQuery, QueryClause},
    service, ItemFilter,
};

use super::{search_term, split_repo};
use crate::error::AppError;

pub(super) fn apply(filter: &mut ItemFilter, query: &str) -> Result<(), AppError> {
    if query.trim().is_empty() || query.chars().count() > 1000 {
        return Err(AppError::bad_request(
            "query must contain 1 to 1000 characters",
        ));
    }
    let tokens = tokenize(query)?;
    if tokens.iter().any(Token::advanced) {
        filter.query = Some(parse_boolean(tokens)?);
    } else {
        apply_legacy(filter, tokens)?;
    }
    filter.matching_counts = true;
    Ok(())
}

enum Term {
    Predicate(ItemPredicate),
    Archived(bool),
}

fn parse_term(text: &str, qualifier: Option<usize>) -> Result<Term, AppError> {
    let Some((key, raw)) = qualifier
        .map(|offset| text.split_at(offset))
        .map(|(key, raw)| (key, &raw[1..]))
    else {
        let text = search_term(Some(text))?
            .ok_or_else(|| AppError::bad_request("project item query term is empty"))?;
        return Ok(Term::Predicate(ItemPredicate::Search(text.to_owned())));
    };
    if raw.trim().is_empty() {
        return Err(AppError::bad_request(
            "project item qualifier needs a value",
        ));
    }
    let predicate = match (key, raw) {
        ("is", "issue" | "pr") | ("type", _) => ItemPredicate::ObjectType(
            service::normalize_object_type(raw)
                .ok_or_else(|| AppError::bad_request("expected an issue or pr type"))?,
        ),
        ("is", "open" | "closed" | "merged")
        | ("object-state" | "object_state", "open" | "closed" | "merged") => {
            ItemPredicate::ObjectState(raw.to_owned())
        }
        ("status", _) => {
            ItemPredicate::Status(service::normalize_status(raw).ok_or_else(|| {
                AppError::bad_request("query status must be todo, in_progress or done")
            })?)
        }
        ("assignee", _) => ItemPredicate::Assignee(raw.to_owned()),
        ("label", _) => ItemPredicate::Label(raw.to_owned()),
        ("repo" | "source-repo", _) => {
            let (owner, name) = split_repo(raw)?;
            ItemPredicate::Repo(owner, name)
        }
        ("archived", "true" | "false") => return Ok(Term::Archived(raw == "true")),
        ("field", _) => {
            let (key, comparison) = raw
                .split_once(':')
                .ok_or_else(|| AppError::bad_request("use field:KEY:COMPARISON"))?;
            ItemPredicate::Number {
                key: key.to_owned(),
                condition: comparison.parse().map_err(AppError::bad_request)?,
            }
        }
        _ => {
            return Err(AppError::bad_request(
                "unsupported project item qualifier or value",
            ))
        }
    };
    Ok(Term::Predicate(predicate))
}

fn apply_legacy(filter: &mut ItemFilter, tokens: Vec<Token>) -> Result<(), AppError> {
    let mut words = Vec::new();
    for token in tokens {
        // Keep the original qualifier parsing for existing implicit-AND callers.
        let Some(qualifier) = token.text.find(':') else {
            words.push(token.text);
            continue;
        };
        match parse_term(&token.text, Some(qualifier))? {
            Term::Archived(archived) => combine(&mut filter.archived, archived, "archived")?,
            Term::Predicate(predicate) => match predicate {
                ItemPredicate::ObjectType(value) => {
                    combine(&mut filter.object_type, value, "type")?
                }
                ItemPredicate::ObjectState(value) => {
                    combine(&mut filter.object_state, value, "object-state")?
                }
                ItemPredicate::Status(value) => combine(&mut filter.status, value, "status")?,
                ItemPredicate::Assignee(value) => combine(&mut filter.assignee, value, "assignee")?,
                ItemPredicate::Label(value) => combine(&mut filter.label, value, "label")?,
                ItemPredicate::Repo(owner, name) => {
                    combine(&mut filter.repo, (owner, name), "source-repo")?
                }
                ItemPredicate::Search(_) | ItemPredicate::Number { .. } => {
                    return Err(AppError::bad_request("unsupported project item qualifier"));
                }
            },
        }
    }
    if !words.is_empty() {
        let phrase = words.join(" ");
        let phrase = search_term(Some(&phrase))?
            .ok_or_else(|| AppError::bad_request("project item query term is empty"))?;
        combine(&mut filter.search, phrase.to_owned(), "search")?;
    }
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

fn parse_boolean(tokens: Vec<Token>) -> Result<ItemQuery, AppError> {
    if tokens.len() > 32 {
        return Err(AppError::bad_request(
            "project item query permits up to 32 terms and operators",
        ));
    }
    let mut clauses = Vec::new();
    let mut clause = QueryClause::default();
    let mut needs_term = true;
    for token in tokens {
        if let Some(operator) = token.operator() {
            if needs_term {
                return Err(AppError::bad_request(
                    "AND and OR require a condition on both sides",
                ));
            }
            if operator == "OR" {
                clauses.push(std::mem::take(&mut clause));
            }
            needs_term = true;
            continue;
        }

        let text = if token.negated {
            let raw = &token.text[1..];
            if raw.trim().is_empty() || raw.starts_with('-') {
                return Err(AppError::bad_request(
                    "negation requires a single condition",
                ));
            }
            raw
        } else {
            &token.text
        };
        let qualifier = token
            .qualifier
            .map(|offset| offset - usize::from(token.negated));
        match parse_term(text, qualifier)? {
            Term::Archived(archived) => {
                combine(&mut clause.archived, archived != token.negated, "archived")?;
            }
            Term::Predicate(mut predicate) => {
                if let ItemPredicate::Search(needle) = &mut predicate {
                    *needle = needle.to_lowercase();
                }
                clause.predicates.push((token.negated, predicate));
            }
        }
        needs_term = false;
    }
    if needs_term {
        return Err(AppError::bad_request(
            "AND and OR require a condition on both sides",
        ));
    }
    clauses.push(clause);
    Ok(ItemQuery(clauses))
}

#[derive(Default)]
struct Token {
    text: String,
    qualifier: Option<usize>,
    negated: bool,
    modified: bool,
}

impl Token {
    fn operator(&self) -> Option<&str> {
        (!self.modified && matches!(self.text.as_str(), "AND" | "OR")).then_some(self.text.as_str())
    }

    fn advanced(&self) -> bool {
        self.negated
            || self.operator().is_some()
            || self
                .qualifier
                .is_some_and(|offset| &self.text[..offset] == "field")
    }
}

fn tokenize(query: &str) -> Result<Vec<Token>, AppError> {
    let mut tokens = Vec::new();
    let mut token = Token::default();
    let mut quote = None;
    let mut chars = query.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(delimiter), ch) if ch == delimiter => quote = None,
            (_, '\\') => {
                let escaped = chars.next().ok_or_else(|| {
                    AppError::bad_request("project item query ends with an escape")
                })?;
                token.modified = true;
                token.text.push(escaped);
            }
            (None, '"' | '\'') => {
                token.modified = true;
                quote = Some(ch);
            }
            (None, ch) if ch.is_whitespace() => {
                if !token.text.is_empty() || token.modified {
                    tokens.push(std::mem::take(&mut token));
                }
            }
            (None, '-') if token.text.is_empty() && !token.modified => {
                token.negated = true;
                token.text.push(ch);
            }
            (None, ':') => {
                token.qualifier.get_or_insert(token.text.len());
                token.text.push(ch);
            }
            _ => token.text.push(ch),
        }
    }
    if quote.is_some() {
        return Err(AppError::bad_request(
            "unterminated project item query quote",
        ));
    }
    if !token.text.is_empty() || token.modified {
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
    fn combines_legacy_filters_and_preserves_the_search_phrase() {
        let mut filter = ItemFilter::default();
        apply(
            &mut filter,
            r#"is:issue is:open status:"In Progress" label:"needs review" assignee:@me source-repo:team/core release archived:false notes"#,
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
    fn and_and_negation_bind_inside_each_or_branch() {
        let mut filter = ItemFilter::default();
        apply(
            &mut filter,
            r#"status:done OR is:issue AND -label:"needs review" field:estimate:-2.5..10 -archived:true"#,
        ).unwrap();
        let query = filter.query.unwrap();
        assert_eq!(query.0.len(), 2);
        assert!(matches!(
            query.0[0].predicates.as_slice(),
            [(false, ItemPredicate::Status(_))]
        ));
        assert_eq!(query.0[1].archived, Some(false));
        assert!(matches!(
            query.0[1].predicates.as_slice(),
            [(false, ItemPredicate::ObjectType(_)), (true, ItemPredicate::Label(_)), (false, ItemPredicate::Number { key, .. })]
                if key == "estimate"
        ));
    }

    #[test]
    fn quotes_and_escaping_keep_operators_and_colons_literal() {
        let mut filter = ItemFilter::default();
        apply(&mut filter, r#"label:"AND OR" AND "is:issue" \-status"#).unwrap();
        let query = filter.query.unwrap();
        assert!(matches!(
            query.0[0].predicates.as_slice(),
            [(false, ItemPredicate::Label(label)), (false, ItemPredicate::Search(first)),
                (false, ItemPredicate::Search(second))]
                if label == "AND OR" && first == "is:issue" && second == "-status"
        ));
    }

    #[test]
    fn refuses_malformed_and_conflicting_predicates() {
        for query in [
            "OR is:closed",
            "is:open OR",
            "status:done AND OR is:open",
            "-",
            "--status:done",
            "is:issue is:pr",
            "label:",
            "label:\"unfinished",
            "unknown:value",
            "source-repo:invalid",
            "field:score",
            "field:score:10..1",
            "field:score:NaN",
            "archived:true AND archived:false",
        ] {
            assert!(apply(&mut ItemFilter::default(), query).is_err(), "{query}");
        }
        for query in [format!("-issue{}", " a".repeat(32)), "a".repeat(1001)] {
            assert!(apply(&mut ItemFilter::default(), &query).is_err());
        }
        let mut filter = ItemFilter {
            status: Some("done".into()),
            ..Default::default()
        };
        assert!(apply(&mut filter, "status:todo").is_err());
    }
}
