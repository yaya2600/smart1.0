use super::*;

#[tokio::test]
async fn net_domain_returns_structured_payload() {
    let package = DemonPackage::new(
        DemonCommand::CommandNet,
        8,
        (DemonNetCommand::Domain as i32).to_le_bytes().to_vec(),
    );
    let mut state = PhantomState::default();

    execute(&package, &mut PhantomConfig::default(), &mut state).await.expect("execute");

    let callbacks = state.drain_callbacks();
    let [PendingCallback::Structured { command_id, request_id, payload }] = callbacks.as_slice()
    else {
        panic!("unexpected callbacks: {callbacks:?}");
    };
    assert_eq!(*command_id, u32::from(DemonCommand::CommandNet));
    assert_eq!(*request_id, 8);

    let mut offset = 0;
    assert_eq!(read_u32(payload, &mut offset), u32::from(DemonNetCommand::Domain));
    let _domain = std::str::from_utf8(read_bytes(payload, &mut offset)).expect("utf8");
}

#[tokio::test]
async fn net_users_returns_structured_payload_instead_of_stub_error() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(DemonNetCommand::Users as i32).to_le_bytes());
    payload.extend_from_slice(&utf16_payload("HOST01"));
    let package = DemonPackage::new(DemonCommand::CommandNet, 9, payload);
    let mut state = PhantomState::default();

    execute(&package, &mut PhantomConfig::default(), &mut state).await.expect("execute");

    let callbacks = state.drain_callbacks();
    let [PendingCallback::Structured { command_id, request_id, payload }] = callbacks.as_slice()
    else {
        panic!("unexpected callbacks: {callbacks:?}");
    };
    assert_eq!(*command_id, u32::from(DemonCommand::CommandNet));
    assert_eq!(*request_id, 9);

    let mut offset = 0;
    assert_eq!(read_u32(payload, &mut offset), u32::from(DemonNetCommand::Users));
    assert_eq!(read_utf16(payload, &mut offset), "HOST01");
    assert!(offset < payload.len(), "expected at least one passwd-backed user");
    let _username = read_utf16(payload, &mut offset);
    let _is_admin = read_u32(payload, &mut offset);
}

#[tokio::test]
async fn net_computer_echoes_target_with_structured_payload() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&(DemonNetCommand::Computer as i32).to_le_bytes());
    payload.extend_from_slice(&utf16_payload("CORP.LOCAL"));
    let package = DemonPackage::new(DemonCommand::CommandNet, 10, payload);
    let mut state = PhantomState::default();

    execute(&package, &mut PhantomConfig::default(), &mut state).await.expect("execute");

    let callbacks = state.drain_callbacks();
    let [PendingCallback::Structured { command_id, request_id, payload }] = callbacks.as_slice()
    else {
        panic!("unexpected callbacks: {callbacks:?}");
    };
    assert_eq!(*command_id, u32::from(DemonCommand::CommandNet));
    assert_eq!(*request_id, 10);

    let mut offset = 0;
    assert_eq!(read_u32(payload, &mut offset), u32::from(DemonNetCommand::Computer));
    assert_eq!(read_utf16(payload, &mut offset), "CORP.LOCAL");
}
