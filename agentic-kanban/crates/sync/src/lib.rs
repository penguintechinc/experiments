//! Bidirectional GitHub Projects v2 synchronization for `agentic-kanban`.

use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

use agentic_kanban_db::{Database, GithubTaskUpsert, TaskFilter, TaskStatus};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, info};

/// Summary of a bidirectional sync run against GitHub Projects v2.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    pub pulled: usize,
    pub pushed: usize,
    pub updated: usize,
}

/// Abstraction over GitHub's GraphQL API so sync logic can be tested without network calls.
pub trait GraphQlClient {
    /// Executes a GraphQL query or mutation with JSON variables and returns the parsed JSON response.
    fn query(&self, query: &str, variables: Value) -> Result<Value>;
}

/// Production [`GraphQlClient`] that shells out to `gh api graphql`.
#[derive(Debug, Default, Clone, Copy)]
pub struct GhCliClient;

impl GraphQlClient for GhCliClient {
    fn query(&self, query: &str, variables: Value) -> Result<Value> {
        let payload = json!({
            "query": query,
            "variables": variables,
        });

        let mut child = Command::new("gh")
            .args(["api", "graphql", "--input", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to spawn `gh api graphql`; ensure GitHub CLI (`gh`) is installed and authenticated")?;

        if let Some(mut stdin) = child.stdin.take() {
            serde_json::to_writer(&mut stdin, &payload)
                .context("failed to write GraphQL payload to `gh` stdin")?;
            stdin.flush().ok();
        }

        let output = child
            .wait_with_output()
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

/// Maps a GitHub Projects v2 Status option name to a local [`TaskStatus`].
pub fn gh_status_to_task_status(name: &str) -> TaskStatus {
    match name.trim().to_ascii_lowercase().as_str() {
        "backlog" => TaskStatus::Backlog,
        "todo" | "to do" | "ready" => TaskStatus::Todo,
        "in progress" | "in_progress" | "doing" => TaskStatus::InProgress,
        "in review" | "review" | "in_review" => TaskStatus::Review,
        "done" | "completed" | "closed" => TaskStatus::Done,
        _ => TaskStatus::Todo,
    }
}

/// Returns candidate GitHub Projects v2 Status option names for a [`TaskStatus`].
fn task_status_to_gh_candidates(status: TaskStatus) -> &'static [&'static str] {
    match status {
        TaskStatus::Backlog => &["backlog"],
        TaskStatus::Todo => &["todo", "to do", "ready"],
        TaskStatus::InProgress => &["in progress", "in_progress", "doing"],
        TaskStatus::Review => &["in review", "review", "in_review"],
        TaskStatus::Done => &["done", "completed", "closed"],
    }
}

struct StatusField {
    field_id: String,
    options_by_lower_name: HashMap<String, String>,
}

impl StatusField {
    fn option_id_for(&self, status: TaskStatus) -> Option<&str> {
        for candidate in task_status_to_gh_candidates(status) {
            if let Some(id) = self.options_by_lower_name.get(*candidate) {
                return Some(id.as_str());
            }
        }
        None
    }
}

/// Ensures a board is linked to an organization-level GitHub Project v2, discovering an existing
/// project by title or creating one if none exists, and persists `(gh_org, gh_project_number)`.
pub fn ensure_org_project(
    db: &Database,
    board_id: &str,
    client: &dyn GraphQlClient,
) -> Result<(String, i64)> {
    let board = db
        .get_board(board_id)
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
                board.id
            ),
        },
    };

    debug!(
        board_id,
        org = %org,
        target_title = %target_title,
        "discovering org-level GitHub Project v2"
    );
    let list_resp = client.query(LIST_ORG_PROJECTS_QUERY, json!({ "org": org }))?;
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
                db.set_board_github_project(board_id, &org, number)?;
                info!(
                    board_id,
                    org = %org,
                    project_number = number,
                    title = %title,
                    "linked board to existing org GitHub Project v2"
                );
                return Ok((org, number));
            }
        }
    }

    let create_resp = client.query(
        CREATE_ORG_PROJECT_MUTATION,
        json!({
            "ownerId": owner_id,
            "title": target_title,
        }),
    )?;

    let number = create_resp
        .pointer("/data/createProjectV2/projectV2/number")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            anyhow!(
                "missing createProjectV2.projectV2.number in GitHub response for '{org}/{target_title}'"
            )
        })?;

    db.set_board_github_project(board_id, &org, number)?;
    info!(
        board_id,
        org = %org,
        project_number = number,
        title = %target_title,
        "created and linked new org GitHub Project v2"
    );
    Ok((org, number))
}

