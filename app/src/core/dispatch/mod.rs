//! 单进程命令分发：`CoreCommand` 到 `Core` 业务方法的唯一入口。
//!
//! 原架构里 AI 工具通过 `SessionApi` 走一遍进程内 REST，再由会话分发器把
//! 命令名和 JSON 参数解析回来。单进程化之后这条链路没有对端，这里直接
//! `match` 枚举，调用 `Core` 上的方法，返回旧 REST `data` 字段的形状。
//!
//! 分文件按业务域切：agent、上传会话、文件传输、listener、payload、loot、
//! job、杂项。每个文件只依赖 `Core` 的公开字段与对应仓储，不反向调用 UI。

pub(crate) mod agents;
mod asset_library;
mod credentials;
mod jobs;
mod listeners;
mod loot;
mod loot_ops;
mod misc;
pub(crate) mod payload;
mod persist_names;
mod rdp_probe;
mod remote;
mod remote_rdp;
mod remote_sftp;
mod skills;
pub(crate) mod transfer;
mod uploads;

use std::time::Duration;

use serde_json::Value;
use smartlink_core::ai::tools::runtime::{CoreCommand, CoreDispatch, DispatchFuture};
use smartlink_core::ai::types::ToolError;

use super::Core;

/// 同步等待 agent 输出时的轮询间隔。
///
/// 与 agent 默认回连节奏（500ms）对齐：再快只是空转，再慢会让短命令
/// 的端到端延迟明显变长。
const EXEC_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// `agent_exec` 未显式给超时时的等待秒数。
const EXEC_DEFAULT_TIMEOUT_SECS: u64 = 30;

/// `agent_exec` 允许的最长等待秒数。
///
/// 上限存在的意义是防止模型把单次工具调用拖成十分钟：超过这个时间的
/// 任务应该改走「入队 + 轮询 task_status」。
const EXEC_MAX_TIMEOUT_SECS: u64 = 300;

/// `agent_exec` 允许的最短等待秒数。
///
/// 显式传入 1–29 秒时按用户意图执行，不再抬到默认值：`whoami`、心跳探测
/// 这类短命令本来就该秒级返回，统一抬到 30 秒只会把一次工具调用拖长。
/// 1 秒已覆盖一次完整的「入队 → 回连 → 取回」周期。
const EXEC_MIN_TIMEOUT_SECS: u64 = 1;

/// 分页命令未指定 limit 时的默认条数。
const DEFAULT_PAGE_LIMIT: u32 = 50;

/// 分页命令允许的最大条数，防止一次拉爆内存。
const MAX_PAGE_LIMIT: u32 = 200;

/// `agent.packet_ring` 未指定帧数时的默认值。
const DEFAULT_RING_FRAMES: usize = 5;

/// `agent.packet_ring` 允许的最大帧数。
const MAX_RING_FRAMES: usize = 20;

/// `debug.server_logs` 默认返回的日志行数。
const DEFAULT_LOG_LINES: usize = 200;

/// `debug.server_logs` 允许的最大行数。
const MAX_LOG_LINES: usize = 10_000;

/// payload 导入允许的最大文件字节数（64 MiB）。
const PAYLOAD_IMPORT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 数据库健康探测的超时时间。
///
/// SQLite 本地读写正常在毫秒级；超过 500ms 视为降级，避免 `status`
/// 被一个卡死的连接拖住。
const DB_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// 单机单用户场景下所有审计字段统一使用的操作者标识。
const LOCAL_ACTOR: &str = "local";

/// 把调用方给的等待秒数归一成 `[EXEC_MIN_TIMEOUT_SECS, EXEC_MAX_TIMEOUT_SECS]`。
///
/// `0` 是「未指定」的哨兵值，回落到 `EXEC_DEFAULT_TIMEOUT_SECS`；其余显式值
/// 按上下限夹紧。拆成纯函数是为了让边界用例不依赖 Tokio 与数据库。
pub(crate) fn normalize_exec_timeout(requested: u64) -> u64 {
    if requested == 0 {
        EXEC_DEFAULT_TIMEOUT_SECS
    } else {
        requested.clamp(EXEC_MIN_TIMEOUT_SECS, EXEC_MAX_TIMEOUT_SECS)
    }
}

