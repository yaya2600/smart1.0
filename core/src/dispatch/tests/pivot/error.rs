//! Error-path and depth-limit tests.

use super::*;

#[tokio::test]
async fn pivot_connect_callback_failure_broadcasts_error_event()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let parent_id = 0x1234_5678;
    let parent_key = test_key(0xAA);
    let parent_iv = test_iv(0xBB);
    registry
        .insert_with_listener(sample_agent_info(parent_id, parent_key, parent_iv), "http-main")
        .await?;

    // ERROR_ACCESS_DENIED = 5
    let response = dispatcher
        .dispatch(
            parent_id,
            u32::from(DemonCommand::CommandPivot),
            99,
            &pivot_connect_failure_payload(5),
        )
        .await?;

    assert_eq!(response, None, "failure path should return no agent response bytes");

    // No new agent should have been registered.
    assert_eq!(registry.children_of(parent_id).await, Vec::<u32>::new());

    let event =
        receiver.recv().await.ok_or("expected an operator event after pivot connect failure")?;
    let AppEvent::AgentResponse(msg) = event else {
        return Err(format!("expected AgentResponse, got {event:?}").into());
    };
    assert_eq!(msg.info.demon_id, format!("{parent_id:08X}"), "event must be for the parent agent");
    let msg_text = msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg_text.contains("Failed to connect"), "message must mention failure: {:?}", msg_text);
    assert!(msg_text.contains("[5]"), "message must include numeric error code: {:?}", msg_text);
    let kind = msg.info.extra.get("Type").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(kind, "Error", "message type must be Error");
    let request_id_str = msg.info.extra.get("RequestID").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(request_id_str, "63", "request id must be 99 in hex");
    Ok(())
}

#[tokio::test]
async fn pivot_disconnect_callback_failure_broadcasts_error_event()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let parent_id = 0xABCD_1234_u32;
    let child_id = 0x5678_EF01_u32;
    let parent_key = test_key(0xCC);
    let parent_iv = test_iv(0xDD);
    registry
        .insert_with_listener(sample_agent_info(parent_id, parent_key, parent_iv), "smb-test")
        .await?;

    let response = dispatcher
        .dispatch(
            parent_id,
            u32::from(DemonCommand::CommandPivot),
            42,
            &pivot_disconnect_failure_payload(child_id),
        )
        .await?;

    assert_eq!(response, None, "failure path should return no agent response bytes");

    let event =
        receiver.recv().await.ok_or("expected an operator event after pivot disconnect failure")?;
    let AppEvent::AgentResponse(msg) = event else {
        return Err(format!("expected AgentResponse, got {event:?}").into());
    };
    assert_eq!(msg.info.demon_id, format!("{parent_id:08X}"), "event must be for the parent agent");
    let msg_text = msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        msg_text.contains("Failed to disconnect"),
        "message must mention disconnect failure: {:?}",
        msg_text
    );
    assert!(
        msg_text.contains(&format!("{child_id:08X}")),
        "message must include child agent id: {:?}",
        msg_text
    );
    let kind = msg.info.extra.get("Type").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(kind, "Error", "message type must be Error");
    Ok(())
}

#[tokio::test]
async fn pivot_connect_failure_unknown_error_code_omits_name()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let parent_id = 0x8182_8384;
    let parent_key = test_key(0x81);
    let parent_iv = test_iv(0x82);
    registry
        .insert_with_listener(sample_agent_info(parent_id, parent_key, parent_iv), "http-main")
        .await?;

    // Error code 9999 is not in win32_error_code_name — should produce "[9999]" without a name.
    let response = dispatcher
        .dispatch(
            parent_id,
            u32::from(DemonCommand::CommandPivot),
            33,
            &pivot_connect_failure_payload(9999),
        )
        .await?;

    assert_eq!(response, None);
    let event = receiver.recv().await.ok_or("expected error event for unknown error code")?;
    let AppEvent::AgentResponse(msg) = event else {
        return Err(format!("expected AgentResponse, got {event:?}").into());
    };
    let msg_text = msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg_text.contains("[9999]"), "message must include numeric error code: {msg_text:?}");
    // The message should NOT contain a named error — just the bracketed code.
    assert_eq!(
        msg_text, "[SMB] Failed to connect: [9999]",
        "unknown error code should produce message without error name"
    );
    Ok(())
}

