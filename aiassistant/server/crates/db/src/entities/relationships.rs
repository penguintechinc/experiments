//! SeaORM entity model for the `relationships` knowledge-graph edge table.

use sea_orm::entity::prelude::*;

/// Directed weighted edge linking two knowledge-graph entity rows within a scope.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "relationships")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub scope_code: i16,
    pub from_entity_id: i64,
    pub to_entity_id: i64,
    pub relation: String,
    pub weight: f32,
    pub status_code: i16,
    pub created_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `relationships`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
