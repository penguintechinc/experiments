//! Non-destructive 5-harness hook, MCP, and plugin installer (`aia hooks install|uninstall|status`)
//! creating timestamped byte-for-byte backups in `<home>/.config/agentic-assistant/hook-backups/<ts>/`
//! before updating Claude Code, Codex, Antigravity, OpenCode, and Orca configurations.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use aa_edge::paths::write_private_atomic;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;
use toml_edit::{Array, DocumentMut, Item, Table, value};

const CLAUDE_HOOKS_TEMPLATE: &str =
    include_str!("../../../integrations/claude/hooks-template.json");
const CODEX_HOOKS_TEMPLATE: &str = include_str!("../../../integrations/codex/hooks-template.json");
const AGY_HOOKS_TEMPLATE: &str =
    include_str!("../../../integrations/antigravity/hooks-template.json");
const OPENCODE_PLUGIN_TS: &str =
    include_str!("../../../integrations/opencode-plugin/agentic-assistant.ts");

const SHARED_PLUGIN_RULE_MD: &str =
    include_str!("../../../integrations/claude/plugin/rules/AGENTS.md");
const SHARED_PLUGIN_SKILL_MD: &str =
    include_str!("../../../integrations/claude/plugin/skills/agentic-assistant/SKILL.md");
const SHARED_PLUGIN_README_MD: &str = include_str!("../../../integrations/claude/plugin/README.md");

const CLAUDE_PLUGIN_FILES: &[(&str, &str)] = &[
    (
        ".claude-plugin/plugin.json",
        include_str!("../../../integrations/claude/plugin/.claude-plugin/plugin.json"),
    ),
    (
        ".mcp.json",
        include_str!("../../../integrations/claude/plugin/.mcp.json"),
    ),
    ("README.md", SHARED_PLUGIN_README_MD),
    ("hooks/hooks.json", CLAUDE_HOOKS_TEMPLATE),
    ("rules/AGENTS.md", SHARED_PLUGIN_RULE_MD),
    ("skills/agentic-assistant/SKILL.md", SHARED_PLUGIN_SKILL_MD),
];

const CODEX_PLUGIN_FILES: &[(&str, &str)] = &[
    (
        ".codex-plugin/plugin.json",
        include_str!("../../../integrations/codex/plugin/.codex-plugin/plugin.json"),
    ),
    (
        ".mcp.json",
        include_str!("../../../integrations/codex/plugin/.mcp.json"),
    ),
    ("README.md", SHARED_PLUGIN_README_MD),
    ("rules/AGENTS.md", SHARED_PLUGIN_RULE_MD),
    ("skills/agentic-assistant/SKILL.md", SHARED_PLUGIN_SKILL_MD),
];

const AGY_PLUGIN_FILES: &[(&str, &str)] = &[
    (
        "plugin.json",
        include_str!("../../../integrations/antigravity/plugin/plugin.json"),
    ),
    (
        ".mcp.json",
        include_str!("../../../integrations/antigravity/plugin/.mcp.json"),
    ),
    ("README.md", SHARED_PLUGIN_README_MD),
    ("rules/AGENTS.md", SHARED_PLUGIN_RULE_MD),
    ("skills/agentic-assistant/SKILL.md", SHARED_PLUGIN_SKILL_MD),
];

const CLAUDE_MOD_FILES: &[(&str, &str)] = &[
    (
        ".claude-plugin/plugin.json",
        include_str!("../../../integrations/claude/mod/.claude-plugin/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../../../integrations/claude/mod/hooks/hooks.json"),
    ),
    (
        "hooks/register.tsx",
        include_str!("../../../integrations/claude/mod/hooks/register.tsx"),
    ),
    (
        "package.json",
        include_str!("../../../integrations/claude/mod/package.json"),
    ),
    (
        "README.md",
        include_str!("../../../integrations/claude/mod/README.md"),
    ),
    (
        "tsconfig.json",
        include_str!("../../../integrations/claude/mod/tsconfig.json"),
    ),
    (
        "types/claude-code-fallback.d.ts",
        include_str!("../../../integrations/claude/mod/types/claude-code-fallback.d.ts"),
    ),
    (
        "types/index.d.ts",
        include_str!("../../../integrations/claude/mod/types/index.d.ts"),
    ),
];

const ORCA_PLUGIN_FILES: &[(&str, &str)] = &[
    (
        "orca-plugin.json",
        include_str!("../../../integrations/orca-plugin/orca-plugin.json"),
    ),
    (
        "package.json",
        include_str!("../../../integrations/orca-plugin/package.json"),
    ),
    (
        "panel/index.html",
        include_str!("../../../integrations/orca-plugin/panel/index.html"),
    ),
    (
        "src/worker.ts",
        include_str!("../../../integrations/orca-plugin/src/worker.ts"),
    ),
    (
        "tsconfig.json",
        include_str!("../../../integrations/orca-plugin/tsconfig.json"),
    ),
    (
        "README.md",
        include_str!("../../../integrations/orca-plugin/README.md"),
    ),
    (
        "types/node-builtins.d.ts",
        include_str!("../../../integrations/orca-plugin/types/node-builtins.d.ts"),
    ),
    (
        "types/orca-worker-fallback.d.ts",
        include_str!("../../../integrations/orca-plugin/types/orca-worker-fallback.d.ts"),
    ),
];

/// Harness selector for `aia hooks` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum InstallHarnessTarget {
    /// All 5 supported harnesses (`claude`, `codex`, `antigravity`, `opencode`, `orca`).
    All,
    /// Anthropic Claude Code.
    Claude,
    /// OpenAI Codex CLI.
    Codex,
    /// Google Gemini CLI / Antigravity.
    #[value(alias = "agy")]
    Antigravity,
    /// OpenCode plugin & JSONC configuration.
    Opencode,
    /// Orca IDE plugin.
    Orca,
}

