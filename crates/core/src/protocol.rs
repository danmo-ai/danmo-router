use serde::{Deserialize, Serialize};
use std::fmt;

/// Wire protocol of a request or response. Inbound protocol is decided by the request path;
/// a channel declares the protocol its upstream speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    OpenaiChat,
    OpenaiResponses,
    AnthropicMessages,
    Gemini,
    Embeddings,
}

impl Protocol {
    pub const ALL: [Protocol; 5] = [
        Protocol::OpenaiChat,
        Protocol::OpenaiResponses,
        Protocol::AnthropicMessages,
        Protocol::Gemini,
        Protocol::Embeddings,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::OpenaiChat => "openai_chat",
            Protocol::OpenaiResponses => "openai_responses",
            Protocol::AnthropicMessages => "anthropic_messages",
            Protocol::Gemini => "gemini",
            Protocol::Embeddings => "embeddings",
        }
    }

    pub fn parse(s: &str) -> Option<Protocol> {
        Protocol::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// Conversation protocols can be converted into each other through the IR.
    pub fn is_conversational(self) -> bool {
        !matches!(self, Protocol::Embeddings)
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayMode {
    Passthrough,
    Convert,
}

impl RelayMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RelayMode::Passthrough => "passthrough",
            RelayMode::Convert => "convert",
        }
    }

    pub fn parse(s: &str) -> Option<RelayMode> {
        match s {
            "passthrough" => Some(RelayMode::Passthrough),
            "convert" => Some(RelayMode::Convert),
            _ => None,
        }
    }
}

/// How a channel authenticates to its upstream. Static styles send the stored
/// secret as-is; the others mint or refresh a short-lived token first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthStyle {
    /// `Authorization: Bearer` — OpenAI API keys and access tokens, Anthropic
    /// developer keys and OAuth/WIF tokens, Google OAuth access tokens, Azure
    /// Entra tokens.
    Bearer,
    /// Anthropic legacy `x-api-key`. Access tokens must not use this header.
    XApiKey,
    /// Gemini `x-goog-api-key`.
    XGoogApiKey,
    /// Azure OpenAI / Foundry `api-key`.
    ApiKey,
    /// Gemini and Vertex API keys as `?key=`.
    QueryKey,
    /// Google service-account JSON or authorized-user JSON. Exchanges for a
    /// Bearer access token.
    GcpJson,
    /// Azure Entra client-credentials JSON. Exchanges for a Bearer token.
    AzureAd,
    /// Anthropic OAuth credential JSON. Refreshes the access token when needed.
    AnthropicOauth,
    /// OpenAI workload identity federation. Reads an identity token and
    /// exchanges it for a Bearer access token.
    OpenaiWif,
    /// Anthropic workload identity federation. Reads an identity token and
    /// exchanges it for a Bearer access token.
    AnthropicWif,
}

impl AuthStyle {
    pub const ALL: [AuthStyle; 10] = [
        AuthStyle::Bearer,
        AuthStyle::XApiKey,
        AuthStyle::XGoogApiKey,
        AuthStyle::ApiKey,
        AuthStyle::QueryKey,
        AuthStyle::GcpJson,
        AuthStyle::AzureAd,
        AuthStyle::AnthropicOauth,
        AuthStyle::OpenaiWif,
        AuthStyle::AnthropicWif,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            AuthStyle::Bearer => "bearer",
            AuthStyle::XApiKey => "x_api_key",
            AuthStyle::XGoogApiKey => "x_goog_api_key",
            AuthStyle::ApiKey => "api_key",
            AuthStyle::QueryKey => "query_key",
            AuthStyle::GcpJson => "gcp_json",
            AuthStyle::AzureAd => "azure_ad",
            AuthStyle::AnthropicOauth => "anthropic_oauth",
            AuthStyle::OpenaiWif => "openai_wif",
            AuthStyle::AnthropicWif => "anthropic_wif",
        }
    }

    pub fn parse(s: &str) -> Option<AuthStyle> {
        AuthStyle::ALL.into_iter().find(|style| style.as_str() == s)
    }

    /// Workload identity can run with an empty stored secret when the identity
    /// token is read from a file named in `auth_extra`.
    pub fn allows_empty_key(self) -> bool {
        matches!(self, AuthStyle::OpenaiWif | AuthStyle::AnthropicWif)
    }

    /// The stored secret is a JSON document rather than a single token.
    pub fn key_is_json(self) -> bool {
        matches!(
            self,
            AuthStyle::GcpJson
                | AuthStyle::AzureAd
                | AuthStyle::AnthropicOauth
                | AuthStyle::OpenaiWif
                | AuthStyle::AnthropicWif
        )
    }
}
