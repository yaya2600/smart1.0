//! 系统剪贴板统一封装：所有页面复制按钮共用同一写入/读取路径。
//!
//! 写入顺序：原生 Tauri 命令（不走 WebView 权限）→ 浏览器 Clipboard API →
//! textarea + execCommand（WebView2 旧版本或权限被拒时兜底）。
//! 读取顺序：原生 Tauri 命令 → 浏览器 Clipboard API；全部失败返回空串。

import { CMD, call } from "./commands";

/** 把文本写入系统剪贴板；成功返回 true，全部路径失败返回 false。 */
export async function writeClipboardText(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    await call<void>(CMD.systemClipboardWriteText, { text });
    return true;
  } catch {
    // 非 Tauri 环境或原生剪贴板被占用：继续回落浏览器 API。
  }
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // 权限被拒：继续走 textarea 兜底，避免按钮变成死路。
  }
  try {
    const helper = document.createElement("textarea");
    helper.value = text;
    helper.setAttribute("readonly", "");
    helper.style.position = "fixed";
    helper.style.top = "0";
    helper.style.left = "-9999px";
    document.body.appendChild(helper);
    helper.select();
    try {
      return document.execCommand("copy");
    } finally {
      document.body.removeChild(helper);
    }
  } catch {
    return false;
  }
}

/** 读取系统剪贴板文本；无内容或全部路径失败返回空串。 */
export async function readClipboardText(): Promise<string> {
  try {
    const text = await call<string | null>(CMD.systemClipboardReadText);
    if (typeof text === "string") return text;
  } catch {
    // 非 Tauri 环境：回落浏览器 API。
  }
  try {
    return await navigator.clipboard.readText();
  } catch {
    return "";
  }
}