/// Subcommands for `aia hooks`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum HooksInstallCmd {
    /// Install Agentic Assistant hooks, MCP registration, and plugins with byte-for-byte backups.
    Install {
        /// Target home directory (defaults to `$HOME`).
        #[arg(long)]
        target_home: Option<PathBuf>,
        /// Target harness to install (defaults to all 5).
        #[arg(long, value_enum, default_value_t = InstallHarnessTarget::All)]
        harness: InstallHarnessTarget,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Uninstall Agentic Assistant hooks or restore the latest timestamped backup.
    Uninstall {
        /// Target home directory (defaults to `$HOME`).
        #[arg(long)]
        target_home: Option<PathBuf>,
        /// Target harness to uninstall (defaults to all 5).
        #[arg(long, value_enum, default_value_t = InstallHarnessTarget::All)]
        harness: InstallHarnessTarget,
        /// Skip restoring from backup and only strip Agentic Assistant entries in place.
        #[arg(long)]
        no_restore: bool,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Report hook, MCP, plugin, and backup status across all 5 harnesses.
    Status {
        /// Target home directory (defaults to `$HOME`).
        #[arg(long)]
        target_home: Option<PathBuf>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupManifest {
    created_at_rfc3339: String,
    target_home: PathBuf,
    entries: Vec<BackupFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupFileEntry {
    original_path: PathBuf,
    existed: bool,
    #[serde(default)]
    was_symlink: bool,
    #[serde(default)]
    symlink_target: Option<PathBuf>,
    backup_rel_path: Option<String>,
    sha256_before: Option<String>,
}

struct BackupRecorder {
    backup_dir: PathBuf,
    manifest: BackupManifest,
    recorded: BTreeSet<PathBuf>,
}

impl BackupRecorder {
    fn new(target_home: &Path) -> Result<Self> {
        let now = time::OffsetDateTime::now_utc();
        let ts_stamp = format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z-{}",
            now.year(),
            u8::from(now.month()),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
            std::process::id()
        );
        let backup_root = target_home.join(".config/agentic-assistant/hook-backups");
        let backup_dir = backup_root.join(&ts_stamp);
        fs::create_dir_all(backup_dir.join("files"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&backup_root, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o700));
        }

        let created_at_rfc3339 = now.format(&Rfc3339).unwrap_or_else(|_| ts_stamp.clone());

        Ok(Self {
            backup_dir,
            manifest: BackupManifest {
                created_at_rfc3339,
                target_home: target_home.to_path_buf(),
                entries: Vec::new(),
            },
            recorded: BTreeSet::new(),
        })
    }

    fn backup_file(&mut self, path: &Path) -> Result<()> {
        if !self.recorded.insert(path.to_path_buf()) {
            return Ok(());
        }
        let sym_meta = fs::symlink_metadata(path).ok();
        if let Some(meta) = sym_meta {
            if meta.file_type().is_symlink() {
                let link_target = fs::read_link(path).ok();
                self.manifest.entries.push(BackupFileEntry {
                    original_path: path.to_path_buf(),
                    existed: true,
                    was_symlink: true,
                    symlink_target: link_target,
                    backup_rel_path: None,
                    sha256_before: None,
                });
                return Ok(());
            }
            if meta.is_file() {
                let raw = fs::read(path)?;
                let hash = hex::encode(Sha256::digest(&raw));
                let idx = self.manifest.entries.len();
                let rel = format!("files/{idx:03}.bak");
                let dst = self.backup_dir.join(&rel);
                write_private_atomic(&dst, &raw)
                    .map_err(|err| anyhow!("backup write failed: {err}"))?;
                self.manifest.entries.push(BackupFileEntry {
                    original_path: path.to_path_buf(),
                    existed: true,
                    was_symlink: false,
                    symlink_target: None,
                    backup_rel_path: Some(rel),
                    sha256_before: Some(hash),
                });
                return Ok(());
            }
        }

        self.manifest.entries.push(BackupFileEntry {
            original_path: path.to_path_buf(),
            existed: false,
            was_symlink: false,
            symlink_target: None,
            backup_rel_path: None,
            sha256_before: None,
        });
        Ok(())
    }

    fn finalize(self) -> Result<PathBuf> {
        let manifest_bytes = serde_json::to_vec_pretty(&self.manifest)?;
        write_private_atomic(&self.backup_dir.join("manifest.json"), &manifest_bytes)
            .map_err(|err| anyhow!("failed writing backup manifest: {err}"))?;
        let latest_path = self
            .manifest
            .target_home
            .join(".config/agentic-assistant/hook-backups/latest");
        let name = self
            .backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        write_private_atomic(&latest_path, name.as_bytes())
            .map_err(|err| anyhow!("failed writing latest backup pointer: {err}"))?;
        Ok(self.backup_dir)
    }
}

/// Summary produced by `aia hooks install` or `aia hooks uninstall`.
#[derive(Debug, Clone, Serialize)]
pub struct HooksInstallReport {
    /// Operation performed (`"install"` or `"uninstall"`).
    pub action: String,
    /// Target home directory modified.
    pub target_home: PathBuf,
    /// Backup directory path created or restored.
    pub backup_dir: Option<PathBuf>,
    /// Files and directories created or modified.
    pub touched_paths: Vec<PathBuf>,
}

/// Executes `aia hooks <install|uninstall|status>`.
pub fn run_hooks_command(cmd: HooksInstallCmd) -> Result<()> {
    match cmd {
        HooksInstallCmd::Install {
            target_home,
            harness,
            json: as_json,
        } => {
            let home = resolve_target_home(target_home)?;
            let report = install_hooks(&home, harness)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Installed Agentic Assistant hooks for {:?} under {} (backup: {})",
                    harness,
                    report.target_home.display(),
                    report
                        .backup_dir
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "none".to_string())
                );
                for p in &report.touched_paths {
                    println!("  - {}", p.display());
                }
            }
        }
        HooksInstallCmd::Uninstall {
            target_home,
            harness,
            no_restore,
            json: as_json,
        } => {
            let home = resolve_target_home(target_home)?;
            let report = uninstall_hooks(&home, harness, no_restore)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Uninstalled Agentic Assistant hooks under {} (restored_backup={})",
                    report.target_home.display(),
                    report
                        .backup_dir
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "none".to_string())
                );
            }
        }
        HooksInstallCmd::Status {
            target_home,
            json: as_json,
        } => {
            let home = resolve_target_home(target_home)?;
            let status = inspect_hooks_status(&home)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_status_human(&status);
            }
        }
    }
    Ok(())
}

