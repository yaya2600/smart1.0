//! 进程内运行期事件模型。
//!
//! [`AppEvent`] 取代旧的线协议消息信封，内部只携带强类型 `info`
//! 载荷与最小来源元数据 [`EventMeta`]，不再保存 `EventCode`。前端仍然依赖旧
//! Havoc JSON 形状（`{ Head: { Event, User, Time, OneTime }, Body: { SubEvent, Info } }`），
//! 因此这里只为 [`AppEvent`] 实现一份与旧线协议逐字段等价的
//! `Serialize`，序列化时按事件变体还原事件族与子事件编码。

use serde::{Serialize, Serializer};

use crate::operator::{
    AgentInfo, AgentResponseInfo, AgentTaskInfo, AgentUpdateInfo, BuildPayloadMessageInfo,
    CredentialsCode, DatabaseStatusInfo, EventCode, FlatInfo, GateCode, ListenerCode,
    ListenerErrorInfo, ListenerInfo, ListenerMarkInfo, NameInfo, SessionCode, TeamserverCode,
    TeamserverLogInfo,
};

/// 事件来源元数据：对应旧信封 `Head` 里除事件编码外的三个字段。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventMeta {
    /// 触发事件的用户或来源标签；空串序列化时省略 `User`。
    pub user: String,
    /// 事件时间戳（RFC3339 或旧协议时间文本）；空串序列化时省略 `Time`。
    pub timestamp: String,
    /// 旧协议一次性消息标记（新 agent 上线为 `"true"`）；空串序列化时省略 `OneTime`。
    pub one_time: String,
}

impl EventMeta {
    /// 构造没有任何来源字段的元数据（数据库状态、listener 等事件沿用旧空头部）。
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// 构造带用户与时间戳的元数据，`one_time` 留空。
    #[must_use]
    pub fn new(user: impl Into<String>, timestamp: impl Into<String>) -> Self {
        Self { user: user.into(), timestamp: timestamp.into(), one_time: String::new() }
    }

    /// 构造团队服务端（`teamserver`）发出的元数据。
    #[must_use]
    pub fn teamserver(timestamp: impl Into<String>) -> Self {
        Self::new("teamserver", timestamp)
    }

    /// 标记为旧协议的一次性消息（`OneTime = "true"`）。
    #[must_use]
    pub fn with_one_time(mut self) -> Self {
        self.one_time = "true".to_owned();
        self
    }
}

/// 带来源元数据的强类型事件载荷。
///
/// `meta` 只承载旧线协议兼容所需的来源字段，`info` 是各事件域原有的强类型
/// 结构；序列化时 `info` 原样写入 `Body.Info`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventPayload<T> {
    /// 事件来源元数据（用户、时间戳、一次性标记）。
    pub meta: EventMeta,
    /// 强类型事件载荷。
    pub info: T,
}

impl<T> EventPayload<T> {
    /// 用指定元数据包装强类型载荷。
    #[must_use]
    pub fn new(meta: EventMeta, info: T) -> Self {
        Self { meta, info }
    }

    /// 使用空元数据包装强类型载荷。
    #[must_use]
    pub fn plain(info: T) -> Self {
        Self { meta: EventMeta::empty(), info }
    }
}

