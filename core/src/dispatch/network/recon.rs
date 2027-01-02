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

/// U4 screen capture pilot control subcommands on `CommandNet`.
pub(super) const STREAM_INIT: u32 = 20;
pub(super) const STREAM_PUMP: u32 = 21;
pub(super) const STREAM_STOP: u32 = 22;

fn label(subcommand: u32) -> &'static str {
    match subcommand {
        RECON_SECURITY_PRODUCTS => "ReconSecurityProducts",
        RECON_PROXY_FILTERS => "ReconProxyFilters",
        RECON_SYSTEM_INFO => "ReconSystemInfo",
        RECON_INSTALLED_SOFTWARE => "ReconInstalledSoftware",
        STREAM_INIT => "ScreenCaptureInit",
        STREAM_PUMP => "ScreenCapturePump",
        STREAM_STOP => "ScreenCaptureStop",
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
    if matches!(subcommand, STREAM_INIT | STREAM_PUMP | STREAM_STOP) {
        let message = match subcommand {
            STREAM_INIT => {
                let width = parser.read_u32("screen capture width")?;
                let height = parser.read_u32("screen capture height")?;
                format!("ScreenCaptureInit ({width}x{height})")
            }
            STREAM_PUMP => {
                let frame_count = parser.read_u32("screen capture frame count")?;
                let _frames = parser.read_bytes("screen capture frames")?;
                format!("ScreenCapturePump ({frame_count} frames)")
            }
            _ => "ScreenCaptureStop".to_owned(),
        };
        events.broadcast(agent_response_event(
            agent_id,
            u32::from(DemonCommand::CommandNet),
            request_id,
            label(subcommand),
            &message,
            None,
        )?);
        return Ok(None);
    }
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
