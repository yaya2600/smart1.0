//! Route `CommandKerberos` to the plugin on production Windows builds.

use super::DispatchResult;

/// Production Windows builds use the plugin; unit tests use the in-tree
/// implementation so the test binary does not depend on a prebuilt DLL.
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
pub(super) fn handle_kerberos(payload: &[u8]) -> DispatchResult {
    crate::plugin::handle_kerberos(payload)
}

/// Non-Windows builds and unit tests keep the in-tree Kerberos implementation.
#[cfg(any(not(windows), test))]
pub(super) fn handle_kerberos(payload: &[u8]) -> DispatchResult {
    super::kerberos::handle_kerberos(payload)
}
