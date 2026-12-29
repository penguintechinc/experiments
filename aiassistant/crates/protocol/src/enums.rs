//! Strongly-typed `SMALLINT` (`i16`) domain enums shared across PostgreSQL
//! storage, gRPC payloads, and configuration files to avoid stringly-typed drift.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Error returned when converting an unknown `i16`/`i32` code or string label
/// into a strongly-typed protocol enum.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnumParseError {
    /// Numeric enum code did not match any known variant.
    #[error("unknown {enum_name} numeric code: {value}")]
    UnknownCode {
        /// Name of the target enum type.
        enum_name: &'static str,
        /// Unrecognized numeric discriminant.
        value: i64,
    },
    /// String label did not match any known variant.
    #[error("unknown {enum_name} string value: {value:?}")]
    UnknownLabel {
        /// Name of the target enum type.
        enum_name: &'static str,
        /// Unrecognized string label.
        value: String,
    },
}

macro_rules! define_i16_enum {
    (
        $(#[$enum_meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $variant:ident = $code:expr => $label:expr
            ),+ $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        #[repr(i16)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $(
                $(#[$var_meta])*
                $variant = $code,
            )+
        }

        impl $name {
            /// Slice of all defined variants in canonical discriminant order.
            pub const ALL: &'static [Self] = &[
                $(Self::$variant,)+
            ];

            /// Returns the stable `SMALLINT` (`i16`) database and wire code.
            pub const fn as_i16(self) -> i16 {
                self as i16
            }

            /// Returns the wire code widened to `i32` for protobuf fields.
            pub const fn as_i32(self) -> i32 {
                self as i32
            }

            /// Returns the canonical snake_case string label for display and logs.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $label,)+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl From<$name> for i16 {
            fn from(value: $name) -> Self {
                value.as_i16()
            }
        }

        impl From<$name> for i32 {
            fn from(value: $name) -> Self {
                value.as_i32()
            }
        }

        impl TryFrom<i16> for $name {
            type Error = EnumParseError;

            fn try_from(value: i16) -> Result<Self, EnumParseError> {
                match value {
                    $($code => Ok(Self::$variant),)+
                    _ => Err(EnumParseError::UnknownCode {
                        enum_name: stringify!($name),
                        value: i64::from(value),
                    }),
                }
            }
        }

        impl TryFrom<i32> for $name {
            type Error = EnumParseError;

            fn try_from(value: i32) -> Result<Self, EnumParseError> {
                let code = i16::try_from(value).map_err(|_| EnumParseError::UnknownCode {
                    enum_name: stringify!($name),
                    value: i64::from(value),
                })?;
                Self::try_from(code)
            }
        }

        impl FromStr for $name {
            type Err = EnumParseError;

            fn from_str(raw: &str) -> Result<Self, Self::Err> {
                let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
                match normalized.as_str() {
                    $($label => Ok(Self::$variant),)+
                    _ => Err(EnumParseError::UnknownLabel {
                        enum_name: stringify!($name),
                        value: raw.to_string(),
                    }),
                }
            }
        }
    };
}

define_i16_enum! {
    /// Visibility and storage scope boundary for memories, notes, rules, and packages.
    pub enum ScopeCode {
        /// Global operator scope (`system` tenant only).
        Global = 1 => "global",
        /// Tenant-wide isolated scope.
        Tenant = 2 => "tenant",
        /// Team / organizational unit scope inside a tenant.
        Team = 3 => "team",
        /// Single repository / workspace scope.
        Workspace = 4 => "workspace",
        /// Individual user scope inside a tenant.
        User = 5 => "user",
        /// Ephemeral single-session scope.
        Session = 6 => "session",
    }
}

define_i16_enum! {
    /// Functional domain classification separating EA, TPM, and cross-cutting concerns.
    pub enum DomainCode {
        /// Cross-cutting workspace context.
        General = 1 => "general",
        /// Executive Assistant coordination (activity, tasks, notes, handoffs).
        Ea = 2 => "ea",
        /// Technical Program Manager / Architect (rules, diagnostics, doc watches).
        Tpm = 3 => "tpm",
        /// Software architecture and service boundaries.
        Architecture = 4 => "architecture",
        /// Security, auth, secrets, and compliance posture.
        Security = 5 => "security",
        /// Technical and user-facing documentation parity.
        Documentation = 6 => "documentation",
        /// Test suites, smoke validation, and regression coverage.
        Testing = 7 => "testing",
        /// Build, CI/CD, and runtime operations.
        Operations = 8 => "operations",
        /// Developer / codebase structure, libraries, and top-level architecture graph.
        Dev = 9 => "dev",
    }
}

