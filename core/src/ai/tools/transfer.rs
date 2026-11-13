//! `file_transfer`：上传与下载。
//!
//! 迁入单进程形态后不再经进程内 REST：上传把 base64 正文装进
//! [`CoreCommand::AgentUpload`]，下载把目标路径装进
//! [`CoreCommand::AgentDownload`]，轮询任务状态与读取 loot 字节的语义保持原样。
//!
//! 下载产物优先落盘：先写 `.part` 再改名，避免中断留下半截文件；只有小于
//! 内联阈值时才回填 base64，防止大文件把模型上下文撑爆。

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::super::types::{ToolError, ToolOutcome};
use super::runtime::{CoreCommand, CoreDispatch};
use super::{
    Args, DEFAULT_INLINE_MAX_BYTES, DEFAULT_TRANSFER_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS,
    MAX_UPLOAD_BYTES, POLL_INTERVAL_MS,
};

/// 上传方向关键字。
const DIRECTION_UPLOAD: &str = "upload";
/// 下载方向关键字。
const DIRECTION_DOWNLOAD: &str = "download";

/// 执行一次文件传输。
pub async fn run(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;
    let direction = reader.required_str("direction")?;
    let remote_path = reader.required_str("remote_path")?;
    let timeout = reader
        .optional_u64("timeout", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TRANSFER_TIMEOUT_SECS);

    match direction {
        DIRECTION_UPLOAD => upload(core, &reader, &agent, remote_path, timeout).await,
        DIRECTION_DOWNLOAD => download(core, &reader, &agent, remote_path, timeout).await,
        other => {
            Err(ToolError::invalid(format!("direction 只能是 upload 或 download，收到 {other:?}")))
        }
    }
}

/// 上传：内容优先取 `content_base64`，否则读 `local_path`。
async fn upload(
    core: &dyn CoreDispatch,
    reader: &Args<'_>,
    agent: &str,
    remote_path: &str,
    timeout: u64,
) -> Result<ToolOutcome, ToolError> {
    let limit = reader.optional_u64("max_bytes", 1, u64::MAX)?.unwrap_or(MAX_UPLOAD_BYTES);

    // 已给 base64 时保留原串，省掉一次「解码再编码」的内存往返；
    // 只有从本地文件读入才编码一次。两条路径都要先拿到真实字节数做上限检查。
    let (size_bytes, content_base64) =
        if let Some(encoded) = reader.optional_str("content_base64")? {
            let decoded = BASE64
                .decode(encoded)
                .map_err(|e| ToolError::invalid(format!("content_base64 不是合法 base64：{e}")))?;
            (decoded.len(), encoded.to_owned())
        } else {
            let local = reader
                .optional_str("local_path")?
                .ok_or_else(|| ToolError::invalid("upload 需要 local_path 或 content_base64"))?;
            let bytes = tokio::fs::read(local)
                .await
                .map_err(|e| ToolError::invalid(format!("读取 {local} 失败：{e}")))?;
            let size = bytes.len();
            (size, BASE64.encode(&bytes))
        };

    if size_bytes as u64 > limit {
        return Err(ToolError::invalid(format!("文件 {size_bytes} 字节，超过上限 {limit} 字节")));
    }

    let queued = core
        .dispatch(CoreCommand::AgentUpload {
            agent_id: agent.to_owned(),
            remote_path: remote_path.to_owned(),
            content_base64,
        })
        .await?;

    let task_id = queued.get("task_id").and_then(Value::as_str).unwrap_or_default().to_owned();
    let completed = wait_for_task(core, agent, &task_id, timeout).await;

    Ok(ToolOutcome::text(json!({
        "agent": agent,
        "direction": DIRECTION_UPLOAD,
        "remote_path": remote_path,
        "size_bytes": size_bytes,
        "task_id": task_id,
        "queued_jobs": queued.get("queued_jobs").cloned().unwrap_or(Value::Null),
        "completed": completed,
    })))
}

