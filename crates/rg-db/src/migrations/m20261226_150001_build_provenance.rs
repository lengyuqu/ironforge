//! Bind observed uploads and signed Release evidence to their parent rows.
use sea_orm_migration::prelude::*;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261226_150001_build_provenance"
    }
}

#[derive(Iden)]
enum CiArtifactObservations {
    Table,
    ArtifactId,
    PipelineId,
    Attempt,
    WorkflowPath,
    RunnerId,
    JobStartedAt,
    TokenId,
    Sha256,
}

#[derive(Iden)]
enum ReleaseAssetProvenances {
    Table,
    AssetId,
    ProofJson,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        use CiArtifactObservations as Observation;
        use ReleaseAssetProvenances as Provenance;
        manager
            .create_table(
                Table::create()
                    .table(Observation::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(Observation::ArtifactId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(Observation::PipelineId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Observation::Attempt)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(Observation::WorkflowPath).text().not_null())
                    .col(ColumnDef::new(Observation::RunnerId).big_integer())
                    .col(
                        ColumnDef::new(Observation::JobStartedAt)
                            .timestamp()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(Observation::TokenId)
                            .string_len(36)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(Observation::Sha256)
                            .string_len(64)
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(Observation::Table, Observation::ArtifactId)
                            .to(Alias::new("artifacts"), Alias::new("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        let mut proof = ColumnDef::new(Provenance::ProofJson);
        if manager.get_database_backend() == sea_orm::DbBackend::MySql {
            proof.custom(Alias::new("LONGTEXT"));
        } else {
            proof.text();
        }
        manager
            .create_table(
                Table::create()
                    .table(Provenance::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(Provenance::AssetId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(proof.not_null())
                    .foreign_key(
                        ForeignKey::create()
                            .from(Provenance::Table, Provenance::AssetId)
                            .to(Alias::new("release_assets"), Alias::new("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "build provenance cannot be discarded safely; restore a backup instead".into(),
        ))
    }
}
