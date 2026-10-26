//! Remote access: reaching the Mac when it isn't on the same network, through MiniLink's link
//! (the `link/` crate, built on iroh). This module sets up the link's agent on the Mac and holds
//! this device's end of the link.
//!
//! The agent is built on the Mac from the source bundled here (like Turbo), with Rust installed
//! for the account if it isn't there yet, and runs as a LaunchAgent while the user is logged in.

use crate::ssh::{shell_quote, SshConn};
use anyhow::{bail, Context, Result};
use minilink_link::client::Link;
use minilink_link::store::{Device, Store};
use minilink_link::EndpointId;
use serde::Serialize;
use std::path::Path;
use std::time::Duration;
use tokio::sync::OnceCell;

const LABEL: &str = "app.minilink.link";

/// The link's source, built on the Mac. Paths are relative to the crate folder.
const SOURCES: [(&str, &str); 8] = [
    ("Cargo.toml", include_str!("../../link/Cargo.toml")),
    ("Cargo.lock", include_str!("../../link/Cargo.lock")),
    ("src/lib.rs", include_str!("../../link/src/lib.rs")),
    ("src/proto.rs", include_str!("../../link/src/proto.rs")),
    ("src/store.rs", include_str!("../../link/src/store.rs")),
    ("src/agent.rs", include_str!("../../link/src/agent.rs")),
    ("src/client.rs", include_str!("../../link/src/client.rs")),
    ("src/main.rs", include_str!("../../link/src/main.rs")),
];

/// Installs Rust for the account (no admin needed) if cargo isn't there, then builds the agent and
/// swaps it in. `{name}` placeholders are filled in by `build`.
const BUILD_SCRIPT: &str = r#"set -e
set -o pipefail
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v cargo >/dev/null 2>&1; then
  echo "installing Rust"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path >/dev/null 2>&1
fi
cd {src}
cargo build --release --locked 2>&1 | tail -n 20
mkdir -p {bin_dir}
cp target/release/minilink-link {bin}.new
mv {bin}.new {bin}
echo {hash} > {bin}.sha256
echo BUILT"#;

#[derive(Debug, Clone, Serialize)]
pub struct MacStatus {
    pub installed: bool,
    pub running: bool,
    /// Whether the agent on the Mac was built from the source bundled in this MiniLink.
    pub up_to_date: bool,
    /// The Mac's link id, once installed.
    pub mac_id: Option<String>,
    pub devices: Vec<Device>,
    /// Last lines of the agent's log, newest last.
    pub log: String,
}

struct Paths {
    uid: String,
    src: String,
    bin: String,
    /// The agent's key, paired devices and invites.
    state: String,
    plist: String,
    log: String,
}

impl Paths {
    fn target(&self) -> String {
        format!("gui/{}/{LABEL}", self.uid)
    }
}

