//! MiniLink Turbo: a fast screen stream that replaces Apple's Screen Sharing for MiniLink.
//!
//! A small helper app (mac/turbo/main.swift) is built on the Mac with Apple's command-line tools,
//! installed as `~/Applications/MiniLink Turbo.app` and run by a LaunchAgent in the login session.
//! It captures the screen with ScreenCaptureKit, encodes hardware H.264 and listens on the Mac's
//! 127.0.0.1:47800. MiniLink reaches it through an SSH tunnel and hands each message to the window
//! over a local WebSocket, where WebCodecs decodes the video.

use crate::ssh::{shell_quote, SshConn};
use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Bytes, Message};

const LABEL: &str = "app.minilink.turbo";
const PORT: u32 = 47800;
const SOURCE: &str = include_str!("../../mac/turbo/main.swift");

/// The helper's source with any Windows line endings (from a git checkout) removed. Its hash decides
/// when the Mac rebuilds the helper, which resets its permissions, so it mustn't depend on that.
fn source() -> String {
    SOURCE.replace("\r\n", "\n")
}
const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>app.minilink.turbo</string>
  <key>CFBundleName</key><string>MiniLink Turbo</string>
  <key>CFBundleDisplayName</key><string>MiniLink Turbo</string>
  <key>CFBundleExecutable</key><string>MiniLinkTurbo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
"#;

/// Builds, signs and swaps in the helper on the Mac; `{name}` placeholders are filled in by `build`.
/// It's signed with the hardened runtime, so nothing can be injected into it to borrow its
/// permissions.
///
/// The signature comes from a certificate made once on the Mac, in its own keychain beside the
/// source (kept off the user's keychain list, unlocked by a random password stored with it). macOS
/// ties Turbo's Screen Recording and Accessibility permissions to that certificate rather than to
/// one build, so an update keeps them. If the certificate can't be set up it signs ad hoc, which
/// works but needs the permissions again after each update. It reports which signer the old and
/// new builds used, so permissions are only cleared when that changes.
const BUILD_SCRIPT: &str = r#"set -e
cd {src}
xcode-select -p >/dev/null 2>&1 || { echo NO_TOOLS; exit 3; }
swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos13.0" -o MiniLinkTurbo.build main.swift
rm -rf {new}
mkdir -p {new}/Contents/MacOS {new}/Contents/Resources
mv MiniLinkTurbo.build {new}/Contents/MacOS/MiniLinkTurbo
cp Info.plist {new}/Contents/Info.plist
KC="$PWD/signing.keychain-db"; PWF="$PWD/signing.pw"; NAME="MiniLink Turbo Signing"
if [ ! -f "$KC" ] || [ ! -s "$PWF" ]; then
  rm -f "$KC" "$PWF"
  ( umask 077; openssl rand -hex 24 > "$PWF" )
  PW=$(cat "$PWF")
  T=$(mktemp -d)
  printf '[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=%s\n[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=critical,codeSigning\n' "$NAME" > "$T/req.cnf"
  SEARCH=$(security list-keychains -d user)
  if openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$T/req.cnf" -keyout "$T/key.pem" -out "$T/cert.pem" >/dev/null 2>&1 \
     && openssl pkcs12 -export -inkey "$T/key.pem" -in "$T/cert.pem" -out "$T/id.p12" -passout pass:"$PW" -name "$NAME" >/dev/null 2>&1 \
     && security create-keychain -p "$PW" "$KC" && security set-keychain-settings "$KC" \
     && security import "$T/id.p12" -k "$KC" -P "$PW" -T /usr/bin/codesign >/dev/null \
     && security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$PW" "$KC" >/dev/null; then :; else rm -f "$KC"; fi
  [ -n "$SEARCH" ] && eval security list-keychains -d user -s $SEARCH
  rm -rf "$T"
fi
SIGNER=adhoc
if [ -f "$KC" ] && security unlock-keychain -p "$(cat "$PWF")" "$KC" 2>/dev/null; then
  ID=$(security find-certificate -c "$NAME" -Z "$KC" 2>/dev/null | awk '/SHA-1/{print $NF}')
  if [ -n "$ID" ] && codesign --force --keychain "$KC" --sign "$ID" --options runtime --identifier {label} {new} 2>/dev/null; then SIGNER=$ID; fi
