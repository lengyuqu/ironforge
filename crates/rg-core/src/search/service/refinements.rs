use anyhow::{bail, Result};
use rg_db::entities::{organization_member, project};
use sea_orm::sea_query::Query;
use sea_orm::{
    ColumnTrait, Condition, DatabaseBackend, DatabaseConnection, EntityTrait, ExprTrait,
    QueryFilter, QueryOrder, QuerySelect, Value,
};

use super::{escape_like, Where};
use crate::project::access::{role_for, Actor};
use crate::search::filters::{Kind, SearchFilters, StarRange};
use crate::search::refinements::{MatchField, ProjectFilter};

const MAX_PROJECT_CANDIDATES: u64 = 1_000;

pub(super) async fn project_ids(
    db: &DatabaseConnection,
    filter: Option<ProjectFilter>,
    actor_id: Option<i64>,
) -> Result<Vec<i64>> {
    let (Some(filter), Some(id)) = (filter, actor_id) else {
        return Ok(Vec::new());
    };
    let query = project::Entity::find().filter(project::Column::DeletedAt.is_null());
    let candidates = match filter {
        ProjectFilter::Id(project) => query.filter(project::Column::Id.eq(project)),
        ProjectFilter::NoneVisible => {
            let memberships = Query::select()
                .column(organization_member::Column::OrgId)
                .from(organization_member::Entity)
                .and_where(organization_member::Column::UserId.eq(id))
                .to_owned();
            query.filter(
                Condition::any()
                    .add(
                        project::Column::OrganizationId
                            .is_null()
                            .and(project::Column::OwnerId.eq(id)),
                    )
                    .add(project::Column::OrganizationId.in_subquery(memberships)),
            )
        }
    };
    let candidates = candidates
        .order_by_asc(project::Column::Id)
        .limit(MAX_PROJECT_CANDIDATES + 1)
        .all(db)
        .await?;
    if candidates.len() as u64 > MAX_PROJECT_CANDIDATES {
        bail!("project visibility check exceeds 1000 candidates; select a single project");
    }
    let mut visible = Vec::new();
    for candidate in candidates {
        let actor = Actor {
            id,
            organization_id: candidate.organization_id,
            token_id: None,
            allow_repos: None,
        };
        if role_for(db, actor, &candidate).await?.is_some() {
            visible.push(candidate.id);
        }
    }
    Ok(visible)
}

pub(super) fn numeric_range(where_: &mut Where, expression: &str, range: &StarRange) {
    where_.bind(format!("{expression} >= ?"), Value::from(range.min));
    where_.bind(format!("{expression} <= ?"), Value::from(range.max));
}

pub(super) fn repos(where_: &mut Where, backend: DatabaseBackend, filters: &SearchFilters) {
    let extra = &filters.refinements;
    if let Some(license) = &extra.license {
        where_.bind("LOWER(r.license) = ?", Value::from(license.clone()));
    }
    if let Some(forks) = &extra.forks {
        numeric_range(where_, "r.forks_count", forks);
    }
    if let Some(size) = &extra.size {
        let current_branch = if backend == DatabaseBackend::MySql {
            "BINARY sz.default_branch = BINARY r.default_branch"
        } else {
            "sz.default_branch = r.default_branch"
        };
        where_.bind_many(
            format!(
                "EXISTS (SELECT 1 FROM repository_git_size_observations sz
              WHERE sz.repo_id = r.id AND {current_branch}
              AND sz.observed_at >= ? AND sz.observed_at >= r.updated_at
              AND sz.default_ref_oid IS NOT NULL AND sz.bytes >= ? AND sz.bytes <= ?)"
            ),
            vec![
                crate::search::git_sizes::oldest_usable_observation().into(),
                size.min.into(),
                size.max.into(),
            ],
        );
    }
}

