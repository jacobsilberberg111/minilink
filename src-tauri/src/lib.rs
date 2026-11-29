mod config;
#[cfg(desktop)]
mod icons;
mod net;
mod remote;
mod ssh;
mod stats;
mod turbo;
#[cfg(windows)]
mod ultra;
mod vdisplay;
mod vnc;

use config::Config;
use russh::client::Msg;
use russh::{ChannelMsg, ChannelWriteHalf};
use serde::Serialize;
use ssh::{shell_quote, ConnectError, FailKind, SshConn};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::ipc::{Channel, InvokeResponseBody};
#[cfg(desktop)]
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
#[cfg(desktop)]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
#[cfg(desktop)]
use tauri::WindowEvent;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, RwLock};

type CmdResult<T> = Result<T, String>;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Status {
    pub configured: bool,
    pub host: String,
    pub display_name: Option<String>,
    pub username: String,
    pub ip: Option<String>,
    pub online: bool,
    pub ssh_port_open: bool,
    pub vnc_port_open: bool,
    pub ssh_connected: bool,
    pub has_password: bool,
    pub error: Option<String>,
    /// "auth" | "hostkey" | "network" | "ssh_off" | "no_password"
    pub error_kind: Option<String>,
    pub stats: Option<stats::Stats>,
    pub last_seen: Option<u64>,
    /// When `online` last flipped.
    pub since: u64,
    pub checked_at: u64,
    /// How the SSH session reaches the Mac: "lan", or through remote access "direct" / "relay".
    pub via: Option<String>,
    /// Round trip to the Mac through remote access, in milliseconds.
    pub rtt_ms: Option<u64>,
}

pub struct AppState {
    config: Mutex<Config>,
    config_path: PathBuf,
    password: Mutex<Option<String>>,
    ssh: RwLock<Option<Arc<SshConn>>>,
    status: Mutex<Status>,
    /// A failure that must not be retried automatically (wrong password, changed host key),
    /// so a background loop never locks the account out.
    blocked: Mutex<Option<(FailKind, String)>>,
    resolved: Mutex<Option<IpAddr>>,
    poke: Notify,
    connect_lock: tokio::sync::Mutex<()>,
    bridge: Mutex<Option<(u16, String)>>,
    turbo_bridge: Mutex<Option<(u16, String)>>,
    /// This device's end of remote access.
    remote: remote::Local,
    /// A local port forwarding to the Mac's Screen Sharing, for Apple's Screen Sharing app when
    /// MiniLink runs on a Mac. Opened the first time it's used.
    screen_forward: tokio::sync::OnceCell<u16>,
    terms: Mutex<HashMap<u32, Arc<ChannelWriteHalf<Msg>>>>,
    next_id: AtomicU32,
    /// Whether the "still in the tray" notice was shown (desktop only).
    #[cfg(desktop)]
    told_about_tray: AtomicBool,
}

impl AppState {
    fn cfg(&self) -> Config {
        self.config.lock().unwrap().clone()
    }

    fn update_cfg(&self, f: impl FnOnce(&mut Config)) {
        let mut c = self.config.lock().unwrap();
        f(&mut c);
        let _ = c.save(&self.config_path);
    }

    async fn conn(&self) -> CmdResult<Arc<SshConn>> {
        match self.ssh.read().await.as_ref() {
            Some(c) if !c.is_closed() => Ok(c.clone()),
            _ => Err("Not connected to the Mac yet. Check the Overview tab.".into()),
        }
    }

    fn password(&self) -> CmdResult<String> {
        self.password.lock().unwrap().clone().ok_or_else(|| "No password saved".to_string())
    }

    fn target(&self, port: u16) -> Option<SocketAddr> {
        let ip = (*self.resolved.lock().unwrap())
            .or_else(|| self.cfg().last_ip.and_then(|s| s.parse().ok()))?;
        Some(SocketAddr::new(ip, port))
    }

    async fn drop_conn(&self) {
        let old = self.ssh.write().await.take();
        if let Some(c) = old {
            c.close().await;
        }
    }
}

fn kind_str(k: FailKind) -> &'static str {
    match k {
        FailKind::Auth => "auth",
        FailKind::HostKey => "hostkey",
        FailKind::Network => "network",
    }
}

/// Opens (or reuses) the SSH connection to the Mac: directly when it's on this network, otherwise
/// through remote access if that's set up.
async fn establish(st: &AppState) -> Result<Arc<SshConn>, ConnectError> {
    let _guard = st.connect_lock.lock().await;
    if let Some(c) = st.ssh.read().await.as_ref() {
        if !c.is_closed() {
            return Ok(c.clone());
        }
    }
    let cfg = st.cfg();
    let password = st.password.lock().unwrap().clone().ok_or(ConnectError {
        kind: FailKind::Auth,
        message: "Enter your Mac password to connect.".into(),
    })?;
    let conn = match connect_lan(st, &cfg, &password).await {
        Ok(conn) => conn,
        // Away from home. (A host key mismatch on the local network may just be another machine
        // at the Mac's old address, so the link gets a say there too.)
        Err(e) if cfg.link_agent.is_some() && e.kind != FailKind::Auth => connect_link(st, &cfg, &password).await?,
        Err(e) => return Err(e),
    };
    st.update_cfg(|c| {
        if c.host_key.is_none() {
            c.host_key = Some(conn.fingerprint.clone());
        }
    });
    *st.blocked.lock().unwrap() = None;
    let conn = Arc::new(conn);
    *st.ssh.write().await = Some(conn.clone());
    Ok(conn)
}

/// For testing remote access from home: act as if the Mac weren't on this network. (Pair with
/// MINILINK_LINK_RELAY_ONLY to also keep the link from connecting directly.)
fn force_remote() -> bool {
    std::env::var_os("MINILINK_FORCE_REMOTE").is_some()
}

async fn connect_lan(st: &AppState, cfg: &Config, password: &str) -> Result<SshConn, ConnectError> {
    let not_found = || ConnectError {
        kind: FailKind::Network,
        message: format!("Couldn't find \"{}\" on your network.", cfg.host),
    };
    if cfg.host.is_empty() || force_remote() {
        return Err(not_found());
    }
    let addr = net::resolve(&cfg.host, cfg.ssh_port, cfg.last_ip.as_deref()).await.ok_or_else(not_found)?;
    // With remote access to fall back on, check quickly instead of waiting out a connection timeout.
    if cfg.link_agent.is_some() && !net::port_open(addr.ip(), addr.port()).await {
        return Err(not_found());
    }
    let conn = SshConn::connect(addr, &cfg.username, password, cfg.host_key.clone()).await?;
    st.update_cfg(|c| c.last_ip = Some(addr.ip().to_string()));
    *st.resolved.lock().unwrap() = Some(addr.ip());
    Ok(conn)
}

/// Connects through MiniLink's link to the Mac's SSH, from anywhere.
async fn connect_link(st: &AppState, cfg: &Config, password: &str) -> Result<SshConn, ConnectError> {
    let network = |e: anyhow::Error| ConnectError { kind: FailKind::Network, message: format!("{e:#}") };
    let agent: minilink_link::EndpointId = cfg.link_agent.as_deref().unwrap_or_default().parse().map_err(|_| ConnectError {
        kind: FailKind::Network,
        message: "The saved remote access details are damaged. Set up remote access again.".into(),
    })?;
    let link = st.remote.link().await.map_err(network)?;
    let conn = link.connect(agent).await.map_err(network)?;
    let stream = minilink_link::client::open_tcp(&conn, 22).await.map_err(network)?;
    SshConn::connect_stream(stream, &cfg.username, password, cfg.host_key.clone(), ssh::Via::Link(conn)).await
}

