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

use red_cell_common::ListenerConfig;
use red_cell_common::operator::AgentTaskInfo;
use serde_json::{Map, Value};

use super::super::types::ToolError;
use smartlink_remote::input::RdpInputEvent;

/// 核心命令的异步返回盒子。
///
/// `dyn CoreDispatch` 要能被 [`crate::tools::ToolContext`] 以 trait object 持有，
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
    /// 读取进程运行状态快照（旧 `GET /api/v1/health`）。
    ServerStatus,
    /// 读取进程路径与存储快照。
    ServerPaths,
    /// 读取服务端日志环的尾部。
    ServerLogs {
        /// 请求的日志行数；`None` 表示使用默认值，派发层按上限夹紧。
        lines: Option<u64>,
    },
    /// 读取某台 agent 已落库的回连输出。
    AgentOutput {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 增量游标：只返回主键大于该值的应答；`None` 表示从头读取。
        since: Option<i64>,
    },
    /// 把完整任务体直接入队（结构化命令的通用通道）。
    AgentTask {
        /// 已完成标量归一化的任务体；空 `task_id` 由派发层补号。
        info: AgentTaskInfo,
    },
    /// 读取某台 agent 最近的收发原始帧。
    AgentPacketRing {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 每方向帧数；`None` 表示使用默认值，派发层按上限夹紧。
        n: Option<u64>,
    },
    /// 新建流式上传会话。
    AgentUploadInit {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// agent 侧目标路径（已去首尾空白且非空）。
        remote_path: String,
        /// 声明上传的总字节数。
        size_bytes: u64,
        /// 本机源文件路径；未知时为空串。
        local_path: String,
    },
    /// 写入一个上传分块。
    AgentUploadChunk {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 上传会话 ID。
        upload_id: String,
        /// 该分块相对文件开头的字节偏移。
        offset: u64,
        /// 分块正文的标准 base64 文本（派发层在会话归属校验后解码）。
        data_base64: String,
    },
    /// 提交一个已收齐的上传会话。
    AgentUploadCommit {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 上传会话 ID。
        upload_id: String,
    },
    /// 查询上传会话状态。
    AgentUploadStatus {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 上传会话 ID。
        upload_id: String,
    },
    /// 取消上传会话。
    AgentUploadCancel {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 上传会话 ID。
        upload_id: String,
    },
    /// 列出全部 listener 摘要（含 HTTPS 实时证书信息）。
    ListenerList,
    /// 查询单个 listener 摘要。
    ListenerShow {
        /// 已归一化的 listener 名称。
        name: String,
    },
    /// 创建 listener（自动补齐 HTTPS 自签证书并广播事件）。
    ListenerCreate {
        /// 完整的强类型 listener 配置。
        config: ListenerConfig,
    },
    /// 整体替换 listener 配置。
    ListenerUpdate {
        /// 已归一化的 listener 名称（必须与配置内名称一致）。
        name: String,
        /// 新的完整 listener 配置。
        config: ListenerConfig,
    },
    /// 删除 listener。
    ListenerDelete {
        /// 已归一化的 listener 名称。
        name: String,
    },
    /// `listener.mark`：用 start/online/stop/offline 别名启停 listener。
    ListenerMark {
        /// 已归一化的 listener 名称。
        name: String,
        /// 解析后的启停动作。
        action: ListenerAction,
    },
    /// 热加载运行中 HTTPS listener 的证书链与私钥。
    ListenerReloadTls {
        /// 已归一化的 listener 名称。
        name: String,
        /// PEM 证书链正文。
        cert_pem: String,
        /// PEM 私钥正文。
        key_pem: String,
    },
    /// 列出构建完成的载荷摘要。
    PayloadList,
    /// 提交载荷构建任务。
    PayloadBuild {
        /// 绑定的 listener 名称。
        listener: String,
        /// 目标架构（`x64` / `x86`）。
        arch: String,
        /// 输出格式短名（`exe` / `dll` / `bin` / `staged` / `raw`）。
        format: String,
        /// agent 类型（`archon` / `phantom` / `specter`）；`None` 用默认值。
        agent: Option<String>,
        /// 构建时写入 config 的 sleep 秒数；`None` 使用 profile 默认值。
        sleep: Option<u64>,
    },
    /// 查询载荷构建任务状态。
    PayloadJob {
        /// 构建任务 ID。
        job_id: String,
    },
    /// 下载已构建载荷（返回 base64 信封）。
    PayloadDownload {
        /// 载荷构建记录 ID。
        id: String,
    },
    /// 查询当前主机的载荷构建能力。
    PayloadCapabilities,
    /// 导入外部构建机产出的 Phantom ELF。
    PayloadImport {
        /// 绑定的 listener 名称。
        listener: String,
        /// 产物 ELF 内容的标准 base64 文本。
        artifact_base64: String,
        /// 期望的产物文件名；`None` 使用默认名。
        name: Option<String>,
    },
    /// 导出 Phantom 的 Linux 构建脚本。
    PayloadBuildScript {
        /// 绑定的 listener 名称。
        listener: String,
    },
    /// 删除载荷构建记录与产物。
    PayloadDelete {
        /// 载荷构建记录 ID。
        id: String,
    },
    /// 清空载荷构建缓存。
    PayloadCacheFlush,
    /// 按过滤条件分页列出抓取结果（`loot.list`）。
    LootListFiltered {
        /// 过滤与分页参数。
        params: LootFilterParams,
    },
    /// 按指定排序口径分页查询抓取结果（`loot.query`）。
    LootQuery {
        /// 排序 + 过滤 + 分页参数。
        params: LootQueryParams,
    },
    /// 读取单条抓取结果的 base64 信封。
    LootShow {
        /// 抓取记录主键。
        id: i64,
    },
    /// 下载单条抓取结果的 base64 信封（与 `loot.show` 同形状）。
    LootDownload {
        /// 抓取记录主键。
        id: i64,
    },
    /// 删除单条抓取记录并清理其落盘产物。
    LootDelete {
        /// 抓取记录主键。
        id: i64,
    },
    /// 按过滤条件分页列出凭据（`kind = credential`）。
    CredentialList {
        /// 过滤与分页参数。
        params: CredentialListParams,
    },
    /// 回灌一条外部验证过的凭据。
    CredentialCreate {
        /// 已完成校验的凭据创建参数。
        params: CredentialCreateParams,
    },
    /// 读取单条凭据详情。
    CredentialShow {
        /// 凭据（loot）记录主键。
        id: i64,
    },
    /// 列出所有 agent 的待执行队列，支持过滤与分页。
    JobList {
        /// 过滤与分页参数。
        params: JobListParams,
    },
    /// 查询单个排队任务。
    JobShow {
        /// 8 位大写十六进制 agent ID。
        agent_id: String,
        /// 十六进制 request ID 文本。
        request_id: String,
    },
    /// 分页列出文件传输历史。
    TransferList {
        /// 过滤与分页参数。
        params: TransferListParams,
    },
    /// 清空全部文件传输历史。
    TransferClear,
    /// 删除单条文件传输历史。
    TransferDelete {
        /// 传输记录主键。
        id: i64,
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

/// `loot.list` 与 `loot.query` 共用的过滤与分页参数。
///
/// 字符串过滤字段保留调用方原文，由派发层按历史口径做十六进制解析与时间归一；
/// 分页字段已从 JSON 数字或数字字符串转成明确整数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LootFilterParams {
    /// `kind` 子串过滤；`None` 表示不过滤。
    pub kind: Option<String>,
    /// agent ID 过滤原文（十六进制，可带 `0x` 前缀）；`None` 表示不过滤。
    pub agent_id: Option<String>,
    /// `name` 子串过滤；`None` 表示不过滤。
    pub name: Option<String>,
    /// `file_path` 子串过滤；`None` 表示不过滤。
    pub file_path: Option<String>,
    /// `operator` 子串过滤；`None` 表示不过滤。
    pub operator: Option<String>,
    /// `command` 子串过滤；`None` 表示不过滤。
    pub command: Option<String>,
    /// 捕获时间下界（UTC RFC 3339 文本）；`None` 表示不过滤。
    pub since: Option<String>,
    /// 捕获时间上界（UTC RFC 3339 文本）；`None` 表示不过滤。
    pub until: Option<String>,
    /// 单页条数上限；`None` 使用默认值，派发层夹紧到允许区间。
    pub limit: Option<u32>,
    /// 本页跳过的条数；`None` 等价于 0。
    pub offset: Option<u32>,
}

