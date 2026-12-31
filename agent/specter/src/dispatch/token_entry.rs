//! Route `CommandToken` to the plugin on production Windows builds.

use super::DispatchResult;

/// Production Windows builds use the token plugin.
#[cfg(all(windows, target_arch = "x86_64", not(test)))]
pub(super) fn handle_token(
    payload: &[u8],
    _vault: &mut crate::token::TokenVault,
) -> DispatchResult {
    crate::plugin::handle_token(payload)
}

/// Non-Windows builds and unit tests keep the in-tree token implementation.
#[cfg(any(not(windows), test))]
pub(super) fn handle_token(payload: &[u8], vault: &mut crate::token::TokenVault) -> DispatchResult {
    super::token::handle_token(payload, vault)
}
