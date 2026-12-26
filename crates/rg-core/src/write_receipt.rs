//! Recovery receipts on the domain transaction. A receipt stays addressable
//! even if its original object has moved or been deleted.

use rg_db::entities::write_receipt::{self, ActiveModel, Entity, Model};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    Set,
};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, CoreResult};

#[derive(Clone, Copy)]
pub enum Operation {
    IssueCreate,
    PrCreate,
    Attachment,
    PrReview,
    InlineReviewComment,
}

impl Operation {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "issue-create" => Some(Self::IssueCreate),
            "pr-create" => Some(Self::PrCreate),
            "attachment" => Some(Self::Attachment),
            "pr-review" => Some(Self::PrReview),
            "inline-review-comment" => Some(Self::InlineReviewComment),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::IssueCreate => "issue-create",
            Self::PrCreate => "pr-create",
            Self::Attachment => "attachment",
            Self::PrReview => "pr-review",
            Self::InlineReviewComment => "inline-review-comment",
        }
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub async fn lookup(
    db: &impl ConnectionTrait,
    repo_id: i64,
    actor_id: i64,
    operation: Operation,
    operation_id: &str,
) -> CoreResult<Option<Model>> {
    Ok(Entity::find()
        .filter(write_receipt::Column::RepoId.eq(repo_id))
        .filter(write_receipt::Column::ActorId.eq(actor_id))
        .filter(write_receipt::Column::Operation.eq(operation.name()))
        .filter(write_receipt::Column::OperationId.eq(operation_id))
        .one(db)
        .await?)
}

/// Constructed from the authorized HTTP caller and the concrete write input.
pub struct Key {
    repo_id: i64,
    actor_id: i64,
    operation: Operation,
    id: String,
    fingerprint: String,
}

impl Key {
    pub fn new(
        repo_id: i64,
        actor_id: i64,
        operation: Operation,
        id: String,
        input: &[u8],
    ) -> Self {
        Self {
            repo_id,
            actor_id,
            operation,
            id,
            fingerprint: hex::encode(Sha256::digest(input)),
        }
    }

    /// Call after taking the repository write lock. It serializes receipt
    /// checks across concurrent requests using the same key.
    pub async fn existing(&self, tx: &DatabaseTransaction) -> CoreResult<Option<Model>> {
        let row = lookup(tx, self.repo_id, self.actor_id, self.operation, &self.id).await?;
        if row
            .as_ref()
            .is_some_and(|row| row.fingerprint != self.fingerprint)
        {
            return Err(CoreError::conflict(
                "recovery ID already belongs to different input",
            ));
        }
        Ok(row)
    }

    pub async fn record(
        &self,
        tx: &DatabaseTransaction,
        object_id: i64,
        object_number: i64,
    ) -> CoreResult<()> {
        ActiveModel {
            repo_id: Set(self.repo_id),
            actor_id: Set(self.actor_id),
            operation: Set(self.operation.name().into()),
            operation_id: Set(self.id.clone()),
            fingerprint: Set(self.fingerprint.clone()),
            object_id: Set(object_id),
            object_number: Set(object_number),
            ..Default::default()
        }
        .insert(tx)
        .await?;
        Ok(())
    }
}
