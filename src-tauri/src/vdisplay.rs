//! Installs and controls MiniLink's virtual display on the Mac: a small JavaScript-for-Automation
//! script (mac/virtual-display.js) run by a LaunchAgent in the user's login session, so a Mac with
//! no monitor gets a real display that Screen Sharing can show.

use crate::ssh::{shell_quote, SshConn};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::time::Duration;

const LABEL: &str = "app.minilink.virtualdisplay";
const SCRIPT: &str = include_str!("../../mac/virtual-display.js");

/// The script with any Windows line endings (from a git checkout) removed, so its hash, which
/// decides when the Mac's copy is replaced, doesn't depend on how git checked it out.
fn script() -> String {
    SCRIPT.replace("\r\n", "\n")
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub installed: bool,
    pub running: bool,
    /// Whether the script on the Mac matches the one bundled in this version of MiniLink.
    pub up_to_date: bool,
    /// Last lines of the script's log, newest last.
    pub log: String,
    /// The display's everyday size, as the background job starts it.
    pub size: Option<[u32; 2]>,
    /// The Retina size it also offers for Turbo Ultra, if any.
    pub ultra: Option<[u32; 2]>,
}

struct Paths {
    uid: String,
    script: String,
    plist: String,
    log: String,
}

impl Paths {
    fn domain(&self) -> String {
        format!("gui/{}", self.uid)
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
        script: format!("{home}/Library/Application Support/MiniLink/virtual-display.js"),
        plist: format!("{home}/Library/LaunchAgents/{LABEL}.plist"),
        log: format!("{home}/Library/Logs/MiniLink/virtual-display.log"),
        uid,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist(p: &Paths, width: u32, height: u32, ultra: Option<[u32; 2]>) -> String {
    let script = xml_escape(&p.script);
    let log = xml_escape(&p.log);
    let ultra = ultra.map(|[w, h]| format!("\n    <string>{w}</string>\n    <string>{h}</string>")).unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/bin/osascript</string>
    <string>-l</string>
    <string>JavaScript</string>
    <string>{script}</string>
    <string>{width}</string>
    <string>{height}</string>{ultra}
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

async fn write_file(conn: &SshConn, path: &str, contents: &str) -> Result<()> {
    let cmd = format!("cat > {}", shell_quote(path));
    let out = conn.exec_timeout(&cmd, Some(contents.as_bytes()), 20).await?;
    if out.code != Some(0) {
        bail!("Couldn't write {path}: {}", out.stderr_str().trim());
    }
    Ok(())
}

fn script_hash() -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(script().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub async fn status(conn: &SshConn) -> Result<Status> {
    let p = paths(conn).await?;
    let cmd = format!(
        "[ -f {plist} ] && echo installed; launchctl print {domain}/{LABEL} 2>/dev/null | grep -q 'state = running' && echo running; \
         echo \"hash=$(shasum -a 256 {script} 2>/dev/null | cut -d' ' -f1)\"; \
         echo \"args=$(plutil -extract ProgramArguments json -o - {plist} 2>/dev/null)\"; echo ---; tail -n 30 {log} 2>/dev/null",
        plist = shell_quote(&p.plist),
        domain = p.domain(),
        script = shell_quote(&p.script),
        log = shell_quote(&p.log),
    );
    let out = conn.exec_timeout(&cmd, None, 15).await?.stdout_str();
    let (head, log) = out.split_once("---\n").unwrap_or((&out, ""));
    let remote_hash = head.lines().find_map(|l| l.strip_prefix("hash=")).unwrap_or("").trim();
    let (size, ultra) = sizes_from_args(head.lines().find_map(|l| l.strip_prefix("args=")).unwrap_or(""));
    Ok(Status {
        installed: head.lines().any(|l| l == "installed"),
        running: head.lines().any(|l| l == "running"),
        up_to_date: remote_hash == script_hash(),
        log: log.trim_end().to_string(),
        size,
        ultra,
    })
}

/// The sizes in the background job's arguments (a JSON array): everything after the script's path.
fn sizes_from_args(json: &str) -> (Option<[u32; 2]>, Option<[u32; 2]>) {
    let args: Vec<String> = serde_json::from_str(json.trim()).unwrap_or_default();
    let nums: Vec<u32> = args
        .iter()
        .skip_while(|a| !a.ends_with("virtual-display.js"))
        .skip(1)
        .filter_map(|a| a.parse().ok())
        .collect();
    let pair = |i: usize| nums.get(i).zip(nums.get(i + 1)).map(|(&w, &h)| [w, h]);
    (pair(0), pair(2))
}

/// Installs (or reinstalls at a new size) and starts the virtual display. `ultra` adds a Retina mode
/// of that size for Turbo Ultra.
pub async fn enable(conn: &SshConn, password: &str, width: u32, height: u32, ultra: Option<[u32; 2]>) -> Result<Status> {
    let p = paths(conn).await?;
    let dirs = [&p.script, &p.plist, &p.log]
        .iter()
        .map(|f| shell_quote(f.rsplit_once('/').map(|(d, _)| d).unwrap_or(f)))
        .collect::<Vec<_>>()
        .join(" ");
    conn.exec_timeout(&format!("mkdir -p {dirs}"), None, 10).await?;
    write_file(conn, &p.script, &script()).await.context("installing the display script")?;
    write_file(conn, &p.plist, &plist(&p, width, height, ultra)).await.context("installing the background job")?;

    let target = format!("{}/{LABEL}", p.domain());
    let restart = format!(
        "launchctl bootout {target} 2>/dev/null; sleep 1; : > {log}; launchctl bootstrap {domain} {plist}",
        log = shell_quote(&p.log),
        domain = p.domain(),
        plist = shell_quote(&p.plist),
    );
    let out = conn.exec_timeout(&restart, None, 20).await?;
    if out.code != Some(0) {
        // From an SSH session macOS sometimes refuses to start jobs in the desktop session;
        // as an administrator we can do it with sudo instead.
        let retry = format!("launchctl bootstrap {} {}", p.domain(), shell_quote(&p.plist));
        let out = conn.sudo(&retry, password, 20).await?;
        if out.code != Some(0) {
            bail!("macOS wouldn't start the virtual display: {}", out.stderr_str().trim());
        }
    }
    // The script retries a few times, so poll its log until it says it's running or gave up.
    let mut last = None;
    for _ in 0..15 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let s = status(conn).await?;
        let done = s.log.contains("ERROR") || s.log.contains("running; the virtual display");
        last = Some(s);
        if done {
            break;
        }
    }
    match last {
        Some(s) => Ok(s),
        None => status(conn).await,
    }
}

pub async fn disable(conn: &SshConn) -> Result<Status> {
    let p = paths(conn).await?;
    let cmd = format!(
        "launchctl bootout {}/{LABEL} 2>/dev/null; rm -f {} {}",
        p.domain(),
        shell_quote(&p.plist),
        shell_quote(&p.script),
    );
    conn.exec_timeout(&cmd, None, 20).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    status(conn).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_quotes_paths() {
        let p = Paths {
            uid: "501".into(),
            script: "/Users/a&b/Library/Application Support/MiniLink/virtual-display.js".into(),
            plist: "/Users/a&b/Library/LaunchAgents/app.minilink.virtualdisplay.plist".into(),
            log: "/Users/a&b/Library/Logs/MiniLink/virtual-display.log".into(),
        };
        let x = plist(&p, 1920, 1080, None);
        assert!(x.contains("<string>/Users/a&amp;b/Library/Application Support/MiniLink/virtual-display.js</string>"));
        assert!(x.contains("<string>1920</string>"));
        let u = plist(&p, 1920, 1080, Some([1707, 1067]));
        assert!(u.contains("<string>1080</string>\n    <string>1707</string>\n    <string>1067</string>\n  </array>"));
        assert!(x.contains("<string>Aqua</string>"));
        assert_eq!(p.domain(), "gui/501");
    }

    #[test]
    fn reads_sizes_from_the_job_arguments() {
        let args = r#"["/usr/bin/osascript","-l","JavaScript","/Users/a/Library/Application Support/MiniLink/virtual-display.js","1920","1080","1707","1067"]"#;
        assert_eq!(sizes_from_args(args), (Some([1920, 1080]), Some([1707, 1067])));
        let plain = r#"["/usr/bin/osascript","-l","JavaScript","/x/virtual-display.js","2560","1440"]"#;
        assert_eq!(sizes_from_args(plain), (Some([2560, 1440]), None));
        assert_eq!(sizes_from_args(""), (None, None));
    }

    #[test]
    fn script_hash_is_hex_sha256() {
        let h = script_hash();
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
