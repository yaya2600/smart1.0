//! Native Wire v3 SMB pivot 注册与会话转发测试。

use super::*;

use red_cell_common::agent_protocol::{AgentMetadata, serialize_init_metadata};
use red_cell_common::crypto::ecdh::{
    build_registration_packet, open_session_response, parse_registration_response,
    seal_session_packet,
};
use red_cell_common::demon::{DemonMessage, DemonPackage};

fn sample_metadata() -> AgentMetadata {
    AgentMetadata {
        hostname: "pivot-native-host".to_owned(),
        username: "operator".to_owned(),
        domain_name: "PIVOTLAB".to_owned(),
        internal_ip: "10.0.0.99".to_owned(),
        process_path: "C:\\Windows\\svchost.exe".to_owned(),
        process_pid: 1234,
        process_tid: 5678,
        process_ppid: 512,
        process_arch: 2,
        elevated: true,
        base_address: 0x401000,
        os_major: 10,
        os_minor: 0,
        os_product_type: 1,
        os_service_pack: 0,
        os_build: 22000,
        os_arch: 9,
        sleep_delay: 15,
        sleep_jitter: 20,
        kill_date: 0,
        working_hours: 0,
    }
}

fn frame_prefix(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&u32::try_from(body.len()).expect("frame fits u32").to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn read_bytes(buf: &[u8], offset: &mut usize) -> Vec<u8> {
    let len = u32::from_le_bytes(buf[*offset..*offset + 4].try_into().expect("len")) as usize;
    *offset += 4;
    let out = buf[*offset..*offset + len].to_vec();
    *offset += len;
    out
}

#[tokio::test]
async fn native_pivot_registers_child_and_roundtrips_job() -> Result<(), Box<dyn std::error::Error>>
{
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let parent_id = 0x7000_0001;
    let child_id = 0x7000_0002;
    let listener_name = "http-main";

    registry
        .insert_with_listener(
            sample_agent_info(parent_id, test_key(0x91), test_iv(0xA1)),
            listener_name,
        )
        .await?;
    let keypair = database.ecdh().get_or_create_keypair(listener_name).await?;

    let mut metadata = serialize_init_metadata(child_id, &sample_metadata())?;
    // 标成 Archon 家族（BODY_BE），与真实 Archon 元数据一致。
    let flags_offset = metadata.len() - 4;
    let flags = u32::from_be_bytes(metadata[flags_offset..].try_into().expect("flags"))
        | crate::agent_metadata::INIT_EXT_ARCHON_BODY_BE;
    metadata[flags_offset..].copy_from_slice(&flags.to_be_bytes());
    let (reg_packet, session_key) = build_registration_packet(&keypair.public_bytes, &metadata)?;

    let raw_init = frame_prefix(&reg_packet);
    let temp_id = u32::from_be_bytes(raw_init[8..12].try_into().expect("temp id"));

    let context = pivot_test_context(&database, &registry, &events, &sockets, &downloads);

    // 父代理回调：SmbConnect + success + 原始子代理帧。
    let mut connect_payload = Vec::new();
    connect_payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbConnect).to_le_bytes());
    connect_payload.extend_from_slice(&1_u32.to_le_bytes());
    connect_payload.extend_from_slice(&length_prefixed_bytes(&raw_init));
    let ack_package =
        handle_pivot_callback(context.clone(), parent_id, REQUEST_ID, &connect_payload)
            .await?
            .expect("native registration should return parent ack package");
    let ack_package = DemonPackage::from_bytes(&ack_package)?;
    assert_eq!(ack_package.command_id, u32::from(DemonCommand::CommandPivot));

    let mut offset = 0;
    let ack_sub = u32::from_le_bytes(ack_package.payload[offset..offset + 4].try_into()?);
    offset += 4;
    let ack_temp = u32::from_le_bytes(ack_package.payload[offset..offset + 4].try_into()?);
    offset += 4;
    let ack_data = read_bytes(&ack_package.payload, &mut offset);
    assert_eq!(ack_sub, u32::from(DemonPivotCommand::SmbConnectAck));
    assert_eq!(ack_temp, temp_id);

    // 写回子代理的数据：child_id LE | len LE | registration_response
    let wrapped_id = u32::from_le_bytes(ack_data[..4].try_into()?);
    assert_eq!(wrapped_id, child_id);
    let mut data_offset = 4;
    let registration_response = read_bytes(&ack_data, &mut data_offset);
    let (connection_id, response_agent_id) =
        parse_registration_response(&session_key, &registration_response)?;
    assert_eq!(response_agent_id, child_id);
    assert_eq!(registry.parent_of(child_id).await, Some(parent_id));
    assert!(database.ecdh().lookup_session(&connection_id.0).await?.is_some());

    // 子代理首包：seq=1 空会话请求来拉取任务。
    let frame = seal_session_packet(&session_key, child_id, 1, &[])?;
    let raw_frame = frame_prefix(&frame);
    let mut poll_payload = Vec::new();
    poll_payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbCommand).to_le_bytes());
    poll_payload.extend_from_slice(&length_prefixed_bytes(&raw_frame));

    // 队列里放一条给子代理的任务（原生子代理直接入自己的队列）。
    let job_payload = 5_u32.to_le_bytes().to_vec();
    registry
        .enqueue_job(
            child_id,
            Job {
                command: u32::from(DemonCommand::CommandSleep),
                request_id: 0x1122_3344,
                payload: job_payload.clone(),
                command_line: "sleep 5".to_owned(),
                task_id: "task-native-1".to_owned(),
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                operator: "op".to_owned(),
            },
        )
        .await?;

    let response_package =
        handle_pivot_callback(context.clone(), parent_id, REQUEST_ID, &poll_payload)
            .await?
            .expect("native session poll should return parent task package");
    let response_package = DemonPackage::from_bytes(&response_package)?;
    let mut offset = 0;
    let sub = u32::from_le_bytes(response_package.payload[offset..offset + 4].try_into()?);
    offset += 4;
    let target_id = u32::from_le_bytes(response_package.payload[offset..offset + 4].try_into()?);
    offset += 4;
    let response_data = read_bytes(&response_package.payload, &mut offset);
    assert_eq!(sub, u32::from(DemonPivotCommand::SmbCommand));
    assert_eq!(target_id, child_id);
    assert_eq!(u32::from_le_bytes(response_data[..4].try_into()?), child_id);
    let mut data_offset = 4;
    let sealed_response = read_bytes(&response_data, &mut data_offset);
    let opened = open_session_response(&session_key, &sealed_response)?;
    assert_eq!(opened.header.agent_id, child_id);
    assert_eq!(opened.header.seq, 1);
    let message = DemonMessage::from_bytes(&opened.payload)?;
    let job = message
        .packages
        .iter()
        .find(|p| p.command_id == u32::from(DemonCommand::CommandSleep))
        .expect("job package must be present");
    assert_eq!(job.request_id, 0x1122_3344);
    assert_eq!(job.payload, job_payload);

    // 重放同一 seq 必须被拒绝。
    let replay = handle_pivot_callback(context, parent_id, REQUEST_ID, &poll_payload).await;
    assert!(replay.is_err(), "replayed seq must be rejected");
    Ok(())
}

