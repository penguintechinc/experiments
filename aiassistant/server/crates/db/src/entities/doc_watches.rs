//! SeaORM entity model for the `doc_watches` table.

use sea_orm::entity::prelude::*;

/// Documentation staleness watch binding code glob patterns to a target doc path.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "doc_watches")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub workspace_path: String,
    pub title: String,
    pub doc_path: String,
    pub watched_code_globs: Vec<String>,
    pub expected_section: String,
    pub severity_code: i16,
    pub status_code: i16,
    pub dirty_touches: i32,
    pub last_doc_hash: String,
    pub last_code_hash: String,
    pub last_verified_at: Option<TimeDateTimeWithTimeZone>,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `doc_watches`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