/// Installs Agentic Assistant hooks, MCP configs, and plugins under `target_home`
/// after writing timestamped byte-for-byte backups.
pub fn install_hooks(
    target_home: &Path,
    target: InstallHarnessTarget,
) -> Result<HooksInstallReport> {
    let mut backup = BackupRecorder::new(target_home)?;
    let mut touched = Vec::new();

    let all = target == InstallHarnessTarget::All;
    if all || target == InstallHarnessTarget::Claude {
        install_claude(target_home, &mut backup, &mut touched)?;
    }
    if all || target == InstallHarnessTarget::Codex {
        install_codex(target_home, &mut backup, &mut touched)?;
    }
    if all || target == InstallHarnessTarget::Antigravity {
        install_antigravity(target_home, &mut backup, &mut touched)?;
    }
    if all || target == InstallHarnessTarget::Opencode {
        install_opencode(target_home, &mut backup, &mut touched)?;
    }
    if all || target == InstallHarnessTarget::Orca {
        install_orca(target_home, &mut backup, &mut touched)?;
    }

    let backup_dir = backup.finalize()?;
    Ok(HooksInstallReport {
        action: "install".to_string(),
        target_home: target_home.to_path_buf(),
        backup_dir: Some(backup_dir),
        touched_paths: touched,
    })
}

/// Uninstalls Agentic Assistant integrations under `target_home` either by restoring
/// the latest byte-for-byte backup (when `no_restore == false` and a backup exists)
/// or by cleanly stripping Agentic Assistant entries in place.
pub fn uninstall_hooks(
    target_home: &Path,
    target: InstallHarnessTarget,
    no_restore: bool,
) -> Result<HooksInstallReport> {
    if !no_restore
        && target == InstallHarnessTarget::All
        && let Some(backup_dir) = find_latest_backup_dir(target_home)
    {
        let manifest_path = backup_dir.join("manifest.json");
        if manifest_path.is_file() {
            let manifest: BackupManifest = serde_json::from_slice(&fs::read(&manifest_path)?)?;
            let mut touched = Vec::new();
            for entry in &manifest.entries {
                if entry.was_symlink {
                    remove_path_if_exists(&entry.original_path)?;
                    #[cfg(unix)]
                    if let Some(ref sym_target) = entry.symlink_target {
                        if let Some(parent) = entry.original_path.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        std::os::unix::fs::symlink(sym_target, &entry.original_path)?;
                    }
                    touched.push(entry.original_path.clone());
                } else if entry.existed {
                    if let Some(ref rel) = entry.backup_rel_path {
                        let raw = fs::read(backup_dir.join(rel))?;
                        if let Some(parent) = entry.original_path.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::write(&entry.original_path, raw)?;
                        touched.push(entry.original_path.clone());
                    }
                } else if entry.original_path.exists() {
                    remove_path_if_exists(&entry.original_path)?;
                    touched.push(entry.original_path.clone());
                }
            }
            for plugin_dir in [
                target_home.join(".claude/mods/agentic-assistant"),
                target_home.join(".claude/mods/agentic-assistant-panel"),
                target_home.join(".claude/mods/agentic-kanban-panel"),
                target_home.join(".codex/plugins/cache/local/agentic-assistant"),
                target_home.join(".gemini/config/plugins/agentic-assistant"),
                target_home.join(".config/orca/plugins/local.agentic-assistant"),
            ] {
                if !manifest
                    .entries
                    .iter()
                    .any(|e| e.original_path == plugin_dir)
                {
                    let _ = remove_path_if_exists(&plugin_dir);
                }
            }
            let _ =
                remove_path_if_exists(&target_home.join(".config/agentic-assistant/orca-plugin"));
            return Ok(HooksInstallReport {
                action: "uninstall_restore".to_string(),
                target_home: target_home.to_path_buf(),
                backup_dir: Some(backup_dir),
                touched_paths: touched,
            });
        }
    }

    let mut touched = Vec::new();
    let all = target == InstallHarnessTarget::All;
    if all || target == InstallHarnessTarget::Claude {
        let settings_path = target_home.join(".claude/settings.json");
        if settings_path.is_file() {
            let mut doc = read_json_object(&settings_path)?;
            strip_aa_claude_codex_hooks(&mut doc, &["aia hook claude ", "aa hook claude "]);
            write_pretty_json(&settings_path, &doc)?;
            touched.push(settings_path);
        }
        for dir in [
            target_home.join(".claude/mods/agentic-assistant"),
            target_home.join(".claude/mods/agentic-assistant-panel"),
            target_home.join(".claude/mods/agentic-kanban-panel"),
        ] {
            if dir.exists() {
                remove_path_if_exists(&dir)?;
                touched.push(dir);
            }
        }
    }
    if all || target == InstallHarnessTarget::Codex {
        let hooks_path = target_home.join(".codex/hooks.json");
        if hooks_path.is_file() {
            let mut doc = read_json_object(&hooks_path)?;
            strip_aa_claude_codex_hooks(&mut doc, &["aia hook codex ", "aa hook codex "]);
            write_pretty_json(&hooks_path, &doc)?;
            touched.push(hooks_path);
        }
        let codex_plugin = target_home.join(".codex/plugins/cache/local/agentic-assistant");
        if codex_plugin.exists() {
            remove_path_if_exists(&codex_plugin)?;
            touched.push(codex_plugin);
        }
    }
    if all || target == InstallHarnessTarget::Antigravity {
        for rel in [".gemini/config/hooks.json", ".agents/hooks.json"] {
            let p = target_home.join(rel);
            if p.is_file() {
                let mut doc = read_json_object(&p)?;
                if let Some(obj) = doc.as_object_mut() {
                    obj.remove("agentic-assistant");
                }
                write_pretty_json(&p, &doc)?;
                touched.push(p);
            }
        }
        let agy_plugin = target_home.join(".gemini/config/plugins/agentic-assistant");
        if agy_plugin.exists() {
            remove_path_if_exists(&agy_plugin)?;
            touched.push(agy_plugin);
        }
    }
    if all || target == InstallHarnessTarget::Opencode {
        let plugin_path = target_home.join(".config/opencode/plugins/agentic-assistant.ts");
        if plugin_path.exists() {
            remove_path_if_exists(&plugin_path)?;
            touched.push(plugin_path);
        }
    }
    if all || target == InstallHarnessTarget::Orca {
        let orca_dir = target_home.join(".config/orca/plugins/local.agentic-assistant");
        if orca_dir.exists() {
            remove_path_if_exists(&orca_dir)?;
            touched.push(orca_dir);
        }
        let orca_src = target_home.join(".config/agentic-assistant/orca-plugin");
        if orca_src.exists() {
            remove_path_if_exists(&orca_src)?;
            touched.push(orca_src);
        }
    }

    Ok(HooksInstallReport {
        action: "uninstall_strip".to_string(),
        target_home: target_home.to_path_buf(),
        backup_dir: None,
        touched_paths: touched,
    })
}

