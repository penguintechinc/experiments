//! SeaORM entity model for the `boards` table.

use sea_orm::entity::prelude::*;

/// Persisted Kanban board optionally linked to a repository and GitHub Project v2.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "boards")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub public_id: Uuid,
    pub tenant_id: i64,
    pub workspace_path: String,
    pub name: String,
    pub repo: Option<String>,
    pub gh_org: Option<String>,
    pub gh_project_number: Option<i64>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// SeaORM entity relations for `boards`.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
