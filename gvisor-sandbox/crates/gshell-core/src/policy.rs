//! OpenShell v1 policy manifest parsing, validation, and egress evaluation.
//!
//! Deserializes `agent-policy.yaml` via the built-in YAML parser and enforces
//! host/port rules, wildcard matching, binary identity allowlists, and runtime limits.

use crate::yaml::{parse_yaml, to_yaml};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Top-level OpenShell v1 policy manifest configuring sandbox isolation and egress.
///
/// Unknown optional fields from upstream OpenShell schemas are ignored on
/// deserialization so unmodified policies load cleanly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PolicyManifest {
    /// Policy schema version (must be `1`).
    #[serde(default)]
    pub version: u32,
    /// Filesystem visibility, read-only, read-write, and masked deny paths.
    #[serde(default)]
    pub filesystem_policy: FilesystemPolicy,
    /// Optional Landlock compatibility settings carried from OpenShell manifests.
    #[serde(default)]
    pub landlock: Option<LandlockConfig>,
    /// Resource limits enforced via OCI rlimits and systemd user scopes.
    #[serde(default)]
    pub resources: ResourceLimits,
    /// gVisor and macOS hypervisor runtime configuration knobs.
    #[serde(default)]
    pub gvisor: GvisorConfig,
    /// Environment variable pass-through and explicit injection policy.
    #[serde(default)]
    pub env: EnvPolicy,
    /// Named egress allowlist rules keyed by rule identifier.
    #[serde(default)]
    pub network_policies: BTreeMap<String, NetworkRule>,
}

impl Default for PolicyManifest {
    /// Constructs a default version-1 policy manifest with fail-closed egress.
    ///
    /// Populates standard filesystem, resource, gVisor, and environment defaults.
    fn default() -> Self {
        Self {
            version: 1,
            filesystem_policy: FilesystemPolicy::default(),
            landlock: None,
            resources: ResourceLimits::default(),
            gvisor: GvisorConfig::default(),
            env: EnvPolicy::default(),
            network_policies: BTreeMap::new(),
        }
    }
}

/// Landlock compatibility configuration block in OpenShell policy files.
///
/// Retained for schema compatibility with `openshell` agent policy manifests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LandlockConfig {
    /// Landlock compatibility mode (for example `"best_effort"`).
    #[serde(default)]
    pub compatibility: String,
}

/// Compute and file-descriptor resource caps for a sandbox instance.
///
/// Applied to Linux `systemd-run --user --scope` properties, OCI `rlimits`,
/// and macOS `sentrydarwin` CPU flags.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Maximum virtual CPUs allocated to the sandbox (default `4`).
    #[serde(default = "default_cpus")]
    pub cpus: u32,
    /// Maximum memory in MiB allocated to the sandbox (default `4096`).
    #[serde(default = "default_mem_mib")]
    pub mem_mib: u64,
    /// Maximum concurrent tasks/PIDs inside the sandbox (default `1024`).
    #[serde(default = "default_pids_max")]
    pub pids_max: u32,
    /// Soft and hard `RLIMIT_NOFILE` descriptor limit (default `65536`).
    #[serde(default = "default_nofile")]
    pub nofile: u64,
}

impl Default for ResourceLimits {
    /// Constructs default resource caps (`4` CPUs, `4096` MiB, `1024` PIDs, `65536` FDs).
    ///
    /// Matches the baseline sandbox profile expected by coding agents.
    fn default() -> Self {
        Self {
            cpus: default_cpus(),
            mem_mib: default_mem_mib(),
            pids_max: default_pids_max(),
            nofile: default_nofile(),
        }
    }
}

