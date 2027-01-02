//! Tests for `CommandNet` information-collection subcommands 10–13.

use super::super::recon::{
    RECON_INSTALLED_SOFTWARE, RECON_PROXY_FILTERS, RECON_SECURITY_PRODUCTS, RECON_SYSTEM_INFO,
    STREAM_INIT, STREAM_PUMP, STREAM_STOP,
};
use super::common::{assert_agent_response, call_and_recv, encode_string, encode_u32};

#[tokio::test]
async fn recon_subcommand_10_reports_security_products() {
    let mut payload = encode_u32(RECON_SECURITY_PRODUCTS);
    payload
        .extend_from_slice(&encode_string("antivirus\tconfirmed\tSecurityCenter2\tDefender\t\n"));
    let (result, event) = call_and_recv(&payload).await;
    assert!(result.expect("recon callback").is_none());
    let event = event.expect("agent response event");
    let output = assert_agent_response(
        &event,
        "ReconSecurityProducts",
        &format!(
            "ReconSecurityProducts ({} bytes)",
            "antivirus\tconfirmed\tSecurityCenter2\tDefender\t\n".len()
        ),
    );
    assert!(output.contains("confirmed\tSecurityCenter2"));
}

#[tokio::test]
async fn recon_subcommand_11_reports_proxy_filters() {
    let report = "proxy\tnot_detected\tregistry\tWinINET ProxyServer\t\n";
    let mut payload = encode_u32(RECON_PROXY_FILTERS);
    payload.extend_from_slice(&encode_string(report));
    let (result, event) = call_and_recv(&payload).await;
    assert!(result.expect("recon callback").is_none());
    let event = event.expect("agent response event");
    let output = assert_agent_response(
        &event,
        "ReconProxyFilters",
        &format!("ReconProxyFilters ({} bytes)", report.len()),
    );
    assert!(output.contains("not_detected\tregistry"));
}

#[tokio::test]
async fn recon_subcommands_12_and_13_are_routed() {
    for (subcmd, kind) in [
        (RECON_SYSTEM_INFO, "ReconSystemInfo"),
        (RECON_INSTALLED_SOFTWARE, "ReconInstalledSoftware"),
    ] {
        let mut payload = encode_u32(subcmd);
        payload.extend_from_slice(&encode_string("line\n"));
        let (result, event) = call_and_recv(&payload).await;
        assert!(result.expect("recon callback").is_none());
        let event = event.expect("agent response event");
        let output = assert_agent_response(&event, kind, &format!("{kind} (5 bytes)"));
        assert_eq!(output, "line\n");
    }
}

#[tokio::test]
async fn recon_subcommand_missing_report_is_invalid_payload() {
    let payload = encode_u32(RECON_SECURITY_PRODUCTS);
    let (result, _) = call_and_recv(&payload).await;
    assert!(result.is_err(), "missing report bytes must be rejected");
}

#[tokio::test]
async fn screen_capture_pilot_subcommands_are_parsed() {
    let mut init = encode_u32(STREAM_INIT);
    init.extend_from_slice(&encode_u32(1920));
    init.extend_from_slice(&encode_u32(1080));
    let (result, event) = call_and_recv(&init).await;
    assert!(result.expect("stream init callback").is_none());
    let event = event.expect("agent response event");
    assert_agent_response(&event, "ScreenCaptureInit", "ScreenCaptureInit (1920x1080)");

    let mut pump = encode_u32(STREAM_PUMP);
    pump.extend_from_slice(&encode_u32(1));
    pump.extend_from_slice(&encode_u32(4));
    pump.extend_from_slice(&[1, 2, 3, 4]);
    let (result, event) = call_and_recv(&pump).await;
    assert!(result.expect("stream pump callback").is_none());
    let event = event.expect("agent response event");
    assert_agent_response(&event, "ScreenCapturePump", "ScreenCapturePump (1 frames)");

    let stop = encode_u32(STREAM_STOP);
    let (result, event) = call_and_recv(&stop).await;
    assert!(result.expect("stream stop callback").is_none());
    let event = event.expect("agent response event");
    assert_agent_response(&event, "ScreenCaptureStop", "ScreenCaptureStop");
}
