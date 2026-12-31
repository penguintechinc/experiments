//! Core primitives for `gshell`, `gshelld`, and OCI/gVisor orchestration.
//!
//! Provides YAML parsing, SHA-256/HMAC-SHA256 cryptography, policy validation,
//! declarative tool catalogs, daemonless OCI rootfs extraction, runtime spec
//! compilation, L7/TLS-SNI/SSRF egress proxying, feature flags, and OTLP telemetry.

pub mod agent;
pub mod compiler;
pub mod crypto;
pub mod flags;
pub mod git_cred;
pub mod git_sign;
pub mod host_rootfs;
pub mod ipc;
pub mod kube_proxy;
pub mod landlock;
pub mod layering;
pub mod mcp_bridge;
pub mod mcp_isolation;
pub mod oci_pull;
pub mod orca_bot_proxy;
pub mod peer_cred;
pub mod plugin;
pub mod policy;
pub mod proxy;
pub mod secure_channel;
pub mod telemetry;
pub mod tls_sni;
pub mod tools;
pub mod vault;
pub mod yaml;
