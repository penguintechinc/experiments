//! SeaORM entity model for the `rule_proposals` table.

use sea_orm::entity::prelude::*;

/// Distilled candidate architectural rule awaiting maintainer review.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "rule_proposals")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub team_id: Option<i64>,
    pub owner_user_id: Option<i64>,
    pub scope_code: i16,
    pub workspace_path: String,
    pub title: String,
    pub rationale: String,
    pub proposed_rule_code: String,
    pub proposed_pattern_glob: String,
    pub proposed_match_expression: String,
    pub lesson_kind: i16,
    pub severity_code: i16,
    pub proposal_status: i16,
    pub source_memory_ids: Vec<String>,
    pub confidence: f32,
    pub created_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `rule_proposals`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