/// Synchronizes a local board bidirectionally with its linked GitHub Projects v2 board.
pub fn sync_board(db: &Database, board_id: &str, client: &dyn GraphQlClient) -> Result<SyncReport> {
    let (gh_org, gh_project_number) = ensure_org_project(db, board_id, client)?;

    debug!(
        board_id,
        gh_org = %gh_org,
        gh_project_number,
        "fetching GitHub Project v2 state"
    );
    let resp = client.query(
        FETCH_PROJECT_QUERY,
        json!({
            "org": gh_org,
            "number": gh_project_number,
        }),
    )?;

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
    let mut remote_statuses: HashMap<String, TaskStatus> = HashMap::new();

    // 1. Pull remote items into SQLite.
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
            let status = gh_status_to_task_status(status_name);

            db.upsert_from_github(GithubTaskUpsert {
                board_id: board_id.to_string(),
                gh_item_id: item_id.to_string(),
                gh_issue_number: issue_number,
                title: title.to_string(),
                description: body,
                status,
                priority: None,
                assigned_to: None,
            })?;

            remote_statuses.insert(item_id.to_string(), status);
            report.pulled += 1;
        }
    }

    // 2. Push local tasks without gh_item_id, and sync status for tasks with gh_item_id.
    let local_tasks = db.list_tasks(TaskFilter {
        board_id: Some(board_id.to_string()),
        ..Default::default()
    })?;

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

                let create_resp = client.query(
                    ADD_DRAFT_ISSUE_MUTATION,
                    json!({
                        "projectId": project_id,
                        "title": task.title,
                        "body": body,
                    }),
                )?;

                let new_item_id = create_resp
                    .pointer("/data/addProjectV2DraftIssue/projectItem/id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        anyhow!(
                            "missing projectItem.id in addProjectV2DraftIssue response for task '{}'",
                            task.id
                        )
                    })?
                    .to_string();

                db.mark_synced(&task.id, &new_item_id, None)?;
                report.pushed += 1;

                if let Some(ref sf) = status_field
                    && let Some(option_id) = sf.option_id_for(task.status)
                {
                    client.query(
                        UPDATE_ITEM_STATUS_MUTATION,
                        json!({
                            "projectId": project_id,
                            "itemId": new_item_id,
                            "fieldId": sf.field_id,
                            "optionId": option_id,
                        }),
                    )?;
                }
            }
            Some(item_id) => {
                let needs_status_update = remote_statuses
                    .get(item_id)
                    .is_none_or(|remote| *remote != task.status);

                if needs_status_update
                    && let Some(ref sf) = status_field
                    && let Some(option_id) = sf.option_id_for(task.status)
                {
                    client.query(
                        UPDATE_ITEM_STATUS_MUTATION,
                        json!({
                            "projectId": project_id,
                            "itemId": item_id,
                            "fieldId": sf.field_id,
                            "optionId": option_id,
                        }),
                    )?;
                    report.updated += 1;
                }
            }
        }
    }

    info!(
        board_id,
        pulled = report.pulled,
        pushed = report.pushed,
        updated = report.updated,
        "GitHub Projects v2 sync complete"
    );
    Ok(report)
}

