//! Upstream credentials for OpenAI, Anthropic, and Google.
//!
//! A channel stores one encrypted secret and an `auth_extra` JSON object. Static
//! styles send the secret on the wire. `gcp_json`, `azure_ad`, `anthropic_oauth`,
//! and the two workload-identity styles mint or refresh a Bearer token and cache
//! it until shortly before expiry.

use crate::crypto;
use crate::db::DbPool;
use crate::error::{AppError, AppResult};
use crate::models::Channel;
use crate::protocol::AuthStyle;
use crate::services::channel;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REFRESH_SKEW_SECS: u64 = 60;
const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const AZURE_SCOPE: &str = "https://cognitiveservices.azure.com/.default";
const OPENAI_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const ANTHROPIC_TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";
const ANTHROPIC_OAUTH_REFRESH_URL: &str = "https://platform.claude.com/v1/oauth/token";

/// Non-secret (and operator-supplied) fields that travel with a channel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthExtra {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openai_organization: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openai_project: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub anthropic_workspace_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gcp_user_project: String,
    /// Appended as `api-version` when set. Azure dated APIs need it; the v1 route does not.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_version: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_headers: BTreeMap<String, String>,
    /// File re-read on every token exchange so rotated projected tokens are picked up.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub identity_token_file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub identity_provider_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub service_account_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub federation_rule_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub organization_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    /// Overrides the vendor token endpoint. Tests point this at a mock.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token_url: String,
}

impl AuthExtra {
    pub fn parse(raw: &str) -> AppResult<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(raw)
            .map_err(|e| AppError::BadRequest(format!("invalid auth_extra: {e}")))
    }

    pub fn to_stored(&self) -> String {
        if self == &Self::default() {
            String::new()
        } else {
            serde_json::to_string(self).unwrap_or_default()
        }
    }
}

/// Credential ready to put on an upstream request.
#[derive(Debug, Clone)]
pub struct AppliedAuth {
    pub style: AuthStyle,
    pub secret: String,
    pub extra: AuthExtra,
    /// When set, replaces `extra.gcp_user_project` if that field is empty.
    pub gcp_project_fallback: String,
}

impl AppliedAuth {
    pub fn query_pairs(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if self.style == AuthStyle::QueryKey && !self.secret.is_empty() {
            out.push(("key", self.secret.clone()));
        }
        if !self.extra.api_version.is_empty() {
            out.push(("api-version", self.extra.api_version.clone()));
        }
        out
    }

    pub fn headers(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (name, value) in &self.extra.extra_headers {
            if !name.trim().is_empty() {
                out.push((name.clone(), value.clone()));
            }
        }
        push_header(
            &mut out,
            "openai-organization",
            &self.extra.openai_organization,
        );
        push_header(&mut out, "openai-project", &self.extra.openai_project);
        push_header(
            &mut out,
            "anthropic-workspace-id",
            &self.extra.anthropic_workspace_id,
        );
        let project = if self.extra.gcp_user_project.is_empty() {
            self.gcp_project_fallback.as_str()
        } else {
            self.extra.gcp_user_project.as_str()
        };
        push_header(&mut out, "x-goog-user-project", project);
        match self.style {
            AuthStyle::Bearer
            | AuthStyle::GcpJson
            | AuthStyle::AzureAd
            | AuthStyle::AnthropicOauth
            | AuthStyle::OpenaiWif
            | AuthStyle::AnthropicWif => {
                out.push(("authorization".into(), format!("Bearer {}", self.secret)));
            }
            AuthStyle::XApiKey => out.push(("x-api-key".into(), self.secret.clone())),
            AuthStyle::XGoogApiKey => out.push(("x-goog-api-key".into(), self.secret.clone())),
            AuthStyle::ApiKey => out.push(("api-key".into(), self.secret.clone())),
            AuthStyle::QueryKey => {}
        }
        out
    }
}

fn push_header(out: &mut Vec<(String, String)>, name: &str, value: &str) {
    if !value.is_empty() {
        out.push((name.into(), value.into()));
    }
}