/// `loot.query` 的排序 + 过滤 + 分页参数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LootQueryParams {
    /// 与 `loot.list` 同口径的过滤与分页条件。
    pub filter: LootFilterParams,
    /// 排序 token 原文；`None` 表示默认 `id_desc`。
    pub order: Option<String>,
}

/// `credential.list` 的过滤与分页参数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CredentialListParams {
    /// agent ID 过滤原文（十六进制）；`None` 表示不过滤。
    pub agent_id: Option<String>,
    /// `name` 子串过滤；`None` 表示不过滤。
    pub name: Option<String>,
    /// `operator` 子串过滤；`None` 表示不过滤。
    pub operator: Option<String>,
    /// `command` 子串过滤；`None` 表示不过滤。
    pub command: Option<String>,
    /// `pattern` 子串过滤；`None` 表示不过滤。
    pub pattern: Option<String>,
    /// 捕获时间下界（UTC RFC 3339 文本）；`None` 表示不过滤。
    pub since: Option<String>,
    /// 捕获时间上界（UTC RFC 3339 文本）；`None` 表示不过滤。
    pub until: Option<String>,
    /// 单页条数上限；`None` 使用默认值。
    pub limit: Option<u32>,
    /// 本页跳过的条数；`None` 等价于 0。
    pub offset: Option<u32>,
}

