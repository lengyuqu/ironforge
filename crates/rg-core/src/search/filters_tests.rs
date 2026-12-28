//! The search qualifier grammar: parsing, validation and the errors that make
//! a typo a 400 instead of a silently different answer.

use crate::search::filters::{
    ChecksFilter, DateRange, Kind, Order, RepoSelector, SearchFilters, SortKey, StateFilter,
    Visibility,
};

fn parse(raw: &str, kind: Kind) -> SearchFilters {
    SearchFilters::parse(raw, kind).unwrap_or_else(|error| panic!("'{raw}': {error}"))
}

#[test]
fn plain_words_stay_in_the_query() {
    let filters = parse("fix the login bug", Kind::Issues);
    assert_eq!(filters.query, "fix the login bug");
    assert!(!filters.has_filters());
}

#[test]
fn repo_qualifier_is_parsed_into_owner_and_name() {
    let filters = parse("needle repo:alice/demo", Kind::Issues);
    assert_eq!(filters.query, "needle");
    let repo = filters.repo.expect("repo filter");
    assert_eq!(repo.owner, "alice");
    assert_eq!(repo.name, "demo");
}

#[test]
fn a_repository_without_an_owner_is_rejected() {
    let error = SearchFilters::parse("repo:demo", Kind::Issues).unwrap_err();
    assert!(error.0.contains("owner/name"), "{error}");
}

#[test]
fn a_repository_name_with_a_path_separator_is_rejected() {
    for bad in ["repo:a/b/c", "repo:/demo", "repo:alice/"] {
        assert!(
            SearchFilters::parse(bad, Kind::Issues).is_err(),
            "'{bad}' must be rejected"
        );
    }
}

#[test]
fn state_and_is_aliases_agree() {
    assert_eq!(
        parse("state:open", Kind::Issues).state,
        Some(StateFilter::Open)
    );
    assert_eq!(
        parse("is:closed", Kind::Issues).state,
        Some(StateFilter::Closed)
    );
    assert_eq!(
        parse("is:merged", Kind::Pulls).state,
        Some(StateFilter::Merged)
    );
}

#[test]
fn merged_is_only_a_pull_request_state() {
    let error = SearchFilters::parse("state:merged", Kind::Issues).unwrap_err();
    assert!(error.0.contains("pull request"), "{error}");
}

#[test]
fn is_draft_is_a_draft_filter() {
    let filters = parse("is:draft", Kind::Pulls);
    assert_eq!(filters.draft, Some(true));
    assert_eq!(filters.state, None);
}

#[test]
fn conflicting_repeats_are_rejected() {
    for raw in [
        "state:open state:closed",
        "repo:a/b repo:c/d",
        "sort:created sort:updated",
        "order:asc order:desc",
    ] {
        assert!(
            SearchFilters::parse(raw, Kind::Issues).is_err(),
            "'{raw}' contradicts itself"
        );
    }
}

#[test]
fn repeating_the_same_value_is_not_a_conflict() {
    let filters = parse("state:open state:open", Kind::Issues);
    assert_eq!(filters.state, Some(StateFilter::Open));
}

#[test]
fn labels_accumulate_and_deduplicate() {
    let filters = parse("label:bug label:bug label:help", Kind::Issues);
    assert_eq!(filters.label, vec!["bug".to_string(), "help".to_string()]);
}

#[test]
fn a_quoted_value_keeps_its_spaces() {
    let filters = parse("needle label:\"good first issue\"", Kind::Issues);
    assert_eq!(filters.query, "needle");
    assert_eq!(filters.label, vec!["good first issue".to_string()]);
}

#[test]
fn an_unterminated_quote_is_rejected() {
    let error = SearchFilters::parse("label:\"oops", Kind::Issues).unwrap_err();
    assert!(error.0.contains("unterminated"), "{error}");
}

#[test]
fn a_colon_without_a_value_stays_text() {
    let filters = parse("note: fix", Kind::Issues);
    assert_eq!(filters.query, "note: fix");
}

#[test]
fn a_qualifier_another_type_owns_is_rejected() {
    // Silently treating `state:` as a word would answer a different question.
    let error = SearchFilters::parse("state:open", Kind::Repos).unwrap_err();
    assert!(error.0.contains("does not filter"), "{error}");
    assert!(SearchFilters::parse("language:rust", Kind::Wiki).is_err());
    assert!(SearchFilters::parse("label:bug", Kind::Wiki).is_err());
}

