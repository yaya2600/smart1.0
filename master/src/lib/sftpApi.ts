/**
 * SFTP 文件面板的 Tauri 桥。
 *
 * 只用 `commands.ts` 的 `call`，页面里禁止 fetch / XHR / WebSocket；
 * 参数键一律 camelCase（Rust 侧 `#[tauri::command]` 默认按 camelCase 解析）。
 * 返回形状与 `master/src-tauri/src/commands/remote_sftp.rs` 一一对应。
 */

import { invoke } from "@tauri-apps/api/core";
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

/** SFTP 全部入口；读写全程走 Tauri 2 原生二进制 IPC（零 Base64）。 */
export const sftpApi = {
  /** 获取远端默认目录（通常为登录用户主目录）。 */
  pwd: (sessionId: number): Promise<string> => call<string>(CMD.remoteSftpPwd, { sessionId }),

  /** 列目录；path 必须是绝对路径。 */
  list: (sessionId: number, path: string): Promise<SftpEntry[]> =>
    call<SftpEntry[]>(CMD.remoteSftpList, { sessionId, path }),

  /** 按偏移读一段原始字节（Tauri 2 ipc::Response 直传 ArrayBuffer，零 Base64）。 */
  read: async (sessionId: number, path: string, offset: number, len: number): Promise<Uint8Array> => {
    const raw = await call<ArrayBuffer | Uint8Array>(CMD.remoteSftpRead, { sessionId, path, offset, len });
    return raw instanceof Uint8Array ? raw : new Uint8Array(raw);
  },

  /** 按偏移写一段原始字节（Tauri 2 ipc::Request 原始体，零 Base64）。 */
  write: (
    sessionId: number,
    path: string,
    offset: number,
    data: Uint8Array,
    truncate: boolean,
  ): Promise<void> => {
    // 规整非零 byteOffset 的 subarray 视图，防止底层 IPC 误发整个共享 ArrayBuffer。
    const body =
      data.byteOffset === 0 && data.byteLength === data.buffer.byteLength ? data : data.slice();
    return invoke<void>(CMD.remoteSftpWrite, body, {
      headers: {
        "x-session-id": String(sessionId),
        "x-path": encodeURIComponent(path),
        "x-offset": String(offset),
        "x-truncate": truncate ? "1" : "0",
      },
    });
  },

  /** 新建目录。 */
  mkdir: (sessionId: number, path: string): Promise<void> =>
    call<void>(CMD.remoteSftpMkdir, { sessionId, path }),

  /** 删除文件或目录；目录必须显式带 isDir=true。 */
  remove: (sessionId: number, path: string, isDir: boolean): Promise<void> =>
    call<void>(CMD.remoteSftpRemove, { sessionId, path, isDir }),

  /** 重命名 / 移动；from / to 都是绝对路径。 */
  rename: (sessionId: number, from: string, to: string): Promise<void> =>
    call<void>(CMD.remoteSftpRename, { sessionId, from, to }),

  /** 本地文件流式上传到远端 SFTP 路径（零 Base64，返回写入字节数）。 */
  uploadFile: (sessionId: number, localPath: string, remotePath: string): Promise<number> =>
    call<number>(CMD.remoteSftpUploadFile, { sessionId, localPath, remotePath }),

  /** 远端 SFTP 文件流式下载到本地路径（零 Base64，原子落盘，返回下载字节数）。 */
  downloadFile: (sessionId: number, remotePath: string, localPath: string): Promise<number> =>
    call<number>(CMD.remoteSftpDownloadFile, { sessionId, remotePath, localPath }),
};