/// `credential.create` 的强类型创建参数。
///
/// 名称与内容已完成非空校验并裁剪首尾空白；`metadata` 是调用方自定义的
/// 扩展键值表（服务端会覆盖归属字段），不是业务参数的兜底容器。
#[derive(Debug, Clone, PartialEq)]
pub struct CredentialCreateParams {
    /// 凭据展示名（已 trim 且非空）。
    pub name: String,
    /// 凭据正文原文（非空）。
    pub content: String,
    /// 调用方提供的自定义 metadata 对象。
    pub metadata: Map<String, Value>,
    /// 调用方声明的凭据种类；写入 metadata 的 `credential_kind`。
    pub kind: Option<String>,
    /// 目标端口；写入 metadata 的 `port`。
    pub port: Option<u16>,
    /// 目标主机；写入 metadata 的 `host`。
    pub host: Option<String>,
    /// 协议名；写入 metadata 的 `protocol`。
    pub protocol: Option<String>,
    /// 登录域；写入 metadata 的 `domain`。
    pub domain: Option<String>,
    /// 凭据秘密种类；写入 metadata 的 `secret_kind`。
    pub secret_kind: Option<String>,
}

/// `job.list` 的过滤与分页参数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobListParams {
    /// agent ID 过滤原文（十六进制，可带 `0x` 前缀）。
    pub agent_id: Option<String>,
    /// request ID 过滤原文（十六进制）。
    pub request_id: Option<String>,
    /// operator 子串过滤；`None` 表示不过滤。
    pub operator: Option<String>,
    /// command_line 子串过滤；`None` 表示不过滤。
    pub command: Option<String>,
    /// task_id 子串过滤；`None` 表示不过滤。
    pub task_id: Option<String>,
    /// 精确匹配的命令号过滤。
    pub command_id: Option<u32>,
    /// 单页条数上限；`None` 使用默认值。
    pub limit: Option<u32>,
    /// 本页跳过的条数；`None` 等价于 0。
    pub offset: Option<u32>,
}

