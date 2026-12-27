//! Single-hop pivot dispatch tests (happy path).

use super::*;

#[tokio::test]
async fn pivot_list_callback_demon_id_is_zero_padded_on_left()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let agent_id = 0xAAAA_BBBB;
    let key = test_key(0x11);
    let iv = test_iv(0x22);
    registry.insert(sample_agent_info(agent_id, key, iv)).await?;

    // demon_id = 0x1 is only 1 hex digit — must be padded to "00000001", not "10000000"
    let response = dispatcher
        .dispatch(
            agent_id,
            u32::from(DemonCommand::CommandPivot),
            100,
            &pivot_list_payload(&[(0x1, "\\\\.\\pipe\\test")]),
        )
        .await?;

    assert_eq!(response, None);
    let event = receiver
        .recv()
        .await
        .ok_or_else(|| "expected AgentResponse event after pivot list".to_owned())?;
    let AppEvent::AgentResponse(msg) = event else {
        return Err("expected AgentResponse".into());
    };
    let output = &msg.info.output;
    assert!(
        output.contains("00000001"),
        "demon id 0x1 must be right-aligned zero-padded to '00000001', got: {output}"
    );
    assert!(
        !output.contains("10000000"),
        "demon id 0x1 must NOT be left-aligned to '10000000', got: {output}"
    );
    Ok(())
}

#[tokio::test]
async fn pivot_list_callback_with_entries_broadcasts_formatted_table()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let agent_id = 0xAAAA_BBBB;
    let key = test_key(0x11);
    let iv = test_iv(0x22);
    registry.insert(sample_agent_info(agent_id, key, iv)).await?;

    let response = dispatcher
        .dispatch(
            agent_id,
            u32::from(DemonCommand::CommandPivot),
            99,
            &pivot_list_payload(&[
                (0x1234_5678, "\\\\.\\pipe\\foo"),
                (0xDEAD_BEEF, "\\\\.\\pipe\\bar"),
            ]),
        )
        .await?;

    assert_eq!(response, None);
    let event = receiver
        .recv()
        .await
        .ok_or_else(|| "expected AgentResponse event after pivot list".to_owned())?;
    let AppEvent::AgentResponse(msg) = event else {
        return Err("expected AgentResponse".into());
    };
    assert_eq!(msg.info.demon_id, format!("{agent_id:08X}"));
    assert_eq!(msg.info.extra.get("Type"), Some(&Value::String("Info".to_owned())));
    let message = msg.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(message.contains("Pivot List [2]"), "message: {message}");
    let output = &msg.info.output;
    assert!(output.contains("12345678"), "output: {output}");
    assert!(output.contains("pipe\\foo"), "output: {output}");
    assert!(output.contains("deadbeef"), "output: {output}");
    assert!(output.contains("pipe\\bar"), "output: {output}");
    Ok(())
}

#[tokio::test]
async fn pivot_list_callback_empty_broadcasts_no_pivots_message()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let agent_id = 0xCCCC_DDDD;
    let key = test_key(0x33);
    let iv = test_iv(0x44);
    registry.insert(sample_agent_info(agent_id, key, iv)).await?;

    let response = dispatcher
        .dispatch(agent_id, u32::from(DemonCommand::CommandPivot), 77, &pivot_list_payload(&[]))
        .await?;

    assert_eq!(response, None);
    let event = receiver
        .recv()
        .await
        .ok_or_else(|| "expected AgentResponse event after empty pivot list".to_owned())?;
    let AppEvent::AgentResponse(msg) = event else {
        return Err("expected AgentResponse".into());
    };
    assert_eq!(msg.info.extra.get("Type"), Some(&Value::String("Info".to_owned())));
    assert_eq!(
        msg.info.extra.get("Message"),
        Some(&Value::String("No pivots connected".to_owned()))
    );
    assert!(
        msg.info.output.is_empty(),
        "output should be empty for no pivots: {}",
        msg.info.output
    );
    Ok(())
}

