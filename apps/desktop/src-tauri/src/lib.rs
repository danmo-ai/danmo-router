//! Danmo Router desktop shell: local all-in-one HTTP plus a Tauri window.

mod data;
mod http;

use crate::data::{
    admin_user_exists, app_data_dir, ensure_data_dir, load_or_create_encryption_key, load_settings,
    save_settings, unused_admin_password, validate_admin_password, Settings,
};
use crate::http::{resolve_portal_dirs, HttpRuntime};
use anyhow::{anyhow, Result};
use danmo_server::{init_tracing, PortalDirs};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::webview::WebviewBuilder;
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, RunEvent, WebviewUrl, Window, WindowEvent,
};
use tauri_plugin_clipboard_manager::ClipboardExt;

const BAR_HEIGHT: f64 = 52.0;
const WINDOW_WIDTH: f64 = 1280.0;
const WINDOW_HEIGHT: f64 = 840.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Portal {
    Admin,
    User,
}

impl Portal {
    fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::User => "user",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "admin" => Ok(Self::Admin),
            "user" => Ok(Self::User),
            other => Err(anyhow!("unknown portal '{other}'")),
        }
    }
}

struct AppState {
    data_dir: std::path::PathBuf,
    encryption_key: [u8; 32],
    settings: Mutex<Settings>,
    needs_setup: AtomicBool,
    portal: Mutex<Portal>,
    http: tokio::sync::Mutex<Option<HttpRuntime>>,
    portals: PortalDirs,
}

#[derive(Serialize)]
struct DesktopSnapshot {
    needs_setup: bool,
    portal: &'static str,
    lan: bool,
    relay_url: String,
    port: u16,
}

pub fn run() {
    init_tracing();
    let mut builder = tauri::Builder::default();

    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }));
    }

    builder
        .plugin(tauri_plugin_clipboard_manager::init())
        .invoke_handler(tauri::generate_handler![
            desktop_state,
            complete_setup,
            switch_portal,
            set_lan
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            tauri::async_runtime::block_on(bootstrap(&handle))?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Danmo Router")
        .run(|app, event| {
            if let RunEvent::ExitRequested { api, code, .. } = event {
                // Keep Relay alive after the last window is hidden; tray Quit sets an exit code.
                if code.is_none() {
                    api.prevent_exit();
                    hide_main_window(app);
                }
            }
        });
}

async fn bootstrap(app: &AppHandle) -> Result<()> {
    let data_dir = app_data_dir()?;
    ensure_data_dir(&data_dir)?;
    let encryption_key = load_or_create_encryption_key(&data_dir)?;
    let settings = load_settings(&data_dir)?;
    let needs_setup = !admin_user_exists(&data_dir).await?;
    let resource_dir = app.path().resource_dir().ok();
    let portals = resolve_portal_dirs(resource_dir);

    app.manage(AppState {
        data_dir: data_dir.clone(),
        encryption_key,
        settings: Mutex::new(settings.clone()),
        needs_setup: AtomicBool::new(needs_setup),
        portal: Mutex::new(Portal::Admin),
        http: tokio::sync::Mutex::new(None),
        portals,
    });

    create_tray(app)?;
    let window = create_main_window(app)?;

    if !needs_setup {
        start_http(app, unused_admin_password()).await?;
        attach_portals(app, &window).await?;
        layout_window(app, &window)?;
        load_portal_urls(app).await?;
    } else {
        layout_window(app, &window)?;
    }
    Ok(())
}

fn create_main_window(app: &AppHandle) -> Result<Window> {
    let window = tauri::Window::builder(app, "main")
        .title("Danmo Router")
        .inner_size(WINDOW_WIDTH, WINDOW_HEIGHT)
        .min_inner_size(880.0, 560.0)
        .build()?;

    window.add_child(
        WebviewBuilder::new("shell", WebviewUrl::App("index.html".into())),
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(WINDOW_WIDTH, WINDOW_HEIGHT),
    )?;

    let handle = app.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide_main_window(&handle);
        }
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
            if let Some(window) = handle.get_window("main") {
                let _ = layout_window(&handle, &window);
            }
        }
        _ => {}
    });

    Ok(window)
}

