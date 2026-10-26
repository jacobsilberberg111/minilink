//! The agent's state on the Mac, in one folder: its secret key, the paired devices and the open
//! invites. MiniLink edits it over SSH with the `minilink-link` commands while the agent runs; the
//! agent re-reads it for every request, so changes apply at once.

use crate::proto::new_code;
use anyhow::{Context, Result};
use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Unix time it was paired.
    pub added: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct InviteRecord {
    /// SHA-256 of the code, so the file never holds a usable code.
    hash: String,
    name: String,
    expires: u64,
}

pub struct Store {
    dir: PathBuf,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn hash(code: &str) -> String {
    Sha256::digest(code.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes a file only this account can read.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    // Rename so a reader never sees a half-written file.
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

impl Store {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Store { dir })
    }

    /// The agent's identity, created on first use.
    pub fn secret_key(&self) -> Result<SecretKey> {
        let path = self.dir.join("secret.key");
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(b) = <[u8; 32]>::try_from(bytes.as_slice()) {
                return Ok(SecretKey::from_bytes(&b));
            }
        }
        let key = SecretKey::generate();
        write_private(&path, &key.to_bytes())?;
        Ok(key)
    }

    pub fn devices(&self) -> Vec<Device> {
        fs::read(self.dir.join("devices.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_devices(&self, devices: &[Device]) -> Result<()> {
        write_private(&self.dir.join("devices.json"), &serde_json::to_vec_pretty(devices)?)
    }

    pub fn is_allowed(&self, id: &EndpointId) -> bool {
        let id = id.to_string();
        self.devices().iter().any(|d| d.id == id)
    }

    /// Adds a device to the paired list (or renames it if it's already there).
    pub fn allow(&self, id: &EndpointId, name: &str) -> Result<()> {
        let mut devices = self.devices();
        let id = id.to_string();
        match devices.iter_mut().find(|d| d.id == id) {
            Some(d) => d.name = name.to_string(),
            None => devices.push(Device { id, name: name.to_string(), added: now() }),
        }
        self.save_devices(&devices)
    }

    /// Removes a device; returns whether it was there.
    pub fn revoke(&self, id: &EndpointId) -> Result<bool> {
        let mut devices = self.devices();
        let id = id.to_string();
        let before = devices.len();
        devices.retain(|d| d.id != id);
        self.save_devices(&devices)?;
        Ok(devices.len() != before)
    }

    fn invites(&self) -> Vec<InviteRecord> {
        let all: Vec<InviteRecord> = fs::read(self.dir.join("invites.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let t = now();
        all.into_iter().filter(|i| i.expires > t).collect()
    }

    /// Creates a one-time invite code that expires after `hours`.
    pub fn create_invite(&self, name: &str, hours: u64) -> Result<String> {
        let code = new_code();
        let mut invites = self.invites();
        invites.push(InviteRecord { hash: hash(&code), name: name.to_string(), expires: now() + hours * 3600 });
        write_private(&self.dir.join("invites.json"), &serde_json::to_vec_pretty(&invites)?)?;
        Ok(code)
    }

    /// Uses up an invite code. Returns the name it was created with, or None if it's wrong,
    /// used or expired.
    pub fn redeem_invite(&self, code: &str) -> Result<Option<String>> {
        let h = hash(&code.trim().to_ascii_lowercase());
        let mut invites = self.invites();
        let Some(pos) = invites.iter().position(|i| i.hash == h) else {
            return Ok(None);
        };
        let invite = invites.remove(pos);
        write_private(&self.dir.join("invites.json"), &serde_json::to_vec_pretty(&invites)?)?;
        Ok(Some(invite.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("minilink-link-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store::open(dir).unwrap()
    }

    #[test]
    fn key_is_created_once() {
        let s = temp_store("key");
        let a = s.secret_key().unwrap();
        assert_eq!(a.public(), s.secret_key().unwrap().public());
    }

    #[test]
    fn devices_are_allowed_and_revoked() {
        let s = temp_store("devices");
        let id = SecretKey::generate().public();
        assert!(!s.is_allowed(&id));
        s.allow(&id, "PC").unwrap();
        s.allow(&id, "Jacob's PC").unwrap();
        assert!(s.is_allowed(&id));
        assert_eq!(s.devices().len(), 1);
        assert_eq!(s.devices()[0].name, "Jacob's PC");
        assert!(s.revoke(&id).unwrap());
        assert!(!s.is_allowed(&id));
        assert!(!s.revoke(&id).unwrap());
    }

    #[test]
    fn invites_work_once() {
        let s = temp_store("invites");
        let code = s.create_invite("Work laptop", 1).unwrap();
        assert_eq!(s.redeem_invite("nope").unwrap(), None);
        assert_eq!(s.redeem_invite(&code.to_uppercase()).unwrap().as_deref(), Some("Work laptop"));
        assert_eq!(s.redeem_invite(&code).unwrap(), None);
        let stored = fs::read_to_string(s.dir.join("invites.json")).unwrap();
        assert!(!stored.contains(&code));
    }
}