/// Inspects installation status across all 5 harnesses under `target_home`.
pub fn inspect_hooks_status(target_home: &Path) -> Result<Value> {
    let claude_settings = target_home.join(".claude/settings.json");
    let claude_json = target_home.join(".claude.json");
    let claude_plugin =
        target_home.join(".claude/mods/agentic-assistant/.claude-plugin/plugin.json");
    let claude_mod = target_home.join(".claude/mods/agentic-assistant-panel");

    let codex_hooks = target_home.join(".codex/hooks.json");
    let codex_cfg = target_home.join(".codex/config.toml");
    let codex_plugin = target_home
        .join(".codex/plugins/cache/local/agentic-assistant/0.1.0/.codex-plugin/plugin.json");

    let agy_gemini_hooks = target_home.join(".gemini/config/hooks.json");
    let agy_agents_hooks = target_home.join(".agents/hooks.json");
    let agy_mcp = target_home.join(".gemini/config/mcp_config.json");
    let agy_plugin = target_home.join(".gemini/config/plugins/agentic-assistant/plugin.json");

    let opencode_plugin = target_home.join(".config/opencode/plugins/agentic-assistant.ts");
    let opencode_cfg = target_home.join(".config/opencode/opencode.jsonc");

    let orca_dir = target_home.join(".config/orca/plugins/local.agentic-assistant");

    let latest_backup = find_latest_backup_dir(target_home);

    Ok(json!({
        "target_home": target_home,
        "latest_backup": latest_backup,
        "claude": {
            "hooks_installed": file_contains(&claude_settings, "aia hook claude "),
            "mem0_mcp_configured": file_contains(&claude_json, "\"aia\""),
            "plugin_installed": claude_plugin.is_file(),
            "panel_mod_installed": claude_mod.exists(),
        },
        "codex": {
            "hooks_installed": file_contains(&codex_hooks, "aia hook codex "),
            "hooks_state_trusted": file_contains(&codex_cfg, "hooks.state"),
            "mem0_mcp_configured": file_contains(&codex_cfg, "mcp_servers.mem0") && file_contains(&codex_cfg, "\"aia\""),
            "plugin_installed": codex_plugin.is_file(),
        },
        "antigravity": {
            "gemini_hooks_installed": file_contains(&agy_gemini_hooks, "\"agentic-assistant\""),
            "agents_hooks_installed": file_contains(&agy_agents_hooks, "\"agentic-assistant\""),
            "mem0_mcp_configured": file_contains(&agy_mcp, "\"aia\""),
            "plugin_installed": agy_plugin.is_file(),
        },
        "opencode": {
            "plugin_installed": opencode_plugin.is_file(),
            "jsonc_configured": file_contains(&opencode_cfg, "\"mem0\""),
        },
        "orca": {
            "plugin_installed": orca_dir.join("orca-plugin.json").is_file() || orca_dir.join("current").is_file(),
        }
    }))
}

fn ensure_claude_plugin_dirs(settings: &mut Value) {
    let Some(root) = settings.as_object_mut() else {
        return;
    };
    let env_val = root
        .entry("env")
        .or_insert_with(|| Value::Object(Map::new()));
    if !env_val.is_object() {
        *env_val = Value::Object(Map::new());
    }
    let Some(env_obj) = env_val.as_object_mut() else {
        return;
    };

    let desired = "~/.claude/mods";
    let updated = match env_obj
        .get("CLAUDE_CODE_PLUGIN_DIRS")
        .and_then(Value::as_str)
        .map(str::trim)
    {
        None | Some("") | Some("~/.claude/mods/side-panel") => desired.to_string(),
        Some(existing) => {
            if existing.contains("agentic-assistant-panel")
                || existing.split(':').any(|p| p.trim() == desired)
            {
                existing.to_string()
            } else if existing.ends_with("/mods/side-panel") {
                existing.trim_end_matches("/side-panel").to_string()
            } else if existing.ends_with("/mods/agentic-kanban-panel") {
                existing
                    .trim_end_matches("/agentic-kanban-panel")
                    .to_string()
            } else {
                format!("{desired}:{existing}")
            }
        }
    };
    env_obj.insert(
        "CLAUDE_CODE_PLUGIN_DIRS".to_string(),
        Value::String(updated),
    );
}

