//! Authenticated identity representation and OIDC scope-only authorization helpers.

use std::collections::BTreeSet;

use aa_protocol::config::AuthMode;
use aa_protocol::proto::RequestContext;
use uuid::Uuid;

use crate::error::AuthError;

/// OIDC scope granting read access to assistant resources.
pub const SCOPE_ASSISTANT_READ: &str = "assistant:read";

/// OIDC scope granting write access to assistant resources.
pub const SCOPE_ASSISTANT_WRITE: &str = "assistant:write";

/// OIDC scope granting administrative write access to Tenant-scoped rules.
pub const SCOPE_RULES_ADMIN: &str = "rules:admin";

/// Verified caller identity extracted from either local socket trust or an OIDC JWT.
/// Authorization checks inspect `scopes` exclusively; `audit_roles` is display-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedIdentity {
    /// Active authentication mode (`Local` or `Oidc`).
    pub auth_mode: AuthMode,
    /// Mandatory tenant UUID (`tenants.public_id`) enforced at every DB boundary.
    pub tenant_public_id: Uuid,
    /// Stable OIDC `sub` claim (or `"local"` in local mode).
    pub subject: String,
    /// Team UUIDs or names asserted in the token `teams` claim.
    pub teams: Vec<String>,
    /// Normalized OIDC scopes (`resource:action`) governing all authorization checks.
    pub scopes: BTreeSet<String>,
    /// Display/audit-only roles from JWT `roles` claim (never used for authorization).
    pub audit_roles: Vec<String>,
    /// Optional email claim used solely for `users` table synchronization.
    pub email: Option<String>,
    /// Optional display name claim used solely for `users` table synchronization.
    pub display_name: Option<String>,
}

impl AuthenticatedIdentity {
    /// Returns `true` when `scopes` permits `required` (`resource:action`),
    /// supporting `*:action`, `resource:admin`, and `*:admin` wildcard bundles.
    pub fn has_scope(&self, required: &str) -> bool {
        if self.scopes.contains(required) || self.scopes.contains("*:admin") {
            return true;
        }
        if let Some((resource, action)) = required.split_once(':') {
            let wildcard_action = format!("*:{action}");
            let resource_admin = format!("{resource}:admin");
            return self.scopes.contains(&wildcard_action) || self.scopes.contains(&resource_admin);
        }
        false
    }

    /// Returns `true` when the caller holds `assistant:read` or `*:read`.
    pub fn can_read(&self) -> bool {
        self.has_scope(SCOPE_ASSISTANT_READ)
    }

    /// Returns `true` when the caller holds `assistant:write` or `*:write`.
    pub fn can_write(&self) -> bool {
        self.has_scope(SCOPE_ASSISTANT_WRITE)
    }

    /// Returns `true` when the caller holds `rules:admin` or `*:admin`.
    pub fn can_admin_rules(&self) -> bool {
        self.has_scope(SCOPE_RULES_ADMIN)
    }

    /// Fails loudly with [`AuthError::InsufficientScope`] if `required` is absent.
    pub fn require_scope(&self, required: &str) -> Result<(), AuthError> {
        if self.has_scope(required) {
            Ok(())
        } else {
            Err(AuthError::InsufficientScope {
                required: required.to_string(),
            })
        }
    }

    /// Verifies that an optional request-supplied tenant ID matches the verified
    /// JWT `tenant` claim, rejecting cross-tenant attempts immediately.
    pub fn verify_tenant_match(&self, requested_tenant: Option<&str>) -> Result<(), AuthError> {
        let Some(raw) = requested_tenant.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let parsed = Uuid::parse_str(raw).map_err(|_| {
            AuthError::TenantMismatch(format!("request tenant_id {raw:?} is not a valid UUID"))
        })?;
        if parsed != self.tenant_public_id {
            return Err(AuthError::TenantMismatch(format!(
                "request tenant {parsed} does not match token tenant {}",
                self.tenant_public_id
            )));
        }
        Ok(())
    }

    /// Validates an optional `assistant.v1.RequestContext` against this identity's
    /// verified tenant boundary.
    pub fn verify_request_context(&self, ctx: Option<&RequestContext>) -> Result<(), AuthError> {
        if let Some(c) = ctx {
            self.verify_tenant_match(Some(&c.tenant_id))?;
        }
        Ok(())
    }
}
