//! MiniLink's private link: lets MiniLink reach the Mac from anywhere, the way Tailscale does, without
//! opening any ports. It's built on iroh: every device has a key pair, and connections are
//! end-to-end encrypted QUIC that punch through both routers when they can and go through a relay
//! when they can't (n0's public relays by default).
//!
//! The Mac runs the agent (`minilink-link agent`). It only talks to devices on its paired list, and
//! only forwards to the Mac's own SSH and Screen Sharing ports, so everything still needs the Mac
//! login on top. A new device joins the list with a one-time invite created on the Mac.

pub mod agent;
pub mod client;
pub mod proto;
pub mod store;

pub use iroh::endpoint::Connection;
pub use iroh::{EndpointId, SecretKey};