/// `transfer.list` 的过滤与分页参数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransferListParams {
    /// agent ID 过滤原文（十六进制）；`None` 表示不过滤。
    pub agent_id: Option<String>,
    /// 传输方向过滤原文（`upload` / `download`）；派发层校验取值。
    pub direction: Option<String>,
    /// 传输状态过滤原文；派发层按 `TransferStatus` 取值校验。
    pub status: Option<String>,
    /// 单页条数上限；`None` 使用默认值。
    pub limit: Option<u32>,
    /// 本页跳过的条数；`None` 等价于 0。
    pub offset: Option<u32>,
}

/// 归一化 listener 名称：去首尾空白，空串直接报参数错误。
///
/// 工具层解析与派发层强类型方法共用这一口径，所有入口都拒空名。
pub fn normalize_listener_name(raw: &str) -> Result<&str, ToolError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(ToolError::invalid("listener 名称不能为空"));
    }
    Ok(name)
}

/// 解析 `agent.task` 的任务体为强类型 [`AgentTaskInfo`]。
///
/// 接受平铺任务体与历史包裹形态 `{"task": {...}}`；数字 / 布尔标量归一成
/// 字符串，缺省 `TaskID` / `CommandLine` 补空串，缺 `DemonID` / `CommandID`
/// 直接报参数错误。空 `TaskID` 由派发层在入队前补号（工具 crate 不依赖核心时钟）。
pub fn parse_agent_task_info(params: &Value) -> Result<AgentTaskInfo, ToolError> {
    let body = params.get(TASK_INFO_FIELD).filter(|value| value.is_object()).unwrap_or(params);
    let source =
        body.as_object().ok_or_else(|| ToolError::invalid("agent.task 参数必须是 JSON 对象"))?;

    let mut normalized = source.clone();
    // 两个可缺省字段：`TaskID` 由派发层补号，`CommandLine` 允许为空串。
    normalize_task_scalar(&mut normalized, TASK_ID_KEY, "");
    normalize_task_scalar(&mut normalized, COMMAND_LINE_KEY, "");
    // 两个必填字段：先归一成字符串，再按空白校验。
    normalize_task_scalar(&mut normalized, DEMON_ID_KEY, "");
    normalize_task_scalar(&mut normalized, COMMAND_ID_KEY, "");

    let demon_id = normalized.get(DEMON_ID_KEY).and_then(Value::as_str).unwrap_or_default();
    if demon_id.trim().is_empty() {
        return Err(ToolError::invalid("agent.task 缺少 DemonID"));
    }
    let command_id = normalized.get(COMMAND_ID_KEY).and_then(Value::as_str).unwrap_or_default();
    if command_id.trim().is_empty() {
        return Err(ToolError::invalid("agent.task 缺少 CommandID"));
    }

    serde_json::from_value(Value::Object(normalized))
        .map_err(|error| ToolError::invalid(format!("agent.task 参数不合法：{error}")))
}

/// 把任务体里的单个标量字段归一成字符串。
///
/// - 字符串：原样保留；
/// - JSON 数字 / 布尔：转成对应文本（脚本调用常把 `CommandID` 写成 `15`）；
/// - 缺失 / null：填入 `default`；
/// - 对象 / 数组：原样留下，交给 serde 报类型错误，避免静默吞掉坏参数。
fn normalize_task_scalar(object: &mut Map<String, Value>, key: &str, default: &str) {
    match object.get(key) {
        Some(Value::String(_)) => {}
        Some(Value::Number(number)) => {
            object.insert(key.to_owned(), Value::String(number.to_string()));
        }
        Some(Value::Bool(flag)) => {
            object.insert(key.to_owned(), Value::String(flag.to_string()));
        }
        Some(Value::Null) | None => {
            object.insert(key.to_owned(), Value::String(default.to_owned()));
        }
        Some(_) => {}
    }
}

