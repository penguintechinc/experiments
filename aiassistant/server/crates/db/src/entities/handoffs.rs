//! SeaORM entity model for the `handoffs` table.

use sea_orm::entity::prelude::*;

/// Cross-session or cross-pane context handoff package persisted in PostgreSQL.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "handoffs")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub scope_code: i16,
    pub workspace_path: String,
    pub from_session_id: String,
    pub to_session_id: String,
    pub from_pane_id: String,
    pub to_pane_id: String,
    pub from_harness: i16,
    pub to_harness: i16,
    pub status_code: i16,
    pub title: String,
    pub summary: String,
    pub open_files: Vec<String>,
    pub next_steps: Vec<String>,
    pub blocker_notes: Vec<String>,
    pub task_ids: Vec<String>,
    pub memory_ids: Vec<String>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub expires_at: Option<TimeDateTimeWithTimeZone>,
}

/// SeaORM entity relations for `handoffs`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
