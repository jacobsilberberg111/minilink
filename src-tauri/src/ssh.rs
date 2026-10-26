use anyhow::{anyhow, bail, Context, Result};
use russh::client::{self, KeyboardInteractiveAuthResponse, Msg};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, Disconnect};
use russh_sftp::client::SftpSession;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex as AsyncMutex;

/// Why a connection attempt failed, so the UI can say something useful.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    Network,
    Auth,
    HostKey,
}

#[derive(Debug)]
pub struct ConnectError {
    pub kind: FailKind,
    pub message: String,
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {}

#[derive(Default)]
struct KeyCheck {
    seen: Option<String>,
    mismatch: bool,
}

struct Handler {
    expected: Option<String>,
    check: Arc<Mutex<KeyCheck>>,
}

fn fingerprint(key: &PublicKeyOrCertificate) -> String {
    match key {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
        PublicKeyOrCertificate::Certificate(cert) => {
            cert.public_key().fingerprint(HashAlg::Sha256).to_string()
        }
    }
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = fingerprint(key);
        let mut check = self.check.lock().unwrap();
        let ok = match &self.expected {
            Some(expected) => *expected == fp,
            None => true,
        };
        check.mismatch = !ok;
        check.seen = Some(fp);
        Ok(ok)
    }
}

pub struct ExecOutput {
    pub code: Option<u32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ExecOutput {
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// How a connection reaches the Mac.
pub enum Via {
    /// Straight to the Mac on this network.
    Lan,
    /// Through MiniLink's link (remote access), from anywhere. Holding the link connection keeps
    /// it open for as long as this SSH session lives.
    Link(minilink_link::Connection),
}

pub struct SshConn {
    handle: client::Handle<Handler>,
    sftp: AsyncMutex<Option<Arc<SftpSession>>>,
    pub fingerprint: String,
    pub via: Via,
}

fn ssh_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(10)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    })
}

type Connected = Result<Result<client::Handle<Handler>, russh::Error>, tokio::time::error::Elapsed>;

impl SshConn {
    pub async fn connect(
        addr: SocketAddr,
        user: &str,
        password: &str,
        expected_key: Option<String>,
    ) -> Result<SshConn, ConnectError> {
        let check = Arc::new(Mutex::new(KeyCheck::default()));
        let handler = Handler { expected: expected_key, check: check.clone() };
        let connected =
            tokio::time::timeout(Duration::from_secs(10), client::connect(ssh_config(), addr, handler)).await;
        Self::finish(connected, check, user, password, Via::Lan).await
    }