/// 解析 `credential.create` 的参数并完成全部字段校验。
pub fn parse_credential_create_params(params: &Value) -> Result<CredentialCreateParams, ToolError> {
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

    let metadata = parse_credential_metadata(params)?;
    // 校验顺序与旧实现一致：kind 不报错，port 在可选字符串字段之前解析。
    let kind = credential_optional_string(params, "kind");
    let port = parse_credential_port(params)?;
    Ok(CredentialCreateParams {
        name: name.to_owned(),
        content: content.to_owned(),
        metadata,
        kind,
        port,
        host: credential_optional_string(params, "host"),
        protocol: credential_optional_string(params, "protocol"),
        domain: credential_optional_string(params, "domain"),
        secret_kind: credential_optional_string(params, "secret_kind"),
    })
}

/// 读取 `credential.create` 的 `metadata` 对象；缺省为空对象，类型不符报错。
fn parse_credential_metadata(params: &Value) -> Result<Map<String, Value>, ToolError> {
    match params.get("metadata") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(object)) => Ok(object.clone()),
        Some(_) => Err(ToolError::invalid("参数 `metadata` 必须是 JSON 对象")),
    }
}

/// 读取可选字符串：缺省、空串或纯空白都视为未提供。
fn credential_optional_string(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// 解析可选端口号，同时接受 JSON 数字与数字字符串；越界直接报错。
fn parse_credential_port(params: &Value) -> Result<Option<u16>, ToolError> {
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

/// `agent.task` 参数包装键：历史调用方会多包一层 `{"task": {...}}`。
const TASK_INFO_FIELD: &str = "task";

/// 任务体里参与归一化的四个标量字段名，与 `AgentTaskInfo` 的 serde 重命名一致。
const TASK_ID_KEY: &str = "TaskID";
const COMMAND_LINE_KEY: &str = "CommandLine";
const DEMON_ID_KEY: &str = "DemonID";
const COMMAND_ID_KEY: &str = "CommandID";

/// listener 动作。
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

    /// 把 `listener.mark` 的四个别名解析成启停动作。
    ///
    /// 不区分大小写并容忍首尾空白；`online` / `offline` 是旧前端对
    /// `start` / `stop` 的叫法。非法值直接报参数错误。
    pub fn parse_mark(raw: &str) -> Result<Self, ToolError> {
        let mark = raw.trim();
        if mark.eq_ignore_ascii_case(MARK_START) || mark.eq_ignore_ascii_case(MARK_ONLINE) {
            Ok(Self::Start)
        } else if mark.eq_ignore_ascii_case(MARK_STOP) || mark.eq_ignore_ascii_case(MARK_OFFLINE) {
            Ok(Self::Stop)
        } else {
            Err(ToolError::invalid(format!(
                "不支持的 mark `{mark}`；只能是 start/online/stop/offline"
            )))
        }
    }
}

/// `listener.mark` 别名：上线 / 启动。
const MARK_START: &str = "start";
/// `listener.mark` 别名：上线 / 启动。
const MARK_ONLINE: &str = "online";
/// `listener.mark` 别名：下线 / 停止。
const MARK_STOP: &str = "stop";
/// `listener.mark` 别名：下线 / 停止。
const MARK_OFFLINE: &str = "offline";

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

    /// 解析终止模式：显式 `mode` 优先且大小写不敏感；空串 / 缺省时看
    /// `force`；两者都没有按 graceful 处理。未知取值直接报参数错误。
    pub fn parse(mode: Option<&str>, force: Option<bool>) -> Result<Self, ToolError> {
        let Some(mode) = mode.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(if force.unwrap_or(false) { Self::Force } else { Self::Graceful });
        };
        match mode.to_ascii_lowercase().as_str() {
            KILL_MODE_GRACEFUL => Ok(Self::Graceful),
            KILL_MODE_FORCE => Ok(Self::Force),
            KILL_MODE_DEREGISTER => Ok(Self::Deregister),
            _ => Err(ToolError::invalid(format!(
                "agent.kill 不认识的 mode：{mode}（可用 graceful / force / deregister）"
            ))),
        }
    }
}

