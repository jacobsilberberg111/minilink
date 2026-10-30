use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const KEYRING_SERVICE: &str = "MiniLink";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Hostname (e.g. "Mac-mini.local") or IP address of the Mac.
    pub host: String,
    pub username: String,
    pub ssh_port: u16,
    pub vnc_port: u16,
    pub remember_password: bool,
    /// SHA256 fingerprint of the Mac's SSH host key, pinned on first connect.
    pub host_key: Option<String>,
    /// MAC addresses learned from the Mac, used for Wake-on-LAN.
    pub mac_addresses: Vec<String>,
    /// Last IP address the Mac answered on; fallback when .local lookup fails.
    pub last_ip: Option<String>,
    /// The Mac's own name ("Jacob's Mac mini"), remembered for when it's offline.
    pub display_name: Option<String>,
    pub notifications: bool,
    pub close_to_tray: bool,
    /// The Mac's remote access id (its link key), when this device can reach it from anywhere.
    pub link_agent: Option<String>,
    /// Pause AWDL (AirDrop, Handoff) on the Mac while a Turbo stream is open, for steadier Wi-Fi.
    pub quiet_wifi: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: String::new(),
            username: String::new(),
            ssh_port: 22,
            vnc_port: 5900,
            remember_password: true,
            host_key: None,
            mac_addresses: Vec::new(),
            last_ip: None,
            display_name: None,
            notifications: true,
            close_to_tray: true,
            link_agent: None,
            quiet_wifi: false,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    /// A Mac is set up: by its address on this network, or by remote access alone (a device that
    /// joined with an invite and has never seen the Mac's network).
    pub fn is_configured(&self) -> bool {
        (!self.host.trim().is_empty() || self.link_agent.is_some()) && !self.username.trim().is_empty()
    }

    fn keyring_account(&self) -> String {
        format!("{}@{}", self.username, self.host)
    }

    pub fn load_password(&self) -> Option<String> {
        if !self.is_configured() {
            return None;
        }
        keyring::Entry::new(KEYRING_SERVICE, &self.keyring_account())
            .ok()?
            .get_password()
            .ok()
    }

    pub fn store_password(&self, password: &str) -> anyhow::Result<()> {
        keyring::Entry::new(KEYRING_SERVICE, &self.keyring_account())?.set_password(password)?;
        Ok(())
    }

    pub fn delete_password(&self) {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, &self.keyring_account()) {
            let _ = entry.delete_credential();
        }
    }
}

pub fn config_path(dir: PathBuf) -> PathBuf {
    dir.join("config.json")
}