    /// Connects over an already open stream, such as one through the link.
    pub async fn connect_stream<S>(
        stream: S,
        user: &str,
        password: &str,
        expected_key: Option<String>,
        via: Via,
    ) -> Result<SshConn, ConnectError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let check = Arc::new(Mutex::new(KeyCheck::default()));
        let handler = Handler { expected: expected_key, check: check.clone() };
        let connected =
            tokio::time::timeout(Duration::from_secs(20), client::connect_stream(ssh_config(), stream, handler)).await;
        Self::finish(connected, check, user, password, via).await
    }

    /// Checks the host key and signs in.
    async fn finish(
        connected: Connected,
        check: Arc<Mutex<KeyCheck>>,
        user: &str,
        password: &str,
        via: Via,
    ) -> Result<SshConn, ConnectError> {
        let mut handle = match connected {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => {
                if check.lock().unwrap().mismatch {
                    return Err(ConnectError {
                        kind: FailKind::HostKey,
                        message: "The Mac's identity key changed since you last connected. If you reinstalled macOS this is expected; otherwise something may be intercepting the connection.".into(),
                    });
                }
                return Err(ConnectError { kind: FailKind::Network, message: format!("Couldn't open SSH: {e}") });
            }
            Err(_) => {
                return Err(ConnectError { kind: FailKind::Network, message: "Timed out reaching the Mac over SSH.".into() })
            }
        };
        let fingerprint = check.lock().unwrap().seen.clone().unwrap_or_default();

        let auth_failed = || ConnectError {
            kind: FailKind::Auth,
            message: "The Mac rejected that username or password.".into(),
        };
        let net = |e: russh::Error| ConnectError { kind: FailKind::Network, message: format!("SSH error: {e}") };

        let pw = handle.authenticate_password(user, password).await.map_err(net)?;
        if !pw.success() {
            // macOS can be set up to only offer keyboard-interactive (PAM) logins.
            let mut resp = handle
                .authenticate_keyboard_interactive_start(user, None::<String>)
                .await
                .map_err(net)?;
            let mut rounds = 0;
            loop {
                match resp {
                    KeyboardInteractiveAuthResponse::Success => break,
                    KeyboardInteractiveAuthResponse::Failure { .. } => return Err(auth_failed()),
                    KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        rounds += 1;
                        if rounds > 4 {
                            return Err(auth_failed());
                        }
                        let answers = prompts
                            .iter()
                            .map(|p| if p.echo { String::new() } else { password.to_string() })
                            .collect();
                        resp = handle
                            .authenticate_keyboard_interactive_respond(answers)
                            .await
                            .map_err(net)?;
                    }
                }
            }
        }

        Ok(SshConn { handle, sftp: AsyncMutex::new(None), fingerprint, via })
    }

    /// For a connection through the link: whether it currently goes through a relay (rather than
    /// directly), and its round-trip time. None on the local network.
    pub fn link_path(&self) -> Option<(bool, Duration)> {
        match &self.via {
            Via::Lan => None,
            Via::Link(conn) => Some(minilink_link::client::describe(conn)),
        }
    }

    pub fn is_link(&self) -> bool {
        matches!(self.via, Via::Link(_))
    }

    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    pub async fn exec(&self, command: &str, stdin: Option<&[u8]>) -> Result<ExecOutput> {
        let mut ch = self.handle.channel_open_session().await?;
        ch.exec(true, command).await?;
        if let Some(input) = stdin {
            ch.data(input).await?;
        }
        ch.eof().await?;

        let mut out = ExecOutput { code: None, stdout: Vec::new(), stderr: Vec::new() };
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, ext: 1 } => out.stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => out.code = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok(out)
    }

    /// Runs a command with a hard time limit.
    pub async fn exec_timeout(&self, command: &str, stdin: Option<&[u8]>, secs: u64) -> Result<ExecOutput> {
        tokio::time::timeout(Duration::from_secs(secs), self.exec(command, stdin))
            .await
            .map_err(|_| anyhow!("The Mac took too long to answer"))?
    }

    /// Runs a command with sudo, feeding the password on stdin so it never appears in a process list.
    pub async fn sudo(&self, command: &str, password: &str, secs: u64) -> Result<ExecOutput> {
        let full = format!("sudo -S -p '' /bin/sh -c {}", shell_quote(command));
        let input = format!("{password}\n");
        let out = self.exec_timeout(&full, Some(input.as_bytes()), secs).await?;
        let err = out.stderr_str();
        if err.contains("incorrect password") || err.contains("Sorry, try again") {
            bail!("sudo rejected the password");
        }
        if err.contains("is not in the sudoers file") {
            bail!("This Mac account isn't an administrator, so it can't change power settings");
        }
        Ok(out)
    }

    pub async fn open_shell(&self, cols: u32, rows: u32) -> Result<Channel<Msg>> {
        let ch = self.handle.channel_open_session().await?;
        ch.request_pty(false, "xterm-256color", cols, rows, 0, 0, &[]).await?;
        ch.request_shell(false).await?;
        Ok(ch)
    }

    /// Opens a TCP connection from the Mac to host:port, carried over SSH (port forwarding).
    pub async fn tunnel(&self, host: &str, port: u32) -> Result<Channel<Msg>> {
        Ok(self.handle.channel_open_direct_tcpip(host, port, "127.0.0.1", 0).await?)
    }

    pub async fn sftp(&self) -> Result<Arc<SftpSession>> {
        let mut guard = self.sftp.lock().await;
        if let Some(s) = guard.as_ref() {
            return Ok(s.clone());
        }
        let ch = self.handle.channel_open_session().await?;
        ch.request_subsystem(true, "sftp").await?;
        let session = SftpSession::new(ch.into_stream()).await.context("Couldn't start file transfer (SFTP)")?;
        session.set_timeout(30);
        let session = Arc::new(session);
        *guard = Some(session.clone());
        Ok(session)
    }

    /// Drops a broken SFTP session so the next call opens a fresh one.
    pub async fn reset_sftp(&self) {
        *self.sftp.lock().await = None;
    }

    pub async fn close(&self) {
        let _ = self.handle.disconnect(Disconnect::ByApplication, "", "en").await;
    }
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
