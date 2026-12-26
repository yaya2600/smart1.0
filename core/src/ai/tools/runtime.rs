//! 工具层与核心之间的单进程命令通道。
//!
//! 原 teamserver 让 AI 工具通过 `SessionApi` 走一遍进程内 REST：把命令名和
//! JSON 参数塞进路由，再由会话分发器解析回 `Core`。单进程架构下这条路径没有
//! 对端——既没有鉴权需求，也没有网络边界，只剩一层字符串解析和一次完整的
//! JSON 往返。
//!
//! 这里把命令定义成带类型字段的枚举：调用方写 `CoreCommand::AgentExec { .. }`，
//! 字段是否齐全在编译期就能发现；核心实现只做一次 match，不再解析命令名。
//! 二进制结果（loot 原图、下载分块）不进 JSON，走单独的 [`CoreDispatch::read_loot`]，
//! 避免 base64 往返带来的额外内存拷贝。
//!
//! 应答 JSON 的字段形状与旧 REST 的 `data` 保持一致（`task_id` / `output` /
//! `exit_code`、`OSVersion`、`request_id`、`items`），这样工具层的解析逻辑可以
//! 原样保留，行为差异为零。

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

use super::super::types::ToolError;
use crate::remote::input::RdpInputEvent;

/// 核心命令的异步返回盒子。
///
/// `dyn CoreDispatch` 要能被 [`crate::ai::tools::ToolContext`] 以 trait object 持有，
/// 而原生 `async fn` 在 trait 里不是 dyn 兼容的；这里统一装箱，换掉
/// `async-trait` 依赖。
pub type DispatchFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 工具层向核心发起的一条命令。
///
/// 只列当前已迁入工具实际用到的命令；搬一个工具补一组变体，避免先写一张
/// 与实现脱节的空表。全部字段都是单用户本地调用所需的业务参数，不含身份。
#[derive(Debug, Clone, PartialEq)]
pub enum CoreCommand {
    /// 给 agent 派发一条命令或抓屏任务。
    AgentExec {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 已按 shell / script 包装好的命令行，或抓屏关键字。
        command: String,
        /// Demon 命令 ID 的十进制字符串；`None` 表示普通命令（4112 / proc_create）。
        ///
        /// 保留字符串形态而不是整数：wire 格式本就按十进制字符串下发，
        /// 与 `common::demon` 里的命令 ID 常量同源，避免多一次解析与类型漂移。
        command_id: Option<String>,
        /// true 表示同步等输出；false 只负责入队。
        wait: bool,
        /// 等待输出秒数；`wait=false` 时核心只用于占位。
        timeout_secs: u64,
    },
    /// 查询 agent 详情（当前只取 OSVersion 用于猜 shell）。
    AgentShow {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
    },
    /// 查询任务分配到的 request_id。
    AgentTaskStatus {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 派发时返回的 task_id。
        task_id: String,
    },
    /// 按类型分页列出 loot。
    LootList {
        /// loot 类型，例如 `screenshot`。
        kind: String,
        /// 归属 agent 的 8 位大写十六进制 ID。
        agent_id: String,
        /// 单页条数上限。
        limit: u32,
    },
    /// 向 agent 上传文件（原始字节直传，零 Base64）。
    AgentUpload {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// agent 侧的目标路径。
        remote_path: String,
        /// 文件原始字节内容。
        content: Vec<u8>,
    },
    /// 从 agent 下载文件。
    AgentDownload {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// agent 侧的源路径。
        remote_path: String,
    },
    /// 列出全部 agent 记录，供需要判断在线状态的工具做一次前置查询。
    ///
    /// 应答是旧 REST `GET /agents` 的数组形状：每项含 `AgentID`（十进制数字）
    /// 与 `Active`（布尔）。只有 `agent_kill` 用它区分在线与离线。
    AgentList,
    /// 注销 agent。
    AgentKill {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 注销语义，决定是否下发终止命令、是否立即删记录。
        mode: AgentKillMode,
    },
    /// 启停一个已配置的监听器。
    ListenerControl {
        /// 监听器名称，取 profile 里的定义。
        name: String,
        /// 启动或停止。
        action: ListenerAction,
    },
    /// 列出 SFTP 远端目录（强类型，零 JSON 反射）。
    RemoteSftpList {
        /// 远程会话 ID。
        session_id: u64,
        /// 远端目录路径。
        path: String,
    },
    /// 按偏移读取 SFTP 远端文件片段（强类型，零 JSON 反射）。
    RemoteSftpRead {
        /// 远程会话 ID。
        session_id: u64,
        /// 远端绝对路径。
        path: String,
        /// 起始偏移（字节）。
        offset: u64,
        /// 读取长度上限（字节）。
        len: u32,
    },
    /// 向 SFTP 远端文件按偏移写入原始字节（零 Base64、零 JSON 反射）。
    RemoteSftpWrite {
        /// 远程会话 ID。
        session_id: u64,
        /// 远端绝对路径。
        path: String,
        /// 起始写入偏移（字节）。
        offset: u64,
        /// true 表示先截断再写入。
        truncate: bool,
        /// 待写入的原始字节。
        data: Vec<u8>,
    },
    /// 新建 SFTP 远端目录（强类型，零 JSON 反射）。
    RemoteSftpMkdir {
        /// 远程会话 ID。
        session_id: u64,
        /// 远端目录路径。
        path: String,
    },
    /// 删除 SFTP 远端文件或目录（强类型，零 JSON 反射）。
    RemoteSftpRemove {
        /// 远程会话 ID。
        session_id: u64,
        /// 远端对象路径。
        path: String,
        /// true 表示目录，false 表示普通文件。
        is_dir: bool,
    },
    /// 重命名 / 移动 SFTP 远端对象（强类型，零 JSON 反射）。
    RemoteSftpRename {
        /// 远程会话 ID。
        session_id: u64,
        /// 源路径。
        from: String,
        /// 目标路径。
        to: String,
    },
    /// 取 RDP 最新一帧（peek 语义，强类型零 JSON 参数反射）。
    RemoteRdpFrame {
        /// 远程会话 ID。
        session_id: u64,
        /// JPEG 编码质量（30..=95）。
        quality: u8,
    },
    /// 列出已保存的远程目标（强类型，绕过 JSON 反射）。
    RemoteListTargets,
    /// 列出进程内已打开的远程会话快照（强类型，绕过 JSON 反射）。
    RemoteSessionList,
    /// 在指定 SSH 目标上执行一条命令并等待完成（强类型）。
    RemoteSshExec {
        /// 远程目标主键。
        target_id: i64,
        /// 要执行的原始命令文本。
        command: String,
        /// 执行超时（秒）。
        timeout_secs: u64,
    },
    /// 删除一个已保存的远程目标（强类型）。
    RemoteTargetDelete {
        /// 远程目标主键。
        target_id: i64,
    },
    /// 新增或更新一个远程目标（强类型）。
    RemoteTargetUpsert {
        /// 更新时的目标主键；新增时为 `None`。
        id: Option<i64>,
        /// 协议取值：`ssh` 或 `rdp`。
        protocol: String,
        /// 目标主机（域名或 IP 原文）。
        host: String,
        /// 目标端口（1..=65535）。
        port: u16,
        /// 登录用户名。
        username: String,
        /// 显示标题；`None` 或空白时由派发层回落为 `username@host`。
        title: Option<String>,
        /// 明文口令；只向下传给派发层，不落日志。
        password: Option<String>,
        /// 凭据保险箱引用；与 `password` 二选一，同时给出时口令优先。
        credential_ref: Option<String>,
    },
    /// 打开一条交互式 SSH PTY 会话（强类型）。
    RemoteSshOpen {
        /// 已保存目标主键；`None` 表示内联连接。
        target_id: Option<i64>,
        /// 内联连接的主机；给了 `target_id` 时忽略。
        host: Option<String>,
        /// 内联连接的端口；`None` 时回落 22。
        port: Option<u16>,
        /// 内联连接的登录用户名；给了 `target_id` 时忽略。
        username: Option<String>,
        /// PTY 终端列数。
        cols: u16,
        /// PTY 终端行数。
        rows: u16,
        /// 内联明文口令；优先于保险箱引用。
        password: Option<String>,
        /// 凭据保险箱引用；与 `password` 二选一。
        credential_ref: Option<String>,
    },
    /// 打开一条 RDP 图形桌面会话（强类型）。
    RemoteRdpOpen {
        /// 已保存目标主键；`None` 表示内联连接。
        target_id: Option<i64>,
        /// 内联连接的主机；给了 `target_id` 时忽略。
        host: Option<String>,
        /// 内联连接的端口；`None` 时回落 3389。
        port: Option<u16>,
        /// 内联连接的登录用户名；给了 `target_id` 时忽略。
        username: Option<String>,
        /// Windows 登录域；本机账号为 `None`。
        domain: Option<String>,
        /// 桌面宽度（像素）。
        width: u16,
        /// 桌面高度（像素）。
        height: u16,
        /// 内联明文口令；优先于保险箱引用。
        password: Option<String>,
        /// 凭据保险箱引用；与 `password` 二选一。
        credential_ref: Option<String>,
    },
    /// 按绝对游标读取 SSH PTY 输出增量（强类型）。
    RemoteSshRead {
        /// 目标远程会话号。
        session_id: u64,
        /// 绝对字节游标。
        cursor: u64,
        /// 本次最多返回的字节数。
        max_bytes: usize,
    },
    /// 向 SSH PTY 写入原始文本（强类型）。
    RemoteSshWrite {
        /// 目标远程会话号。
        session_id: u64,
        /// 要写入终端的原始内容（含已拼接的换行符）。
        data: String,
    },
    /// 调整 SSH PTY 窗口尺寸（强类型）。
    RemoteSshResize {
        /// 目标远程会话号。
        session_id: u64,
        /// 终端列数。
        cols: u16,
        /// 终端行数。
        rows: u16,
    },
    /// 关闭 SSH PTY 会话（强类型）。
    RemoteSshClose {
        /// 目标远程会话号。
        session_id: u64,
    },
    /// 关闭任意协议的远程会话并从内存表移除（强类型）。
    RemoteSessionClose {
        /// 目标远程会话号。
        session_id: u64,
    },
    /// 通用会话命令：命令名 + 已归一化的 JSON 参数。
    ///
    /// 白名单近 50 条（监听器、载荷、loot、凭据、任务等低频动作），逐条建
    /// 强类型变体既写不完，也没有编译期收益——字段终归来自模型给的 JSON。
    /// 因此只留这一条受控通道：命令名先由工具层白名单过滤，核心侧按命令名
    /// match 到对应业务函数。
    ///
    /// 参数里可能含浮点数，故 `CoreCommand` 不再派发 `Eq`；比较语义只需要
    /// `PartialEq`，测试与工具层均未把它当映射键使用。
    SessionCommand {
        /// 会话命令名，例如 `listener.create`。
        command: String,
        /// 命令参数对象；无参命令为空对象。
        params: Value,
    },
    /// 列出本地 skills。
    SkillList,
    /// 读取一个 skill 的 SKILL.md 全文。
    ///
    /// 只读注册表已加载通过的条目，名字走核心侧校验，不接受路径拼接。
    SkillRead {
        /// 技能目录名，同时也是 SKILL.md 所在目录名。
        name: String,
    },
    /// 新建或整文件覆盖一个 skill。
    ///
    /// 体积闸、front matter 解析、历史版本备份都在核心注册表内完成。
    SkillWrite {
        /// 技能目录名。
        name: String,
        /// 整份 SKILL.md 原文（含 front matter）。
        content: String,
    },
    /// 删除一个 skill：核心侧先归档成历史版本，再移走 SKILL.md。
    SkillDelete {
        /// 技能目录名。
        name: String,
    },
    /// 向已打开的 RDP 会话投递一批键鼠事件（`screen_plan` 的唯一出口）。
    ///
    /// 事件顺序即执行顺序；会话不存在或不是 RDP 时由 app 层拒绝。
    RdpInput {
        /// 目标远程会话号。
        session_id: u64,
        /// 按键 / 点击 / 文本事件，按顺序投递。
        events: Vec<RdpInputEvent>,
    },
    /// 读取 RDP 画面变化判定（`screen_plan` 里 `expect` 的判定出口）。
    ///
    /// 只读：不改前端取帧游标，也不消费最新帧，可以安全地与画面轮询并行调用。
    RdpProbe {
        /// 目标远程会话号。
        session_id: u64,
        /// true 表示把当前帧记为基准；false 表示与已有基准比对。
        reset: bool,
        /// 只比对的矩形 `(x, y, width, height)`，单位像素；`None` 表示整帧。
        rect: Option<(u16, u16, u16, u16)>,
    },
}

