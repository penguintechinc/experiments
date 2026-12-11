//! Bidirectional GitHub Projects v2 synchronization over async `aa-db` [`ScopedDb`],
//! returning mutated `TaskRecord` UUIDs so callers emit WebSocket/gRPC live events.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::time::{Duration, Instant};

use aa_db::{GithubTaskUpsert, ScopedDb, TaskFilter};
use aa_protocol::enums::TaskStatusCode;
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use metrics::{counter, histogram};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{debug, info};
use uuid::Uuid;

const DEFAULT_GH_TIMEOUT: Duration = Duration::from_secs(30);

/// Summary of a bidirectional GitHub Projects v2 synchronization run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    /// Number of remote GitHub project items processed into local storage.
    pub pulled: usize,
    /// Number of local unsynced tasks pushed as new GitHub project draft issues.
    pub pushed: usize,
    /// Number of remote item statuses updated to match local task status.
    pub updated: usize,
    /// Distinct local task UUIDs created or updated during sync for event broadcast.
    pub mutated_task_ids: Vec<Uuid>,
}

/// Abstraction over GitHub's GraphQL API enabling deterministic mock-based testing.
#[async_trait]
pub trait GraphQlClient: Send + Sync {
    /// Executes a GraphQL query or mutation with JSON variables and returns the parsed JSON body.
    async fn query(&self, query: &str, variables: Value) -> Result<Value>;
}

/// Production [`GraphQlClient`] invoking `gh api graphql --input -` with bounded timeout.
#[derive(Debug, Clone, Copy)]
pub struct GhCliClient {
    timeout: Duration,
}

impl Default for GhCliClient {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_GH_TIMEOUT,
        }
    }
}

impl GhCliClient {
    /// Creates a [`GhCliClient`] enforcing the specified per-command timeout.
    pub const fn new(timeout: Duration) -> Self {
        Self { timeout }
    }
}

#[async_trait]
impl GraphQlClient for GhCliClient {
    async fn query(&self, query: &str, variables: Value) -> Result<Value> {
        let payload = serde_json::to_vec(&json!({
            "query": query,
            "variables": variables,
        }))
        .context("failed to serialize GraphQL payload")?;

        let mut child = Command::new("gh")
            .args(["api", "graphql", "--input", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context(
                "failed to spawn `gh api graphql`; ensure GitHub CLI (`gh`) is installed and authenticated",
            )?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&payload)
                .await
                .context("failed to write GraphQL payload to `gh` stdin")?;
            stdin
                .flush()
                .await
                .context("failed to flush GraphQL payload to `gh` stdin")?;
        }

        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| anyhow!("`gh api graphql` timed out after {:?}", self.timeout))?
            .context("failed waiting for `gh api graphql`")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "`gh api graphql` failed (exit {}): {}",
                output.status,
                stderr.trim()
            );
        }

        let parsed: Value = serde_json::from_slice(&output.stdout)
            .context("failed to parse JSON response from `gh api graphql`")?;

        if let Some(errors) = parsed.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            bail!(
                "GitHub GraphQL returned errors: {}",
                Value::Array(errors.clone())
            );
        }

        Ok(parsed)
    }
}

const LIST_ORG_PROJECTS_QUERY: &str = r#"
query($org: String!) {
  organization(login: $org) {
    id
    projectsV2(first: 100) {
      nodes {
        id
        number
        title
      }
    }
  }
}
"#;

const CREATE_ORG_PROJECT_MUTATION: &str = r#"
mutation($ownerId: ID!, $title: String!) {
  createProjectV2(input: { ownerId: $ownerId, title: $title }) {
    projectV2 {
      id
      number
      title
    }
  }
}
"#;

