//! The Mac side: accepts connections from paired devices and connects their streams to the Mac's
//! SSH or Screen Sharing port. Unpaired devices can only present an invite code.

use crate::proto::{read_msg, write_msg, Reply, Request, ALLOWED_PORTS, ALPN};
use crate::store::Store;
use anyhow::Result;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, Watcher};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

pub fn log(message: impl AsRef<str>) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    eprintln!("{secs} {}", message.as_ref());
}

/// Wrong invite codes allowed per hour before pairing pauses, on top of codes being unguessable.
const MAX_BAD_CODES: usize = 20;

#[derive(Default)]
struct BadCodes(Vec<Instant>);

impl BadCodes {
    fn blocked(&mut self) -> bool {
        self.0.retain(|t| t.elapsed() < Duration::from_secs(3600));
        self.0.len() >= MAX_BAD_CODES
    }
}

pub async fn run(store: Store) -> Result<()> {
    let ep = Endpoint::builder(presets::N0)
        .secret_key(store.secret_key()?)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    log(format!("MiniLink link agent {} starting; id {}", env!("CARGO_PKG_VERSION"), ep.id()));
    let watch = ep.clone();
    tokio::spawn(async move {
        watch.online().await;
        let relay = watch.addr().relay_urls().next().map(|u| u.to_string()).unwrap_or_else(|| "none".into());
        log(format!("online; home relay {relay}"));
        // Log when the home relay changes (e.g. the network changed).
        let mut addrs = watch.watch_addr();
        let mut last = relay;
        while let Ok(addr) = addrs.updated().await {
            let relay = addr.relay_urls().next().map(|u| u.to_string()).unwrap_or_else(|| "none".into());
            if relay != last {
                log(format!("home relay is now {relay}"));
                last = relay;
            }
        }
    });

    let store = Arc::new(store);
    let bad = Arc::new(Mutex::new(BadCodes::default()));
    while let Some(incoming) = ep.accept().await {
        let store = store.clone();
        let bad = bad.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    log(format!("incoming connection failed: {e}"));
                    return;
                }
            };
            serve(conn, store, bad).await;
        });
    }
    Ok(())
}

fn path_of(conn: &Connection) -> String {
    match conn.paths().iter().find(|p| p.is_selected()) {
        Some(p) if p.is_relay() => format!("relayed, {} ms", p.rtt().as_millis()),
        Some(p) => format!("direct, {} ms", p.rtt().as_millis()),
        None => "no path yet".into(),
    }
}

async fn serve(conn: Connection, store: Arc<Store>, bad: Arc<Mutex<BadCodes>>) {
    let peer = conn.remote_id();
    let name = store.devices().into_iter().find(|d| d.id == peer.to_string()).map(|d| d.name);
    log(format!("{} connected ({})", name.as_deref().unwrap_or("an unpaired device"), peer.fmt_short()));
    let mut streams = 0u64;
    loop {
        let (send, recv) = match conn.accept_bi().await {
            Ok(s) => s,
            Err(_) => break,
        };
        streams += 1;
        if streams == 1 {
            log(format!("{}: {}", peer.fmt_short(), path_of(&conn)));
        }
        let store = store.clone();
        let bad = bad.clone();
        tokio::spawn(async move {
            if let Err(e) = stream(peer, send, recv, &store, &bad).await {
                log(format!("{}: stream ended: {e:#}", peer.fmt_short()));
            }
        });
    }
    log(format!("{} disconnected after {streams} streams", peer.fmt_short()));
}

async fn stream(peer: EndpointId, mut send: SendStream, mut recv: RecvStream, store: &Store, bad: &Mutex<BadCodes>) -> Result<()> {
    let req: Request = read_msg(&mut recv).await?;
    match req {
        Request::Pair { code, name } => {
            let reply = if store.is_allowed(&peer) {
                Reply::ok()
            } else if bad.lock().unwrap().blocked() {
                Reply::err("Too many wrong invite codes; pairing is paused for an hour.")
            } else {
                match store.redeem_invite(&code)? {
                    Some(invite_name) => {
                        let name = if name.trim().is_empty() { invite_name } else { name.trim().to_string() };
                        store.allow(&peer, &name)?;
                        log(format!("paired {name} ({})", peer.fmt_short()));
                        Reply::ok()
                    }
                    None => {
                        bad.lock().unwrap().0.push(Instant::now());
                        log(format!("{} tried an invite code that's wrong, used or expired", peer.fmt_short()));
                        Reply::err("That invite is wrong, already used, or expired. Create a new one.")
                    }
                }
            };
            write_msg(&mut send, &reply).await?;
            send.finish()?;
        }
        Request::Tcp { port } => {
            if !store.is_allowed(&peer) {
                write_msg(&mut send, &Reply::err("This device isn't paired with the Mac.")).await?;
                send.finish()?;
                return Ok(());
            }
            if !ALLOWED_PORTS.contains(&port) {
                write_msg(&mut send, &Reply::err(format!("Port {port} isn't one MiniLink forwards."))).await?;
                send.finish()?;
                return Ok(());
            }
            let mut tcp = match TcpStream::connect(("127.0.0.1", port)).await {
                Ok(t) => t,
                Err(e) => {
                    let what = if port == 22 { "Remote Login (SSH)" } else { "Screen Sharing" };
                    write_msg(&mut send, &Reply::err(format!("{what} isn't answering on the Mac ({e})."))).await?;
                    send.finish()?;
                    return Ok(());
                }
            };
            tcp.set_nodelay(true)?;
            write_msg(&mut send, &Reply::ok()).await?;
            let mut link = tokio::io::join(recv, send);
            let (up, down) = tokio::io::copy_bidirectional(&mut link, &mut tcp).await?;
            log(format!("{}: port {port} closed; {up} bytes in, {down} bytes out", peer.fmt_short()));
        }
    }
    Ok(())
}