#[tokio::test]
async fn pivot_disconnect_callback_success_marks_affected_and_broadcasts_info()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let parent_id = 0x9192_9394;
    let child_id = 0xA1A2_A3A4;
    let parent_key = test_key(0x91);
    let parent_iv = test_iv(0x92);
    let child_key = test_key(0xA1);
    let child_iv = test_iv(0xA2);

    // Register parent and child, then link them.
    registry
        .insert_with_listener(sample_agent_info(parent_id, parent_key, parent_iv), "smb-test")
        .await?;
    registry
        .insert_with_listener(sample_agent_info(child_id, child_key, child_iv), "smb-test")
        .await?;
    registry.add_link(parent_id, child_id).await?;
    assert_eq!(registry.parent_of(child_id).await, Some(parent_id));

    let response = dispatcher
        .dispatch(
            parent_id,
            u32::from(DemonCommand::CommandPivot),
            88,
            &pivot_disconnect_success_payload(child_id),
        )
        .await?;

    assert_eq!(response, None);

    // First event: AgentUpdate (mark) for the disconnected child.
    let event = receiver.recv().await.ok_or("expected AgentUpdate event for disconnected child")?;
    let AppEvent::AgentUpdate(mark_msg) = event else {
        return Err(format!("expected AgentUpdate (mark), got {event:?}").into());
    };
    assert_eq!(mark_msg.info.agent_id, format!("{child_id:08X}"));
    assert_eq!(mark_msg.info.marked, "Dead", "disconnected agent must be marked Dead");

    // Second event: AgentResponse with Info about successful disconnect.
    let event = receiver.recv().await.ok_or("expected AgentResponse event after disconnect")?;
    let AppEvent::AgentResponse(resp_msg) = event else {
        return Err(format!("expected AgentResponse, got {event:?}").into());
    };
    assert_eq!(resp_msg.info.demon_id, format!("{parent_id:08X}"));
    let kind = resp_msg.info.extra.get("Type").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(kind, "Info", "successful disconnect must emit Info type");
    let msg_text = resp_msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        msg_text.contains(&format!("{child_id:08X}")),
        "message must include child agent id: {msg_text:?}"
    );
    assert!(msg_text.contains("disconnected"), "message must mention disconnection: {msg_text:?}");

    // Link should be removed.
    assert_eq!(
        registry.parent_of(child_id).await,
        None,
        "child should no longer have parent after disconnect"
    );
    assert_eq!(
        registry.children_of(parent_id).await,
        Vec::<u32>::new(),
        "parent should have no children after disconnect"
    );
    Ok(())
}