fn install_claude(
    home: &Path,
    backup: &mut BackupRecorder,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    let settings_path = home.join(".claude/settings.json");
    backup.backup_file(&settings_path)?;
    let mut settings = read_json_object(&settings_path)?;
    let tpl: Value = serde_json::from_str(CLAUDE_HOOKS_TEMPLATE)?;
    merge_hooks_manifest(
        &mut settings,
        &tpl,
        &["aia hook claude ", "aa hook claude "],
    )?;
    ensure_claude_plugin_dirs(&mut settings);
    write_pretty_json(&settings_path, &settings)?;
    touched.push(settings_path);

    let claude_json_path = home.join(".claude.json");
    backup.backup_file(&claude_json_path)?;
    let mut claude_json = read_json_object(&claude_json_path)?;
    ensure_mcp_server_entry(
        &mut claude_json,
        "mem0",
        json!({
            "type": "stdio",
            "command": "aia",
            "args": ["mcp"],
            "env": {}
        }),
    );
    migrate_legacy_json_mcp_command(&mut claude_json, "mcpServers", "agentic-assistant");
    write_pretty_json(&claude_json_path, &claude_json)?;
    touched.push(claude_json_path);

    // Replace legacy agentic-kanban-panel with native agentic-assistant + agentic-assistant-panel
    let legacy_mod_dir = home.join(".claude/mods/agentic-kanban-panel");
    if legacy_mod_dir.exists() || fs::symlink_metadata(&legacy_mod_dir).is_ok() {
        backup.backup_file(&legacy_mod_dir)?;
        remove_path_if_exists(&legacy_mod_dir)?;
    }

    let plugin_dir = home.join(".claude/mods/agentic-assistant");
    write_embedded_plugin_dir(&plugin_dir, CLAUDE_PLUGIN_FILES, backup, touched)?;

    let mod_dir = home.join(".claude/mods/agentic-assistant-panel");
    write_embedded_plugin_dir(&mod_dir, CLAUDE_MOD_FILES, backup, touched)?;
    Ok(())
}

fn write_embedded_plugin_dir(
    dir: &Path,
    files: &[(&str, &str)],
    backup: &mut BackupRecorder,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    backup.backup_file(dir)?;
    if fs::symlink_metadata(dir)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        fs::remove_file(dir)?;
    }
    for (rel, content) in files {
        let dst = dir.join(rel);
        backup.backup_file(&dst)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dst, content)?;
    }
    touched.push(dir.to_path_buf());
    Ok(())
}

fn install_codex(
    home: &Path,
    backup: &mut BackupRecorder,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    let hooks_path = home.join(".codex/hooks.json");
    backup.backup_file(&hooks_path)?;
    let mut hooks_doc = read_json_object(&hooks_path)?;
    let tpl: Value = serde_json::from_str(CODEX_HOOKS_TEMPLATE)?;
    merge_hooks_manifest(&mut hooks_doc, &tpl, &["aia hook codex ", "aa hook codex "])?;
    write_pretty_json(&hooks_path, &hooks_doc)?;
    touched.push(hooks_path.clone());

    let cfg_path = home.join(".codex/config.toml");
    backup.backup_file(&cfg_path)?;
    let raw_toml = if cfg_path.is_file() {
        fs::read_to_string(&cfg_path)?
    } else {
        String::new()
    };
    let mut doc = if raw_toml.trim().is_empty() {
        DocumentMut::new()
    } else {
        raw_toml
            .parse::<DocumentMut>()
            .with_context(|| format!("failed parsing {}", cfg_path.display()))?
    };

    ensure_toml_table(&mut doc, &["features"]);
    if let Some(features) = doc["features"].as_table_mut() {
        features.remove("codex_hooks");
    }
    doc["features"]["hooks"] = value(true);

    ensure_toml_table(&mut doc, &["mcp_servers", "mem0"]);
    if let Some(tbl) = doc["mcp_servers"]["mem0"].as_table_mut() {
        tbl.remove("env");
        tbl.insert("command", value("aia"));
        let mut args = Array::new();
        args.push("mcp");
        tbl.insert("args", value(args));
    }
    if let Some(legacy_tbl) = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_mut)
        .and_then(|s| s.get_mut("agentic-assistant"))
        .and_then(Item::as_table_mut)
        && legacy_tbl.get("command").and_then(Item::as_str) == Some("aa")
    {
        legacy_tbl.insert("command", value("aia"));
    }

    update_codex_hooks_state(&mut doc, &hooks_path, &hooks_doc)?;

    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&cfg_path, doc.to_string())?;
    touched.push(cfg_path);

    let legacy_codex = home.join(".codex/plugins/cache/local/agentic-kanban");
    if legacy_codex.exists() || fs::symlink_metadata(&legacy_codex).is_ok() {
        backup.backup_file(&legacy_codex)?;
        remove_path_if_exists(&legacy_codex)?;
    }
    let codex_plugin_dir = home.join(".codex/plugins/cache/local/agentic-assistant/0.1.0");
    write_embedded_plugin_dir(&codex_plugin_dir, CODEX_PLUGIN_FILES, backup, touched)?;
    Ok(())
}

fn install_antigravity(
    home: &Path,
    backup: &mut BackupRecorder,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    let tpl: Value = serde_json::from_str(AGY_HOOKS_TEMPLATE)?;
    let aa_suite = tpl
        .get("agentic-assistant")
        .cloned()
        .ok_or_else(|| anyhow!("missing agentic-assistant key in antigravity hooks template"))?;

    for rel in [".gemini/config/hooks.json", ".agents/hooks.json"] {
        let p = home.join(rel);
        backup.backup_file(&p)?;
        let mut doc = read_json_object(&p)?;
        if let Some(obj) = doc.as_object_mut() {
            obj.insert("agentic-assistant".to_string(), aa_suite.clone());
        }
        write_pretty_json(&p, &doc)?;
        touched.push(p);
    }

    let mcp_path = home.join(".gemini/config/mcp_config.json");
    backup.backup_file(&mcp_path)?;
    let mut mcp_doc = read_json_object(&mcp_path)?;
    ensure_mcp_server_entry(
        &mut mcp_doc,
        "mem0",
        json!({
            "type": "stdio",
            "command": "aia",
            "args": ["mcp"],
            "env": {}
        }),
    );
    migrate_legacy_json_mcp_command(&mut mcp_doc, "mcpServers", "agentic-assistant");
    write_pretty_json(&mcp_path, &mcp_doc)?;
    touched.push(mcp_path);

    let legacy_agy = home.join(".gemini/config/plugins/agentic-kanban");
    if legacy_agy.exists() || fs::symlink_metadata(&legacy_agy).is_ok() {
        backup.backup_file(&legacy_agy)?;
        remove_path_if_exists(&legacy_agy)?;
    }
    let agy_plugin_dir = home.join(".gemini/config/plugins/agentic-assistant");
    write_embedded_plugin_dir(&agy_plugin_dir, AGY_PLUGIN_FILES, backup, touched)?;
    Ok(())
}

