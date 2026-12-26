use anyhow::Result;
use axum::http::{header, HeaderValue, Method};
use axum::response::Redirect;
use axum::routing::get;
use axum::Router;
use danmo_admin_api::AdminState;
use danmo_core::{connect, Config, DbPool};
use danmo_relay::RelayState;
use danmo_user_api::UserState;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

/// Built Portal directories served by the all-in-one HTTP process.
#[derive(Clone, Debug, Default)]
pub struct PortalDirs {
    pub admin: Option<PathBuf>,
    pub user: Option<PathBuf>,
}

impl PortalDirs {
    /// `ADMIN_STATIC_DIR` / `USER_STATIC_DIR` when set; otherwise `apps/{admin,user}/dist`
    /// if that tree already contains `index.html`.
    pub fn from_env() -> Self {
        Self {
            admin: resolve_portal_dir("ADMIN_STATIC_DIR", "apps/admin/dist"),
            user: resolve_portal_dir("USER_STATIC_DIR", "apps/user/dist"),
        }
    }
}

pub fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}

pub async fn load_config(default_port: u16) -> Result<(Arc<Config>, DbPool)> {
    let config = Arc::new(Config::from_env_with_default_port(default_port)?);
    let pool = connect(&config).await?;
    Ok((config, pool))
}

/// All-in-one config: default port 3000, and bind `127.0.0.1` when `HOST` is unset.
pub async fn load_all_in_one_config() -> Result<(Arc<Config>, DbPool)> {
    let mut config = Config::from_env_with_default_port(3000)?;
    if std::env::var_os("HOST").is_none() {
        config.host = "127.0.0.1".into();
    }
    let config = Arc::new(config);
    let pool = connect(&config).await?;
    Ok((config, pool))
}

/// Relay + admin API + user API, plus optional `/admin` and `/user` Portal assets.
pub fn all_in_one_router(pool: DbPool, config: Arc<Config>, portals: &PortalDirs) -> Router {
    let mut app = Router::new()
        .merge(danmo_relay::router(RelayState::new(
            pool.clone(),
            config.clone(),
        )))
        .merge(danmo_admin_api::router(AdminState::new(
            pool.clone(),
            config.clone(),
        )))
        .merge(danmo_user_api::router(UserState::new(pool, config)))
        .route("/", get(|| async { Redirect::temporary("/admin/") }));

    if let Some(dir) = portals.admin.as_deref() {
        app = mount_portal(app, "/admin", dir);
    }
    if let Some(dir) = portals.user.as_deref() {
        app = mount_portal(app, "/user", dir);
    }
    app
}

fn resolve_portal_dir(env_name: &str, default_rel: &str) -> Option<PathBuf> {
    match std::env::var_os(env_name) {
        Some(raw) if !raw.is_empty() => Some(PathBuf::from(raw)),
        Some(_) => None,
        None => {
            let path = PathBuf::from(default_rel);
            path.join("index.html").is_file().then_some(path)
        }
    }
}

fn mount_portal(app: Router, prefix: &'static str, dir: &Path) -> Router {
    if !dir.is_dir() {
        warn!(path = %dir.display(), "portal static directory is missing");
    } else if !dir.join("index.html").is_file() {
        warn!(path = %dir.display(), "portal static directory has no index.html");
    }
    let spa = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
    app.nest_service(prefix, spa)
}

pub fn build_cors(origins: &[String]) -> CorsLayer {
    let methods = [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::OPTIONS,
    ];
    let headers = [
        header::AUTHORIZATION,
        header::CONTENT_TYPE,
        header::ACCEPT,
        header::COOKIE,
    ];

    if origins.iter().any(|o| o == "*") {
        return CorsLayer::new()
            .allow_origin(HeaderValue::from_static("*"))
            .allow_methods(methods)
            .allow_headers(headers);
    }

    let list: Vec<HeaderValue> = origins.iter().filter_map(|o| o.parse().ok()).collect();

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(list))
        .allow_methods(methods)
        .allow_headers(headers)
        .allow_credentials(true)
}

/// Attach `/healthz`, request tracing, and CORS. Shared by split binaries and the desktop shell.
pub fn with_http_stack(config: &Config, app: Router) -> Router {
    let cors = build_cors(&config.cors_origins);
    app.route("/healthz", axum::routing::get(|| async { "ok" }))
        .layer(TraceLayer::new_for_http())
        .layer(cors)
}

pub async fn serve(service: &str, config: &Config, app: Router) -> Result<()> {
    let app = with_http_stack(config, app);
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    info!("{service} listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// Serve on an already-bound listener until `shutdown` completes.
pub async fn serve_with_shutdown<F>(
    service: &str,
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: F,
) -> Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let addr = listener.local_addr()?;
    info!("{service} listening on http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}