/// 进程内事件总线上流转的所有事件。
///
/// 变体只覆盖服务端运行期实际产生的事件；事件族与子事件编码由序列化实现
/// 按变体还原，不再作为字段保存在枚举里。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppEvent {
    /// 新 agent 首次上线。
    AgentNew(Box<EventPayload<AgentInfo>>),
    /// 已有 agent 重新注册会话。
    AgentReregistered(Box<EventPayload<AgentInfo>>),
    /// agent 在线状态更新（`Alive` / `Dead`）。
    AgentUpdate(EventPayload<AgentUpdateInfo>),
    /// 操作台向 agent 下发任务。
    AgentTask(EventPayload<AgentTaskInfo>),
    /// agent 下线或删除。
    AgentRemove(EventPayload<FlatInfo>),
    /// agent 任务回执。
    AgentResponse(EventPayload<AgentResponseInfo>),
    /// 服务端运行日志。
    TeamserverLog(EventPayload<TeamserverLogInfo>),
    /// listener 创建。
    ListenerNew(EventPayload<ListenerInfo>),
    /// listener 配置更新。
    ListenerEdit(EventPayload<ListenerInfo>),
    /// listener 删除。
    ListenerRemove(EventPayload<NameInfo>),
    /// listener 启停标记（`Online` / `Offline`）。
    ListenerMark(EventPayload<ListenerMarkInfo>),
    /// listener 生命周期错误。
    ListenerError(EventPayload<ListenerErrorInfo>),
    /// 载荷构建控制台消息。
    BuildPayloadMessage(EventPayload<BuildPayloadMessageInfo>),
    /// 新增凭据记录。
    CredentialsAdd(EventPayload<FlatInfo>),
    /// 数据库探活连续失败、进入降级模式。
    DatabaseDegraded(EventPayload<DatabaseStatusInfo>),
    /// 数据库探活恢复。
    DatabaseRecovered(EventPayload<DatabaseStatusInfo>),
}

impl AppEvent {
    /// 返回事件携带的来源元数据。
    #[must_use]
    pub fn meta(&self) -> &EventMeta {
        match self {
            Self::AgentNew(payload) => &payload.meta,
            Self::AgentReregistered(payload) => &payload.meta,
            Self::AgentUpdate(payload) => &payload.meta,
            Self::AgentTask(payload) => &payload.meta,
            Self::AgentRemove(payload) => &payload.meta,
            Self::AgentResponse(payload) => &payload.meta,
            Self::TeamserverLog(payload) => &payload.meta,
            Self::ListenerNew(payload) => &payload.meta,
            Self::ListenerEdit(payload) => &payload.meta,
            Self::ListenerRemove(payload) => &payload.meta,
            Self::ListenerMark(payload) => &payload.meta,
            Self::ListenerError(payload) => &payload.meta,
            Self::BuildPayloadMessage(payload) => &payload.meta,
            Self::CredentialsAdd(payload) => &payload.meta,
            Self::DatabaseDegraded(payload) => &payload.meta,
            Self::DatabaseRecovered(payload) => &payload.meta,
        }
    }
}

/// 旧线协议信封头部（仅序列化使用，不保存于运行期事件中）。
#[derive(Serialize)]
struct WireHead<'a> {
    /// 旧协议事件族编码。
    #[serde(rename = "Event")]
    event: u32,
    /// 用户名，空串时沿用旧行为省略字段。
    #[serde(rename = "User", skip_serializing_if = "is_empty_str")]
    user: &'a str,
    /// 时间戳，沿用旧字段名 `Time` 并在空串时省略。
    #[serde(rename = "Time", skip_serializing_if = "is_empty_str")]
    timestamp: &'a str,
    /// 一次性标记，空串时省略。
    #[serde(rename = "OneTime", skip_serializing_if = "is_empty_str")]
    one_time: &'a str,
}

/// 旧线协议信封正文。
#[derive(Serialize)]
struct WireBody<'a, T> {
    /// 子事件编码。
    #[serde(rename = "SubEvent")]
    sub_event: u32,
    /// 强类型载荷，原样写入 `Info`。
    #[serde(rename = "Info")]
    info: &'a T,
}

/// 旧线协议信封整体形状。
#[derive(Serialize)]
struct WireEvent<'a, T> {
    /// 事件头。
    #[serde(rename = "Head")]
    head: WireHead<'a>,
    /// 事件体。
    #[serde(rename = "Body")]
    body: WireBody<'a, T>,
}

/// `skip_serializing_if` 辅助：判断借用的字符串是否为空。
fn is_empty_str(value: &&str) -> bool {
    value.is_empty()
}

