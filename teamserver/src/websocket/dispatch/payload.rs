//! Operator WebSocket handler for `BuildPayloadRequest`.
//!
//! The build itself runs in a background task so the operator WebSocket loop
//! is not blocked while the compiler runs.

use red_cell_common::operator::{BuildPayloadRequestInfo, Message};
use crate::payload_builder::ecdh::ecdh_pub_key_for_archon_build;
use crate::websocket::events::{build_payload_message_event, build_payload_response_event, format_diagnostic};
use crate::{Database, EventBus, ListenerManager, PayloadBuildError, PayloadBuilderService, authorize_listener_access};

pub(super) async fn handle_build_payload_request(
    listeners: &ListenerManager,
    payload_builder: &PayloadBuilderService,
    events: &EventBus,
    database: &Database,
    session: &crate::OperatorSession,
    message: Message<BuildPayloadRequestInfo>,
) {
    let actor = session.username.clone();
    let events = events.clone();
    let listeners = listeners.clone();
    let payload_builder = payload_builder.clone();
    let database = database.clone();
    let listener_name = message.info.listener.clone();

    if let Err(error) = authorize_listener_access(&database, &actor, &listener_name).await {
        events.broadcast(build_payload_message_event(&actor, "Error", &error.to_string()));
        return;
    }

    tokio::spawn(async move {
        let summary = match listeners.summary(&listener_name).await {
            Ok(summary) => summary,
            Err(error) => {
                events.broadcast(build_payload_message_event(&actor, "Error", &error.to_string()));
                return;
            }
        };

        // For Archon builds targeting non-legacy listeners, load the ECDH public
        // key so the compiler can embed it in the binary.  A DB error here is
        // fatal: we must not silently fall back to plaintext key exchange.
        let ecdh_pub_key = match ecdh_pub_key_for_archon_build(
            &message.info.agent_type,
            &summary.config,
            &listener_name,
            &database,
        )
        .await
        {
            Ok(key) => key,
            Err(msg) => {
                events.broadcast(build_payload_message_event(&actor, "Error", &msg));
                return;
            }
        };

        match payload_builder
            .build_payload(&summary.config, &message.info, ecdh_pub_key, |entry| {
                events.broadcast(build_payload_message_event(&actor, &entry.level, &entry.message));
            })
            .await
        {
            Ok(artifact) => {
                events.broadcast(build_payload_response_event(
                    &actor,
                    &artifact.file_name,
                    &artifact.format,
                    artifact.bytes.as_slice(),
                    artifact.export_name.clone(),
                ));
            }
            Err(error) => {
                events.broadcast(build_payload_message_event(&actor, "Error", &error.to_string()));

                if let PayloadBuildError::CommandFailed {
                    ref diagnostics,
                    ref stderr_tail,
                    ..
                } = error
                {
                    for diag in diagnostics {
                        events.broadcast(build_payload_message_event(
                            &actor,
                            match diag.severity.as_str() {
                                "error" | "fatal error" => "Error",
                                "warning" => "Warning",
                                _ => "Info",
                            },
                            &format_diagnostic(diag),
                        ));
                    }
                    // Always surface the raw stderr tail so operators see
                    // fatal errors (missing headers, linker failures) that
                    // do not match the structured diagnostic pattern.
                    if !stderr_tail.is_empty() {
                        events.broadcast(build_payload_message_event(
                            &actor,
                            "Error",
                            "compiler stderr (first lines):",
                        ));
                        for line in stderr_tail {
                            events.broadcast(build_payload_message_event(&actor, "Error", line));
                        }
                    }
                }
            }
        }
    });
}
