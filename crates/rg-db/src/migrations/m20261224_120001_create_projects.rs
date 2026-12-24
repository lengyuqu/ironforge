//! Cross-repository, personal projects (`projects`, `project_items`).
//!
//! A project belongs to one account and tracks issue/pull-request objects from
//! any number of repositories on the same instance. An item's stable identity
//! is `(project_id, source_repo_id, object_type, object_id)` — repository names,
//! issue/PR numbers and current paths are deliberately not part of the key, so
//! rename, transfer and repository-path reuse keep existing items attached to
//! the original repository row (and the visibility check hides them when that
//! row is gone or the reader has lost access).
//!
//! Only additive: two new tables, no existing table is altered. Both tables
//! have idempotent `up`/`down` bodies so a fresh schema, an upgrade and a
//! rollback+reapply all converge.
//!
//! Foreign keys and deletion semantics:
//!
//! * `projects.owner_id` → `users.id` ON DELETE CASCADE: an account is hard
//!   deleted with its personal projects.
//! * `project_items.project_id` → `projects.id` ON DELETE CASCADE.
//! * `project_items.source_repo_id` → `repositories.id` ON DELETE CASCADE: a
//!   hard delete of a repository (including user deletion's repository cascade)
//!   removes its items instead of being blocked. A soft delete keeps the row
//!   and the item; visibility filters soft-deleted repositories out.
//! * `project_items.created_by` → `users.id` ON DELETE CASCADE.
//! * Issue/PR references are polymorphic (`object_type` + `object_id`) and
//!   carry no foreign key; the service verifies the object still exists in the
//!   recorded repository on every read and hides orphaned items.
//!
//! The unique index `uq_project_items_source` is the concurrency guard: two
//! simultaneous adds of the same object make exactly one insert succeed.

use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261224_120001_create_projects"
    }
}

#[derive(DeriveIden)]
enum Projects {
    #[sea_orm(iden = "projects")]
    Table,
    Id,
    OwnerId,
    Name,
    Description,
    State,
    Version,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum ProjectItems {
    #[sea_orm(iden = "project_items")]
    Table,
    Id,
    ProjectId,
    SourceRepoId,
    ObjectType,
    ObjectId,
    Status,
    Note,
    Version,
    CreatedBy,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Repositories {
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("projects").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Projects::Table)
                        .if_not_exists()
                        .col(
                            ColumnDef::new(Projects::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(ColumnDef::new(Projects::OwnerId).big_integer().not_null())
                        .col(ColumnDef::new(Projects::Name).string_len(200).not_null())
                        .col(ColumnDef::new(Projects::Description).text().null())
                        .col(
                            ColumnDef::new(Projects::State)
                                .string_len(16)
                                .not_null()
                                .default("open"),
                        )
                        .col(
                            ColumnDef::new(Projects::Version)
                                .big_integer()
                                .not_null()
                                .default(1),
                        )
                        .col(
                            ColumnDef::new(Projects::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Projects::UpdatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Projects::Table, Projects::OwnerId)
                                .to(Users::Table, Users::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name("idx_projects_owner_state")
                        .table(Projects::Table)
                        .col(Projects::OwnerId)
                        .col(Projects::State)
                        .to_owned(),
                )
                .await?;
        }

        if !manager.has_table("project_items").await? {
            manager
                .create_table(
                    Table::create()
                        .table(ProjectItems::Table)
                        .if_not_exists()
                        .col(
                            ColumnDef::new(ProjectItems::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::ProjectId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::SourceRepoId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::ObjectType)
                                .string_len(16)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::ObjectId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::Status)
                                .string_len(16)
                                .not_null()
                                .default("todo"),
                        )
                        .col(ColumnDef::new(ProjectItems::Note).text().null())
                        .col(
                            ColumnDef::new(ProjectItems::Version)
                                .big_integer()
                                .not_null()
                                .default(1),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::CreatedBy)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ProjectItems::UpdatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(ProjectItems::Table, ProjectItems::ProjectId)
                                .to(Projects::Table, Projects::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(ProjectItems::Table, ProjectItems::SourceRepoId)
                                .to(Repositories::Table, Repositories::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(ProjectItems::Table, ProjectItems::CreatedBy)
                                .to(Users::Table, Users::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
            // Stable association: never key an item by mutable repository name
            // or issue/PR number. This index also settles concurrent adds.
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name("uq_project_items_source")
                        .table(ProjectItems::Table)
                        .col(ProjectItems::ProjectId)
                        .col(ProjectItems::SourceRepoId)
                        .col(ProjectItems::ObjectType)
                        .col(ProjectItems::ObjectId)
                        .unique()
                        .to_owned(),
                )
                .await?;
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name("idx_project_items_project_status")
                        .table(ProjectItems::Table)
                        .col(ProjectItems::ProjectId)
                        .col(ProjectItems::Status)
                        .to_owned(),
                )
                .await?;
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name("idx_project_items_source_repo")
                        .table(ProjectItems::Table)
                        .col(ProjectItems::SourceRepoId)
                        .to_owned(),
                )
                .await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(ProjectItems::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(Projects::Table).if_exists().to_owned())
            .await
    }
}
