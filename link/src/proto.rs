//! What the two ends say to each other. Each request is a QUIC stream that starts with one JSON
//! line from the device and one JSON reply line from the Mac; a `tcp` stream then carries raw bytes.

use anyhow::{anyhow, bail, Result};
use iroh::EndpointId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ALPN: &[u8] = b"minilink/link/1";

/// The Mac ports a paired device may reach: SSH (which carries everything else MiniLink does) and
/// Screen Sharing (for Apple's Screen Sharing app on another Mac).
pub const ALLOWED_PORTS: [u16; 2] = [22, 5900];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request {
    /// Connect this stream to a TCP port on the Mac's 127.0.0.1.
    Tcp { port: u16 },
    /// Join the paired list with a one-time invite code.
    Pair { code: String, name: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    pub fn ok() -> Self {
        Reply { ok: true, error: None }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Reply { ok: false, error: Some(message.into()) }
    }
}

pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    Ok(())
}

/// Reads one JSON line. It reads a byte at a time so nothing after the newline is consumed: on a
/// `tcp` stream the raw connection follows straight after.
pub async fn read_msg<R: AsyncRead + Unpin, T: DeserializeOwned>(r: &mut R) -> Result<T> {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        if r.read(&mut b).await? == 0 {
            bail!("the other side closed the stream");
        }
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        if line.len() > 4096 {
            bail!("message too long");
        }
    }
    Ok(serde_json::from_slice(&line)?)
}

/// Letters for invite codes: no I, L, O or U, so a code survives being read out or retyped.
const CODE_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
/// 20 characters of 5 bits each: 100 bits, far beyond guessing.
pub const CODE_LEN: usize = 20;

pub fn new_code() -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    (0..CODE_LEN).map(|_| CODE_ALPHABET[rng.random_range(0..32)] as char).collect()
}

/// An invite as the user copies it: `minilink-<the Mac's id>-<one-time code>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Invite {
    pub agent: EndpointId,
    pub code: String,
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "minilink-{}-{}", self.agent, self.code)
    }
}

impl FromStr for Invite {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let bad = || anyhow!("That doesn't look like a MiniLink invite (it starts with \"minilink-\").");
        let rest = s.trim().strip_prefix("minilink-").ok_or_else(bad)?;
        let (agent, code) = rest.split_once('-').ok_or_else(bad)?;
        let code = code.trim().to_ascii_lowercase();
        if code.len() != CODE_LEN || !code.bytes().all(|b| CODE_ALPHABET.contains(&b)) {
            return Err(bad());
        }
        Ok(Invite { agent: agent.parse().map_err(|_| bad())?, code })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_round_trip_and_leave_the_rest() {
        let mut buf = Vec::new();
        write_msg(&mut buf, &Request::Tcp { port: 22 }).await.unwrap();
        buf.extend_from_slice(b"SSH-2.0-raw bytes");
        let mut r = &buf[..];
        let req: Request = read_msg(&mut r).await.unwrap();
        assert_eq!(req, Request::Tcp { port: 22 });
        assert_eq!(r, b"SSH-2.0-raw bytes");
        assert_eq!(String::from_utf8(buf[..buf.iter().position(|&b| b == b'\n').unwrap()].to_vec()).unwrap(), r#"{"op":"tcp","port":22}"#);
    }

    #[test]
    fn invites_round_trip() {
        let agent = iroh::SecretKey::generate().public();
        let invite = Invite { agent, code: new_code() };
        let text = invite.to_string();
        assert!(text.starts_with("minilink-"));
        assert_eq!(text.parse::<Invite>().unwrap(), invite);
        let retyped = format!("  minilink-{agent}-{}\n", invite.code.to_uppercase());
        assert_eq!(retyped.parse::<Invite>().unwrap(), invite);
        assert!("minilink-nothex-abc".parse::<Invite>().is_err());
        assert!(format!("minilink-{agent}-short").parse::<Invite>().is_err());
    }
}
