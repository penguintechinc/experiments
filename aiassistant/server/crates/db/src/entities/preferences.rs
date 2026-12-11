//! SeaORM entity model for the `preferences` table.

use sea_orm::entity::prelude::*;

/// Persisted preference memory row with `pgvector` embedding and lineage links.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "preferences")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub scope_code: i16,
    pub domain_code: i16,
    pub status_code: i16,
    pub key: String,
    pub title: String,
    pub content: String,
    pub embedding: Option<PgVector>,
    pub recall_count: i32,
    pub session_count: i32,
    pub graduated_package_id: Option<i64>,
    pub superseded_by_id: Option<i64>,
    pub content_hash: String,
    pub metadata: Json,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `preferences`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
