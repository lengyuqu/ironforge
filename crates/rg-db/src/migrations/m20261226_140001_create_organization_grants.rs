//! Add versioned organization grants, consent requests, sessions and history.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const GRANTS: &str = "organization_grants";
const REQUESTS: &str = "organization_grant_requests";
const SESSIONS: &str = "organization_grant_sessions";
const EVENTS: &str = "organization_grant_events";

fn id() -> ColumnDef {
    ColumnDef::new(Alias::new("id"))
        .big_integer()
        .auto_increment()
        .primary_key()
        .to_owned()
}

fn integer(name: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(name)).big_integer().to_owned()
}

fn string(name: &str, len: u32) -> ColumnDef {
    ColumnDef::new(Alias::new(name)).string_len(len).to_owned()
}

fn text(name: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(name)).text().to_owned()
}

fn date(name: &str) -> ColumnDef {
    ColumnDef::new(Alias::new(name))
        .timestamp_with_time_zone()
        .to_owned()
}

fn cascade(table: &str, field: &str, target: &str) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .from(Alias::new(table), Alias::new(field))
        .to(Alias::new(target), Alias::new("id"))
        .on_delete(ForeignKeyAction::Cascade)
        .to_owned()
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(GRANTS))
                    .if_not_exists()
                    .col(id())
                    .col(integer("org_id").not_null())
                    .col(integer("user_id").not_null())
                    .col(string("client_id", 20).not_null())
                    .col(integer("version").not_null())
                    .col(integer("membership_id"))
                    .col(integer("owner_membership_id"))
                    .col(text("bounds"))
                    .col(string("approval_reference", 36))
                    .col(date("revoked_at"))
                    .col(date("updated_at").not_null())
                    .foreign_key(&mut cascade(GRANTS, "org_id", "organizations"))
                    .foreign_key(&mut cascade(GRANTS, "user_id", "users"))
                    .to_owned(),
            )
            .await?;
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(REQUESTS))
                    .if_not_exists()
                    .col(string("id", 36).primary_key())
                    .col(integer("grant_id").not_null())
                    .col(integer("source_pat_id").not_null())
                    .col(integer("base_version").not_null())
                    .col(integer("membership_id").not_null())
                    .col(integer("owner_membership_id"))
                    .col(text("previous_bounds"))
                    .col(text("requested_bounds").not_null())
                    .col(string("state", 20).not_null())
                    .col(date("created_at").not_null())
                    .col(date("review_expires_at").not_null())
                    .foreign_key(&mut cascade(REQUESTS, "grant_id", GRANTS))
                    .to_owned(),
            )
            .await?;
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(SESSIONS))
                    .if_not_exists()
                    .col(string("token_hash", 64).primary_key())
                    .col(integer("grant_id").not_null())
                    .col(integer("version").not_null())
                    .col(integer("source_pat_id").not_null())
                    .col(integer("user_token_version").not_null())
                    .col(date("expires_at").not_null())
                    .foreign_key(&mut cascade(SESSIONS, "grant_id", GRANTS))
                    .foreign_key(&mut cascade(SESSIONS, "source_pat_id", "access_tokens"))
                    .to_owned(),
            )
            .await?;
        manager
            .create_table(
                Table::create()
                    .table(Alias::new(EVENTS))
                    .if_not_exists()
                    .col(id())
                    .col(integer("grant_id").not_null())
                    .col(integer("actor_id").not_null())
                    .col(string("action", 24).not_null())
                    .col(string("approval_reference", 36))
                    .col(text("previous_bounds"))
                    .col(text("new_bounds"))
                    .col(string("ip_address", 45))
                    .col(date("created_at").not_null())
                    .foreign_key(&mut cascade(EVENTS, "grant_id", GRANTS))
                    .to_owned(),
            )
            .await?;
        let unique_identity = "idx_org_grants_identity";
        if !manager.has_index(GRANTS, unique_identity).await? {
            manager
                .create_index(
                    Index::create()
                        .name(unique_identity)
                        .table(Alias::new(GRANTS))
                        .col(Alias::new("org_id"))
                        .col(Alias::new("user_id"))
                        .col(Alias::new("client_id"))
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        for (table, index) in [
            (REQUESTS, "idx_org_grant_requests_grant"),
            (SESSIONS, "idx_org_grant_sessions_grant"),
            (EVENTS, "idx_org_grant_events_grant"),
        ] {
            if !manager.has_index(table, index).await? {
                manager
                    .create_index(
                        Index::create()
                            .name(index)
                            .table(Alias::new(table))
                            .col(Alias::new("grant_id"))
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "organization grant history requires backup recovery".into(),
        ))
    }
}