const FETCH_PROJECT_QUERY: &str = r#"
query($org: String!, $number: Int!) {
  organization(login: $org) {
    projectV2(number: $number) {
      id
      fields(first: 50) {
        nodes {
          ... on ProjectV2SingleSelectField {
            id
            name
            options {
              id
              name
            }
          }
        }
      }
      items(first: 100) {
        nodes {
          id
          fieldValueByName(name: "Status") {
            ... on ProjectV2ItemFieldSingleSelectValue {
              name
            }
          }
          content {
            __typename
            ... on DraftIssue {
              title
              body
            }
            ... on Issue {
              number
              title
              body
            }
          }
        }
      }
    }
  }
}
"#;

const ADD_DRAFT_ISSUE_MUTATION: &str = r#"
mutation($projectId: ID!, $title: String!, $body: String) {
  addProjectV2DraftIssue(input: {projectId: $projectId, title: $title, body: $body}) {
    projectItem {
      id
    }
  }
}
"#;

const UPDATE_ITEM_STATUS_MUTATION: &str = r#"
mutation($projectId: ID!, $itemId: ID!, $fieldId: ID!, $optionId: String!) {
  updateProjectV2ItemFieldValue(
    input: {
      projectId: $projectId
      itemId: $itemId
      fieldId: $fieldId
      value: { singleSelectOptionId: $optionId }
    }
  ) {
    projectV2Item {
      id
    }
  }
}
"#;

/// Maps a GitHub Projects v2 Status option name into a [`TaskStatusCode`].
pub fn gh_status_to_task_status(name: &str) -> TaskStatusCode {
    match name.trim().to_ascii_lowercase().as_str() {
        "backlog" => TaskStatusCode::Backlog,
        "todo" | "to do" | "ready" => TaskStatusCode::Todo,
        "in progress" | "in_progress" | "doing" => TaskStatusCode::InProgress,
        "blocked" | "on hold" => TaskStatusCode::Blocked,
        "in review" | "review" | "in_review" => TaskStatusCode::InReview,
        "done" | "completed" | "closed" => TaskStatusCode::Done,
        "cancelled" | "canceled" | "wontfix" => TaskStatusCode::Cancelled,
        _ => TaskStatusCode::Todo,
    }
}

fn task_status_to_gh_candidates(status: TaskStatusCode) -> &'static [&'static str] {
    match status {
        TaskStatusCode::Backlog => &["backlog"],
        TaskStatusCode::Todo => &["todo", "to do", "ready"],
        TaskStatusCode::InProgress => &["in progress", "in_progress", "doing"],
        TaskStatusCode::Blocked => &["blocked", "on hold", "in progress"],
        TaskStatusCode::InReview => &["in review", "review", "in_review"],
        TaskStatusCode::Done => &["done", "completed", "closed"],
        TaskStatusCode::Cancelled => &["cancelled", "canceled", "closed", "done"],
    }
}

struct StatusField {
    field_id: String,
    options_by_lower_name: HashMap<String, String>,
}

impl StatusField {
    fn option_id_for(&self, status: TaskStatusCode) -> Option<&str> {
        for candidate in task_status_to_gh_candidates(status) {
            if let Some(id) = self.options_by_lower_name.get(*candidate) {
                return Some(id.as_str());
            }
        }
        None
    }
}

