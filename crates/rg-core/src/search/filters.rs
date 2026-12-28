//! Search qualifier parsing and validation.
//!
//! A search request arrives as free text plus, on the HTTP side, explicit
//! query parameters. Both spell the same filters, so this module owns the one
//! grammar: `key:value` tokens with double-quoted values allowed to contain
//! spaces (`label:"good first issue"`).
//!
//! Everything a user can get wrong is rejected here, before any SQL runs: an
//! unknown qualifier, an unknown value, a date that is not a date, two
//! conflicting values for one filter. Callers turn [`SearchError`] into a 400
//! rather than a 500, so a typo never looks like a server fault.

use std::fmt;

use chrono::NaiveDate;

/// A rejected search request: the caller's mistake, never a server fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchError(pub String);

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SearchError {}

pub(super) fn invalid(message: impl Into<String>) -> SearchError {
    SearchError(message.into())
}

/// What the caller wants searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Repos,
    Issues,
    Pulls,
    Wiki,
    Code,
    /// Commit search is repository-scoped, but it shares the qualifier grammar.
    Commits,
}

impl Kind {
    /// The `result_type` this kind produces.
    pub fn result_type(self) -> &'static str {
        match self {
            Kind::Repos => "repo",
            Kind::Issues => "issue",
            Kind::Pulls => "pull",
            Kind::Wiki => "wiki",
            Kind::Code => "code",
            Kind::Commits => "commit",
        }
    }

    /// Whether this kind understands `state:`, `label:` and `author:`.
    pub fn has_state(self) -> bool {
        matches!(self, Kind::Issues | Kind::Pulls)
    }

    /// Whether a `label:` filter can be applied.
    pub fn has_labels(self) -> bool {
        matches!(self, Kind::Issues | Kind::Pulls)
    }

    /// Whether `author:` can filter this kind.
    ///
    /// On a repository it means the owner, which is what the original parser
    /// did and what callers already rely on; on the other kinds it is the row's
    /// author.
    pub fn has_author(self) -> bool {
        matches!(
            self,
            Kind::Repos | Kind::Issues | Kind::Pulls | Kind::Wiki | Kind::Commits
        )
    }
}

/// Issue state filter. `Merged` is only meaningful for pull requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateFilter {
    Open,
    Closed,
    Merged,
}

impl StateFilter {
    fn parse(value: &str) -> Result<Self, SearchError> {
        match value.to_ascii_lowercase().as_str() {
            "open" => Ok(StateFilter::Open),
            "closed" => Ok(StateFilter::Closed),
            "merged" => Ok(StateFilter::Merged),
            other => Err(invalid(format!(
                "unknown state '{other}': use open, closed or merged"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            StateFilter::Open => "open",
            StateFilter::Closed => "closed",
            StateFilter::Merged => "merged",
        }
    }
}

/// Pull-request CI check state filter (`--checks` / `checks:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksFilter {
    Pending,
    Success,
    Failure,
}

impl ChecksFilter {
    fn parse(value: &str) -> Result<Self, SearchError> {
        match value.to_ascii_lowercase().as_str() {
            "pending" => Ok(ChecksFilter::Pending),
            "success" => Ok(ChecksFilter::Success),
            "failure" => Ok(ChecksFilter::Failure),
            other => Err(invalid(format!(
                "unknown checks state '{other}': use pending, success or failure"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ChecksFilter::Pending => "pending",
            ChecksFilter::Success => "success",
            ChecksFilter::Failure => "failure",
        }
    }
}

/// Issue/PR milestone filter: `milestone:TITLE`, `milestone:none` or `milestone:*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MilestoneFilter {
    Any,
    None,
    Title(String),
}

impl MilestoneFilter {
    fn parse(value: &str) -> Result<Self, SearchError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(invalid("empty milestone filter"));
        }
        match value.to_ascii_lowercase().as_str() {
            "*" | "any" => Ok(MilestoneFilter::Any),
            "none" => Ok(MilestoneFilter::None),
            _ => Ok(MilestoneFilter::Title(value.to_string())),
        }
    }
}

/// Repository visibility filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Private,
}

impl Visibility {
    fn parse(value: &str) -> Result<Self, SearchError> {
        match value.to_ascii_lowercase().as_str() {
            "public" => Ok(Visibility::Public),
            "private" => Ok(Visibility::Private),
            other => Err(invalid(format!(
                "unknown visibility '{other}': use public or private"
            ))),
        }
    }
}

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Asc,
    Desc,
}