fi
if [ "$SIGNER" = adhoc ]; then codesign --force --sign - --options runtime --identifier {label} {new}; fi
echo "SIGNER_BEFORE=$(cat {app}/Contents/Resources/signer 2>/dev/null || echo adhoc)"
echo "$SIGNER" > {new}/Contents/Resources/signer
echo "SIGNER_AFTER=$SIGNER"
echo {hash} > {new}/Contents/Resources/source.sha256
echo {version} > {new}/Contents/Resources/version
launchctl bootout {target} 2>/dev/null || true
rm -rf {app}
mv {new} {app}
echo BUILT"#;

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub installed: bool,
    pub running: bool,
    /// Whether the helper on the Mac was built from the source bundled in this MiniLink.
    pub up_to_date: bool,
    /// Whether Apple's command-line tools (needed to build the helper) are installed.
    pub tools: bool,
    /// Permissions the helper reported when it last started, if known.
    pub screen: Option<bool>,
    pub input: Option<bool>,
    /// Last lines of the helper's log, newest last.
    pub log: String,
}

struct Paths {
    uid: String,
    src: String,
    app: String,
    plist: String,
    log: String,
}

impl Paths {
    fn target(&self) -> String {
        format!("gui/{}/{LABEL}", self.uid)
    }
    fn binary(&self) -> String {
        format!("{}/Contents/MacOS/MiniLinkTurbo", self.app)
    }
    fn hash_file(&self) -> String {
        format!("{}/Contents/Resources/source.sha256", self.app)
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
        src: format!("{home}/Library/Application Support/MiniLink/turbo"),
        app: format!("{home}/Applications/MiniLink Turbo.app"),
        plist: format!("{home}/Library/LaunchAgents/{LABEL}.plist"),
        log: format!("{home}/Library/Logs/MiniLink/turbo.log"),
        uid,
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist(p: &Paths) -> String {
    let binary = xml_escape(&p.binary());
    let log = xml_escape(&p.log);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{binary}</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

/// The helper's source, bundle description and build steps together; a change to any means a rebuild.
fn source_hash() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(source().as_bytes());
    h.update(INFO_PLIST.as_bytes());
    h.update(BUILD_SCRIPT.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

async fn write_file(conn: &SshConn, path: &str, contents: &str) -> Result<()> {
    let cmd = format!("cat > {}", shell_quote(path));
    let out = conn.exec_timeout(&cmd, Some(contents.as_bytes()), 20).await?;
    if out.code != Some(0) {
        bail!("Couldn't write {path}: {}", out.stderr_str().trim());
    }
    Ok(())
}

/// Reads "Screen Recording allowed, Accessibility NOT allowed" from the helper's last start.
fn permissions(log: &str) -> (Option<bool>, Option<bool>) {
    let Some(line) = log.lines().rev().find(|l| l.contains(" starting; Screen Recording ")) else {
        return (None, None);
    };
    let screen = line.split("Screen Recording ").nth(1).map(|s| s.starts_with("allowed"));
    let input = line.split("Accessibility ").nth(1).map(|s| s.starts_with("allowed"));
    (screen, input)
}

pub async fn status(conn: &SshConn) -> Result<Status> {
    let p = paths(conn).await?;
    status_at(conn, &p).await
}

async fn status_at(conn: &SshConn, p: &Paths) -> Result<Status> {
    let cmd = format!(
        "[ -x {binary} ] && echo installed; launchctl print {target} 2>/dev/null | grep -q 'state = running' && echo running; \
         xcode-select -p >/dev/null 2>&1 && echo tools; echo \"hash=$(cat {hash} 2>/dev/null)\"; \
         echo \"version=$(cat {version} 2>/dev/null)\"; echo ---; tail -n 40 {log} 2>/dev/null",
        binary = shell_quote(&p.binary()),
        target = p.target(),
        hash = shell_quote(&p.hash_file()),
        version = shell_quote(&format!("{}/Contents/Resources/version", p.app)),
        log = shell_quote(&p.log),
    );
    let out = conn.exec_timeout(&cmd, None, 15).await?.stdout_str();
    let (head, log) = out.split_once("---\n").unwrap_or((&out, ""));
    let remote_hash = head.lines().find_map(|l| l.strip_prefix("hash=")).unwrap_or("").trim();
    let remote_version: u32 = head.lines().find_map(|l| l.strip_prefix("version=")?.trim().parse().ok()).unwrap_or(0);
    let (screen, input) = permissions(log);
    Ok(Status {
        installed: head.lines().any(|l| l == "installed"),
        running: head.lines().any(|l| l == "running"),
        // A newer helper put there by a newer MiniLink is left alone: the protocol stays
        // compatible, and swapping builds back and forth would cost its permissions each time.
        up_to_date: remote_hash == source_hash() || remote_version > bundled_version(),
        tools: head.lines().any(|l| l == "tools"),
        screen,
        input,
        log: log.trim_end().to_string(),
    })
}

fn build_script(p: &Paths) -> String {
    BUILD_SCRIPT
        .replace("{src}", &shell_quote(&p.src))
        .replace("{new}", &shell_quote(&format!("{}.new", p.app)))
        .replace("{app}", &shell_quote(&p.app))
        .replace("{label}", LABEL)
        .replace("{hash}", &source_hash())
        .replace("{version}", &bundled_version().to_string())
        .replace("{target}", &p.target())
}

/// The helper version in the bundled source (`let version = "2"`).
fn bundled_version() -> u32 {
    source()
        .lines()
        .find_map(|l| l.trim().strip_prefix("let version = \"")?.strip_suffix('"')?.parse().ok())
        .unwrap_or(0)
}

/// Builds the helper on the Mac and swaps it in; this only runs when the source changed. Returns
/// whether the build was signed by a different signer than the one it replaced, which is when macOS
/// stops honouring the old permissions (see `BUILD_SCRIPT`).
async fn build(conn: &SshConn, p: &Paths) -> Result<bool> {
    write_file(conn, &format!("{}/main.swift", p.src), &source()).await.context("uploading the helper's source")?;
    write_file(conn, &format!("{}/Info.plist", p.src), INFO_PLIST).await?;
    let out = conn.exec_timeout(&build_script(p), None, 300).await.context("building the helper on the Mac")?;
    let stdout = out.stdout_str();
    if stdout.contains("NO_TOOLS") {
        bail!("The Mac needs Apple's Command Line Tools to build Turbo. On the Mac, open Terminal and run: xcode-select --install");
    }
    if !stdout.contains("BUILT") {
        let err = out.stderr_str();
        let detail = err.lines().filter(|l| l.contains("error")).take(5).collect::<Vec<_>>().join("\n");
        bail!("Building Turbo on the Mac failed: {}", if detail.is_empty() { err.trim() } else { &detail });
    }
    Ok(signer_changed(&stdout))
}

/// From the build's output: did the signer change (ad hoc signatures count as always changing)?
fn signer_changed(build_output: &str) -> bool {
    let value = |key: &str| build_output.lines().find_map(|l| l.strip_prefix(key)).map(str::trim);
    match (value("SIGNER_BEFORE="), value("SIGNER_AFTER=")) {
        (Some(before), Some(after)) => before != after || after == "adhoc",
        _ => true,
    }
}

/// Installs (building if needed) and starts the helper.
pub async fn install(conn: &SshConn, password: &str) -> Result<Status> {
    let p = paths(conn).await?;
    let dirs = [p.src.clone(), dir_of(&p.app), dir_of(&p.plist), dir_of(&p.log)]
        .iter()
        .map(|d| shell_quote(d))
        .collect::<Vec<_>>()
        .join(" ");
    conn.exec_timeout(&format!("mkdir -p {dirs}"), None, 10).await?;

    let before = status_at(conn, &p).await?;
    let rebuilt = !before.installed || !before.up_to_date;
    let new_signer = if rebuilt { build(conn, &p).await? } else { false };
    write_file(conn, &p.plist, &plist(&p)).await.context("installing the background job")?;

    let start = format!(
        "launchctl bootout {target} 2>/dev/null; sleep 1; : > {log}; launchctl bootstrap gui/{uid} {plist}",
        target = p.target(),
        log = shell_quote(&p.log),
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
            bail!("macOS wouldn't start Turbo: {}", out.stderr_str().trim());
        }
    }
    let status = wait_listening(conn, &p).await?;
    if rebuilt && before.installed && new_signer {
        forget_old_permissions(conn).await?;
        return restart(conn).await;
    }
    Ok(status)
}

/// A helper signed by a new signer isn't covered by the permissions macOS gave the old one, but
/// macOS keeps showing them (a switch that's on but doesn't work) and doesn't ask again.
/// Clearing them makes it ask afresh. This only works once the new build has run; clearing them
/// any earlier leaves macOS silently refusing it.
async fn forget_old_permissions(conn: &SshConn) -> Result<()> {
    conn.exec_timeout(
        &format!("for s in ScreenCapture Accessibility PostEvent; do tccutil reset \"$s\" {LABEL} >/dev/null 2>&1; done; true"),
        None,
        20,
    )
    .await?;
    Ok(())
}

fn dir_of(path: &str) -> String {
    path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_else(|| path.to_string())
}

/// Polls the log until the helper says it's listening (or gives up after a few seconds).
async fn wait_listening(conn: &SshConn, p: &Paths) -> Result<Status> {
    let mut last = None;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let s = status_at(conn, p).await?;
        let done = s.log.contains("listening on") || s.log.contains("couldn't listen");
        last = Some(s);
        if done {
            break;
        }
    }
    match last {
        Some(s) => Ok(s),
        None => status_at(conn, p).await,
    }
}

/// Restarts the helper, e.g. after its permissions were granted.
pub async fn restart(conn: &SshConn) -> Result<Status> {
    let p = paths(conn).await?;
    let out = conn.exec_timeout(&format!("launchctl kickstart -k {}", p.target()), None, 15).await?;
    if out.code != Some(0) {
        bail!("Couldn't restart Turbo: {}", out.stderr_str().trim());
    }
    wait_listening(conn, &p).await
}

pub async fn uninstall(conn: &SshConn) -> Result<Status> {
    let p = paths(conn).await?;
    let cmd = format!(
        "launchctl bootout {} 2>/dev/null; rm -f {}; rm -rf {} {}",
        p.target(),
        shell_quote(&p.plist),
        shell_quote(&p.app),
        shell_quote(&p.src),
    );
    conn.exec_timeout(&cmd, None, 20).await?;
    status_at(conn, &p).await
}

// ---------- pausing AWDL while streaming ----------

/// Where the AWDL guard keeps its process id while it runs (root's, cleared on restart).
const QUIET_PID: &str = "/var/run/minilink-quiet-wifi.pid";

/// Runs as root on the Mac. About twice a second macOS takes the Wi-Fi radio off its channel
/// for AWDL (AirDrop, Handoff, Universal Control), which delivers Turbo's frames in bursts.
/// While a Turbo viewer is connected this keeps the awdl0 interface down (macOS keeps trying to
/// bring it back, so it checks every second). Once no viewer has been connected for about six
/// seconds, or when it's stopped, it brings AWDL back up and exits.
const QUIET_GUARD: &str = r#"P=__PID__
if ! (set -C; echo $$ > $P) 2>/dev/null; then
  kill -0 "$(cat $P 2>/dev/null)" 2>/dev/null && exit 0
  echo $$ > $P
fi
WAS_UP=$(ifconfig awdl0 2>/dev/null | head -1 | grep -c '<UP')
trap '[ "$WAS_UP" = 1 ] && ifconfig awdl0 up; rm -f $P' EXIT
trap 'exit 0' HUP INT TERM
idle=0
while [ $idle -lt 6 ]; do
  if netstat -an -p tcp 2>/dev/null | grep -q '\.__PORT__ .*ESTABLISHED'; then
    idle=0
    ifconfig awdl0 2>/dev/null | head -1 | grep -q '<UP' && ifconfig awdl0 down
  else
    idle=$((idle + 1))
  fi
  sleep 1
done"#;

fn quiet_guard() -> String {
    QUIET_GUARD.replace("__PID__", QUIET_PID).replace("__PORT__", &PORT.to_string())
}

/// Starts (or stops) the AWDL guard on the Mac. Starting is a no-op when it's already running.
pub async fn quiet_wifi(conn: &SshConn, password: &str, on: bool) -> Result<()> {
    let cmd = if on {
        format!("nohup /bin/sh -c {} </dev/null >/dev/null 2>&1 &", shell_quote(&quiet_guard()))
    } else {
        format!("[ -f {QUIET_PID} ] && kill \"$(cat {QUIET_PID})\" 2>/dev/null; true")
    };
    let out = conn.sudo(&cmd, password, 15).await?;
    if out.code != Some(0) {
        bail!("{}", out.stderr_str().trim());
    }
    Ok(())
}

// ---------- the stream bridge ----------

pub struct Bridge {
    pub port: u16,
    pub token: String,
}

/// Returns the current SSH connection to the Mac, if there is one.
pub type ConnFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<Arc<SshConn>>> + Send>> + Send + Sync>;
pub type LogFn = Arc<dyn Fn(String) + Send + Sync>;
/// Called each time a viewer's stream to the helper opens.
pub type StreamFn = Arc<dyn Fn() + Send + Sync>;

/// Close code telling the viewer the helper isn't running on the Mac (or SSH is down).
const CLOSE_UNREACHABLE: u16 = 4001;

/// Starts the local WebSocket server the Turbo viewer connects to. Only listens on 127.0.0.1 and
/// only accepts connections that know the random per-launch token.
pub async fn start(conn: ConnFn, log: LogFn, opened: StreamFn) -> Result<Bridge> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token: String = {
        use rand::Rng;
        let mut rng = rand::rng();
        (0..32).map(|_| format!("{:x}", rng.random_range(0..16u8))).collect()
    };
    let expected = format!("/{token}");

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let expected = expected.clone();
            let conn = conn.clone();
            let log = log.clone();
            let opened = opened.clone();
            tokio::spawn(async move {
                if let Err(e) = handle(stream, &expected, conn, log.clone(), opened).await {
                    log(format!("turbo bridge error: {e}"));
                }
            });
        }
    });

    Ok(Bridge { port, token })
}

