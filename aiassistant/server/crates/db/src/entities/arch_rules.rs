//! SeaORM entity model for the `arch_rules` table.

use sea_orm::entity::prelude::*;

/// Architectural or security guardrail rule evaluated against workspace files.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "arch_rules")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub workspace_id: String,
    pub scope_code: i16,
    pub domain_code: i16,
    pub severity_code: i16,
    pub status_code: i16,
    pub code: String,
    pub title: String,
    pub description: String,
    pub pattern_glob: String,
    pub match_expression: String,
    pub blocking: bool,
    pub tags: Vec<String>,
    pub embedding: Option<PgVector>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `arch_rules`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