#[tokio::test]
async fn pivot_list_truncated_payload_returns_error() {
    let events = EventBus::new(16);

    let mut payload = Vec::new();
    push_u32(&mut payload, 0x1111_2222);
    // No pipe name follows — parser should fail on read_utf16.

    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result = handle_pivot_list_callback(&events, AGENT_ID, REQUEST_ID, &mut parser).await;

    assert!(result.is_err(), "truncated payload must return an error");
}

#[tokio::test]
async fn dispatch_builtin_packages_at_max_depth_returns_ok_none()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::dispatch::DEFAULT_MAX_PIVOT_CHAIN_DEPTH;

    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let child_id: u32 = 0xDEAD_C0DE;
    let child_key = test_key(0xAA);
    let child_iv = test_iv(0xBB);
    registry.insert(sample_agent_info(child_id, child_key, child_iv)).await?;

    let context = BuiltinDispatchContext {
        registry: &registry,
        events: &events,
        database: &database,
        sockets: &sockets,
        downloads: &downloads,
        pivot_dispatch_depth: DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        max_pivot_chain_depth: DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        init_secret_config: crate::DemonInitSecretConfig::None,
    };

    let packages = vec![DemonCallbackPackage {
        command_id: u32::from(DemonCommand::CommandOutput),
        request_id: 0x01,
        payload: command_output_payload("should not reach handler"),
    }];

    let result = dispatch_builtin_packages(context, child_id, &packages).await;
    assert!(result.is_ok(), "dispatch at max depth must return Ok, not Err: {result:?}");
    assert_eq!(result.expect("must be Ok"), None, "dispatch at max depth must return Ok(None)");

    let event = rx.recv().await.expect("must receive an error event");
    let AppEvent::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };
    assert_eq!(msg.info.demon_id, format!("{child_id:08X}"), "event must name triggering agent");
    let error_text =
        msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or(&msg.info.output);
    assert!(
        error_text.contains("Pivot") || error_text.to_lowercase().contains("depth"),
        "error message must mention pivot depth: {:?}",
        msg.info
    );

    Ok(())
}

#[tokio::test]
async fn dispatch_builtin_packages_uses_configurable_depth_limit()
-> Result<(), Box<dyn std::error::Error>> {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let child_id: u32 = 0xCAFE_BABE;
    let child_key = test_key(0x55);
    let child_iv = test_iv(0x66);
    registry.insert(sample_agent_info(child_id, child_key, child_iv)).await?;

    let context = BuiltinDispatchContext {
        registry: &registry,
        events: &events,
        database: &database,
        sockets: &sockets,
        downloads: &downloads,
        pivot_dispatch_depth: 3,
        max_pivot_chain_depth: 3,
        init_secret_config: crate::DemonInitSecretConfig::None,
    };

    let packages = vec![DemonCallbackPackage {
        command_id: u32::from(DemonCommand::CommandOutput),
        request_id: 0x03,
        payload: command_output_payload("must not dispatch"),
    }];

    let result = dispatch_builtin_packages(context, child_id, &packages).await;
    assert_eq!(result.expect("must be Ok"), None, "at custom depth limit must return Ok(None)");

    let event = rx.recv().await.expect("must receive error event for custom limit");
    assert!(matches!(event, AppEvent::AgentResponse(_)), "must emit AgentResponse error event");

    Ok(())
}

