//! JWT claim decoding, delegated scope diagnostics, and 403 Graph permission error guidance
//! backed by [`bitefoundry_auth`].

use bitefoundry_auth::{decode_jwt_claims_unverified, looks_like_graph_403, strip_bearer_prefix};
use serde::{Deserialize, Serialize};

use super::{StoredTokens, CONSUMER_MSA_TENANT_ID, INSUFFICIENT_PERMISSIONS_PREFIX};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScopeDiagnostics {
    pub scopes: Vec<String>,
    pub roles: Vec<String>,
    pub has_scope_claims: bool,
    pub can_read_notes: bool,
    pub can_write_notes: bool,
    pub can_create_notes: bool,
    pub can_read_groups: bool,
    pub warnings: Vec<String>,
}

pub(crate) fn is_consumer_msa_tenant(tenant_id: &str) -> bool {
    let trimmed = tenant_id.trim();
    trimmed.eq_ignore_ascii_case("consumers")
        || trimmed.eq_ignore_ascii_case(CONSUMER_MSA_TENANT_ID)
}

pub(crate) fn is_consumer_or_common_tenant(tenant_id: &str) -> bool {
    let trimmed = tenant_id.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("common") || is_consumer_msa_tenant(trimmed)
}

pub(crate) fn is_consumer_msa_token(tok: &StoredTokens) -> bool {
    if is_consumer_msa_tenant(&tok.tenant_id) {
        return true;
    }
    if let Some(claims) = decode_jwt_claims_unverified(&tok.access_token) {
        if let Some(ref tid) = claims.tid {
            if is_consumer_msa_tenant(tid) {
                return true;
            }
        }
    }
    false
}

pub(super) fn is_scope_consent_or_invalid_scope_error(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("aadsts65001")
        || msg.contains("aadsts70011")
        || msg.contains("invalid_scope")
        || msg.contains("consent_required")
}

pub(super) fn token_has_onenote_scopes(token: &str) -> bool {
    let Some(claims) = decode_jwt_claims_unverified(token) else {
        return false;
    };
    claims
        .scp
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_onenote_scope_name(s))
}

pub(super) fn token_is_onenote_eligible_or_opaque(token: &str) -> bool {
    let Some(claims) = decode_jwt_claims_unverified(token) else {
        return true;
    };
    if claims.scp.is_empty() && claims.roles.is_empty() {
        return true;
    }
    claims
        .scp
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_onenote_scope_name(s))
}

fn is_onenote_scope_name(scope: &str) -> bool {
    scope.trim().to_ascii_lowercase().starts_with("notes.")
}

/// Inspects JWT `scp` / `roles` claims on an access token to detect missing OneNote Graph permissions.
pub fn diagnose_access_token_scopes(access_token: &str) -> TokenScopeDiagnostics {
    let Some(claims) = decode_jwt_claims_unverified(access_token) else {
        return TokenScopeDiagnostics::default();
    };
    let has_scope_claims = !claims.scp.is_empty() || !claims.roles.is_empty();
    let can_read_notes = claims.has_any_scope(&[
        "Notes.Read",
        "Notes.ReadWrite",
        "Notes.Read.All",
        "Notes.ReadWrite.All",
        "Notes.ReadWrite.CreatedByApp",
    ]);
    let can_write_notes = claims.has_any_scope(&[
        "Notes.ReadWrite",
        "Notes.ReadWrite.All",
        "Notes.ReadWrite.CreatedByApp",
    ]);
    let can_create_notes = can_write_notes || claims.has_scope("Notes.Create");
    let can_read_groups = claims.has_any_scope(&[
        "Group.Read.All",
        "Group.ReadWrite.All",
        "Team.ReadBasic.All",
    ]);

    let mut warnings = Vec::new();
    if has_scope_claims {
        if !can_read_notes {
            warnings.push(
                "Current token lacks `Notes.Read` or `Notes.ReadWrite`; reading OneNote notebooks, sections, and pages may be denied.".to_string(),
            );
        }
        if !can_write_notes {
            warnings.push(
                "Current token lacks `Notes.ReadWrite`; updating blocks, toggling checkboxes, or deleting OneNote pages may be denied.".to_string(),
            );
        }
        if !can_create_notes {
            warnings.push(
                "Current token lacks `Notes.Create` or `Notes.ReadWrite`; creating notebooks, sections, or pages may be denied.".to_string(),
            );
        }
    }

    TokenScopeDiagnostics {
        scopes: claims.scp,
        roles: claims.roles,
        has_scope_claims,
        can_read_notes,
        can_write_notes,
        can_create_notes,
        can_read_groups,
        warnings,
    }
}

/// Converts a raw Graph 403 / insufficient-privileges error into an actionable English explanation with OneNote scope context.
pub fn explain_graph_permission_error(err_msg: &str, access_token: Option<&str>) -> Option<String> {
    if !looks_like_graph_403(err_msg) {
        return None;
    }
    if let Some(tok) = access_token {
        let diag = diagnose_access_token_scopes(tok);
        let full_lower = err_msg.to_ascii_lowercase();
        let targeted = if full_lower.contains("(patch ") || full_lower.contains("(delete ") {
            (!diag.can_write_notes).then(|| {
                "Current token lacks `Notes.ReadWrite`; updating or deleting OneNote pages may be denied."
                    .to_string()
            })
        } else if full_lower.contains("(post ") {
            (!diag.can_create_notes).then(|| {
                "Current token lacks `Notes.Create` or `Notes.ReadWrite`; creating OneNote notebooks, sections, or pages may be denied."
                    .to_string()
            })
        } else if full_lower.contains("/onenote") {
            (!diag.can_read_notes).then(|| {
                "Current token lacks `Notes.Read` or `Notes.ReadWrite`; reading OneNote notebooks, sections, and pages may be denied."
                    .to_string()
            })
        } else {
            None
        };
        if let Some(msg) = targeted.or_else(|| diag.warnings.into_iter().next()) {
            return Some(format!("{INSUFFICIENT_PERMISSIONS_PREFIX} {msg}"));
        }
    }
    Some(format!(
        "{INSUFFICIENT_PERMISSIONS_PREFIX} current token lacks required OneNote scopes (`Notes.Read`, `Notes.ReadWrite`, `Notes.Create`) or access to this resource is restricted."
    ))
}

pub(super) fn stored_tokens_from_jwt(
    raw_token: &str,
    refresh_token: Option<String>,
    expires_at_override: Option<i64>,
    fallback_client_id: &str,
    fallback_tenant_id: &str,
    auth_mode: &str,
) -> StoredTokens {
    let token = strip_bearer_prefix(raw_token).to_string();
    let claims = decode_jwt_claims_unverified(&token).unwrap_or_default();
    let expires_at = expires_at_override
        .or(claims.exp)
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    StoredTokens {
        access_token: token,
        refresh_token,
        expires_at,
        client_id: claims
            .appid
            .unwrap_or_else(|| fallback_client_id.to_string()),
        tenant_id: claims.tid.unwrap_or_else(|| fallback_tenant_id.to_string()),
        user_id: claims.oid.or(claims.sub),
        user_display_name: claims.name,
        user_email: claims.upn.or(claims.preferred_username).or(claims.email),
        auth_mode: auth_mode.to_string(),
    }
}