/// Hypervisor and security enforcement configuration for gVisor and `sentrydarwin`.
///
/// Controls platform backend, overlay mode, directfs, and proxy SNI/binary checks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GvisorConfig {
    /// Linux `runsc --platform` backend (`"systrap"`, `"kvm"`, or `"ptrace"`).
    #[serde(default = "default_linux_platform")]
    pub linux_platform: String,
    /// macOS `sentrydarwin` backend (`"hvf"`).
    #[serde(default = "default_macos_platform")]
    pub macos_platform: String,
    /// Root overlay backing mode (`"memory"`, `"self"`, or `"none"`).
    #[serde(default = "default_overlay")]
    pub overlay: String,
    /// Enables `runsc --directfs` / `sentrydarwin --directfs` fast I/O path.
    #[serde(default = "default_true")]
    pub directfs: bool,
    /// Permits unprivileged user-namespace mapping inside rootless sandboxes.
    #[serde(default = "default_true")]
    pub allow_userns: bool,
    /// Enforces TLS ClientHello SNI matching on port 443 domain tunnels.
    #[serde(default = "default_true")]
    pub enforce_tls_sni: bool,
    /// Enforces per-binary allowlists declared in `network_policies`.
    #[serde(default = "default_true")]
    pub enforce_binary_identity: bool,
}

impl Default for GvisorConfig {
    /// Constructs default gVisor configuration with all security checks enabled.
    ///
    /// Defaults to `"systrap"` on Linux, `"hvf"` on macOS, and `"memory"` overlay.
    fn default() -> Self {
        Self {
            linux_platform: default_linux_platform(),
            macos_platform: default_macos_platform(),
            overlay: default_overlay(),
            directfs: true,
            allow_userns: true,
            enforce_tls_sni: true,
            enforce_binary_identity: true,
        }
    }
}

/// Sandbox environment variable sanitization policy.
///
/// Only variables listed in `pass_through` or `set` (plus proxy/gshell runtime
/// variables) are injected into the sandboxed process.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvPolicy {
    /// Host environment variable names permitted to pass through into the guest.
    #[serde(default)]
    pub pass_through: Vec<String>,
    /// Explicit static `KEY -> VALUE` environment pairs set inside the guest.
    #[serde(default)]
    pub set: BTreeMap<String, String>,
}

/// Guest filesystem mount and masking rules.
///
/// Controls workdir mounting alongside read-only, read-write, and denied paths.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilesystemPolicy {
    /// Whether the caller's working directory is bind-mounted into the sandbox.
    #[serde(default = "default_true")]
    pub include_workdir: bool,
    /// Absolute paths exposed read-only inside the guest.
    #[serde(default)]
    pub read_only: Vec<String>,
    /// Absolute paths exposed read-write inside the guest.
    #[serde(default)]
    pub read_write: Vec<String>,
    /// Absolute paths masked with an empty read-only `0000` tmpfs in the guest.
    #[serde(default)]
    pub deny: Vec<String>,
}

impl Default for FilesystemPolicy {
    /// Constructs a default filesystem policy with `include_workdir: true`.
    ///
    /// Leaves path lists empty until populated by a manifest.
    fn default() -> Self {
        Self {
            include_workdir: true,
            read_only: Vec::new(),
            read_write: Vec::new(),
            deny: Vec::new(),
        }
    }
}

/// Named egress rule binding a set of destination endpoints to allowed binaries.
///
/// If `binaries` is empty, any authenticated guest binary may reach the rule's
/// matching endpoints.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkRule {
    /// Optional human-readable rule name used in audit logs and diagnostics.
    #[serde(default)]
    pub name: Option<String>,
    /// Permitted `(host, port)` destination endpoints for this rule.
    #[serde(default)]
    pub endpoints: Vec<EndpointRule>,
    /// Optional allowlist of guest executable paths permitted to use this rule.
    #[serde(default)]
    pub binaries: Vec<BinaryRule>,
}

/// Destination host/port pattern within a [`NetworkRule`].
///
/// `allow_private` defaults to `false` so SSRF protection blocks private and
/// loopback addresses unless explicitly opted in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndpointRule {
    /// Exact hostname, IP literal, host-gateway alias, or `*.domain.tld` wildcard.
    pub host: String,
    /// Destination TCP port (`1..=65535`).
    pub port: u16,
    /// Explicitly permits private/loopback target IPs when set to `true`.
    #[serde(default)]
    pub allow_private: bool,
}

/// Executable path entry permitted to initiate connections under a [`NetworkRule`].
///
/// Supports Debian/Ubuntu usr-merge equivalence between `/usr/...` and `/...`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BinaryRule {
    /// Normalized absolute executable path inside the guest rootfs.
    pub path: String,
}