async fn collect_stats(st: &AppState, conn: &SshConn) -> anyhow::Result<stats::Stats> {
    let cmd = format!("/bin/sh -c {}", shell_quote(stats::SCRIPT));
    let out = conn.exec_timeout(&cmd, None, 20).await?;
    let prev = st.status.lock().unwrap().stats.clone();
    let s = stats::parse(&out.stdout_str(), prev.as_ref());
    if s.model.is_empty() && s.mem_total == 0 {
        anyhow::bail!("The Mac sent back stats MiniLink couldn't read");
    }
    let macs: Vec<String> = [&s.mac, &s.mac_en0]
        .into_iter()
        .filter(|m| m.len() == 17)
        .cloned()
        .collect();
    st.update_cfg(|c| {
        for m in macs {
            if !c.mac_addresses.contains(&m) {
                c.mac_addresses.push(m);
            }
        }
        if !s.ip.is_empty() {
            c.last_ip = Some(s.ip.clone());
        }
        if !s.name.is_empty() {
            c.display_name = Some(s.name.clone());
        }
    });
    Ok(s)
}

fn notify(app: &AppHandle, title: &str, body: &str) {
    let st = app.state::<AppState>();
    if !st.cfg().notifications {
        return;
    }
    let _ = app.notification().builder().title(title).body(body).show();
}

fn format_bytes(b: u64) -> String {
    let gb = b as f64 / 1_073_741_824.0;
    if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

#[cfg(desktop)]
fn window_visible(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
        .unwrap_or(false)
}

/// On a phone the app only runs while it's on screen.
#[cfg(mobile)]
fn window_visible(_app: &AppHandle) -> bool {
    true
}

#[cfg(mobile)]
fn update_tray(_app: &AppHandle, _s: &Status) {}

#[cfg(desktop)]
fn update_tray(app: &AppHandle, s: &Status) {
    let Some(tray) = app.tray_by_id("main") else { return };
    let light = if !s.configured {
        icons::Light::Unknown
    } else if s.online {
        icons::Light::Online
    } else {
        icons::Light::Offline
    };
    let _ = tray.set_icon(Some(icons::tray(light)));
    let name = s
        .stats
        .as_ref()
        .map(|x| x.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| s.display_name.clone())
        .unwrap_or_else(|| "Mac mini".into());
    let tip = if !s.configured {
        "MiniLink: not set up".to_string()
    } else if let (true, Some(x)) = (s.online, s.stats.as_ref()) {
        format!(
            "{name}: online\nCPU {:.0}% · RAM {} / {}",
            x.cpu_user + x.cpu_sys,
            format_bytes(x.mem_used),
            format_bytes(x.mem_total)
        )
    } else if s.online {
        format!("{name}: online")
    } else {
        format!("{name}: offline")
    };
    let _ = tray.set_tooltip(Some(tip));
}

/// Background loop: checks whether the Mac is up, keeps SSH alive, samples stats,
/// pushes status to the window and tray, and raises notifications on changes.
async fn monitor(app: AppHandle) {
    let st = app.state::<AppState>();
    let mut prev_online: Option<bool> = None;
    let mut misses = 0u32;
    let mut since = now();
    let mut last_seen: Option<u64> = None;
    let mut disk_warned = false;

    loop {
        let started = Instant::now();
        let cfg = st.cfg();
        let has_password = st.password.lock().unwrap().is_some();
        let mut s = Status {
            configured: cfg.is_configured(),
            host: cfg.host.clone(),
            display_name: cfg.display_name.clone(),
            username: cfg.username.clone(),
            has_password,
            checked_at: now(),
            ..Default::default()
        };

        if s.configured {
            let on_link = st.ssh.read().await.as_ref().is_some_and(|c| c.is_link() && !c.is_closed());
            let addr = if cfg.host.is_empty() || force_remote() {
                None
            } else {
                net::resolve(&cfg.host, cfg.ssh_port, cfg.last_ip.as_deref()).await
            };
            if let Some(a) = addr {
                // An open screen session shows Screen Sharing is up, unless it's going through the link.
                let check_vnc = async {
                    (!on_link && vnc::active_sessions() > 0) || net::port_open(a.ip(), cfg.vnc_port).await
                };
                let (ssh_open, vnc_open) = tokio::join!(net::port_open(a.ip(), cfg.ssh_port), check_vnc);
                s.ssh_port_open = ssh_open;
                s.vnc_port_open = vnc_open;
                if ssh_open || vnc_open {
                    *st.resolved.lock().unwrap() = Some(a.ip());
                    s.ip = Some(a.ip().to_string());
                }
            }
            let lan = s.ssh_port_open || s.vnc_port_open;
            // Remote access is for when the Mac isn't on this network; once it is, go back to direct.
            if lan && on_link {
                st.drop_conn().await;
            }
            let mut via_link = false;
            if !lan && cfg.link_agent.is_some() {
                let blocked = st.blocked.lock().unwrap().clone();
                if let Some((kind, msg)) = blocked {
                    s.error = Some(msg);
                    s.error_kind = Some(kind_str(kind).into());
                } else if has_password {
                    match establish(&st).await {
                        Ok(c) => via_link = c.is_link(),
                        Err(e) => {
                            if e.kind != FailKind::Network {
                                *st.blocked.lock().unwrap() = Some((e.kind, e.message.clone()));
                            }
                            s.error = Some(e.message);
                            s.error_kind = Some(kind_str(e.kind).into());
                        }
                    }
                }
            }
            if via_link {
                // Both go through the SSH session.
                s.ssh_port_open = true;
                s.vnc_port_open = true;
            }
            let reachable = lan || via_link;
            misses = if reachable { 0 } else { misses + 1 };
            // Require two misses in a row before calling it offline, so one dropped probe doesn't alarm.
            s.online = reachable || (prev_online == Some(true) && misses < 2);
            if reachable {
                last_seen = Some(now());
            }

            if s.ssh_port_open {
                let blocked = st.blocked.lock().unwrap().clone();
                if let Some((kind, msg)) = blocked {
                    s.error = Some(msg);
                    s.error_kind = Some(kind_str(kind).into());
                } else if !has_password {
                    s.error = Some("Enter your Mac password to see live stats.".into());
                    s.error_kind = Some("no_password".into());
                } else {
                    match establish(&st).await {
                        Ok(conn) => match collect_stats(&st, &conn).await {
                            Ok(x) => s.stats = Some(x),
                            Err(e) => {
                                s.error = Some(e.to_string());
                                s.error_kind = Some("network".into());
                                st.drop_conn().await;
                            }
                        },
                        Err(e) => {
                            if e.kind != FailKind::Network {
                                *st.blocked.lock().unwrap() = Some((e.kind, e.message.clone()));
                            }
                            s.error = Some(e.message);
                            s.error_kind = Some(kind_str(e.kind).into());
                        }
                    }
                }
            } else if s.vnc_port_open {
                s.error = Some("Remote Login (SSH) is off on the Mac. Screen sharing works, but stats, terminal and files need it.".into());
                s.error_kind = Some("ssh_off".into());
            }
            if !reachable {
                st.drop_conn().await;
            }
            s.ssh_connected = st.ssh.read().await.as_ref().is_some_and(|c| !c.is_closed());
            if let Some(c) = st.ssh.read().await.as_ref().filter(|c| !c.is_closed()) {
                match c.link_path() {
                    Some((relayed, rtt)) => {
                        s.via = Some(if relayed { "relay" } else { "direct" }.into());
                        s.rtt_ms = Some(rtt.as_millis() as u64);
                    }
                    None => s.via = Some("lan".into()),
                }
            }

            if let Some(prev) = prev_online {
                if prev != s.online {
                    since = now();
                    if s.online {
                        notify(&app, "Mac mini is back online", "MiniLink can reach it again.");
                    } else {
                        notify(&app, "Mac mini went offline", "MiniLink can't reach it. It may be asleep, restarting, or unplugged.");
                    }
                }
            }
            prev_online = Some(s.online);

            if let Some(x) = &s.stats {
                if x.disk_total > 0 {
                    let free_pct = x.disk_free as f64 / x.disk_total as f64;
                    if free_pct < 0.08 && !disk_warned {
                        disk_warned = true;
                        notify(&app, "Mac mini is almost out of space", &format!("Only {} free.", format_bytes(x.disk_free)));
                    } else if free_pct > 0.12 {
                        disk_warned = false;
                    }
                }
            }
        }
        s.since = since;
        s.last_seen = last_seen;

        // Keep the last good stats on screen through a single failed sample.
        if s.online && s.stats.is_none() && s.error_kind.as_deref() == Some("network") {
            s.stats = st.status.lock().unwrap().stats.clone();
        }
        *st.status.lock().unwrap() = s.clone();
        let _ = app.emit("status", &s);
        update_tray(&app, &s);

        let interval = if window_visible(&app) { Duration::from_secs(3) } else { Duration::from_secs(20) };
        let wait = interval.saturating_sub(started.elapsed()).max(Duration::from_millis(500));
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = st.poke.notified() => {}
        }
    }
}