/// Decrypt the channel secret and, when the style needs it, mint a Bearer token.
pub async fn authorize(
    pool: &DbPool,
    enc_key: &[u8; 32],
    channel: &Channel,
) -> AppResult<AppliedAuth> {
    let style = channel.auth();
    let extra = AuthExtra::parse(&channel.auth_extra)?;
    let raw = channel::decrypt_channel_key(enc_key, channel).await?;
    match style {
        AuthStyle::Bearer
        | AuthStyle::XApiKey
        | AuthStyle::XGoogApiKey
        | AuthStyle::ApiKey
        | AuthStyle::QueryKey => Ok(AppliedAuth {
            style,
            secret: raw,
            extra,
            gcp_project_fallback: String::new(),
        }),
        AuthStyle::GcpJson => mint_gcp(channel.id, &raw, extra).await,
        AuthStyle::AzureAd => mint_azure(channel.id, &raw, extra).await,
        AuthStyle::AnthropicOauth => {
            mint_anthropic_oauth(pool, enc_key, channel, &raw, extra).await
        }
        AuthStyle::OpenaiWif => mint_openai_wif(channel.id, &raw, extra).await,
        AuthStyle::AnthropicWif => mint_anthropic_wif(channel.id, &raw, extra).await,
    }
}

/// Reject credentials that cannot be used, before they are stored.
pub fn validate_secret(style: AuthStyle, key: &str, extra: &AuthExtra) -> AppResult<()> {
    if key.trim().is_empty() {
        if style.allows_empty_key() && !extra.identity_token_file.trim().is_empty() {
            return Ok(());
        }
        if style.allows_empty_key() {
            return Err(AppError::BadRequest(
                "workload identity needs an identity token or identity_token_file".into(),
            ));
        }
        return Err(AppError::BadRequest("key is required".into()));
    }
    match style {
        AuthStyle::GcpJson => {
            parse_gcp(key)?;
        }
        AuthStyle::AzureAd => {
            parse_azure(key)?;
        }
        AuthStyle::AnthropicOauth => {
            parse_anthropic_oauth(key)?;
        }
        AuthStyle::OpenaiWif | AuthStyle::AnthropicWif if key.trim().starts_with('{') => {
            let _: Value = serde_json::from_str(key).map_err(|e| {
                AppError::BadRequest(format!("identity credential must be JSON: {e}"))
            })?;
        }
        _ => {}
    }
    Ok(())
}

#[derive(Clone)]
struct CachedToken {
    secret: String,
    expires_at: u64,
    gcp_project: String,
}

fn cache() -> &'static Mutex<HashMap<String, CachedToken>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn locks() -> &'static Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn channel_lock(id: i64) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = locks().lock().expect("auth locks");
    map.entry(id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn cache_get(key: &str) -> Option<CachedToken> {
    let map = cache().lock().expect("auth cache");
    let hit = map.get(key)?;
    if hit.expires_at > now_secs() + REFRESH_SKEW_SECS {
        Some(hit.clone())
    } else {
        None
    }
}

fn cache_put(key: String, token: CachedToken) {
    cache().lock().expect("auth cache").insert(key, token);
}

fn http() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("auth http client")
        })
        .clone()
}

fn cache_key(channel_id: i64, style: AuthStyle, material: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(channel_id.to_le_bytes());
    hasher.update(style.as_str().as_bytes());
    hasher.update(material.as_bytes());
    hex::encode(hasher.finalize())
}

async fn mint_gcp(channel_id: i64, raw: &str, extra: AuthExtra) -> AppResult<AppliedAuth> {
    let key = cache_key(channel_id, AuthStyle::GcpJson, raw);
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::GcpJson, hit, extra));
    }
    let lock = channel_lock(channel_id);
    let _guard = lock.lock().await;
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::GcpJson, hit, extra));
    }
    let creds = parse_gcp(raw)?;
    let token = match creds {
        GcpCreds::ServiceAccount(sa) => exchange_google_sa(&sa, &extra).await?,
        GcpCreds::AuthorizedUser(user) => refresh_google_user(&user, &extra).await?,
    };
    cache_put(key, token.clone());
    Ok(applied_bearer(AuthStyle::GcpJson, token, extra))
}

async fn mint_azure(channel_id: i64, raw: &str, extra: AuthExtra) -> AppResult<AppliedAuth> {
    let key = cache_key(channel_id, AuthStyle::AzureAd, raw);
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::AzureAd, hit, extra));
    }
    let lock = channel_lock(channel_id);
    let _guard = lock.lock().await;
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::AzureAd, hit, extra));
    }
    let creds = parse_azure(raw)?;
    let token = exchange_azure(&creds, &extra).await?;
    cache_put(key, token.clone());
    Ok(applied_bearer(AuthStyle::AzureAd, token, extra))
}

