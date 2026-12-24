//! Database connection pool initialization with `DB_TYPE` selection (defaulting to
//! embedded SQLite locally when unset), secret-safe error reporting, and exponential-backoff
//! startup retries.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use aa_protocol::sanitize::PiiSanitizer;
use metrics::{counter, histogram};
use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend};

use crate::error::{DbError, DbResult};

/// Supported database engine selector read from `DB_TYPE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DbEngine {
    /// Embedded SQLite with WAL + FTS5 + pure-Rust cosine search (default local mode).
    #[default]
    Sqlite,
    /// Legacy PostgreSQL 17 + `pgvector` backend (frozen / future support discontinued as
    /// Agentic Assistant migrates under WaddleAI; retained as-is for open-source backwards
    /// compatibility).
    Postgres,
}

impl DbEngine {
    /// Parses `DB_TYPE`, defaulting empty/unset to embedded SQLite and failing loudly
    /// on unsupported engines rather than silently falling back.
    pub fn parse(raw: Option<&str>) -> DbResult<Self> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Sqlite),
            Some(v) if v.eq_ignore_ascii_case("sqlite") || v.eq_ignore_ascii_case("sqlite3") => {
                Ok(Self::Sqlite)
            }
            Some(v)
                if v.eq_ignore_ascii_case("postgres") || v.eq_ignore_ascii_case("postgresql") =>
            {
                Ok(Self::Postgres)
            }
            Some(other) => Err(DbError::Config(format!(
                "unsupported DB_TYPE {other:?}; supported engines are `sqlite` and `postgres`"
            ))),
        }
    }
}

/// Configuration for creating a SeaORM database connection pool (`SQLite` or `PostgreSQL`).
#[derive(Clone)]
pub struct DbConfig {
    /// Target database engine (`DB_TYPE`).
    pub engine: DbEngine,
    /// Database DSN or SQLite path read from environment (redacted from `Debug` output).
    pub database_url: String,
    /// Maximum active pool connections.
    pub max_connections: u32,
    /// Minimum idle pool connections.
    pub min_connections: u32,
    /// TCP + TLS handshake timeout per connect attempt.
    pub connect_timeout: Duration,
    /// Pool checkout wait timeout.
    pub acquire_timeout: Duration,
    /// Maximum connection attempts during initial startup retry loop.
    pub max_retries: u32,
    /// Base backoff duration doubled on each failed connection attempt.
    pub initial_backoff: Duration,
    /// Optional PostgreSQL `search_path` override (comma-separated without spaces).
    pub schema_search_path: Option<String>,
}

impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("engine", &self.engine)
            .field("database_url", &"<redacted>")
            .field("max_connections", &self.max_connections)
            .field("min_connections", &self.min_connections)
            .field("connect_timeout", &self.connect_timeout)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("max_retries", &self.max_retries)
            .field("initial_backoff", &self.initial_backoff)
            .field("schema_search_path", &self.schema_search_path)
            .finish()
    }
}

impl DbConfig {
    /// Builds a [`DbConfig`] from a DSN string, auto-detecting `sqlite:` URLs.
    pub fn new(database_url: impl Into<String>) -> Self {
        let url = database_url.into();
        let engine = if url.trim().to_ascii_lowercase().starts_with("sqlite:") {
            DbEngine::Sqlite
        } else {
            DbEngine::Postgres
        };
        Self {
            engine,
            database_url: url,
            max_connections: if engine == DbEngine::Sqlite { 4 } else { 20 },
            min_connections: if engine == DbEngine::Sqlite { 1 } else { 2 },
            connect_timeout: Duration::from_secs(5),
            acquire_timeout: Duration::from_secs(5),
            max_retries: 5,
            initial_backoff: Duration::from_millis(250),
            schema_search_path: None,
        }
    }

