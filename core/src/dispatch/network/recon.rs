//! Core callback handling for `CommandNet` information-collection subcommands 10–13.

use red_cell_common::demon::DemonCommand;

use crate::EventBus;

use super::super::{CallbackParser, CommandDispatchError, agent_response_event};

/// Security products (SecurityCenter2 + service hints).
pub(super) const RECON_SECURITY_PRODUCTS: u32 = 10;
/// Proxy and capture/filter hints.
pub(super) const RECON_PROXY_FILTERS: u32 = 11;
/// Passive OS/host/user/uptime information.
pub(super) const RECON_SYSTEM_INFO: u32 = 12;
/// Installed-software inventory from Uninstall registry keys.
pub(super) const RECON_INSTALLED_SOFTWARE: u32 = 13;

fn label(subcommand: u32) -> &'static str {
    match subcommand {
        RECON_SECURITY_PRODUCTS => "ReconSecurityProducts",
        RECON_PROXY_FILTERS => "ReconProxyFilters",
        RECON_SYSTEM_INFO => "ReconSystemInfo",
        RECON_INSTALLED_SOFTWARE => "ReconInstalledSoftware",
        _ => "Recon",
    }
}

pub(super) fn handle_recon_callback(
    events: &EventBus,
    agent_id: u32,
    request_id: u32,
    subcommand: u32,
    parser: &mut CallbackParser<'_>,
) -> Result<Option<Vec<u8>>, CommandDispatchError> {
    let report = parser.read_string("recon report")?;
    let message = format!("{} ({} bytes)", label(subcommand), report.len());
    events.broadcast(agent_response_event(
        agent_id,
        u32::from(DemonCommand::CommandNet),
        request_id,
        label(subcommand),
        &message,
        Some(report),
    )?);
    Ok(None)
}