/// Ensures a board is linked to an organization-level GitHub Project v2, discovering
/// an existing project by title or creating one if absent, and persists the link.
#[tracing::instrument(name = "aa_sync.ensure_org_project", skip(db, client))]
pub async fn ensure_org_project(
    db: &ScopedDb,
    board_id: Uuid,
    client: &dyn GraphQlClient,
) -> Result<(String, i64)> {
    let board = db
        .get_board(board_id)
        .await
        .with_context(|| format!("failed to load board {board_id}"))?;

    if let (Some(org), Some(num)) = (board.gh_org.as_deref(), board.gh_project_number)
        && !org.trim().is_empty()
    {
        return Ok((org.to_string(), num));
    }

    let explicit_org = board
        .gh_org
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let parsed_repo = board.repo.as_deref().and_then(|r| {
        let (owner, name) = r.split_once('/')?;
        let owner = owner.trim();
        let name = name.trim();
        if owner.is_empty() || name.is_empty() {
            None
        } else {
            Some((owner, name))
        }
    });

    let (org, target_title) = match parsed_repo {
        Some((repo_org, repo_name)) => (
            explicit_org.unwrap_or(repo_org).to_string(),
            repo_name.to_string(),
        ),
        None => match explicit_org {
            Some(org) => (org.to_string(), board.name.trim().to_string()),
            None => bail!(
                "board '{}' ({}) is not linked to a GitHub Project and has no `gh_org` or `repo` (`org/repo`) configured to infer an organization.",
                board.name,
                board.public_id
            ),
        },
    };

    debug!(
        %board_id,
        org = %org,
        target_title = %target_title,
        "discovering org-level GitHub Project v2"
    );
    let list_resp = client
        .query(LIST_ORG_PROJECTS_QUERY, json!({ "org": org }))
        .await?;
    let org_node = list_resp
        .pointer("/data/organization")
        .filter(|v| !v.is_null())
        .ok_or_else(|| anyhow!("GitHub organization '{org}' not found"))?;

    let owner_id = org_node
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing organization.id in GitHub response for '{org}'"))?;

    if let Some(nodes) = org_node
        .pointer("/projectsV2/nodes")
        .and_then(Value::as_array)
    {
        for node in nodes {
            let Some(title) = node.get("title").and_then(Value::as_str) else {
                continue;
            };
            let Some(number) = node.get("number").and_then(Value::as_i64) else {
                continue;
            };
            if title.eq_ignore_ascii_case(&target_title) {
                db.set_board_github_project(board_id, &org, number).await?;
                info!(
                    %board_id,
                    org = %org,
                    project_number = number,
                    title = %title,
                    "linked board to existing org GitHub Project v2"
                );
                return Ok((org, number));
            }
        }
    }

    let create_resp = client
        .query(
            CREATE_ORG_PROJECT_MUTATION,
            json!({
                "ownerId": owner_id,
                "title": target_title,
            }),
        )
        .await?;

    let number = create_resp
        .pointer("/data/createProjectV2/projectV2/number")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            anyhow!(
                "missing createProjectV2.projectV2.number in GitHub response for '{org}/{target_title}'"
            )
        })?;

    db.set_board_github_project(board_id, &org, number).await?;
    info!(
        %board_id,
        org = %org,
        project_number = number,
        title = %target_title,
        "created and linked new org GitHub Project v2"
    );
    Ok((org, number))
}