fn create_tray(app: &AppHandle) -> Result<()> {
    let open = MenuItem::with_id(app, "open", "打开窗口", true, None::<&str>)?;
    let copy = MenuItem::with_id(app, "copy-relay", "复制 Relay 地址", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &copy, &quit])?;

    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(true)
        .tooltip("Danmo Router")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main_window(app),
            "copy-relay" => {
                if let Err(err) = copy_relay_url(app) {
                    tracing::warn!(error = %err, "copy Relay URL failed");
                }
            }
            "quit" => app.exit(0),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn copy_relay_url(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let url = tauri::async_runtime::block_on(async {
        state
            .http
            .lock()
            .await
            .as_ref()
            .map(|http| http.relay_url.clone())
            .unwrap_or_default()
    });
    if url.is_empty() {
        return Err(anyhow!("Relay is not listening yet"));
    }
    app.clipboard()
        .write_text(url)
        .map_err(|err| anyhow!(err.to_string()))?;
    Ok(())
}

async fn start_http(app: &AppHandle, admin_password: String) -> Result<()> {
    let state = app.state::<AppState>();
    let settings = state.settings.lock().expect("settings").clone();
    let runtime = HttpRuntime::start(
        state.data_dir.clone(),
        state.encryption_key,
        admin_password,
        &settings,
        state.portals.clone(),
    )
    .await?;
    {
        let mut stored = state.settings.lock().expect("settings");
        stored.port = Some(runtime.port);
        save_settings(&state.data_dir, &stored)?;
    }
    *state.http.lock().await = Some(runtime);
    Ok(())
}

async fn attach_portals(app: &AppHandle, window: &Window) -> Result<()> {
    let port = {
        let state = app.state::<AppState>();
        let http = state.http.lock().await;
        http.as_ref()
            .map(|runtime| runtime.port)
            .ok_or_else(|| anyhow!("HTTP server is not running"))?
    };
    let size = content_size(window)?;
    let admin_url = format!("http://127.0.0.1:{port}/admin/");
    let user_url = format!("http://127.0.0.1:{port}/user/");

    if app.get_webview("admin").is_none() {
        window.add_child(
            WebviewBuilder::new("admin", WebviewUrl::External(admin_url.parse()?)),
            LogicalPosition::new(0.0, BAR_HEIGHT),
            size,
        )?;
    }
    if app.get_webview("user").is_none() {
        let user = window.add_child(
            WebviewBuilder::new("user", WebviewUrl::External(user_url.parse()?)),
            LogicalPosition::new(0.0, BAR_HEIGHT),
            size,
        )?;
        user.hide()?;
    }
    Ok(())
}

/// Navigate after the child webviews have their final bounds. On Linux a first
/// load that races window mapping can leave the Portal surface blank until reload.
async fn load_portal_urls(app: &AppHandle) -> Result<()> {
    let port = {
        let state = app.state::<AppState>();
        let http = state.http.lock().await;
        http.as_ref()
            .map(|runtime| runtime.port)
            .ok_or_else(|| anyhow!("HTTP server is not running"))?
    };
    if let Some(admin) = app.get_webview("admin") {
        admin.navigate(format!("http://127.0.0.1:{port}/admin/").parse()?)?;
        admin.show()?;
    }
    if let Some(user) = app.get_webview("user") {
        user.navigate(format!("http://127.0.0.1:{port}/user/").parse()?)?;
        user.hide()?;
    }
    Ok(())
}

fn layout_window(app: &AppHandle, window: &Window) -> Result<()> {
    let state = app.state::<AppState>();
    let setup = state.needs_setup.load(Ordering::SeqCst);
    let portal = *state.portal.lock().expect("portal");
    let logical = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);

    if let Some(shell) = app.get_webview("shell") {
        if setup {
            shell.set_position(LogicalPosition::new(0.0, 0.0))?;
            shell.set_size(LogicalSize::new(logical.width, logical.height))?;
        } else {
            shell.set_position(LogicalPosition::new(0.0, 0.0))?;
            shell.set_size(LogicalSize::new(logical.width, BAR_HEIGHT))?;
        }
    }

    if setup {
        return Ok(());
    }

    let content = content_size(window)?;
    for label in ["admin", "user"] {
        if let Some(view) = app.get_webview(label) {
            view.set_position(LogicalPosition::new(0.0, BAR_HEIGHT))?;
            view.set_size(content)?;
            if label == portal.as_str() {
                view.show()?;
            } else {
                view.hide()?;
            }
        }
    }
    Ok(())
}