#[cfg(desktop)]
fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    // Refresh right away instead of waiting out the slow background interval.
    app.state::<AppState>().poke.notify_one();
}

// ---------- commands: setup & status ----------

#[derive(Serialize)]
struct Settings {
    host: String,
    username: String,
    remember_password: bool,
    has_password: bool,
    notifications: bool,
    close_to_tray: bool,
    host_key: Option<String>,
    mac_addresses: Vec<String>,
    last_ip: Option<String>,
    /// The Mac's remote access id, when this device is set up for it.
    link_agent: Option<String>,
    quiet_wifi: bool,
}

#[tauri::command]
fn get_settings(st: State<'_, AppState>) -> Settings {
    let c = st.cfg();
    Settings {
        host: c.host,
        username: c.username,
        remember_password: c.remember_password,
        has_password: st.password.lock().unwrap().is_some(),
        notifications: c.notifications,
        close_to_tray: c.close_to_tray,
        host_key: c.host_key,
        mac_addresses: c.mac_addresses,
        last_ip: c.last_ip,
        link_agent: c.link_agent,
        quiet_wifi: c.quiet_wifi,
    }
}

#[tauri::command]
fn get_status(st: State<'_, AppState>) -> Status {
    st.status.lock().unwrap().clone()
}

#[tauri::command]
fn update_prefs(st: State<'_, AppState>, notifications: bool, close_to_tray: bool) {
    st.update_cfg(|c| {
        c.notifications = notifications;
        c.close_to_tray = close_to_tray;
    });
}

#[derive(Serialize)]
struct ConnectResult {
    ok: bool,
    kind: Option<String>,
    message: Option<String>,
}

/// Saves the Mac's address and login, then tries to connect right away so the
/// user gets immediate feedback.
#[tauri::command]
async fn connect(
    st: State<'_, AppState>,
    host: String,
    username: String,
    password: String,
    remember: bool,
    ip: Option<String>,
) -> CmdResult<ConnectResult> {
    let host = host.trim().trim_end_matches('.').to_string();
    let username = username.trim().to_string();
    if host.is_empty() || username.is_empty() || password.is_empty() {
        return Err("Fill in the Mac's address, your username and password.".into());
    }
    let old = st.cfg();
    st.drop_conn().await;
    if old.host != host || old.username != username {
        old.delete_password();
    }
    st.update_cfg(|c| {
        if c.host != host {
            c.host_key = None;
            c.mac_addresses.clear();
            c.last_ip = None;
            c.display_name = None;
            c.link_agent = None;
        }
        if ip.is_some() {
            c.last_ip = ip.clone();
        }
        c.host = host.clone();
        c.username = username.clone();
        c.remember_password = remember;
    });
    *st.resolved.lock().unwrap() = None;
    Ok(save_login_and_connect(&st, password, remember).await)
}

/// Keeps the password (saving it if asked), then connects so the user gets immediate feedback.
async fn save_login_and_connect(st: &AppState, password: String, remember: bool) -> ConnectResult {
    *st.password.lock().unwrap() = Some(password.clone());
    *st.blocked.lock().unwrap() = None;

    let cfg = st.cfg();
    if remember {
        if let Err(e) = cfg.store_password(&password) {
            eprintln!("couldn't save password: {e}");
        }
    } else {
        cfg.delete_password();
    }

    let result = match establish(st).await {
        Ok(_) => ConnectResult { ok: true, kind: None, message: None },
        Err(e) => {
            if e.kind != FailKind::Network {
                *st.blocked.lock().unwrap() = Some((e.kind, e.message.clone()));
            }
            ConnectResult { ok: false, kind: Some(kind_str(e.kind).into()), message: Some(e.message) }
        }
    };
    st.poke.notify_one();
    result
}

#[tauri::command]
async fn forget(st: State<'_, AppState>) -> CmdResult<()> {
    st.drop_conn().await;
    let cfg = st.cfg();
    cfg.delete_password();
    st.update_cfg(|c| {
        let keep = Config { notifications: c.notifications, close_to_tray: c.close_to_tray, ..Default::default() };
        *c = keep;
    });
    *st.password.lock().unwrap() = None;
    *st.blocked.lock().unwrap() = None;
    *st.resolved.lock().unwrap() = None;
    *st.status.lock().unwrap() = Status::default();
    st.poke.notify_one();
    Ok(())
}

#[tauri::command]
async fn trust_new_host_key(st: State<'_, AppState>) -> CmdResult<()> {
    st.update_cfg(|c| c.host_key = None);
    *st.blocked.lock().unwrap() = None;
    st.poke.notify_one();
    Ok(())
}

#[tauri::command]
fn refresh(st: State<'_, AppState>) {
    st.poke.notify_one();
}

#[tauri::command]
async fn discover() -> CmdResult<Vec<net::Device>> {
    tokio::task::spawn_blocking(|| net::discover(Duration::from_secs(4)))
        .await
        .map_err(err)?
        .map_err(err)
}

// ---------- commands: screen ----------

#[derive(Serialize)]
struct VncInfo {
    url: String,
    username: String,
    password: String,
    reachable: bool,
}

#[tauri::command]
async fn vnc_info(st: State<'_, AppState>) -> CmdResult<VncInfo> {
    let cfg = st.cfg();
    if !cfg.is_configured() {
        return Err("Set up your Mac first.".into());
    }
    // Through remote access the screen goes through the SSH session; otherwise check the Mac
    // answers on this network.
    let on_link = st.ssh.read().await.as_ref().is_some_and(|c| c.is_link() && !c.is_closed());
    let reachable = on_link || {
        if let Some(a) = net::resolve(&cfg.host, cfg.vnc_port, cfg.last_ip.as_deref()).await {
            *st.resolved.lock().unwrap() = Some(a.ip());
        }
        match st.target(cfg.vnc_port) {
            Some(a) => net::port_open(a.ip(), a.port()).await,
            None => false,
        }
    };
    let (port, token) = st.bridge.lock().unwrap().clone().ok_or("Screen bridge isn't running")?;
    Ok(VncInfo {
        url: format!("ws://127.0.0.1:{port}/{token}"),
        username: cfg.username,
        password: st.password.lock().unwrap().clone().unwrap_or_default(),
        reachable,
    })
}

