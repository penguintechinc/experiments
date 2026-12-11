//! SeaORM entity model for the `tenants` table.

use sea_orm::entity::prelude::*;

/// Persisted tenant boundary row (`id` internal PK, `public_id` UUID external ref).
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "tenants")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub slug: String,
    pub status: i16,
    pub created_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `tenants`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
