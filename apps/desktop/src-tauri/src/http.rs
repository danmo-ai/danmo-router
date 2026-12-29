//! Bind, migrate, and restart the all-in-one HTTP listener used by the desktop shell.

use crate::data::{
    advertised_host, bind_host, cors_origins, relay_url, sqlite_url, unused_admin_password,
    Settings, ADMIN_USERNAME,
};
use anyhow::{bail, Context, Result};
use danmo_core::config::HealthConfig;
use danmo_core::{connect, Config, DbPool};
use danmo_server::{all_in_one_router, serve_with_shutdown, with_http_stack, PortalDirs};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tracing::{info, warn};

const PREFERRED_PORT: u16 = 3000;

pub struct HttpRuntime {
    pub pool: DbPool,
    pub port: u16,
    pub lan: bool,
    pub relay_url: String,
    shutdown: Option<oneshot::Sender<()>>,
    portals: PortalDirs,
    encryption_key: [u8; 32],
    data_dir: PathBuf,
}

impl HttpRuntime {
    pub async fn start(
        data_dir: PathBuf,
        encryption_key: [u8; 32],
        admin_password: String,
        settings: &Settings,
        portals: PortalDirs,
    ) -> Result<Self> {
        let mut runtime = Self {
            pool: connect_db(&data_dir, encryption_key, &admin_password).await?,
            port: 0,
            lan: settings.lan,
            relay_url: String::new(),
            shutdown: None,
            portals,
            encryption_key,
            data_dir,
        };
        runtime.listen(settings.port).await?;
        Ok(runtime)
    }

    pub async fn set_lan(&mut self, lan: bool) -> Result<()> {
        if self.lan == lan {
            return Ok(());
        }
        self.stop().await;
        self.lan = lan;
        self.listen(Some(self.port)).await
    }

    pub async fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        // Give the previous listener a moment to release the port before rebinding.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    async fn listen(&mut self, preferred: Option<u16>) -> Result<()> {
        let host = bind_host(self.lan);
        let (listener, port) = bind_listener(host, preferred).await?;
        let advertised = advertised_host(self.lan);
        let config = Arc::new(desktop_config(
            &self.data_dir,
            self.encryption_key,
            host,
            port,
            self.lan,
            &advertised,
        ));
        let app = with_http_stack(
            &config,
            all_in_one_router(self.pool.clone(), config.clone(), &self.portals),
        );
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            if let Err(err) = serve_with_shutdown("danmo-desktop", listener, app, async {
                let _ = rx.await;
            })
            .await
            {
                warn!(error = %err, "desktop HTTP server stopped");
            }
        });
        wait_until_ready(port).await?;
        self.port = port;
        self.relay_url = relay_url(&advertised, port);
        self.shutdown = Some(tx);
        info!(%host, port, lan = self.lan, relay = %self.relay_url, "desktop HTTP ready");
        Ok(())
    }
}

async fn connect_db(
    data_dir: &Path,
    encryption_key: [u8; 32],
    admin_password: &str,
) -> Result<DbPool> {
    let mut config = desktop_config(
        data_dir,
        encryption_key,
        "127.0.0.1",
        PREFERRED_PORT,
        false,
        "127.0.0.1",
    );
    config.admin_password = admin_password.to_string();
    connect(&config).await.context("migrate desktop database")
}

fn desktop_config(
    data_dir: &Path,
    encryption_key: [u8; 32],
    host: &str,
    port: u16,
    lan: bool,
    advertised: &str,
) -> Config {
    Config {
        host: host.to_string(),
        port,
        database_url: sqlite_url(data_dir),
        encryption_key,
        admin_username: ADMIN_USERNAME.into(),
        admin_password: unused_admin_password(),
        default_user_quota: 500_000,
        relay_max_retries: 2,
        relay_user_concurrency: 4,
        relay_instance_concurrency: 32,
        relay_user_qps: 5,
        relay_instance_qps: 50,
        relay_legacy_concurrency: 4,
        relay_legacy_qps: 10,
        session_ttl_hours: 168,
        log_retention_days: 30,
        cors_origins: cors_origins(lan, port),
        health: HealthConfig::default(),
        seed_demo: false,
        public_relay_url: relay_url(advertised, port),
    }
}

async fn bind_listener(host: &str, preferred: Option<u16>) -> Result<(TcpListener, u16)> {
    if let Some(port) = preferred.filter(|p| *p != 0) {
        match TcpListener::bind(format!("{host}:{port}")).await {
            Ok(listener) => return Ok((listener, port)),
            Err(err) => warn!(port, error = %err, "preferred desktop port is busy"),
        }
    }
    match TcpListener::bind(format!("{host}:{PREFERRED_PORT}")).await {
        Ok(listener) => Ok((listener, PREFERRED_PORT)),
        Err(_) => {
            let listener = TcpListener::bind(format!("{host}:0"))
                .await
                .with_context(|| format!("bind {host}"))?;
            let port = listener.local_addr()?.port();
            Ok((listener, port))
        }
    }
}

