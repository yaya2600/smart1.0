//! S9 屏幕流 WebSocket 端点测试（T4.4 / T4.5）。
//!
//! 这些用例走生产路由 [`crate::build_router`]，而不是只测处理函数，确保
//! `/ws/screen/{agent_id}` 没有被误挂到需要 `x-api-key` 的 `/api/v1`
//! 中间件下面。

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::StatusCode;
use futures_util::{SinkExt, StreamExt};
use red_cell_common::config::Profile;
use red_cell_common::crypto::hash_password_sha3;
use red_cell_common::demon::{ScreenFrame, ScreenFrameFlags};
use red_cell_common::operator::LoginInfo;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as ClientMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

use crate::app::build_test_state;
use crate::{ApiRuntime, AuthenticationResult, ScreenFrameHub, TeamserverState, build_router};

/// 测试用 WebSocket 流类型。
type ScreenSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// 启动一个使用生产路由的 teamserver，返回监听地址。
async fn spawn_server(state: TeamserverState) -> SocketAddr {
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("测试服务应能绑定端口");
    let addr = listener.local_addr().expect("测试服务应能读取监听地址");
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .expect("测试服务不应异常退出");
    });
    addr
}

/// 用测试账号登录一次，拿到 REST/WS 共用的会话令牌。
async fn login_token(state: &TeamserverState) -> String {
    let result = state
        .auth
        .authenticate_login(
            Uuid::new_v4(),
            &LoginInfo {
                user: "operator".to_owned(),
                password: hash_password_sha3("password1234"),
            },
        )
        .await;
    match result {
        AuthenticationResult::Success(success) => success.token,
        other => panic!("测试账号登录失败: {other:?}"),
    }
}

/// 连接屏幕端点。
async fn connect_screen(addr: SocketAddr, agent_id: u32) -> ScreenSocket {
    let (socket, _) = connect_async(format!("ws://{addr}/ws/screen/{agent_id:08x}"))
        .await
        .expect("屏幕 WebSocket 应能连接");
    socket
}

/// 发送首帧认证。
async fn send_auth(socket: &mut ScreenSocket, token: &str) {
    let frame = serde_json::json!({ "type": "auth", "token": token }).to_string();
    socket.send(ClientMessage::Text(frame.into())).await.expect("认证帧应能发送");
}

/// 等待下一帧，超时即判定失败。
async fn next_message(socket: &mut ScreenSocket) -> ClientMessage {
    timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("5 秒内应收到 WebSocket 帧")
        .expect("WebSocket 不应提前结束")
        .expect("WebSocket 帧应能解码")
}

/// 断言接下来收到的是指定关闭码。
async fn expect_close_code(socket: &mut ScreenSocket, expected: u16) {
    match next_message(socket).await {
        ClientMessage::Close(Some(frame)) => {
            assert_eq!(u16::from(frame.code), expected, "关闭码不符");
        }
        other => panic!("期望关闭帧，实际收到 {other:?}"),
    }
}