fn content_size(window: &Window) -> Result<LogicalSize<f64>> {
    let logical = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);
    Ok(LogicalSize::new(
        logical.width,
        (logical.height - BAR_HEIGHT).max(0.0),
    ))
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn hide_main_window(app: &AppHandle) {
    if let Some(window) = app.get_window("main") {
        let _ = window.hide();
    }
}

fn snapshot(state: &AppState, http: Option<&HttpRuntime>) -> DesktopSnapshot {
    let settings = state.settings.lock().expect("settings");
    let portal = *state.portal.lock().expect("portal");
    DesktopSnapshot {
        needs_setup: state.needs_setup.load(Ordering::SeqCst),
        portal: portal.as_str(),
        lan: settings.lan,
        relay_url: http
            .map(|runtime| runtime.relay_url.clone())
            .unwrap_or_default(),
        port: http.map(|runtime| runtime.port).unwrap_or(0),
    }
}

#[tauri::command]
async fn desktop_state(state: tauri::State<'_, AppState>) -> Result<DesktopSnapshot, String> {
    let http = state.http.lock().await;
    Ok(snapshot(&state, http.as_ref()))
}

#[tauri::command]
async fn complete_setup(
    app: AppHandle,
    password: String,
    confirm: String,
) -> Result<DesktopSnapshot, String> {
    validate_admin_password(&password, &confirm).map_err(|err| err.to_string())?;
    {
        let state = app.state::<AppState>();
        if !state.needs_setup.load(Ordering::SeqCst) {
            return Err("管理员密码已经设置".into());
        }
    }
    start_http(&app, password)
        .await
        .map_err(|err| err.to_string())?;
    let window = app
        .get_window("main")
        .ok_or_else(|| "main window missing".to_string())?;
    attach_portals(&app, &window)
        .await
        .map_err(|err| err.to_string())?;
    {
        let state = app.state::<AppState>();
        state.needs_setup.store(false, Ordering::SeqCst);
    }
    layout_window(&app, &window).map_err(|err| err.to_string())?;
    load_portal_urls(&app)
        .await
        .map_err(|err| err.to_string())?;
    let state = app.state::<AppState>();
    let http = state.http.lock().await;
    Ok(snapshot(&state, http.as_ref()))
}

#[tauri::command]
async fn switch_portal(app: AppHandle, portal: String) -> Result<DesktopSnapshot, String> {
    let next = Portal::parse(&portal).map_err(|err| err.to_string())?;
    {
        let state = app.state::<AppState>();
        *state.portal.lock().expect("portal") = next;
    }
    if let Some(window) = app.get_window("main") {
        layout_window(&app, &window).map_err(|err| err.to_string())?;
    }
    let state = app.state::<AppState>();
    let http = state.http.lock().await;
    Ok(snapshot(&state, http.as_ref()))
}

#[tauri::command]
async fn set_lan(app: AppHandle, enabled: bool) -> Result<DesktopSnapshot, String> {
    {
        let state = app.state::<AppState>();
        let mut http = state.http.lock().await;
        let runtime = http
            .as_mut()
            .ok_or_else(|| "HTTP server is not running".to_string())?;
        runtime
            .set_lan(enabled)
            .await
            .map_err(|err| err.to_string())?;
        let mut settings = state.settings.lock().expect("settings");
        settings.lan = enabled;
        settings.port = Some(runtime.port);
        save_settings(&state.data_dir, &settings).map_err(|err| err.to_string())?;
    }

    // Portal pages keep using loopback; reload so a restarted listener is picked up.
    if let Some(admin) = app.get_webview("admin") {
        let _ = admin.eval("window.location.reload()");
    }
    if let Some(user) = app.get_webview("user") {
        let _ = user.eval("window.location.reload()");
    }

    let state = app.state::<AppState>();
    let http = state.http.lock().await;
    Ok(snapshot(&state, http.as_ref()))
}
