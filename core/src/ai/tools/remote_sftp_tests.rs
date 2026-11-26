use std::sync::Mutex;

use serde_json::json;

use super::super::runtime::DispatchFuture;
use super::*;

/// 脚本化核心替身：固定回放一条应答并记录收到的命令，不碰数据库、不发网络请求。
struct ScriptedCore {
    /// 固定应答；`Err` 用于验证错误码原样透传。
    reply: Result<Value, ToolError>,
    /// 按调用顺序记录的命令。
    seen: Mutex<Vec<CoreCommand>>,
}

impl ScriptedCore {
    /// 构造一个固定应答的替身。
    fn new(reply: Result<Value, ToolError>) -> Self {
        Self { reply, seen: Mutex::new(Vec::new()) }
    }

    /// 取走已记录的命令，供断言使用。
    fn take_seen(&self) -> Vec<CoreCommand> {
        std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
    }
}

impl CoreDispatch for ScriptedCore {
    fn dispatch<'a>(
        &'a self,
        command: CoreCommand,
    ) -> DispatchFuture<'a, Result<Value, ToolError>> {
        self.seen.lock().expect("命令记录锁未中毒").push(command);
        let reply = self.reply.clone();
        Box::pin(async move { reply })
    }

    fn read_loot<'a>(&'a self, _loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
        Box::pin(async { Err(ToolError::not_found("SFTP 工具不读 loot")) })
    }
}

/// 取出唯一一条会话命令的命令名与参数。
fn one_command(core: &ScriptedCore) -> (String, Value) {
    match core.take_seen().as_slice() {
        [CoreCommand::SessionCommand { command, params }] => (command.clone(), params.clone()),
        other => panic!("应恰好一条会话命令：{other:?}"),
    }
}

/// list / mkdir / remove / rename 四条命令名与参数形状逐一对上。
#[tokio::test]
async fn simple_actions_dispatch_expected_commands() {
    let core = ScriptedCore::new(Ok(json!({ "entries": [] })));
    run_list(&core, &json!({ "sessionId": 3, "path": "/tmp" }), 4096).await.expect("列目录成功");
    let (command, params) = one_command(&core);
    assert_eq!(command, COMMAND_LIST);
    assert_eq!(params["sessionId"], 3);
    assert_eq!(params["path"], "/tmp");

    let core = ScriptedCore::new(Ok(json!({})));
    run_mkdir(&core, &json!({ "sessionId": 4, "path": "/tmp/a" })).await.expect("建目录成功");
    assert_eq!(one_command(&core).0, COMMAND_MKDIR);

    let core = ScriptedCore::new(Ok(json!({})));
    run_remove(&core, &json!({ "sessionId": 5, "path": "/tmp/a", "isDir": true }))
        .await
        .expect("删除成功");
    let (command, params) = one_command(&core);
    assert_eq!(command, COMMAND_REMOVE);
    assert_eq!(params["isDir"], true);

    let core = ScriptedCore::new(Ok(json!({})));
    run_rename(&core, &json!({ "sessionId": 6, "from": "/a", "to": "/b" }))
        .await
        .expect("重命名成功");
    let (command, params) = one_command(&core);
    assert_eq!(command, COMMAND_RENAME);
    assert_eq!(params["from"], "/a");
    assert_eq!(params["to"], "/b");
}

/// read 把派发层的 base64 / bytes / offset 带回来，并按预算裁剪文本预览。
#[tokio::test]
async fn read_truncates_text_preview_and_keeps_base64() {
    let raw = "abcdefghij";
    let core = ScriptedCore::new(Ok(json!({
        "path": "/a.txt",
        "offset": 0,
        "bytes": raw.len(),
        "dataBase64": BASE64.encode(raw.as_bytes()),
        "text": raw,
        "truncated": false,
    })));

    let outcome =
        run_read(&core, &json!({ "sessionId": 2, "path": "/a.txt" }), 4).await.expect("读取成功");

    assert_eq!(outcome.structured["text"], "abcd");
    assert_eq!(outcome.structured["truncated"], true, "预览被裁也算截断");
    assert_eq!(outcome.structured["bytes"], 10);
    assert_eq!(outcome.structured["dataBase64"], BASE64.encode(raw.as_bytes()));
    assert_eq!(outcome.structured["sessionId"], 2);
    assert_eq!(outcome.structured["source"], "adhoc");
    let (command, params) = one_command(&core);
    assert_eq!(command, COMMAND_READ);
    assert_eq!(params["len"], MAX_LEN);
    assert_eq!(params["offset"], 0);
}

