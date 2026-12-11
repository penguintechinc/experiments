//! Seed migration inserting the `default` tenant, `default` team, `local`
//! user, 6 PenguinTech baseline `arch_rules`, and 2 baseline `doc_watches`.

use aa_protocol::enums::{DomainCode, RecordStatus, ScopeCode, SeverityCode};
use sea_orm::{DbBackend, Statement};
use sea_orm_migration::prelude::*;

use crate::{DEFAULT_TEAM_PUBLIC_ID, DEFAULT_TENANT_PUBLIC_ID, DEFAULT_USER_PUBLIC_ID};

/// Migration seeding baseline tenant, team, local user, rules, and doc watches.
#[derive(DeriveMigrationName)]
pub struct Migration;

struct BaselineRule {
    public_id: &'static str,
    code: &'static str,
    title: &'static str,
    description: &'static str,
    pattern_glob: &'static str,
    match_expression: &'static str,
    domain: DomainCode,
    severity: SeverityCode,
    blocking: bool,
    tags: &'static [&'static str],
}

const BASELINE_RULES: &[BaselineRule] = &[
    BaselineRule {
        public_id: "00000000-0000-4000-8000-000000000101",
        code: "PT-RUST-NO-REST",
        title: "Use Tonic gRPC for in-cluster Rust services",
        description: "In-cluster Rust services must expose Tonic gRPC only (no Actix, Rocket, or Warp REST endpoints; aa-server loopback WebUI bridge is the sole explicit exception).",
        pattern_glob: "**/*.rs",
        match_expression: r"\b(?:actix_web|rocket|warp)::",
        domain: DomainCode::Architecture,
        severity: SeverityCode::Error,
        blocking: false,
        tags: &["rust", "grpc", "architecture"],
    },
    BaselineRule {
        public_id: "00000000-0000-4000-8000-000000000102",
        code: "PT-RUST-NO-OPENSSL",
        title: "Disallow OpenSSL, native-tls, and ring dependencies",
        description: "Workspace TLS and cryptography must use rustls with aws-lc-rs and webpki-roots only; openssl, openssl-sys, native-tls, and ring are forbidden.",
        pattern_glob: "**/Cargo.toml",
        match_expression: r"(?m)^\s*(?:openssl|openssl-sys|native-tls|ring)\s*=",
        domain: DomainCode::Security,
        severity: SeverityCode::Critical,
        blocking: true,
        tags: &["rust", "tls", "security"],
    },
    BaselineRule {
        public_id: "00000000-0000-4000-8000-000000000103",
        code: "PT-RUST-NO-UNWRAP",
        title: "Disallow unwrap() and expect() in production Rust code",
        description: "Zero unwrap or expect calls outside #[cfg(test)] mod tests; propagate explicit errors with Result and ?.",
        pattern_glob: "**/*.rs",
        match_expression: r"\.(?:unwrap|expect)\(",
        domain: DomainCode::Architecture,
        severity: SeverityCode::Error,
        blocking: true,
        tags: &["rust", "reliability"],
    },
    BaselineRule {
        public_id: "00000000-0000-4000-8000-000000000104",
        code: "PT-DB-NO-AUTO-MIGRATE",
        title: "Forbid automatic schema migrations in server startup",
        description: "aa-server runs as least-privilege aa_app and must never invoke Migrator::up/fresh/install at startup; run ./scripts/migrate.sh as aa_migrate.",
        pattern_glob: "**/server/**/*.rs",
        match_expression: r"Migrator::(?:up|fresh|install|refresh)\b",
        domain: DomainCode::Operations,
        severity: SeverityCode::Critical,
        blocking: true,
        tags: &["database", "migrations", "security"],
    },
    BaselineRule {
        public_id: "00000000-0000-4000-8000-000000000105",
        code: "PT-CONTAINER-DIGEST",
        title: "Pin container base images by immutable SHA256 digest",
        description: "Every Dockerfile FROM instruction (except scratch) must pin an immutable @sha256: digest rather than mutable tags.",
        pattern_glob: "**/Dockerfile*",
        match_expression: r"(?im)^\s*FROM\s+(?:[a-z0-9._/-]+:[^\s@]+)\s*(?:AS\s+\S+)?\s*$",
        domain: DomainCode::Security,
        severity: SeverityCode::Error,
        blocking: true,
        tags: &["containers", "supply-chain", "security"],
    },
    BaselineRule {
        public_id: "00000000-0000-4000-8000-000000000106",
        code: "PT-NO-SILENT-FALLBACK",
        title: "Forbid masking gate failures with || true or || :",
        description: "Shell scripts, hooks, and CI gates must start with set -euo pipefail and fail loudly; never mask command failures with || true or || :.",
        pattern_glob: "**/*.{sh,yml,yaml}",
        match_expression: r"\|\|\s*(?:true|:)\b",
        domain: DomainCode::Testing,
        severity: SeverityCode::Error,
        blocking: true,
        tags: &["testing", "gates", "bash"],
    },
];

