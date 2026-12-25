//! Record observed ref usage of CI caches. Existing caches remain unknown.
use sea_orm_migration::prelude::*;

pub struct Migration;
impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261225_180001_create_ci_cache_refs"
    }
}
#[derive(DeriveIden)]
enum CiCacheEntryRefs {
    Table,
    Id,
    CacheId,
    RefName,
}
#[derive(DeriveIden)]
enum CiCacheEntries {
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("ci_cache_entry_refs").await? {
            manager
                .create_table(
                    Table::create()
                        .table(CiCacheEntryRefs::Table)
                        .col(
                            ColumnDef::new(CiCacheEntryRefs::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(CiCacheEntryRefs::CacheId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(CiCacheEntryRefs::RefName)
                                .string_len(255)
                                .not_null(),
                        )
                        .foreign_key(
                            ForeignKey::create()
                                .from(CiCacheEntryRefs::Table, CiCacheEntryRefs::CacheId)
                                .to(CiCacheEntries::Table, CiCacheEntries::Id)
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_index("ci_cache_entry_refs", "idx_ci_cache_entry_refs_cache")
            .await?
        {
            manager
                .create_index(
                    Index::create()
                        .name("idx_ci_cache_entry_refs_cache")
                        .table(CiCacheEntryRefs::Table)
                        .col(CiCacheEntryRefs::CacheId)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "cache ref provenance cannot be discarded; restore a backup instead".into(),
        ))
    }
}
