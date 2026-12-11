//! SeaORM entity model for the `teams` table.

use sea_orm::entity::prelude::*;

/// Persisted team / organizational unit row scoped to a single tenant.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "teams")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub name: String,
    pub status: i16,
    pub created_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `teams`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