#[test]
fn an_unknown_value_is_rejected_rather_than_defaulted() {
    for raw in [
        "state:sideways",
        "order:up",
        "visibility:secret",
        "archived:maybe",
        "created:yesterday",
    ] {
        assert!(
            SearchFilters::parse(raw, Kind::Repos).is_err(),
            "'{raw}' must be rejected"
        );
    }
}

#[test]
fn dates_accept_a_day_a_bound_and_a_range() {
    let day = parse("created:2026-12-21", Kind::Issues);
    let range = day.created.expect("date filter");
    assert_eq!(range.from.as_deref(), Some("2026-12-21 00:00:00"));
    assert_eq!(range.to.as_deref(), Some("2026-12-21 23:59:59"));

    let after = parse("created:>=2026-01-01", Kind::Issues);
    let range = after.created.expect("date filter");
    assert_eq!(range.from.as_deref(), Some("2026-01-01 00:00:00"));
    assert_eq!(range.to, None);

    let between = parse("created:2026-01-01..2026-02-01", Kind::Issues);
    let range = between.created.expect("date filter");
    assert_eq!(range.from.as_deref(), Some("2026-01-01 00:00:00"));
    assert_eq!(range.to.as_deref(), Some("2026-02-01 23:59:59"));
}

#[test]
fn a_strict_bound_excludes_the_named_day() {
    let after = DateRange::parse(">2026-01-01").expect("strict lower bound");
    assert_eq!(after.from.as_deref(), Some("2026-01-01 23:59:59"));
    let before = DateRange::parse("<2026-01-01").expect("strict upper bound");
    assert_eq!(before.to.as_deref(), Some("2026-01-01 00:00:00"));
}

#[test]
fn sort_keys_are_type_specific() {
    assert_eq!(parse("sort:stars", Kind::Repos).sort, Some(SortKey::Stars));
    assert_eq!(parse("sort:path", Kind::Code).sort, Some(SortKey::Path));
    assert!(SearchFilters::parse("sort:stars", Kind::Issues).is_err());
    assert!(SearchFilters::parse("sort:path", Kind::Repos).is_err());
}

#[test]
fn a_path_qualifier_is_normalized_and_guarded() {
    let filters = parse("path:/src/lib.rs/", Kind::Code);
    assert_eq!(filters.path.as_deref(), Some("src/lib.rs"));
    assert!(SearchFilters::parse("path:/", Kind::Code).is_err());
}

#[test]
fn booleans_accept_the_documented_spellings() {
    assert_eq!(parse("archived:true", Kind::Repos).archived, Some(true));
    assert_eq!(parse("archived:no", Kind::Repos).archived, Some(false));
    assert_eq!(parse("draft:1", Kind::Pulls).draft, Some(true));
}

#[test]
fn visibility_is_a_repository_filter() {
    assert_eq!(
        parse("visibility:private", Kind::Repos).visibility,
        Some(Visibility::Private)
    );
    for kind in [Kind::Issues, Kind::Pulls] {
        let filters = parse("visibility:public language:Rust", kind);
        assert_eq!(filters.visibility, Some(Visibility::Public));
        assert_eq!(filters.language.as_deref(), Some("rust"));
        assert!(SearchFilters::parse("visibility:private visibility:public", kind).is_err());
        assert!(SearchFilters::parse("language:rust language:go", kind).is_err());
    }
    assert!(SearchFilters::parse("visibility:public", Kind::Wiki).is_err());
}

#[test]
fn a_filters_only_search_is_legal() {
    let filters = parse("repo:alice/demo state:open", Kind::Issues);
    assert!(!filters.has_text());
    assert!(filters.has_filters());
}

#[test]
fn qualifier_names_are_case_insensitive() {
    let filters = parse("STATE:OPEN REPO:Alice/Demo", Kind::Issues);
    assert_eq!(filters.state, Some(StateFilter::Open));
    // The value of `repo:` keeps its case: repository names are case-sensitive.
    assert_eq!(filters.repo.unwrap().owner, "Alice");
}

#[test]
fn the_order_helpers_agree_with_the_parser() {
    assert_eq!(parse("order:asc", Kind::Issues).order, Some(Order::Asc));
    assert_eq!(Order::Asc.sql(), "ASC");
    assert_eq!(Order::Desc.sql(), "DESC");
}

#[test]
fn a_repository_selector_validates_its_parts() {
    assert!(RepoSelector::parse("alice/demo").is_ok());
    assert!(RepoSelector::parse("alice/my.repo-1_2").is_ok());
    assert!(RepoSelector::parse("alice").is_err());
    assert!(RepoSelector::parse("alice/demo/extra").is_err());
}

