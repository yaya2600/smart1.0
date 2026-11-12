use std::collections::BTreeMap;
use std::time::Duration;

use axum::extract::FromRef;
use futures_util::{SinkExt, StreamExt};
use red_cell_common::{
    AgentEncryptionInfo, OperatorInfo,
    operator::{
        AgentTaskInfo, EventCode, FlatInfo, ListenerInfo, ListenerMarkInfo, Message,
        MessageHead, NameInfo, OperatorMessage,
    },
};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::{connect_async, tungstenite::Message as ClientMessage};

use super::{OperatorConnectionManager, routes, teamserver_log_event};
use crate::{
    AgentRegistry, Database, EventBus, ListenerManager, PayloadBuilderService,
    ShutdownController, SocketRelayManager,
};
use zeroize::Zeroizing;

mod agents;
mod lifecycle;
mod listeners;
mod payload;
mod screen;
mod snapshot;

#[derive(Clone)]
struct TestState {
    database: Database,
    events: EventBus,
    connections: OperatorConnectionManager,
    registry: AgentRegistry,
    listeners: ListenerManager,
    payload_builder: PayloadBuilderService,
    sockets: SocketRelayManager,
    shutdown: ShutdownController,
}

impl TestState {
    async fn new() -> Self {
        let database = Database::connect_in_memory().await.expect("database should initialize");
        let registry = AgentRegistry::new(database.clone());
        let events = EventBus::default();
        let sockets = SocketRelayManager::new(registry.clone(), events.clone());

        Self {
            database: database.clone(),
            events: events.clone(),
            connections: OperatorConnectionManager::new(),
            registry: registry.clone(),
            listeners: ListenerManager::new(database, registry, events, sockets.clone())
                .with_demon_allow_legacy_ctr(true),
            payload_builder: PayloadBuilderService::disabled_for_tests(),
            sockets,
            shutdown: ShutdownController::new(),
        }
    }
}

impl FromRef<TestState> for Database {
    fn from_ref(input: &TestState) -> Self {
        input.database.clone()
    }
}

impl FromRef<TestState> for EventBus {
    fn from_ref(input: &TestState) -> Self {
        input.events.clone()
    }
}

impl FromRef<TestState> for OperatorConnectionManager {
    fn from_ref(input: &TestState) -> Self {
        input.connections.clone()
    }
}

impl FromRef<TestState> for AgentRegistry {
    fn from_ref(input: &TestState) -> Self {
        input.registry.clone()
    }
}

impl FromRef<TestState> for ListenerManager {
    fn from_ref(input: &TestState) -> Self {
        input.listeners.clone()
    }
}

impl FromRef<TestState> for SocketRelayManager {
    fn from_ref(input: &TestState) -> Self {
        input.sockets.clone()
    }
}

impl FromRef<TestState> for PayloadBuilderService {
    fn from_ref(input: &TestState) -> Self {
        input.payload_builder.clone()
    }
}

impl FromRef<TestState> for ShutdownController {
    fn from_ref(input: &TestState) -> Self {
        input.shutdown.clone()
    }
}

// ── Test WebSocket session ────────────────────────────────────────────────

/// Raw WebSocket stream type used in tests.
type RawTestSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 测试用 WebSocket 会话：单机单用户模式下操作员帧全部是明文 JSON。
struct WsTestSession {
    socket: RawTestSocket,
}

impl WsTestSession {
    fn new(socket: RawTestSocket) -> Self {
        Self { socket }
    }

    /// 发送一条已序列化的 JSON 文本帧。
    async fn send_text(&mut self, json: impl Into<String>) {
        self.socket
            .send(ClientMessage::Text(tokio_tungstenite::tungstenite::Utf8Bytes::from(json.into())))
            .await
            .expect("send_text should succeed");
    }

    /// 发送任意原始 WebSocket 帧（用于底层关闭/错误帧测试）。
    async fn send_frame(&mut self, frame: ClientMessage) {
        self.socket.send(frame).await.expect("send_frame should succeed");
    }

    /// 接收下一条 `OperatorMessage`。
    async fn recv_msg(&mut self) -> OperatorMessage {
        let frame = timeout(Duration::from_secs(30), self.socket.next())
            .await
            .expect("socket should yield a frame within 30s")
            .expect("frame should be present")
            .expect("frame should decode");

        let text = match frame {
            ClientMessage::Text(t) => t,
            other => panic!("unexpected websocket frame type: {other:?}"),
        };

        serde_json::from_str(text.as_str()).expect("frame must parse as OperatorMessage")
    }

