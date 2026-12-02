//! Store payloads that do not fit legacy MySQL webhook delivery columns.

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::DbBackend;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Payloads {
    #[sea_orm(iden = "webhook_delivery_payloads")]
    Table,
    DeliveryId,
    RequestPayload,
    ResponseBody,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table("webhook_delivery_payloads").await? {
            return Ok(());
        }
        let large_text = |column| {
            let mut def = ColumnDef::new(column);
            if manager.get_database_backend() == DbBackend::MySql {
                def.custom(Alias::new("LONGTEXT"));
            } else {
                def.text();
            }
            def.null();
            def
        };
        manager
            .create_table(
                Table::create()
                    .table(Payloads::Table)
                    .col(
                        ColumnDef::new(Payloads::DeliveryId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(large_text(Payloads::RequestPayload))
                    .col(large_text(Payloads::ResponseBody))
                    .foreign_key(
                        ForeignKey::create()
                            .from(Payloads::Table, Payloads::DeliveryId)
                            .to(Alias::new("webhook_deliveries"), Alias::new("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Payloads::Table).if_exists().to_owned())
            .await
    }
}