/// Synchronizes a local Kanban board bidirectionally with its linked GitHub
/// Projects v2 board, returning counts and mutated local task UUIDs.
#[tracing::instrument(name = "aa_sync.sync_board", skip(db, client))]
pub async fn sync_board(
    db: &ScopedDb,
    board_id: Uuid,
    client: &dyn GraphQlClient,
) -> Result<SyncReport> {
    let start = Instant::now();
    let (gh_org, gh_project_number) = ensure_org_project(db, board_id, client).await?;

    debug!(
        %board_id,
        gh_org = %gh_org,
        gh_project_number,
        "fetching GitHub Project v2 state"
    );
    let resp = client
        .query(
            FETCH_PROJECT_QUERY,
            json!({
                "org": gh_org,
                "number": gh_project_number,
            }),
        )
        .await?;

    let project = resp
        .pointer("/data/organization/projectV2")
        .filter(|v| !v.is_null())
        .ok_or_else(|| {
            anyhow!("GitHub Project #{gh_project_number} not found in organization '{gh_org}'")
        })?;

    let project_id = project
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing projectV2.id in GitHub response"))?
        .to_string();

    let status_field = parse_status_field(project);
    let mut report = SyncReport::default();
    let mut mutated_set: HashSet<Uuid> = HashSet::new();
    let mut remote_statuses: HashMap<String, TaskStatusCode> = HashMap::new();

    // 1. Pull remote items into PostgreSQL.
    if let Some(items) = project.pointer("/items/nodes").and_then(Value::as_array) {
        for item in items {
            let Some(item_id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(content) = item.get("content").filter(|v| !v.is_null()) else {
                continue;
            };
            let Some(title) = content.get("title").and_then(Value::as_str) else {
                continue;
            };
            if title.trim().is_empty() {
                continue;
            }
            let body = content
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let issue_number = content.get("number").and_then(Value::as_i64);
            let status_name = item
                .pointer("/fieldValueByName/name")
                .and_then(Value::as_str)
                .unwrap_or("Todo");
            let status_code = gh_status_to_task_status(status_name);

            let outcome = db
                .upsert_task_from_github(GithubTaskUpsert {
                    board_public_id: board_id,
                    gh_item_id: item_id.to_string(),
                    gh_issue_number: issue_number,
                    title: title.to_string(),
                    description: body,
                    status_code,
                    priority_code: None,
                    assigned_to: None,
                })
                .await?;

            if outcome.changed && mutated_set.insert(outcome.task.public_id) {
                report.mutated_task_ids.push(outcome.task.public_id);
            }

            remote_statuses.insert(item_id.to_string(), status_code);
            report.pulled += 1;
        }
    }

    // 2. Push local tasks without gh_item_id, and sync status for tasks with gh_item_id.
    let local_tasks = db
        .list_tasks(TaskFilter {
            board_public_id: Some(board_id),
            ..Default::default()
        })
        .await?;

    for task in local_tasks {
        match task.gh_item_id.as_deref() {
            None => {
                let body = if task.plan.trim().is_empty() {
                    task.description.clone()
                } else if task.description.trim().is_empty() {
                    format!("## Plan\n\n{}", task.plan)
                } else {
                    format!("{}\n\n## Plan\n\n{}", task.description, task.plan)
                };

                let create_resp = client
                    .query(
                        ADD_DRAFT_ISSUE_MUTATION,
                        json!({
                            "projectId": project_id,
                            "title": task.title,
                            "body": body,
                        }),
                    )
                    .await?;

                let new_item_id = create_resp
                    .pointer("/data/addProjectV2DraftIssue/projectItem/id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        anyhow!(
                            "missing projectItem.id in addProjectV2DraftIssue response for task '{}'",
                            task.public_id
                        )
                    })?
                    .to_string();

                let synced = db
                    .mark_task_synced(task.public_id, &new_item_id, None)
                    .await?;
                if mutated_set.insert(synced.public_id) {
                    report.mutated_task_ids.push(synced.public_id);
                }
                report.pushed += 1;

                if let Some(ref sf) = status_field
                    && let Some(option_id) = sf.option_id_for(task.status_code)
                {
                    client
                        .query(
                            UPDATE_ITEM_STATUS_MUTATION,
                            json!({
                                "projectId": project_id,
                                "itemId": new_item_id,
                                "fieldId": sf.field_id,
                                "optionId": option_id,
                            }),
                        )
                        .await?;
                }
            }
            Some(item_id) => {
                let needs_status_update = remote_statuses
                    .get(item_id)
                    .is_none_or(|remote| *remote != task.status_code);

                if needs_status_update
                    && let Some(ref sf) = status_field
                    && let Some(option_id) = sf.option_id_for(task.status_code)
                {
                    client
                        .query(
                            UPDATE_ITEM_STATUS_MUTATION,
                            json!({
                                "projectId": project_id,
                                "itemId": item_id,
                                "fieldId": sf.field_id,
                                "optionId": option_id,
                            }),
                        )
                        .await?;
                    if mutated_set.insert(task.public_id) {
                        report.mutated_task_ids.push(task.public_id);
                    }
                    report.updated += 1;
                }
            }
        }
    }

    histogram!("aa_sync_board_seconds").record(start.elapsed().as_secs_f64());
    counter!("aa_sync_runs_total", "status" => "ok").increment(1);
    info!(
        %board_id,
        pulled = report.pulled,
        pushed = report.pushed,
        updated = report.updated,
        mutated = report.mutated_task_ids.len(),
        "GitHub Projects v2 sync complete"
    );
    Ok(report)
}