    /// 接收下一条原始 WebSocket 帧，不做解析。
    async fn next_raw_frame(
        &mut self,
    ) -> Option<Result<ClientMessage, tokio_tungstenite::tungstenite::Error>> {
        self.socket.next().await
    }

    /// 发送干净关闭帧。
    async fn close(&mut self) {
        self.socket.close(None).await.expect("close should send");
    }
}


async fn spawn_server(state: TestState) -> (WsTestSession, tokio::task::JoinHandle<()>) {
    let app = routes::<TestState>().with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener should bind");
    let addr = listener.local_addr().expect("listener should expose addr");
    let server = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .expect("test websocket server should not fail");
    });
    let (socket, _) =
        connect_async(format!("ws://{addr}/")).await.expect("websocket should connect");

    (WsTestSession::new(socket), server)
}

async fn read_operator_message(session: &mut WsTestSession) -> OperatorMessage {
    session.recv_msg().await
}

async fn read_operator_snapshot(session: &mut WsTestSession) -> Vec<OperatorInfo> {
    let message = read_operator_message(session).await;
    let OperatorMessage::InitConnectionInfo(message) = message else {
        panic!("expected operator snapshot event");
    };

    serde_json::from_value(
        message
            .info
            .fields
            .get("Operators")
            .cloned()
            .expect("operator snapshot should include operators"),
    )
    .expect("operator snapshot should decode")
}

