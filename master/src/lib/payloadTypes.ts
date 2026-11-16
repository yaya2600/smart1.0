// 载荷接口类型：与 `payload_list` / `payload_build` / `payload_job` 命令的返回结构一一对应。
// 字段命名保持 snake_case，与 Rust 侧 serde 序列化结果一致，避免多一层转换。

/** 目标 CPU 架构；teamserver 只接受这两个值。 */
export type PayloadArch = "x64" | "x86";

/**
 * 输出文件格式。
 *
 * - `exe` / `dll` / `bin`：Demon / Archon 的常规 PE、DLL、带加载头的 shellcode；
 * - `elf`：Phantom 在 Linux 构建机产出的可执行文件；
 * - `staged`：先落地再从监听器拉取后续 shellcode 的 stager，产物是 exe；
 * - `raw`：裸 shellcode，需要外部加载器注入，仅 x64 有 DllLdr 前置块。
 */
export type PayloadFormat = "exe" | "dll" | "bin" | "elf" | "staged" | "raw";

/** 可构建的 agent 类型；小写形式即 `payload_build` 的 agent 字段。 */
export type PayloadAgent = "demon" | "archon" | "phantom" | "specter";

/** `payload_list` 的单条记录，只包含构建成功的载荷。 */
export interface ApiPayloadSummary {
  /** 构建记录 ID，下载接口按它取产物 */
  id: string;
  /** 产物文件名，例如 `demon.x64.exe` */
  name: string;
  /** 目标架构：x64 / x86 */
  arch: string;
  /** 文件格式：exe / dll / bin / elf / staged / raw；历史数据可能是长名，故用 string */
  format: string;
  /** 载荷内嵌的回连监听器名；列表用它区分同名 agent 的不同回连口 */
  listener: string;
  /** RFC 3339 构建时间 */
  built_at: string;
  /** 产物字节数；历史记录可能为空 */
  size_bytes: number | null;
}

/** `payload_job` 的响应。 */
export interface ApiPayloadJobStatus {
  /** 构建任务 ID */
  job_id: string;
  /** 任务状态：pending / running / done / error */
  status: string;
  /** 构建时请求的 agent 类型，例如 `Specter` */
  agent_type: string;
  /** 构建成功后的载荷 ID；其余状态为 null */
  payload_id: string | null;
  /** 产物字节数；构建成功才有值 */
  size_bytes: number | null;
  /** 失败原因；成功时为 null */
  error: string | null;
  /** Archon DLL 的随机导出名；其他类型不返回该字段 */
  export_name?: string | null;
}

/** `payload_capabilities` 的响应：当前主机能构建什么。 */
export interface ApiPayloadCapabilities {
  /** Phantom 是否能在当前 teamserver 主机上构建；Windows 主机为 false */
  phantom_buildable: boolean;
  /** teamserver 所在操作系统标识，例如 windows / linux / macos */
  platform: string;
}

/** 提交构建时的请求体；可选字段缺省表示沿用 profile 默认值。 */
export interface PayloadBuildInput {
  /** 嵌入载荷的监听器名 */
  listener: string;
  /** 目标架构 */
  arch: PayloadArch;
  /** 输出格式 */
  format: PayloadFormat;
  /** agent 类型 */
  agent: PayloadAgent;
  /** 可选的休眠秒数 */
  sleep?: number;
  /** 可选的 AMSI/ETW 绕过模式 */
  amsi_etw?: "hwbp" | "patch" | "none";
}

/** 导入 Phantom 产物时的请求体；导入只接受 ELF。 */
export interface PayloadImportInput {
  /** 生成该产物所用的监听器名；决定界面权限与展示归属 */
  listener: string;
  /** 产物文件名，必须以 phantom 开头，服务端据此识别 agent 类型 */
  name: string;
  /** 原始 ELF 文件的 base64 文本 */
  artifact_base64: string;
}

/** `payload_import` 的返回结构。 */
export interface PayloadImportResult {
  /** 导入后的载荷 ID，可直接用于下载与删除 */
  payload_id: string;
  /** 服务端清洗后的最终文件名 */
  name: string;
  /** 产物字节数 */
  size_bytes: number;
}
