/**
 * SFTP 文件面板的 Tauri 桥。
 *
 * 只用 `commands.ts` 的 `call`，页面里禁止 fetch / XHR / WebSocket；
 * 参数键一律 camelCase（Rust 侧 `#[tauri::command]` 默认按 camelCase 解析）。
 * 返回形状与 `master/src-tauri/src/commands/remote_sftp.rs` 一一对应。
 */

import { CMD, call } from "./commands";

/** 一条远端目录项；字段名与 Rust 侧 `SftpEntry` 的 camelCase 序列化一致。 */
export interface SftpEntry {
  /** 文件名（不含路径）。 */
  name: string;
  /** 远端绝对路径。 */
  path: string;
  /** true=目录，false=普通文件。 */
  isDir: boolean;
  /** 文件字节数；目录通常为 0。 */
  size: number;
  /** 修改时刻（Unix 毫秒）；后端拿不到时为 0。 */
  modifiedUnixMs: number;
}

/** SFTP 全部入口；会话 id 来自 `remote_status` 快照。 */
export const sftpApi = {
  /** 列目录；path 必须是绝对路径。 */
  list: (sessionId: number, path: string): Promise<SftpEntry[]> =>
    call<SftpEntry[]>(CMD.remoteSftpList, { sessionId, path }),

  /** 按偏移读一段，返回 base64；len 由调用方按 256 KiB 分块。 */
  read: (sessionId: number, path: string, offset: number, len: number): Promise<string> =>
    call<string>(CMD.remoteSftpRead, { sessionId, path, offset, len }),

  /** 按偏移写一段；truncate=true 表示先把文件截断到 offset。 */
  write: (
    sessionId: number,
    path: string,
    offset: number,
    dataBase64: string,
    truncate: boolean,
  ): Promise<void> =>
    call<void>(CMD.remoteSftpWrite, { sessionId, path, offset, dataBase64, truncate }),

  /** 新建目录。 */
  mkdir: (sessionId: number, path: string): Promise<void> =>
    call<void>(CMD.remoteSftpMkdir, { sessionId, path }),

  /** 删除文件或目录；目录必须显式带 isDir=true。 */
  remove: (sessionId: number, path: string, isDir: boolean): Promise<void> =>
    call<void>(CMD.remoteSftpRemove, { sessionId, path, isDir }),

  /** 重命名 / 移动；from / to 都是绝对路径。 */
  rename: (sessionId: number, from: string, to: string): Promise<void> =>
    call<void>(CMD.remoteSftpRename, { sessionId, from, to }),
};