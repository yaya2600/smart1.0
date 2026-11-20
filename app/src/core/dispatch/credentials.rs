//! 凭据写入命令（`credential.create`）。
//!
//! 对应旧 REST 的 `POST /credentials`：外部工具链（rnxc 等）把已经验证过的
//! 凭据回灌进来，落成 `kind = "credential"` 的 loot 记录。
//!
//! 单进程化之后没有 HTTP 路由、没有 API Key，操作员字段固定写成
//! [`LOCAL_ACTOR`]。凭据要满足 loot 表的 agent 外键，因此写入前先确保存在
//! 一条合成 agent（编号 `0x524E5843`，即 ASCII 的 "RNXC"）：它永远标记为
//! 在线，但不参与任何回连与心跳。

use red_cell_common::{AgentEncryptionInfo, AgentRecord};
use serde_json::{Map, Value, json};
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::{Database, LootRecord};
use zeroize::Zeroizing;

use super::loot::CREDENTIAL_KIND;
use super::{Core, LOCAL_ACTOR};

/// 合成 agent 的编号：ASCII "RNXC"（RedNetExec）。
///
/// 与旧 teamserver 的 [`IMPORT_AGENT_ID`] 保持一致，历史库里的凭据记录
/// 迁移进来后仍挂在同一个 agent 名下，前端不需要做数据合并。
const IMPORT_AGENT_ID: u32 = 0x524E_5843;

/// 合成 agent 伪装的 listener 名。
///
/// 该值只用于数据库列展示；合成 agent 没有真实 listener，也不会被调度。
const IMPORT_AGENT_LISTENER: &str = "import";

/// 回灌来源工具名，写进 metadata 的 `tool` 字段。
const IMPORT_TOOL: &str = "rednetexec";

/// 合成 agent 使用的 32 字节 AES-256 全零密钥长度。
///
/// 合成 agent 不会收发加密报文，密钥只用来满足数据库列的非空约束。
const IMPORT_AES_KEY_LEN: usize = 32;

/// 合成 agent 使用的 16 字节 AES-CTR IV 长度。
const IMPORT_AES_IV_LEN: usize = 16;

/// metadata 中允许由调用方提供的可选字段。
///
/// 顺序即写入顺序；已存在的同名键不会被覆盖（保留调用方原值）。
const OPTIONAL_METADATA_FIELDS: [&str; 5] = ["host", "protocol", "port", "domain", "secret_kind"];

/// `credential.create` 的分发实现。
///
/// 参数与旧 REST 请求体同形：`name`、`content` 必填，其余可选。
/// 返回体只保留旧响应的 JSON body，`201 CREATED` 状态码在单进程里没有意义。
pub(super) async fn create(core: &Core, params: &Value) -> Result<Value, ToolError> {
    ingest(&core.db, params).await
}

/// 真正的落库路径。
///
/// 与 [`create`] 拆开是为了让集成测试直接对着内存数据库跑，不必构造整个
/// [`Core`]（Core 会拉起监听器、健康监控与上传泵）。
async fn ingest(db: &Database, params: &Value) -> Result<Value, ToolError> {
    let record = build_import_credential(params)?;
    ensure_import_agent(db).await?;

    // 走统一的写入入口：采集内容一律落盘，库里只留路径；写盘失败时
    // 该入口会自动回退成内联存储，不会因为磁盘问题丢掉导入的凭据。
    let stored = smartlink_core::dispatch::insert_loot_record(db, record)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("写入凭据失败：{error}")))?;

    Ok(json!({
        "id": stored.id,
        "agent_id": format!("{IMPORT_AGENT_ID:08X}"),
        "name": stored.name,
        "captured_at": stored.captured_at,
    }))
}

/// 把工具参数翻译成待写入的 loot 记录。
///
/// 只做校验与字段拼装，不碰数据库；单测可以直接断言输出结构。
fn build_import_credential(params: &Value) -> Result<LootRecord, ToolError> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("缺少字符串参数 `name`"))?
        .trim();
    if name.is_empty() {
        return Err(ToolError::invalid("参数 `name` 不能为空"));
    }

    let content = params
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("缺少字符串参数 `content`"))?;
    if content.is_empty() {
        return Err(ToolError::invalid("参数 `content` 不能为空"));
    }

    let mut metadata = build_metadata(params)?;

    // 操作员与工具名由服务端决定，调用方同名键会被覆盖，避免伪造归属。
    metadata.insert("operator".to_owned(), Value::String(LOCAL_ACTOR.to_owned()));
    metadata.insert("tool".to_owned(), Value::String(IMPORT_TOOL.to_owned()));

    // 旧 REST 收了 `kind` 却没有落库；这里补写进 metadata，
    // 信息不丢，同时记录本身的 kind 仍固定为 credential。
    if let Some(kind) = optional_string(params, "kind") {
        metadata.entry("credential_kind".to_owned()).or_insert(Value::String(kind));
    }
    if let Some(port) = optional_port(params)? {
        metadata.entry("port".to_owned()).or_insert(Value::Number(u64::from(port).into()));
    }
    for key in OPTIONAL_METADATA_FIELDS {
        // port 已在上面按整数处理，这里跳过，防止被字符串版本覆盖。
        if key == "port" {
            continue;
        }
        if let Some(value) = optional_string(params, key) {
            metadata.entry(key.to_owned()).or_insert(Value::String(value));
        }
    }

    Ok(LootRecord {
        id: None,
        agent_id: IMPORT_AGENT_ID,
        kind: CREDENTIAL_KIND.to_owned(),
        name: name.to_owned(),
        file_path: None,
        // 与旧实现同口径：超出 i64 的极端长度夹到上限，不阻断写入。
        size_bytes: Some(i64::try_from(content.len()).unwrap_or(i64::MAX)),
        captured_at: smartlink_core::now_rfc3339(),
        data: Some(content.as_bytes().to_vec()),
        metadata: Some(Value::Object(metadata)),
        storage_path: None,
    })
}