async fn wait_for_connection_count(manager: &OperatorConnectionManager, expected: usize) {
    timeout(Duration::from_secs(2), async {
        loop {
            if manager.connection_count().await == expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("connection registry should reach expected size");
}

fn agent_task_message(user: &str, info: AgentTaskInfo) -> String {
    serde_json::to_string(&OperatorMessage::AgentTask(Message {
        head: MessageHead {
            event: EventCode::Session,
            user: user.to_owned(),
            timestamp: String::new(),
            one_time: String::new(),
        },
        info,
    }))
    .expect("task should serialize")
}

fn agent_remove_message(user: &str, demon_id: &str) -> String {
    let mut fields = BTreeMap::new();
    fields.insert("DemonID".to_owned(), Value::String(demon_id.to_owned()));

    serde_json::to_string(&OperatorMessage::AgentRemove(Message {
        head: MessageHead {
            event: EventCode::Session,
            user: user.to_owned(),
            timestamp: String::new(),
            one_time: String::new(),
        },
        info: FlatInfo { fields },
    }))
    .expect("remove should serialize")
}

fn read_u32_le(bytes: &[u8], offset: &mut usize) -> u32 {
    let value = u32::from_le_bytes(bytes[*offset..*offset + 4].try_into().expect("u32 should fit"));
    *offset += 4;
    value
}

fn read_len_prefixed_bytes(bytes: &[u8], offset: &mut usize) -> Vec<u8> {
    let len = read_u32_le(bytes, offset) as usize;
    let value = bytes[*offset..*offset + len].to_vec();
    *offset += len;
    value
}

fn decode_utf16(bytes: Vec<u8>) -> String {
    let words = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect::<Vec<_>>();
    String::from_utf16_lossy(&words).trim_end_matches('\0').to_owned()
}

fn listener_new_message(user: &str, info: ListenerInfo, one_time: bool) -> String {
    serde_json::to_string(&OperatorMessage::ListenerNew(Message {
        head: MessageHead {
            event: EventCode::Listener,
            user: user.to_owned(),
            timestamp: String::new(),
            one_time: if one_time { "true".to_owned() } else { String::new() },
        },
        info,
    }))
    .expect("listener create should serialize")
}

fn listener_mark_message(user: &str, name: &str, mark: &str) -> String {
    serde_json::to_string(&OperatorMessage::ListenerMark(Message {
        head: MessageHead {
            event: EventCode::Listener,
            user: user.to_owned(),
            timestamp: String::new(),
            one_time: String::new(),
        },
        info: ListenerMarkInfo { name: name.to_owned(), mark: mark.to_owned() },
    }))
    .expect("listener mark should serialize")
}

fn listener_remove_message(user: &str, name: &str) -> String {
    serde_json::to_string(&OperatorMessage::ListenerRemove(Message {
        head: MessageHead {
            event: EventCode::Listener,
            user: user.to_owned(),
            timestamp: String::new(),
            one_time: String::new(),
        },
        info: NameInfo { name: name.to_owned() },
    }))
    .expect("listener remove should serialize")
}

fn chat_message(user: &str, text: &str) -> String {
    serde_json::to_string(&OperatorMessage::ChatMessage(Message {
        head: MessageHead {
            event: EventCode::Chat,
            user: user.to_owned(),
            timestamp: String::new(),
            one_time: String::new(),
        },
        info: FlatInfo {
            fields: BTreeMap::from([
                ("User".to_owned(), Value::String(user.to_owned())),
                ("Message".to_owned(), Value::String(text.to_owned())),
            ]),
        },
    }))
    .expect("chat should serialize")
}

fn sample_agent(agent_id: u32) -> red_cell_common::AgentRecord {
    red_cell_common::AgentRecord {
        agent_id,
        active: true,
        reason: String::new(),
        note: String::new(),
        encryption: AgentEncryptionInfo {
            aes_key: Zeroizing::new(b"aes-key".to_vec()),
            aes_iv: Zeroizing::new(b"aes-iv".to_vec()),
            monotonic_ctr: false,
        },
        hostname: "wkstn-01".to_owned(),
        username: "operator".to_owned(),
        domain_name: "REDCELL".to_owned(),
        external_ip: "203.0.113.10".to_owned(),
        internal_ip: "10.0.0.25".to_owned(),
        process_name: "explorer.exe".to_owned(),
        process_path: "C:\\Windows\\explorer.exe".to_owned(),
        base_address: 0x401000,
        process_pid: 1337,
        process_tid: 1338,
        process_ppid: 512,
        process_arch: "x64".to_owned(),
        elevated: true,
        os_version: "Windows 11".to_owned(),
        os_build: 0,
        os_arch: "x64".to_owned(),
        sleep_delay: 15,
        sleep_jitter: 20,
        kill_date: Some(1_893_456_000),
        working_hours: Some(0b101010),
        first_call_in: "2026-03-09T18:45:00Z".to_owned(),
        last_call_in: "2026-03-09T18:46:00Z".to_owned(),
        archon_magic: None,
    }
}

fn sample_http_listener(name: &str, port: u16) -> red_cell_common::ListenerConfig {
    red_cell_common::ListenerConfig::from(red_cell_common::HttpListenerConfig {
        name: name.to_owned(),
        kill_date: None,
        working_hours: None,
        hosts: vec!["c2.redcell.test".to_owned()],
        host_bind: "127.0.0.1".to_owned(),
        host_rotation: "round-robin".to_owned(),
        port_bind: port,
        port_conn: Some(port),
        method: Some("GET".to_owned()),
        behind_redirector: false,
        trusted_proxy_peers: Vec::new(),
        user_agent: Some("Mozilla/5.0".to_owned()),
        headers: vec!["X-Test: true".to_owned()],
        uris: vec!["/".to_owned()],
        host_header: None,
        secure: false,
        cert: None,
        response: None,
        proxy: None,
        ja3_randomize: None,
        doh_domain: None,
        doh_provider: None,
        legacy_mode: true,
        suppress_opsec_warnings: true,
    })
}

fn sample_listener_info(name: &str, status: &str, port: u16) -> ListenerInfo {
    ListenerInfo {
        name: Some(name.to_owned()),
        protocol: Some("Http".to_owned()),
        status: Some(status.to_owned()),
        hosts: Some("c2.redcell.test".to_owned()),
        host_bind: Some("127.0.0.1".to_owned()),
        host_rotation: Some("round-robin".to_owned()),
        port_bind: Some(port.to_string()),
        port_conn: Some(port.to_string()),
        headers: Some("X-Test: true".to_owned()),
        uris: Some("/".to_owned()),
        user_agent: Some("Mozilla/5.0".to_owned()),
        secure: Some("false".to_owned()),
        extra: BTreeMap::from([(
            "SuppressOpsecWarnings".to_owned(),
            serde_json::Value::String("true".to_owned()),
        )]),
        ..ListenerInfo::default()
    }
}
