//! Unit tests for the assembly dispatch handlers (BOF and PS import).

use super::common::test_db_registry;
use super::common::*;

use super::super::CommandDispatchError;
use super::super::assembly::{
    BOF_CALLBACK_ERROR, BOF_CALLBACK_OUTPUT, BOF_COULD_NOT_RUN, BOF_EXCEPTION, BOF_RAN_OK,
    BOF_SYMBOL_NOT_FOUND, handle_inline_execute_callback, handle_ps_import_callback,
};
use crate::EventBus;
use red_cell_common::app_event::AppEvent;
use red_cell_common::demon::DemonCommand;

const AGENT_ID: u32 = 0xCAFE_BABE;
const REQUEST_ID: u32 = 42;

// --- handle_inline_execute_callback ---

#[tokio::test]
async fn inline_execute_empty_payload_returns_error() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    let result =
        handle_inline_execute_callback(&registry, &database, &events, AGENT_ID, REQUEST_ID, &[])
            .await;

    match result {
        Err(CommandDispatchError::InvalidCallbackPayload { command_id, .. }) => {
            assert_eq!(command_id, u32::from(DemonCommand::CommandInlineExecute));
        }
        other => panic!("expected InvalidCallbackPayload, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_unknown_callback_type_returns_ok_none() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    let mut payload = Vec::new();
    add_u32(&mut payload, 0xDEAD);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(matches!(result, Ok(None)));
}

#[tokio::test]
async fn inline_execute_truncated_after_callback_type_returns_error() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    // BOF_CALLBACK_OUTPUT requires a subsequent read_string; give only the type.
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_CALLBACK_OUTPUT);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;

    match result {
        Err(CommandDispatchError::InvalidCallbackPayload { command_id, .. }) => {
            assert_eq!(command_id, u32::from(DemonCommand::CommandInlineExecute));
        }
        other => panic!("expected InvalidCallbackPayload, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_callback_error_broadcasts_error_event() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    registry
        .insert(sample_agent_info(AGENT_ID, test_key(0x23), test_iv(0x33)))
        .await
        .expect("insert");
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_CALLBACK_ERROR);
    add_bytes(&mut payload, b"something went wrong in BOF");

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(
                extra.get("Type"),
                Some(&serde_json::Value::String("Error".to_owned())),
                "BOF_CALLBACK_ERROR should produce Type=Error"
            );
            assert_eq!(
                extra.get("Message"),
                Some(&serde_json::Value::String(
                    "Received BOF Error Output [27 bytes]:".to_owned()
                )),
                "BOF_CALLBACK_ERROR should report byte count in Message"
            );
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_callback_error_truncated_returns_error() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    // BOF_CALLBACK_ERROR requires a subsequent read_string; give only the type.
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_CALLBACK_ERROR);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;

    match result {
        Err(CommandDispatchError::InvalidCallbackPayload { command_id, .. }) => {
            assert_eq!(command_id, u32::from(DemonCommand::CommandInlineExecute));
        }
        other => panic!("expected InvalidCallbackPayload, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_ran_ok_broadcasts_event() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    registry
        .insert(sample_agent_info(AGENT_ID, test_key(0x23), test_iv(0x33)))
        .await
        .expect("insert");
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_RAN_OK);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(
                extra.get("Type"),
                Some(&serde_json::Value::String("Good".to_owned())),
                "BOF_RAN_OK should produce Type=Good"
            );
            assert_eq!(
                extra.get("Message"),
                Some(&serde_json::Value::String("BOF execution completed".to_owned())),
                "BOF_RAN_OK should produce Message='BOF execution completed'"
            );
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_exception_broadcasts_hex_codes() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    registry
        .insert(sample_agent_info(AGENT_ID, test_key(0x23), test_iv(0x33)))
        .await
        .expect("insert");
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_EXCEPTION);
    add_u32(&mut payload, 0xC000_0005); // exception code
    add_u64(&mut payload, 0x00007FFA_DEADBEEF); // exception address

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(
                extra.get("Type"),
                Some(&serde_json::Value::String("Error".to_owned())),
                "BOF_EXCEPTION should produce Type=Error"
            );
            let message = extra.get("Message").expect("unwrap").as_str().expect("unwrap");
            assert!(
                message.contains("C0000005"),
                "expected exception code 0xC0000005 in message, got {message:?}"
            );
            assert!(
                message.contains("00007FFADEADBEEF"),
                "expected exception address in message, got {message:?}"
            );
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_exception_truncated_returns_error() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    // BOF_EXCEPTION needs u32 + u64; give only the type + exception code (no address).
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_EXCEPTION);
    add_u32(&mut payload, 0xC000_0005);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;

    match result {
        Err(CommandDispatchError::InvalidCallbackPayload { command_id, .. }) => {
            assert_eq!(command_id, u32::from(DemonCommand::CommandInlineExecute));
        }
        other => panic!("expected InvalidCallbackPayload, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_symbol_not_found_broadcasts_symbol_name() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    registry
        .insert(sample_agent_info(AGENT_ID, test_key(0x23), test_iv(0x33)))
        .await
        .expect("insert");
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_SYMBOL_NOT_FOUND);
    add_bytes(&mut payload, b"kernel32.dll!SomeExport");

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(
                extra.get("Type"),
                Some(&serde_json::Value::String("Error".to_owned())),
                "BOF_SYMBOL_NOT_FOUND should produce Type=Error"
            );
            let message = extra.get("Message").expect("unwrap").as_str().expect("unwrap");
            assert!(
                message.contains("kernel32.dll!SomeExport"),
                "expected symbol name in message, got {message:?}"
            );
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_symbol_not_found_truncated_returns_error() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    // BOF_SYMBOL_NOT_FOUND needs a string; give only the type.
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_SYMBOL_NOT_FOUND);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;

    match result {
        Err(CommandDispatchError::InvalidCallbackPayload { command_id, .. }) => {
            assert_eq!(command_id, u32::from(DemonCommand::CommandInlineExecute));
        }
        other => panic!("expected InvalidCallbackPayload, got {other:?}"),
    }
}