    /// Returns the default local SQLite database URL (`~/.local/share/agentic-assistant/aa.db?mode=rwc`).
    pub fn default_local_sqlite_url() -> String {
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/share"))
            })
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/share"))
            })
            .unwrap_or_else(std::env::temp_dir);
        let db_path = base.join("agentic-assistant").join("aa.db");
        #[cfg(windows)]
        let path_str = db_path.display().to_string().replace('\\', "/");
        #[cfg(not(windows))]
        let path_str = db_path.display().to_string();
        format!("sqlite://{path_str}?mode=rwc")
    }

    /// Resolves a [`DbConfig`] from optional `DB_TYPE` and URL inputs.
    /// Defaults to local embedded SQLite when both are unset, auto-detects `postgres://` /
    /// `postgresql://` URLs when `DB_TYPE` is unset, and fails loudly on missing Postgres
    /// URLs or contradictory `DB_TYPE` vs URL combinations.
    pub fn resolve(
        raw_db_type: Option<&str>,
        raw_url: Option<&str>,
        database_url_env: &str,
    ) -> DbResult<Self> {
        let explicit_engine = raw_db_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|v| DbEngine::parse(Some(v)))
            .transpose()?;
        let trimmed_url = raw_url.map(str::trim).filter(|s| !s.is_empty());

        let (engine, normalized_url) = match (explicit_engine, trimmed_url) {
            (Some(DbEngine::Postgres), None) => {
                return Err(DbError::Config(format!(
                    "database URL environment variable {database_url_env} is not set (required when DB_TYPE=postgres)"
                )));
            }
            (None | Some(DbEngine::Sqlite), None) => {
                (DbEngine::Sqlite, Self::default_local_sqlite_url())
            }
            (Some(DbEngine::Postgres), Some(u)) => {
                if u.to_ascii_lowercase().starts_with("sqlite:") {
                    return Err(DbError::Config(format!(
                        "DB_TYPE=postgres conflicts with SQLite URL in {database_url_env}"
                    )));
                }
                let url = if u.contains("://") {
                    u.to_string()
                } else {
                    format!("postgres://{u}")
                };
                (DbEngine::Postgres, url)
            }
            (Some(DbEngine::Sqlite), Some(u)) => {
                let lower = u.to_ascii_lowercase();
                if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
                    return Err(DbError::Config(format!(
                        "DB_TYPE=sqlite conflicts with PostgreSQL URL in {database_url_env}"
                    )));
                }
                (DbEngine::Sqlite, normalize_sqlite_url(u))
            }
            (None, Some(u)) => {
                let lower = u.to_ascii_lowercase();
                if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
                    (DbEngine::Postgres, u.to_string())
                } else {
                    (DbEngine::Sqlite, normalize_sqlite_url(u))
                }
            }
        };

        let mut cfg = Self::new(normalized_url);
        cfg.engine = engine;
        Ok(cfg)
    }

    /// Reads `DB_TYPE` and the configured `database_url_env` variable from the process environment,
    /// defaulting to local embedded SQLite (`~/.local/share/agentic-assistant/aa.db?mode=rwc`)
    /// when both are unset.
    pub fn from_env(database_url_env: &str) -> DbResult<Self> {
        let raw_db_type = std::env::var("DB_TYPE").ok();
        let raw_url = std::env::var(database_url_env).ok();
        Self::resolve(raw_db_type.as_deref(), raw_url.as_deref(), database_url_env)
    }
}

fn normalize_sqlite_url(trimmed: &str) -> String {
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("sqlite:") {
        trimmed.to_string()
    } else if trimmed == ":memory:" {
        "sqlite::memory:".to_string()
    } else if trimmed.contains('?') {
        format!("sqlite://{trimmed}")
    } else {
        format!("sqlite://{trimmed}?mode=rwc")
    }
}

