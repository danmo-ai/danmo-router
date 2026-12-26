//! All-in-one HTTP: shared API merge, Portal static files, and `/` → admin.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use danmo_core::config::Config;
use danmo_core::db::connect;
use danmo_server::{all_in_one_router, PortalDirs};
use http_body_util::BodyExt;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

struct Fixture {
    app: Router,
    _db: TempDir,
    _admin: TempDir,
    _user: TempDir,
}

async fn boot_with_portals() -> Fixture {
    let db = tempfile::tempdir().unwrap();
    let admin = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    write_portal(admin.path(), "admin-shell", "admin-asset");
    write_portal(user.path(), "user-shell", "user-asset");

    let mut config = Config::from_env().unwrap();
    config.database_url = format!(
        "sqlite://{}?mode=rwc",
        db.path().join("all-in-one.db").display()
    );
    config.seed_demo = false;
    config.admin_username = "admin".into();
    config.admin_password = "admin123".into();
    let config = Arc::new(config);
    let pool = connect(&config).await.unwrap();
    let portals = PortalDirs {
        admin: Some(admin.path().to_path_buf()),
        user: Some(user.path().to_path_buf()),
    };
    let app = all_in_one_router(pool, config, &portals)
        .route("/healthz", axum::routing::get(|| async { "ok" }));
    Fixture {
        app,
        _db: db,
        _admin: admin,
        _user: user,
    }
}

fn write_portal(dir: &Path, marker: &str, asset: &str) {
    fs::create_dir_all(dir.join("assets")).unwrap();
    fs::write(
        dir.join("index.html"),
        format!("<!doctype html><title>{marker}</title>"),
    )
    .unwrap();
    fs::write(dir.join("assets/app.js"), asset).unwrap();
}

async fn get(app: &Router, path: &str) -> (StatusCode, String, Option<String>) {
    let resp = app
        .clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let location = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        location,
    )
}

#[tokio::test]
async fn root_enters_admin_portal() {
    let fx = boot_with_portals().await;
    let (status, _, location) = get(&fx.app, "/").await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(location.as_deref(), Some("/admin/"));
}

#[tokio::test]
async fn portals_serve_index_assets_and_spa_fallback() {
    let fx = boot_with_portals().await;

    let (status, body, _) = get(&fx.app, "/admin").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("admin-shell"), "{body}");

    let (status, body, _) = get(&fx.app, "/admin/").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("admin-shell"), "{body}");

    let (status, body, _) = get(&fx.app, "/admin/assets/app.js").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, "admin-asset");

    let (status, body, _) = get(&fx.app, "/admin/channels").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("admin-shell"), "{body}");

    let (status, body, _) = get(&fx.app, "/user").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("user-shell"), "{body}");

    let (status, body, _) = get(&fx.app, "/user/").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("user-shell"), "{body}");

    let (status, body, _) = get(&fx.app, "/user/tokens").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("user-shell"), "{body}");
}

#[tokio::test]
async fn api_paths_stay_on_existing_prefixes() {
    let fx = boot_with_portals().await;

    let (status, body, _) = get(&fx.app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "ok");

    let resp = fx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/admin/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username": "admin", "password": "admin123"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (status, body, _) = get(&fx.app, "/api/user/captcha").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let resp = fx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn api_only_router_keeps_health_and_login_without_portals() {
    let db = tempfile::tempdir().unwrap();
    let mut config = Config::from_env().unwrap();
    config.database_url = format!(
        "sqlite://{}?mode=rwc",
        db.path().join("api-only.db").display()
    );
    config.seed_demo = false;
    let config = Arc::new(config);
    let pool = connect(&config).await.unwrap();
    let app = all_in_one_router(pool, config, &PortalDirs::default())
        .route("/healthz", axum::routing::get(|| async { "ok" }));

    let (status, body, _) = get(&app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "ok");

    let (status, _, _) = get(&app, "/admin/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
