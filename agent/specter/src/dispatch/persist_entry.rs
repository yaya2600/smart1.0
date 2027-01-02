//! Route `CommandPersist` to the persist plugin on production Windows builds.

use super::DispatchResult;

/// Production Windows builds use the persist plugin.
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
pub(super) fn handle_persist(payload: &[u8]) -> DispatchResult {
    crate::plugin::handle_persist(payload)
}

/// Unit tests and non-Windows builds keep the in-tree implementation.
#[cfg(not(all(windows, target_arch = "x86_64", not(test))))]
pub(super) fn handle_persist(payload: &[u8]) -> DispatchResult {
    super::persist::handle_persist(payload)
}
