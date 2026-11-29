// Patched for noos: the published crate asks WMI for the default route. WMI refuses some
// accounts, such as a standard user logged on over SSH, and only after 5 seconds, and every
// endpoint bind waits for this lookup, so a node on such an account took 5 seconds to start.
// The default route is read from the IP Helper API through `netdev` instead, which answers
// every account at once. The published crate reported the route's `Name`, which WMI fills
// with the route's destination, `0.0.0.0`; this reports the interface the route goes out on,
// which is what `DefaultRouteDetails::interface_name` says it is.

use super::DefaultRouteDetails;
pub(super) use super::netdev_impl::{get_state, home_router};

// Async as the other platforms' are, which the callers await.
#[allow(clippy::unused_async)]
pub async fn default_route() -> Option<DefaultRouteDetails> {
    let interface = netdev::get_default_interface().ok()?;

    Some(DefaultRouteDetails {
        interface_name: interface.name,
    })
}
