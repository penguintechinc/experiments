//! Upgrades all 5 `pgvector` HNSW indexes from fp32 `vector(768)` to fp16
//! `halfvec(768)` expression indexes, cutting HNSW index RAM and disk usage by
//! ~50% while preserving full fp32 vectors in table storage.

use sea_orm::DbBackend;
use sea_orm_migration::prelude::*;

/// Migration upgrading HNSW vector indexes to `halfvec(768)` (`halfvec_cosine_ops`).
#[derive(DeriveMigrationName)]
pub struct Migration;

const UP_POSTGRES: &[&str] = &[
    "DROP INDEX IF EXISTS idx_preferences_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_preferences_embedding_hnsw
        ON preferences USING hnsw ((embedding::halfvec(768)) halfvec_cosine_ops);",
    "DROP INDEX IF EXISTS idx_facts_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_facts_embedding_hnsw
        ON facts USING hnsw ((embedding::halfvec(768)) halfvec_cosine_ops);",
    "DROP INDEX IF EXISTS idx_entities_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_entities_embedding_hnsw
        ON entities USING hnsw ((embedding::halfvec(768)) halfvec_cosine_ops);",
    "DROP INDEX IF EXISTS idx_team_lessons_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_team_lessons_embedding_hnsw
        ON team_lessons USING hnsw ((embedding::halfvec(768)) halfvec_cosine_ops);",
    "DROP INDEX IF EXISTS idx_arch_rules_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_arch_rules_embedding_hnsw
        ON arch_rules USING hnsw ((embedding::halfvec(768)) halfvec_cosine_ops);",
];

const DOWN_POSTGRES: &[&str] = &[
    "DROP INDEX IF EXISTS idx_preferences_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_preferences_embedding_hnsw
        ON preferences USING hnsw (embedding vector_cosine_ops);",
    "DROP INDEX IF EXISTS idx_facts_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_facts_embedding_hnsw
        ON facts USING hnsw (embedding vector_cosine_ops);",
    "DROP INDEX IF EXISTS idx_entities_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_entities_embedding_hnsw
        ON entities USING hnsw (embedding vector_cosine_ops);",
    "DROP INDEX IF EXISTS idx_team_lessons_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_team_lessons_embedding_hnsw
        ON team_lessons USING hnsw (embedding vector_cosine_ops);",
    "DROP INDEX IF EXISTS idx_arch_rules_embedding_hnsw;",
    "CREATE INDEX IF NOT EXISTS idx_arch_rules_embedding_hnsw
        ON arch_rules USING hnsw (embedding vector_cosine_ops);",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() != DbBackend::Postgres {
            return Ok(());
        }
        let db = manager.get_connection();
        for stmt in UP_POSTGRES {
            db.execute_unprepared(stmt).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() != DbBackend::Postgres {
            return Ok(());
        }
        let db = manager.get_connection();
        for stmt in DOWN_POSTGRES {
            db.execute_unprepared(stmt).await?;
        }
        Ok(())
    }
}