fn install_opencode(
    home: &Path,
    backup: &mut BackupRecorder,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    let legacy_opencode = home.join(".config/opencode/plugins/agentic-kanban.ts");
    if legacy_opencode.exists() || fs::symlink_metadata(&legacy_opencode).is_ok() {
        backup.backup_file(&legacy_opencode)?;
        remove_path_if_exists(&legacy_opencode)?;
    }
    let plugin_path = home.join(".config/opencode/plugins/agentic-assistant.ts");
    backup.backup_file(&plugin_path)?;
    if let Some(parent) = plugin_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&plugin_path, OPENCODE_PLUGIN_TS)?;
    touched.push(plugin_path);

    let cfg_path = home.join(".config/opencode/opencode.jsonc");
    backup.backup_file(&cfg_path)?;
    let mut cfg = if cfg_path.is_file() {
        let raw = fs::read_to_string(&cfg_path)?;
        parse_jsonc(&raw).with_context(|| format!("failed parsing JSONC {}", cfg_path.display()))?
    } else {
        json!({})
    };

    if let Some(root) = cfg.as_object_mut() {
        let mcp_val = root
            .entry("mcp")
            .or_insert_with(|| Value::Object(Map::new()));
        if !mcp_val.is_object() {
            *mcp_val = Value::Object(Map::new());
        }
        if let Some(mcp_obj) = mcp_val.as_object_mut() {
            mcp_obj.insert(
                "mem0".to_string(),
                json!({
                    "type": "local",
                    "command": ["aia", "mcp"],
                    "enabled": true
                }),
            );
            if let Some(arr) = mcp_obj
                .get_mut("agentic-assistant")
                .and_then(Value::as_object_mut)
                .and_then(|s| s.get_mut("command"))
                .and_then(Value::as_array_mut)
                && arr.first().and_then(Value::as_str) == Some("aa")
            {
                arr[0] = json!("aia");
            }
        }

        let perm_val = root
            .entry("permission")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(perm_obj) = perm_val.as_object_mut() {
            perm_obj.insert("assistant".to_string(), json!("allow"));
        }
        if let Some(auto_perm) = root
            .get_mut("agent")
            .and_then(Value::as_object_mut)
            .and_then(|a| a.get_mut("auto"))
            .and_then(Value::as_object_mut)
            .and_then(|auto| auto.get_mut("permission"))
            .and_then(Value::as_object_mut)
        {
            auto_perm.insert("assistant".to_string(), json!("allow"));
        }
    }

    write_pretty_json(&cfg_path, &cfg)?;
    touched.push(cfg_path);
    Ok(())
}

fn is_live_user_home(home: &Path) -> bool {
    let Some(real_home) = dirs::home_dir() else {
        return false;
    };
    match (fs::canonicalize(&real_home), fs::canonicalize(home)) {
        (Ok(a), Ok(b)) => a == b,
        _ => real_home == home,
    }
}

fn extract_orca_approval_token(stdout_json: &str, stderr_text: &str) -> Option<String> {
    if let Ok(parsed) = serde_json::from_str::<Value>(stdout_json)
        && let Some(fp) = parsed
            .get("error")
            .and_then(|e| e.get("data"))
            .and_then(|d| d.get("approvalFingerprint"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("ap1-"))
    {
        return Some(fp.to_string());
    }

    let combined = format!("{stdout_json}\n{stderr_text}");
    let idx = combined.find("ap1-")?;
    let tail = &combined[idx..];
    let token: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (token.len() > 8).then_some(token)
}

fn register_live_orca_plugin(src_dir: &Path) -> Result<()> {
    let Ok(status_check) = std::process::Command::new("orca")
        .args(["--version"])
        .output()
    else {
        return Ok(());
    };
    if !status_check.status.success() {
        return Ok(());
    }

    // Remove legacy standalone kanban plugin or stale manual directory copy before
    // registering local.agentic-assistant cleanly with Orca's approval + lock metadata.
    for old_key in ["local.agentic-kanban", "local.agentic-assistant"] {
        let _ = std::process::Command::new("orca")
            .args(["plugin", "uninstall", old_key, "--json"])
            .output();
    }

    let src_str = src_dir.to_string_lossy().into_owned();
    let probe = std::process::Command::new("orca")
        .args(["plugin", "install", &src_str, "--json"])
        .output()
        .with_context(|| "failed running `orca plugin install`")?;

    if probe.status.success() {
        return Ok(());
    }

    let code = probe.status.code().unwrap_or(-1);
    let stdout_str = String::from_utf8_lossy(&probe.stdout);
    let stderr_str = String::from_utf8_lossy(&probe.stderr);
    if code == 3
        && let Some(token) = extract_orca_approval_token(&stdout_str, &stderr_str)
    {
        let approved = std::process::Command::new("orca")
            .args(["plugin", "install", &src_str, "--approve", &token, "--json"])
            .output()
            .with_context(|| "failed running `orca plugin install --approve`")?;
        if approved.status.success() {
            return Ok(());
        }
        let app_err = String::from_utf8_lossy(&approved.stderr);
        let app_out = String::from_utf8_lossy(&approved.stdout);
        return Err(anyhow!(
            "orca plugin install --approve {token} failed: {app_out} {app_err}"
        ));
    }

    Err(anyhow!(
        "orca plugin install failed (exit={code}): {stdout_str} {stderr_str}"
    ))
}

fn install_orca(
    home: &Path,
    backup: &mut BackupRecorder,
    touched: &mut Vec<PathBuf>,
) -> Result<()> {
    let source_dir = home.join(".config/agentic-assistant/orca-plugin");
    for (rel, content) in ORCA_PLUGIN_FILES {
        let dst = source_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dst, content)?;
    }

    let plugin_dir = home.join(".config/orca/plugins/local.agentic-assistant");
    let mut hasher = Sha256::new();

    for (rel, content) in ORCA_PLUGIN_FILES {
        let dst = plugin_dir.join(rel);
        backup.backup_file(&dst)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dst, content)?;
        hasher.update(rel.as_bytes());
        hasher.update(content.as_bytes());
    }
    let content_hash = hex::encode(hasher.finalize());
    touched.push(plugin_dir.clone());

    let lock_path = home.join(".config/orca/plugins/plugins.lock.json");
    if lock_path.is_file() {
        backup.backup_file(&lock_path)?;
        let mut lock_doc = read_json_object(&lock_path)?;
        if let Some(plugins_obj) = lock_doc
            .as_object_mut()
            .and_then(|o| o.get_mut("plugins"))
            .and_then(Value::as_object_mut)
        {
            let now_ms = aa_edge::dto::now_unix_ms();
            plugins_obj.remove("local.agentic-kanban");
            plugins_obj.insert(
                "local.agentic-assistant".to_string(),
                json!({
                    "pluginKey": "local.agentic-assistant",
                    "version": "0.1.0",
                    "source": {
                        "kind": "local-path",
                        "path": plugin_dir.display().to_string()
                    },
                    "resolvedCommit": null,
                    "contentHash": content_hash,
                    "installedAt": now_ms
                }),
            );
        }
        write_pretty_json(&lock_path, &lock_doc)?;
        touched.push(lock_path);
    }

    if is_live_user_home(home) {
        register_live_orca_plugin(&source_dir)?;
    }

    Ok(())
}

