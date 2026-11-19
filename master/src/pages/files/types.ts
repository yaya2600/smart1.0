//! 文件传输页的共享类型定义（叶子模块，零 import）。
//!
//! 为什么单独拆出：本地栏、远端栏、历史记录三条子链路都要引用同一批形状，
//! 放在本文件可避免 `Files.tsx` ↔ `fileTransfer.ts` 之间互相导入形成环。

/** 传输方向：上传=本地→远端，下载=远端→本地。 */
export type TransferDirection = "upload" | "download";

/** 传输终态：只保留成功与失败；进行中的记录不落历史。 */
export type TransferStatus = "success" | "failed";

/** 本地目录项：由 `local_fs_list` 命令返回。 */
export interface LocalEntry {
  /** 文件或目录名（不含路径）。 */
  name: string;
  /** 完整绝对路径，供前端直接回传。 */
  path: string;
  /** true=目录，false=文件。 */
  isDir: boolean;
  /** 文件字节数；目录固定为 0。 */
  size: number;
  /** 最后修改时间（Unix 毫秒）；取不到时为 null。 */
  modifiedMs: number | null;
}

/** 本地目录列表：一次读取的完整结果。 */
export interface LocalListing {
  /** 实际读取的绝对路径（已规范化）。 */
  path: string;
  /** 上一级目录；已是根目录时为 null。 */
  parent: string | null;
  /** 目录项，目录在前、文件在后。 */
  entries: LocalEntry[];
}

/** 本地文件内容：base64 编码，供 `agent_upload` 直接使用。 */
export interface LocalFilePayload {
  /** 文件名（不含路径）。 */
  name: string;
  /** 文件字节数。 */
  size: number;
  /** 文件内容的 base64 文本。 */
  content: string;
}

/** 远端目录项：由 Demon 文件系统命令的文本表格解析而来。 */
export interface RemoteEntry {
  /** 文件或目录名（不含路径）。 */
  name: string;
  /** true=目录，false=文件。 */
  isDir: boolean;
  /** 人类可读的大小文本（由 agent 给出，可能为空串）。 */
  size: string;
  /** 人类可读的修改时间文本（`MM/DD/YYYY HH:mm`）。 */
  modified: string;
}

/** 远端目录列表；`path` 为 agent 回显的绝对路径，解析不到时为 null。 */
export interface RemoteListing {
  /** agent 回显的当前绝对路径；文本里没有 `Directory of` 行时为 null。 */
  path: string | null;
  /** 目录项。 */
  entries: RemoteEntry[];
}

/** 上传 / 下载共用的当前目标信息。 */
export interface TransferTarget {
  /** agent 短 id（8 位十六进制）。 */
  agentId: string;
  /** 本地目录绝对路径。 */
  localDir: string;
  /** 远端目录绝对路径。 */
  remoteDir: string;
}

/** 传输进度：上传与下载共用一套展示字段。 */
export interface TransferProgress {
  /** 已完成百分比（0..=100）。 */
  percent: number;
  /** 已传输字节数；未知时为 0。 */
  transferredBytes: number;
  /** 总字节数；未知时为 0。 */
  totalBytes: number;
  /** 当前文件名，用于进度条旁的文字说明。 */
  label: string;
  /** true=该次传输已失败，进度条显示失败色。 */
  failed: boolean;
}