/// T4.4：首帧缺少令牌时返回 4401，且不能建立订阅。
#[tokio::test]
async fn screen_ws_rejects_missing_token() {
    let addr = spawn_server(build_test_state().await).await;
    let mut socket = connect_screen(addr, 0xE0_1001).await;

    socket.send(ClientMessage::Text(r#"{"type":"auth"}"#.into())).await.expect("认证帧应能发送");

    let frame = next_message(&mut socket).await;
    let ClientMessage::Text(text) = frame else {
        panic!("期望错误文本帧，实际收到 {frame:?}");
    };
    let error: Value = serde_json::from_str(text.as_str()).expect("错误帧应是 JSON");
    assert_eq!(error["type"], "error");
    assert_eq!(error["error"], "UNAUTHORIZED");

    expect_close_code(&mut socket, 4401).await;
}

/// T4.4：令牌不存在时返回 4401。
#[tokio::test]
async fn screen_ws_rejects_unknown_token() {
    let addr = spawn_server(build_test_state().await).await;
    let mut socket = connect_screen(addr, 0xE0_1002).await;
    send_auth(&mut socket, "00000000-0000-0000-0000-000000000000").await;

    let frame = next_message(&mut socket).await;
    let ClientMessage::Text(text) = frame else {
        panic!("期望错误文本帧，实际收到 {frame:?}");
    };
    let error: Value = serde_json::from_str(text.as_str()).expect("错误帧应是 JSON");
    assert_eq!(error["error"], "UNAUTHORIZED");

    expect_close_code(&mut socket, 4401).await;
}

/// 首帧类型不是 auth 时返回协议错误 4402。
#[tokio::test]
async fn screen_ws_rejects_non_auth_first_frame() {
    let addr = spawn_server(build_test_state().await).await;
    let mut socket = connect_screen(addr, 0xE0_1003).await;

    socket.send(ClientMessage::Text(r#"{"type":"meta"}"#.into())).await.expect("非认证帧应能发送");

    let frame = next_message(&mut socket).await;
    let ClientMessage::Text(text) = frame else {
        panic!("期望错误文本帧，实际收到 {frame:?}");
    };
    let error: Value = serde_json::from_str(text.as_str()).expect("错误帧应是 JSON");
    assert_eq!(error["error"], "AUTH_REQUIRED");

    expect_close_code(&mut socket, 4402).await;
}

/// 非法 agent id 必须在 HTTP 升级阶段返回 400，不能被当成 0。
#[tokio::test]
async fn screen_ws_rejects_invalid_agent_id() {
    let addr = spawn_server(build_test_state().await).await;
    let result = connect_async(format!("ws://{addr}/ws/screen/not-a-hex-id")).await;

    let error = result.err().expect("非法 agent id 不应升级成功");
    let tokio_tungstenite::tungstenite::Error::Http(response) = error else {
        panic!("期望 HTTP 错误，实际为 {error:?}");
    };
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// 正常路径：先收 meta，再按标志位收关键帧/普通帧；断开后订阅数归零。
#[tokio::test]
async fn screen_ws_streams_meta_and_binary_frames_then_unsubscribes() {
    let state = build_test_state().await;
    let token = login_token(&state).await;
    let addr = spawn_server(state).await;

    // 进程级单例会被其他用例共享；固定 ID + 测试前后清理，避免互相污染。
    let agent_id = 0xE0_2001;
    let hub = ScreenFrameHub::global();
    hub.forget_agent(agent_id);

    let mut socket = connect_screen(addr, agent_id).await;
    send_auth(&mut socket, &token).await;

    // 收到 meta 就说明服务端已经建好订阅，后续 ingest 不会丢。
    let frame = next_message(&mut socket).await;
    let ClientMessage::Text(text) = frame else {
        panic!("期望 meta 文本帧，实际收到 {frame:?}");
    };
    let meta: Value = serde_json::from_str(text.as_str()).expect("meta 应是 JSON");
    assert_eq!(meta["type"], "meta");
    assert_eq!(meta["protocol"], 1);
    assert_eq!(meta["codec"], "h264");
    assert_eq!(meta["format"], "annexb");
    assert_eq!(meta["frame_prefix_bytes"], 1);

    let keyframe_payload = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x4d, 0x00, 0x28];
    hub.ingest(
        agent_id,
        ScreenFrame {
            frame_seq: 0,
            capture_ts_us: 123,
            flags: ScreenFrameFlags::keyframe(),
            fragment_index: 0,
            fragment_total: 1,
            payload: keyframe_payload.clone(),
        },
    );
    let frame = next_message(&mut socket).await;
    let ClientMessage::Binary(wire) = frame else {
        panic!("期望二进制帧，实际收到 {frame:?}");
    };
    assert_eq!(wire[0], 1, "关键帧标志位应为 bit0=1");
    assert_eq!(&wire[1..], keyframe_payload.as_slice());

    let delta_payload = vec![0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x02, 0x03];
    hub.ingest(
        agent_id,
        ScreenFrame {
            frame_seq: 1,
            capture_ts_us: 456,
            flags: ScreenFrameFlags::from_bits_truncate(0),
            fragment_index: 0,
            fragment_total: 1,
            payload: delta_payload.clone(),
        },
    );
    let frame = next_message(&mut socket).await;
    let ClientMessage::Binary(wire) = frame else {
        panic!("期望二进制帧，实际收到 {frame:?}");
    };
    assert_eq!(wire[0], 0, "普通帧标志位应为 0");
    assert_eq!(&wire[1..], delta_payload.as_slice());

    // T4.5：客户端断开后，服务端订阅句柄必须释放，不留下空通道。
    socket.close(None).await.expect("客户端应能正常关闭");
    drop(socket);
    timeout(Duration::from_secs(3), async {
        while hub.subscriber_count(agent_id) != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("断开后订阅数应归零");

    hub.forget_agent(agent_id);
}

/// 认证成功后客户端发送 close 文本消息，服务端应主动结束连接并释放订阅。
#[tokio::test]
async fn screen_ws_client_close_message_releases_subscription() {
    let state = build_test_state().await;
    let token = login_token(&state).await;
    let addr = spawn_server(state).await;

    let agent_id = 0xE0_2002;
    let hub = ScreenFrameHub::global();
    hub.forget_agent(agent_id);

    let mut socket = connect_screen(addr, agent_id).await;
    send_auth(&mut socket, &token).await;
    let meta = next_message(&mut socket).await;
    assert!(matches!(meta, ClientMessage::Text(_)), "应先收到 meta");

    socket.send(ClientMessage::Text(r#"{"type":"close"}"#.into())).await.expect("关闭消息应能发送");

    timeout(Duration::from_secs(3), async {
        while hub.subscriber_count(agent_id) != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("关闭消息处理后订阅数应归零");

    hub.forget_agent(agent_id);
}

/// 构造一个启用了静态 API key 的测试状态。
///
/// `build_test_state` 的 profile 没有 `Api` 块（`ApiRuntime` 处于 Disabled），
/// 这里只替换 `state.api`，不必复制整套状态初始化逻辑。
async fn state_with_api_key() -> TeamserverState {
    let mut state = build_test_state().await;
    let profile = Profile::parse(
        r#"
        Teamserver {
          Host = "127.0.0.1"
          Port = 40056
        }

        Operators {
          user "operator" {
            Password = "password1234"
            Role = "Operator"
          }
        }

        Api {
          RateLimitPerMinute = 120

          key "test-operator" {
            Value = "changeme-api-key"
          }
        }

        Demon {}
        "#,
    )
    .expect("带 Api 块的测试 profile 应能解析");
    state.api = ApiRuntime::from_profile(&profile).expect("api runtime 应能初始化");
    state
}

/// 首帧用 API key 认证：应正常收到 meta，而不是被要求操作员密码。
#[tokio::test]
async fn screen_ws_accepts_static_api_key() {
    let agent_id = 0xE0_3001;
    let hub = ScreenFrameHub::global();
    hub.forget_agent(agent_id);

    let addr = spawn_server(state_with_api_key().await).await;
    let mut socket = connect_screen(addr, agent_id).await;
    socket
        .send(ClientMessage::Text(r#"{"type":"auth","api_key":"changeme-api-key"}"#.into()))
        .await
        .expect("认证帧应能发送");

    let frame = next_message(&mut socket).await;
    let ClientMessage::Text(text) = frame else {
        panic!("期望 meta 文本帧，实际收到 {frame:?}");
    };
    let meta: Value = serde_json::from_str(text.as_str()).expect("meta 应是 JSON");
    assert_eq!(meta["type"], "meta", "API key 认证成功后应直接进入流");

    socket.close(None).await.expect("客户端应能正常关闭");
    hub.forget_agent(agent_id);
}

/// 首帧 API key 错误：先回错误文本帧，再用 4401 关闭。
#[tokio::test]
async fn screen_ws_rejects_invalid_api_key() {
    let addr = spawn_server(state_with_api_key().await).await;
    let mut socket = connect_screen(addr, 0xE0_3002).await;
    socket
        .send(ClientMessage::Text(r#"{"type":"auth","api_key":"definitely-wrong"}"#.into()))
        .await
        .expect("认证帧应能发送");

    let frame = next_message(&mut socket).await;
    let ClientMessage::Text(text) = frame else {
        panic!("期望错误文本帧，实际收到 {frame:?}");
    };
    let error: Value = serde_json::from_str(text.as_str()).expect("错误帧应是 JSON");
    assert_eq!(error["type"], "error");
    assert_eq!(error["error"], "UNAUTHORIZED");

    expect_close_code(&mut socket, 4401).await;
}

/// 根路由不应把屏幕端点错误地套上 REST 认证中间件：不带 x-api-key 也能升级。
#[tokio::test]
async fn screen_ws_route_is_not_behind_api_key_middleware() {
    let state = build_test_state().await;
    let addr = spawn_server(state).await;
    let result = connect_async(format!("ws://{addr}/ws/screen/00000001")).await;
    assert!(result.is_ok(), "屏幕端点不应要求 x-api-key 请求头");
}
