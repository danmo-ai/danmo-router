use danmo_core::config::Config;
use danmo_core::db::connect;
use danmo_core::protocol::AuthStyle;
use danmo_core::services::channel::{self, ChannelInput, ChannelModelInput};
use danmo_core::upstream_auth::{self, AuthExtra};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const TEST_RSA: &str = include_str!("fixtures/test_rsa.pem");

async fn setup() -> (danmo_core::DbPool, std::sync::Arc<Config>, common::TestDb) {
    let db = common::test_db().await;
    let mut config = Config::from_env().unwrap();
    config.database_url = db.url.clone();
    config.seed_demo = false;
    let pool = connect(&config).await.unwrap();
    (pool, std::sync::Arc::new(config), db)
}

#[tokio::test]
async fn gcp_service_account_mints_bearer_token() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type="))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "ya29.test",
            "expires_in": 3600,
            "token_type": "Bearer"
        })))
        .mount(&mock)
        .await;

    let (pool, config, _db) = setup().await;
    let key = serde_json::json!({
        "type": "service_account",
        "client_email": "bot@example.iam.gserviceaccount.com",
        "private_key": TEST_RSA,
        "token_uri": format!("{}/token", mock.uri()),
        "project_id": "proj-1"
    })
    .to_string();
    let created = channel::create_channel(
        &pool,
        &config.encryption_key,
        ChannelInput {
            name: "gemini-sa".into(),
            key,
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            models: ChannelModelInput::list("gemini-2.5-flash"),
            upstream_protocol: "gemini".into(),
            auth_style: AuthStyle::GcpJson.as_str().into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let auth = upstream_auth::authorize(&pool, &config.encryption_key, &created)
        .await
        .unwrap();
    assert_eq!(auth.secret, "ya29.test");
    assert!(auth
        .headers()
        .iter()
        .any(|(k, v)| k == "authorization" && v == "Bearer ya29.test"));
    assert!(auth
        .headers()
        .iter()
        .any(|(k, v)| k == "x-goog-user-project" && v == "proj-1"));
}

#[tokio::test]
async fn openai_wif_exchanges_identity_token() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "oai-wif",
            "expires_in": 600
        })))
        .mount(&mock)
        .await;

    let (pool, config, _db) = setup().await;
    let extra = AuthExtra {
        identity_provider_id: "idp_1".into(),
        service_account_id: "svc_1".into(),
        token_url: format!("{}/oauth/token", mock.uri()),
        ..AuthExtra::default()
    };
    let created = channel::create_channel(
        &pool,
        &config.encryption_key,
        ChannelInput {
            name: "openai-wif".into(),
            key: "header.payload.sig".into(),
            base_url: "https://api.openai.com/v1".into(),
            models: ChannelModelInput::list("gpt-4o-mini"),
            auth_style: AuthStyle::OpenaiWif.as_str().into(),
            auth_extra: extra.to_stored(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let auth = upstream_auth::authorize(&pool, &config.encryption_key, &created)
        .await
        .unwrap();
    assert_eq!(auth.secret, "oai-wif");
}

#[tokio::test]
async fn rejects_incomplete_service_account() {
    let (pool, config, _db) = setup().await;
    let err = channel::create_channel(
        &pool,
        &config.encryption_key,
        ChannelInput {
            name: "bad".into(),
            key: "{\"type\":\"service_account\"}".into(),
            base_url: "https://example.com".into(),
            models: ChannelModelInput::list("m"),
            auth_style: "gcp_json".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("service account"));
}
