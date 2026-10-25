//! Local WebSocket <-> TCP bridge so the noVNC viewer in the window can talk
//! to macOS Screen Sharing (VNC, port 5900). Only listens on 127.0.0.1 and
//! only accepts connections that know the random per-launch token.

use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::{Bytes, Message};

pub struct Bridge {
    pub port: u16,
    pub token: String,
}

/// Returns where the Mac's VNC server is right now, or None if unknown.
pub type TargetFn = Arc<dyn Fn() -> Option<SocketAddr> + Send + Sync>;

pub async fn start(target: TargetFn) -> anyhow::Result<Bridge> {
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
            tokio::spawn(async move {
                if let Err(e) = handle(stream, &expected, target).await {
                    eprintln!("vnc bridge: {e}");
                }
            });
        }
    });

    Ok(Bridge { port, token })
}

async fn handle(stream: TcpStream, expected: &str, target: TargetFn) -> anyhow::Result<()> {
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

    let Some(addr) = target() else {
        let _ = ws_tx.send(Message::Close(None)).await;
        anyhow::bail!("Mac address unknown");
    };
    let tcp = match tokio::time::timeout(std::time::Duration::from_secs(6), TcpStream::connect(addr)).await {
        Ok(Ok(s)) => s,
        _ => {
            let _ = ws_tx.send(Message::Close(None)).await;
            anyhow::bail!("couldn't reach Screen Sharing at {addr}");
        }
    };
    tcp.set_nodelay(true)?;
    let (mut tcp_rx, mut tcp_tx) = tcp.into_split();

    let upstream = async {
        while let Some(msg) = ws_rx.next().await {
            match msg? {
                Message::Binary(data) => tcp_tx.write_all(&data).await?,
                Message::Text(text) => tcp_tx.write_all(text.as_bytes()).await?,
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = tcp_tx.shutdown().await;
        anyhow::Ok(())
    };
    let downstream = async {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = tcp_rx.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            ws_tx.send(Message::Binary(Bytes::copy_from_slice(&buf[..n]))).await?;
        }
        let _ = ws_tx.send(Message::Close(None)).await;
        anyhow::Ok(())
    };
    tokio::select! {
        r = upstream => r?,
        r = downstream => r?,
    }
    Ok(())
}