#[tauri::command]
async fn clipboard_to_mac(st: State<'_, AppState>, text: String) -> CmdResult<()> {
    let conn = st.conn().await?;
    conn.exec_timeout("LANG=en_US.UTF-8 pbcopy", Some(text.as_bytes()), 10).await.map_err(err)?;
    Ok(())
}

#[tauri::command]
async fn clipboard_from_mac(st: State<'_, AppState>) -> CmdResult<String> {
    let conn = st.conn().await?;
    let out = conn.exec_timeout("LANG=en_US.UTF-8 pbpaste", None, 10).await.map_err(err)?;
    Ok(out.stdout_str())
}

// ---------- commands: power ----------

#[tauri::command]
async fn power(st: State<'_, AppState>, action: String) -> CmdResult<()> {
    let conn = st.conn().await?;
    match action.as_str() {
        "restart" | "shutdown" => {
            let flag = if action == "restart" { "-r" } else { "-h" };
            let password = st.password()?;
            // The connection drops as the Mac goes down, so a timeout here is success.
            match conn.sudo(&format!("shutdown {flag} now"), &password, 8).await {
                Err(e) if e.to_string().contains("sudo") || e.to_string().contains("administrator") => {
                    return Err(e.to_string())
                }
                _ => {}
            }
        }
        "sleep" => {
            let _ = conn.exec_timeout("pmset sleepnow", None, 6).await;
        }
        "display_off" => {
            conn.exec_timeout("pmset displaysleepnow", None, 6).await.map_err(err)?;
        }
        _ => return Err(format!("Unknown action {action}")),
    }
    st.poke.notify_one();
    Ok(())
}

/// Wakes the Mac's display by declaring user activity. A headless Mac's display sleeps
/// like any other, and Screen Sharing then shows a black picture until something wakes it.
#[tauri::command]
async fn wake_display(st: State<'_, AppState>) -> CmdResult<()> {
    let conn = st.conn().await?;
    // A wake-up sent from the SSH session doesn't reach the display on recent macOS, so send it
    // from inside the user's login session (launchctl asuser needs sudo). Fall back to the plain one.
    if let Ok(password) = st.password() {
        if let Ok(out) = conn.exec_timeout("id -u", None, 5).await {
            let uid = out.stdout_str().trim().to_string();
            if !uid.is_empty() && uid.chars().all(|c| c.is_ascii_digit()) {
                let cmd = format!("launchctl asuser {uid} /usr/bin/caffeinate -u -t 3");
                if matches!(conn.sudo(&cmd, &password, 10).await, Ok(o) if o.code == Some(0)) {
                    return Ok(());
                }
            }
        }
    }
    conn.exec_timeout("caffeinate -u -t 2", None, 6).await.map_err(err)?;
    Ok(())
}

#[tauri::command]
async fn wake(st: State<'_, AppState>) -> CmdResult<usize> {
    let cfg = st.cfg();
    let n = net::wake(&cfg.mac_addresses, cfg.last_ip.as_deref()).await.map_err(err)?;
    st.poke.notify_one();
    Ok(n)
}

/// Turns on the power settings a headless, always-on Mac wants.
#[tauri::command]
async fn make_always_on(st: State<'_, AppState>) -> CmdResult<String> {
    let conn = st.conn().await?;
    let password = st.password()?;
    let script = "pmset -a sleep 0 disksleep 0 womp 1 autorestart 1 tcpkeepalive 1 && \
                  (systemsetup -setrestartfreeze on >/dev/null 2>&1 || true) && pmset -g";
    let out = conn.sudo(script, &password, 20).await.map_err(err)?;
    if out.code != Some(0) {
        return Err(format!("pmset failed: {}", out.stderr_str().trim()));
    }
    st.poke.notify_one();
    Ok(out.stdout_str())
}

/// Turns on macOS Screen Sharing over SSH, for Macs that only had Remote Login enabled.
#[tauri::command]
async fn enable_screen_sharing(st: State<'_, AppState>) -> CmdResult<()> {
    let conn = st.conn().await?;
    let password = st.password()?;
    let script = "launchctl enable system/com.apple.screensharing; \
                  launchctl bootstrap system /System/Library/LaunchDaemons/com.apple.screensharing.plist 2>/dev/null; \
                  launchctl kickstart system/com.apple.screensharing 2>/dev/null; true";
    conn.sudo(script, &password, 20).await.map_err(err)?;
    let cfg = st.cfg();
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        if let Some(a) = st.target(cfg.vnc_port) {
            if net::port_open(a.ip(), a.port()).await {
                st.poke.notify_one();
                return Ok(());
            }
        }
    }
    Err("macOS didn't start Screen Sharing. Turn it on in System Settings → General → Sharing on the Mac.".into())
}

#[tauri::command]
async fn vdisplay_status(st: State<'_, AppState>) -> CmdResult<vdisplay::Status> {
    let conn = st.conn().await?;
    vdisplay::status(&conn).await.map_err(err)
}

/// Gives a Mac with no monitor a virtual display, so Screen Sharing has a desktop to show.
#[tauri::command]
async fn vdisplay_enable(st: State<'_, AppState>, width: u32, height: u32) -> CmdResult<vdisplay::Status> {
    if !(640..=7680).contains(&width) || !(480..=4320).contains(&height) {
        return Err("That resolution isn't supported".into());
    }
    let conn = st.conn().await?;
    let password = st.password()?;
    // Keep the Turbo Ultra mode it already offers.
    let ultra = vdisplay::status(&conn).await.ok().and_then(|s| s.ultra);
    let status = vdisplay::enable(&conn, &password, width, height, ultra).await.map_err(|e| format!("{e:#}"))?;
    if status.running && !status.log.contains("ERROR") {
        // Screen Sharing keeps capturing the display it started with, so restart it to pick up
        // the new main display.
        let _ = restart_screen_sharing_inner(&st, &conn, &password).await;
    }
    Ok(status)
}

async fn restart_screen_sharing_inner(st: &AppState, conn: &SshConn, password: &str) -> CmdResult<()> {
    conn.sudo("launchctl kickstart -k system/com.apple.screensharing", password, 20)
        .await
        .map_err(err)?;
    let port = st.cfg().vnc_port;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        if let Some(a) = st.target(port) {
            if net::port_open(a.ip(), a.port()).await {
                return Ok(());
            }
        }
    }
    Err("Screen Sharing didn't come back after restarting".into())
}