impl CoreDispatch for Core {
    fn dispatch<'a>(
        &'a self,
        command: CoreCommand,
    ) -> DispatchFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            match command {
                CoreCommand::AgentExec { agent_id, command, command_id, wait, timeout_secs } => {
                    agents::exec(
                        self,
                        &agent_id,
                        &command,
                        command_id.as_deref(),
                        wait,
                        timeout_secs,
                    )
                    .await
                }
                CoreCommand::AgentShow { agent_id } => agents::show(self, &agent_id).await,
                CoreCommand::AgentTaskStatus { agent_id, task_id } => {
                    agents::task_status(self, &agent_id, &task_id).await
                }
                CoreCommand::LootList { kind, agent_id, limit } => {
                    loot::list_for_tool(self, &kind, &agent_id, limit).await
                }
                CoreCommand::AgentUpload { agent_id, remote_path, content } => {
                    transfer::upload_bytes(self, &agent_id, &remote_path, &content).await
                }
                CoreCommand::AgentDownload { agent_id, remote_path } => {
                    transfer::agent_download(self, &agent_id, &remote_path).await
                }
                CoreCommand::AgentList => agents::list(self).await,
                CoreCommand::AgentKill { agent_id, mode } => {
                    agents::kill(self, &agent_id, mode).await
                }
                CoreCommand::ListenerControl { name, action } => {
                    listeners::control(self, &name, action).await
                }
                cmd @ (CoreCommand::SkillList
                | CoreCommand::SkillRead { .. }
                | CoreCommand::SkillWrite { .. }
                | CoreCommand::SkillDelete { .. }) => skills::dispatch(self, cmd).await,
                CoreCommand::RdpInput { session_id, events } => {
                    remote::rdp_input(self, session_id, events).await
                }
                CoreCommand::RdpProbe { session_id, reset, rect } => {
                    rdp_probe::rdp_probe(self, session_id, reset, rect)
                }
                CoreCommand::RemoteSftpList { session_id, path } => {
                    remote_sftp::sftp_list_typed(self, session_id, &path).await
                }
                CoreCommand::RemoteSftpRead { session_id, path, offset, len } => {
                    remote_sftp::sftp_read_typed(self, session_id, &path, offset, len).await
                }
                CoreCommand::RemoteSftpWrite { session_id, path, offset, truncate, data } => {
                    remote_sftp::sftp_write_bytes(self, session_id, &path, offset, truncate, &data)
                        .await
                }
                CoreCommand::RemoteSftpMkdir { session_id, path } => {
                    remote_sftp::sftp_mkdir_typed(self, session_id, &path).await
                }
                CoreCommand::RemoteSftpRemove { session_id, path, is_dir } => {
                    remote_sftp::sftp_remove_typed(self, session_id, &path, is_dir).await
                }
                CoreCommand::RemoteSftpRename { session_id, from, to } => {
                    remote_sftp::sftp_rename_typed(self, session_id, &from, &to).await
                }
                CoreCommand::RemoteRdpFrame { session_id, quality } => {
                    remote_rdp::rdp_frame_typed(self, session_id, quality).await
                }
                CoreCommand::RemoteListTargets => remote::list_targets(self).await,
                CoreCommand::RemoteSessionList => remote::session_list(self),
                CoreCommand::RemoteSshExec { target_id, command, timeout_secs } => {
                    remote::ssh_exec_typed(self, target_id, &command, timeout_secs).await
                }
                CoreCommand::RemoteTargetDelete { target_id } => {
                    remote::target_delete_typed(self, target_id).await
                }
                CoreCommand::RemoteTargetUpsert {
                    id,
                    protocol,
                    host,
                    port,
                    username,
                    title,
                    password,
                    credential_ref,
                } => {
                    remote::target_upsert_typed(
                        self,
                        remote::TargetUpsertArgs {
                            id,
                            protocol,
                            host,
                            port,
                            username,
                            title,
                            password,
                            credential_ref,
                        },
                    )
                    .await
                }
                CoreCommand::RemoteSshOpen {
                    target_id,
                    host,
                    port,
                    username,
                    cols,
                    rows,
                    password,
                    credential_ref,
                } => {
                    remote::ssh_open_typed(
                        self,
                        remote::SshOpenArgs {
                            target_id,
                            host,
                            port,
                            username,
                            cols,
                            rows,
                            password,
                            credential_ref,
                        },
                    )
                    .await
                }
                CoreCommand::RemoteRdpOpen {
                    target_id,
                    host,
                    port,
                    username,
                    domain,
                    width,
                    height,
                    password,
                    credential_ref,
                } => {
                    remote_rdp::rdp_open_typed(
                        self,
                        remote_rdp::RdpOpenArgs {
                            target_id,
                            host,
                            port,
                            username,
                            domain,
                            width,
                            height,
                            password,
                            credential_ref,
                        },
                    )
                    .await
                }
                CoreCommand::RemoteSshRead { session_id, cursor, max_bytes } => {
                    remote::ssh_read_typed(self, session_id, cursor, max_bytes).await
                }
                CoreCommand::RemoteSshWrite { session_id, data } => {
                    remote::ssh_write_typed(self, session_id, &data).await
                }
                CoreCommand::RemoteSshResize { session_id, cols, rows } => {
                    remote::ssh_resize_typed(self, session_id, cols, rows).await
                }
                CoreCommand::RemoteSshClose { session_id } => {
                    remote::ssh_close_typed(self, session_id).await
                }
                CoreCommand::RemoteSessionClose { session_id } => {
                    remote::session_close_typed(self, session_id).await
                }
                CoreCommand::ServerStatus => misc::status_typed(self).await,
                CoreCommand::ServerPaths => misc::paths_typed(self),
                CoreCommand::ServerLogs { lines } => misc::server_logs_typed(self, lines),
                CoreCommand::AgentOutput { agent_id, since } => {
                    agents::output_typed(self, &agent_id, since).await
                }
                CoreCommand::AgentTask { info } => agents::task_typed(self, info).await,
                CoreCommand::AgentPacketRing { agent_id, n } => {
                    agents::packet_ring_typed(self, &agent_id, n).await
                }
                CoreCommand::AgentUploadInit { agent_id, remote_path, size_bytes, local_path } => {
                    uploads::init_typed(self, &agent_id, &remote_path, size_bytes, &local_path)
                        .await
                }
                CoreCommand::AgentUploadChunk { agent_id, upload_id, offset, data_base64 } => {
                    uploads::chunk_typed(self, &agent_id, &upload_id, offset, &data_base64).await
                }
                CoreCommand::AgentUploadCommit { agent_id, upload_id } => {
                    uploads::commit_typed(self, &agent_id, &upload_id).await
                }
                CoreCommand::AgentUploadStatus { agent_id, upload_id } => {
                    uploads::status_typed(self, &agent_id, &upload_id).await
                }
                CoreCommand::AgentUploadCancel { agent_id, upload_id } => {
                    uploads::cancel_typed(self, &agent_id, &upload_id).await
                }
                CoreCommand::ListenerList => listeners::list_typed(self).await,
                CoreCommand::ListenerShow { name } => listeners::show_typed(self, &name).await,
                CoreCommand::ListenerCreate { config } => {
                    listeners::create_typed(self, config).await
                }
                CoreCommand::ListenerUpdate { name, config } => {
                    listeners::update_typed(self, &name, config).await
                }
                CoreCommand::ListenerDelete { name } => listeners::delete_typed(self, &name).await,
                CoreCommand::ListenerMark { name, action } => {
                    listeners::mark_typed(self, &name, action).await
                }
                CoreCommand::ListenerReloadTls { name, cert_pem, key_pem } => {
                    listeners::reload_tls_typed(self, &name, &cert_pem, &key_pem).await
                }
                CoreCommand::PayloadList => payload::list_typed(self).await,
                CoreCommand::PayloadBuild { listener, arch, format, agent, sleep } => {
                    payload::build_typed(self, &listener, &arch, &format, agent.as_deref(), sleep)
                        .await
                }
                CoreCommand::PayloadJob { job_id } => payload::job_typed(self, &job_id).await,
                CoreCommand::PayloadDownload { id } => payload::download_typed(self, &id).await,
                CoreCommand::PayloadCapabilities => payload::capabilities_typed(self),
                CoreCommand::PayloadImport { listener, artifact_base64, name } => {
                    payload::import_typed(self, &listener, &artifact_base64, name.as_deref()).await
                }
                CoreCommand::PayloadBuildScript { listener } => {
                    payload::build_script_typed(self, &listener).await
                }
                CoreCommand::PayloadDelete { id } => payload::delete_typed(self, &id).await,
                CoreCommand::PayloadCacheFlush => payload::flush_cache_typed(self).await,
                CoreCommand::LootListFiltered { params } => loot::list_typed(self, &params).await,
                CoreCommand::LootQuery { params } => loot_ops::query_typed(self, &params).await,
                CoreCommand::LootShow { id } | CoreCommand::LootDownload { id } => {
                    loot::read_typed(self, id).await
                }
                CoreCommand::LootDelete { id } => loot_ops::delete_typed(self, id).await,
                CoreCommand::CredentialList { params } => {
                    loot::list_credentials_typed(self, &params).await
                }
                CoreCommand::CredentialCreate { params } => {
                    credentials::create_typed(self, &params).await
                }
                CoreCommand::CredentialShow { id } => loot::credential_show_typed(self, id).await,
                CoreCommand::JobList { params } => jobs::list_typed(self, &params).await,
                CoreCommand::JobShow { agent_id, request_id } => {
                    jobs::show_typed(self, &agent_id, &request_id).await
                }
                CoreCommand::TransferList { params } => transfer::list_typed(self, &params).await,
                CoreCommand::TransferClear => transfer::clear_typed(self).await,
                CoreCommand::TransferDelete { id } => transfer::delete_typed(self, id).await,
            }
        })
    }

    fn read_loot<'a>(&'a self, id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
        Box::pin(async move {
            let record = self
                .db
                .loot()
                .get(id)
                .await
                .map_err(|error| {
                    ToolError::api("DB_ERROR", format!("读取 loot 记录失败：{error}"))
                })?
                .ok_or_else(|| ToolError::not_found(format!("loot {id} 不存在")))?;

            // 大文件落盘时只带 storage_path；小文件才内联在 data 里。
            if let Some(path) = record.storage_path.as_deref().filter(|path| !path.is_empty()) {
                return tokio::fs::read(path).await.map_err(|error| {
                    ToolError::api(
                        "LOOT_READ_FAILED",
                        format!("读取 loot 文件 {path} 失败：{error}"),
                    )
                });
            }

            record
                .data
                .ok_or_else(|| ToolError::api("LOOT_EMPTY", format!("loot {id} 没有可读取的内容")))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    /// 分派常量的取值与文档口径一致；改名或改单位时这里先失败。
    #[test]
    fn dispatch_constants_match_documented_values() {
        assert_eq!(EXEC_POLL_INTERVAL, Duration::from_millis(500));
        assert_eq!(EXEC_DEFAULT_TIMEOUT_SECS, 30);
        assert_eq!(EXEC_MIN_TIMEOUT_SECS, 1);
        assert_eq!(EXEC_MAX_TIMEOUT_SECS, 300);
        assert_eq!(DEFAULT_PAGE_LIMIT, 50);
        assert_eq!(MAX_PAGE_LIMIT, 200);
        assert_eq!(DEFAULT_RING_FRAMES, 5);
        assert_eq!(MAX_RING_FRAMES, 20);
        assert_eq!(DEFAULT_LOG_LINES, 200);
        assert_eq!(MAX_LOG_LINES, 10_000);
        assert_eq!(PAYLOAD_IMPORT_MAX_BYTES, 64 * 1024 * 1024);
        assert_eq!(DB_PROBE_TIMEOUT, Duration::from_millis(500));
        assert_eq!(LOCAL_ACTOR, "local");
    }

    /// 默认值与上限的序关系是夹紧逻辑的前提，单独钉死防止误调。
    ///
    /// 断言放在循环里而不是逐条 `assert!`：clippy 会把纯常量比较判成
    /// `assertions_on_constants`，走循环变量还能在失败时带上是谁越界。
    #[test]
    fn dispatch_limits_keep_default_below_maximum() {
        let strict_pairs = [
            ("agent_exec 下限与默认值", EXEC_MIN_TIMEOUT_SECS, EXEC_DEFAULT_TIMEOUT_SECS),
            ("agent_exec 超时", EXEC_DEFAULT_TIMEOUT_SECS, EXEC_MAX_TIMEOUT_SECS),
            ("分页条数", DEFAULT_PAGE_LIMIT as u64, MAX_PAGE_LIMIT as u64),
            ("封包环帧数", DEFAULT_RING_FRAMES as u64, MAX_RING_FRAMES as u64),
        ];
        for (label, default, maximum) in strict_pairs {
            assert!(default < maximum, "{label}: 默认值 {default} 应小于上限 {maximum}");
        }

        // 日志行数允许默认值等于上限，单独按「不大于」检查。
        let (log_default, log_maximum) = (DEFAULT_LOG_LINES as u64, MAX_LOG_LINES as u64);
        assert!(
            log_default <= log_maximum,
            "日志行数：默认值 {log_default} 应不大于上限 {log_maximum}"
        );
    }

    /// `agent_exec` 超时归一：0 走默认值，显式值按 `[1, 300]` 秒夹紧。
    ///
    /// 这条用例覆盖的正是 P17 的语义：小于 30 的显式超时必须原样生效，
    /// 不能被旧实现抬到默认值。
    #[test]
    fn normalize_exec_timeout_covers_boundaries() {
        let cases = [
            (0_u64, EXEC_DEFAULT_TIMEOUT_SECS, "0 表示未指定"),
            (1, 1, "下限原样保留"),
            (5, 5, "短命令秒级等待"),
            (29, 29, "低于默认值但合法的显式值"),
            (30, EXEC_DEFAULT_TIMEOUT_SECS, "等于默认值"),
            (300, EXEC_MAX_TIMEOUT_SECS, "上限原样保留"),
            (301, EXEC_MAX_TIMEOUT_SECS, "超过上限夹紧"),
            (u64::MAX, EXEC_MAX_TIMEOUT_SECS, "极大值夹紧"),
        ];
        for (requested, expected, label) in cases {
            assert_eq!(normalize_exec_timeout(requested), expected, "{label}: 输入 {requested}");
        }
    }

    // 以下用例走 `Core::new_for_test()` 的内存装配，验证强类型 `CoreCommand`
    // 命中分支确实落到了各业务域，而不是只停留在参数解析。

    /// `status` 在空运行时给出全零快照，数据库探测必须通过。
    #[tokio::test]
    async fn dispatch_status_reports_empty_runtime() {
        let core = Core::new_for_test().await;
        let value = core.dispatch(CoreCommand::ServerStatus).await.expect("status 必须成功");

        assert_eq!(value["status"], "ok");
        assert_eq!(value["active_operators"], 0);
        assert_eq!(value["agents"]["active"], 0);
        assert_eq!(value["agents"]["total"], 0);
        assert_eq!(value["listeners"]["running"], 0);
        assert_eq!(value["listeners"]["stopped"], 0);
        assert_eq!(value["database"], "ok");
        assert_eq!(value["subsystem_errors"], json!([]));
        assert!(value["uptime_secs"].is_number(), "uptime_secs 必须是数字");
        assert!(value["screen_udp_port"].is_number(), "screen_udp_port 必须是数字");
        assert!(value["screen_udp_host"].is_string(), "screen_udp_host 必须是字符串");
    }

    /// `paths` 回显装配期使用的数据目录 / 数据库路径，并给出同卷抓取目录。
    ///
    /// 测试装配用的是内存库，磁盘上没有对应文件，所以字节数必须是 `null`
    /// 而不是 0：前端据此显示占位符，避免把「未知」当成「空库」。
    #[tokio::test]
    async fn dispatch_paths_returns_fixture_and_null_size() {
        let core = Core::new_for_test().await;
        let value = core.dispatch(CoreCommand::ServerPaths).await.expect("paths 必须成功");

        assert_eq!(value["data_dir"], "data");
        assert_eq!(value["database_path"], "data/test.sqlite");
        assert_eq!(value["database_size_bytes"], Value::Null, "测试库不落盘，字节数必须是 null");
        // 抓取目录与数据库同卷，测试装配下仍指向 `.../loot`。
        let loot_dir = value["loot_dir"].as_str().expect("loot_dir 必须是字符串");
        assert!(loot_dir.ends_with("loot"), "抓取目录应以 loot 结尾：{loot_dir}");
        // 日志目录依赖可执行文件位置；取不到时允许为 null，但取到必须是字符串。
        assert!(
            value["logs_dir"].is_string() || value["logs_dir"].is_null(),
            "logs_dir 只能是字符串或 null：{}",
            value["logs_dir"]
        );
    }

    /// 空事件总线上的日志环返回空数组；超限行数在派发层夹紧。
    #[tokio::test]
    async fn dispatch_server_logs_handles_empty_ring_and_clamps_lines() {
        let core = Core::new_for_test().await;
        let value = core
            .dispatch(CoreCommand::ServerLogs { lines: None })
            .await
            .expect("空日志环也必须成功");

        assert_eq!(value["logs"], json!([]));
        assert_eq!(value["count"], 0);

        let clamped = core
            .dispatch(CoreCommand::ServerLogs { lines: Some(MAX_LOG_LINES as u64 + 1) })
            .await
            .expect("超限行数应被夹紧而不是报错");
        assert_eq!(clamped["logs"], json!([]));
        assert_eq!(clamped["count"], 0);
    }

    /// 分页列表在空库上返回统一信封：默认 limit=50、offset=0、items 为空。
    #[tokio::test]
    async fn dispatch_paged_lists_return_empty_envelope() {
        use smartlink_core::ai::tools::runtime::{JobListParams, LootFilterParams};

        let core = Core::new_for_test().await;
        let commands = [
            ("job.list", CoreCommand::JobList { params: JobListParams::default() }),
            ("loot.list", CoreCommand::LootListFiltered { params: LootFilterParams::default() }),
        ];

        for (label, command) in commands {
            let value = core
                .dispatch(command)
                .await
                .unwrap_or_else(|error| panic!("{label} 必须成功：{error:?}"));

            assert_eq!(value["total"], 0, "{label} 空库总数必须为 0");
            assert_eq!(value["limit"], DEFAULT_PAGE_LIMIT, "{label} 应使用默认分页大小");
            assert_eq!(value["offset"], 0, "{label} 默认偏移必须为 0");
            assert_eq!(value["items"], json!([]), "{label} 空库条目必须为空数组");
        }
    }

    /// `agent.list` 必须落到 agents 域，空运行时返回裸数组。
    #[tokio::test]
    async fn dispatch_agent_list_reaches_agents_domain() {
        let core = Core::new_for_test().await;
        let value = core.dispatch(CoreCommand::AgentList).await.expect("agent.list 必须成功");

        assert!(value.is_array(), "agent.list 必须返回裸数组，实际：{value}");
        assert_eq!(value.as_array().map(Vec::len), Some(0), "空运行时没有在线 agent");
    }

    /// `agent.show` 对不存在的 agent 报 `NOT_FOUND`，说明真的进了业务层。
    #[tokio::test]
    async fn dispatch_agent_show_reports_not_found() {
        let core = Core::new_for_test().await;
        let error = core
            .dispatch(CoreCommand::AgentShow { agent_id: "00000001".to_owned() })
            .await
            .expect_err("不存在的 agent 必须报错");

        assert_eq!(error.code, "NOT_FOUND");
    }

    /// `agent.exec` 的命令为空时报参数错误，而不是未实现。
    #[tokio::test]
    async fn dispatch_agent_exec_requires_command() {
        let core = Core::new_for_test().await;
        let error = core
            .dispatch(CoreCommand::AgentExec {
                agent_id: "00000001".to_owned(),
                command: String::new(),
                command_id: None,
                wait: false,
                timeout_secs: 0,
            })
            .await
            .expect_err("空 command 必须报错");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("command"), "错误说明必须点名字段：{}", error.message);
    }

    /// SFTP 强类型命令必须真的落到 `SftpManager`：没建连时返回业务错误码。
    #[tokio::test]
    async fn dispatch_remote_sftp_list_reaches_sftp_layer() {
        let core = Core::new_for_test().await;
        let error = core
            .dispatch(CoreCommand::RemoteSftpList { session_id: 1, path: "/tmp".to_owned() })
            .await
            .expect_err("未打开 SFTP 时必须进入业务层报错");
        assert_eq!(error.code, "SFTP_NOT_OPEN");
    }

    /// 远程目标保存 / SSH / RDP 打开的强类型命令必须落到对应业务入口，
    /// 且参数校验文案与 JSON 入口保持一致。
    #[tokio::test]
    async fn dispatch_remote_typed_commands_route_and_validate() {
        let core = Core::new_for_test().await;

        let error = core
            .dispatch(CoreCommand::RemoteTargetUpsert {
                id: Some(0),
                protocol: "ssh".to_owned(),
                host: "10.0.0.5".to_owned(),
                port: 22,
                username: "root".to_owned(),
                title: None,
                password: None,
                credential_ref: None,
            })
            .await
            .expect_err("id=0 必须被拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "参数 `id` 必须 ≥ 1");

        let error = core
            .dispatch(CoreCommand::RemoteSshOpen {
                target_id: None,
                host: None,
                port: None,
                username: None,
                cols: 120,
                rows: 32,
                password: None,
                credential_ref: None,
            })
            .await
            .expect_err("缺目标必须被拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "缺少 `targetId`，也没有内联的 `host`");

        let error = core
            .dispatch(CoreCommand::RemoteRdpOpen {
                target_id: None,
                host: None,
                port: None,
                username: None,
                domain: None,
                width: 0,
                height: 720,
                password: None,
                credential_ref: None,
            })
            .await
            .expect_err("width=0 必须被拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "参数 `width` 必须在 1..=4096 之间");
    }
}