define_i16_enum! {
    /// Lifecycle state for persisted memories, notes, rules, doc watches, and handoffs.
    pub enum RecordStatus {
        /// Currently active and eligible for recall/evaluation.
        Active = 1 => "active",
        /// Archived from active recall while preserved for audit history.
        Archived = 2 => "archived",
        /// Draft item not yet promoted to active use.
        Draft = 3 => "draft",
        /// Superseded or deprecated item retained for traceability.
        Deprecated = 4 => "deprecated",
        /// Soft-deleted record excluded from queries.
        Deleted = 5 => "deleted",
    }
}

define_i16_enum! {
    /// Workflow state for Kanban and EA/TPM coordination tasks.
    pub enum TaskStatusCode {
        /// Queued for future prioritization.
        Backlog = 1 => "backlog",
        /// Ready to be picked up.
        Todo = 2 => "todo",
        /// Actively being worked on in a pane or session.
        InProgress = 3 => "in_progress",
        /// Waiting on an external dependency or decision.
        Blocked = 4 => "blocked",
        /// Awaiting verification or peer review.
        InReview = 5 => "in_review",
        /// Completed and verified.
        Done = 6 => "done",
        /// Explicitly cancelled without completion.
        Cancelled = 7 => "cancelled",
    }
}

define_i16_enum! {
    /// Urgency and scheduling priority for tasks and action items.
    pub enum PriorityCode {
        /// Opportunistic work when bandwidth allows.
        Low = 1 => "low",
        /// Standard day-to-day priority.
        Medium = 2 => "medium",
        /// High-priority work blocking current milestone progress.
        High = 3 => "high",
        /// Urgent production or security blocker.
        Critical = 4 => "critical",
    }
}

define_i16_enum! {
    /// Classification of structured notes captured during work.
    pub enum NoteKindCode {
        /// Architectural or product decision record.
        Decision = 1 => "decision",
        /// Working background context for a feature or repo.
        Context = 2 => "context",
        /// Meeting or review summary note.
        Meeting = 3 => "meeting",
        /// Session/pane handoff note.
        Handoff = 4 => "handoff",
        /// Risk or operational warning note.
        Warning = 5 => "warning",
        /// Reference pointer or runbook link.
        Reference = 6 => "reference",
    }
}

define_i16_enum! {
    /// Publication lifecycle state for distilled skill packages.
    pub enum PackageStatusCode {
        /// Newly distilled candidate pending validation.
        Candidate = 1 => "candidate",
        /// Staged for canary evaluation in selected workspaces.
        Staging = 2 => "staging",
        /// Approved and actively distributed to matching workspaces.
        Published = 3 => "published",
        /// Replaced by a newer package version.
        Deprecated = 4 => "deprecated",
        /// Withdrawn due to inaccuracy or policy violation.
        Revoked = 5 => "revoked",
    }
}

define_i16_enum! {
    /// Category of distilled lesson extracted from workspace signals.
    pub enum LessonKindCode {
        /// Project or org coding/style convention.
        Convention = 1 => "convention",
        /// Recurring failure mode or anti-pattern to avoid.
        AntiPattern = 2 => "anti_pattern",
        /// Structural boundary or design constraint.
        Architecture = 3 => "architecture",
        /// Root-cause debugging heuristic or fix pattern.
        Debugging = 4 => "debugging",
        /// Tooling, build, or operational workflow pattern.
        Workflow = 5 => "workflow",
        /// Security hygiene or hardening requirement.
        Security = 6 => "security",
        /// User or team collaboration preference.
        Preference = 7 => "preference",
    }
}

define_i16_enum! {
    /// Diagnostic and governance enforcement severity level.
    pub enum SeverityCode {
        /// Subtle suggestion rendered as an editor hint.
        Hint = 1 => "hint",
        /// Informational diagnostic or recall notice.
        Info = 2 => "info",
        /// Non-blocking warning surfaced in editor or hook output.
        Warning = 3 => "warning",
        /// Error diagnostic requiring remediation before completion.
        Error = 4 => "error",
        /// Hard policy block preventing hook/stop completion.
        Critical = 5 => "critical",
    }
}

define_i16_enum! {
    /// Originator classification for intra-repo forum posts and direct messages.
    pub enum AuthorKindCode {
        /// Primary agent session.
        Agent = 1 => "agent",
        /// Child subagent or swarm worker session.
        Subagent = 2 => "subagent",
        /// Human operator injecting guidance or directives.
        Operator = 3 => "operator",
        /// Automated sidecar or lifecycle system event.
        System = 4 => "system",
    }
}