/// Outcome of evaluating a proxy `CONNECT` target against a [`PolicyManifest`].
///
/// Carries the allow/deny decision, matched rule label, private-IP opt-in,
/// and a stable machine-readable reason string.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EgressCheckResult {
    /// Whether the connection is permitted by policy.
    pub allowed: bool,
    /// Name or key of the matching [`NetworkRule`], if allowed.
    pub matched_rule: Option<String>,
    /// Whether the matching endpoint explicitly permits private/non-global IPs.
    pub allow_private: bool,
    /// Diagnostic reason describing the policy decision.
    pub reason: String,
}

/// Returns `true` for serde defaults.
fn default_true() -> bool {
    true
}

/// Returns default CPU count (`4`).
fn default_cpus() -> u32 {
    4
}

/// Returns default memory limit in MiB (`4096`).
fn default_mem_mib() -> u64 {
    4096
}

/// Returns default maximum PIDs (`1024`).
fn default_pids_max() -> u32 {
    1024
}

/// Returns default `RLIMIT_NOFILE` (`65536`).
fn default_nofile() -> u64 {
    65536
}

/// Returns default Linux gVisor platform (`"systrap"`).
fn default_linux_platform() -> String {
    "systrap".to_string()
}

/// Returns default macOS hypervisor platform (`"hvf"`).
fn default_macos_platform() -> String {
    "hvf".to_string()
}

/// Returns default gVisor overlay mode (`"memory"`).
fn default_overlay() -> String {
    "memory".to_string()
}

/// Validates that a path is absolute, normalized, and free of `..` traversal.
fn is_normalized_absolute_path(path: &str) -> bool {
    if path.is_empty() || !path.starts_with('/') || path.contains("//") {
        return false;
    }
    if path != "/" && path.ends_with('/') {
        return false;
    }
    path.split('/').all(|seg| seg != ".." && seg != ".")
}

/// Validates an endpoint host pattern including `*.domain.tld` wildcard rules.
fn validate_host_pattern(host: &str) -> Result<(), String> {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed != host {
        return Err("host must be non-empty without surrounding whitespace".to_string());
    }
    if host.chars().any(char::is_whitespace) {
        return Err(format!("host '{host}' must not contain whitespace"));
    }
    if host.contains('*') {
        let Some(rest) = host.strip_prefix("*.") else {
            return Err(format!(
                "invalid wildcard host '{host}': only leading '*.domain.tld' is permitted"
            ));
        };
        if rest.is_empty()
            || rest.contains('*')
            || !rest.contains('.')
            || rest.starts_with('.')
            || rest.ends_with('.')
            || rest.split('.').any(str::is_empty)
        {
            return Err(format!(
                "invalid wildcard host '{host}': must match '*.domain.tld'"
            ));
        }
    }
    Ok(())
}

/// Normalizes a hostname to lowercase ASCII without a single trailing dot.
fn normalize_host(host: &str) -> String {
    let trimmed = host.trim();
    let stripped = trimmed.strip_suffix('.').unwrap_or(trimmed);
    stripped.to_ascii_lowercase()
}

/// Returns `true` when `norm_host` names either OpenShell or gshell host gateway.
fn is_host_gateway_alias(norm_host: &str) -> bool {
    norm_host == "host.openshell.internal" || norm_host == "host.gshell.internal"
}

/// Checks whether a normalized target hostname matches a policy endpoint host pattern.
fn host_matches(pattern: &str, norm_target: &str) -> bool {
    let norm_pattern = normalize_host(pattern);
    if is_host_gateway_alias(&norm_pattern) && is_host_gateway_alias(norm_target) {
        return true;
    }
    if let Some(suffix) = norm_pattern.strip_prefix("*.") {
        if norm_target.len() <= suffix.len() + 1 {
            return false;
        }
        let prefix_len = norm_target.len() - suffix.len();
        return norm_target.ends_with(suffix) && norm_target.as_bytes()[prefix_len - 1] == b'.';
    }
    norm_pattern == norm_target
}

/// Canonicalizes usr-merge prefixes so `/usr/bin/X` and `/bin/X` compare equal.
fn canonicalize_usr_merge(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/usr/bin/") {
        format!("/bin/{rest}")
    } else if let Some(rest) = path.strip_prefix("/usr/sbin/") {
        format!("/sbin/{rest}")
    } else if let Some(rest) = path.strip_prefix("/usr/lib/") {
        format!("/lib/{rest}")
    } else {
        path.to_string()
    }
}

