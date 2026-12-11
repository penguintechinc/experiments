//! SeaORM entity model for the `task_notes` table.

use sea_orm::entity::prelude::*;

/// Persisted note attached to a Kanban task (`handoff`, `decision`, `context`, etc.).
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "task_notes")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub task_id: i64,
    pub author: String,
    pub kind_code: i16,
    pub content: String,
    pub created_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `task_notes`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