/// Aggregated result of a batch sync across all GitHub-linked boards.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchSyncReport {
    /// Per-board sync outcomes for boards that completed cleanly.
    pub synced: Vec<BoardSyncOutcome>,
    /// Count of local boards skipped because neither `gh_org` nor `repo` was set.
    pub skipped: usize,
    /// Per-board failures recorded without aborting remaining boards.
    pub failed: Vec<BoardSyncError>,
}

impl BatchSyncReport {
    /// Collects all unique mutated task UUIDs across every successfully synced board.
    pub fn all_mutated_task_ids(&self) -> Vec<Uuid> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in &self.synced {
            for id in &item.report.mutated_task_ids {
                if seen.insert(*id) {
                    out.push(*id);
                }
            }
        }
        out
    }
}

/// Successful synchronization summary for a single board.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardSyncOutcome {
    /// Board UUID (`boards.public_id`).
    pub board_id: Uuid,
    /// Board display name.
    pub board_name: String,
    /// Sync report including mutated task UUIDs.
    pub report: SyncReport,
}

/// Recorded synchronization error for a single board inside [`BatchSyncReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardSyncError {
    /// Board UUID (`boards.public_id`).
    pub board_id: Uuid,
    /// Board display name.
    pub board_name: String,
    /// Sanitized error message.
    pub error: String,
}

/// Batch-syncs all boards that configure `gh_org` or `repo` (discovering or creating
/// an org-level GitHub Project v2 when `gh_project_number` is unset).
#[tracing::instrument(name = "aa_sync.sync_all_boards", skip(db, client))]
pub async fn sync_all_boards(db: &ScopedDb, client: &dyn GraphQlClient) -> Result<BatchSyncReport> {
    let boards = db
        .list_boards()
        .await
        .context("failed to list boards for batch sync")?;
    let mut batch = BatchSyncReport::default();

    for board in boards {
        let has_gh_org = board
            .gh_org
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_repo = board.repo.as_deref().is_some_and(|s| !s.trim().is_empty());
        if !has_gh_org && !has_repo {
            batch.skipped += 1;
            continue;
        }
        match sync_board(db, board.public_id, client).await {
            Ok(report) => batch.synced.push(BoardSyncOutcome {
                board_id: board.public_id,
                board_name: board.name,
                report,
            }),
            Err(err) => {
                counter!("aa_sync_runs_total", "status" => "error").increment(1);
                tracing::warn!(board_id = %board.public_id, error = %err, "batch sync failed for board");
                batch.failed.push(BoardSyncError {
                    board_id: board.public_id,
                    board_name: board.name,
                    error: err.to_string(),
                });
            }
        }
    }

    Ok(batch)
}