struct BaselineDocWatch {
    public_id: &'static str,
    title: &'static str,
    doc_path: &'static str,
    watched_code_globs: &'static [&'static str],
    expected_section: &'static str,
}

const BASELINE_DOC_WATCHES: &[BaselineDocWatch] = &[
    BaselineDocWatch {
        public_id: "00000000-0000-4000-8000-000000000201",
        title: "Crate workspace layout parity with README.md",
        doc_path: "README.md",
        watched_code_globs: &["crates/**"],
        expected_section: "## Architecture",
    },
    BaselineDocWatch {
        public_id: "00000000-0000-4000-8000-000000000202",
        title: "Protobuf & gRPC contract parity with docs/ARCHITECTURE.md",
        doc_path: "docs/ARCHITECTURE.md",
        watched_code_globs: &["proto/**"],
        expected_section: "## Two-Plane Protocol",
    },
];

fn format_json_string_array(items: &[&str]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('"');
        for ch in item.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                _ => out.push(ch),
            }
        }
        out.push('"');
    }
    out.push(']');
    out
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();
        let is_sqlite = backend == DbBackend::Sqlite;
        let active = RecordStatus::Active.as_i16();
        let tenant_scope = ScopeCode::Tenant.as_i16();
        let warn_sev = SeverityCode::Warning.as_i16();

        let tenant_sql = if is_sqlite {
            "INSERT INTO tenants (public_id, slug, status)
             VALUES ($1, 'default', $2)
             ON CONFLICT (slug) DO UPDATE SET status = excluded.status
             RETURNING id"
        } else {
            "INSERT INTO tenants (public_id, slug, status)
             VALUES ($1::uuid, 'default', $2)
             ON CONFLICT (slug) DO UPDATE SET status = EXCLUDED.status
             RETURNING id"
        };
        let tenant_row = db
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                tenant_sql,
                [DEFAULT_TENANT_PUBLIC_ID.into(), active.into()],
            ))
            .await?
            .ok_or_else(|| DbErr::Custom("failed to seed default tenant".to_string()))?;
        let tenant_id: i64 = tenant_row.try_get("", "id")?;

        let team_sql = if is_sqlite {
            "INSERT INTO teams (public_id, tenant_id, name, status)
             VALUES ($1, $2, 'default', $3)
             ON CONFLICT (public_id) DO NOTHING"
        } else {
            "INSERT INTO teams (public_id, tenant_id, name, status)
             VALUES ($1::uuid, $2, 'default', $3)
             ON CONFLICT (public_id) DO NOTHING"
        };
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            team_sql,
            [
                DEFAULT_TEAM_PUBLIC_ID.into(),
                tenant_id.into(),
                active.into(),
            ],
        ))
        .await?;

        let user_sql = if is_sqlite {
            "INSERT INTO users (public_id, tenant_id, external_sub, email, display_name)
             VALUES ($1, $2, 'local', NULL, 'Local User')
             ON CONFLICT (tenant_id, external_sub) DO NOTHING"
        } else {
            "INSERT INTO users (public_id, tenant_id, external_sub, email, display_name)
             VALUES ($1::uuid, $2, 'local', NULL, 'Local User')
             ON CONFLICT (tenant_id, external_sub) DO NOTHING"
        };
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            user_sql,
            [DEFAULT_USER_PUBLIC_ID.into(), tenant_id.into()],
        ))
        .await?;

        for rule in BASELINE_RULES {
            if is_sqlite {
                let tags_json = format_json_string_array(rule.tags);
                db.execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO arch_rules (
                        public_id, tenant_id, workspace_id, scope_code, domain_code,
                        severity_code, status_code, code, title, description,
                        pattern_glob, match_expression, blocking, tags
                    ) VALUES (
                        $1, $2, '', $3, $4,
                        $5, $6, $7, $8, $9,
                        $10, $11, $12, $13
                    )
                    ON CONFLICT (tenant_id, workspace_id, code) DO NOTHING",
                    [
                        rule.public_id.into(),
                        tenant_id.into(),
                        tenant_scope.into(),
                        rule.domain.as_i16().into(),
                        rule.severity.as_i16().into(),
                        active.into(),
                        rule.code.into(),
                        rule.title.into(),
                        rule.description.into(),
                        rule.pattern_glob.into(),
                        rule.match_expression.into(),
                        i32::from(rule.blocking).into(),
                        tags_json.into(),
                    ],
                ))
                .await?;
            } else {
                let tags: Vec<String> = rule.tags.iter().map(|t| (*t).to_string()).collect();
                db.execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO arch_rules (
                        public_id, tenant_id, workspace_id, scope_code, domain_code,
                        severity_code, status_code, code, title, description,
                        pattern_glob, match_expression, blocking, tags
                    ) VALUES (
                        $1::uuid, $2, '', $3, $4,
                        $5, $6, $7, $8, $9,
                        $10, $11, $12, $13
                    )
                    ON CONFLICT (tenant_id, workspace_id, code) DO NOTHING",
                    [
                        rule.public_id.into(),
                        tenant_id.into(),
                        tenant_scope.into(),
                        rule.domain.as_i16().into(),
                        rule.severity.as_i16().into(),
                        active.into(),
                        rule.code.into(),
                        rule.title.into(),
                        rule.description.into(),
                        rule.pattern_glob.into(),
                        rule.match_expression.into(),
                        rule.blocking.into(),
                        tags.into(),
                    ],
                ))
                .await?;
            }
        }

        for watch in BASELINE_DOC_WATCHES {
            if is_sqlite {
                let globs_json = format_json_string_array(watch.watched_code_globs);
                db.execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO doc_watches (
                        public_id, tenant_id, workspace_path, title, doc_path,
                        watched_code_globs, expected_section, severity_code, status_code
                    ) VALUES (
                        $1, $2, '', $3, $4,
                        $5, $6, $7, $8
                    )
                    ON CONFLICT (tenant_id, workspace_path, doc_path) DO NOTHING",
                    [
                        watch.public_id.into(),
                        tenant_id.into(),
                        watch.title.into(),
                        watch.doc_path.into(),
                        globs_json.into(),
                        watch.expected_section.into(),
                        warn_sev.into(),
                        active.into(),
                    ],
                ))
                .await?;
            } else {
                let globs: Vec<String> = watch
                    .watched_code_globs
                    .iter()
                    .map(|g| (*g).to_string())
                    .collect();
                db.execute_raw(Statement::from_sql_and_values(
                    backend,
                    "INSERT INTO doc_watches (
                        public_id, tenant_id, workspace_path, title, doc_path,
                        watched_code_globs, expected_section, severity_code, status_code
                    ) VALUES (
                        $1::uuid, $2, '', $3, $4,
                        $5, $6, $7, $8
                    )
                    ON CONFLICT (tenant_id, workspace_path, doc_path) DO NOTHING",
                    [
                        watch.public_id.into(),
                        tenant_id.into(),
                        watch.title.into(),
                        watch.doc_path.into(),
                        globs.into(),
                        watch.expected_section.into(),
                        warn_sev.into(),
                        active.into(),
                    ],
                ))
                .await?;
            }
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();
        let cast = if backend == DbBackend::Sqlite {
            "$1"
        } else {
            "$1::uuid"
        };
        for watch in BASELINE_DOC_WATCHES {
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                format!("DELETE FROM doc_watches WHERE public_id = {cast}"),
                [watch.public_id.into()],
            ))
            .await?;
        }
        for rule in BASELINE_RULES {
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                format!("DELETE FROM arch_rules WHERE public_id = {cast}"),
                [rule.public_id.into()],
            ))
            .await?;
        }
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            format!("DELETE FROM users WHERE public_id = {cast}"),
            [DEFAULT_USER_PUBLIC_ID.into()],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            format!("DELETE FROM teams WHERE public_id = {cast}"),
            [DEFAULT_TEAM_PUBLIC_ID.into()],
        ))
        .await?;
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            format!("DELETE FROM tenants WHERE public_id = {cast}"),
            [DEFAULT_TENANT_PUBLIC_ID.into()],
        ))
        .await?;
        Ok(())
    }
}