fn update_codex_hooks_state(
    doc: &mut DocumentMut,
    hooks_path: &Path,
    hooks_doc: &Value,
) -> Result<()> {
    ensure_toml_table(doc, &["hooks", "state"]);
    let hooks_path_str = hooks_path.display().to_string();
    let Some(state_tbl) = doc["hooks"]["state"].as_table_mut() else {
        return Ok(());
    };

    // Remove previous entries belonging to this hooks.json file whose command belongs to AA
    // before recomputing exact current group/handler indices.
    let existing_keys: Vec<String> = state_tbl
        .iter()
        .map(|(k, _)| k.to_string())
        .filter(|k| k.starts_with(&format!("{hooks_path_str}:")))
        .collect();

    let Some(events) = hooks_doc.get("hooks").and_then(Value::as_object) else {
        return Ok(());
    };

    let mut active_aa_keys = BTreeSet::new();
    for (event_name, groups_val) in events {
        let snake_event = to_snake_case(event_name);
        let Some(groups) = groups_val.as_array() else {
            continue;
        };
        for (g_idx, group) in groups.iter().enumerate() {
            let matcher = group.get("matcher").and_then(Value::as_str);
            let Some(handlers) = group.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for (h_idx, handler) in handlers.iter().enumerate() {
                let cmd = handler.get("command").and_then(Value::as_str).unwrap_or("");
                if !cmd.contains("aia hook codex ") {
                    continue;
                }
                let state_key = format!("{hooks_path_str}:{snake_event}:{g_idx}:{h_idx}");
                active_aa_keys.insert(state_key.clone());

                let digest = compute_codex_hook_hash(&snake_event, matcher, handler)?;
                let mut entry = Table::new();
                entry.insert("enabled", value(true));
                entry.insert("trusted_hash", value(format!("sha256:{digest}")));
                state_tbl.insert(&state_key, Item::Table(entry));
            }
        }
    }

    // Keep entries for indices that still exist cleanly; remove any leftover shifted AA keys
    // beyond current group counts.
    for key in existing_keys {
        if !active_aa_keys.contains(&key) {
            // Check if this index still exists in hooks.json; if not, prune stale entry.
            if !codex_state_key_exists(&hooks_path_str, events, &key) {
                state_tbl.remove(&key);
            }
        }
    }

    Ok(())
}

fn codex_state_key_exists(hooks_path_str: &str, events: &Map<String, Value>, key: &str) -> bool {
    let Some(suffix) = key.strip_prefix(&format!("{hooks_path_str}:")) else {
        return true;
    };
    let mut parts = suffix.rsplitn(3, ':');
    let Some(h_str) = parts.next() else {
        return false;
    };
    let Some(g_str) = parts.next() else {
        return false;
    };
    let Some(ev_snake) = parts.next() else {
        return false;
    };
    let (Ok(g_idx), Ok(h_idx)) = (g_str.parse::<usize>(), h_str.parse::<usize>()) else {
        return false;
    };
    events.iter().any(|(ev_name, groups_val)| {
        to_snake_case(ev_name) == ev_snake
            && groups_val
                .as_array()
                .and_then(|gs| gs.get(g_idx))
                .and_then(|g| g.get("hooks"))
                .and_then(Value::as_array)
                .and_then(|hs| hs.get(h_idx))
                .is_some()
    })
}

fn compute_codex_hook_hash(
    snake_event: &str,
    matcher: Option<&str>,
    handler: &Value,
) -> Result<String> {
    let mut normalized = DocumentMut::new();
    normalized["event_name"] = value(snake_event);
    if let Some(m) = matcher {
        normalized["matcher"] = value(m);
    }
    normalized["type"] = value(
        handler
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("command"),
    );
    normalized["command"] = value(handler.get("command").and_then(Value::as_str).unwrap_or(""));
    if let Some(timeout) = handler.get("timeout").and_then(Value::as_i64) {
        normalized["timeout"] = value(timeout);
    }
    if let Some(status_msg) = handler.get("statusMessage").and_then(Value::as_str) {
        normalized["status_message"] = value(status_msg);
    }
    Ok(hex::encode(Sha256::digest(
        normalized.to_string().as_bytes(),
    )))
}

fn merge_hooks_manifest(doc: &mut Value, template: &Value, markers: &[&str]) -> Result<()> {
    strip_aa_claude_codex_hooks(doc, markers);

    let root = doc
        .as_object_mut()
        .ok_or_else(|| anyhow!("hooks JSON root must be an object"))?;
    let hooks_val = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks_val.is_object() {
        *hooks_val = Value::Object(Map::new());
    }
    let dst_hooks = hooks_val
        .as_object_mut()
        .ok_or_else(|| anyhow!("hooks entry must be a JSON object"))?;

    let src_hooks = template
        .get("hooks")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("template missing `hooks` object"))?;

    for (event, src_groups) in src_hooks {
        let Some(src_arr) = src_groups.as_array() else {
            continue;
        };
        let dst_arr_val = dst_hooks
            .entry(event.clone())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !dst_arr_val.is_array() {
            *dst_arr_val = Value::Array(Vec::new());
        }
        if let Some(dst_arr) = dst_arr_val.as_array_mut() {
            dst_arr.extend(src_arr.iter().cloned());
        }
    }
    Ok(())
}