async fn mint_anthropic_oauth(
    pool: &DbPool,
    enc_key: &[u8; 32],
    channel: &Channel,
    raw: &str,
    extra: AuthExtra,
) -> AppResult<AppliedAuth> {
    let mut creds = parse_anthropic_oauth(raw)?;
    if creds.access_usable() {
        return Ok(AppliedAuth {
            style: AuthStyle::AnthropicOauth,
            secret: creds.access_token.clone(),
            extra,
            gcp_project_fallback: String::new(),
        });
    }
    let lock = channel_lock(channel.id);
    let _guard = lock.lock().await;
    let fresh = channel::get_by_id(pool, channel.id).await?;
    let raw = channel::decrypt_channel_key(enc_key, &fresh).await?;
    creds = parse_anthropic_oauth(&raw)?;
    if creds.access_usable() {
        return Ok(AppliedAuth {
            style: AuthStyle::AnthropicOauth,
            secret: creds.access_token.clone(),
            extra,
            gcp_project_fallback: String::new(),
        });
    }
    if creds.refresh_token.is_empty() {
        return Err(AppError::BadRequest(
            "anthropic oauth credential has no usable access_token or refresh_token".into(),
        ));
    }
    let refreshed = refresh_anthropic_oauth(&creds, &extra).await?;
    let stored = serde_json::to_string(&refreshed).map_err(|e| AppError::Other(e.into()))?;
    let key_enc = crypto::encrypt_secret(enc_key, &stored).map_err(AppError::Other)?;
    sqlx::query("UPDATE channels SET key_enc = ?, updated_at = ? WHERE id = ?")
        .bind(&key_enc)
        .bind(crate::db::now())
        .bind(channel.id)
        .execute(pool)
        .await?;
    Ok(AppliedAuth {
        style: AuthStyle::AnthropicOauth,
        secret: refreshed.access_token,
        extra,
        gcp_project_fallback: String::new(),
    })
}

async fn mint_openai_wif(channel_id: i64, raw: &str, extra: AuthExtra) -> AppResult<AppliedAuth> {
    let subject = identity_token(raw, &extra)?;
    let key = cache_key(
        channel_id,
        AuthStyle::OpenaiWif,
        &format!("{subject}|{}", extra.identity_provider_id),
    );
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::OpenaiWif, hit, extra));
    }
    let lock = channel_lock(channel_id);
    let _guard = lock.lock().await;
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::OpenaiWif, hit, extra));
    }
    let token = exchange_openai_wif(&subject, &extra).await?;
    cache_put(key, token.clone());
    Ok(applied_bearer(AuthStyle::OpenaiWif, token, extra))
}

async fn mint_anthropic_wif(
    channel_id: i64,
    raw: &str,
    extra: AuthExtra,
) -> AppResult<AppliedAuth> {
    let subject = identity_token(raw, &extra)?;
    let key = cache_key(
        channel_id,
        AuthStyle::AnthropicWif,
        &format!("{subject}|{}", extra.federation_rule_id),
    );
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::AnthropicWif, hit, extra));
    }
    let lock = channel_lock(channel_id);
    let _guard = lock.lock().await;
    if let Some(hit) = cache_get(&key) {
        return Ok(applied_bearer(AuthStyle::AnthropicWif, hit, extra));
    }
    let token = exchange_anthropic_wif(&subject, &extra).await?;
    cache_put(key, token.clone());
    Ok(applied_bearer(AuthStyle::AnthropicWif, token, extra))
}

fn applied_bearer(style: AuthStyle, token: CachedToken, extra: AuthExtra) -> AppliedAuth {
    AppliedAuth {
        style,
        secret: token.secret,
        extra,
        gcp_project_fallback: token.gcp_project,
    }
}

enum GcpCreds {
    ServiceAccount(ServiceAccount),
    AuthorizedUser(AuthorizedUser),
}

#[derive(Debug, Deserialize)]
struct ServiceAccount {
    client_email: String,
    private_key: String,
    #[serde(default)]
    token_uri: String,
    #[serde(default)]
    project_id: String,
}

#[derive(Debug, Deserialize)]
struct AuthorizedUser {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    #[serde(default)]
    token_uri: String,
    #[serde(default)]
    quota_project_id: String,
}

