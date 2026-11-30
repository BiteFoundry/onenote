//! OAuth 2.0 login flows (PKCE browser loopback, Device Code, Client Credentials)
//! delegated to [`bitefoundry_auth::M365AuthManager`].

use anyhow::Result;
use bitefoundry_auth::{strip_bearer_prefix, M365LoginOptions};

use super::external::env_client_secret;
use super::jwt::{is_scope_consent_or_invalid_scope_error, stored_tokens_from_jwt};
use super::{AuthManager, LoginOptions, StoredTokens, DEFAULT_SCOPES};

impl AuthManager {
    pub async fn login(&self, opts: &LoginOptions) -> Result<StoredTokens> {
        let client_id = opts
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.client_id)
            .to_string();
        let tenant_id = opts
            .tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.tenant_id)
            .to_string();

        // 1. Direct Access Token
        if let Some(raw_token) = opts
            .access_token
            .as_deref()
            .map(strip_bearer_prefix)
            .filter(|s| !s.is_empty())
        {
            let mut stored = stored_tokens_from_jwt(
                raw_token,
                None,
                None,
                &client_id,
                &tenant_id,
                "access_token",
            );
            if opts
                .client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                stored.client_id = client_id;
            }
            if opts
                .tenant_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                stored.tenant_id = tenant_id;
            }
            return self.store_tokens(stored).await;
        }

        // 2. Client Credentials (explicit option takes precedence over device_code; env var applies if not device_code)
        if let Some(secret) = opts
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let tok = self
                .m365
                .login_client_credentials(Some(&client_id), Some(&tenant_id), secret)
                .await?;
            return self
                .store_tokens(StoredTokens::from_m365(tok, "client_credentials", None))
                .await;
        }

        if !opts.device_code {
            if let Some(secret) = env_client_secret() {
                let tok = self
                    .m365
                    .login_client_credentials(Some(&client_id), Some(&tenant_id), &secret)
                    .await?;
                return self
                    .store_tokens(StoredTokens::from_m365(tok, "client_credentials", None))
                    .await;
            }
        }

        let scopes = self.effective_scopes_vec_for_tenant(&tenant_id);
        let default_scopes: Vec<String> = DEFAULT_SCOPES.iter().map(|s| (*s).to_string()).collect();
        let m365_opts = M365LoginOptions {
            client_id: Some(client_id.clone()),
            tenant_id: Some(tenant_id.clone()),
            scopes: Some(scopes.clone()),
            loopback_port: opts.port,
            callback_timeout: None,
        };

        // 3. Device Code Flow
        if opts.device_code {
            let print_prompt = |dc: &bitefoundry_auth::DeviceCodePrompt| {
                eprintln!("\n[Microsoft OneNote Login - Device Code]");
                eprintln!("Open the following URL in your browser and enter the code:");
                eprintln!("  URL : {}", dc.verification_uri);
                eprintln!("  Code: {}", dc.user_code);
                if let Some(msg) = dc.message.as_deref().filter(|s| !s.trim().is_empty()) {
                    eprintln!("  {}", msg.trim());
                }
                eprintln!();
            };
            let res = self.m365.login_device_code(&m365_opts, print_prompt).await;
            let tok = match res {
                Ok(t) => t,
                Err(err)
                    if self.config.scopes.is_empty()
                        && scopes != default_scopes
                        && is_scope_consent_or_invalid_scope_error(&err) =>
                {
                    let fallback_opts = M365LoginOptions {
                        scopes: Some(default_scopes),
                        ..m365_opts
                    };
                    self.m365
                        .login_device_code(&fallback_opts, print_prompt)
                        .await?
                }
                Err(err) => return Err(err),
            };
            return self
                .store_tokens(StoredTokens::from_m365(tok, "device_code", None))
                .await;
        }

        // 4. Interactive Browser Flow (Authorization Code + PKCE)
        eprintln!("\n[Microsoft OneNote Login - Browser Auth (PKCE)]");
        let tok = self.m365.login_pkce_loopback(&m365_opts).await?;
        self.store_tokens(StoredTokens::from_m365(tok, "pkce", None))
            .await
    }
}
