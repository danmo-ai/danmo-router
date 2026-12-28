use crate::protocol::{AuthStyle, Protocol, RelayMode};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: String,
    pub quota: i64,
    pub used_quota: i64,
    pub group_name: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

impl User {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    pub fn is_active(&self) -> bool {
        self.status == "active"
    }

    pub fn remaining_quota(&self) -> i64 {
        self.quota - self.used_quota
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Token {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[serde(skip_serializing)]
    pub key_hash: String,
    pub key_prefix: String,
    pub status: String,
    pub remain_quota: i64,
    pub unlimited_quota: i64,
    pub expired_at: Option<String>,
    pub models: String,
    pub group_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Token {
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }

    pub fn is_expired(&self) -> bool {
        let Some(exp) = &self.expired_at else {
            return false;
        };
        DateTime::parse_from_rfc3339(exp)
            .map(|dt| dt.with_timezone(&Utc) < Utc::now())
            .unwrap_or(false)
            || chrono::NaiveDateTime::parse_from_str(exp, "%Y-%m-%d %H:%M:%S")
                .map(|dt| DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc) < Utc::now())
                .unwrap_or(false)
    }

    pub fn allows_model(&self, model: &str) -> bool {
        let models = self.models.trim();
        if models.is_empty() {
            return true;
        }
        models
            .split(',')
            .map(str::trim)
            .any(|m| m == model || m == "*")
    }

    pub fn is_unlimited(&self) -> bool {
        self.unlimited_quota != 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub type_: String,
    #[serde(skip_serializing)]
    pub key_enc: String,
    pub base_url: String,
    pub group_name: String,
    pub priority: i64,
    pub weight: i64,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub relay_mode: String,
    pub upstream_protocol: String,
    pub auth_style: String,
    /// JSON object of vendor auth fields: organization, project, workspace,
    /// extra headers, identity-token file, federation ids. See `upstream_auth`.
    pub auth_extra: String,
    pub inject_stream_usage: i64,
    /// Dialect pre-filled on new model rows; forwarding only reads the row.
    pub default_dialect: String,
    /// Original vendor, used by the admin portal to suggest native dialects.
    pub vendor: String,
}

/// One model served by a channel, with the upstream name and the dialect the upstream speaks.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ChannelModel {
    pub id: i64,
    pub channel_id: i64,
    pub model: String,
    pub upstream_model: String,
    pub upstream_dialect: String,
}

impl ChannelModel {
    pub fn upstream_name(&self) -> &str {
        if self.upstream_model.is_empty() {
            &self.model
        } else {
            &self.upstream_model
        }
    }
}

impl Channel {
    pub fn is_enabled(&self) -> bool {
        self.status == "enabled"
    }

    pub fn mode(&self) -> RelayMode {
        RelayMode::parse(&self.relay_mode).unwrap_or(RelayMode::Passthrough)
    }

    pub fn protocol(&self) -> Protocol {
        Protocol::parse(&self.upstream_protocol).unwrap_or(Protocol::OpenaiChat)
    }

    pub fn auth(&self) -> AuthStyle {
        AuthStyle::parse(&self.auth_style).unwrap_or(AuthStyle::Bearer)
    }

    pub fn injects_stream_usage(&self) -> bool {
        self.inject_stream_usage != 0
    }

    /// Whether this channel can serve requests that arrive in `inbound` protocol. The mode only
    /// governs cross-protocol conversion; dialect conversion within a protocol is always allowed.
    pub fn serves(&self, inbound: Protocol) -> bool {
        let upstream = self.protocol();
        match self.mode() {
            RelayMode::Passthrough => upstream == inbound,
            RelayMode::Convert => {
                upstream == inbound || (upstream.is_conversational() && inbound.is_conversational())
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Ability {
    pub id: i64,
    pub channel_id: i64,
    pub group_name: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ModelPrice {
    pub id: i64,
    pub model: String,
    pub model_ratio: f64,
    pub completion_ratio: f64,
    pub updated_at: String,
    pub cache_read_ratio: f64,
    pub cache_write_ratio: f64,
    pub search_price: f64,
    pub tiers: String,
    pub periods: String,
    /// JSON object from protocol id to the model's native dialect name on that protocol.
    pub native_dialects: String,
}

impl ModelPrice {
    pub fn native_dialect_map(&self) -> std::collections::HashMap<String, String> {
        serde_json::from_str(&self.native_dialects).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct GroupRatio {
    pub id: i64,
    pub group_name: String,
    pub ratio: f64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct LogEntry {
    pub id: i64,
    pub user_id: i64,
    pub token_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub model: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub quota: i64,
    pub duration_ms: i64,
    pub status: String,
    pub estimated: i64,
    pub error: Option<String>,
    pub created_at: String,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub usage_adapter: String,
    pub raw_usage: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Session {
    pub id: String,
    pub user_id: i64,
    pub expires_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Redemption {
    pub id: i64,
    pub name: String,
    pub code: String,
    pub quota: i64,
    pub status: String,
    pub redeemed_by: Option<i64>,
    pub redeemed_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OverviewStats {
    pub total_requests: i64,
    pub success_requests: i64,
    pub total_quota: i64,
    pub total_users: i64,
    pub total_channels: i64,
    pub today_requests: i64,
    pub failed_requests: i64,
    pub today_quota: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageBucket {
    pub requests: i64,
    pub success_requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub quota: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageDay {
    pub day: String,
    #[serde(flatten)]
    pub stats: UsageBucket,
}

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct UsageByModel {
    pub model: String,
    pub requests: i64,
    pub quota: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageReport {
    pub totals: UsageBucket,
    pub series: Vec<UsageDay>,
    pub by_model: Vec<UsageByModel>,
    pub retention_days: i64,
}
