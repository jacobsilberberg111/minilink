//! The device side: MiniLink (or `minilink-link connect`) dialing the Mac's agent by its id.

use crate::proto::{read_msg, write_msg, Invite, Reply, Request, ALPN};
use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey};
use std::time::Duration;

/// One end of a forwarded TCP connection, readable and writable like a socket.
pub type LinkStream = tokio::io::Join<RecvStream, SendStream>;

#[derive(Clone)]
pub struct Link {
    ep: Endpoint,
}

impl Link {
    pub async fn new(key: SecretKey) -> Result<Self> {
        let mut builder = Endpoint::builder(presets::N0).secret_key(key);
        // For testing from home: behave as if on another network, reaching the Mac only through
        // the relay.
        if std::env::var_os("MINILINK_LINK_RELAY_ONLY").is_some() {
            builder = builder.clear_ip_transports();
        }
        Ok(Link { ep: builder.bind().await? })
    }

    /// This device's id, which the Mac keeps on its paired list.
    pub fn id(&self) -> EndpointId {
        self.ep.id()
    }

    pub async fn connect(&self, agent: EndpointId) -> Result<Connection> {
        tokio::time::timeout(Duration::from_secs(25), self.ep.connect(agent, ALPN))
            .await
            .map_err(|_| anyhow!("Timed out reaching the Mac over the internet. Is it on and online?"))?
            .context("Couldn't reach the Mac over the internet")
    }

    /// Pairs this device using an invite created on the Mac.
    pub async fn pair(&self, invite: &Invite, name: &str) -> Result<()> {
        let conn = self.connect(invite.agent).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_msg(&mut send, &Request::Pair { code: invite.code.clone(), name: name.to_string() }).await?;
        let reply: Reply = read_msg(&mut recv).await?;
        conn.close(0u8.into(), b"paired");
        if !reply.ok {
            bail!(reply.error.unwrap_or_else(|| "The Mac refused the invite".into()));
        }
        Ok(())
    }

    pub async fn close(&self) {
        self.ep.close().await;
    }
}

/// Opens a stream to a TCP port on the Mac (22 for SSH, 5900 for Screen Sharing).
pub async fn open_tcp(conn: &Connection, port: u16) -> Result<LinkStream> {
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(&mut send, &Request::Tcp { port }).await?;
    let reply: Reply = tokio::time::timeout(Duration::from_secs(15), read_msg(&mut recv))
        .await
        .map_err(|_| anyhow!("The Mac didn't answer"))??;
    if !reply.ok {
        bail!(reply.error.unwrap_or_else(|| "The Mac refused the connection".into()));
    }
    Ok(tokio::io::join(recv, send))
}

/// Whether the link currently goes through a relay (rather than directly), and its round-trip time.
pub fn describe(conn: &Connection) -> (bool, Duration) {
    match conn.paths().iter().find(|p| p.is_selected()) {
        Some(p) => (p.is_relay(), p.rtt()),
        None => (true, Duration::ZERO),
    }
}
