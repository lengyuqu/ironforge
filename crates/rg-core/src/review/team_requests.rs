//! Team review requests are assignment records, independent of review decisions.

use std::collections::HashSet;

use rg_db::entities::{
    organization, pr_team_reviewer_request as requests, pull_request, repository, team,
};
use rg_db::ops::{org_ops, pr_event_ops, pr_reviewer_request_ops, repo_ops, user_ops};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::error::{CoreError, CoreResult};

pub struct TeamRequest {
    pub request: requests::Model,
    pub organization: String,
    pub team: String,
    pub eligible_member_count: usize,
}

pub struct TeamRequestChange {
    pub request: TeamRequest,
    pub changed: bool,
}

async fn list_rows<C: ConnectionTrait>(
    db: &C,
    pr_id: i64,
) -> CoreResult<Vec<(requests::Model, team::Model)>> {
    Ok(requests::Entity::find()
        .filter(requests::Column::PrId.eq(pr_id))
        .order_by_asc(requests::Column::CreatedAt)
        .order_by_asc(requests::Column::TeamId)
        .find_also_related(team::Entity)
        .all(db)
        .await?
        .into_iter()
        .filter_map(|(request, team)| Some((request, team?)))
        .collect())
}

pub async fn list(
    db: &DatabaseConnection,
    repo: &repository::Model,
    pr: &pull_request::Model,
    actor: Option<i64>,
) -> CoreResult<Vec<TeamRequest>> {
    let Some(org_id) = repo.org_id else {
        return Ok(Vec::new());
    };
    if pr.repo_id != repo.id {
        return Err(CoreError::not_found("pull request not found"));
    }
    if repo.is_private {
        let actor = actor.ok_or_else(|| CoreError::not_found("repository not found"))?;
        if !crate::repo::service::project_repo_access(db, repo, actor, false).await? {
            return Err(CoreError::not_found("repository not found"));
        }
    }
    if !crate::org::can_read_org(db, org_id, actor).await? {
        return Ok(Vec::new());
    }
    let Some(org) = org_ops::get_org(db, org_id).await? else {
        return Ok(Vec::new());
    };
    let mut rows = Vec::new();
    for (request, team) in list_rows(db, pr.id).await? {
        if team.org_id == org_id {
            let eligible_member_count =
                eligible_members(db, repo, pr.author_id, &team).await?.len();
            rows.push(describe(request, &org, team, eligible_member_count));
        }
    }
    Ok(rows)
}

fn describe(
    request: requests::Model,
    org: &organization::Model,
    team: team::Model,
    eligible_member_count: usize,
) -> TeamRequest {
    TeamRequest {
        request,
        organization: org.name.clone(),
        team: team.name,
        eligible_member_count,
    }
}

async fn applies_to_repo<C: ConnectionTrait>(
    db: &C,
    team: &team::Model,
    repo: &repository::Model,
) -> CoreResult<bool> {
    if repo.org_id != Some(team.org_id) {
        return Ok(false);
    }
    let mappings = org_ops::list_team_repositories(db, team.id).await?;
    Ok(mappings.is_empty() || mappings.iter().any(|mapping| mapping.repo_id == repo.id))
}

async fn eligible_members<C: ConnectionTrait>(
    db: &C,
    repo: &repository::Model,
    author_id: i64,
    team: &team::Model,
) -> CoreResult<HashSet<i64>> {
    if repo.archived || !applies_to_repo(db, team, repo).await? {
        return Ok(HashSet::new());
    }
    let mut eligible = HashSet::new();
    for member in org_ops::list_team_members(db, team.id).await? {
        if member.user_id == author_id
            || !org_ops::is_org_member(db, team.org_id, member.user_id).await?
        {
            continue;
        }
        let Some(user) = user_ops::find_by_id(db, member.user_id).await? else {
            continue;
        };
        if user.is_active
            && user.deleted_at.is_none()
            && !crate::agent::is_agent(&user)
            && crate::repo::service::project_repo_access(db, repo, user.id, false).await?
        {
            eligible.insert(user.id);
        }
    }
    Ok(eligible)
}

fn valid_handle_segment(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && !value
            .chars()
            .any(|c| c == '/' || c.is_control() || c.is_whitespace())
}

struct LockedTeamRequest {
    txn: DatabaseTransaction,
    pr: pull_request::Model,
    repo: repository::Model,
    org: organization::Model,
    team: team::Model,
}