/// 下载：等 agent 回传 loot，再落盘或内联。
async fn download(
    core: &dyn CoreDispatch,
    reader: &Args<'_>,
    agent: &str,
    remote_path: &str,
    timeout: u64,
) -> Result<ToolOutcome, ToolError> {
    let local_path = reader.optional_str("local_path")?.map(str::to_owned);
    let max_bytes =
        reader.optional_u64("max_bytes", 1, u64::MAX)?.unwrap_or(DEFAULT_INLINE_MAX_BYTES);

    let queued = core
        .dispatch(CoreCommand::AgentDownload {
            agent_id: agent.to_owned(),
            remote_path: remote_path.to_owned(),
        })
        .await?;
    let task_id = queued
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::api("INVALID_TASK_RESPONSE", "下载响应缺少 task_id"))?
        .to_owned();

    let loot = wait_for_download_loot(core, agent, &task_id, timeout).await?;
    let loot_id = loot
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ToolError::api("INVALID_LOOT_RESPONSE", "下载 loot 缺少 id"))?;
    let bytes = core.read_loot(loot_id).await?;

    let mut payload = json!({
        "agent": agent,
        "direction": DIRECTION_DOWNLOAD,
        "remote_path": remote_path,
        "task_id": task_id,
        "loot_id": loot_id,
        "size_bytes": bytes.len(),
    });

    if let Some(path) = local_path {
        let target = PathBuf::from(&path);
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                ToolError::invalid(format!("创建目录 {} 失败：{e}", parent.display()))
            })?;
        }
        // 先写 `.part` 再改名，避免中断留下半截文件。
        let temporary = part_path(&target);
        tokio::fs::write(&temporary, &bytes)
            .await
            .map_err(|e| ToolError::invalid(format!("写入 {} 失败：{e}", temporary.display())))?;
        tokio::fs::rename(&temporary, &target)
            .await
            .map_err(|e| ToolError::invalid(format!("重命名 {} 失败：{e}", target.display())))?;
        payload["local_path"] = json!(target.to_string_lossy());
        payload["inline"] = json!(false);
    } else if bytes.len() as u64 <= max_bytes {
        payload["inline"] = json!(true);
        payload["content_base64"] = json!(BASE64.encode(&bytes));
    } else {
        payload["inline"] = json!(false);
        payload["note"] = json!(format!(
            "文件 {} 字节超过内联阈值 {max_bytes}，请传 local_path 落盘",
            bytes.len()
        ));
    }

    Ok(ToolOutcome::text(payload))
}

