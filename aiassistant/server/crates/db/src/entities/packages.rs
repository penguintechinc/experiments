//! SeaORM entity model for the `packages` table.

use sea_orm::entity::prelude::*;

/// Distilled `SKILL.md` instruction package persisted for workspace distribution.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "packages")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub workspace_path: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub instructions_markdown: String,
    pub scope_code: i16,
    pub domain_code: i16,
    pub package_status: i16,
    pub trigger_globs: Vec<String>,
    pub source_memory_ids: Vec<String>,
    pub rule_ids: Vec<String>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `packages`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
