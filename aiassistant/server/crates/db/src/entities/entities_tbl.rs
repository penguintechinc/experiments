//! SeaORM entity model for the `entities` knowledge-graph table.

use sea_orm::entity::prelude::*;

/// Persisted knowledge-graph node scoped by tenant, team/user, and visibility scope.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "entities")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub scope_code: i16,
    pub kind: String,
    pub name: String,
    pub summary: String,
    pub embedding: Option<PgVector>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `entities`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
