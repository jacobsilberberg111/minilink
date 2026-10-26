//! MiniLink patch: interface lookups for iOS.
//!
//! The BSD code reads the routing socket, but `libc` doesn't define its constants for iOS, so it
//! doesn't build there. Interfaces still come from `netdev`, and so does the default route; the
//! home router (only used for port mapping) is reported as unknown.

use super::{DefaultRouteDetails, HomeRouter};

pub(super) use super::netdev_impl::get_state;

pub(super) async fn default_route() -> Option<DefaultRouteDetails> {
    let iface = netdev::get_default_interface().ok()?;
    Some(DefaultRouteDetails {
        interface_name: iface.name,
    })
}

pub(super) fn home_router() -> Option<HomeRouter> {
    None
}