define_i16_enum! {
    /// Semantic category for posts published to an intra-repo forum topic.
    pub enum ForumPostKindCode {
        /// Progress update or status report.
        Update = 1 => "update",
        /// Question seeking input from peers or operators.
        Question = 2 => "question",
        /// Architectural, scoping, or implementation decision.
        Decision = 3 => "decision",
        /// Blocker or risk requiring attention.
        Blocker = 4 => "blocker",
        /// Shared repository context or note.
        Context = 5 => "context",
        /// Implementation or coordination plan.
        Plan = 6 => "plan",
        /// Operator-injected directive pinned or prioritized for agents.
        OperatorDirective = 7 => "operator_directive",
        /// Subagent or peer handoff summary.
        Handoff = 8 => "handoff",
    }
}

define_i16_enum! {
    /// Review status for candidate rule proposals produced by distillation.
    pub enum ProposalStatusCode {
        /// Awaiting human or maintainer review.
        Pending = 1 => "pending",
        /// Accepted for rule creation.
        Approved = 2 => "approved",
        /// Declined and excluded from future re-proposal.
        Rejected = 3 => "rejected",
        /// Promoted into an active RuleRecord.
        Applied = 4 => "applied",
        /// Replaced by a newer proposal covering the same pattern.
        Superseded = 5 => "superseded",
    }
}

define_i16_enum! {
    /// Supported AI coding harness / client integrations.
    pub enum HarnessKind {
        /// Anthropic Claude Code CLI/IDE harness.
        ClaudeCode = 1 => "claude_code",
        /// Google Gemini CLI / Antigravity harness.
        GeminiCli = 2 => "gemini_cli",
        /// OpenAI Codex CLI harness.
        Codex = 3 => "codex",
        /// OpenCode terminal harness.
        OpenCode = 4 => "opencode",
        /// Cursor IDE agent/LSP harness.
        Cursor = 5 => "cursor",
        /// Windsurf IDE harness.
        Windsurf = 6 => "windsurf",
        /// Zed editor LSP/MCP harness.
        Zed = 7 => "zed",
        /// VS Code LSP/MCP extension harness.
        VsCode = 8 => "vs_code",
        /// Generic MCP / CLI wrapper client.
        GenericMcp = 9 => "generic_mcp",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_enum_roundtrip<T>(variants: &[T])
    where
        T: Copy
            + Eq
            + fmt::Debug
            + fmt::Display
            + FromStr<Err = EnumParseError>
            + TryFrom<i16, Error = EnumParseError>
            + TryFrom<i32, Error = EnumParseError>
            + Into<i16>
            + Into<i32>
            + Serialize
            + for<'de> Deserialize<'de>,
    {
        for &variant in variants {
            let code_i16: i16 = variant.into();
            let code_i32: i32 = variant.into();
            assert_eq!(i32::from(code_i16), code_i32);
            assert_eq!(T::try_from(code_i16).unwrap(), variant);
            assert_eq!(T::try_from(code_i32).unwrap(), variant);

            let label = variant.to_string();
            assert_eq!(T::from_str(&label).unwrap(), variant);
            assert_eq!(T::from_str(&label.to_ascii_uppercase()).unwrap(), variant);
            let hyphenated = label.replace('_', "-");
            assert_eq!(T::from_str(&hyphenated).unwrap(), variant);

            let json = serde_json::to_string(&variant).unwrap();
            let decoded: T = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, variant);
        }

        assert!(T::try_from(0_i16).is_err());
        assert!(T::try_from(999_i16).is_err());
        assert!(T::try_from(i32::MAX).is_err());
        assert!(T::from_str("nonexistent_variant").is_err());
    }

    #[test]
    fn all_protocol_enums_roundtrip_cleanly() {
        assert_enum_roundtrip(ScopeCode::ALL);
        assert_enum_roundtrip(DomainCode::ALL);
        assert_enum_roundtrip(RecordStatus::ALL);
        assert_enum_roundtrip(TaskStatusCode::ALL);
        assert_enum_roundtrip(PriorityCode::ALL);
        assert_enum_roundtrip(NoteKindCode::ALL);
        assert_enum_roundtrip(PackageStatusCode::ALL);
        assert_enum_roundtrip(LessonKindCode::ALL);
        assert_enum_roundtrip(SeverityCode::ALL);
        assert_enum_roundtrip(ProposalStatusCode::ALL);
        assert_enum_roundtrip(HarnessKind::ALL);
        assert_enum_roundtrip(AuthorKindCode::ALL);
        assert_enum_roundtrip(ForumPostKindCode::ALL);
    }

    #[test]
    fn enum_discriminants_are_unique_and_non_zero() {
        for scope in ScopeCode::ALL {
            assert!(scope.as_i16() > 0);
        }
        assert_eq!(HarnessKind::ClaudeCode.as_i16(), 1);
        assert_eq!(HarnessKind::GenericMcp.as_i16(), 9);
    }
}