#[tokio::test]
async fn inline_execute_bof_could_not_run_broadcasts_error() {
    let events = EventBus::new(8);
    let (database, registry) = test_db_registry().await;
    registry
        .insert(sample_agent_info(AGENT_ID, test_key(0x23), test_iv(0x33)))
        .await
        .expect("insert");
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_u32(&mut payload, BOF_COULD_NOT_RUN);

    let result = handle_inline_execute_callback(
        &registry, &database, &events, AGENT_ID, REQUEST_ID, &payload,
    )
    .await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(
                extra.get("Type"),
                Some(&serde_json::Value::String("Error".to_owned())),
                "BOF_COULD_NOT_RUN should produce Type=Error"
            );
            let message = extra.get("Message").expect("unwrap").as_str().expect("unwrap");
            assert!(message.contains("Failed"), "expected 'Failed' in message, got {message:?}");
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}

// --- handle_ps_import_callback ---

#[tokio::test]
async fn ps_import_empty_payload_returns_error() {
    let events = EventBus::new(8);
    let result = handle_ps_import_callback(&events, AGENT_ID, REQUEST_ID, &[]).await;

    match result {
        Err(CommandDispatchError::InvalidCallbackPayload { command_id, .. }) => {
            assert_eq!(command_id, u32::from(DemonCommand::CommandPsImport));
        }
        other => panic!("expected InvalidCallbackPayload, got {other:?}"),
    }
}

#[tokio::test]
async fn ps_import_with_output_broadcasts_message() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_bytes(&mut payload, b"Script loaded: Invoke-Mimikatz.ps1");

    let result = handle_ps_import_callback(&events, AGENT_ID, REQUEST_ID, &payload).await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(extra.get("Type"), Some(&serde_json::Value::String("Good".to_owned())));
            let message = extra.get("Message").expect("unwrap").as_str().expect("unwrap");
            assert!(
                message.contains("Invoke-Mimikatz.ps1"),
                "expected output text in message, got {message:?}"
            );
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn ps_import_empty_output_broadcasts_default_message() {
    let events = EventBus::new(8);
    let mut receiver = events.subscribe();
    let mut payload = Vec::new();
    add_bytes(&mut payload, b"");

    let result = handle_ps_import_callback(&events, AGENT_ID, REQUEST_ID, &payload).await;
    assert!(matches!(result, Ok(None)));

    let msg = receiver.recv().await.expect("should receive broadcast");
    match msg {
        AppEvent::AgentResponse(resp) => {
            let extra = &resp.info.extra;
            assert_eq!(extra.get("Type"), Some(&serde_json::Value::String("Good".to_owned())));
            let message = extra.get("Message").expect("unwrap").as_str().expect("unwrap");
            assert!(
                message.contains("PowerShell"),
                "expected default PowerShell message, got {message:?}"
            );
        }
        other => panic!("expected AgentResponse, got {other:?}"),
    }
}
