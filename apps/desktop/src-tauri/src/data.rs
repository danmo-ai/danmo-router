//! Desktop data directory, generated encryption key, and persisted shell settings.
//! Packaged builds never read the repository `.env`.

use anyhow::{bail, Context, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const APP_DIR_NAME: &str = "Danmo Router";
pub const DB_FILE: &str = "danmo.db";
pub const KEY_FILE: &str = "ENCRYPTION_KEY";
pub const SETTINGS_FILE: &str = "desktop.json";
pub const ADMIN_USERNAME: &str = "admin";
const DEFAULT_ADMIN_PASSWORD: &str = "admin123";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    /// When true the HTTP listener binds `0.0.0.0` so LAN clients can reach Relay and Portals.
    #[serde(default)]
    pub lan: bool,
    /// Last successfully bound port; reused on the next launch when still free.
    #[serde(default)]
    pub port: Option<u16>,
}

/// System application-data directory for this app.
///
/// macOS: `~/Library/Application Support/Danmo Router/`
pub fn app_data_dir() -> Result<PathBuf> {
    if let Some(override_dir) = std::env::var_os("DANMO_DESKTOP_DATA_DIR") {
        if !override_dir.is_empty() {
            return Ok(PathBuf::from(override_dir));
        }
    }
    platform_data_dir()
}

fn platform_data_dir() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home)
            .join("Library/Application Support")
            .join(APP_DIR_NAME))
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
        Ok(PathBuf::from(appdata).join(APP_DIR_NAME))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return Ok(PathBuf::from(xdg).join(APP_DIR_NAME));
            }
        }
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join(".local/share").join(APP_DIR_NAME))
    }
}

pub fn ensure_data_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(())
}

pub fn db_path(dir: &Path) -> PathBuf {
    dir.join(DB_FILE)
}

pub fn sqlite_url(dir: &Path) -> String {
    format!("sqlite://{}?mode=rwc", db_path(dir).display())
}

pub fn load_or_create_encryption_key(dir: &Path) -> Result<[u8; 32]> {
    let path = dir.join(KEY_FILE);
    if path.is_file() {
        let hex_key = fs::read_to_string(&path)
            .with_context(|| format!("read {}", path.display()))?
            .trim()
            .to_string();
        return parse_encryption_key(&hex_key);
    }

    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    let hex_key = hex::encode(key);
    fs::write(&path, format!("{hex_key}\n"))
        .with_context(|| format!("write {}", path.display()))?;
    restrict_key_permissions(&path)?;
    Ok(key)
}

fn parse_encryption_key(hex_key: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(hex_key).context("ENCRYPTION_KEY must be hex")?;
    if bytes.len() != 32 {
        bail!("ENCRYPTION_KEY must be 32 bytes (64 hex chars)");
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn restrict_key_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 600 {}", path.display()))?;
    }
    let _ = path;
    Ok(())
}

pub fn load_settings(dir: &Path) -> Result<Settings> {
    let path = dir.join(SETTINGS_FILE);
    if !path.is_file() {
        return Ok(Settings::default());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))
}

pub fn save_settings(dir: &Path, settings: &Settings) -> Result<()> {
    let path = dir.join(SETTINGS_FILE);
    let raw = serde_json::to_string_pretty(settings)?;
    fs::write(&path, format!("{raw}\n")).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

pub fn validate_admin_password(password: &str, confirm: &str) -> Result<()> {
    if password != confirm {
        bail!("两次输入的密码不一致");
    }
    if password.len() < 6 {
        bail!("密码至少 6 个字符");
    }
    if password == DEFAULT_ADMIN_PASSWORD {
        bail!("请设置新的管理员密码，不要使用默认密码");
    }
    Ok(())
}

/// True when the SQLite file already has the seeded admin user.
pub async fn admin_user_exists(dir: &Path) -> Result<bool> {
    let path = db_path(dir);
    if !path.is_file() {
        return Ok(false);
    }
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
        .with_context(|| format!("sqlite URL for {}", path.display()))?
        .create_if_missing(false);
    let mut conn = match opts.connect().await {
        Ok(conn) => conn,
        Err(_) => return Ok(false),
    };
    let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM users WHERE username = ?")
        .bind(ADMIN_USERNAME)
        .fetch_optional(&mut conn)
        .await
        .ok()
        .flatten();
    let _ = conn.close().await;
    Ok(row.is_some())
}

pub fn unused_admin_password() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn relay_url(host: &str, port: u16) -> String {
    format!("http://{host}:{port}/v1")
}

pub fn portal_origin(host: &str, port: u16) -> String {
    format!("http://{host}:{port}")
}

pub fn advertised_host(lan: bool) -> String {
    if !lan {
        return "127.0.0.1".into();
    }
    lan_ipv4().unwrap_or_else(|| "127.0.0.1".into())
}

pub fn bind_host(lan: bool) -> &'static str {
    if lan {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    }
}

fn lan_ipv4() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => {
            Some(ip.to_string())
        }
        _ => None,
    }
}

pub fn cors_origins(lan: bool, port: u16) -> Vec<String> {
    let mut origins = vec![
        portal_origin("127.0.0.1", port),
        portal_origin("localhost", port),
    ];
    if lan {
        let host = advertised_host(true);
        if host != "127.0.0.1" {
            origins.push(portal_origin(&host, port));
        }
    }
    origins
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rejects_default_and_short_passwords() {
        assert!(validate_admin_password("admin123", "admin123").is_err());
        assert!(validate_admin_password("short", "short").is_err());
        assert!(validate_admin_password("secret1", "secret2").is_err());
        validate_admin_password("secret1", "secret1").unwrap();
    }

    #[test]
    fn generates_and_reloads_encryption_key() {
        let dir = TempDir::new().unwrap();
        let first = load_or_create_encryption_key(dir.path()).unwrap();
        let second = load_or_create_encryption_key(dir.path()).unwrap();
        assert_eq!(first, second);
        let stored = fs::read_to_string(dir.path().join(KEY_FILE)).unwrap();
        assert_eq!(stored.trim().len(), 64);
    }

    #[test]
    fn settings_round_trip() {
        let dir = TempDir::new().unwrap();
        let settings = Settings {
            lan: true,
            port: Some(3456),
        };
        save_settings(dir.path(), &settings).unwrap();
        assert_eq!(load_settings(dir.path()).unwrap(), settings);
    }

    #[test]
    fn relay_url_includes_v1() {
        assert_eq!(relay_url("127.0.0.1", 3000), "http://127.0.0.1:3000/v1");
    }

    #[test]
    fn default_bind_is_loopback() {
        assert_eq!(bind_host(false), "127.0.0.1");
        assert_eq!(bind_host(true), "0.0.0.0");
        assert_eq!(advertised_host(false), "127.0.0.1");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_data_dir_matches_plan() {
        let dir = platform_data_dir().unwrap();
        assert!(dir.ends_with("Library/Application Support/Danmo Router"));
    }
}