/// Checks whether the caller binary satisfies the rule's binary allowlist.
fn binary_matches(
    rule_binaries: &[BinaryRule],
    binary_path: Option<&str>,
    enforce_binary: bool,
) -> bool {
    if rule_binaries.is_empty() || !enforce_binary {
        return true;
    }
    let Some(raw) = binary_path else {
        return false;
    };
    if raw.is_empty() || raw == "UNATTRIBUTED" {
        return false;
    }
    let norm_caller = canonicalize_usr_merge(raw);
    rule_binaries.iter().any(|rule_bin| {
        rule_bin.path == raw || canonicalize_usr_merge(&rule_bin.path) == norm_caller
    })
}

impl PolicyManifest {
    /// Parses a [`PolicyManifest`] from a YAML string.
    ///
    /// Uses the built-in YAML parser and deserializes into strongly typed structs.
    pub fn from_yaml_str(raw: &str) -> Result<Self, String> {
        let value = parse_yaml(raw).map_err(|e| format!("failed to parse policy YAML: {e}"))?;
        serde_json::from_value(value).map_err(|e| format!("invalid policy schema: {e}"))
    }

    /// Reads and parses a [`PolicyManifest`] from a YAML file on disk.
    ///
    /// Fails loudly if the file cannot be read or contains invalid YAML/schema.
    pub fn from_yaml_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read policy file {}: {e}", path.display()))?;
        Self::from_yaml_str(&raw)
    }

    /// Serializes this [`PolicyManifest`] into a canonical YAML string.
    ///
    /// Round-trips cleanly back through [`Self::from_yaml_str`].
    pub fn to_yaml_string(&self) -> Result<String, String> {
        let value = serde_json::to_value(self)
            .map_err(|e| format!("failed to serialize policy to JSON value: {e}"))?;
        Ok(to_yaml(&value))
    }

    /// Validates schema invariants, path normalization, wildcards, and limits.
    ///
    /// Returns `Ok(warnings)` when valid or `Err(errors)` listing all violations.
    pub fn validate(&self) -> Result<Vec<String>, Vec<String>> {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        if self.version != 1 {
            errors.push(format!(
                "unsupported policy version {} (expected 1)",
                self.version
            ));
        }

        for (label, paths) in [
            (
                "filesystem_policy.read_only",
                &self.filesystem_policy.read_only,
            ),
            (
                "filesystem_policy.read_write",
                &self.filesystem_policy.read_write,
            ),
            ("filesystem_policy.deny", &self.filesystem_policy.deny),
        ] {
            for p in paths {
                if !is_normalized_absolute_path(p) {
                    errors.push(format!(
                        "{label} path '{p}' must be a normalized absolute path without '..'"
                    ));
                }
            }
        }

        if !matches!(
            self.gvisor.linux_platform.as_str(),
            "systrap" | "kvm" | "ptrace"
        ) {
            errors.push(format!(
                "invalid gvisor.linux_platform '{}' (expected systrap, kvm, or ptrace)",
                self.gvisor.linux_platform
            ));
        }
        if self.gvisor.macos_platform != "hvf" {
            errors.push(format!(
                "invalid gvisor.macos_platform '{}' (expected hvf)",
                self.gvisor.macos_platform
            ));
        }
        if !matches!(self.gvisor.overlay.as_str(), "memory" | "self" | "none") {
            errors.push(format!(
                "invalid gvisor.overlay '{}' (expected memory, self, or none)",
                self.gvisor.overlay
            ));
        }

        if self.resources.cpus < 1 {
            errors.push("resources.cpus must be >= 1".to_string());
        }
        if self.resources.mem_mib < 64 {
            errors.push("resources.mem_mib must be >= 64".to_string());
        }
        if self.resources.pids_max < 16 {
            errors.push("resources.pids_max must be >= 16".to_string());
        }
        if self.resources.nofile < 64 {
            errors.push("resources.nofile must be >= 64".to_string());
        }

        if self.network_policies.is_empty() {
            warnings.push("network_policies is empty; all egress will be denied".to_string());
        }

        for (rule_key, rule) in &self.network_policies {
            if rule.endpoints.is_empty() {
                warnings.push(format!("network_policies.{rule_key} has no endpoints"));
            }
            for (idx, ep) in rule.endpoints.iter().enumerate() {
                if let Err(msg) = validate_host_pattern(&ep.host) {
                    errors.push(format!(
                        "network_policies.{rule_key}.endpoints[{idx}]: {msg}"
                    ));
                }
                if ep.port < 1 {
                    errors.push(format!(
                        "network_policies.{rule_key}.endpoints[{idx}]: port must be >= 1"
                    ));
                }
            }
            for (idx, bin) in rule.binaries.iter().enumerate() {
                if !is_normalized_absolute_path(&bin.path) {
                    errors.push(format!(
                        "network_policies.{rule_key}.binaries[{idx}] path '{}' must be a normalized absolute path without '..'",
                        bin.path
                    ));
                }
            }
        }

        if errors.is_empty() {
            Ok(warnings)
        } else {
            Err(errors)
        }
    }

    /// Evaluates whether an outbound TCP `CONNECT` request is allowed by policy.
    ///
    /// Checks host/port rules (including `*.domain.tld` wildcards and host-gateway
    /// aliases) and optionally enforces binary path allowlists with usr-merge parity.
    pub fn check_egress(
        &self,
        host: &str,
        port: u16,
        binary_path: Option<&str>,
        enforce_binary: bool,
    ) -> EgressCheckResult {
        let norm_host = normalize_host(host);
        if norm_host.is_empty() || port == 0 {
            return EgressCheckResult {
                allowed: false,
                matched_rule: None,
                allow_private: false,
                reason: "invalid_target".to_string(),
            };
        }

        let mut endpoint_matched_but_binary_denied = false;

        for (rule_key, rule) in &self.network_policies {
            let rule_label = rule
                .name
                .as_ref()
                .filter(|n| !n.is_empty())
                .cloned()
                .unwrap_or_else(|| rule_key.clone());

            for ep in &rule.endpoints {
                if ep.port == port && host_matches(&ep.host, &norm_host) {
                    if binary_matches(&rule.binaries, binary_path, enforce_binary) {
                        return EgressCheckResult {
                            allowed: true,
                            matched_rule: Some(rule_label),
                            allow_private: ep.allow_private,
                            reason: "allowed".to_string(),
                        };
                    }
                    endpoint_matched_but_binary_denied = true;
                }
            }
        }

        let reason = if endpoint_matched_but_binary_denied {
            "binary_not_allowed".to_string()
        } else {
            "no_matching_rule".to_string()
        };

        EgressCheckResult {
            allowed: false,
            matched_rule: None,
            allow_private: false,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_parse_and_validate_unmodified_openshell_policy() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openshell/config/openshell/agent-policy.yaml");
        let manifest = PolicyManifest::from_yaml_file(&path).expect("parse openshell policy");
        let warnings = manifest.validate().expect("validate openshell policy");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(manifest.version, 1);
        assert!(manifest.filesystem_policy.include_workdir);
        assert!(manifest.network_policies.contains_key("model_providers"));
        assert!(manifest.network_policies.contains_key("github"));

        let res = manifest.check_egress("api.anthropic.com", 443, Some("/usr/bin/curl"), true);
        assert!(res.allowed);
        assert_eq!(res.matched_rule.as_deref(), Some("model-providers"));

        // Verify usr-merge equivalence on /bin/curl -> /usr/bin/curl.
        let res_usr = manifest.check_egress("api.github.com", 443, Some("/bin/curl"), true);
        assert!(res_usr.allowed);

        // Unlisted binary denied when enforce_binary = true.
        let denied_bin = manifest.check_egress("api.github.com", 443, Some("/usr/bin/nc"), true);
        assert!(!denied_bin.allowed);
        assert_eq!(denied_bin.reason, "binary_not_allowed");
    }

    #[test]
    fn test_extra_openshell_fields_ignored_and_yaml_round_trip() {
        let raw = r#"
version: 1
network_policies:
  custom:
    name: custom-rule
    enforcement: enforce
    endpoints:
      - host: api.example.com
        port: 443
        protocol: rest
        access: read-only
        rules:
          - allow: GET /v1/*
    binaries:
      - path: /usr/bin/curl
"#;
        let parsed = PolicyManifest::from_yaml_str(raw).expect("parse with extra fields");
        parsed.validate().expect("validate");
        let serialized = parsed.to_yaml_string().expect("serialize");
        let reparsed = PolicyManifest::from_yaml_str(&serialized).expect("reparse");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn test_wildcard_host_gateway_and_binary_rules() {
        let raw = r#"
version: 1
network_policies:
  wild:
    endpoints:
      - host: "*.example.com"
        port: 443
      - host: host.openshell.internal
        port: 8080
        allow_private: true
    binaries:
      - path: /usr/bin/python3
"#;
        let p = PolicyManifest::from_yaml_str(raw).expect("parse");
        p.validate().expect("valid");

        // Wildcard matches subdomains (case-insensitive, optional trailing dot), not apex.
        assert!(
            p.check_egress("API.Example.COM.", 443, Some("/usr/bin/python3"), true)
                .allowed
        );
        assert!(
            p.check_egress("a.b.example.com", 443, Some("/bin/python3"), true)
                .allowed
        );
        assert!(
            !p.check_egress("example.com", 443, Some("/usr/bin/python3"), true)
                .allowed
        );
        assert!(
            !p.check_egress("badexample.com", 443, Some("/usr/bin/python3"), true)
                .allowed
        );

        // Host gateway alias equivalence.
        let gw = p.check_egress("host.gshell.internal", 8080, Some("/usr/bin/python3"), true);
        assert!(gw.allowed);
        assert!(gw.allow_private);

        // Unattributed or missing binary rejected when enforce_binary = true.
        assert!(!p.check_egress("api.example.com", 443, None, true).allowed);
        assert!(
            !p.check_egress("api.example.com", 443, Some("UNATTRIBUTED"), true)
                .allowed
        );
        assert!(
            !p.check_egress("api.example.com", 443, Some(""), true)
                .allowed
        );
        // Allowed when enforce_binary = false.
        assert!(p.check_egress("api.example.com", 443, None, false).allowed);
    }

    #[test]
    fn test_validation_rejects_bad_paths_wildcards_ports_and_limits() {
        let raw = r#"
version: 2
filesystem_policy:
  read_only:
    - relative/path
    - /etc/../shadow
resources:
  cpus: 0
  mem_mib: 32
  pids_max: 4
  nofile: 16
gvisor:
  linux_platform: qemu
  macos_platform: vz
  overlay: overlayfs
network_policies:
  bad:
    endpoints:
      - host: "*"
        port: 0
      - host: "foo*.example.com"
        port: 443
    binaries:
      - path: /usr/bin/../bin/curl
"#;
        let p = PolicyManifest::from_yaml_str(raw).expect("parse");
        let errs = p.validate().expect_err("should fail validation");
        assert!(errs.iter().any(|e| e.contains("version 2")));
        assert!(errs.iter().any(|e| e.contains("relative/path")));
        assert!(errs.iter().any(|e| e.contains("/etc/../shadow")));
        assert!(errs.iter().any(|e| e.contains("cpus")));
        assert!(errs.iter().any(|e| e.contains("mem_mib")));
        assert!(errs.iter().any(|e| e.contains("pids_max")));
        assert!(errs.iter().any(|e| e.contains("nofile")));
        assert!(errs.iter().any(|e| e.contains("linux_platform")));
        assert!(errs.iter().any(|e| e.contains("macos_platform")));
        assert!(errs.iter().any(|e| e.contains("overlay")));
        assert!(errs.iter().any(|e| e.contains("wildcard host '*'")));
        assert!(errs.iter().any(|e| e.contains("port must be >= 1")));
        assert!(errs.iter().any(|e| e.contains("foo*.example.com")));
        assert!(errs.iter().any(|e| e.contains("/usr/bin/../bin/curl")));
    }

    #[test]
    fn test_parse_and_validate_repo_gshell_agent_policy() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/gshell/agent-policy.yaml");
        let manifest = PolicyManifest::from_yaml_file(&path).expect("parse gshell policy");
        let warnings = manifest.validate().expect("validate gshell policy");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

        let searx = manifest.check_egress(
            "host.openshell.internal",
            18888,
            Some("/usr/bin/curl"),
            true,
        );
        assert!(searx.allowed);
        assert!(searx.allow_private);
    }
}
