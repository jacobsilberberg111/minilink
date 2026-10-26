//! Local WebSocket <-> TCP bridge so the noVNC viewer in the window can talk
//! to macOS Screen Sharing (VNC, port 5900). Only listens on 127.0.0.1 and
//! only accepts connections that know the random per-launch token. Away from
//! home, it goes through the SSH session (which runs over the link) instead.

use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use crate::ssh::SshConn;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::{Bytes, Message};

pub struct Bridge {
    pub port: u16,
    pub token: String,
}

/// How to reach the Mac's VNC server right now.
pub enum Target {
    /// Directly, on this network.
    Tcp(SocketAddr),
    /// Through this SSH session, to the Mac's own port 5900.
    Ssh(Arc<SshConn>),
}

/// Returns how to reach the Mac's VNC server right now, or None if unknown.
pub type TargetFn = Arc<dyn Fn() -> Option<Target> + Send + Sync>;

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
/// Receives one line describing what the bridge did, for the Screen tab's log.
pub type LogFn = Arc<dyn Fn(String) + Send + Sync>;

static ACTIVE_SESSIONS: AtomicUsize = AtomicUsize::new(0);

/// How many screen sessions are open right now. While one is, Screen Sharing is clearly up, so
/// the monitor skips its port check (each check shows up as a connection in the Mac's log).
pub fn active_sessions() -> usize {
    ACTIVE_SESSIONS.load(Ordering::Relaxed)
}

struct SessionGuard;

impl SessionGuard {
    fn new() -> Self {
        ACTIVE_SESSIONS.fetch_add(1, Ordering::Relaxed);
        SessionGuard
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        ACTIVE_SESSIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub async fn start(target: TargetFn, log: LogFn) -> anyhow::Result<Bridge> {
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
            let target = target.clone();
            let log = log.clone();
            tokio::spawn(async move {
                if let Err(e) = handle(stream, &expected, target, log.clone()).await {
                    log(format!("bridge error: {e}"));
                }
            });
        }
    });

    Ok(Bridge { port, token })
}

async fn handle(stream: TcpStream, expected: &str, target: TargetFn, log: LogFn) -> anyhow::Result<()> {
    let callback = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().path() != expected {
            let mut err = ErrorResponse::new(Some("forbidden".into()));
            *err.status_mut() = StatusCode::FORBIDDEN;
            return Err(err);
        }
        // noVNC may ask for the "binary" subprotocol; echo it back or the browser drops us.
        if let Some(protos) = req.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()) {
            if protos.split(',').any(|p| p.trim() == "binary") {
                resp.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static("binary"));
            }
        }
        Ok(resp)
    };
    let ws = tokio_tungstenite::accept_hdr_async(stream, callback).await?;
    let (mut ws_tx, mut ws_rx) = ws.split();

    let Some(target) = target() else {
        let _ = ws_tx.send(Message::Close(None)).await;
        anyhow::bail!("no address known for the Mac");
    };
    let (stream, place): (Box<dyn Stream>, String) = match target {
        Target::Tcp(addr) => {
            let tcp = match tokio::time::timeout(std::time::Duration::from_secs(6), TcpStream::connect(addr)).await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    anyhow::bail!("couldn't reach Screen Sharing at {addr}: {e}");
                }
                Err(_) => {
                    let _ = ws_tx.send(Message::Close(None)).await;
                    anyhow::bail!("timed out reaching Screen Sharing at {addr}");
                }
            };
            tcp.set_nodelay(true)?;
            (Box::new(tcp), addr.to_string())
        }
        Target::Ssh(conn) => match conn.tunnel("127.0.0.1", 5900).await {
            Ok(ch) => (Box::new(ch.into_stream()), "the Mac, through the SSH session".to_string()),
            Err(e) => {
                let _ = ws_tx.send(Message::Close(None)).await;
                anyhow::bail!("couldn't reach Screen Sharing through SSH: {e}");
            }
        },
    };
    let _session = SessionGuard::new();
    log(format!("bridge connected to Screen Sharing at {place}"));
    let (mut tcp_rx, mut tcp_tx) = tokio::io::split(stream);
    let started = Instant::now();
    let to_mac = Arc::new(AtomicU64::new(0));
    let from_mac = Arc::new(AtomicU64::new(0));

    let upstream = async {
        while let Some(msg) = ws_rx.next().await {
            match msg? {
                Message::Binary(data) => {
                    to_mac.fetch_add(data.len() as u64, Ordering::Relaxed);
                    tcp_tx.write_all(&data).await?
                }
                Message::Text(text) => tcp_tx.write_all(text.as_bytes()).await?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = tcp_tx.shutdown().await;
        anyhow::Ok("the viewer closed the session")
    };
    let downstream = async {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = tcp_rx.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            from_mac.fetch_add(n as u64, Ordering::Relaxed);
            ws_tx.send(Message::Binary(Bytes::copy_from_slice(&buf[..n]))).await?;
        }
        let _ = ws_tx.send(Message::Close(None)).await;
        anyhow::Ok("the Mac closed the session")
    };
    let ended = tokio::select! {
        r = upstream => r,
        r = downstream => r,
    };
    let why = match &ended {
        Ok(reason) => reason.to_string(),
        Err(e) => format!("error: {e}"),
    };
    log(format!(
        "bridge closed after {:.1}s ({why}); {} bytes from the Mac, {} bytes to the Mac",
        started.elapsed().as_secs_f64(),
        from_mac.load(Ordering::Relaxed),
        to_mac.load(Ordering::Relaxed),
    ));
    Ok(())
}