#[tokio::test]
async fn pivot_disconnect_callback_success_no_link_emits_response_without_marks()
-> Result<(), Box<dyn std::error::Error>> {
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let mut receiver = events.subscribe();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher =
        CommandDispatcher::with_builtin_handlers(registry.clone(), events, database, sockets);
    let parent_id = 0xB1B2_B3B4;
    let child_id = 0xC1C2_C3C4;
    let parent_key = test_key(0xB1);
    let parent_iv = test_iv(0xB2);

    // Only register parent — no link exists to child.
    registry
        .insert_with_listener(sample_agent_info(parent_id, parent_key, parent_iv), "smb-test")
        .await?;

    let response = dispatcher
        .dispatch(
            parent_id,
            u32::from(DemonCommand::CommandPivot),
            44,
            &pivot_disconnect_success_payload(child_id),
        )
        .await?;

    assert_eq!(response, None);

    // With no link, disconnect_link returns empty affected list, so the only event
    // should be the AgentResponse Info — no AgentUpdate marks.
    let event = receiver.recv().await.ok_or("expected AgentResponse event")?;
    let AppEvent::AgentResponse(resp_msg) = event else {
        return Err(format!("expected AgentResponse, got {event:?}").into());
    };
    let kind = resp_msg.info.extra.get("Type").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(kind, "Info");
    let msg_text = resp_msg.info.extra.get("Message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg_text.contains(&format!("{child_id:08X}")));
    Ok(())
}

/// Build a pivot SmbCommand payload wrapping the given inner callback envelope bytes.
#[tokio::test]
async fn pivot_list_empty_payload_returns_no_pivots_message() {
    let events = EventBus::new(16);
    let mut rx = events.subscribe();
    let payload: Vec<u8> = Vec::new();
    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result = handle_pivot_list_callback(&events, AGENT_ID, REQUEST_ID, &mut parser).await;

    assert!(result.is_ok());
    assert!(matches!(result.as_ref(), Ok(None)));

    let msg = rx.recv().await.expect("should receive agent response");
    let AppEvent::AgentResponse(resp) = &msg else {
        panic!("expected AgentResponse, got {msg:?}");
    };
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert_eq!(message, "No pivots connected");
    assert!(resp.info.output.is_empty(), "empty list should have no output table");
}

#[tokio::test]
async fn pivot_list_two_entries_returns_table_with_both() {
    let events = EventBus::new(16);
    let mut rx = events.subscribe();

    let mut payload = Vec::new();
    let demon_id_1: u32 = 0xAAAA_BBBB;
    let demon_id_2: u32 = 0xCCCC_DDDD;
    let pipe_1 = r"\\.\pipe\pivot_one";
    let pipe_2 = r"\\.\pipe\pivot_two";
    push_u32(&mut payload, demon_id_1);
    push_utf16(&mut payload, pipe_1);
    push_u32(&mut payload, demon_id_2);
    push_utf16(&mut payload, pipe_2);

    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result = handle_pivot_list_callback(&events, AGENT_ID, REQUEST_ID, &mut parser).await;

    assert!(result.is_ok());
    assert!(matches!(result.as_ref(), Ok(None)));

    let msg = rx.recv().await.expect("should receive agent response");
    let AppEvent::AgentResponse(resp) = &msg else {
        panic!("expected AgentResponse, got {msg:?}");
    };
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(message.contains("[2]"), "expected count [2] in message, got {message:?}");

    let output = &resp.info.output;
    assert!(output.contains("aaaabbbb"), "expected demon_id_1 hex in output, got {output:?}");
    assert!(output.contains("ccccdddd"), "expected demon_id_2 hex in output, got {output:?}");
    assert!(output.contains(pipe_1), "expected pipe_1 in output, got {output:?}");
    assert!(output.contains(pipe_2), "expected pipe_2 in output, got {output:?}");
}

#[tokio::test]
async fn pivot_list_single_entry_returns_table_with_one() {
    let events = EventBus::new(16);
    let mut rx = events.subscribe();

    let mut payload = Vec::new();
    let demon_id: u32 = 0x1234_ABCD;
    let pipe = r"\\.\pipe\single_pivot";
    push_u32(&mut payload, demon_id);
    push_utf16(&mut payload, pipe);

    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result = handle_pivot_list_callback(&events, AGENT_ID, REQUEST_ID, &mut parser).await;

    assert!(result.is_ok());
    assert!(matches!(result.as_ref(), Ok(None)));

    let msg = rx.recv().await.expect("should receive agent response");
    let AppEvent::AgentResponse(resp) = &msg else {
        panic!("expected AgentResponse, got {msg:?}");
    };
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(message.contains("[1]"), "expected count [1] in message, got {message:?}");

    let output = &resp.info.output;
    assert!(output.contains("1234abcd"), "expected demon_id hex in output, got {output:?}");
    assert!(output.contains(pipe), "expected pipe path in output, got {output:?}");
    assert!(
        output.contains("DemonID") && output.contains("Named Pipe"),
        "expected table header in output, got {output:?}"
    );
}

#[tokio::test]
async fn dispatch_builtin_packages_with_command_output_emits_event()
-> Result<(), Box<dyn std::error::Error>> {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let child_id: u32 = 0x7777_8888;
    let child_key = test_key(0x11);
    let child_iv = test_iv(0x22);
    registry.insert(sample_agent_info(child_id, child_key, child_iv)).await?;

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

    let packages = vec![DemonCallbackPackage {
        command_id: u32::from(DemonCommand::CommandOutput),
        request_id: 0x99,
        payload: command_output_payload("dispatched output text"),
    }];

    let result = dispatch_builtin_packages(context, child_id, &packages).await;
    assert!(result.is_ok(), "dispatch_builtin_packages must not fail: {result:?}");

    assert_eq!(result.expect("unwrap"), None, "CommandOutput should not produce response bytes");

    let event = rx.recv().await.expect("should receive AgentResponse event");
    let AppEvent::AgentResponse(msg) = &event else {
        panic!("expected AgentResponse, got {event:?}");
    };
    assert_eq!(
        msg.info.demon_id,
        format!("{child_id:08X}"),
        "event must reference the correct agent"
    );
    assert!(
        msg.info.output.contains("dispatched output text"),
        "event output must contain the dispatched text"
    );
    Ok(())
}

#[tokio::test]
async fn pivot_disconnect_success_marks_child_dead_and_broadcasts_events()
-> Result<(), Box<dyn std::error::Error>> {
    let (_database, registry, events, _sockets, _downloads) = setup_dispatch_context().await;
    let mut rx = events.subscribe();

    let parent_id: u32 = 0xAAAA_0001;
    let child_id: u32 = 0xAAAA_0002;
    let parent_key = test_key(0x10);
    let parent_iv = test_iv(0x11);
    let child_key = test_key(0x20);
    let child_iv = test_iv(0x21);

    registry.insert(sample_agent_info(parent_id, parent_key, parent_iv)).await?;
    registry.insert(sample_agent_info(child_id, child_key, child_iv)).await?;
    registry.add_link(parent_id, child_id).await?;

    let child_before = registry.get(child_id).await.expect("child must exist");
    assert!(child_before.active, "child must be active before disconnect");

    let payload = disconnect_payload(1, child_id);
    let mut parser = CallbackParser::new(&payload, u32::from(DemonCommand::CommandPivot));

    let result =
        handle_pivot_disconnect_callback(&registry, &events, parent_id, REQUEST_ID, &mut parser)
            .await;
    assert!(result.is_ok(), "success path must not error: {result:?}");
    assert!(matches!(result, Ok(None)), "handler should return Ok(None)");

    let mark_event = rx.recv().await.expect("should receive AgentUpdate mark event");
    let AppEvent::AgentUpdate(update) = &mark_event else {
        panic!("expected AgentUpdate, got {mark_event:?}");
    };
    assert_eq!(
        update.info.agent_id,
        format!("{child_id:08X}"),
        "mark event must be for the child agent"
    );
    assert_eq!(update.info.marked, "Dead", "child agent must be marked Dead");

    let resp_event = rx.recv().await.expect("should receive AgentResponse event");
    let AppEvent::AgentResponse(resp) = &resp_event else {
        panic!("expected AgentResponse, got {resp_event:?}");
    };
    let message = resp.info.extra.get("Message").and_then(Value::as_str).unwrap_or("");
    assert!(
        message.contains(&format!("{child_id:08X}")),
        "response must contain child agent ID hex, got: {message}"
    );
    assert!(
        message.contains("disconnected"),
        "response should mention disconnection, got: {message}"
    );

    let child_after = registry.get(child_id).await.expect("child must still exist");
    assert!(!child_after.active, "child must be inactive after disconnect");

    Ok(())
}