#[tokio::test]
async fn pivot_disconnect_failure_broadcasts_error_and_leaves_child_alive()
-> Result<(), Box<dyn std::error::Error>> {
    let (_database, registry, events, _sockets, _downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let parent_id: u32 = 0xCCCC_0001;
    let child_id: u32 = 0xCCCC_0002;

    registry.insert(sample_agent_info(parent_id, test_key(0x60), test_iv(0x61))).await?;
    registry.insert(sample_agent_info(child_id, test_key(0x70), test_iv(0x71))).await?;
    registry.add_link(parent_id, child_id).await?;

    // success == 0 means failure
    let payload = disconnect_payload(0, child_id);
    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result =
        handle_pivot_disconnect_callback(&registry, &events, parent_id, REQUEST_ID, &mut parser)
            .await;
    assert!(result.is_ok(), "failure path must not error: {result:?}");
    assert!(matches!(result, Ok(None)), "handler should return Ok(None)");

    let resp_event = rx.recv().await.expect("should receive AgentResponse event");
    let AppEvent::AgentResponse(resp) = &resp_event else {
        panic!("expected AgentResponse, got {resp_event:?}");
    };
    let kind = resp.info.extra.get("Type").and_then(Value::as_str).unwrap_or("");
    assert_eq!(kind, "Error", "failure path must produce an Error response");
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(
        message.contains("Failed to disconnect"),
        "error message must mention failure, got: {message}"
    );
    assert!(
        message.contains(&format!("{child_id:08X}")),
        "error message must contain child agent ID, got: {message}"
    );

    let child = registry.get(child_id).await.expect("child must exist");
    assert!(child.active, "child must remain active when disconnect fails");

    let no_extra = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
    assert!(no_extra.is_err(), "no additional events should be broadcast on failure path");

    Ok(())
}

#[tokio::test]
async fn pivot_connect_failure_broadcasts_error_low_level() -> Result<(), Box<dyn std::error::Error>>
{
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let parent_id: u32 = 0xFF00_0001;
    registry.insert(sample_agent_info(parent_id, test_key(0xE0), test_iv(0xE1))).await?;

    // success == 0, error_code == 5 (ERROR_ACCESS_DENIED)
    let mut payload = Vec::new();
    push_u32(&mut payload, 0); // success = false
    push_u32(&mut payload, 5); // error code
    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result = handle_pivot_connect_callback(
        pivot_test_context(
            &database,
            &registry,
            &events,
            &sockets,
            &downloads,
            crate::DemonInitSecretConfig::None,
        ),
        parent_id,
        REQUEST_ID,
        &mut parser,
    )
    .await;
    assert!(result.is_ok(), "failure path must return Ok(None): {result:?}");

    let resp_event = rx.recv().await.expect("should receive AgentResponse event");
    let AppEvent::AgentResponse(resp) = &resp_event else {
        panic!("expected AgentResponse, got {resp_event:?}");
    };
    let kind = resp.info.extra.get("Type").and_then(Value::as_str).unwrap_or("");
    assert_eq!(kind, "Error", "failure path must produce an Error response");
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(
        message.contains("Failed to connect"),
        "error message must mention failure, got: {message}"
    );

    Ok(())
}

#[tokio::test]
async fn pivot_callback_unknown_subcommand_returns_invalid_callback_payload() {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;

    let payload = 0xFFFF_FFFFu32.to_le_bytes().to_vec();

    let context = BuiltinDispatchContext {
        registry: &registry,
        events: &events,
        database: &database,
        sockets: &sockets,
        downloads: &downloads,
        pivot_dispatch_depth: 0,
        max_pivot_chain_depth: crate::dispatch::DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        init_secret_config: crate::DemonInitSecretConfig::None,
    };

    let result = handle_pivot_callback(context, AGENT_ID, REQUEST_ID, &payload).await;
    assert!(
        matches!(result, Err(CommandDispatchError::InvalidCallbackPayload { .. })),
        "expected InvalidCallbackPayload for unknown subcommand, got {result:?}"
    );
}

#[tokio::test]
async fn pivot_callback_empty_payload_returns_invalid_callback_payload() {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;

    let context = BuiltinDispatchContext {
        registry: &registry,
        events: &events,
        database: &database,
        sockets: &sockets,
        downloads: &downloads,
        pivot_dispatch_depth: 0,
        max_pivot_chain_depth: crate::dispatch::DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        init_secret_config: crate::DemonInitSecretConfig::None,
    };

    let result = handle_pivot_callback(context, AGENT_ID, REQUEST_ID, &[]).await;
    assert!(
        matches!(result, Err(CommandDispatchError::InvalidCallbackPayload { .. })),
        "expected InvalidCallbackPayload for empty payload, got {result:?}"
    );
}

#[tokio::test]
async fn pivot_callback_unknown_subcommand_does_not_broadcast_event() {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let payload = 0xFFFF_FFFFu32.to_le_bytes().to_vec();

    let context = BuiltinDispatchContext {
        registry: &registry,
        events: &events,
        database: &database,
        sockets: &sockets,
        downloads: &downloads,
        pivot_dispatch_depth: 0,
        max_pivot_chain_depth: crate::dispatch::DEFAULT_MAX_PIVOT_CHAIN_DEPTH,
        init_secret_config: crate::DemonInitSecretConfig::None,
    };

    let _result = handle_pivot_callback(context, AGENT_ID, REQUEST_ID, &payload).await;

    let no_event = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
    assert!(no_event.is_err(), "no event should be broadcast for an unknown pivot subcommand");
}
