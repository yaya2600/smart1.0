//! 剪贴板写入封装：对话里的正文复制与代码块复制共用一份实现。

/** 把文本写入系统剪贴板；返回是否成功，由调用方决定提示文案。 */
// 优先用异步 Clipboard API（Tauri 的 tauri.localhost 属于安全上下文）；
// WebView2 旧版本或权限被拒时退回 textarea + execCommand，避免按钮变成死路。
export async function writeClipboardText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // 继续走下面的兜底路径，不在这里提示，避免同一次点击弹两条错误。
  }

  const helper = document.createElement("textarea");
  helper.value = text;
  helper.setAttribute("readonly", "");
  // 固定在视口外并隐藏，避免页面因插入临时节点产生滚动或闪烁。
  helper.style.position = "fixed";
  helper.style.top = "0";
  helper.style.left = "-9999px";
  document.body.appendChild(helper);
  helper.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch {
    copied = false;
  } finally {
    document.body.removeChild(helper);
  }
  return copied;
}