/// 监听器动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerAction {
    /// 启动：绑定端口并开始接收回连。
    Start,
    /// 停止：关闭监听套接字，已建立的会话不受影响。
    Stop,
}

impl ListenerAction {
    /// 转成旧 REST 命令名后缀使用的动作字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

/// agent 注销模式，对应旧 `DELETE /agents/{id}` 的三种 query 形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKillMode {
    /// 只下发终止命令，等 agent 自己退出；记录由 agent 下次回连时移除。
    Graceful,
    /// 下发终止命令后立即删除服务端记录，不等 agent 回应。
    Force,
    /// 不下发命令，只删服务端记录；离线 agent 收尸专用。
    Deregister,
}

impl AgentKillMode {
    /// 转成旧 REST query 使用的模式字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Graceful => "graceful",
            Self::Force => "force",
            Self::Deregister => "deregister",
        }
    }
}

/// 核心命令通道。
///
/// `Core` 在 P3 落地后实现本 trait：`dispatch` 内直接 match 命令并访问
/// registry / 数据库 / 任务队列，`read_loot` 直接读 loot 存储。单测用
/// `ScriptedCore` 脚本化应答，不碰真实数据库。
pub trait CoreDispatch: Send + Sync {
    /// 执行一条命令，成功返回业务 JSON。
    fn dispatch<'a>(&'a self, command: CoreCommand)
    -> DispatchFuture<'a, Result<Value, ToolError>>;

    /// 读取 loot 原始字节。
    ///
    /// 单列一个方法而不是塞进 [`CoreCommand`]：截图与下载动辄数 MiB，
    /// 走 JSON 必然 base64 编码，既多一次膨胀，也把二进制塞进字符串树。
    fn read_loot<'a>(&'a self, loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>>;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::*;

    /// 脚本化核心替身：记录收到的命令，按预设回放应答。
    ///
    /// 它不碰数据库、不发网络请求，用来验证工具层只负责把业务参数
    /// 原样装进 [`CoreCommand`]，不偷偷改写字段。
    struct ScriptedCore {
        /// 按调用顺序记录收到的命令。
        seen: Mutex<Vec<CoreCommand>>,
        /// 按调用顺序记录读取过的 loot ID。
        loot_reads: Mutex<Vec<i64>>,
        /// `dispatch` 固定返回的应答。
        reply: Value,
        /// `read_loot` 固定返回的原始字节。
        loot: Vec<u8>,
    }

    impl ScriptedCore {
        /// 构造一个回放固定应答的替身。
        fn new(reply: Value, loot: Vec<u8>) -> Self {
            Self { seen: Mutex::new(Vec::new()), loot_reads: Mutex::new(Vec::new()), reply, loot }
        }

        /// 取走已记录的命令，供断言使用。
        fn take_seen(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
        }

        /// 取走已记录的 loot ID。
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
            let reply = self.reply.clone();
            Box::pin(async move { Ok(reply) })
        }

        fn read_loot<'a>(&'a self, loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            self.loot_reads.lock().expect("loot 记录锁未中毒").push(loot_id);
            let loot = self.loot.clone();
            Box::pin(async move { Ok(loot) })
        }
    }

    /// 永远失败的核心替身：验证错误码与说明原样穿透到工具层。
    struct FailingCore;

    impl CoreDispatch for FailingCore {
        fn dispatch<'a>(
            &'a self,
            _command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            Box::pin(async { Err(ToolError::new("API_ERROR", "核心拒绝执行")) })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async { Err(ToolError::not_found("loot 不存在")) })
        }
    }

    /// 四种命令都必须把字段原样送进核心，不丢参数、不改类型。
    #[tokio::test]
    async fn dispatch_forwards_every_command_verbatim() {
        let core = ScriptedCore::new(json!({ "ok": true }), Vec::new());

        core.dispatch(CoreCommand::AgentExec {
            agent_id: "06CD91F6".to_owned(),
            command: "whoami".to_owned(),
            command_id: Some("2510".to_owned()),
            wait: true,
            timeout_secs: 60,
        })
        .await
        .expect("执行命令");
        core.dispatch(CoreCommand::AgentShow { agent_id: "06CD91F6".to_owned() })
            .await
            .expect("查询 agent");
        core.dispatch(CoreCommand::AgentTaskStatus {
            agent_id: "06CD91F6".to_owned(),
            task_id: "task-1".to_owned(),
        })
        .await
        .expect("查询任务");
        core.dispatch(CoreCommand::LootList {
            kind: "screenshot".to_owned(),
            agent_id: "06CD91F6".to_owned(),
            limit: 50,
        })
        .await
        .expect("列出 loot");

        let seen = core.take_seen();
        assert_eq!(
            seen,
            vec![
                CoreCommand::AgentExec {
                    agent_id: "06CD91F6".to_owned(),
                    command: "whoami".to_owned(),
                    command_id: Some("2510".to_owned()),
                    wait: true,
                    timeout_secs: 60,
                },
                CoreCommand::AgentShow { agent_id: "06CD91F6".to_owned() },
                CoreCommand::AgentTaskStatus {
                    agent_id: "06CD91F6".to_owned(),
                    task_id: "task-1".to_owned(),
                },
                CoreCommand::LootList {
                    kind: "screenshot".to_owned(),
                    agent_id: "06CD91F6".to_owned(),
                    limit: 50,
                },
            ]
        );
    }

    /// 应答 JSON 原样返回，供工具层按旧 REST `data` 形状解析。
    #[tokio::test]
    async fn dispatch_returns_reply_unchanged() {
        let reply = json!({ "task_id": "task-1", "output": "root", "exit_code": 0 });
        let core = ScriptedCore::new(reply.clone(), Vec::new());

        let got = core
            .dispatch(CoreCommand::AgentShow { agent_id: "06CD91F6".to_owned() })
            .await
            .expect("查询 agent");

        assert_eq!(got, reply);
    }

    /// loot 走独立方法，返回原始字节，不做 base64 或 JSON 包装。
    #[tokio::test]
    async fn read_loot_returns_raw_bytes() {
        let png_magic = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let core = ScriptedCore::new(json!({}), png_magic.clone());

        let got = core.read_loot(42).await.expect("读取 loot");

        assert_eq!(got, png_magic);
        assert_eq!(core.take_loot_reads(), vec![42]);
    }

    /// 失败必须原样带出错误码和中文说明，不能被替换成通用错误。
    #[tokio::test]
    async fn failures_keep_code_and_message() {
        let core = FailingCore;

        let dispatch_error = core
            .dispatch(CoreCommand::AgentShow { agent_id: "00000000".to_owned() })
            .await
            .expect_err("应失败");
        assert_eq!(dispatch_error.code, "API_ERROR");
        assert_eq!(dispatch_error.message, "核心拒绝执行");

        let loot_error = core.read_loot(7).await.expect_err("应失败");
        assert_eq!(loot_error.code, "NOT_FOUND");
        assert_eq!(loot_error.message, "loot 不存在");
    }

    /// [`crate::ai::tools::ToolContext`] 需要按 trait object 持有通道，这里锁定 dyn 可用性。
    #[tokio::test]
    async fn dispatch_works_as_trait_object() {
        let core = ScriptedCore::new(json!({ "ok": true }), b"raw".to_vec());
        let channel: &dyn CoreDispatch = &core;

        let reply = channel
            .dispatch(CoreCommand::LootList {
                kind: "screenshot".to_owned(),
                agent_id: "06CD91F6".to_owned(),
                limit: 1,
            })
            .await
            .expect("执行命令");
        let bytes = channel.read_loot(9).await.expect("读取 loot");

        assert_eq!(reply, json!({ "ok": true }));
        assert_eq!(bytes, b"raw");
    }
}
