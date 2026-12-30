//! Asynchronous git repository, remote slug, and branch discovery helpers.

use std::path::{Path, PathBuf};

use tokio::process::Command;

/// Discovered repository coordinates for a hook or workspace path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepoInfo {
    /// Canonical or normalized repository root path string (shared across worktrees).
    pub workspace_root: String,
    /// Specific checkout or linked worktree directory path string.
    pub worktree_path: String,
    /// Derived board display name (repo slug leaf or workspace directory name).
    pub board_name: String,
    /// Optional `owner/repo` slug parsed from `origin` remote URL.
    pub repo_slug: Option<String>,
    /// Optional GitHub organization/owner parsed from `origin` remote URL.
    pub gh_org: Option<String>,
    /// Active git branch name (`None` if detached HEAD or not a git repository).
    pub branch: Option<String>,
}

/// Discovers git canonical root, worktree checkout path, `owner/repo` slug, and current branch.
pub async fn discover_git_info(workspace_path: &str) -> GitRepoInfo {
    let trimmed = workspace_path.trim();
    let base_path = if trimmed.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(trimmed)
    };
    let canonical = tokio::fs::canonicalize(&base_path)
        .await
        .unwrap_or_else(|_| base_path.clone());

    let toplevel = git_stdout(&canonical, &["rev-parse", "--show-toplevel"])
        .await
        .map(PathBuf::from);
    let repo_dir_raw = toplevel.unwrap_or_else(|| canonical.clone());
    let repo_dir = tokio::fs::canonicalize(&repo_dir_raw)
        .await
        .unwrap_or(repo_dir_raw);
    let worktree_path = repo_dir.to_string_lossy().into_owned();

    let common_dir_raw = match git_stdout(
        &repo_dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => git_stdout(&repo_dir, &["rev-parse", "--git-common-dir"])
            .await
            .map(|dir| {
                let p = PathBuf::from(dir);
                if p.is_relative() { repo_dir.join(p) } else { p }
            }),
    };
    let common_dir = match common_dir_raw {
        Some(path) => Some(tokio::fs::canonicalize(&path).await.unwrap_or(path)),
        None => None,
    };
    let canonical_repo_root = match common_dir {
        Some(ref cd) if cd.file_name() == Some(std::ffi::OsStr::new(".git")) => cd
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| repo_dir.clone()),
        _ => repo_dir.clone(),
    };

    let branch = git_stdout(&repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .filter(|val| !val.is_empty() && val != "HEAD");
    let remote = git_stdout(&repo_dir, &["config", "--get", "remote.origin.url"]).await;
    let parsed_remote = remote.as_deref().and_then(parse_github_remote);

    let fallback_name = canonical_repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("workspace")
        .to_string();

    let (gh_org, repo_slug, board_name) = match parsed_remote {
        Some((owner, repo)) => {
            let full = format!("{owner}/{repo}");
            (Some(owner), Some(full), repo)
        }
        None => (None, None, fallback_name),
    };

    GitRepoInfo {
        workspace_root: canonical_repo_root.to_string_lossy().into_owned(),
        worktree_path,
        board_name,
        repo_slug,
        gh_org,
        branch,
    }
}

/// Parses SSH or HTTP(S) git remote URLs into sanitized `(owner, repo)` without credentials.
pub fn parse_github_remote(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let path_part = if let Some(rest) = trimmed.strip_prefix("git@") {
        rest.split_once(':')?.1
    } else if let Some((_, after_scheme)) = trimmed.split_once("://") {
        let (_, path_only) = after_scheme.split_once('/')?;
        path_only
    } else {
        trimmed
    };

    extract_owner_repo(path_part)
}

fn extract_owner_repo(path_part: &str) -> Option<(String, String)> {
    let cleaned = path_part
        .split(['?', '#'])
        .next()?
        .trim_start_matches('/')
        .trim_end_matches(".git");
    let mut segments = cleaned.split('/').filter(|seg| !seg.is_empty());
    let owner = segments.next()?.trim();
    let repo = segments.next()?.trim();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

async fn git_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    if !cwd.exists() {
        return None;
    }
    let output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    async fn run_git(cwd: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn linked_worktree_resolves_same_canonical_workspace_root_and_board_name() {
        let root_tmp = TempDir::new().unwrap();
        let main_dir = root_tmp.path().join("demo-repo");
        let wt_dir = main_dir.join(".worktrees/wt-test");
        std::fs::create_dir_all(&main_dir).unwrap();

        run_git(&main_dir, &["init", "-b", "main"]).await;
        run_git(&main_dir, &["config", "user.email", "test@example.invalid"]).await;
        run_git(&main_dir, &["config", "user.name", "Test User"]).await;
        std::fs::write(main_dir.join("README.md"), "# Demo\n").unwrap();
        run_git(&main_dir, &["add", "README.md"]).await;
        run_git(&main_dir, &["commit", "-m", "initial commit"]).await;
        run_git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feature/wt-test",
                wt_dir.to_str().unwrap(),
            ],
        )
        .await;

        let main_info = discover_git_info(main_dir.to_str().unwrap()).await;
        let wt_info = discover_git_info(wt_dir.to_str().unwrap()).await;

        assert_eq!(main_info.workspace_root, wt_info.workspace_root);
        assert_eq!(main_info.board_name, wt_info.board_name);
        assert_eq!(main_info.board_name, "demo-repo");
        assert_ne!(main_info.worktree_path, wt_info.worktree_path);
        assert_eq!(main_info.branch.as_deref(), Some("main"));
        assert_eq!(wt_info.branch.as_deref(), Some("feature/wt-test"));
    }
}