impl Order {
    fn parse(value: &str) -> Result<Self, SearchError> {
        match value.to_ascii_lowercase().as_str() {
            "asc" => Ok(Order::Asc),
            "desc" => Ok(Order::Desc),
            other => Err(invalid(format!("unknown order '{other}': use asc or desc"))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Order::Asc => "asc",
            Order::Desc => "desc",
        }
    }

    pub fn sql(self) -> &'static str {
        match self {
            Order::Asc => "ASC",
            Order::Desc => "DESC",
        }
    }
}

/// Which column a sort request names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Created,
    Updated,
    Stars,
    Forks,
    Name,
    Path,
}

impl SortKey {
    fn parse(value: &str, kind: Kind) -> Result<Self, SearchError> {
        let value = value.to_ascii_lowercase();
        let key = match value.as_str() {
            "created" | "created_at" => SortKey::Created,
            "updated" | "updated_at" => SortKey::Updated,
            "stars" if kind == Kind::Repos => SortKey::Stars,
            "forks" if kind == Kind::Repos => SortKey::Forks,
            "name" if kind == Kind::Repos => SortKey::Name,
            "path" if kind == Kind::Code => SortKey::Path,
            other => {
                return Err(invalid(format!(
                    "cannot sort {} by '{other}': use created or updated{}",
                    kind.result_type(),
                    match kind {
                        Kind::Repos => ", stars, forks or name",
                        Kind::Code => " or path",
                        _ => "",
                    }
                )))
            }
        };
        Ok(key)
    }
}

/// One bound of a date filter, rendered as comparable text.
///
/// Columns are compared as `CAST(col AS TEXT)`, which orders identically on
/// SQLite (text), PostgreSQL (`2026-12-21 00:00:00+00`) and MySQL
/// (`2026-12-21 00:00:00`) because the leading `YYYY-MM-DD hh:mm:ss` part is
/// fixed-width. Binding a date string straight to a `timestamptz` column would
/// fail on PostgreSQL instead.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DateRange {
    pub from: Option<String>,
    pub to: Option<String>,
}

impl DateRange {
    fn parse(raw: &str) -> Result<Self, SearchError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(invalid("empty date filter"));
        }
        if let Some((start, end)) = raw.split_once("..") {
            let mut range = DateRange::default();
            if !start.is_empty() {
                range.from = Some(format!("{} 00:00:00", parse_day(start)?));
            }
            if !end.is_empty() {
                range.to = Some(format!("{} 23:59:59", parse_day(end)?));
            }
            if range.from.is_none() && range.to.is_none() {
                return Err(invalid("empty date range"));
            }
            return Ok(range);
        }
        for (prefix, exclusive, is_from) in [
            (">=", false, true),
            (">", true, true),
            ("<=", false, false),
            ("<", true, false),
        ] {
            if let Some(rest) = raw.strip_prefix(prefix) {
                let day = parse_day(rest)?;
                // `>` on a day means "after that day", `<` means "before it".
                let stamp = match (is_from, exclusive) {
                    (true, false) => format!("{day} 00:00:00"),
                    (true, true) => format!("{day} 23:59:59"),
                    (false, false) => format!("{day} 23:59:59"),
                    (false, true) => format!("{day} 00:00:00"),
                };
                return Ok(DateRange {
                    from: is_from.then(|| stamp.clone()),
                    to: (!is_from).then_some(stamp),
                });
            }
        }
        let day = parse_day(raw)?;
        Ok(DateRange {
            from: Some(format!("{day} 00:00:00")),
            to: Some(format!("{day} 23:59:59")),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.from.is_none() && self.to.is_none()
    }
}