/// Runs on the Mac to explain a black or flickering screen: displays, lock state, power,
/// Screen Sharing's state and recent log, and MiniLink's virtual display. Read-only; no sudo.
const SCREEN_DIAGNOSTICS: &str = r#"
export LC_ALL=C
section() { printf '\n== %s\n' "$1"; }
section "macOS"; sw_vers 2>/dev/null | tr '\n' ' '; echo; sysctl -n hw.model
section "displays"; system_profiler SPDisplaysDataType 2>/dev/null | sed -n '/Displays:/,$p'
section "console user and lock state"
echo "console user: $(stat -f%Su /dev/console 2>/dev/null)"
ioreg -n Root -d1 2>/dev/null | grep -o '"CGSSessionScreenIsLocked"=[A-Za-z]*' || echo "screen locked: no lock flag reported"
ioreg -n Root -d1 2>/dev/null | grep -o '"kCGSSessionOnConsoleKey"=[A-Za-z]*' | head -3
section "power"; pmset -g 2>/dev/null | grep -E '^ *(sleep|displaysleep|disksleep|womp|autorestart)'
section "display-related power assertions"; pmset -g assertions 2>/dev/null | grep -iE 'display|useractive|PreventUserIdle' | head -15
section "Screen Sharing service"
launchctl print system/com.apple.screensharing 2>/dev/null | grep -E '^\s*(state|pid|last exit code|runs) ' || echo "launchctl print not allowed without sudo"
pgrep -fl -i screensharing 2>/dev/null || echo "no screensharing processes found"
section "Screen Sharing log, last 5 minutes (connection bookkeeping filtered out)"
log show --last 5m --style compact --predicate 'process CONTAINS[c] "screensharing" OR subsystem CONTAINS[c] "screensharing"' 2>/dev/null \
  | grep -viE 'gViewerConnections|slot used|closing (index|connection)|going to close|go into read call|reached eof|errno (0|54)|read error|set viewer index|new TCP viewer|WriteServerProtocolVersion|accept new screen sharing|MVS_FreeInfo|unlocked mutexes|fileCopyInfo|viewer->mode|acceleration flag|internal pipe|gMaxViewerConnection|signal select loop|keyboard input source|secure text|keyboardInputSourceFlags|SendKeyboardSourceInfoToDaemon' \
  | tail -n 80
section "MiniLink virtual display job"
launchctl print "gui/$(id -u)/app.minilink.virtualdisplay" 2>/dev/null | grep -E '^\s*(state|pid|last exit code|runs) ' || echo "not loaded"
section "MiniLink virtual display log"
tail -n 30 "$HOME/Library/Logs/MiniLink/virtual-display.log" 2>/dev/null || echo "no log"
"#;

#[tauri::command]
async fn screen_diagnostics(st: State<'_, AppState>) -> CmdResult<String> {
    let conn = st.conn().await?;
    let out = conn
        .exec_timeout(&format!("/bin/sh -c {}", shell_quote(SCREEN_DIAGNOSTICS)), None, 45)
        .await
        .map_err(err)?;
    let mut text = out.stdout_str();
    let errs = out.stderr_str();
    if !errs.trim().is_empty() {
        text.push_str("\n== errors\n");
        text.push_str(errs.trim());
    }
    Ok(text)
}

/// Whether the Mac's login session is locked (showing the lock screen). Screen Sharing can't
/// capture a locked session for other viewers, so the Screen tab offers to unlock it.
#[tauri::command]
async fn screen_locked(st: State<'_, AppState>) -> CmdResult<bool> {
    let conn = st.conn().await?;
    let out = conn
        .exec_timeout("ioreg -n Root -d1 | grep -c '\"CGSSessionScreenIsLocked\"=Yes'", None, 10)
        .await
        .map_err(err)?;
    Ok(out.stdout_str().trim().parse::<u32>().unwrap_or(0) > 0)
}

/// Restarts macOS's Screen Sharing service, e.g. after the displays change.
#[tauri::command]
async fn restart_screen_sharing(st: State<'_, AppState>) -> CmdResult<()> {
    let conn = st.conn().await?;
    let password = st.password()?;
    restart_screen_sharing_inner(&st, &conn, &password).await
}

#[derive(Serialize)]
struct UltraDisplay {
    /// Whether the Mac uses MiniLink's virtual display (otherwise Ultra uses whatever it has).
    virtual_display: bool,
    /// Whether the display had to be restarted to add the mode.
    changed: bool,
}

/// Makes sure MiniLink's virtual display offers a Retina mode that looks like width x height, the
/// size of this PC's screen in its own scaled pixels, for Turbo Ultra to switch to. Adding it
/// restarts the virtual display once; after that it's already there.
#[tauri::command]
async fn vdisplay_ultra(st: State<'_, AppState>, width: u32, height: u32) -> CmdResult<UltraDisplay> {
    if !(640..=3840).contains(&width) || !(400..=2160).contains(&height) {
        return Err("That screen size isn't supported".into());
    }
    let conn = st.conn().await?;
    let s = vdisplay::status(&conn).await.map_err(err)?;
    if !s.installed {
        return Ok(UltraDisplay { virtual_display: false, changed: false });
    }
    if s.running && s.up_to_date && s.ultra == Some([width, height]) {
        return Ok(UltraDisplay { virtual_display: true, changed: false });
    }
    let password = st.password()?;
    let [w, h] = s.size.unwrap_or([1920, 1080]);
    let status = vdisplay::enable(&conn, &password, w, h, Some([width, height])).await.map_err(|e| format!("{e:#}"))?;
    if !status.running || status.log.contains("ERROR") {
        return Err(format!("The virtual display didn't restart: {}", status.log.lines().last().unwrap_or("")));
    }
    let _ = restart_screen_sharing_inner(&st, &conn, &password).await;
    Ok(UltraDisplay { virtual_display: true, changed: true })
}

#[tauri::command]
async fn vdisplay_disable(st: State<'_, AppState>) -> CmdResult<vdisplay::Status> {
    let conn = st.conn().await?;
    let status = vdisplay::disable(&conn).await.map_err(err)?;
    // Like turning it on: Screen Sharing keeps the display it started with, so restart it.
    if let Ok(password) = st.password() {
        let _ = restart_screen_sharing_inner(&st, &conn, &password).await;
    }
    Ok(status)
}

// ---------- commands: remote access ----------

#[derive(Serialize)]
struct RemoteStatus {
    /// Whether this device is set up to reach the Mac through remote access.
    configured: bool,
    /// This device's id on the Mac's paired list.
    this_device: Option<String>,
    /// The Mac's side, when connected.
    mac: Option<remote::MacStatus>,
}

#[tauri::command]
async fn remote_status(st: State<'_, AppState>) -> CmdResult<RemoteStatus> {
    let mac = match st.conn().await {
        Ok(conn) => remote::status(&conn).await.ok(),
        Err(_) => None,
    };
    Ok(RemoteStatus {
        configured: st.cfg().link_agent.is_some(),
        this_device: st.remote.id().ok().map(|id| id.to_string()),
        mac,
    })
}

/// Sets up remote access: builds and starts the link on the Mac and pairs this device with it.
#[tauri::command]
async fn remote_setup(st: State<'_, AppState>) -> CmdResult<remote::MacStatus> {
    let conn = st.conn().await?;
    let password = st.password()?;
    let me = st.remote.id().map_err(err)?;
    let status = remote::install(&conn, &password, &me, &remote::device_name())
        .await
        .map_err(|e| format!("{e:#}"))?;
    let id = status.mac_id.clone().ok_or("The link started but didn't report its id")?;
    st.update_cfg(|c| c.link_agent = Some(id));
    Ok(status)
}

/// A one-time invite another device can use to pair with the Mac from anywhere.
#[tauri::command]
async fn remote_invite(st: State<'_, AppState>, name: String) -> CmdResult<String> {
    let conn = st.conn().await?;
    let name = if name.trim().is_empty() { "New device".to_string() } else { name.trim().to_string() };
    remote::invite(&conn, &name).await.map_err(err)
}