/// Result of a batch sync across all GitHub-linked boards.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BatchSyncReport {
    pub synced: Vec<BoardSyncOutcome>,
    pub skipped: usize,
    pub failed: Vec<BoardSyncError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardSyncOutcome {
    pub board_id: String,
    pub board_name: String,
    pub report: SyncReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardSyncError {
    pub board_id: String,
    pub board_name: String,
    pub error: String,
}

/// Batch-syncs all boards that have `gh_org` or `repo` configured (auto-discovering or creating
/// an org-level GitHub Project v2 when `gh_project_number` is `None`).
/// Unlinked boards are skipped; per-board errors are recorded without aborting the batch.
pub fn sync_all_boards(db: &Database, client: &dyn GraphQlClient) -> Result<BatchSyncReport> {
    let boards = db
        .list_boards()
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
        match sync_board(db, &board.id, client) {
            Ok(report) => batch.synced.push(BoardSyncOutcome {
                board_id: board.id,
                board_name: board.name,
                report,
            }),
            Err(err) => {
                tracing::warn!(board_id = %board.id, error = %err, "batch sync failed for board");
                batch.failed.push(BoardSyncError {
                    board_id: board.id,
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
    use std::cell::RefCell;

    use agentic_kanban_db::{CreateBoard, CreateTask};

    use super::*;

    struct MockClient {
        responses: RefCell<Vec<Value>>,
        calls: RefCell<Vec<(String, Value)>>,
    }

    impl MockClient {
        fn new(responses: Vec<Value>) -> Self {
            Self {
                responses: RefCell::new(responses),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.borrow().clone()
        }
    }

    impl GraphQlClient for MockClient {
        fn query(&self, query: &str, variables: Value) -> Result<Value> {
            self.calls.borrow_mut().push((query.to_string(), variables));
            let mut queue = self.responses.borrow_mut();
            if queue.is_empty() {
                bail!("unexpected GraphQL call: no mock responses remaining");
            }
            Ok(queue.remove(0))
        }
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
                                        { "id": "OPT_review", "name": "In Review" },
                                        { "id": "OPT_done", "name": "Done" }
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
        assert_eq!(gh_status_to_task_status("Backlog"), TaskStatus::Backlog);
        assert_eq!(gh_status_to_task_status("Todo"), TaskStatus::Todo);
        assert_eq!(
            gh_status_to_task_status("In Progress"),
            TaskStatus::InProgress
        );
        assert_eq!(gh_status_to_task_status("In Review"), TaskStatus::Review);
        assert_eq!(gh_status_to_task_status("Review"), TaskStatus::Review);
        assert_eq!(gh_status_to_task_status("Done"), TaskStatus::Done);
        assert_eq!(gh_status_to_task_status("Unknown"), TaskStatus::Todo);
    }

    #[test]
    fn unlinked_board_returns_clear_error() {
        let db = Database::open_in_memory().unwrap();
        let board = db
            .create_board(CreateBoard {
                name: "Local Only".into(),
                repo: None,
                gh_project_number: None,
                gh_org: None,
            })
            .unwrap();
        let client = MockClient::new(vec![]);
        let err = sync_board(&db, &board.id, &client).unwrap_err();
        assert!(err.to_string().contains("not linked to a GitHub Project"));
    }

    #[test]
    fn pull_push_update_and_idempotency() {
        let db = Database::open_in_memory().unwrap();
        let board = db
            .create_board(CreateBoard {
                name: "Agentic Kanban".into(),
                repo: Some("penguintechinc/agentic-kanban".into()),
                gh_project_number: Some(7),
                gh_org: Some("penguintechinc".into()),
            })
            .unwrap();

        // Local unsynced task (will be pushed)
        let local = db
            .create_task(CreateTask {
                board_id: board.id.clone(),
                title: "Build MCP crate".into(),
                description: Some("Stdio JSON-RPC server".into()),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            })
            .unwrap();

        // Local already-synced task whose item wasn't in the remote pull (will trigger status update)
        let synced_elsewhere = db
            .create_task(CreateTask {
                board_id: board.id.clone(),
                title: "Older synced task".into(),
                status: Some(TaskStatus::Review),
                gh_item_id: Some("PVTI_old".into()),
                ..Default::default()
            })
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
            sample_project_response(remote_items.clone()),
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

        let report = sync_board(&db, &board.id, &client).unwrap();
        assert_eq!(
            report,
            SyncReport {
                pulled: 2,
                pushed: 1,
                updated: 1,
            }
        );

        // Verify local task was marked synced
        let reloaded_local = db.get_task(&local.id).unwrap();
        assert_eq!(reloaded_local.gh_item_id.as_deref(), Some("PVTI_new1"));

        // Verify pulled items exist with mapped statuses
        let tasks = db
            .list_tasks(TaskFilter {
                board_id: Some(board.id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tasks.len(), 4);
        let remote_issue = tasks
            .iter()
            .find(|t| t.gh_item_id.as_deref() == Some("PVTI_issue2"))
            .unwrap();
        assert_eq!(remote_issue.status, TaskStatus::Done);
        assert_eq!(remote_issue.gh_issue_number, Some(12));

        // Verify status update mutation used the right option ID for Review
        let calls = client.calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3].1["itemId"], "PVTI_old");
        assert_eq!(calls[3].1["optionId"], "OPT_review");

        // Second sync with all 4 items now present remotely -> idempotent (0 pushed, 0 updated)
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
                "content": { "__typename": "DraftIssue", "title": "Build MCP crate", "body": "Stdio JSON-RPC server" }
            },
            {
                "id": "PVTI_old",
                "fieldValueByName": { "name": "In Review" },
                "content": { "__typename": "DraftIssue", "title": synced_elsewhere.title, "body": "" }
            }
        ]);
        let client2 = MockClient::new(vec![sample_project_response(all_remote)]);
        let report2 = sync_board(&db, &board.id, &client2).unwrap();
        assert_eq!(
            report2,
            SyncReport {
                pulled: 4,
                pushed: 0,
                updated: 0,
            }
        );
        assert_eq!(
            db.list_tasks(TaskFilter {
                board_id: Some(board.id.clone()),
                ..Default::default()
            })
            .unwrap()
            .len(),
            4
        );
    }

    #[test]
    fn ensure_org_project_finds_existing_project_by_repo_name() {
        let db = Database::open_in_memory().unwrap();
        let board = db
            .create_board(CreateBoard {
                name: "Kanban Board".into(),
                repo: Some("penguintechinc/agentic-kanban".into()),
                gh_project_number: None,
                gh_org: None,
            })
            .unwrap();

        let client = MockClient::new(vec![json!({
            "data": {
                "organization": {
                    "id": "O_org1",
                    "projectsV2": {
                        "nodes": [
                            { "id": "PVT_other", "number": 3, "title": "other-repo" },
                            { "id": "PVT_match", "number": 42, "title": "Agentic-Kanban" }
                        ]
                    }
                }
            }
        })]);

        let (org, number) = ensure_org_project(&db, &board.id, &client).unwrap();
        assert_eq!(org, "penguintechinc");
        assert_eq!(number, 42);
        assert_eq!(client.calls().len(), 1);
        assert_eq!(client.calls()[0].1["org"], "penguintechinc");

        let reloaded = db.get_board(&board.id).unwrap();
        assert_eq!(reloaded.gh_org.as_deref(), Some("penguintechinc"));
        assert_eq!(reloaded.gh_project_number, Some(42));
    }

    #[test]
    fn ensure_org_project_creates_project_when_missing() {
        let db = Database::open_in_memory().unwrap();
        let board = db
            .create_board(CreateBoard {
                name: "New Service".into(),
                repo: Some("penguintechinc/new-service".into()),
                gh_project_number: None,
                gh_org: None,
            })
            .unwrap();

        let client = MockClient::new(vec![
            json!({
                "data": {
                    "organization": {
                        "id": "O_org1",
                        "projectsV2": {
                            "nodes": [
                                { "id": "PVT_other", "number": 3, "title": "other-repo" }
                            ]
                        }
                    }
                }
            }),
            json!({
                "data": {
                    "createProjectV2": {
                        "projectV2": {
                            "id": "PVT_new99",
                            "number": 99,
                            "title": "new-service"
                        }
                    }
                }
            }),
        ]);

        let (org, number) = ensure_org_project(&db, &board.id, &client).unwrap();
        assert_eq!(org, "penguintechinc");
        assert_eq!(number, 99);

        let calls = client.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].1["ownerId"], "O_org1");
        assert_eq!(calls[1].1["title"], "new-service");

        let reloaded = db.get_board(&board.id).unwrap();
        assert_eq!(reloaded.gh_org.as_deref(), Some("penguintechinc"));
        assert_eq!(reloaded.gh_project_number, Some(99));
    }
}