fn parse_day(raw: &str) -> Result<String, SearchError> {
    let raw = raw.trim();
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map(|day| day.format("%Y-%m-%d").to_string())
        .map_err(|_| invalid(format!("'{raw}' is not a date: use YYYY-MM-DD")))
}

/// A `repo:` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSelector {
    pub owner: String,
    pub name: String,
}

impl RepoSelector {
    pub fn parse(raw: &str) -> Result<Self, SearchError> {
        let Some((owner, name)) = raw.split_once('/') else {
            return Err(invalid(format!(
                "repository '{raw}' must be written owner/name"
            )));
        };
        let valid = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if !valid(owner) || !valid(name) {
            return Err(invalid(format!(
                "repository '{raw}' must be owner/name using letters, digits, '-', '_' and '.'"
            )));
        }
        Ok(RepoSelector {
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }
}

/// Everything one search request filters on.
#[derive(Debug, Clone, Default)]
pub struct SearchFilters {
    pub refinements: super::refinements::Refinements,
    /// A repository identity already resolved and authorized by the caller.
    pub(super) repository_id: Option<i64>,
    /// Merge issues and pull requests by creation/update time.
    pub mixed_items: bool,
    /// The remaining free text, with every qualifier removed.
    pub query: String,
    pub repo: Option<RepoSelector>,
    /// Username, or `@me` (resolved to the caller's username before SQL).
    pub author: Option<String>,
    pub assignee: Option<String>,
    pub no_assignee: bool,
    pub no_label: bool,
    /// The query used the `no:` qualifier family.
    pub no_qualifier: bool,
    no_assignee_value: Option<bool>,
    no_label_value: Option<bool>,
    /// Issues/PRs: milestone title, `none` or `*`.
    pub milestone: Option<MilestoneFilter>,
    /// Issues/PRs: a user mentioned as `@username` in the title, body or comments.
    pub mentions: Option<String>,
    /// Issues/PRs: a participant (author, assignee/reviewer or commenter).
    pub participant: Option<String>,
    /// Repository namespace scope (user or organization names); several are ORed.
    pub owners: Vec<String>,
    /// Pull requests: a user (or `@me`) with a pending review request.
    pub review_requested: Option<String>,
    /// A reviewer who has submitted a review, including later dismissed reviews.
    pub reviewed_by: Option<String>,
    pub review_status: Option<String>,
    /// Pull requests: combined CI check state of the head commit.
    pub checks: Option<ChecksFilter>,
    pub state: Option<StateFilter>,
    pub issue_type: Option<String>,
    pub label: Vec<String>,
    pub draft: Option<bool>,
    pub base: Option<String>,
    pub head: Option<String>,
    pub visibility: Option<Visibility>,
    pub archived: Option<bool>,
    pub created: Option<DateRange>,
    pub updated: Option<DateRange>,
    pub merged: Option<DateRange>,
    pub language: Option<String>,
    pub stars: Option<StarRange>,
    pub topic: Option<String>,
    pub filename: Option<String>,
    pub path: Option<String>,
    pub sort: Option<SortKey>,
    pub order: Option<Order>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarRange {
    pub min: i64,
    pub max: i64,
}

impl StarRange {
    fn parse(raw: &str) -> Result<Self, SearchError> {
        Self::parse_named(raw, "stars")
    }

    pub fn parse_named(raw: &str, name: &str) -> Result<Self, SearchError> {
        let number = |s: &str| -> Result<i64, SearchError> {
            let n = s
                .parse::<i64>()
                .map_err(|_| invalid(format!("{name} must be non-negative integers")))?;
            if n < 0 {
                return Err(invalid(format!("{name} must be non-negative integers")));
            }
            Ok(n)
        };
        let (min, max) = if let Some((a, b)) = raw.split_once("..") {
            if a.is_empty() && b.is_empty() {
                return Err(invalid(format!("empty {name} range")));
            }
            (
                if a.is_empty() { 0 } else { number(a)? },
                if b.is_empty() { i64::MAX } else { number(b)? },
            )
        } else if let Some(n) = raw.strip_prefix(">=") {
            (number(n)?, i64::MAX)
        } else if let Some(n) = raw.strip_prefix('>') {
            (
                number(n)?
                    .checked_add(1)
                    .ok_or_else(|| invalid(format!("{name} range overflow")))?,
                i64::MAX,
            )
        } else if let Some(n) = raw.strip_prefix("<=") {
            (0, number(n)?)
        } else if let Some(n) = raw.strip_prefix('<') {
            (
                0,
                number(n)?
                    .checked_sub(1)
                    .ok_or_else(|| invalid(format!("empty {name} range")))?,
            )
        } else {
            let n = number(raw)?;
            (n, n)
        };
        if min > max {
            return Err(invalid(format!("empty {name} range")));
        }
        Ok(Self { min, max })
    }
}

impl SearchFilters {
    /// Parse `raw` (free text plus qualifiers).
    ///
    /// Conflicting repeats (`state:open state:closed`, `sort:created
    /// sort:updated`) are an error rather than last-one-wins: a caller that
    /// contradicts itself is more likely to have a bug than an intent.
    pub fn parse(raw: &str, kind: Kind) -> Result<Self, SearchError> {
        Self::parse_inner(raw, kind, false)
    }

    /// Parse an explicit advanced query, refusing unknown qualifier names.
    pub fn parse_advanced(raw: &str, kind: Kind) -> Result<Self, SearchError> {
        Self::parse_inner(raw, kind, true)
    }

    fn parse_inner(raw: &str, kind: Kind, strict: bool) -> Result<Self, SearchError> {
        let mut filters = SearchFilters::default();
        let mut text = Vec::new();
        for token in tokenize(raw)? {
            let Some((key, value)) = token.split_once(':') else {
                text.push(token);
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                if strict {
                    return Err(invalid(format!("empty {key}: qualifier")));
                }
                // `foo:` is text, not a broken filter.
                text.push(token);
                continue;
            }
            if !filters.apply(key, value, kind)? {
                if strict {
                    return Err(invalid(format!("unknown {key}: qualifier")));
                }
                // Not a qualifier: it stays part of the searched text.
                text.push(token);
            }
        }
        filters.query = text.join(" ");
        filters.validate(kind)?;
        Ok(filters)
    }

    /// Apply a structured flag (its value may contain spaces).
    pub fn apply_explicit(
        &mut self,
        key: &str,
        value: &str,
        kind: Kind,
    ) -> Result<(), SearchError> {
        let value = value.trim();
        if value.is_empty() || !self.apply(key, value, kind)? {
            return Err(invalid(format!("invalid {key} filter")));
        }
        Ok(())
    }

    /// Apply one `key:value` token. Returns whether it was a filter this kind
    /// understands; `false` leaves the token to the free-text query.
    fn apply(&mut self, key: &str, value: &str, kind: Kind) -> Result<bool, SearchError> {
        let key = key.to_ascii_lowercase();
        if self.refinements.apply(kind, &key, value)? {
            return Ok(true);
        }
        match key.as_str() {
            "repo" | "repository" => {
                let parsed = RepoSelector::parse(value)?;
                set_once(&mut self.repo, parsed, "repo")?;
            }
            "author" | "user" if kind.has_author() => {
                set_once(&mut self.author, value.to_string(), "author")?;
            }
            "assignee" if matches!(kind, Kind::Issues | Kind::Pulls) => {
                set_once(&mut self.assignee, value.to_string(), "assignee")?;
            }
            "no" if kind.has_state() => {
                match value.to_ascii_lowercase().as_str() {
                    "assignee" => self.set_no_assignee(true)?,
                    "label" => self.set_no_label(true)?,
                    "milestone" => {
                        set_once(&mut self.milestone, MilestoneFilter::None, "milestone")?;
                    }
                    "project" => {
                        self.refinements.apply(kind, "no-project", "true")?;
                    }
                    _ => {
                        return Err(invalid(
                            "no: accepts assignee, label, milestone and project",
                        ))
                    }
                }
                self.no_qualifier = true;
            }
            "no-assignee" | "no_assignee" if kind.has_state() => {
                self.set_no_assignee(parse_bool(value, "no-assignee")?)?;
            }
            "no-label" | "no_label" if kind.has_labels() => {
                self.set_no_label(parse_bool(value, "no-label")?)?;
            }
            "milestone" if kind.has_state() => {
                set_once(
                    &mut self.milestone,
                    MilestoneFilter::parse(value)?,
                    "milestone",
                )?;
            }
            "mentions" | "mention" if kind.has_state() => {
                set_once(&mut self.mentions, value.to_string(), "mentions")?;
            }
            "participant" | "involves" if kind.has_state() => {
                set_once(&mut self.participant, value.to_string(), "participant")?;
            }
            "owner" | "org" => {
                let owner = value.trim();
                if owner.is_empty() || owner.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(invalid(
                        "owner filter must be a single user or organization name",
                    ));
                }
                if !self.owners.iter().any(|existing| existing == owner) {
                    self.owners.push(owner.to_string());
                }
            }
            "review-requested" | "review_requested" if kind == Kind::Pulls => {
                set_once(
                    &mut self.review_requested,
                    value.to_string(),
                    "review-requested",
                )?;
            }
            "reviewed-by" | "reviewed_by" if kind == Kind::Pulls => {
                set_once(&mut self.reviewed_by, value.to_string(), "reviewed-by")?;
            }
            "review" | "review-status" | "review_status" if kind == Kind::Pulls => {
                let value = match value.to_ascii_lowercase().as_str() {
                    "none" => "review_required".to_owned(),
                    "changes-requested" => "changes_requested".to_owned(),
                    value => value.to_owned(),
                };
                if !matches!(
                    value.as_str(),
                    "approved" | "changes_requested" | "review_required"
                ) {
                    return Err(invalid(
                        "review-status must be approved, changes_requested or review_required",
                    ));
                }
                set_once(&mut self.review_status, value, "review-status")?;
            }
            "checks" | "check" if kind == Kind::Pulls => {
                set_once(&mut self.checks, ChecksFilter::parse(value)?, "checks")?;
            }
            "state" if kind.has_state() => {
                let parsed = StateFilter::parse(value)?;
                set_once(&mut self.state, parsed, "state")?;
            }
            "is" if kind.has_state() => match value.to_ascii_lowercase().as_str() {
                "open" | "closed" => {
                    let parsed = StateFilter::parse(value)?;
                    set_once(&mut self.state, parsed, "state")?;
                }
                "merged" if kind == Kind::Pulls => {
                    set_once(&mut self.state, StateFilter::Merged, "state")?;
                }
                "draft" if kind == Kind::Pulls => {
                    set_once(&mut self.draft, true, "draft")?;
                }
                other => {
                    return Err(invalid(format!(
                        "unknown is:{other} for {} search",
                        kind.result_type()
                    )))
                }
            },
            "label" if kind.has_labels() => {
                if !self.label.iter().any(|existing| existing == value) {
                    self.label.push(value.to_string());
                }
            }
            "draft" if kind == Kind::Pulls => {
                set_once(&mut self.draft, parse_bool(value, "draft")?, "draft")?;
            }
            "base" if kind == Kind::Pulls => {
                set_once(&mut self.base, value.to_string(), "base")?;
            }
            "head" if kind == Kind::Pulls => {
                set_once(&mut self.head, value.to_string(), "head")?;
            }
            "visibility" if kind == Kind::Repos || kind.has_state() => {
                let parsed = Visibility::parse(value)?;
                set_once(&mut self.visibility, parsed, "visibility")?;
            }
            "archived" if kind == Kind::Repos || kind.has_state() => {
                set_once(
                    &mut self.archived,
                    parse_bool(value, "archived")?,
                    "archived",
                )?;
            }
            "created" => {
                set_once(&mut self.created, DateRange::parse(value)?, "created")?;
            }
            "updated" => {
                set_once(&mut self.updated, DateRange::parse(value)?, "updated")?;
            }
            "merged" | "merged-at" if kind == Kind::Pulls => {
                set_once(&mut self.merged, DateRange::parse(value)?, "merged")?;
            }
            "language" if matches!(kind, Kind::Code | Kind::Repos) || kind.has_state() => {
                if kind.has_state()
                    && (value.len() > 255
                        || value.chars().any(char::is_control)
                        || value.trim().is_empty())
                {
                    return Err(invalid("language requires a value of 1-255 bytes"));
                }
                set_once(&mut self.language, value.to_ascii_lowercase(), "language")?;
            }
            "topic" if kind == Kind::Repos => {
                if !value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    || value.len() > 50
                {
                    return Err(invalid(
                        "topic must contain 1-50 letters, digits, '-', '_' or '.'",
                    ));
                }
                set_once(&mut self.topic, value.to_ascii_lowercase(), "topic")?;
            }
            "stars" if kind == Kind::Repos => {
                set_once(&mut self.stars, StarRange::parse(value)?, "stars")?;
            }
            "filename" if kind == Kind::Code => {
                set_once(&mut self.filename, value.to_string(), "filename")?;
            }
            "path" if matches!(kind, Kind::Code | Kind::Commits) => {
                let path = value.trim_matches('/').to_string();
                if path.is_empty() {
                    return Err(invalid("empty path filter"));
                }
                set_once(&mut self.path, path, "path")?;
            }
            "sort" => {
                set_once(&mut self.sort, SortKey::parse(value, kind)?, "sort")?;
            }
            "order" => {
                set_once(&mut self.order, Order::parse(value)?, "order")?;
            }
            // A qualifier another search type owns is an error: silently
            // treating `state:open` as a word would answer a question the
            // caller did not ask. Anything else is ordinary text.
            _ if known_elsewhere(&key, kind) => {
                return Err(invalid(format!(
                    "'{key}:' does not filter {} search",
                    kind.result_type()
                )));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Record the absence filter and reject contradictory repetitions.
    pub fn set_no_assignee(&mut self, value: bool) -> Result<(), SearchError> {
        set_once(&mut self.no_assignee_value, value, "no-assignee")?;
        self.no_assignee = value;
        Ok(())
    }

    /// Record the absence filter and reject contradictory repetitions.
    pub fn set_no_label(&mut self, value: bool) -> Result<(), SearchError> {
        set_once(&mut self.no_label_value, value, "no-label")?;
        self.no_label = value;
        Ok(())
    }

    /// Cross-field checks that need the whole request.
    pub fn validate(&mut self, kind: Kind) -> Result<(), SearchError> {
        if let Some(StateFilter::Merged) = self.state {
            if kind != Kind::Pulls {
                return Err(invalid("state:merged only applies to pull request search"));
            }
        }
        if self.sort == Some(SortKey::Path) && kind != Kind::Code {
            return Err(invalid("sort:path only applies to code search"));
        }
        if self.no_assignee && self.assignee.is_some() {
            return Err(invalid("assignee and no-assignee cannot be combined"));
        }
        if self.no_label && !self.label.is_empty() {
            return Err(invalid("label and no-label cannot be combined"));
        }
        Ok(())
    }

    /// Whether the free-text part is empty.
    pub fn has_text(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Whether any filter is set (a filters-only search is legal).
    pub fn has_filters(&self) -> bool {
        !self.refinements.applied().is_empty()
            || self.repo.is_some()
            || self.author.is_some()
            || self.assignee.is_some()
            || self.no_assignee
            || self.no_label
            || self.milestone.is_some()
            || self.mentions.is_some()
            || self.participant.is_some()
            || !self.owners.is_empty()
            || self.review_requested.is_some()
            || self.reviewed_by.is_some()
            || self.review_status.is_some()
            || self.checks.is_some()
            || self.state.is_some()
            || self.issue_type.is_some()
            || !self.label.is_empty()
            || self.draft.is_some()
            || self.base.is_some()
            || self.head.is_some()
            || self.visibility.is_some()
            || self.archived.is_some()
            || self.created.is_some()
            || self.updated.is_some()
            || self.merged.is_some()
            || self.language.is_some()
            || self.stars.is_some()
            || self.topic.is_some()
            || self.filename.is_some()
            || self.path.is_some()
    }
}

/// Qualifier names that belong to another search type.
fn known_elsewhere(key: &str, kind: Kind) -> bool {
    const ALL: &[&str] = &[
        "repo",
        "repository",
        "author",
        "user",
        "assignee",
        "no",
        "no-assignee",
        "no_assignee",
        "no-label",
        "no_label",
        "milestone",
        "mentions",
        "mention",
        "participant",
        "involves",
        "owner",
        "org",
        "review-requested",
        "review_requested",
        "reviewed-by",
        "reviewed_by",
        "review",
        "review-status",
        "review_status",
        "checks",
        "check",
        "state",
        "is",
        "label",
        "draft",
        "base",
        "head",
        "visibility",
        "archived",
        "created",
        "updated",
        "merged",
        "merged-at",
        "language",
        "stars",
        "topic",
        "filename",
        "path",
        "sort",
        "order",
    ];
    // Each arm answers "is this qualifier owned by a *different* kind?".
    ALL.contains(&key)
        && match key {
            "repo" | "repository" | "created" | "updated" | "sort" | "order" | "owner" | "org" => {
                false
            }
            "author" | "user" => !kind.has_author(),
            "assignee" | "no-assignee" | "no_assignee" => {
                !matches!(kind, Kind::Issues | Kind::Pulls)
            }
            "no" | "no-label" | "no_label" => !kind.has_labels(),
            "milestone" | "mentions" | "mention" | "participant" | "involves" => !kind.has_state(),
            "review-requested" | "review_requested" | "reviewed-by" | "reviewed_by" | "review"
            | "review-status" | "review_status" | "checks" | "check" => kind != Kind::Pulls,
            "state" | "is" => !kind.has_state(),
            "label" => !kind.has_labels(),
            "draft" | "base" | "head" | "merged" | "merged-at" => kind != Kind::Pulls,
            "visibility" => kind != Kind::Repos && !kind.has_state(),
            "archived" => kind != Kind::Repos && !kind.has_state(),
            "language" => !matches!(kind, Kind::Code | Kind::Repos) && !kind.has_state(),
            "filename" => kind != Kind::Code,
            "stars" => kind != Kind::Repos,
            "topic" => kind != Kind::Repos,
            "path" => !matches!(kind, Kind::Code | Kind::Commits),
            _ => false,
        }
}

pub(super) fn set_once<T: PartialEq>(
    slot: &mut Option<T>,
    value: T,
    name: &str,
) -> Result<(), SearchError> {
    match slot {
        Some(existing) if *existing != value => Err(invalid(format!(
            "conflicting {name}: filter given twice with different values"
        ))),
        Some(_) => Ok(()),
        None => {
            *slot = Some(value);
            Ok(())
        }
    }
}

pub(super) fn parse_bool(value: &str, name: &str) -> Result<bool, SearchError> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        other => Err(invalid(format!(
            "{name}:{other} is not a boolean: use true or false"
        ))),
    }
}

/// Split on whitespace, keeping double-quoted runs (and the quotes) together.
///
/// `label:"good first issue"` is one token; an unterminated quote is an
/// error, because guessing where the value ends would silently search
/// something the caller did not ask for.
fn tokenize(raw: &str) -> Result<Vec<String>, SearchError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in raw.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err(invalid("unterminated quote in the search query"));
    }
    if started {
        tokens.push(current);
    }
    Ok(tokens)
}

#[cfg(test)]
#[path = "filters_tests.rs"]
mod filters_tests;
