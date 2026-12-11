//! SeaORM entity model for the `users` table (sole PII table).

use sea_orm::entity::prelude::*;

/// Persisted user identity row; the sole table permitted to store raw PII.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub external_sub: String,
    pub email: Option<String>,
    pub display_name: String,
    pub created_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `users`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