/// write 的明文 `text` 在工具层转成 base64，缺省 offset=0 / truncate=false。
#[tokio::test]
async fn write_text_becomes_base64() {
    let core = ScriptedCore::new(Ok(json!({ "bytes": 5 })));
    run_write(&core, &json!({ "sessionId": 7, "path": "/a.txt", "text": "hello" }))
        .await
        .expect("写入成功");

    let (command, params) = one_command(&core);
    assert_eq!(command, COMMAND_WRITE);
    assert_eq!(params["dataBase64"], BASE64.encode(b"hello"));
    assert_eq!(params["offset"], 0);
    assert_eq!(params["truncate"], false);
    assert_eq!(core.take_seen().len(), 0, "命令已被 one_command 取走");
}

/// write 同时给 text 与 dataBase64 直接报错，且不下发命令。
#[tokio::test]
async fn write_rejects_text_and_base64_together() {
    let core = ScriptedCore::new(Ok(json!({})));
    let error = run_write(
        &core,
        &json!({ "sessionId": 1, "path": "/a", "text": "x", "dataBase64": "eA==" }),
    )
    .await
    .expect_err("应报参数错误");
    assert!(error.message.contains("二选一"), "实际：{}", error.message);
    assert!(core.take_seen().is_empty());
}

/// write 两者都不给报错，不下发命令。
#[tokio::test]
async fn write_requires_one_content_input() {
    let core = ScriptedCore::new(Ok(json!({})));
    let error =
        run_write(&core, &json!({ "sessionId": 1, "path": "/a" })).await.expect_err("应报参数错误");
    assert!(error.message.contains("必须给出"), "实际：{}", error.message);
    assert!(core.take_seen().is_empty());
}

/// write 的 base64 形状错误在工具层挡掉。
#[tokio::test]
async fn write_rejects_invalid_base64() {
    let core = ScriptedCore::new(Ok(json!({})));
    let error = run_write(&core, &json!({ "sessionId": 1, "path": "/a", "dataBase64": "!!!" }))
        .await
        .expect_err("应报参数错误");
    assert!(error.message.contains("不是合法 base64"), "实际：{}", error.message);
    assert!(core.take_seen().is_empty());
}

/// write 单块超过 256 KiB 直接报 `SFTP_TOO_LARGE`，不静默截断、不下发命令。
#[tokio::test]
async fn write_rejects_oversize_base64() {
    let oversized = vec![0u8; MAX_LEN_USIZE + 1];
    let core = ScriptedCore::new(Ok(json!({})));
    let error = run_write(
        &core,
        &json!({ "sessionId": 1, "path": "/a", "dataBase64": BASE64.encode(&oversized) }),
    )
    .await
    .expect_err("应报超限错误");
    assert_eq!(error.code, "SFTP_TOO_LARGE");
    assert!(core.take_seen().is_empty(), "超限不应下发会话命令");
}

/// 会话号非法（0）与空路径都在工具层挡掉，不下发命令。
#[tokio::test]
async fn invalid_session_and_empty_path_rejected() {
    let core = ScriptedCore::new(Ok(json!({ "entries": [] })));
    assert!(run_list(&core, &json!({ "sessionId": 0, "path": "/tmp" }), 4096).await.is_err());
    assert!(run_mkdir(&core, &json!({ "sessionId": 1, "path": "   " })).await.is_err());
    assert!(core.take_seen().is_empty());
}

/// remove 缺 isDir 报错。
#[tokio::test]
async fn remove_requires_is_dir() {
    let core = ScriptedCore::new(Ok(json!({})));
    let error = run_remove(&core, &json!({ "sessionId": 1, "path": "/a" }))
        .await
        .expect_err("应报参数错误");
    assert!(error.message.contains("isDir"), "实际：{}", error.message);
}

/// 派发层错误码原样透传，工具层不改写。
#[tokio::test]
async fn dispatch_error_code_is_propagated() {
    let core = ScriptedCore::new(Err(ToolError::api("SFTP_NOT_OPEN", "会话未打开")));
    let error = run_list(&core, &json!({ "sessionId": 1, "path": "/tmp" }), 4096)
        .await
        .expect_err("应透传错误码");
    assert_eq!(error.code, "SFTP_NOT_OPEN");
}