async fn lock_request(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    org_name: &str,
    team_name: &str,
) -> CoreResult<LockedTeamRequest> {
    if !valid_handle_segment(org_name) || !valid_handle_segment(team_name) {
        return Err(CoreError::invalid_input("team reviewer must use ORG/TEAM"));
    }
    let (txn, pr) = crate::pull_request::discussion::lock_pr(db, repo_id, pr_id).await?;
    let writer = crate::repo::service::discussion_access(&txn, repo_id, actor_id).await?;
    if pr.author_id != actor_id && !writer {
        return Err(CoreError::forbidden(
            "only the PR author or a repository writer may manage reviewers",
        ));
    }
    if !writer
        && rg_db::entities::pull_discussion_lock::Entity::find_by_id(pr.id)
            .one(&txn)
            .await?
            .is_some()
    {
        return Err(CoreError::coded(
            403,
            "DISCUSSION_LOCKED",
            "pull request discussion is locked",
        ));
    }
    let repo = repo_ops::find_by_id(&txn, repo_id)
        .await?
        .ok_or_else(|| CoreError::not_found("repository not found"))?;
    let org = org_ops::get_org_by_name(&txn, org_name)
        .await?
        .filter(|org| repo.org_id == Some(org.id))
        .ok_or_else(|| {
            CoreError::not_found("review team not found in the repository organization")
        })?;
    if !crate::org::can_read_org(&txn, org.id, Some(actor_id)).await? {
        return Err(CoreError::not_found(
            "review team not found in the repository organization",
        ));
    }
    // These backends do not share a common default collation. Refuse ambiguous
    // names where the stored teams differ only by ASCII case.
    let mut matches = org_ops::list_org_teams(&txn, org.id)
        .await?
        .into_iter()
        .filter(|team| team.name.eq_ignore_ascii_case(team_name));
    let team = matches
        .next()
        .ok_or_else(|| CoreError::not_found("review team not found"))?;
    if matches.next().is_some() {
        return Err(CoreError::conflict("review team name is ambiguous"));
    }
    let query = team::Entity::find_by_id(team.id);
    let team = if txn.get_database_backend() == DbBackend::Sqlite {
        query.one(&txn).await?
    } else {
        query.lock_exclusive().one(&txn).await?
    }
    .filter(|team| team.org_id == org.id && team.name.eq_ignore_ascii_case(team_name))
    .ok_or_else(|| CoreError::not_found("review team not found"))?;
    Ok(LockedTeamRequest {
        txn,
        pr,
        repo,
        org,
        team,
    })
}

pub async fn request(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    org_name: &str,
    team_name: &str,
) -> CoreResult<TeamRequestChange> {
    let LockedTeamRequest {
        txn,
        pr,
        repo,
        org,
        team,
    } = lock_request(db, repo_id, pr_id, actor_id, org_name, team_name).await?;
    if !applies_to_repo(&txn, &team, &repo).await? {
        return Err(CoreError::invalid_input(
            "review team is not assigned to this repository",
        ));
    }
    let members = eligible_members(&txn, &repo, pr.author_id, &team).await?;
    let eligible_member_count = members.len();
    if let Some(existing) = requests::Entity::find_by_id((pr.id, team.id))
        .one(&txn)
        .await?
    {
        txn.commit().await?;
        return Ok(TeamRequestChange {
            request: describe(existing, &org, team, eligible_member_count),
            changed: false,
        });
    }
    let mut new_recipients = members;
    for existing in pr_reviewer_request_ops::list_by_pr(&txn, pr.id).await? {
        new_recipients.remove(&existing.reviewer_id);
    }
    for (_, existing) in list_rows(&txn, pr.id).await? {
        for member in eligible_members(&txn, &repo, pr.author_id, &existing).await? {
            new_recipients.remove(&member);
        }
    }
    let request = requests::ActiveModel {
        pr_id: Set(pr.id),
        team_id: Set(team.id),
        requested_by_id: Set(actor_id),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(&txn)
    .await?;
    record(&txn, &pr, actor_id, &team, "review_team_requested").await?;
    txn.commit().await?;

    if !new_recipients.is_empty() {
        let result = notify(db, &pr, &team, new_recipients).await;
        if let Err(error) = result {
            tracing::warn!(%error, pr_id, team_id = team.id, "could not notify requested reviewers");
        }
    }
    Ok(TeamRequestChange {
        request: describe(request, &org, team, eligible_member_count),
        changed: true,
    })
}

pub async fn remove(
    db: &DatabaseConnection,
    repo_id: i64,
    pr_id: i64,
    actor_id: i64,
    org_name: &str,
    team_name: &str,
) -> CoreResult<Option<i64>> {
    let LockedTeamRequest { txn, pr, team, .. } =
        lock_request(db, repo_id, pr_id, actor_id, org_name, team_name).await?;
    let deleted = requests::Entity::delete_by_id((pr.id, team.id))
        .exec(&txn)
        .await?;
    if deleted.rows_affected != 0 {
        record(&txn, &pr, actor_id, &team, "review_team_removed").await?;
    }
    txn.commit().await?;
    Ok((deleted.rows_affected != 0).then_some(team.id))
}

async fn record(
    txn: &DatabaseTransaction,
    pr: &pull_request::Model,
    actor_id: i64,
    team: &team::Model,
    event: &str,
) -> CoreResult<()> {
    pr_event_ops::record(
        txn,
        pr.repo_id,
        pr.id,
        Some(actor_id),
        event,
        None,
        serde_json::json!({ "team_id": team.id, "organization_id": team.org_id }),
    )
    .await?;
    Ok(())
}

async fn notify(
    db: &DatabaseConnection,
    pr: &pull_request::Model,
    team: &team::Model,
    recipients: HashSet<i64>,
) -> CoreResult<()> {
    use crate::notification::dispatch::{dispatch, NotifyRequest};

    let Some(repo) = repo_ops::find_by_id(db, pr.repo_id).await? else {
        return Ok(());
    };
    if requests::Entity::find_by_id((pr.id, team.id))
        .one(db)
        .await?
        .is_none()
    {
        return Ok(());
    }
    let mut recipients: Vec<_> = eligible_members(db, &repo, pr.author_id, team)
        .await?
        .intersection(&recipients)
        .copied()
        .collect();
    recipients.sort_unstable();
    dispatch(
        db,
        None,
        NotifyRequest {
            recipients,
            event_type: "pull_request".into(),
            repo_id: Some(pr.repo_id),
            title: format!("Review requested for pull request #{}", pr.number),
            body: None,
            action_url: None,
        },
    )
    .await;
    Ok(())
}