async fn handle(stream: TcpStream, expected: &str, conn: ConnFn, log: LogFn, opened: StreamFn) -> Result<()> {
    stream.set_nodelay(true)?;
    let callback = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().path() != expected {
            let mut err = ErrorResponse::new(Some("forbidden".into()));
            *err.status_mut() = StatusCode::FORBIDDEN;
            return Err(err);
        }
        Ok(resp)
    };
    let ws = tokio_tungstenite::accept_hdr_async(stream, callback).await?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let close = |reason: String| {
        Message::Close(Some(CloseFrame { code: CloseCode::from(CLOSE_UNREACHABLE), reason: reason.into() }))
    };

    let Some(ssh) = conn().await else {
        let _ = ws_tx.send(close("not connected to the Mac over SSH".into())).await;
        bail!("no SSH connection");
    };
    // MINILINK_TURBO_PORT points a development build at a trial helper running beside the real one.
    let port = std::env::var("MINILINK_TURBO_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(PORT);
    let channel = match tokio::time::timeout(Duration::from_secs(8), ssh.tunnel("127.0.0.1", port)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            let _ = ws_tx.send(close(format!("Turbo isn't answering on the Mac ({e})"))).await;
            bail!("couldn't reach Turbo on the Mac: {e}");
        }
        Err(_) => {
            let _ = ws_tx.send(close("timed out reaching Turbo on the Mac".into())).await;
            bail!("timed out opening the tunnel");
        }
    };
    log("turbo: tunnel to the Mac's helper open".into());
    opened();
    let (mut mac_rx, mut mac_tx) = tokio::io::split(channel.into_stream());
    let started = Instant::now();
    let mut from_mac = 0u64;
    let mut frames = 0u64;

    let upstream = async {
        // The viewer sends complete protocol messages; pass them through as they are.
        while let Some(msg) = ws_rx.next().await {
            match msg? {
                Message::Binary(data) => mac_tx.write_all(&data).await?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = mac_tx.shutdown().await;
        anyhow::Ok("the viewer closed the stream")
    };
    let downstream = async {
        // Split the Mac's byte stream into messages so each WebSocket message is exactly one.
        let mut header = [0u8; 5];
        loop {
            if mac_rx.read_exact(&mut header).await.is_err() {
                break;
            }
            let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if len > 64 << 20 {
                bail!("the helper sent a {len}-byte message");
            }
            let mut msg = vec![0u8; 5 + len];
            msg[..5].copy_from_slice(&header);
            mac_rx.read_exact(&mut msg[5..]).await?;
            from_mac += msg.len() as u64;
            if header[0] == 0x03 {
                frames += 1;
            }
            ws_tx.send(Message::Binary(Bytes::from(msg))).await?;
        }
        let _ = ws_tx.send(Message::Close(None)).await;
        anyhow::Ok("the Mac's helper closed the stream")
    };
    let ended = tokio::select! {
        r = upstream => r,
        r = downstream => r,
    };
    // Finish the WebSocket closing handshake so the viewer sees a clean close.
    let _ = ws_tx.close().await;
    let why = match &ended {
        Ok(reason) => reason.to_string(),
        Err(e) => format!("error: {e}"),
    };
    let secs = started.elapsed().as_secs_f64();
    log(format!(
        "turbo: stream closed after {secs:.1}s ({why}); {frames} frames, {:.1} MB, {:.1} Mbps average",
        from_mac as f64 / 1e6,
        from_mac as f64 * 8.0 / 1e6 / secs.max(0.001),
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_paths() -> Paths {
        Paths {
            uid: "501".into(),
            src: "/Users/a&b/Library/Application Support/MiniLink/turbo".into(),
            app: "/Users/a&b/Applications/MiniLink Turbo.app".into(),
            plist: "/Users/a&b/Library/LaunchAgents/app.minilink.turbo.plist".into(),
            log: "/Users/a&b/Library/Logs/MiniLink/turbo.log".into(),
        }
    }

    #[test]
    fn plist_runs_the_bundle_binary() {
        let p = sample_paths();
        let x = plist(&p);
        assert!(x.contains("<string>/Users/a&amp;b/Applications/MiniLink Turbo.app/Contents/MacOS/MiniLinkTurbo</string>"));
        assert!(x.contains("<string>Aqua</string>"));
        assert_eq!(p.target(), "gui/501/app.minilink.turbo");
    }

    #[test]
    fn quiet_guard_fills_every_placeholder() {
        let guard = quiet_guard();
        assert!(!guard.contains("__"), "placeholder left in the AWDL guard");
        assert!(guard.contains("P=/var/run/minilink-quiet-wifi.pid"));
        assert!(guard.contains(r"grep -q '\.47800 .*ESTABLISHED'"));
    }

    #[test]
    fn build_script_fills_every_placeholder() {
        let script = build_script(&sample_paths());
        for name in ["src", "new", "app", "label", "hash", "version", "target"] {
            assert!(!script.contains(&format!("{{{name}}}")), "{{{name}}} left in the script");
        }
        assert!(script.contains("cd '/Users/a&b/Library/Application Support/MiniLink/turbo'"));
        assert!(script.contains("mv '/Users/a&b/Applications/MiniLink Turbo.app.new' '/Users/a&b/Applications/MiniLink Turbo.app'"));
        assert!(script.contains("--options runtime --identifier app.minilink.turbo"));
    }

    #[test]
    fn reads_permissions_from_the_log() {
        let log = "2026-10-26T08:00:00Z MiniLink Turbo 1 starting; Screen Recording NOT allowed, Accessibility NOT allowed\n\
                   2026-10-26T08:05:00Z MiniLink Turbo 1 starting; Screen Recording allowed, Accessibility NOT allowed\n\
                   2026-10-26T08:05:00Z listening on 127.0.0.1:47800";
        assert_eq!(permissions(log), (Some(true), Some(false)));
        assert_eq!(permissions("nothing yet"), (None, None));
    }

    #[test]
    fn reads_the_bundled_helper_version() {
        assert!(bundled_version() >= 2);
    }

    #[test]
    fn permissions_are_only_cleared_when_the_signer_changes() {
        assert!(signer_changed("SIGNER_BEFORE=adhoc\nSIGNER_AFTER=96CC99\nBUILT"));
        assert!(!signer_changed("SIGNER_BEFORE=96CC99\nSIGNER_AFTER=96CC99\nBUILT"));
        assert!(signer_changed("SIGNER_BEFORE=adhoc\nSIGNER_AFTER=adhoc\nBUILT"));
        assert!(signer_changed("BUILT"));
    }

    #[test]
    fn source_has_no_windows_line_endings() {
        assert!(!source().contains('\r'));
    }

    #[test]
    fn source_hash_is_hex_sha256() {
        let h = source_hash();
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