async fn wait_until_ready(port: u16) -> Result<()> {
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse()?;
    for _ in 0..50 {
        if healthz_ok(addr).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    bail!("desktop HTTP server did not become ready on {addr}");
}

async fn healthz_ok(addr: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect(addr).await else {
        return false;
    };
    let req = b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(req).await.is_err() {
        return false;
    }
    let mut buf = vec![0u8; 128];
    let Ok(n) = stream.read(&mut buf).await else {
        return false;
    };
    String::from_utf8_lossy(&buf[..n]).contains("200")
}

pub fn resolve_portal_dirs(resource_dir: Option<PathBuf>) -> PortalDirs {
    PortalDirs {
        admin: resolve_one(resource_dir.as_deref(), "admin", "apps/admin/dist"),
        user: resolve_one(resource_dir.as_deref(), "user", "apps/user/dist"),
    }
}

fn resolve_one(resource_dir: Option<&Path>, name: &str, repo_rel: &str) -> Option<PathBuf> {
    portal_candidates(
        resource_dir,
        name,
        repo_rel,
        std::env::current_exe().ok().as_deref(),
        prefer_bundled_portals(),
    )
    .into_iter()
    .find(|path| is_portal_dir(path))
}

/// Packaged release builds must serve the Portals copied into the app bundle.
/// `CARGO_MANIFEST_DIR` is compiled in, so a `.app` launched on the build
/// machine would otherwise pick up `apps/{admin,user}/dist`. After
/// `make portals-build` those dirs hold production `/assets/` files, which
/// 404 under `/admin/` and `/user/`.
fn prefer_bundled_portals() -> bool {
    !cfg!(debug_assertions)
}

fn portal_candidates(
    resource_dir: Option<&Path>,
    name: &str,
    repo_rel: &str,
    exe: Option<&Path>,
    prefer_bundled: bool,
) -> Vec<PathBuf> {
    let repo = [
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(name)
            .join("dist"),
        PathBuf::from(repo_rel),
    ];
    let mut bundled = Vec::new();
    if let Some(dir) = resource_dir {
        bundled.push(dir.join("portals").join(name));
    }
    if let Some(exe) = exe {
        if let Some(dir) = exe.parent() {
            bundled.push(dir.join("portals").join(name));
        }
    }

    let mut candidates = Vec::new();
    if prefer_bundled {
        candidates.extend(bundled);
        candidates.extend(repo);
    } else {
        // `cargo run` / unpackaged debug: prefer the repo Vite build over any leftover
        // files Tauri may have copied next to the debug binary.
        candidates.extend(repo);
        candidates.extend(bundled);
    }
    candidates
}

fn is_portal_dir(path: &Path) -> bool {
    path.join("index.html").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{ensure_data_dir, load_or_create_encryption_key};
    use tempfile::TempDir;

    #[tokio::test]
    async fn first_connect_seeds_chosen_password_and_skips_demo() {
        let dir = TempDir::new().unwrap();
        ensure_data_dir(dir.path()).unwrap();
        let key = load_or_create_encryption_key(dir.path()).unwrap();
        let pool = connect_db(dir.path(), key, "chosen-pass").await.unwrap();
        let user = danmo_core::services::user::authenticate(&pool, "admin", "chosen-pass")
            .await
            .unwrap();
        assert!(user.is_admin());
        assert!(
            danmo_core::services::user::authenticate(&pool, "admin", "admin123")
                .await
                .is_err()
        );
        let demo: Option<(i64,)> = sqlx::query_as("SELECT id FROM users WHERE username = ?")
            .bind("demo")
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert!(demo.is_none());
    }

    fn write_portal(dir: &std::path::Path, marker: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("index.html"),
            format!("<!doctype html><title>{marker}</title>"),
        )
        .unwrap();
    }

    #[test]
    fn packaged_release_prefers_bundled_portals_over_repo_dist() {
        let resource = PathBuf::from("/bundle/Resources");
        let exe = PathBuf::from("/bundle/MacOS/danmo-desktop");
        let bundled = portal_candidates(
            Some(resource.as_path()),
            "admin",
            "apps/admin/dist",
            Some(exe.as_path()),
            true,
        );
        assert_eq!(bundled[0], resource.join("portals").join("admin"));
        assert!(
            bundled
                .iter()
                .position(|path| path.ends_with(Path::new("admin").join("dist")))
                .unwrap()
                > 0
        );

        let debug = portal_candidates(
            Some(resource.as_path()),
            "admin",
            "apps/admin/dist",
            Some(exe.as_path()),
            false,
        );
        assert!(debug[0].ends_with(Path::new("admin").join("dist")));
        assert_eq!(
            debug.last().unwrap(),
            &exe.parent().unwrap().join("portals").join("admin")
        );
    }

    async fn http_get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn runtime_serves_health_and_portals_then_rebinds_for_lan() {
        let dir = TempDir::new().unwrap();
        ensure_data_dir(dir.path()).unwrap();
        let key = load_or_create_encryption_key(dir.path()).unwrap();
        let admin = dir.path().join("admin-portal");
        let user = dir.path().join("user-portal");
        write_portal(&admin, "admin-shell");
        write_portal(&user, "user-shell");

        let mut runtime = HttpRuntime::start(
            dir.path().to_path_buf(),
            key,
            "chosen-pass".into(),
            &Settings::default(),
            PortalDirs {
                admin: Some(admin),
                user: Some(user),
            },
        )
        .await
        .unwrap();

        let health = http_get(runtime.port, "/healthz").await;
        assert!(health.contains("200"), "{health}");
        assert!(health.contains("ok"), "{health}");

        let admin_page = http_get(runtime.port, "/admin/").await;
        assert!(admin_page.contains("admin-shell"), "{admin_page}");
        let user_page = http_get(runtime.port, "/user/").await;
        assert!(user_page.contains("user-shell"), "{user_page}");
        assert_eq!(
            runtime.relay_url,
            format!("http://127.0.0.1:{}/v1", runtime.port)
        );

        let port = runtime.port;
        runtime.set_lan(true).await.unwrap();
        assert_eq!(runtime.port, port);
        let health = http_get(runtime.port, "/healthz").await;
        assert!(health.contains("ok"), "{health}");
        runtime.stop().await;
    }
}