/// Connects to the configured database (SQLite or PostgreSQL) using exponential backoff
/// and validates connectivity with `ping()` without running automatic schema migrations.
#[tracing::instrument(name = "aa_db.connect_pool", skip(config))]
pub async fn connect_pool(config: &DbConfig) -> DbResult<DatabaseConnection> {
    if config.database_url.trim().is_empty() {
        return Err(DbError::Config(
            "database_url must not be empty".to_string(),
        ));
    }

    let attempts = config.max_retries.max(1);
    let mut backoff = config.initial_backoff.max(Duration::from_millis(10));
    let max_backoff = Duration::from_secs(8);
    let sanitizer = PiiSanitizer::new();

    if config.engine == DbEngine::Sqlite {
        ensure_sqlite_parent_dir(&config.database_url)?;
    }

    for attempt in 1..=attempts {
        let start = Instant::now();
        let mut opts = ConnectOptions::new(config.database_url.clone());
        let max_conns = if config.engine == DbEngine::Sqlite {
            config.max_connections.clamp(1, 4)
        } else {
            config.max_connections
        };
        opts.max_connections(max_conns)
            .min_connections(config.min_connections.min(max_conns))
            .connect_timeout(config.connect_timeout)
            .acquire_timeout(config.acquire_timeout)
            .sqlx_logging(false);
        if config.engine == DbEngine::Postgres
            && let Some(ref search_path) = config.schema_search_path
        {
            opts.set_schema_search_path(search_path.clone());
        }

        match Database::connect(opts).await {
            Ok(conn) => match conn.ping().await {
                Ok(()) => {
                    if conn.get_database_backend() == DbBackend::Sqlite {
                        for pragma in [
                            "PRAGMA journal_mode = WAL;",
                            "PRAGMA synchronous = NORMAL;",
                            "PRAGMA foreign_keys = ON;",
                            "PRAGMA busy_timeout = 5000;",
                        ] {
                            conn.execute_unprepared(pragma)
                                .await
                                .map_err(DbError::from_db_err)?;
                        }
                    }
                    if config.engine == DbEngine::Postgres {
                        tracing::warn!(
                            engine = ?config.engine,
                            "PostgreSQL/pgvector backend is frozen and future support is discontinued (retained as-is for open-source backwards compatibility); use embedded SQLite locally or WaddleAI for team deployments"
                        );
                    }
                    histogram!("aa_db_connect_seconds").record(start.elapsed().as_secs_f64());
                    counter!("aa_db_connect_total", "status" => "ok").increment(1);
                    tracing::info!(
                        attempt,
                        engine = ?config.engine,
                        max_connections = max_conns,
                        "connected to database pool"
                    );
                    return Ok(conn);
                }
                Err(err) => {
                    let clean_err = sanitizer.sanitize_text(&err.to_string()).into_owned();
                    counter!("aa_db_connect_total", "status" => "ping_failed").increment(1);
                    tracing::warn!(
                        attempt,
                        max_attempts = attempts,
                        engine = ?config.engine,
                        error = %clean_err,
                        "database pool ping failed"
                    );
                    if attempt == attempts {
                        return Err(DbError::ConnectionExhausted {
                            attempts,
                            reason: clean_err,
                        });
                    }
                }
            },
            Err(err) => {
                let clean_err = sanitizer.sanitize_text(&err.to_string()).into_owned();
                counter!("aa_db_connect_total", "status" => "connect_failed").increment(1);
                tracing::warn!(
                    attempt,
                    max_attempts = attempts,
                    engine = ?config.engine,
                    error = %clean_err,
                    "database connect attempt failed"
                );
                if attempt == attempts {
                    return Err(DbError::ConnectionExhausted {
                        attempts,
                        reason: clean_err,
                    });
                }
            }
        }

        tokio::time::sleep(backoff).await;
        backoff = (backoff.saturating_mul(2)).min(max_backoff);
    }

    Err(DbError::ConnectionExhausted {
        attempts,
        reason: "connection retry loop exited unexpectedly".to_string(),
    })
}

fn ensure_sqlite_parent_dir(database_url: &str) -> DbResult<()> {
    let stripped = database_url
        .trim()
        .strip_prefix("sqlite://")
        .or_else(|| database_url.trim().strip_prefix("sqlite:"))
        .unwrap_or(database_url.trim());
    let path_part = stripped.split('?').next().unwrap_or("");
    if path_part.is_empty() || path_part == ":memory:" {
        return Ok(());
    }
    let path = PathBuf::from(path_part);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent).map_err(|err| {
            DbError::Config(format!(
                "failed to create SQLite data directory {}: {err}",
                parent.display()
            ))
        })?;
    }
    Ok(())
}