/// 取调用方提供的 metadata 对象；缺省为空对象。
///
/// 旧实现遇到非对象会静默丢弃归属字段，导致记录没有 operator；这里改成
/// 明确报错，让调用方立刻发现参数形状不对。
fn build_metadata(params: &Value) -> Result<Map<String, Value>, ToolError> {
    match params.get("metadata") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(object)) => Ok(object.clone()),
        Some(_) => Err(ToolError::invalid("参数 `metadata` 必须是 JSON 对象")),
    }
}

/// 读取可选字符串参数：缺省、空串或纯空白都视为未提供。
fn optional_string(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// 读取可选端口号，同时接受 JSON 数字与数字字符串。
///
/// 端口是 TCP/UDP 的 16 位字段，超出范围直接报错，不做截断。
fn optional_port(params: &Value) -> Result<Option<u16>, ToolError> {
    let Some(value) = params.get("port") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let parsed =
        value.as_u64().or_else(|| value.as_str().and_then(|text| text.trim().parse::<u64>().ok()));
    match parsed {
        Some(number) => u16::try_from(number).map(Some).map_err(|_| {
            ToolError::invalid(format!("参数 `port` 超出端口范围（0-65535）：{number}"))
        }),
        None => Err(ToolError::invalid("参数 `port` 必须是整数")),
    }
}

/// 确保合成 agent 已存在。
///
/// 只创建一次：存在性检查放在写入前，避免每次回灌凭据都走一次 INSERT。
async fn ensure_import_agent(db: &Database) -> Result<(), ToolError> {
    let repository = db.agents();
    let exists = repository
        .exists(IMPORT_AGENT_ID)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("检查合成 agent 失败：{error}")))?;
    if exists {
        return Ok(());
    }

    repository
        .create_full(&import_agent_record(), IMPORT_AGENT_LISTENER, 0, false, false)
        .await
        .map_err(|error| ToolError::api("DB_ERROR", format!("创建合成 agent 失败：{error}")))
}