#[tauri::command]
async fn remote_revoke(st: State<'_, AppState>, id: String) -> CmdResult<remote::MacStatus> {
    let id: minilink_link::EndpointId = id.parse().map_err(|_| "That isn't a device id")?;
    if st.remote.id().ok() == Some(id) {
        return Err("That's this device. Turn remote access off instead.".into());
    }
    let conn = st.conn().await?;
    remote::revoke(&conn, &id).await.map_err(err)
}

/// Turns remote access off: removes the link from the Mac (when connected) and forgets it here.
#[tauri::command]
async fn remote_remove(st: State<'_, AppState>) -> CmdResult<()> {
    if let Ok(conn) = st.conn().await {
        if conn.is_link() {
            return Err("You're connected through remote access right now, so turning it off would cut you off. Do this from home.".into());
        }
        remote::uninstall(&conn).await.map_err(err)?;
    }
    st.update_cfg(|c| c.link_agent = None);
    Ok(())
}

/// Pairs with a Mac from anywhere using an invite created on it, then signs in through the link.
/// For a device that has never been on the Mac's network, like a laptop at work.
#[tauri::command]
async fn remote_join(
    st: State<'_, AppState>,
    invite: String,
    username: String,
    password: String,
    remember: bool,
) -> CmdResult<ConnectResult> {
    let invite: minilink_link::proto::Invite = invite.parse().map_err(err)?;
    let username = username.trim().to_string();
    if username.is_empty() || password.is_empty() {
        return Err("Fill in your Mac username and password.".into());
    }
    let link = st.remote.link().await.map_err(err)?;
    link.pair(&invite, &remote::device_name()).await.map_err(|e| format!("{e:#}"))?;
    st.drop_conn().await;
    let agent = invite.agent.to_string();
    let old = st.cfg();
    if old.username != username {
        old.delete_password();
    }
    st.update_cfg(|c| {
        if c.link_agent.as_deref() != Some(agent.as_str()) {
            c.host_key = None;
        }
        c.link_agent = Some(agent.clone());
        c.username = username.clone();
        c.remember_password = remember;
    });
    Ok(save_login_and_connect(&st, password, remember).await)
}

// ---------- commands: Turbo ----------

#[tauri::command]
async fn turbo_status(st: State<'_, AppState>) -> CmdResult<turbo::Status> {
    let conn = st.conn().await?;
    turbo::status(&conn).await.map_err(err)
}

/// Builds (if needed), installs and starts the Turbo helper on the Mac.
#[tauri::command]
async fn turbo_install(st: State<'_, AppState>) -> CmdResult<turbo::Status> {
    let conn = st.conn().await?;
    let password = st.password()?;
    turbo::install(&conn, &password).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn turbo_restart(st: State<'_, AppState>) -> CmdResult<turbo::Status> {
    let conn = st.conn().await?;
    turbo::restart(&conn).await.map_err(err)
}

#[tauri::command]
async fn turbo_uninstall(st: State<'_, AppState>) -> CmdResult<turbo::Status> {
    let conn = st.conn().await?;
    turbo::uninstall(&conn).await.map_err(err)
}

/// Turns "Pause AirDrop while streaming" on or off. The change applies to the Mac right away:
/// switching it on mid-stream pauses AWDL now, switching it off brings AWDL straight back.
#[tauri::command]
async fn set_quiet_wifi(st: State<'_, AppState>, on: bool) -> CmdResult<()> {
    if on {
        st.password().map_err(|_| "MiniLink needs your Mac password to pause AirDrop on it".to_string())?;
    }
    st.update_cfg(|c| c.quiet_wifi = on);
    let (Ok(conn), Ok(password)) = (st.conn().await, st.password()) else { return Ok(()) };
    let applied = turbo::quiet_wifi(&conn, &password, on).await;
    if applied.is_err() && on {
        st.update_cfg(|c| c.quiet_wifi = false);
    }
    applied.map_err(err)
}

/// Turbo Ultra: while on (and MiniLink is in front), every key goes to the Mac, the Windows key and
/// Alt+Tab included. Only Windows has this; elsewhere the viewer's own key handling stays.
#[tauri::command]
fn ultra_capture(on: bool) -> bool {
    #[cfg(windows)]
    {
        ultra::capture(on);
        true
    }
    #[cfg(not(windows))]
    {
        let _ = on;
        false
    }
}

/// The shortcut that turns Turbo Ultra on and off from anywhere, if there is one.
#[tauri::command]
fn ultra_hotkey() -> Option<&'static str> {
    #[cfg(windows)]
    {
        ultra::hotkey()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
#[derive(Clone, Serialize)]
struct UltraKey {
    code: &'static str,
    down: bool,
    repeat: bool,
}

/// The Ultra hotkey, from anywhere, brings MiniLink forward and tells the Screen tab to switch Ultra.
#[cfg(windows)]
fn start_ultra_keys(app: &AppHandle) {
    let events = app.clone();
    let logs = app.clone();
    ultra::start(
        move |e| match e {
            ultra::Event::Toggle => {
                show_main(&events);
                let _ = events.emit("ultra-toggle", ());
            }
            ultra::Event::Key { code, down, repeat } => {
                let _ = events.emit("ultra-key", UltraKey { code, down, repeat });
            }
        },
        move |line| {
            let _ = logs.emit("vnc-log", line);
        },
    );
}

/// Where the Turbo viewer connects: the local WebSocket that tunnels to the helper.
#[tauri::command]
fn turbo_url(st: State<'_, AppState>) -> CmdResult<String> {
    let (port, token) = st.turbo_bridge.lock().unwrap().clone().ok_or("Turbo bridge isn't running")?;
    Ok(format!("ws://127.0.0.1:{port}/{token}"))
}

/// Opens the Mac in Apple's Screen Sharing app, when MiniLink itself runs on a Mac. The app connects
/// to a local port that MiniLink forwards to the Mac's Screen Sharing, directly or through remote
/// access. Apple's app gets Screen Sharing's best picture formats, which other viewers don't.
#[tauri::command]
async fn open_screen_sharing_app(app: AppHandle, st: State<'_, AppState>) -> CmdResult<()> {
    if !cfg!(target_os = "macos") {
        return Err("Apple's Screen Sharing app only exists on a Mac.".into());
    }
    let port = *st
        .screen_forward
        .get_or_try_init(|| start_screen_forward(app.clone()))
        .await
        .map_err(err)?;
    let user: String = st
        .cfg()
        .username
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"._-".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    std::process::Command::new("open").arg(format!("vnc://{user}@127.0.0.1:{port}")).spawn().map_err(err)?;
    Ok(())
}

async fn start_screen_forward(app: AppHandle) -> anyhow::Result<u16> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((mut local, _)) = listener.accept().await {
            let app = app.clone();
            tokio::spawn(async move {
                let st = app.state::<AppState>();
                let _ = local.set_nodelay(true);
                let via_link = st.ssh.read().await.as_ref().filter(|c| c.is_link() && !c.is_closed()).cloned();
                let result: anyhow::Result<()> = async {
                    match via_link {
                        Some(conn) => {
                            let mut mac = conn.tunnel("127.0.0.1", 5900).await?.into_stream();
                            tokio::io::copy_bidirectional(&mut local, &mut mac).await?;
                        }
                        None => {
                            let addr = st.target(st.cfg().vnc_port).ok_or_else(|| anyhow::anyhow!("no address known for the Mac"))?;
                            let mut mac = tokio::net::TcpStream::connect(addr).await?;
                            mac.set_nodelay(true)?;
                            tokio::io::copy_bidirectional(&mut local, &mut mac).await?;
                        }
                    }
                    Ok(())
                }
                .await;
                if let Err(e) = result {
                    let _ = app.emit("vnc-log", format!("Screen Sharing app connection ended: {e}"));
                }
            });
        }
    });
    Ok(port)
}

