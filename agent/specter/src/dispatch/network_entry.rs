//! Route `CommandNet` to the plugin on production Windows builds.

use super::DispatchResult;

/// Production Windows builds use the network enumeration plugin.
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
pub(super) fn handle_net(payload: &[u8]) -> DispatchResult {
    crate::plugin::handle_net(payload)
}

/// Non-Windows builds and unit tests keep the in-tree implementation.
#[cfg(any(not(windows), test))]
pub(super) fn handle_net(payload: &[u8]) -> DispatchResult {
    super::network::handle_net(payload)
}
