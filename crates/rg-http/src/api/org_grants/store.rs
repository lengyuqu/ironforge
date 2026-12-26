//! Durable grant transitions. Version changes and audit events share a transaction.

use super::*;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ConnectionTrait, DatabaseTransaction, Set, TransactionTrait,
};

pub(super) async fn find_slot(
    state: &AppState,
    org: i64,
    uid: i64,
) -> Result<Option<grant::Model>, AppError> {
    Ok(grant::Entity::find()
        .filter(grant::Column::OrgId.eq(org))
        .filter(grant::Column::UserId.eq(uid))
        .filter(grant::Column::ClientId.eq(CLIENT))
        .one(&state.db)
        .await?)
}

pub(super) async fn get_or_create(
    state: &AppState,
    org: i64,
    uid: i64,
) -> Result<grant::Model, AppError> {
    if let Some(record) = find_slot(state, org, uid).await? {
        return Ok(record);
    }
    let draft = grant::ActiveModel {
        org_id: Set(org),
        user_id: Set(uid),
        client_id: Set(CLIENT.to_owned()),
        version: Set(0),
        updated_at: Set(Utc::now()),
        ..Default::default()
    };
    match draft.insert(&state.db).await {
        Ok(record) => Ok(record),
        Err(error) => find_slot(state, org, uid)
            .await?
            .ok_or_else(|| error.into()),
    }
}

pub(super) async fn replay(
    state: &AppState,
    id: &str,
    grant_id: i64,
    range: &Bounds,
    pat_id: i64,
) -> Result<Option<request::Model>, AppError> {
    let Some(row) = request::Entity::find_by_id(id.to_owned())
        .one(&state.db)
        .await?
    else {
        return Ok(None);
    };
    let mut canonical = range.clone();
    canonical.repository_ids.sort_unstable();
    canonical.repository_ids.dedup();
    canonical.expires_at = DateTime::from_timestamp(range.expires_at.timestamp(), 0)
        .ok_or_else(|| AppError::bad_request("invalid grant expiration"))?;
    if row.grant_id != grant_id
        || row.source_pat_id != pat_id
        || bounds(Some(&row.requested_bounds))? != Some(canonical)
    {
        return Err(conflict());
    }
    Ok(Some(row))
}

pub(super) struct Proposal<'a> {
    pub id: String,
    pub range: &'a Bounds,
    pub previous: Option<String>,
    pub member: Membership,
    pub pat_id: i64,
    pub ip: Option<String>,
}

pub(super) async fn request(
    state: &AppState,
    record: &grant::Model,
    proposal: Proposal<'_>,
) -> Result<request::Model, AppError> {
    let Proposal {
        id,
        range,
        previous,
        member,
        pat_id,
        ip,
    } = proposal;
    let now = Utc::now();
    let requested = range.encode()?;
    let review_expires_at = (now + TimeDelta::minutes(REVIEW_MINUTES)).min(range.expires_at);
    let txn = state.db.begin().await?;
    let insertion = request::ActiveModel {
        id: Set(id.clone()),
        grant_id: Set(record.id),
        source_pat_id: Set(pat_id),
        base_version: Set(record.version),
        membership_id: Set(member.subject),
        owner_membership_id: Set(member.owner),
        previous_bounds: Set(previous.clone()),
        requested_bounds: Set(requested.clone()),
        state: Set("pending".into()),
        created_at: Set(now),
        review_expires_at: Set(review_expires_at),
    }
    .insert(&txn)
    .await;
    let row = match insertion {
        Ok(row) => row,
        Err(error) => {
            txn.rollback().await?;
            return replay(state, &id, record.id, range, pat_id)
                .await?
                .ok_or_else(|| error.into());
        }
    };
    audit(
        &txn,
        record,
        AuditChange {
            actor: record.user_id,
            action: if previous.is_some() {
                "expansion_requested"
            } else {
                "requested"
            },
            approval: Some(id),
            before: previous,
            after: Some(requested),
            ip,
        },
    )
    .await?;
    txn.commit().await?;
    Ok(row)
}

