//! 文件管理共用的剪贴板写入：优先 Tauri 命令，失败回落浏览器 Clipboard API。
//!
//! 两条写法分别来自旧 FileBrowser 与 SftpBrowser，合并后两端共用同一实现。

import { invoke } from "@tauri-apps/api/core";

import { CMD } from "../../../lib/commands.ts";

/** 写入系统剪贴板；Tauri 命令与浏览器 API 都失败时返回 false。 */
export async function copyClipboardText(text: string): Promise<boolean> {
  try {
    await invoke<void>(CMD.systemClipboardWriteText, { text });
    return true;
  } catch {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }
}