#[tokio::test]
async fn native_pivot_connect_rejects_truncated_frame() -> Result<(), Box<dyn std::error::Error>> {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let parent_id = 0x7100_0001;
    registry
        .insert_with_listener(
            sample_agent_info(parent_id, test_key(0x92), test_iv(0xA2)),
            "http-main",
        )
        .await?;
    let context = pivot_test_context(&database, &registry, &events, &sockets, &downloads);

    let mut connect_payload = Vec::new();
    connect_payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbConnect).to_le_bytes());
    connect_payload.extend_from_slice(&1_u32.to_le_bytes());
    connect_payload.extend_from_slice(&length_prefixed_bytes(&[0x00, 0x00, 0x00, 0x10, 0x01]));

    let result = handle_pivot_callback(context, parent_id, REQUEST_ID, &connect_payload).await;
    assert!(result.is_err(), "truncated SMB frame must be rejected");
    Ok(())
}

#[tokio::test]
async fn native_pivot_connect_rejects_bad_registration_packet()
-> Result<(), Box<dyn std::error::Error>> {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let parent_id = 0x7200_0001;
    registry
        .insert_with_listener(
            sample_agent_info(parent_id, test_key(0x93), test_iv(0xA3)),
            "http-main",
        )
        .await?;
    database.ecdh().get_or_create_keypair("http-main").await?;
    let context = pivot_test_context(&database, &registry, &events, &sockets, &downloads);

    let mut raw_init = vec![0u8; 64];
    raw_init[..4].copy_from_slice(&60_u32.to_be_bytes());
    let mut connect_payload = Vec::new();
    connect_payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbConnect).to_le_bytes());
    connect_payload.extend_from_slice(&1_u32.to_le_bytes());
    connect_payload.extend_from_slice(&length_prefixed_bytes(&raw_init));

    let result = handle_pivot_callback(context, parent_id, REQUEST_ID, &connect_payload).await;
    assert!(result.is_err(), "invalid ECDH registration packet must be rejected");
    Ok(())
}

#[tokio::test]
async fn native_pivot_session_rejects_unlinked_child() -> Result<(), Box<dyn std::error::Error>> {
    let (database, registry, events, sockets, downloads) = setup_dispatch_context().await;
    let parent_id = 0x7300_0001;
    let stranger_id = 0x7300_0002;
    registry
        .insert_with_listener(
            sample_agent_info(parent_id, test_key(0x94), test_iv(0xA4)),
            "http-main",
        )
        .await?;
    let context = pivot_test_context(&database, &registry, &events, &sockets, &downloads);

    let frame = seal_session_packet(&[0x55; 32], stranger_id, 1, &[])?;
    let raw_frame = frame_prefix(&frame);
    let mut poll_payload = Vec::new();
    poll_payload.extend_from_slice(&u32::from(DemonPivotCommand::SmbCommand).to_le_bytes());
    poll_payload.extend_from_slice(&length_prefixed_bytes(&raw_frame));

    let result = handle_pivot_callback(context, parent_id, REQUEST_ID, &poll_payload).await;
    assert!(result.is_err(), "unlinked child session must be rejected");
    Ok(())
}