/// 终止模式字符串：只下发终止命令，等 agent 自己退出。
const KILL_MODE_GRACEFUL: &str = "graceful";
/// 终止模式字符串：下发终止命令后立即删除服务端记录。
const KILL_MODE_FORCE: &str = "force";
/// 终止模式字符串：不下发命令，只删服务端记录。
const KILL_MODE_DEREGISTER: &str = "deregister";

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

    /// [`crate::tools::ToolContext`] 需要按 trait object 持有通道，这里锁定 dyn 可用性。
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
    /// `listener.mark` 别名与 `agent.kill` 模式解析：别名/大小写/空白都按旧口径。
    #[test]
    fn mark_and_kill_mode_parsers_keep_legacy_semantics() {
        for raw in ["start", " Online ", "ONLINE"] {
            assert_eq!(ListenerAction::parse_mark(raw).unwrap(), ListenerAction::Start, "{raw:?}");
        }
        for raw in ["stop", " OFFLINE ", "Stop"] {
            assert_eq!(ListenerAction::parse_mark(raw).unwrap(), ListenerAction::Stop, "{raw:?}");
        }
        let error = ListenerAction::parse_mark(" pause ").unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("`pause`"));

        assert_eq!(
            AgentKillMode::parse(Some(" FORCE "), Some(false)).unwrap(),
            AgentKillMode::Force
        );
        assert_eq!(AgentKillMode::parse(None, Some(true)).unwrap(), AgentKillMode::Force);
        assert_eq!(AgentKillMode::parse(Some(""), Some(false)).unwrap(), AgentKillMode::Graceful);
        assert_eq!(AgentKillMode::parse(None, None).unwrap(), AgentKillMode::Graceful);
        let error = AgentKillMode::parse(Some("nuke"), None).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("nuke"));
    }

    /// listener 名称归一化共享同一口径：trim 后拒绝空名。
    #[test]
    fn listener_name_rules_normalize_and_reject_blank() {
        assert_eq!(normalize_listener_name("  alpha  ").unwrap(), "alpha");
        let error = normalize_listener_name(" \t ").unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "listener 名称不能为空");
    }

    /// `agent.task` 强类型解析：标量归一与必填字段校验保持旧文案。
    #[test]
    fn agent_task_info_parser_normalizes_scalars() {
        let info = parse_agent_task_info(&json!({
            "task": { "DemonID": 42, "CommandID": 4112 }
        }))
        .unwrap();
        assert_eq!(info.demon_id, "42");
        assert_eq!(info.command_id, "4112");
        assert_eq!(info.task_id, "");

        let error = parse_agent_task_info(&json!({ "CommandID": "15" })).unwrap_err();
        assert!(error.message.contains("DemonID"), "{}", error.message);
        let error = parse_agent_task_info(&json!({ "DemonID": "0000002A" })).unwrap_err();
        assert!(error.message.contains("CommandID"), "{}", error.message);
    }

    /// `credential.create` 参数校验顺序与错误文案保持旧口径。
    #[test]
    fn credential_create_parser_validates_and_trims() {
        let params = json!({
            "name": "  CORP\\jdoe ",
            "content": "secret",
            "metadata": { "custom": 1 },
            "port": "445"
        });
        let parsed = parse_credential_create_params(&params).unwrap();
        assert_eq!(parsed.name, "CORP\\jdoe");
        assert_eq!(parsed.content, "secret");
        assert_eq!(parsed.port, Some(445));
        assert_eq!(parsed.metadata["custom"], json!(1));

        let error =
            parse_credential_create_params(&json!({ "name": " ", "content": "x" })).unwrap_err();
        assert_eq!(error.message, "参数 `name` 不能为空");
        let error =
            parse_credential_create_params(&json!({ "name": "n", "content": "" })).unwrap_err();
        assert_eq!(error.message, "参数 `content` 不能为空");
        let error = parse_credential_create_params(&json!({
            "name": "n", "content": "x", "metadata": []
        }))
        .unwrap_err();
        assert_eq!(error.message, "参数 `metadata` 必须是 JSON 对象");
        let error = parse_credential_create_params(&json!({
            "name": "n", "content": "x", "port": 70000
        }))
        .unwrap_err();
        assert!(error.message.contains("port"), "{}", error.message);
    }
}