pub(super) async fn decide(
    state: &AppState,
    record: &grant::Model,
    row: request::Model,
    actor: i64,
    approve: bool,
    ip: Option<String>,
) -> Result<request::Model, AppError> {
    let now = Utc::now();
    let txn = state.db.begin().await?;
    let decision = if approve { "approved" } else { "denied" };
    if approve {
        advance(
            grant::Entity::update_many()
                .col_expr(
                    grant::Column::Bounds,
                    Expr::value(Some(row.requested_bounds.clone())),
                )
                .col_expr(
                    grant::Column::MembershipId,
                    Expr::value(Some(row.membership_id)),
                )
                .col_expr(
                    grant::Column::OwnerMembershipId,
                    Expr::value(row.owner_membership_id),
                )
                .col_expr(
                    grant::Column::ApprovalReference,
                    Expr::value(Some(row.id.clone())),
                )
                .col_expr(
                    grant::Column::RevokedAt,
                    Expr::value(Option::<DateTime<Utc>>::None),
                ),
            record,
            &txn,
        )
        .await?;
    }
    let changed = request::Entity::update_many()
        .col_expr(request::Column::State, Expr::value(decision))
        .filter(request::Column::Id.eq(&row.id))
        .filter(request::Column::State.eq("pending"))
        .filter(request::Column::ReviewExpiresAt.gt(now))
        .exec(&txn)
        .await?;
    if changed.rows_affected != 1 {
        return Err(conflict());
    }
    audit(
        &txn,
        record,
        AuditChange {
            actor,
            action: decision,
            approval: Some(row.id.clone()),
            before: row.previous_bounds.clone(),
            after: Some(row.requested_bounds.clone()),
            ip,
        },
    )
    .await?;
    txn.commit().await?;
    Ok(request::Model {
        state: decision.to_owned(),
        ..row
    })
}

pub(super) async fn narrow(
    state: &AppState,
    record: &grant::Model,
    next: String,
    ip: Option<String>,
) -> Result<(), AppError> {
    let txn = state.db.begin().await?;
    advance(
        grant::Entity::update_many()
            .col_expr(grant::Column::Bounds, Expr::value(Some(next.clone()))),
        record,
        &txn,
    )
    .await?;
    audit(
        &txn,
        record,
        AuditChange {
            actor: record.user_id,
            action: "narrowed",
            approval: record.approval_reference.clone(),
            before: record.bounds.clone(),
            after: Some(next),
            ip,
        },
    )
    .await?;
    Ok(txn.commit().await?)
}

pub(super) async fn revoke(
    state: &AppState,
    record: &grant::Model,
    actor: i64,
    ip: Option<String>,
) -> Result<(), AppError> {
    let txn = state.db.begin().await?;
    advance(
        grant::Entity::update_many()
            .col_expr(grant::Column::RevokedAt, Expr::value(Some(Utc::now()))),
        record,
        &txn,
    )
    .await?;
    audit(
        &txn,
        record,
        AuditChange {
            actor,
            action: "revoked",
            approval: record.approval_reference.clone(),
            before: record.bounds.clone(),
            after: None,
            ip,
        },
    )
    .await?;
    Ok(txn.commit().await?)
}

async fn advance(
    update: sea_orm::UpdateMany<grant::Entity>,
    record: &grant::Model,
    txn: &DatabaseTransaction,
) -> Result<(), AppError> {
    let version = record.version.checked_add(1).ok_or_else(conflict)?;
    let updated = update
        .col_expr(grant::Column::Version, Expr::value(version))
        .col_expr(grant::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(grant::Column::Id.eq(record.id))
        .filter(grant::Column::Version.eq(record.version))
        .exec(txn)
        .await?;
    if updated.rows_affected != 1 {
        return Err(conflict());
    }
    Ok(())
}

struct AuditChange {
    actor: i64,
    action: &'static str,
    approval: Option<String>,
    before: Option<String>,
    after: Option<String>,
    ip: Option<String>,
}

async fn audit(
    db: &impl ConnectionTrait,
    record: &grant::Model,
    change: AuditChange,
) -> Result<(), AppError> {
    event::ActiveModel {
        grant_id: Set(record.id),
        actor_id: Set(change.actor),
        action: Set(change.action.into()),
        approval_reference: Set(change.approval),
        previous_bounds: Set(change.before),
        new_bounds: Set(change.after),
        ip_address: Set(change.ip),
        created_at: Set(Utc::now()),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(())
}