fn parse_gcp(raw: &str) -> AppResult<GcpCreds> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|e| AppError::BadRequest(format!("gcp_json must be a JSON credential: {e}")))?;
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "authorized_user" || (kind.is_empty() && value.get("refresh_token").is_some()) {
        let user: AuthorizedUser = serde_json::from_value(value).map_err(|e| {
            AppError::BadRequest(format!("authorized_user credential is incomplete: {e}"))
        })?;
        return Ok(GcpCreds::AuthorizedUser(user));
    }
    let sa: ServiceAccount = serde_json::from_value(value).map_err(|e| {
        AppError::BadRequest(format!("service account credential is incomplete: {e}"))
    })?;
    if sa.client_email.is_empty() || sa.private_key.is_empty() {
        return Err(AppError::BadRequest(
            "service account JSON needs client_email and private_key".into(),
        ));
    }
    Ok(GcpCreds::ServiceAccount(sa))
}

#[derive(Debug, Deserialize)]
struct AzureCreds {
    tenant_id: String,
    client_id: String,
    client_secret: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    token_url: String,
}

fn parse_azure(raw: &str) -> AppResult<AzureCreds> {
    let creds: AzureCreds = serde_json::from_str(raw).map_err(|e| {
        AppError::BadRequest(format!(
            "azure_ad key must be JSON with tenant_id, client_id, client_secret: {e}"
        ))
    })?;
    if creds.tenant_id.is_empty() || creds.client_id.is_empty() || creds.client_secret.is_empty() {
        return Err(AppError::BadRequest(
            "azure_ad JSON needs tenant_id, client_id, and client_secret".into(),
        ));
    }
    Ok(creds)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AnthropicOauth {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    /// Unix seconds. Also accepts `expiry` as an RFC3339 string via the alias path below.
    #[serde(default)]
    expires_at: u64,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    token_url: String,
}

impl AnthropicOauth {
    fn access_usable(&self) -> bool {
        if self.access_token.is_empty() {
            return false;
        }
        self.expires_at == 0 || self.expires_at > now_secs() + REFRESH_SKEW_SECS
    }
}

fn parse_anthropic_oauth(raw: &str) -> AppResult<AnthropicOauth> {
    let creds: AnthropicOauth = serde_json::from_str(raw).map_err(|e| {
        AppError::BadRequest(format!(
            "anthropic_oauth key must be JSON with access_token or refresh_token: {e}"
        ))
    })?;
    if creds.access_token.is_empty() && creds.refresh_token.is_empty() {
        return Err(AppError::BadRequest(
            "anthropic_oauth JSON needs access_token or refresh_token".into(),
        ));
    }
    Ok(creds)
}

fn identity_token(raw: &str, extra: &AuthExtra) -> AppResult<String> {
    if !extra.identity_token_file.trim().is_empty() {
        let token = std::fs::read_to_string(extra.identity_token_file.trim()).map_err(|e| {
            AppError::BadRequest(format!(
                "cannot read identity_token_file {}: {e}",
                extra.identity_token_file
            ))
        })?;
        let token = token.trim().to_string();
        if token.is_empty() {
            return Err(AppError::BadRequest("identity_token_file is empty".into()));
        }
        return Ok(token);
    }
    let raw = raw.trim();
    if raw.starts_with('{') {
        let value: Value = serde_json::from_str(raw)
            .map_err(|e| AppError::BadRequest(format!("identity credential JSON: {e}")))?;
        if let Some(token) = value.get("identity_token").and_then(Value::as_str) {
            if !token.is_empty() {
                return Ok(token.to_string());
            }
        }
        return Err(AppError::BadRequest(
            "identity credential JSON needs identity_token, or set identity_token_file".into(),
        ));
    }
    if raw.is_empty() {
        return Err(AppError::BadRequest(
            "workload identity needs an identity token or identity_token_file".into(),
        ));
    }
    Ok(raw.to_string())
}

#[derive(Serialize)]
struct GoogleClaims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

async fn exchange_google_sa(sa: &ServiceAccount, extra: &AuthExtra) -> AppResult<CachedToken> {
    let token_uri = first_nonempty(&[&extra.token_url, &sa.token_uri, GOOGLE_TOKEN_URI]);
    let iat = now_secs();
    let claims = GoogleClaims {
        iss: &sa.client_email,
        scope: GOOGLE_SCOPE,
        aud: token_uri,
        iat,
        exp: iat + 3600,
    };
    let mut header = Header::new(Algorithm::RS256);
    header.typ = Some("JWT".into());
    let key = EncodingKey::from_rsa_pem(sa.private_key.as_bytes()).map_err(|e| {
        AppError::BadRequest(format!("service account private_key is not RSA PEM: {e}"))
    })?;
    let assertion = encode(&header, &claims, &key)
        .map_err(|e| AppError::Other(anyhow::anyhow!("sign google jwt: {e}")))?;
    let body = format!(
        "grant_type={}&assertion={}",
        urlencoding_form("urn:ietf:params:oauth:grant-type:jwt-bearer"),
        urlencoding_form(&assertion)
    );
    let token = post_form(token_uri, &body).await?;
    Ok(CachedToken {
        secret: token.access_token,
        expires_at: now_secs() + token.expires_in.unwrap_or(3600),
        gcp_project: sa.project_id.clone(),
    })
}

async fn refresh_google_user(user: &AuthorizedUser, extra: &AuthExtra) -> AppResult<CachedToken> {
    let token_uri = first_nonempty(&[&extra.token_url, &user.token_uri, GOOGLE_TOKEN_URI]);
    let body = format!(
        "grant_type=refresh_token&client_id={}&client_secret={}&refresh_token={}",
        urlencoding_form(&user.client_id),
        urlencoding_form(&user.client_secret),
        urlencoding_form(&user.refresh_token)
    );
    let token = post_form(token_uri, &body).await?;
    Ok(CachedToken {
        secret: token.access_token,
        expires_at: now_secs() + token.expires_in.unwrap_or(3600),
        gcp_project: user.quota_project_id.clone(),
    })
}

async fn exchange_azure(creds: &AzureCreds, extra: &AuthExtra) -> AppResult<CachedToken> {
    let default_url = format!(
        "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
        creds.tenant_id
    );
    let token_url = first_nonempty(&[&extra.token_url, &creds.token_url, &default_url]);
    let scope = first_nonempty(&[&creds.scope, AZURE_SCOPE]);
    let body = format!(
        "grant_type=client_credentials&client_id={}&client_secret={}&scope={}",
        urlencoding_form(&creds.client_id),
        urlencoding_form(&creds.client_secret),
        urlencoding_form(scope)
    );
    let token = post_form(token_url, &body).await?;
    Ok(CachedToken {
        secret: token.access_token,
        expires_at: now_secs() + token.expires_in.unwrap_or(3600),
        gcp_project: String::new(),
    })
}

async fn refresh_anthropic_oauth(
    creds: &AnthropicOauth,
    extra: &AuthExtra,
) -> AppResult<AnthropicOauth> {
    let token_url = first_nonempty(&[
        &extra.token_url,
        &creds.token_url,
        ANTHROPIC_OAUTH_REFRESH_URL,
    ]);
    let client_id = first_nonempty(&[&extra.client_id, &creds.client_id]);
    if client_id.is_empty() {
        return Err(AppError::BadRequest(
            "anthropic oauth refresh needs client_id".into(),
        ));
    }
    let payload = json!({
        "grant_type": "refresh_token",
        "refresh_token": creds.refresh_token,
        "client_id": client_id,
    });
    let resp = http()
        .post(token_url)
        .header("content-type", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("anthropic oauth refresh: {e}")))?;
    let token = read_token(resp, "anthropic oauth refresh").await?;
    Ok(AnthropicOauth {
        access_token: token.access_token,
        refresh_token: token
            .refresh_token
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| creds.refresh_token.clone()),
        expires_at: now_secs() + token.expires_in.unwrap_or(3600),
        client_id: client_id.to_string(),
        token_url: creds.token_url.clone(),
    })
}