pub(super) fn topic_count(where_: &mut Where, backend: DatabaseBackend, range: &StarRange) {
    let normalized = "REPLACE(REPLACE(REPLACE(REPLACE(COALESCE(r.topics, ''), ' ', ''), '[', ''), ']', ''), '\"', '')";
    let padded = match backend {
        DatabaseBackend::MySql => format!("CONCAT(',', {normalized}, ',')"),
        _ => format!("(',' || {normalized} || ',')"),
    };
    // Canonical topic names cannot contain these marker characters.
    // Encode commas as a pair, then count transitions between adjacent
    // commas without the non-overlapping REPLACE problem on runs of commas.
    let encoded = format!("REPLACE({padded}, ',', '!|')");
    let expression = format!(
        "(LENGTH({padded}) - LENGTH(REPLACE({padded}, ',', '')) - 1
         - (LENGTH({encoded}) - LENGTH(REPLACE({encoded}, '|!', ''))) / 2)"
    );
    numeric_range(where_, &expression, range);
}

// Bare approval/request changes rows, dismissals and reviewer/assignee
// relationships are outside the discussion. A review body and each inline
// comment are separate comments.
const REVIEW_BODY: &str = "rv.pr_id = p.id AND rv.repo_id = p.repo_id     AND rv.action IN ('comment', 'approve', 'request_changes') AND TRIM(COALESCE(rv.body, '')) <> ''";

