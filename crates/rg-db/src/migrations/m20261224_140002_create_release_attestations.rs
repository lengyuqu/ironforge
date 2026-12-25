//! Detached publisher signatures over release manifests.
//!
//! A row stores the public key, signature and the exact signed manifest
//! snapshot. Rows stay after an asset or release change so old proofs remain
//! auditable, but they no longer match the current manifest (`current=false`,
//! computed on read). No private key is ever accepted or stored.
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261224_140002_create_release_attestations"
    }
}

#[derive(Debug, Iden)]
enum ReleaseAttestations {
    Table,
    Id,
    RepoId,
    ReleaseId,
    ManifestSha256,
    ManifestJson,
    Algorithm,
    PublicKey,
    Signature,
    SubmittedBy,
    CreatedAt,
}

const TABLE: &str = "release_attestations";
const KEY_INDEX: &str = "uq_release_attestations_key";
const RELEASE_INDEX: &str = "idx_release_attestations_release";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table(TABLE).await? {
            // A release with many assets can exceed the MySQL TEXT limit.
            let mut manifest = ColumnDef::new(ReleaseAttestations::ManifestJson);
            if manager.get_database_backend() == sea_orm_migration::sea_orm::DbBackend::MySql {
                manifest.custom(Alias::new("LONGTEXT"));
            } else {
                manifest.text();
            }
            manager
                .create_table(
                    Table::create()
                        .table(ReleaseAttestations::Table)
                        .if_not_exists()
                        .col(
                            ColumnDef::new(ReleaseAttestations::Id)
                                .big_integer()
                                .not_null()
                                .auto_increment()
                                .primary_key(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::RepoId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::ReleaseId)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::ManifestSha256)
                                .string_len(64)
                                .not_null(),
                        )
                        .col(manifest.not_null())
                        .col(
                            ColumnDef::new(ReleaseAttestations::Algorithm)
                                .string_len(32)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::PublicKey)
                                .string_len(128)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::Signature)
                                .string_len(256)
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::SubmittedBy)
                                .big_integer()
                                .not_null(),
                        )
                        .col(
                            ColumnDef::new(ReleaseAttestations::CreatedAt)
                                .timestamp_with_time_zone()
                                .not_null(),
                        )
                        // Repository and author deletion bypass the HTTP handler.
                        .foreign_key(
                            ForeignKey::create()
                                .from(ReleaseAttestations::Table, ReleaseAttestations::ReleaseId)
                                .to(Alias::new("releases"), Alias::new("id"))
                                .on_delete(ForeignKeyAction::Cascade),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_index(TABLE, KEY_INDEX).await? {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name(KEY_INDEX)
                        .table(ReleaseAttestations::Table)
                        .col(ReleaseAttestations::ReleaseId)
                        .col(ReleaseAttestations::ManifestSha256)
                        .col(ReleaseAttestations::PublicKey)
                        .unique()
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_index(TABLE, RELEASE_INDEX).await? {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name(RELEASE_INDEX)
                        .table(ReleaseAttestations::Table)
                        .col(ReleaseAttestations::ReleaseId)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_table(TABLE).await? {
            manager
                .drop_table(
                    Table::drop()
                        .table(ReleaseAttestations::Table)
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
