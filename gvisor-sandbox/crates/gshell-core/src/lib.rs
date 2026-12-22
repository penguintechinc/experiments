//! Core primitives for `gshell`, `gshelld`, and OCI/gVisor orchestration.
//!
//! Provides YAML parsing, SHA-256/HMAC-SHA256 cryptography, policy validation,
//! declarative tool catalogs, daemonless OCI rootfs extraction, runtime spec
//! compilation, L7/TLS-SNI/SSRF egress proxying, feature flags, and OTLP telemetry.

pub mod compiler;
pub mod crypto;
pub mod flags;
pub mod ipc;
pub mod oci_pull;
pub mod policy;
pub mod proxy;
pub mod telemetry;
pub mod tls_sni;
pub mod tools;
pub mod yaml;