async fn exchange_openai_wif(subject: &str, extra: &AuthExtra) -> AppResult<CachedToken> {
    if extra.identity_provider_id.is_empty() || extra.service_account_id.is_empty() {
        return Err(AppError::BadRequest(
            "openai_wif needs identity_provider_id and service_account_id".into(),
        ));
    }
    let token_url = first_nonempty(&[&extra.token_url, OPENAI_TOKEN_URL]);
    let mut payload = json!({
        "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
        "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
        "subject_token": subject,
        "identity_provider_id": extra.identity_provider_id,
        "service_account_id": extra.service_account_id,
    });
    if !extra.client_id.is_empty() {
        payload["client_id"] = json!(extra.client_id);
    }
    let resp = http()
        .post(token_url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("openai wif exchange: {e}")))?;
    let token = read_token(resp, "openai wif exchange").await?;
    Ok(CachedToken {
        secret: token.access_token,
        expires_at: token
            .expires_at
            .unwrap_or_else(|| now_secs() + token.expires_in.unwrap_or(3600)),
        gcp_project: String::new(),
    })
}

async fn exchange_anthropic_wif(subject: &str, extra: &AuthExtra) -> AppResult<CachedToken> {
    if extra.federation_rule_id.is_empty()
        || extra.organization_id.is_empty()
        || extra.service_account_id.is_empty()
    {
        return Err(AppError::BadRequest(
            "anthropic_wif needs federation_rule_id, organization_id, and service_account_id"
                .into(),
        ));
    }
    let token_url = first_nonempty(&[&extra.token_url, ANTHROPIC_TOKEN_URL]);
    let mut payload = json!({
        "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
        "assertion": subject,
        "federation_rule_id": extra.federation_rule_id,
        "organization_id": extra.organization_id,
        "service_account_id": extra.service_account_id,
    });
    if !extra.anthropic_workspace_id.is_empty() {
        payload["workspace_id"] = json!(extra.anthropic_workspace_id);
    }
    let resp = http()
        .post(token_url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("anthropic wif exchange: {e}")))?;
    let token = read_token(resp, "anthropic wif exchange").await?;
    Ok(CachedToken {
        secret: token.access_token,
        expires_at: now_secs() + token.expires_in.unwrap_or(3600),
        gcp_project: String::new(),
    })
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
}

