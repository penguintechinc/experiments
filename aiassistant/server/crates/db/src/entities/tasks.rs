//! SeaORM entity model for the `tasks` table.

use sea_orm::entity::prelude::*;

/// Persisted Kanban task row belonging to a board within a tenant.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "tasks")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub board_id: i64,
    pub title: String,
    pub description: String,
    pub plan: String,
    pub status_code: i16,
    pub priority_code: i16,
    pub domain_code: i16,
    pub assigned_to: String,
    pub branch: Option<String>,
    pub touched_paths: Vec<String>,
    pub gh_item_id: Option<String>,
    pub gh_issue_number: Option<i64>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `tasks`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