#[test]
fn review_requested_checks_and_missing_filters_parse_for_their_kinds() {
    let filters = parse("review-requested:@me checks:pending", Kind::Pulls);
    assert_eq!(filters.review_requested.as_deref(), Some("@me"));
    assert_eq!(filters.checks, Some(ChecksFilter::Pending));
    assert_eq!(
        parse("checks:success", Kind::Pulls).checks,
        Some(ChecksFilter::Success)
    );
    assert_eq!(
        parse("checks:failure", Kind::Pulls).checks,
        Some(ChecksFilter::Failure)
    );
    assert!(SearchFilters::parse("checks:weird", Kind::Pulls).is_err());
    assert!(SearchFilters::parse("checks:success", Kind::Issues).is_err());
    assert!(SearchFilters::parse("review-requested:alice", Kind::Issues).is_err());

    let issues = parse("no-assignee:true no-label:true", Kind::Issues);
    assert!(issues.no_assignee);
    assert!(issues.no_label);
    let pulls = parse("no-label:yes", Kind::Pulls);
    assert!(pulls.no_label);
    assert!(!pulls.no_assignee);
    assert!(parse("no-assignee:true", Kind::Pulls).no_assignee);
    assert_eq!(
        parse("assignee:alice", Kind::Pulls).assignee.as_deref(),
        Some("alice")
    );
    assert!(SearchFilters::parse("no-assignee:true assignee:alice", Kind::Pulls).is_err());
    assert!(SearchFilters::parse("no-assignee:true assignee:alice", Kind::Issues).is_err());
    assert!(SearchFilters::parse("no-label:true label:bug", Kind::Issues).is_err());
}

#[test]
fn repository_star_ranges_are_inclusive_and_validate_bounds() {
    let exact = parse("stars:7", Kind::Repos).stars.unwrap();
    assert_eq!((exact.min, exact.max), (7, 7));
    let range = parse("stars:2..9", Kind::Repos).stars.unwrap();
    assert_eq!((range.min, range.max), (2, 9));
    let range = parse("stars:>2", Kind::Repos).stars.unwrap();
    assert_eq!(range.min, 3);
    for input in [
        "stars:<0",
        "stars:9..2",
        "stars:-1",
        "stars:..",
        "stars:9223372036854775808",
    ] {
        assert!(SearchFilters::parse(input, Kind::Repos).is_err(), "{input}");
    }
    assert!(SearchFilters::parse("stars:3", Kind::Issues).is_err());
    let filters = parse("topic:Rust_Lang language:Rust", Kind::Repos);
    assert_eq!(filters.topic.as_deref(), Some("rust_lang"));
    assert_eq!(filters.language.as_deref(), Some("rust"));
    assert!(SearchFilters::parse("topic:bad!value", Kind::Repos).is_err());
}

#[test]
fn milestone_mentions_participant_owner_and_archived_parse_for_issue_and_pr_searches() {
    use crate::search::filters::MilestoneFilter;
    let issues = parse(
        "milestone:v1 mentions:@me participant:alice owner:acme org:beta archived:true",
        Kind::Issues,
    );
    assert_eq!(issues.milestone, Some(MilestoneFilter::Title("v1".into())));
    assert_eq!(issues.mentions.as_deref(), Some("@me"));
    assert_eq!(issues.participant.as_deref(), Some("alice"));
    assert_eq!(issues.owners, vec!["acme".to_string(), "beta".to_string()]);
    assert_eq!(issues.archived, Some(true));
    assert!(issues.has_filters());

    let none = parse("milestone:none", Kind::Issues);
    assert_eq!(none.milestone, Some(MilestoneFilter::None));
    let any = parse("milestone:*", Kind::Pulls);
    assert_eq!(any.milestone, Some(MilestoneFilter::Any));
    let alias = parse("involves:bob involves:bob", Kind::Pulls);
    assert_eq!(alias.participant.as_deref(), Some("bob"));
    assert_eq!(alias.owners.len(), 0);

    // Issue-only filters are still rejected for repository search.
    for raw in ["mentions:alice", "participant:alice", "milestone:v1"] {
        assert!(
            SearchFilters::parse(raw, Kind::Repos).is_err(),
            "'{raw}' must be rejected for repo search"
        );
    }
    // A conflicting milestone or mentions repeat is rejected rather than last-wins.
    assert!(SearchFilters::parse("milestone:a milestone:b", Kind::Issues).is_err());
    assert!(SearchFilters::parse("mentions:a mentions:b", Kind::Issues).is_err());
    assert!(SearchFilters::parse("archived:maybe", Kind::Issues).is_err());
}