pub(super) fn items(
    where_: &mut Where,
    backend: DatabaseBackend,
    filters: &SearchFilters,
    kind: Kind,
    project_ids: &[i64],
) {
    let extra = &filters.refinements;
    let issue = kind == Kind::Issues;
    let (table, item_type, locked) = if issue {
        ("i", "issue", "i.is_locked")
    } else {
        (
            "p",
            "pr",
            "EXISTS (SELECT 1 FROM pull_discussion_locks lk WHERE lk.pull_request_id = p.id)",
        )
    };
    if let Some(filter) = extra.project {
        where_.push("(r.org_id IS NULL OR EXISTS (SELECT 1 FROM organizations live_org WHERE live_org.id = r.org_id AND live_org.deleted_at IS NULL))");
        if project_ids.is_empty() {
            if matches!(filter, ProjectFilter::Id(_)) {
                where_.push("1=0");
            }
        } else {
            // Only already-authorized, database-sourced numeric IDs are
            // interpolated. Keeping the bind count fixed also works on SQLite.
            let ids = project_ids
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let exists = format!("EXISTS (SELECT 1 FROM project_items pi JOIN projects j ON j.id = pi.project_id AND j.deleted_at IS NULL WHERE pi.object_type = '{item_type}'                 AND pi.object_id = {table}.id AND pi.source_repo_id = r.id AND pi.project_id IN ({ids}))");
            where_.push(match filter {
                ProjectFilter::Id(_) => exists,
                ProjectFilter::NoneVisible => format!("NOT {exists}"),
            });
        }
    }
    if let Some(value) = extra.locked {
        where_.push(if value {
            locked.to_owned()
        } else {
            format!("NOT ({locked})")
        });
    }
    if let Some(days) = &extra.closed {
        let closed = format!("{table}.closed_at");
        let date = match backend {
            DatabaseBackend::Postgres => {
                format!("TO_CHAR({closed} AT TIME ZONE 'UTC', 'YYYY-MM-DD')")
            }
            DatabaseBackend::MySql => format!("DATE_FORMAT({closed}, '%Y-%m-%d')"),
            _ => format!("DATE({closed})"),
        };
        // A merged PR stores both timestamps. `closed` filters the close
        // timestamp only for currently closed, unmerged objects.
        where_.push(format!("{table}.state = 'closed'"));
        if !issue {
            where_.push("p.merged_at IS NULL");
        }
        if let Some(from) = days.from {
            where_.bind(format!("{date} >= ?"), from.to_string().into());
        }
        if let Some(through) = days.through {
            where_.bind(format!("{date} <= ?"), through.to_string().into());
        }
    }
    let comments = if issue {
        vec![(
            "issue_comments ic",
            "ic.issue_id = i.id",
            "ic.author_id",
            "ic.body",
        )]
    } else {
        vec![
            ("pr_reviews rv", REVIEW_BODY, "rv.reviewer_id", "rv.body"),
            (
                "review_comments rc",
                "rc.pr_id = p.id",
                "rc.author_id",
                "rc.body",
            ),
        ]
    };
    if let Some(user) = &extra.commenter {
        let predicates: Vec<_> = comments.iter().map(|(source, link, author, _)| format!(
            "EXISTS (SELECT 1 FROM {source} JOIN users commenter ON commenter.id = {author} WHERE {link} AND LOWER(commenter.username) = LOWER(?))"
        )).collect();
        where_.bind_many(
            format!("({})", predicates.join(" OR ")),
            vec![user.clone().into(); predicates.len()],
        );
    }
    let comment_count = || {
        let counts: Vec<_> = comments
            .iter()
            .map(|(source, link, _, _)| format!("(SELECT COUNT(*) FROM {source} WHERE {link})"))
            .collect();
        format!("({})", counts.join(" + "))
    };
    if let Some(count) = &extra.comments {
        numeric_range(where_, &comment_count(), count);
    }
    const REACTIONS: &str = "(SELECT COUNT(*) FROM reactions rx
        WHERE rx.issue_id = i.id AND (rx.comment_id = 0 OR EXISTS (
            SELECT 1 FROM issue_comments live_comment
            WHERE live_comment.id = rx.comment_id AND live_comment.issue_id = i.id)))";
    if let Some(range) = &extra.reactions {
        numeric_range(where_, REACTIONS, range);
    }
    if let Some(range) = &extra.interactions {
        numeric_range(
            where_,
            &format!("({} + {REACTIONS})", comment_count()),
            range,
        );
    }
    if let Some(team) = &extra.team_mentions {
        // Match a complete lexical @org/team marker in visible discussion.
        // A longer team name, email address or nested path is not a match.
        let needle = format!("@{}/{}", team.owner, team.name);
        let token_chars = "a-z0-9_./@-";
        let (pattern, operator) = match backend {
            DatabaseBackend::Sqlite => (
                format!(
                    "*[^{}]{}[^{}]*",
                    token_chars,
                    needle.replace('.', "[.]"),
                    token_chars
                ),
                "GLOB",
            ),
            DatabaseBackend::Postgres => (
                format!(
                    "[^{token_chars}]{}[^{token_chars}]",
                    needle.replace('.', "[.]")
                ),
                "~",
            ),
            DatabaseBackend::MySql => (
                format!(
                    "[^{token_chars}]{}[^{token_chars}]",
                    needle.replace('.', "[.]")
                ),
                "REGEXP",
            ),
            _ => unreachable!("unsupported search backend"),
        };
        let predicate = |column: &str| {
            let padded = match backend {
                DatabaseBackend::MySql => format!("CONCAT(' ', COALESCE({column}, ''), ' ')"),
                _ => format!("(' ' || COALESCE({column}, '') || ' ')"),
            };
            format!("LOWER({padded}) {operator} ?")
        };
        let mut predicates = vec![
            predicate(&format!("{table}.title")),
            predicate(&format!("{table}.body")),
        ];
        predicates.extend(comments.iter().map(|(source, link, _, body)| {
            format!(
                "EXISTS (SELECT 1 FROM {source} WHERE {link} AND {})",
                predicate(body)
            )
        }));
        where_.bind_many(
            format!("({})", predicates.join(" OR ")),
            vec![Value::from(pattern); predicates.len()],
        );
    }
    if let Some(fields) = &extra.match_fields {
        let mut predicates = Vec::new();
        for field in fields {
            match field {
                MatchField::Title => {
                    predicates.push(format!("LOWER({table}.title) LIKE LOWER(?) ESCAPE '!'"))
                }
                MatchField::Body => predicates.push(format!(
                    "LOWER(COALESCE({table}.body, '')) LIKE LOWER(?) ESCAPE '!'"
                )),
                MatchField::Comments => {
                    predicates.extend(comments.iter().map(|(source, link, _, body)| format!(
                        "EXISTS (SELECT 1 FROM {source} WHERE {link} AND LOWER({body}) LIKE LOWER(?) ESCAPE '!')"
                    )));
                }
            }
        }
        let pattern = format!("%{}%", escape_like(&filters.query));
        where_.bind_many(
            format!("({})", predicates.join(" OR ")),
            vec![pattern.into(); predicates.len()],
        );
    }
}
