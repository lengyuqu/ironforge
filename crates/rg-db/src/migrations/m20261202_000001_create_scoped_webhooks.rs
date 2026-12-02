use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Hooks {
    #[sea_orm(iden = "scoped_webhooks")]
    Table,
    Id,
    Scope,
    OrganizationId,
    Url,
    ContentType,
    Secret,
    Active,
    Events,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Deliveries {
    #[sea_orm(iden = "scoped_webhook_deliveries")]
    Table,
    Id,
    WebhookId,
    SourceRepoId,
    SourceRepository,
    Event,
    DeliveryId,
    ResponseStatus,
    RequestPayload,
    ResponseBody,
    DurationMs,
    CreatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("scoped_webhooks").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Hooks::Table)
                        .col(
                            ColumnDef::new(Hooks::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(ColumnDef::new(Hooks::Scope).string_len(24).not_null())
                        .col(ColumnDef::new(Hooks::OrganizationId).big_integer().null())
                        .col(ColumnDef::new(Hooks::Url).text().not_null())
                        .col(ColumnDef::new(Hooks::ContentType).string().not_null())
                        .col(ColumnDef::new(Hooks::Secret).text().null())
                        .col(ColumnDef::new(Hooks::Active).boolean().not_null())
                        .col(ColumnDef::new(Hooks::Events).text().not_null())
                        .col(
                            ColumnDef::new(Hooks::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Hooks::UpdatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Hooks::Table, Hooks::OrganizationId)
                                .to(Alias::new("organizations"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("scoped_webhooks", "idx_scoped_webhooks_scope")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_scoped_webhooks_scope")
                        .table(Hooks::Table)
                        .col(Hooks::Scope)
                        .col(Hooks::OrganizationId)
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_table("scoped_webhook_deliveries").await? {
            manager
                .create_table(
                    Table::create()
                        .table(Deliveries::Table)
                        .col(
                            ColumnDef::new(Deliveries::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(Deliveries::WebhookId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Deliveries::SourceRepoId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(Deliveries::SourceRepository)
                                .string()
                                .not_null(),
                        )
                        .col(ColumnDef::new(Deliveries::Event).string().not_null())
                        .col(
                            ColumnDef::new(Deliveries::DeliveryId)
                                .string_len(36)
                                .not_null(),
                        )
                        .col(ColumnDef::new(Deliveries::ResponseStatus).integer().null())
                        .col(ColumnDef::new(Deliveries::RequestPayload).text().null())
                        .col(ColumnDef::new(Deliveries::ResponseBody).text().null())
                        .col(ColumnDef::new(Deliveries::DurationMs).big_integer().null())
                        .col(
                            ColumnDef::new(Deliveries::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(Deliveries::Table, Deliveries::WebhookId)
                                .to(Hooks::Table, Hooks::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("scoped_webhook_deliveries", "idx_scoped_deliveries_hook")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_scoped_deliveries_hook")
                        .table(Deliveries::Table)
                        .col(Deliveries::WebhookId)
                        .col(Deliveries::Id)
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
                    .table(Deliveries::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(Hooks::Table).if_exists().to_owned())
            .await
    }
}