/// 给落盘路径加 `.part` 后缀。
fn part_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// 等任务至少被 agent 响应过；超时返回 `false`，不当作失败。
async fn wait_for_task(core: &dyn CoreDispatch, agent: &str, task_id: &str, timeout: u64) -> bool {
    if task_id.is_empty() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let status = core
            .dispatch(CoreCommand::AgentTaskStatus {
                agent_id: agent.to_owned(),
                task_id: task_id.to_owned(),
            })
            .await;
        if let Ok(status) = status {
            let lifecycle = status.get("lifecycle").and_then(Value::as_str).unwrap_or_default();
            if lifecycle == "responses_present" {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// 轮询 loot，按 `task_id` 找下载产物。
async fn wait_for_download_loot(
    core: &dyn CoreDispatch,
    agent: &str,
    task_id: &str,
    timeout: u64,
) -> Result<Value, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let page = core
            .dispatch(CoreCommand::LootList {
                kind: "download".to_owned(),
                agent_id: agent.to_owned(),
                limit: 50,
            })
            .await?;
        if let Some(items) = page.get("items").and_then(Value::as_array)
            && let Some(found) = items
                .iter()
                .find(|item| item.get("task_id").and_then(Value::as_str) == Some(task_id))
        {
            return Ok(found.clone());
        }
        if Instant::now() >= deadline {
            return Err(ToolError::timeout(format!(
                "等待下载 loot 超时（{timeout} 秒）；目标可能仍在传输"
            )));
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::runtime::DispatchFuture;
    use super::*;

    /// 脚本化核心替身：按序回放 `dispatch` 应答，并记录命令与 loot 读取。
    ///
    /// 用它锁定三件事：上传正文原样下发、下载按 `task_id` 找 loot 后取原始字节、
    /// 参数非法时不产生任何下发。
    struct ScriptedCore {
        /// 待回放的 `dispatch` 应答；用完了会 panic，说明工具多发了一条命令。
        replies: Mutex<VecDeque<Value>>,
        /// 按调用顺序记录收到的命令。
        seen: Mutex<Vec<CoreCommand>>,
        /// 按调用顺序记录读取过的 loot ID。
        loot_reads: Mutex<Vec<i64>>,
        /// `read_loot` 固定返回的原始字节。
        loot: Vec<u8>,
    }

    impl ScriptedCore {
        /// 按给定应答序列构造替身。
        fn new(replies: Vec<Value>, loot: Vec<u8>) -> Self {
            Self {
                replies: Mutex::new(replies.into()),
                seen: Mutex::new(Vec::new()),
                loot_reads: Mutex::new(Vec::new()),
                loot,
            }
        }

        /// 取走已记录的命令。
        fn take_seen(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
        }

        /// 取走已记录的 loot 读取。
        fn take_loot_reads(&self) -> Vec<i64> {
            std::mem::take(&mut *self.loot_reads.lock().expect("loot 记录锁未中毒"))
        }
    }

    impl CoreDispatch for ScriptedCore {
        fn dispatch<'a>(
            &'a self,
            command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            self.seen.lock().expect("命令记录锁未中毒").push(command);
            let reply = self
                .replies
                .lock()
                .expect("应答队列锁未中毒")
                .pop_front()
                .expect("脚本未提供足够应答");
            Box::pin(async move { Ok(reply) })
        }

        fn read_loot<'a>(&'a self, loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            self.loot_reads.lock().expect("loot 记录锁未中毒").push(loot_id);
            let loot = self.loot.clone();
            Box::pin(async move { Ok(loot) })
        }
    }

    /// 上传直接把 base64 正文下发，再轮询到 `responses_present`。
    #[tokio::test]
    async fn upload_dispatches_base64_and_waits_for_task() {
        let core = ScriptedCore::new(
            vec![
                json!({ "task_id": "t-1", "queued_jobs": 3 }),
                json!({ "lifecycle": "responses_present" }),
            ],
            Vec::new(),
        );

        let outcome = run(
            &core,
            &json!({
                "agent": "06CD91F6",
                "direction": "upload",
                "remote_path": "C:\\tmp\\a.txt",
                "content_base64": "aGVsbG8=",
            }),
        )
        .await
        .expect("上传成功");

        assert_eq!(
            core.take_seen(),
            vec![
                CoreCommand::AgentUpload {
                    agent_id: "06CD91F6".to_owned(),
                    remote_path: "C:\\tmp\\a.txt".to_owned(),
                    content_base64: "aGVsbG8=".to_owned(),
                },
                CoreCommand::AgentTaskStatus {
                    agent_id: "06CD91F6".to_owned(),
                    task_id: "t-1".to_owned(),
                },
            ]
        );
        assert_eq!(outcome.structured["size_bytes"], 5);
        assert_eq!(outcome.structured["completed"], true);
        assert_eq!(outcome.structured["queued_jobs"], 3);
    }

    /// 同时给两种来源时 `content_base64` 优先，不去碰本地文件。
    #[tokio::test]
    async fn upload_prefers_inline_content_over_local_path() {
        // 不给 task_id，避免为这条用例再准备一条轮询应答。
        let core = ScriptedCore::new(vec![json!({})], Vec::new());

        run(
            &core,
            &json!({
                "agent": "06CD91F6",
                "direction": "upload",
                "remote_path": "a.txt",
                "content_base64": "aGk=",
                "local_path": "Z:\\不存在的路径\\never.bin",
            }),
        )
        .await
        .expect("上传成功");

        match &core.take_seen()[0] {
            CoreCommand::AgentUpload { content_base64, .. } => {
                assert_eq!(content_base64, "aGk=");
            }
            other => panic!("期望 AgentUpload，实际 {other:?}"),
        }
    }

    /// 超限文件在派发前拦下，不浪费一次 agent 往返。
    #[tokio::test]
    async fn upload_rejects_oversize_before_dispatch() {
        let core = ScriptedCore::new(Vec::new(), Vec::new());

        let error = run(
            &core,
            &json!({
                "agent": "06CD91F6",
                "direction": "upload",
                "remote_path": "a.txt",
                "content_base64": "aGVsbG8=",
                "max_bytes": 4,
            }),
        )
        .await
        .expect_err("应拒绝");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty(), "不应派发任何命令");
    }

    /// 上传应答没有 task_id 时无法轮询，直接报未完成。
    #[tokio::test]
    async fn upload_without_task_id_reports_not_completed() {
        let core = ScriptedCore::new(vec![json!({})], Vec::new());

        let outcome = run(
            &core,
            &json!({
                "agent": "06CD91F6",
                "direction": "upload",
                "remote_path": "a.txt",
                "content_base64": "aGk=",
            }),
        )
        .await
        .expect("上传成功");

        assert_eq!(outcome.structured["completed"], false);
        assert_eq!(core.take_seen().len(), 1, "没有 task_id 就不该再发轮询");
    }

    /// 下载先派发、再按 task_id 找 loot，最后取原始字节并内联。
    #[tokio::test]
    async fn download_reads_loot_and_inlines_when_small() {
        let core = ScriptedCore::new(
            vec![json!({ "task_id": "d-1" }), json!({ "items": [{ "id": 7, "task_id": "d-1" }] })],
            b"hello".to_vec(),
        );

        let outcome = run(
            &core,
            &json!({ "agent": "06CD91F6", "direction": "download", "remote_path": "/tmp/x" }),
        )
        .await
        .expect("下载成功");

        assert_eq!(
            core.take_seen(),
            vec![
                CoreCommand::AgentDownload {
                    agent_id: "06CD91F6".to_owned(),
                    remote_path: "/tmp/x".to_owned(),
                },
                CoreCommand::LootList {
                    kind: "download".to_owned(),
                    agent_id: "06CD91F6".to_owned(),
                    limit: 50,
                },
            ]
        );
        assert_eq!(core.take_loot_reads(), vec![7]);
        assert_eq!(outcome.structured["size_bytes"], 5);
        assert_eq!(outcome.structured["inline"], true);
        assert_eq!(outcome.structured["content_base64"], "aGVsbG8=");
    }

    /// 指定 local_path 时先写 `.part` 再改名，返回落盘路径且不内联。
    #[tokio::test]
    async fn download_writes_local_file_atomically() {
        let directory = tempfile::tempdir().expect("创建临时目录");
        let target = directory.path().join("sub").join("out.bin");
        let core = ScriptedCore::new(
            vec![json!({ "task_id": "d-2" }), json!({ "items": [{ "id": 9, "task_id": "d-2" }] })],
            b"payload".to_vec(),
        );

        let outcome = run(
            &core,
            &json!({
                "agent": "06CD91F6",
                "direction": "download",
                "remote_path": "/tmp/y",
                "local_path": target.to_string_lossy(),
            }),
        )
        .await
        .expect("下载成功");

        assert_eq!(std::fs::read(&target).expect("读取落盘文件"), b"payload");
        assert_eq!(outcome.structured["inline"], false);
        assert_eq!(outcome.structured["local_path"], json!(target.to_string_lossy()));
        let leftover = part_path(&target);
        assert!(!leftover.exists(), "临时文件应已改名，不能残留");
    }

    /// 超过内联阈值又没有落盘路径时只给提示，不把大文件塞回模型。
    #[tokio::test]
    async fn download_over_threshold_omits_content() {
        let core = ScriptedCore::new(
            vec![json!({ "task_id": "d-3" }), json!({ "items": [{ "id": 11, "task_id": "d-3" }] })],
            b"hello".to_vec(),
        );

        let outcome = run(
            &core,
            &json!({
                "agent": "06CD91F6",
                "direction": "download",
                "remote_path": "/tmp/z",
                "max_bytes": 2,
            }),
        )
        .await
        .expect("下载成功");

        assert_eq!(outcome.structured["inline"], false);
        assert!(outcome.structured.get("content_base64").is_none());
        let note = outcome.structured["note"].as_str().expect("应有提示");
        assert!(note.contains("超过内联阈值"), "实际提示：{note}");
    }

    /// 下载应答缺 task_id 属于协议错误，且不能触发 loot 读取。
    #[tokio::test]
    async fn download_without_task_id_is_rejected() {
        let core = ScriptedCore::new(vec![json!({})], Vec::new());

        let error = run(
            &core,
            &json!({ "agent": "06CD91F6", "direction": "download", "remote_path": "/tmp/x" }),
        )
        .await
        .expect_err("应拒绝");

        assert_eq!(error.code, "INVALID_TASK_RESPONSE");
        assert!(core.take_loot_reads().is_empty());
    }

    /// 方向非法时报参数错误，不发任何命令。
    #[tokio::test]
    async fn unknown_direction_is_rejected() {
        let core = ScriptedCore::new(Vec::new(), Vec::new());

        let error = run(
            &core,
            &json!({ "agent": "06CD91F6", "direction": "move", "remote_path": "/tmp/x" }),
        )
        .await
        .expect_err("应拒绝");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }
}