async fn paths(conn: &SshConn) -> Result<Paths> {
    let out = conn.exec_timeout("printf '%s\\n%s\\n' \"$HOME\" \"$(id -u)\"", None, 10).await?;
    let text = out.stdout_str();
    let mut lines = text.lines();
    let home = lines.next().unwrap_or("").trim().to_string();
    let uid = lines.next().unwrap_or("").trim().to_string();
    if home.is_empty() || uid.is_empty() {
        bail!("Couldn't read the Mac account's home folder");
    }
    Ok(Paths {
        src: format!("{home}/Library/Application Support/MiniLink/link-src"),
        bin: format!("{home}/Library/Application Support/MiniLink/bin/minilink-link"),
        state: format!("{home}/Library/Application Support/MiniLink/link"),
        plist: format!("{home}/Library/LaunchAgents/{LABEL}.plist"),
        log: format!("{home}/Library/Logs/MiniLink/link.log"),
        uid,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist(p: &Paths) -> String {
    let bin = xml_escape(&p.bin);
    let log = xml_escape(&p.log);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>agent</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

/// A source file with any Windows line endings (from a git checkout) removed, so the hash below
/// doesn't depend on how git checked it out.
fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn source_hash() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (name, text) in SOURCES {
        h.update(name.as_bytes());
        h.update(normalized(text).as_bytes());
    }
    h.update(BUILD_SCRIPT.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn build_script(p: &Paths) -> String {
    let bin_dir = p.bin.rsplit_once('/').map(|(d, _)| d).unwrap_or(&p.bin);
    BUILD_SCRIPT
        .replace("{src}", &shell_quote(&p.src))
        .replace("{bin_dir}", &shell_quote(bin_dir))
        .replace("{bin}", &shell_quote(&p.bin))
        .replace("{hash}", &source_hash())
}

async fn write_file(conn: &SshConn, path: &str, contents: &str) -> Result<()> {
    let cmd = format!("mkdir -p \"$(dirname {q})\" && cat > {q}", q = shell_quote(path));
    let out = conn.exec_timeout(&cmd, Some(contents.as_bytes()), 20).await?;
    if out.code != Some(0) {
        bail!("Couldn't write {path}: {}", out.stderr_str().trim());
    }
    Ok(())
}

/// Runs a `minilink-link` command on the Mac and returns what it printed.
async fn agent_cmd(conn: &SshConn, p: &Paths, args: &str) -> Result<String> {
    let cmd = format!("{} --dir {} {args}", shell_quote(&p.bin), shell_quote(&p.state));
    let out = conn.exec_timeout(&cmd, None, 20).await?;
    if out.code != Some(0) {
        bail!("{}", out.stderr_str().trim().trim_start_matches("error: "));
    }
    Ok(out.stdout_str().trim().to_string())
}

pub async fn status(conn: &SshConn) -> Result<MacStatus> {
    let p = paths(conn).await?;
    status_at(conn, &p).await
}

async fn status_at(conn: &SshConn, p: &Paths) -> Result<MacStatus> {
    let cmd = format!(
        "[ -x {bin} ] && echo installed; launchctl print {target} 2>/dev/null | grep -q 'state = running' && echo running; \
         echo \"hash=$(cat {bin}.sha256 2>/dev/null)\"; echo ---; tail -n 30 {log} 2>/dev/null",
        bin = shell_quote(&p.bin),
        target = p.target(),
        log = shell_quote(&p.log),
    );
    let out = conn.exec_timeout(&cmd, None, 15).await?.stdout_str();
    let (head, log) = out.split_once("---\n").unwrap_or((&out, ""));
    let installed = head.lines().any(|l| l == "installed");
    let remote_hash = head.lines().find_map(|l| l.strip_prefix("hash=")).unwrap_or("").trim();
    let (mac_id, devices) = if installed {
        let id = agent_cmd(conn, p, "id").await.ok();
        let devices = agent_cmd(conn, p, "devices").await.ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        (id, devices)
    } else {
        (None, Vec::new())
    };
    Ok(MacStatus {
        installed,
        running: head.lines().any(|l| l == "running"),
        up_to_date: remote_hash == source_hash(),
        mac_id,
        devices,
        log: log.trim_end().to_string(),
    })
}

async fn build(conn: &SshConn, p: &Paths) -> Result<()> {
    for (name, text) in SOURCES {
        write_file(conn, &format!("{}/{name}", p.src), &normalized(text)).await.context("uploading the link's source")?;
    }
    // The first build downloads Rust and the link's libraries, which takes a few minutes.
    let out = conn.exec_timeout(&build_script(p), None, 900).await.context("building the link on the Mac")?;
    if !out.stdout_str().contains("BUILT") {
        let text = format!("{}\n{}", out.stdout_str(), out.stderr_str());
        let detail = text.lines().filter(|l| l.contains("error")).take(5).collect::<Vec<_>>().join("\n");
        bail!("Building the link on the Mac failed: {}", if detail.is_empty() { text.trim().to_string() } else { detail });
    }
    Ok(())
}

/// Installs (building if needed) and starts the agent, and pairs `device` with it.
pub async fn install(conn: &SshConn, password: &str, device: &EndpointId, device_name: &str) -> Result<MacStatus> {
    let p = paths(conn).await?;
    let before = status_at(conn, &p).await?;
    if !before.installed || !before.up_to_date {
        build(conn, &p).await?;
    }
    write_file(conn, &p.plist, &plist(&p)).await.context("installing the background job")?;
    agent_cmd(conn, &p, &format!("allow {device} --name {}", shell_quote(device_name))).await.context("pairing this device")?;

    let start = format!(
        "mkdir -p \"$(dirname {log})\"; launchctl bootout {target} 2>/dev/null; sleep 1; launchctl bootstrap gui/{uid} {plist}",
        log = shell_quote(&p.log),
        target = p.target(),
        uid = p.uid,
        plist = shell_quote(&p.plist),
    );
    let out = conn.exec_timeout(&start, None, 20).await?;
    if out.code != Some(0) {
        // From an SSH session macOS sometimes refuses to start jobs in the desktop session;
        // as an administrator we can do it with sudo instead.
        let retry = format!("launchctl bootstrap gui/{} {}", p.uid, shell_quote(&p.plist));
        let out = conn.sudo(&retry, password, 20).await?;
        if out.code != Some(0) {
            bail!("macOS wouldn't start the link: {}", out.stderr_str().trim());
        }
    }
    // Wait until it has reached a relay, so other devices can find it.
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let s = status_at(conn, &p).await?;
        if s.log.lines().rev().take(10).any(|l| l.contains("online; home relay")) || !s.running {
            return Ok(s);
        }
    }
    status_at(conn, &p).await
}

/// Creates a one-time invite for another device, valid for a day.
pub async fn invite(conn: &SshConn, name: &str) -> Result<String> {
    let p = paths(conn).await?;
    agent_cmd(conn, &p, &format!("invite --name {} --hours 24", shell_quote(name))).await
}

pub async fn revoke(conn: &SshConn, device: &EndpointId) -> Result<MacStatus> {
    let p = paths(conn).await?;
    agent_cmd(conn, &p, &format!("revoke {device}")).await?;
    status_at(conn, &p).await
}

/// Stops the agent and removes it from the Mac (Rust stays installed).
pub async fn uninstall(conn: &SshConn) -> Result<MacStatus> {
    let p = paths(conn).await?;
    let cmd = format!(
        "launchctl bootout {} 2>/dev/null; rm -f {} {} {}.sha256; rm -rf {} {}",
        p.target(),
        shell_quote(&p.plist),
        shell_quote(&p.bin),
        shell_quote(&p.bin),
        shell_quote(&p.src),
        shell_quote(&p.state),
    );
    conn.exec_timeout(&cmd, None, 20).await?;
    status_at(conn, &p).await
}

// ---------- this device's end ----------

/// This device's link endpoint, created the first time it's needed. Its key lives in the app's
/// config folder, so the Mac keeps recognising this device.
pub struct Local {
    dir: std::path::PathBuf,
    link: OnceCell<Link>,
}

impl Local {
    pub fn new(config_dir: &Path) -> Self {
        Local { dir: config_dir.join("link"), link: OnceCell::new() }
    }

    /// This device's id, without starting the endpoint.
    pub fn id(&self) -> Result<EndpointId> {
        Ok(Store::open(&self.dir)?.secret_key()?.public())
    }

    pub async fn link(&self) -> Result<&Link> {
        self.link
            .get_or_try_init(|| async { Link::new(Store::open(&self.dir)?.secret_key()?).await })
            .await
    }
}

/// A name for this device on the Mac's paired list.
pub fn device_name() -> String {
    if cfg!(target_os = "ios") {
        return "MiniLink on iPhone".into();
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
        .or_else(|| {
            std::process::Command::new("scutil").args(["--get", "ComputerName"]).output().ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|h| !h.is_empty())
        });
    match host {
        Some(h) => format!("MiniLink on {h}"),
        None => "MiniLink".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Paths {
        Paths {
            uid: "501".into(),
            src: "/Users/a b/Library/Application Support/MiniLink/link-src".into(),
            bin: "/Users/a b/Library/Application Support/MiniLink/bin/minilink-link".into(),
            state: "/Users/a b/Library/Application Support/MiniLink/link".into(),
            plist: "/Users/a b/Library/LaunchAgents/app.minilink.link.plist".into(),
            log: "/Users/a b/Library/Logs/MiniLink/link.log".into(),
        }
    }

    #[test]
    fn build_script_fills_every_placeholder() {
        let script = build_script(&sample());
        for name in ["src", "bin_dir", "bin", "hash"] {
            assert!(!script.contains(&format!("{{{name}}}")), "{{{name}}} left in the script");
        }
        assert!(script.contains("cd '/Users/a b/Library/Application Support/MiniLink/link-src'"));
        assert!(script.contains("mkdir -p '/Users/a b/Library/Application Support/MiniLink/bin'"));
    }

    #[test]
    fn plist_runs_the_agent() {
        let x = plist(&sample());
        assert!(x.contains("<string>/Users/a b/Library/Application Support/MiniLink/bin/minilink-link</string>"));
        assert!(x.contains("<string>agent</string>"));
        assert_eq!(sample().target(), "gui/501/app.minilink.link");
    }

    #[test]
    fn sources_have_no_windows_line_endings() {
        for (_, text) in SOURCES {
            assert!(!normalized(text).contains('\r'));
        }
    }
}