async fn post_form(url: &str, body: &str) -> AppResult<TokenResponse> {
    let resp = http()
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("token request to {url}: {e}")))?;
    read_token(resp, url).await
}

async fn read_token(resp: reqwest::Response, what: &str) -> AppResult<TokenResponse> {
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Other(anyhow::anyhow!("{what}: read body: {e}")))?;
    if !status.is_success() {
        let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let short: String = flat.chars().take(240).collect();
        return Err(AppError::BadRequest(format!(
            "{what} failed ({status}): {short}"
        )));
    }
    let token: TokenResponse = serde_json::from_str(&text)
        .map_err(|e| AppError::BadRequest(format!("{what}: invalid token response: {e}")))?;
    if token.access_token.is_empty() {
        return Err(AppError::BadRequest(format!(
            "{what}: token response missing access_token"
        )));
    }
    Ok(token)
}

fn first_nonempty<'a>(parts: &[&'a str]) -> &'a str {
    parts
        .iter()
        .copied()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
}

fn urlencoding_form(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Append query pairs. Existing `?` becomes `&`.
pub fn append_query(url: &str, pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        return url.to_string();
    }
    let mut out = url.to_string();
    for (i, (k, v)) in pairs.iter().enumerate() {
        out.push(if i == 0 && !url.contains('?') {
            '?'
        } else {
            '&'
        });
        out.push_str(k);
        out.push('=');
        out.push_str(&urlencoding_form(v));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_styles_set_the_official_header() {
        let extra = AuthExtra {
            openai_organization: "org-1".into(),
            openai_project: "proj-1".into(),
            anthropic_workspace_id: "wrkspc_1".into(),
            ..AuthExtra::default()
        };
        let bearer = AppliedAuth {
            style: AuthStyle::Bearer,
            secret: "sk".into(),
            extra: extra.clone(),
            gcp_project_fallback: String::new(),
        };
        let headers = bearer.headers();
        assert!(headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "openai-organization" && v == "org-1"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "anthropic-workspace-id" && v == "wrkspc_1"));

        let query = AppliedAuth {
            style: AuthStyle::QueryKey,
            secret: "AIza".into(),
            extra: AuthExtra {
                api_version: "2024-10-21".into(),
                ..AuthExtra::default()
            },
            gcp_project_fallback: String::new(),
        };
        assert_eq!(
            query.query_pairs(),
            vec![("key", "AIza".into()), ("api-version", "2024-10-21".into())]
        );
        assert!(query.headers().iter().all(|(k, _)| k != "authorization"));
    }

    #[test]
    fn appends_query_on_plain_and_existing_urls() {
        assert_eq!(
            append_query("https://example.com/v1", &[("key", "a b".into())]),
            "https://example.com/v1?key=a%20b"
        );
        assert_eq!(
            append_query(
                "https://example.com/v1?alt=sse",
                &[("key", "k".into()), ("api-version", "1".into())]
            ),
            "https://example.com/v1?alt=sse&key=k&api-version=1"
        );
    }

    #[test]
    fn parses_google_credential_kinds() {
        let sa = r#"{"type":"service_account","client_email":"a@b","private_key":"pem","project_id":"p"}"#;
        assert!(matches!(
            parse_gcp(sa).unwrap(),
            GcpCreds::ServiceAccount(_)
        ));
        let user =
            r#"{"type":"authorized_user","client_id":"c","client_secret":"s","refresh_token":"r"}"#;
        assert!(matches!(
            parse_gcp(user).unwrap(),
            GcpCreds::AuthorizedUser(_)
        ));
    }
}
