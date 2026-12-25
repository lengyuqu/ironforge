//! Preserve historical issue numbers and reconcile per-project issue identity.
//! The backfill never renumbers an existing issue or discards its transfer log.
use sea_orm_migration::prelude::*;

pub struct Migration;
impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261225_000001_issue_transfer_identity"
    }
}

const IDENTITY: &str = "uq_project_item_object";
const ARCHIVE: &str = "project_item_transfer_conflicts";
const CLAIMS: &str = "issue_number_claims";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table(CLAIMS).await? {
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new(CLAIMS))
                        .col(
                            ColumnDef::new(Alias::new("repo_id"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Alias::new("number"))
                                .big_integer()
                                .not_null(),
                        )
                        .col(ColumnDef::new(Alias::new("issue_id")).big_integer().null())
                        .primary_key(
                            Index::create()
                                .col(Alias::new("repo_id"))
                                .col(Alias::new("number")),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Alias::new(CLAIMS), Alias::new("repo_id"))
                                .to(Alias::new("repositories"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        let db = manager.get_connection();
        // Include tombstones, the original coordinates and BOTH ends of
        // every hop. Do not cascade claims on issue deletion.
        db.execute_unprepared(
            "INSERT INTO issue_number_claims (repo_id, number, issue_id)
             SELECT h.rid, h.num, CASE WHEN MIN(h.iid) = MAX(h.iid) THEN MIN(h.iid) ELSE NULL END
             FROM (
                 SELECT repo_id rid, number num, id iid FROM issues
                 UNION ALL SELECT original_repo_id, original_number, id FROM issues
                 UNION ALL SELECT from_repo_id, from_number, issue_id FROM issue_transfers
                 UNION ALL SELECT to_repo_id, to_number, issue_id FROM issue_transfers
             ) h
             JOIN repositories r ON r.id=h.rid
             LEFT JOIN issue_number_claims c ON c.repo_id=h.rid AND c.number=h.num
             WHERE h.num > 0 AND c.repo_id IS NULL GROUP BY h.rid,h.num",
        )
        .await?;

        // Archive BOTH sides, including the winner before it is re-bound.
        // Project deletion removes its private history. Source repo deletion
        // must not erase notes for an issue now living elsewhere.
        if !manager.has_table(ARCHIVE).await? {
            let mut table = Table::create();
            table.table(Alias::new(ARCHIVE)).col(
                ColumnDef::new(Alias::new("item_id"))
                    .big_integer()
                    .primary_key(),
            );
            for column in [
                "winner_id",
                "project_id",
                "source_repo_id",
                "object_id",
                "version",
                "created_by",
            ] {
                table.col(ColumnDef::new(Alias::new(column)).big_integer().not_null());
            }
            table
                .col(ColumnDef::new(Alias::new("status")).string().not_null())
                .col(ColumnDef::new(Alias::new("note")).text().null());
            for column in ["created_at", "updated_at"] {
                table.col(
                    ColumnDef::new(Alias::new(column))
                        .timestamp_with_time_zone()
                        .not_null(),
                );
            }
            table.foreign_key(
                ForeignKey::create()
                    .from(Alias::new(ARCHIVE), Alias::new("project_id"))
                    .to(Alias::new("projects"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            );
            manager.create_table(table.to_owned()).await?;
        }
        if !manager.has_index("project_items", IDENTITY).await? {
            // Rank by last edit, with ID breaking ties. The join makes the
            // copy repeatable after interrupted DDL on MySQL.
            db.execute_unprepared(
                "INSERT INTO project_item_transfer_conflicts
                 (item_id,winner_id,project_id,source_repo_id,object_id,version,created_by,status,note,created_at,updated_at)
                 SELECT p.id,p.winner,p.project_id,p.source_repo_id,p.object_id,p.version,p.created_by,p.status,p.note,p.created_at,p.updated_at
                 FROM (SELECT pi.*,
                     FIRST_VALUE(id) OVER (PARTITION BY project_id,object_id ORDER BY updated_at DESC,id DESC) winner,
                     COUNT(*) OVER (PARTITION BY project_id,object_id) copies
                     FROM project_items pi WHERE object_type='issue') p
                 LEFT JOIN project_item_transfer_conflicts a ON a.item_id=p.id
                 WHERE p.copies>1 AND a.item_id IS NULL"
            ).await?;
            db.execute_unprepared(
                "DELETE FROM project_items WHERE object_type='issue' AND id IN
                  (SELECT item_id FROM project_item_transfer_conflicts WHERE item_id<>winner_id)",
            )
            .await?;
            db.execute_unprepared(
                "UPDATE project_items SET source_repo_id=(SELECT i.repo_id FROM issues i WHERE i.id=project_items.object_id),
                     version=version+1, updated_at=CURRENT_TIMESTAMP
                 WHERE object_type='issue' AND EXISTS
                   (SELECT 1 FROM issues i WHERE i.id=project_items.object_id AND i.repo_id<>project_items.source_repo_id)"
            ).await?;
            manager
                .create_index(
                    Index::create()
                        .name(IDENTITY)
                        .table(Alias::new("project_items"))
                        .col(Alias::new("project_id"))
                        .col(Alias::new("object_type"))
                        .col(Alias::new("object_id"))
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Never discard numbered URLs or the only copy of a private note.
        // Empty test databases can roll back through this migration.
        use sea_orm_migration::sea_orm::Statement;
        let db = manager.get_connection();
        for name in [ARCHIVE, CLAIMS] {
            if manager.has_table(name).await?
                && db
                    .query_one_raw(Statement::from_string(
                        manager.get_database_backend(),
                        format!("SELECT 1 FROM {name} LIMIT 1"),
                    ))
                    .await?
                    .is_some()
            {
                return Err(DbErr::Custom(
                    "issue identity data present: downgrade using a full backup".into(),
                ));
            }
        }
        if manager.has_index("project_items", IDENTITY).await? {
            manager
                .drop_index(
                    Index::drop()
                        .name(IDENTITY)
                        .table(Alias::new("project_items"))
                        .to_owned(),
                )
                .await?;
        }
        for name in [ARCHIVE, CLAIMS] {
            manager
                .drop_table(Table::drop().if_exists().table(Alias::new(name)).to_owned())
                .await?;
        }
        Ok(())
    }
}