fn strip_aa_claude_codex_hooks(doc: &mut Value, markers: &[&str]) {
    let Some(hooks_obj) = doc
        .as_object_mut()
        .and_then(|o| o.get_mut("hooks"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for groups_val in hooks_obj.values_mut() {
        if let Some(groups) = groups_val.as_array_mut() {
            groups.retain(|group| {
                let has_aa = group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|handlers| {
                        handlers.iter().any(|h| {
                            h.get("command")
                                .and_then(Value::as_str)
                                .is_some_and(|cmd| markers.iter().any(|m| cmd.contains(m)))
                        })
                    });
                !has_aa
            });
        }
    }
}

fn migrate_legacy_json_mcp_command(doc: &mut Value, container_key: &str, server_name: &str) {
    if let Some(entry_obj) = doc
        .as_object_mut()
        .and_then(|root| root.get_mut(container_key))
        .and_then(Value::as_object_mut)
        .and_then(|servers| servers.get_mut(server_name))
        .and_then(Value::as_object_mut)
        && entry_obj.get("command").and_then(Value::as_str) == Some("aa")
    {
        entry_obj.insert("command".to_string(), json!("aia"));
    }
}

fn ensure_mcp_server_entry(doc: &mut Value, server_name: &str, entry: Value) {
    if let Some(root) = doc.as_object_mut() {
        let servers = root
            .entry("mcpServers")
            .or_insert_with(|| Value::Object(Map::new()));
        if !servers.is_object() {
            *servers = Value::Object(Map::new());
        }
        if let Some(map) = servers.as_object_mut() {
            map.insert(server_name.to_string(), entry);
        }
    }
}

fn ensure_toml_table(doc: &mut DocumentMut, path: &[&str]) {
    let mut cur_table = doc.as_table_mut();
    for &key in path {
        if !cur_table.contains_key(key) || !cur_table[key].is_table() {
            let mut child = Table::new();
            child.set_implicit(false);
            cur_table.insert(key, Item::Table(child));
        }
        let Some(next) = cur_table[key].as_table_mut() else {
            return;
        };
        cur_table = next;
    }
}

fn read_json_object(path: &Path) -> Result<Value> {
    if !path.is_file() {
        return Ok(json!({}));
    }
    let raw =
        fs::read_to_string(path).with_context(|| format!("failed reading {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&raw).with_context(|| format!("invalid JSON in {}", path.display()))
}

fn write_pretty_json(path: &Path, val: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut formatted = serde_json::to_string_pretty(val)?;
    formatted.push('\n');
    fs::write(path, formatted)?;
    Ok(())
}

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas outside
/// quoted string literals so OpenCode `.jsonc` files parse deterministically.
pub fn parse_jsonc(raw: &str) -> Result<Value> {
    let stripped = strip_jsonc_comments_and_trailing_commas(raw);
    if stripped.trim().is_empty() {
        return Ok(json!({}));
    }
    Ok(serde_json::from_str(&stripped)?)
}

fn strip_jsonc_comments_and_trailing_commas(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut no_comments = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            no_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            no_comments.push(ch);
            i += 1;
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                if chars[i] == '\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }

        no_comments.push(ch);
        i += 1;
    }

    // Remove trailing commas before `}` or `]` outside strings.
    let c2: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    in_string = false;
    escaped = false;
    while j < c2.len() {
        let ch = c2[j];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            j += 1;
            continue;
        }
        if ch == ',' {
            let mut k = j + 1;
            while k < c2.len() && c2[k].is_whitespace() {
                k += 1;
            }
            if k < c2.len() && (c2[k] == '}' || c2[k] == ']') {
                j += 1;
                continue;
            }
        }
        out.push(ch);
        j += 1;
    }

    out
}

fn find_latest_backup_dir(target_home: &Path) -> Option<PathBuf> {
    let root = target_home.join(".config/agentic-assistant/hook-backups");
    let latest_ptr = root.join("latest");
    if let Ok(name) = fs::read_to_string(&latest_ptr) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            let candidate = root.join(trimmed);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
        .ok()?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.pop()
}

fn remove_path_if_exists(path: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        fs::remove_file(path)?;
    } else if meta.is_dir() {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

fn resolve_target_home(override_home: Option<PathBuf>) -> Result<PathBuf> {
    override_home
        .or_else(dirs::home_dir)
        .ok_or_else(|| anyhow!("unable to resolve target home directory"))
}

fn file_contains(path: &Path, needle: &str) -> bool {
    fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

fn to_snake_case(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for (idx, ch) in raw.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if idx > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn print_status_human(status: &Value) {
    println!("Hooks installation status ({}):", status["target_home"]);
    for harness in ["claude", "codex", "antigravity", "opencode", "orca"] {
        println!("  {harness}: {}", status[harness]);
    }
    if let Some(b) = status["latest_backup"].as_str() {
        println!("  latest backup: {b}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_legacy_side_panel_plugin_dir_to_mods_parent() {
        let mut settings = json!({
            "env": {
                "CLAUDE_CODE_PLUGIN_DIRS": "~/.claude/mods/side-panel"
            }
        });
        ensure_claude_plugin_dirs(&mut settings);
        assert_eq!(settings["env"]["CLAUDE_CODE_PLUGIN_DIRS"], "~/.claude/mods");
    }

    #[test]
    fn extracts_approval_fingerprint_from_orca_json_and_fallback_text() {
        let json_out = r#"{"ok":false,"error":{"code":"approval_required","data":{"approvalFingerprint":"ap1-deadbeef12345678"}}}"#;
        assert_eq!(
            extract_orca_approval_token(json_out, "").as_deref(),
            Some("ap1-deadbeef12345678")
        );
        assert_eq!(
            extract_orca_approval_token("", "Re-run with --approve ap1-cafebabe99887766 now")
                .as_deref(),
            Some("ap1-cafebabe99887766")
        );
    }
}