fn parse_status_field(project: &Value) -> Option<StatusField> {
    let nodes = project.pointer("/fields/nodes")?.as_array()?;
    for node in nodes {
        let name = node.get("name").and_then(Value::as_str)?;
        if name.eq_ignore_ascii_case("status") {
            let field_id = node.get("id").and_then(Value::as_str)?.to_string();
            let mut options_by_lower_name = HashMap::new();
            if let Some(options) = node.get("options").and_then(Value::as_array) {
                for opt in options {
                    if let (Some(id), Some(opt_name)) = (
                        opt.get("id").and_then(Value::as_str),
                        opt.get("name").and_then(Value::as_str),
                    ) {
                        options_by_lower_name
                            .insert(opt_name.trim().to_ascii_lowercase(), id.to_string());
                    }
                }
            }
            return Some(StatusField {
                field_id,
                options_by_lower_name,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use aa_db::{CreateBoardInput, CreateTaskInput, DatabaseConnection, DbConfig, connect_pool};
    use aa_migration::Migrator;
    use sea_orm::{ConnectionTrait, DbBackend, Statement, TransactionTrait};
    use sea_orm_migration::MigratorTrait;
    use std::path::PathBuf;
    use tokio::sync::Mutex as AsyncMutex;

    struct MockClient {
        responses: AsyncMutex<Vec<Value>>,
        calls: AsyncMutex<Vec<(String, Value)>>,
    }

    impl MockClient {
        fn new(responses: Vec<Value>) -> Self {
            Self {
                responses: AsyncMutex::new(responses),
                calls: AsyncMutex::new(Vec::new()),
            }
        }

        async fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().await.clone()
        }
    }

    #[async_trait]
    impl GraphQlClient for MockClient {
        async fn query(&self, query: &str, variables: Value) -> Result<Value> {
            self.calls.lock().await.push((query.to_string(), variables));
            let mut queue = self.responses.lock().await;
            if queue.is_empty() {
                bail!("unexpected GraphQL call: no mock responses remaining");
            }
            Ok(queue.remove(0))
        }
    }

    fn load_test_db_urls() -> (String, String) {
        let mut app_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut migrate_url = std::env::var("AA_MIGRATE_DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        if app_url.is_none() || migrate_url.is_none() {
            let env_path = std::env::var_os("AA_DB_ENV_FILE")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".config/agentic-assistant/db.env"))
                })
                .expect("db.env path");
            let contents = std::fs::read_to_string(&env_path).expect("read db.env");
            for line in contents.lines() {
                if let Some((k, v)) = line.trim().split_once('=') {
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    if k.trim() == "DATABASE_URL" && app_url.is_none() {
                        app_url = Some(val);
                    } else if k.trim() == "AA_MIGRATE_DATABASE_URL" && migrate_url.is_none() {
                        migrate_url = Some(val);
                    }
                }
            }
        }

        (
            app_url.expect("DATABASE_URL"),
            migrate_url.expect("AA_MIGRATE_DATABASE_URL"),
        )
    }

    async fn setup_scoped_db() -> (ScopedDb, DatabaseConnection, i64) {
        let (app_url, migrate_url) = load_test_db_urls();
        let mig_db = connect_pool(&DbConfig::new(migrate_url))
            .await
            .expect("connect aa_migrate");

        let tx = mig_db.begin().await.expect("lock tx");
        tx.execute_unprepared("SELECT pg_advisory_xact_lock(8421001)")
            .await
            .expect("lock");
        Migrator::up(&tx, None).await.expect("migrate");
        tx.commit().await.expect("commit");

        let app_db = connect_pool(&DbConfig::new(app_url))
            .await
            .expect("connect aa_app");
        let tenant_uuid = Uuid::new_v4();
        let ctx = ScopedDb::resolve_oidc_scope(
            &app_db,
            tenant_uuid,
            "sync-tester",
            &["eng".to_string()],
            None,
            Some("Sync Tester"),
            true,
        )
        .await
        .expect("resolve scope");
        let tenant_id = ctx.tenant_id;
        (ScopedDb::new(app_db, ctx), mig_db, tenant_id)
    }

    async fn cleanup_tenant(mig_db: &DatabaseConnection, tenant_id: i64) {
        let tx = mig_db.begin().await.expect("cleanup tx");
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('app.tenant_id', $1, true), set_config('app.can_admin_rules', 'true', true)",
            [tenant_id.to_string().into()],
        ))
        .await
        .expect("set scope");
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM tenants WHERE id = $1",
            [tenant_id.into()],
        ))
        .await
        .expect("delete tenant");
        tx.commit().await.expect("commit");
    }

    fn sample_project_response(items: Value) -> Value {
        json!({
            "data": {
                "organization": {
                    "projectV2": {
                        "id": "PVT_proj1",
                        "fields": {
                            "nodes": [
                                {
                                    "id": "PVTSSF_status",
                                    "name": "Status",
                                    "options": [
                                        { "id": "OPT_backlog", "name": "Backlog" },
                                        { "id": "OPT_todo", "name": "Todo" },
                                        { "id": "OPT_inprog", "name": "In Progress" },
                                        { "id": "OPT_blocked", "name": "Blocked" },
                                        { "id": "OPT_review", "name": "In Review" },
                                        { "id": "OPT_done", "name": "Done" },
                                        { "id": "OPT_cancelled", "name": "Cancelled" }
                                    ]
                                }
                            ]
                        },
                        "items": {
                            "nodes": items
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn status_mapping_covers_all_variants() {
        assert_eq!(gh_status_to_task_status("Backlog"), TaskStatusCode::Backlog);
        assert_eq!(gh_status_to_task_status("Todo"), TaskStatusCode::Todo);
        assert_eq!(
            gh_status_to_task_status("In Progress"),
            TaskStatusCode::InProgress
        );
        assert_eq!(gh_status_to_task_status("Blocked"), TaskStatusCode::Blocked);
        assert_eq!(
            gh_status_to_task_status("In Review"),
            TaskStatusCode::InReview
        );
        assert_eq!(gh_status_to_task_status("Review"), TaskStatusCode::InReview);
        assert_eq!(gh_status_to_task_status("Done"), TaskStatusCode::Done);
        assert_eq!(
            gh_status_to_task_status("Cancelled"),
            TaskStatusCode::Cancelled
        );
        assert_eq!(gh_status_to_task_status("Unknown"), TaskStatusCode::Todo);
    }

    #[tokio::test]
    async fn unlinked_board_returns_clear_error() {
        let (db, mig_db, tid) = setup_scoped_db().await;
        let board = db
            .create_board(CreateBoardInput {
                name: "Local Only".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let client = MockClient::new(vec![]);
        let err = sync_board(&db, board.public_id, &client).await.unwrap_err();
        assert!(err.to_string().contains("not linked to a GitHub Project"));
        cleanup_tenant(&mig_db, tid).await;
    }

    #[tokio::test]
    async fn pull_push_update_idempotency_and_mutated_ids() {
        let (db, mig_db, tid) = setup_scoped_db().await;
        let board = db
            .create_board(CreateBoardInput {
                name: "Agentic Assistant".into(),
                repo: Some("penguintechinc/agentic-assistant".into()),
                gh_project_number: Some(7),
                gh_org: Some("penguintechinc".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let local = db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "Build server crates".into(),
                description: Some("Core server workspace crates".into()),
                status_code: Some(TaskStatusCode::InProgress),
                ..Default::default()
            })
            .await
            .unwrap();

        let synced_elsewhere = db
            .create_task(CreateTaskInput {
                board_public_id: board.public_id,
                title: "Older synced task".into(),
                status_code: Some(TaskStatusCode::InReview),
                gh_item_id: Some("PVTI_old".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let remote_items = json!([
            {
                "id": "PVTI_draft1",
                "fieldValueByName": { "name": "Backlog" },
                "content": {
                    "__typename": "DraftIssue",
                    "title": "Remote draft",
                    "body": "Draft body"
                }
            },
            {
                "id": "PVTI_issue2",
                "fieldValueByName": { "name": "Done" },
                "content": {
                    "__typename": "Issue",
                    "number": 12,
                    "title": "Remote issue",
                    "body": "Issue body"
                }
            }
        ]);

        let client = MockClient::new(vec![
            sample_project_response(remote_items),
            json!({
                "data": {
                    "addProjectV2DraftIssue": {
                        "projectItem": { "id": "PVTI_new1" }
                    }
                }
            }),
            json!({
                "data": {
                    "updateProjectV2ItemFieldValue": {
                        "projectV2Item": { "id": "PVTI_new1" }
                    }
                }
            }),
            json!({
                "data": {
                    "updateProjectV2ItemFieldValue": {
                        "projectV2Item": { "id": "PVTI_old" }
                    }
                }
            }),
        ]);

        let report = sync_board(&db, board.public_id, &client).await.unwrap();
        assert_eq!(report.pulled, 2);
        assert_eq!(report.pushed, 1);
        assert_eq!(report.updated, 1);
        assert_eq!(report.mutated_task_ids.len(), 4);
        assert!(report.mutated_task_ids.contains(&local.public_id));
        assert!(
            report
                .mutated_task_ids
                .contains(&synced_elsewhere.public_id)
        );

        let reloaded_local = db.get_task(local.public_id).await.unwrap();
        assert_eq!(reloaded_local.gh_item_id.as_deref(), Some("PVTI_new1"));

        let tasks = db
            .list_tasks(TaskFilter {
                board_public_id: Some(board.public_id),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(tasks.len(), 4);
        let remote_issue = tasks
            .iter()
            .find(|t| t.gh_item_id.as_deref() == Some("PVTI_issue2"))
            .unwrap();
        assert_eq!(remote_issue.status_code, TaskStatusCode::Done);
        assert_eq!(remote_issue.gh_issue_number, Some(12));

        let calls = client.calls().await;
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3].1["itemId"], "PVTI_old");
        assert_eq!(calls[3].1["optionId"], "OPT_review");

        // Second sync with all 4 items matching -> idempotent (0 mutated IDs!).
        let all_remote = json!([
            {
                "id": "PVTI_draft1",
                "fieldValueByName": { "name": "Backlog" },
                "content": { "__typename": "DraftIssue", "title": "Remote draft", "body": "Draft body" }
            },
            {
                "id": "PVTI_issue2",
                "fieldValueByName": { "name": "Done" },
                "content": { "__typename": "Issue", "number": 12, "title": "Remote issue", "body": "Issue body" }
            },
            {
                "id": "PVTI_new1",
                "fieldValueByName": { "name": "In Progress" },
                "content": { "__typename": "DraftIssue", "title": "Build server crates", "body": "Core server workspace crates" }
            },
            {
                "id": "PVTI_old",
                "fieldValueByName": { "name": "In Review" },
                "content": { "__typename": "DraftIssue", "title": synced_elsewhere.title, "body": "" }
            }
        ]);
        let client2 = MockClient::new(vec![sample_project_response(all_remote)]);
        let report2 = sync_board(&db, board.public_id, &client2).await.unwrap();
        assert_eq!(
            report2,
            SyncReport {
                pulled: 4,
                pushed: 0,
                updated: 0,
                mutated_task_ids: Vec::new(),
            }
        );

        cleanup_tenant(&mig_db, tid).await;
    }

    #[tokio::test]
    async fn ensure_org_project_finds_or_creates_and_sync_all_skips_unlinked() {
        let (db, mig_db, tid) = setup_scoped_db().await;
        let _unlinked = db
            .create_board(CreateBoardInput {
                name: "Unlinked".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let board = db
            .create_board(CreateBoardInput {
                name: "Service".into(),
                repo: Some("penguintechinc/agentic-assistant".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let client = MockClient::new(vec![
            json!({
                "data": {
                    "organization": {
                        "id": "O_org1",
                        "projectsV2": {
                            "nodes": [
                                { "id": "PVT_other", "number": 3, "title": "other-repo" },
                                { "id": "PVT_match", "number": 42, "title": "Agentic-Assistant" }
                            ]
                        }
                    }
                }
            }),
            sample_project_response(json!([])),
        ]);

        let batch = sync_all_boards(&db, &client).await.unwrap();
        assert_eq!(batch.skipped, 1);
        assert_eq!(batch.synced.len(), 1);
        assert!(batch.failed.is_empty());

        let reloaded = db.get_board(board.public_id).await.unwrap();
        assert_eq!(reloaded.gh_org.as_deref(), Some("penguintechinc"));
        assert_eq!(reloaded.gh_project_number, Some(42));

        cleanup_tenant(&mig_db, tid).await;
    }
}