/// 合成 agent 的静态字段。
///
/// 所有取值照抄旧 teamserver 的 `ensure_import_agent`，保证历史界面文案
/// 与筛选口径不变；密钥全零，且明确标记为非 monotonic CTR。
fn import_agent_record() -> AgentRecord {
    AgentRecord {
        agent_id: IMPORT_AGENT_ID,
        active: true,
        reason: "import".to_owned(),
        note: "外部工具回灌凭据用的合成 agent；不参与回连。".to_owned(),
        encryption: AgentEncryptionInfo {
            aes_key: Zeroizing::new(vec![0u8; IMPORT_AES_KEY_LEN]),
            aes_iv: Zeroizing::new(vec![0u8; IMPORT_AES_IV_LEN]),
            monotonic_ctr: false,
        },
        hostname: "external-tooling".to_owned(),
        username: "rnxc".to_owned(),
        domain_name: "IMPORT".to_owned(),
        external_ip: "0.0.0.0".to_owned(),
        internal_ip: "0.0.0.0".to_owned(),
        process_name: IMPORT_TOOL.to_owned(),
        process_path: String::new(),
        base_address: 0,
        process_pid: 0,
        process_tid: 0,
        process_ppid: 0,
        process_arch: "x64".to_owned(),
        elevated: false,
        os_version: "external".to_owned(),
        os_build: 0,
        os_arch: "x64".to_owned(),
        sleep_delay: 0,
        sleep_jitter: 0,
        kill_date: None,
        working_hours: None,
        first_call_in: String::new(),
        last_call_in: String::new(),
        archon_magic: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use smartlink_core::database::LootFilter;

    /// 最小合法参数，测试里按需追加字段。
    fn base_params() -> Value {
        json!({ "name": "CORP\\\\jdoe", "content": "P@ssw0rd" })
    }

    /// 空 name 被拒绝。
    #[test]
    fn rejects_blank_name() {
        let mut params = base_params();
        params["name"] = json!("   ");
        let error = build_import_credential(&params).unwrap_err();
        assert!(error.message.contains("name"));
    }

    /// 空 content 被拒绝。
    #[test]
    fn rejects_empty_content() {
        let mut params = base_params();
        params["content"] = json!("");
        let error = build_import_credential(&params).unwrap_err();
        assert!(error.message.contains("content"));
    }

    /// 固定 agent 编号、裁剪首尾空白、字节数按原文计算。
    #[test]
    fn builds_record_with_fixed_agent_and_trimmed_name() {
        let record = build_import_credential(&base_params()).unwrap();
        assert_eq!(record.agent_id, IMPORT_AGENT_ID);
        assert_eq!(record.kind, CREDENTIAL_KIND);
        assert_eq!(record.name, "CORP\\\\jdoe");
        assert_eq!(record.size_bytes, Some(8));
        assert_eq!(record.data.as_deref(), Some("P@ssw0rd".as_bytes()));
        assert!(record.storage_path.is_none());
    }

    /// metadata 合并：自定义键保留，归属键被服务端覆盖，可选字段按需补齐。
    #[test]
    fn merges_metadata_and_stamps_operator() {
        let mut params = base_params();
        params["metadata"] = json!({ "operator": "spoofed", "custom": 7, "host": "10.0.0.5" });
        params["host"] = json!("192.168.1.10");
        params["protocol"] = json!("smb");
        params["port"] = json!(445);
        params["domain"] = json!("CORP");
        params["secret_kind"] = json!("password");
        params["kind"] = json!("ntlm-hash");

        let record = build_import_credential(&params).unwrap();
        let metadata = record.metadata.unwrap();
        assert_eq!(metadata["custom"], json!(7));
        assert_eq!(metadata["operator"], json!(LOCAL_ACTOR));
        assert_eq!(metadata["tool"], json!(IMPORT_TOOL));
        // 调用方已经给了 host，服务端不覆盖。
        assert_eq!(metadata["host"], json!("10.0.0.5"));
        assert_eq!(metadata["protocol"], json!("smb"));
        assert_eq!(metadata["port"], json!(445));
        assert_eq!(metadata["domain"], json!("CORP"));
        assert_eq!(metadata["secret_kind"], json!("password"));
        assert_eq!(metadata["credential_kind"], json!("ntlm-hash"));
    }

    /// 端口接受数字字符串，越界报错。
    #[test]
    fn parses_port_from_string_and_rejects_overflow() {
        let mut params = base_params();
        params["port"] = json!("8443");
        let record = build_import_credential(&params).unwrap();
        assert_eq!(record.metadata.unwrap()["port"], json!(8443));

        params["port"] = json!(70000);
        let error = build_import_credential(&params).unwrap_err();
        assert!(error.message.contains("port"));
    }

    /// metadata 不是对象时明确报错。
    #[test]
    fn rejects_non_object_metadata() {
        let mut params = base_params();
        params["metadata"] = json!([1, 2, 3]);
        let error = build_import_credential(&params).unwrap_err();
        assert!(error.message.contains("metadata"));
    }

    /// 端到端：内存库落库后能按 credential 过滤查到，且合成 agent 只建一次。
    #[tokio::test]
    async fn ingest_persists_credential_in_memory_db() {
        let db = Database::connect_in_memory().await.unwrap();
        let id = ingest(&db, &base_params()).await.unwrap()["id"].as_i64().unwrap();
        assert!(id > 0);

        let filter =
            LootFilter { kind_exact: Some(CREDENTIAL_KIND.to_owned()), ..LootFilter::default() };
        let records = db.loot().query_filtered(&filter, 10, 0).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].agent_id, IMPORT_AGENT_ID);
        // 导入的凭据同样落盘：库里只留路径，内容要能从磁盘读回来。
        assert!(records[0].data.is_none(), "凭据不应再内联进库");
        let first_path = records[0].storage_path.clone().expect("凭据应落盘并记录路径");
        assert_eq!(tokio::fs::read(&first_path).await.unwrap(), b"P@ssw0rd");

        // 第二次写入不应再创建合成 agent。
        ingest(&db, &base_params()).await.unwrap();
        assert!(db.agents().exists(IMPORT_AGENT_ID).await.unwrap());
        assert_eq!(db.loot().count_filtered(&filter).await.unwrap(), 2);

        // 收尾：把两次落盘的文件删掉，不给临时目录留垃圾。
        for record in db.loot().query_filtered(&filter, 10, 0).await.unwrap() {
            if let Some(path) = record.storage_path {
                let _ = tokio::fs::remove_file(path).await;
            }
        }
    }
}
