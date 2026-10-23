//! T4.1：2590 回调必须走独立帧通道，不能写 loot 表、不能广播事件。

use std::time::Duration;

use red_cell_common::demon::{DemonCommand, ScreenFrame, ScreenFrameFlags};

use crate::dispatch::CommandDispatcher;
use crate::screen_stream::ScreenFrameHub;
use crate::{AgentRegistry, Database, EventBus, SocketRelayManager};

/// 给调度器喂一帧 2590，断言帧进了通道、数据库和 EventBus 都没有被碰。
#[tokio::test]
async fn screen_stream_callback_uses_frame_channel_only() -> Result<(), Box<dyn std::error::Error>>
{
    let database = Database::connect_in_memory().await?;
    let registry = AgentRegistry::new(database.clone());
    let events = EventBus::default();
    let sockets = SocketRelayManager::new(registry.clone(), events.clone());
    let dispatcher = CommandDispatcher::with_builtin_handlers(
        registry,
        events.clone(),
        database.clone(),
        sockets,
        None,
    );

    // 用固定但不常见的 agent ID，避免与其他用例共用全局通道时互相干扰。
    let agent_id = 0x5C12_3456;
    let hub = ScreenFrameHub::global();
    let mut subscription = hub.subscribe(agent_id);
    let mut event_receiver = events.subscribe();

    let frame = ScreenFrame {
        frame_seq: 7,
        capture_ts_us: 123_456,
        flags: ScreenFrameFlags::keyframe(),
        fragment_index: 0,
        fragment_total: 1,
        payload: b"\x00\x00\x00\x01\x65fake-h264".to_vec(),
    };
    let payload = frame.encode()?;

    let response = dispatcher
        .dispatch(agent_id, u32::from(DemonCommand::CommandScreenStream), 9, &payload)
        .await?;
    assert!(response.is_none(), "屏幕流是单向推送，不应产生应用层应答");

    let received = tokio::time::timeout(Duration::from_secs(1), subscription.recv())
        .await
        .expect("1 秒内应收到帧")
        .expect("通道不应关闭");
    assert_eq!(received.frame_seq, 7);
    assert_eq!(received.payload, frame.payload);

    // T4.1 核心断言：不写 SQLite loot。
    let loot = database.loot().list_for_agent(agent_id).await?;
    assert!(loot.is_empty(), "2590 不得写入 loot 表，实际写了 {} 条", loot.len());

    // T4.1 核心断言：不广播 AgentResponse / LootNew。
    let event = tokio::time::timeout(Duration::from_millis(100), event_receiver.recv()).await;
    assert!(event.is_err(), "2590 不得向 EventBus 广播事件，实际收到 {event:?}");

    hub.forget_agent(agent_id);
    Ok(())
}