/// 按旧信封形状序列化单条事件。
fn serialize_event<S, T>(
    serializer: S,
    meta: &EventMeta,
    event: EventCode,
    sub_event: u32,
    info: &T,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
    T: Serialize,
{
    WireEvent {
        head: WireHead {
            event: event.as_u32(),
            user: &meta.user,
            timestamp: &meta.timestamp,
            one_time: &meta.one_time,
        },
        body: WireBody { sub_event, info },
    }
    .serialize(serializer)
}

impl Serialize for AppEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::AgentNew(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Session,
                SessionCode::AgentNew.as_u32(),
                &payload.info,
            ),
            Self::AgentReregistered(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Session,
                SessionCode::AgentReregistered.as_u32(),
                &payload.info,
            ),
            Self::AgentUpdate(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Session,
                SessionCode::AgentUpdate.as_u32(),
                &payload.info,
            ),
            Self::AgentTask(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Session,
                SessionCode::AgentTask.as_u32(),
                &payload.info,
            ),
            Self::AgentRemove(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Session,
                SessionCode::AgentRemove.as_u32(),
                &payload.info,
            ),
            Self::AgentResponse(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Session,
                SessionCode::AgentResponse.as_u32(),
                &payload.info,
            ),
            Self::TeamserverLog(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Teamserver,
                TeamserverCode::Log.as_u32(),
                &payload.info,
            ),
            Self::ListenerNew(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Listener,
                ListenerCode::New.as_u32(),
                &payload.info,
            ),
            Self::ListenerEdit(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Listener,
                ListenerCode::Edit.as_u32(),
                &payload.info,
            ),
            Self::ListenerRemove(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Listener,
                ListenerCode::Remove.as_u32(),
                &payload.info,
            ),
            Self::ListenerMark(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Listener,
                ListenerCode::Mark.as_u32(),
                &payload.info,
            ),
            Self::ListenerError(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Listener,
                ListenerCode::Error.as_u32(),
                &payload.info,
            ),
            Self::BuildPayloadMessage(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Gate,
                GateCode::BuildPayload.as_u32(),
                &payload.info,
            ),
            Self::CredentialsAdd(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Credentials,
                CredentialsCode::Add.as_u32(),
                &payload.info,
            ),
            Self::DatabaseDegraded(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Teamserver,
                TeamserverCode::DatabaseDegraded.as_u32(),
                &payload.info,
            ),
            Self::DatabaseRecovered(payload) => serialize_event(
                serializer,
                &payload.meta,
                EventCode::Teamserver,
                TeamserverCode::DatabaseRecovered.as_u32(),
                &payload.info,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::{AppEvent, EventMeta, EventPayload};
    use crate::operator::{
        AgentInfo, AgentResponseInfo, AgentTaskInfo, AgentUpdateInfo, BuildPayloadMessageInfo,
        DatabaseStatusInfo, FlatInfo, ListenerErrorInfo, ListenerInfo, ListenerMarkInfo, NameInfo,
        TeamserverLogInfo,
    };

    #[test]
    fn session_events_serialize_to_legacy_wire_shape() {
        let update = AppEvent::AgentUpdate(EventPayload::new(
            EventMeta::teamserver("2026-03-09T18:46:00Z"),
            AgentUpdateInfo { agent_id: "00000001".to_owned(), marked: "Dead".to_owned() },
        ));
        assert_eq!(
            serde_json::to_value(&update).expect("序列化"),
            json!({
                "Head": { "Event": 0x7, "User": "teamserver", "Time": "2026-03-09T18:46:00Z" },
                "Body": { "SubEvent": 0x5, "Info": { "AgentID": "00000001", "Marked": "Dead" } }
            })
        );

        let response = AppEvent::AgentResponse(EventPayload::new(
            EventMeta::teamserver("2026-03-09T18:46:01Z"),
            AgentResponseInfo {
                demon_id: "00000001".to_owned(),
                command_id: "7".to_owned(),
                output: "aGVsbG8=".to_owned(),
                command_line: Some("whoami".to_owned()),
                extra: BTreeMap::from([("TaskID".to_owned(), json!("T-1"))]),
            },
        ));
        assert_eq!(
            serde_json::to_value(&response).expect("序列化"),
            json!({
                "Head": { "Event": 0x7, "User": "teamserver", "Time": "2026-03-09T18:46:01Z" },
                "Body": {
                    "SubEvent": 0x4,
                    "Info": {
                        "DemonID": "00000001",
                        "CommandID": "7",
                        "Output": "aGVsbG8=",
                        "CommandLine": "whoami",
                        "TaskID": "T-1"
                    }
                }
            })
        );

        let remove = AppEvent::AgentRemove(EventPayload::new(
            EventMeta::new("operator", "2026-03-09T18:46:02Z"),
            FlatInfo { fields: BTreeMap::from([("AgentID".to_owned(), json!("00000001"))]) },
        ));
        assert_eq!(
            serde_json::to_value(&remove).expect("序列化"),
            json!({
                "Head": { "Event": 0x7, "User": "operator", "Time": "2026-03-09T18:46:02Z" },
                "Body": { "SubEvent": 0x2, "Info": { "AgentID": "00000001" } }
            })
        );

        let task = AppEvent::AgentTask(EventPayload::new(
            EventMeta::new("operator", "2026-03-09T18:46:03Z"),
            AgentTaskInfo {
                task_id: "T-1".to_owned(),
                command_line: "whoami".to_owned(),
                demon_id: "00000001".to_owned(),
                command_id: "7".to_owned(),
                ..AgentTaskInfo::default()
            },
        ));
        assert_eq!(
            serde_json::to_value(&task).expect("序列化"),
            json!({
                "Head": { "Event": 0x7, "User": "operator", "Time": "2026-03-09T18:46:03Z" },
                "Body": {
                    "SubEvent": 0x3,
                    "Info": {
                        "TaskID": "T-1",
                        "CommandLine": "whoami",
                        "DemonID": "00000001",
                        "CommandID": "7"
                    }
                }
            })
        );
    }

    #[test]
    fn agent_new_and_reregistered_keep_one_time_flag() {
        let info = AgentInfo { name_id: "11121314".to_owned(), ..Default::default() };
        let payload = || {
            EventPayload::new(
                EventMeta::teamserver("2026-03-09T18:46:00Z").with_one_time(),
                info.clone(),
            )
        };

        let new_event = AppEvent::AgentNew(Box::new(payload()));
        let value = serde_json::to_value(&new_event).expect("序列化");
        assert_eq!(
            value["Head"],
            json!({
                "Event": 0x7,
                "User": "teamserver",
                "Time": "2026-03-09T18:46:00Z",
                "OneTime": "true"
            })
        );
        assert_eq!(value["Body"]["SubEvent"], json!(0x1));
        assert_eq!(value["Body"]["Info"]["NameID"], json!("11121314"));
        assert!(value["Body"]["Info"].get("Note").is_none(), "空的 Note 字段必须按旧协议省略");

        let reregistered = AppEvent::AgentReregistered(Box::new(payload()));
        let value = serde_json::to_value(&reregistered).expect("序列化");
        assert_eq!(value["Head"]["Event"], json!(0x7));
        assert_eq!(value["Body"]["SubEvent"], json!(0x6));
        assert_eq!(value["Head"]["OneTime"], json!("true"));
    }

    #[test]
    fn listener_events_serialize_to_legacy_wire_shape() {
        let listener = ListenerInfo {
            name: Some("http".to_owned()),
            protocol: Some("Http".to_owned()),
            ..Default::default()
        };
        let new_event = AppEvent::ListenerNew(EventPayload::new(
            EventMeta::new("operator", ""),
            listener.clone(),
        ));
        // Time 为空串时沿用旧协议省略该字段。
        assert_eq!(
            serde_json::to_value(&new_event).expect("序列化"),
            json!({
                "Head": { "Event": 0x2, "User": "operator" },
                "Body": { "SubEvent": 0x1, "Info": { "Name": "http", "Protocol": "Http" } }
            })
        );

        let edit =
            AppEvent::ListenerEdit(EventPayload::new(EventMeta::new("operator", ""), listener));
        assert_eq!(serde_json::to_value(&edit).expect("序列化")["Body"]["SubEvent"], json!(0x2));

        let remove = AppEvent::ListenerRemove(EventPayload::new(
            EventMeta::new("operator", ""),
            NameInfo { name: "http".to_owned() },
        ));
        assert_eq!(
            serde_json::to_value(&remove).expect("序列化"),
            json!({
                "Head": { "Event": 0x2, "User": "operator" },
                "Body": { "SubEvent": 0x3, "Info": { "Name": "http" } }
            })
        );

        let mark = AppEvent::ListenerMark(EventPayload::new(
            EventMeta::new("operator", ""),
            ListenerMarkInfo { name: "http".to_owned(), mark: "Online".to_owned() },
        ));
        assert_eq!(
            serde_json::to_value(&mark).expect("序列化"),
            json!({
                "Head": { "Event": 0x2, "User": "operator" },
                "Body": { "SubEvent": 0x4, "Info": { "Name": "http", "Mark": "Online" } }
            })
        );

        let error = AppEvent::ListenerError(EventPayload::new(
            EventMeta::new("operator", ""),
            ListenerErrorInfo { error: "bind failed".to_owned(), name: "http".to_owned() },
        ));
        assert_eq!(
            serde_json::to_value(&error).expect("序列化"),
            json!({
                "Head": { "Event": 0x2, "User": "operator" },
                "Body": { "SubEvent": 0x5, "Info": { "Error": "bind failed", "Name": "http" } }
            })
        );
    }

    #[test]
    fn payload_log_and_credentials_events_serialize_to_legacy_wire_shape() {
        let build = BuildPayloadMessageInfo {
            message_type: "done".to_owned(),
            message: "job-1".to_owned(),
        };
        let build_event = AppEvent::BuildPayloadMessage(EventPayload::new(
            EventMeta::new("payload", "1700000000"),
            build,
        ));
        assert_eq!(
            serde_json::to_value(&build_event).expect("序列化"),
            json!({
                "Head": { "Event": 0x5, "User": "payload", "Time": "1700000000" },
                "Body": { "SubEvent": 0x2, "Info": { "MessageType": "done", "Message": "job-1" } }
            })
        );

        let log = AppEvent::TeamserverLog(EventPayload::new(
            EventMeta::new("teamserver", "12345"),
            TeamserverLogInfo { text: "started".to_owned() },
        ));
        assert_eq!(
            serde_json::to_value(&log).expect("序列化"),
            json!({
                "Head": { "Event": 0x10, "User": "teamserver", "Time": "12345" },
                "Body": { "SubEvent": 0x1, "Info": { "Text": "started" } }
            })
        );

        let credentials = AppEvent::CredentialsAdd(EventPayload::new(
            EventMeta::teamserver("1700000000"),
            FlatInfo { fields: BTreeMap::from([("Username".to_owned(), json!("neo"))]) },
        ));
        assert_eq!(
            serde_json::to_value(&credentials).expect("序列化"),
            json!({
                "Head": { "Event": 0x3, "User": "teamserver", "Time": "1700000000" },
                "Body": { "SubEvent": 0x1, "Info": { "Username": "neo" } }
            })
        );
    }

    #[test]
    fn database_events_use_teamserver_family_with_empty_head_fields_omitted() {
        let status = DatabaseStatusInfo {
            message: "database connectivity restored".to_owned(),
            consecutive_failures: 0,
        };
        let value = serde_json::to_value(AppEvent::DatabaseRecovered(EventPayload::plain(status)))
            .expect("序列化");
        assert_eq!(
            value,
            json!({
                "Head": { "Event": 0x10 },
                "Body": {
                    "SubEvent": 0x4,
                    "Info": { "Message": "database connectivity restored", "ConsecutiveFailures": 0 }
                }
            })
        );

        let degraded = AppEvent::DatabaseDegraded(EventPayload::plain(DatabaseStatusInfo {
            message: "failed".to_owned(),
            consecutive_failures: 3,
        }));
        assert_eq!(
            serde_json::to_value(&degraded).expect("序列化"),
            json!({
                "Head": { "Event": 0x10 },
                "Body": {
                    "SubEvent": 0x3,
                    "Info": { "Message": "failed", "ConsecutiveFailures": 3 }
                }
            })
        );
    }

    #[test]
    fn event_meta_accessor_matches_payload_meta() {
        let event = AppEvent::TeamserverLog(EventPayload::new(
            EventMeta::new("alice", "99"),
            TeamserverLogInfo { text: "hi".to_owned() },
        ));
        assert_eq!(event.meta().user, "alice");
        assert_eq!(event.meta().timestamp, "99");
        assert!(event.meta().one_time.is_empty());
    }
}