#[derive(Serialize)]
struct ExecResult {
    code: Option<u32>,
    stdout: String,
    stderr: String,
}

#[tauri::command]
async fn run_command(st: State<'_, AppState>, command: String) -> CmdResult<ExecResult> {
    let conn = st.conn().await?;
    let out = conn.exec_timeout(&command, None, 60).await.map_err(err)?;
    Ok(ExecResult { code: out.code, stdout: out.stdout_str(), stderr: out.stderr_str() })
}

// ---------- commands: terminal ----------

#[tauri::command]
async fn term_open(
    app: AppHandle,
    st: State<'_, AppState>,
    cols: u32,
    rows: u32,
    on_data: Channel<InvokeResponseBody>,
) -> CmdResult<u32> {
    let conn = st.conn().await?;
    let ch = conn.open_shell(cols, rows).await.map_err(err)?;
    let (mut reader, writer) = ch.split();
    let id = st.next_id.fetch_add(1, Ordering::SeqCst);
    st.terms.lock().unwrap().insert(id, Arc::new(writer));
    tokio::spawn(async move {
        while let Some(msg) = reader.wait().await {
            match msg {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    if on_data.send(InvokeResponseBody::Raw(data.to_vec())).is_err() {
                        break;
                    }
                }
                ChannelMsg::Close | ChannelMsg::Eof => break,
                _ => {}
            }
        }
        app.state::<AppState>().terms.lock().unwrap().remove(&id);
        let _ = app.emit("term-closed", id);
    });
    Ok(id)
}

fn term(st: &AppState, id: u32) -> CmdResult<Arc<ChannelWriteHalf<Msg>>> {
    st.terms.lock().unwrap().get(&id).cloned().ok_or_else(|| "Terminal session ended".to_string())
}

#[tauri::command]
async fn term_write(st: State<'_, AppState>, id: u32, data: String) -> CmdResult<()> {
    term(&st, id)?.data(data.as_bytes()).await.map_err(err)
}

#[tauri::command]
async fn term_resize(st: State<'_, AppState>, id: u32, cols: u32, rows: u32) -> CmdResult<()> {
    term(&st, id)?.window_change(cols, rows, 0, 0).await.map_err(err)
}

#[tauri::command]
async fn term_close(st: State<'_, AppState>, id: u32) -> CmdResult<()> {
    let w = st.terms.lock().unwrap().remove(&id);
    if let Some(w) = w {
        let _ = w.close().await;
    }
    Ok(())
}

// ---------- commands: files ----------

#[derive(Serialize)]
struct FileEntry {
    name: String,
    path: String,
    is_dir: bool,
    is_link: bool,
    size: u64,
    modified: Option<u32>,
}

#[derive(Serialize)]
struct Listing {
    path: String,
    entries: Vec<FileEntry>,
}

fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

#[tauri::command]
async fn fs_list(st: State<'_, AppState>, path: Option<String>) -> CmdResult<Listing> {
    let conn = st.conn().await?;
    let sftp = conn.sftp().await.map_err(err)?;
    let result = async {
        let path = sftp.canonicalize(path.unwrap_or_else(|| ".".into())).await?;
        let mut entries: Vec<FileEntry> = Vec::new();
        for e in sftp.read_dir(path.clone()).await? {
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let meta = e.metadata();
            let ft = e.file_type();
            let mut is_dir = ft.is_dir();
            // Follow symlinks so linked folders open like folders.
            if ft.is_symlink() {
                if let Ok(m) = sftp.metadata(join_remote(&path, &name)).await {
                    is_dir = m.is_dir();
                }
            }
            entries.push(FileEntry {
                path: join_remote(&path, &name),
                name,
                is_dir,
                is_link: ft.is_symlink(),
                size: meta.size.unwrap_or(0),
                modified: meta.mtime,
            });
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok::<_, russh_sftp::client::error::Error>(Listing { path, entries })
    }
    .await;
    match result {
        Ok(l) => Ok(l),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("ermission") {
                return Err("macOS blocked access to that folder. On the Mac, turn on \"Allow full disk access for remote users\" in Settings → General → Sharing → Remote Login (ⓘ).".into());
            }
            conn.reset_sftp().await;
            Err(msg)
        }
    }
}

#[derive(Clone, Serialize)]
struct Progress {
    id: u32,
    name: String,
    done: u64,
    total: u64,
    finished: bool,
    error: Option<String>,
}

async fn copy_with_progress<R, W>(
    app: &AppHandle,
    mut r: R,
    mut w: W,
    id: u32,
    name: &str,
    total: u64,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let mut last = Instant::now();
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n]).await?;
        done += n as u64;
        if last.elapsed() > Duration::from_millis(150) {
            last = Instant::now();
            let _ = app.emit("transfer", Progress { id, name: name.into(), done, total, finished: false, error: None });
        }
    }
    w.flush().await?;
    w.shutdown().await?;
    Ok(())
}

#[tauri::command]
async fn fs_download(app: AppHandle, st: State<'_, AppState>, remote: String, local: String) -> CmdResult<u32> {
    let conn = st.conn().await?;
    let sftp = conn.sftp().await.map_err(err)?;
    let id = st.next_id.fetch_add(1, Ordering::SeqCst);
    let name = remote.rsplit('/').next().unwrap_or(&remote).to_string();
    tokio::spawn(async move {
        let res = async {
            let total = sftp.metadata(remote.clone()).await?.size.unwrap_or(0);
            let src = sftp.open(remote.clone()).await?;
            let dst = tokio::fs::File::create(&local).await?;
            copy_with_progress(&app, src, dst, id, &name, total).await?;
            anyhow::Ok(total)
        }
        .await;
        let (total, error) = match res {
            Ok(t) => (t, None),
            Err(e) => (0, Some(e.to_string())),
        };
        let _ = app.emit("transfer", Progress { id, name, done: total, total, finished: true, error });
    });
    Ok(id)
}

#[tauri::command]
async fn fs_upload(app: AppHandle, st: State<'_, AppState>, local: String, remote_dir: String) -> CmdResult<u32> {
    let conn = st.conn().await?;
    let sftp = conn.sftp().await.map_err(err)?;
    let id = st.next_id.fetch_add(1, Ordering::SeqCst);
    let name = std::path::Path::new(&local)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("That isn't a file")?;
    if std::path::Path::new(&local).is_dir() {
        return Err(format!("\"{name}\" is a folder. Zip it first, or drop the files inside it."));
    }
    tokio::spawn(async move {
        let res = async {
            let src = tokio::fs::File::open(&local).await?;
            let total = src.metadata().await?.len();
            let dst = sftp.create(join_remote(&remote_dir, &name)).await?;
            copy_with_progress(&app, src, dst, id, &name, total).await?;
            anyhow::Ok(total)
        }
        .await;
        let (total, error) = match res {
            Ok(t) => (t, None),
            Err(e) => (0, Some(e.to_string())),
        };
        let _ = app.emit("transfer", Progress { id, name, done: total, total, finished: true, error });
    });
    Ok(id)
}

#[tauri::command]
async fn fs_mkdir(st: State<'_, AppState>, path: String) -> CmdResult<()> {
    let conn = st.conn().await?;
    conn.sftp().await.map_err(err)?.create_dir(path).await.map_err(err)
}

