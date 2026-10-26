//! `minilink-link`: the agent that runs on the Mac, the commands MiniLink uses over SSH to manage
//! it, and a small client for testing (or for a Mac that doesn't have MiniLink).

use anyhow::{bail, Context, Result};
use minilink_link::client::{open_tcp, Link};
use minilink_link::proto::Invite;
use minilink_link::store::Store;
use minilink_link::{agent, EndpointId};
use std::path::PathBuf;
use tokio::net::TcpListener;

const USAGE: &str = "\
usage:
  minilink-link agent                      run the agent (the Mac side)
  minilink-link id                         print the Mac's link id
  minilink-link invite [--name N] [--hours H]   create a one-time invite
  minilink-link allow <device id> [--name N]    pair a device directly
  minilink-link revoke <device id>         unpair a device
  minilink-link devices                    list paired devices (JSON)
  minilink-link connect <invite or Mac id> [--ssh-port 2222] [--vnc-port 15900]
                                           forward the Mac's SSH and Screen Sharing to this machine
options: --dir <folder> for the agent's state (default ~/Library/Application Support/MiniLink/link)";

struct Args {
    rest: Vec<String>,
}

impl Args {
    /// Removes `--flag value` and returns the value.
    fn opt(&mut self, flag: &str) -> Option<String> {
        let i = self.rest.iter().position(|a| a == flag)?;
        self.rest.remove(i);
        (i < self.rest.len()).then(|| self.rest.remove(i))
    }
    fn positional(&mut self) -> Option<String> {
        (!self.rest.is_empty()).then(|| self.rest.remove(0))
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default()
}

fn default_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/MiniLink/link")
    } else {
        home().join(".minilink-link")
    }
}

#[tokio::main]
async fn main() {
    // RUST_LOG=iroh=debug (for example) shows what the link is doing, for troubleshooting.
    if std::env::var_os("RUST_LOG").is_some() {
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    }
    if let Err(e) = run().await {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let mut args = Args { rest: std::env::args().skip(1).collect() };
    let dir = args.opt("--dir").map(PathBuf::from).unwrap_or_else(default_dir);
    let Some(cmd) = args.positional() else {
        println!("{USAGE}");
        return Ok(());
    };
    match cmd.as_str() {
        "agent" => agent::run(Store::open(&dir)?).await,
        "id" => {
            println!("{}", Store::open(&dir)?.secret_key()?.public());
            Ok(())
        }
        "invite" => {
            let store = Store::open(&dir)?;
            let name = args.opt("--name").unwrap_or_else(|| "New device".into());
            let hours = args.opt("--hours").map(|h| h.parse()).transpose().context("--hours")?.unwrap_or(24);
            let code = store.create_invite(&name, hours)?;
            println!("{}", Invite { agent: store.secret_key()?.public(), code });
            Ok(())
        }
        "allow" => {
            let id: EndpointId = args.positional().context("which device id?")?.parse().context("not a device id")?;
            let name = args.opt("--name").unwrap_or_else(|| "Device".into());
            Store::open(&dir)?.allow(&id, &name)
        }
        "revoke" => {
            let id: EndpointId = args.positional().context("which device id?")?.parse().context("not a device id")?;
            if !Store::open(&dir)?.revoke(&id)? {
                bail!("that device wasn't paired");
            }
            Ok(())
        }
        "devices" => {
            println!("{}", serde_json::to_string_pretty(&Store::open(&dir)?.devices())?);
            Ok(())
        }
        "connect" => connect(args).await,
        _ => {
            println!("{USAGE}");
            bail!("unknown command {cmd}")
        }
    }
}

/// The client: pairs with an invite if given one, then forwards local ports to the Mac.
async fn connect(mut args: Args) -> Result<()> {
    let ssh_port: u16 = args.opt("--ssh-port").map(|p| p.parse()).transpose()?.unwrap_or(2222);
    let vnc_port: u16 = args.opt("--vnc-port").map(|p| p.parse()).transpose()?.unwrap_or(15900);
    let target = args.positional().context("give an invite or the Mac's id")?;
    let key = Store::open(home().join(".minilink-link/client"))?.secret_key()?;
    let link = Link::new(key).await?;
    let agent: EndpointId = match target.parse::<Invite>() {
        Ok(invite) => {
            let name = args.opt("--name").unwrap_or_else(|| "minilink-link".into());
            link.pair(&invite, &name).await?;
            println!("Paired. Next time run: minilink-link connect {}", invite.agent);
            invite.agent
        }
        Err(_) => target.parse().context("that's neither an invite nor a Mac id")?,
    };
    let conn = link.connect(agent).await?;
    let (relayed, rtt) = minilink_link::client::describe(&conn);
    println!("Connected to the Mac ({}, {} ms).", if relayed { "through a relay" } else { "direct" }, rtt.as_millis());
    println!("  SSH:            ssh -p {ssh_port} <you>@127.0.0.1");
    println!("  Screen Sharing: open vnc://127.0.0.1:{vnc_port}");
    let conn = std::sync::Arc::new(tokio::sync::Mutex::new(conn));
    let forward = |local: u16, remote: u16| {
        let link = link.clone();
        let conn = conn.clone();
        async move {
            let listener = TcpListener::bind(("127.0.0.1", local)).await.with_context(|| format!("port {local} is taken"))?;
            loop {
                let (mut tcp, _) = listener.accept().await?;
                tcp.set_nodelay(true)?;
                let link = link.clone();
                let conn = conn.clone();
                tokio::spawn(async move {
                    // Reconnect if the link dropped since the last connection.
                    let c = {
                        let mut guard = conn.lock().await;
                        if guard.close_reason().is_some() {
                            match link.connect(agent).await {
                                Ok(c) => *guard = c,
                                Err(e) => {
                                    eprintln!("couldn't reconnect: {e:#}");
                                    return;
                                }
                            }
                        }
                        guard.clone()
                    };
                    match open_tcp(&c, remote).await {
                        Ok(mut s) => {
                            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut s).await;
                        }
                        Err(e) => eprintln!("port {remote}: {e:#}"),
                    }
                });
            }
            #[allow(unreachable_code)]
            anyhow::Ok(())
        }
    };
    tokio::try_join!(forward(ssh_port, 22), forward(vnc_port, 5900))?;
    Ok(())
}