#[tauri::command]
async fn fs_rename(st: State<'_, AppState>, from: String, to: String) -> CmdResult<()> {
    let conn = st.conn().await?;
    conn.sftp().await.map_err(err)?.rename(from, to).await.map_err(err)
}

/// Moves a file or folder to the Mac's Trash so it can be recovered.
#[tauri::command]
async fn fs_trash(st: State<'_, AppState>, path: String) -> CmdResult<()> {
    let conn = st.conn().await?;
    let script = format!(
        "P={}; D=\"$HOME/.Trash/$(basename \"$P\")\"; [ -e \"$D\" ] && D=\"$D $(date +%H.%M.%S)\"; mv -- \"$P\" \"$D\"",
        shell_quote(&path)
    );
    let out = conn.exec_timeout(&format!("/bin/sh -c {}", shell_quote(&script)), None, 30).await.map_err(err)?;
    if out.code != Some(0) {
        let e = out.stderr_str();
        if e.contains("not permitted") {
            return Err("macOS blocked moving it to the Trash. Turn on \"Allow full disk access for remote users\" in the Mac's Remote Login settings.".into());
        }
        return Err(e.trim().to_string());
    }
    Ok(())
}

// ---------- app ----------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // Desktop only: one copy at a time, and starting at login.
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ));
    let builder = builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            let path = config::config_path(app.path().app_config_dir()?);
            let cfg = Config::load(&path);
            let password = if cfg.remember_password { cfg.load_password() } else { None };
            app.manage(AppState {
                config: Mutex::new(cfg),
                config_path: path,
                password: Mutex::new(password),
                ssh: RwLock::new(None),
                status: Mutex::new(Status::default()),
                blocked: Mutex::new(None),
                resolved: Mutex::new(None),
                poke: Notify::new(),
                connect_lock: tokio::sync::Mutex::new(()),
                bridge: Mutex::new(None),
                turbo_bridge: Mutex::new(None),
                remote: remote::Local::new(&app.path().app_config_dir()?),
                screen_forward: tokio::sync::OnceCell::new(),
                terms: Mutex::new(HashMap::new()),
                next_id: AtomicU32::new(1),
                #[cfg(desktop)]
                told_about_tray: AtomicBool::new(false),
            });

            let handle = app.handle().clone();
            let target: vnc::TargetFn = Arc::new(move || {
                let st = handle.state::<AppState>();
                // Through remote access, the screen goes through the SSH session.
                if let Ok(guard) = st.ssh.try_read() {
                    if let Some(c) = guard.as_ref().filter(|c| c.is_link() && !c.is_closed()) {
                        return Some(vnc::Target::Ssh(c.clone()));
                    }
                }
                let port = st.cfg().vnc_port;
                st.target(port).map(vnc::Target::Tcp)
            });
            let log_handle = app.handle().clone();
            let bridge_log: vnc::LogFn = Arc::new(move |line: String| {
                let _ = log_handle.emit("vnc-log", line);
            });
            let bridge = tauri::async_runtime::block_on(vnc::start(target, bridge_log))?;
            *app.state::<AppState>().bridge.lock().unwrap() = Some((bridge.port, bridge.token));

            let conn_handle = app.handle().clone();
            let turbo_conn: turbo::ConnFn = Arc::new(move || {
                let h = conn_handle.clone();
                Box::pin(async move { h.state::<AppState>().conn().await.ok() })
            });
            let log_handle = app.handle().clone();
            let turbo_log: turbo::LogFn = Arc::new(move |line: String| {
                let _ = log_handle.emit("vnc-log", line);
            });
            // With "Pause AirDrop while streaming" on, each stream (re)starts the Mac's AWDL guard.
            let opened_handle = app.handle().clone();
            let turbo_opened: turbo::StreamFn = Arc::new(move || {
                let h = opened_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let st = h.state::<AppState>();
                    if !st.cfg().quiet_wifi {
                        return;
                    }
                    let (Ok(conn), Ok(password)) = (st.conn().await, st.password()) else { return };
                    if let Err(e) = turbo::quiet_wifi(&conn, &password, true).await {
                        let _ = h.emit("vnc-log", format!("turbo: couldn't pause AWDL on the Mac: {e}"));
                    }
                });
            });
            let tb = tauri::async_runtime::block_on(turbo::start(turbo_conn, turbo_log, turbo_opened))?;
            *app.state::<AppState>().turbo_bridge.lock().unwrap() = Some((tb.port, tb.token));

            #[cfg(desktop)]
            setup_tray(app)?;
            #[cfg(windows)]
            start_ultra_keys(app.handle());

            tauri::async_runtime::spawn(monitor(app.handle().clone()));

            #[cfg(desktop)]
            if !std::env::args().any(|a| a == "--minimized") {
                if let Some(w) = app.get_webview_window("main") {
                    w.show()?;
                }
            }
            Ok(())
        });
    // Closing the window hides MiniLink to the tray (desktop only).
    #[cfg(desktop)]
    let builder = builder.on_window_event(|window, event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            let app = window.app_handle();
            let st = app.state::<AppState>();
            if st.cfg().close_to_tray {
                api.prevent_close();
                let _ = window.hide();
                if !st.told_about_tray.swap(true, Ordering::SeqCst) {
                    notify(app, "MiniLink is still watching your Mac", "It's in the system tray. Right-click the icon to quit.");
                }
            }
        }
    });
    builder
        .invoke_handler(tauri::generate_handler![
            get_settings,
            get_status,
            update_prefs,
            connect,
            forget,
            trust_new_host_key,
            refresh,
            discover,
            vnc_info,
            clipboard_to_mac,
            clipboard_from_mac,
            power,
            wake,
            wake_display,
            make_always_on,
            enable_screen_sharing,
            vdisplay_status,
            vdisplay_enable,
            vdisplay_ultra,
            vdisplay_disable,
            restart_screen_sharing,
            open_screen_sharing_app,
            screen_diagnostics,
            screen_locked,
            run_command,
            remote_status,
            remote_setup,
            remote_invite,
            remote_revoke,
            remote_remove,
            remote_join,
            turbo_status,
            set_quiet_wifi,
            ultra_capture,
            ultra_hotkey,
            turbo_install,
            turbo_restart,
            turbo_uninstall,
            turbo_url,
            term_open,
            term_write,
            term_resize,
            term_close,
            fs_list,
            fs_download,
            fs_upload,
            fs_mkdir,
            fs_rename,
            fs_trash,
        ])
        .run(tauri::generate_context!())
        .expect("error while running MiniLink");
}

/// The tray icon and its menu (desktop only).
#[cfg(desktop)]
fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open MiniLink", true, None::<&str>)?;
    let screen = MenuItem::with_id(app, "screen", "View screen", true, None::<&str>)?;
    let wake_item = MenuItem::with_id(app, "wake", "Wake Mac mini", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit MiniLink", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &screen, &wake_item, &sep, &quit])?;
    TrayIconBuilder::with_id("main")
        .icon(icons::tray(icons::Light::Unknown))
        .tooltip("MiniLink")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            "screen" => {
                show_main(app);
                let _ = app.emit("navigate", "screen");
            }
            "wake" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let st = app.state::<AppState>();
                    let cfg = st.cfg();
                    match net::wake(&cfg.mac_addresses, cfg.last_ip.as_deref()).await {
                        Ok(_) => notify(&app, "Wake signal sent", "Give the Mac a few seconds to come back."),
                        Err(e) => notify(&app, "Couldn't send wake signal", &e.to_string()),
                    }
                });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}
