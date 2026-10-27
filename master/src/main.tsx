// 前端入口：挂载 React 应用并注入全局 Toast 能力。
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ToastProvider } from "./components/ui/toast";
import {
  AUTO_PINNED_FINGERPRINT_KEY,
  applyConnection,
  ensureConnectionFingerprint,
  fetchConnection,
  loadConnection,
  saveConnection,
} from "./lib/apiClient";
import "./index.css";

// 启动流程：先把本地保存的连接配置同步到 Rust 侧托管状态，再挂载界面。
// 必须先完成同步：否则首轮会话请求可能仍使用上一次的旧配置，
// 导致「配置已改但页面仍显示旧数据」的竞态。同步失败也继续渲染，
// 由首页空态提示用户检查连接，不在这里吞掉界面。
async function bootstrap(): Promise<void> {
  try {
    // 连接来源优先级：Rust 落盘的 connection.json > localStorage > 默认值。
    // connection.json 是跨 WebView profile 的权威来源；反过来先用
    // localStorage 会把换 profile 后残留的默认值写回磁盘，覆盖真实配置。
    const persisted = await fetchConnection().catch(() => null);
    const initial = persisted ?? loadConnection();
    // 连接自检：旧配置缺证书指纹时在这里补一次 TOFU 固定，
    // 否则自签 teamserver 只会报 “error sending request”，看不出原因。
    const resolved = await ensureConnectionFingerprint(initial);
    await applyConnection(resolved.connection);
    // 同步回 localStorage，保证刷新/离线预览时也能读到同一份配置。
    saveConnection(resolved.connection);
    if (resolved.autoPinnedFingerprint) {
      // 交给界面首帧提示一次；提示后即删，不跨窗口重复打扰。
      window.sessionStorage.setItem(AUTO_PINNED_FINGERPRINT_KEY, resolved.autoPinnedFingerprint);
    }
  } catch {
    // 忽略：Tauri 运行时缺失或配置异常时，首页会显示连接错误空态
  }
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <ToastProvider>
        <App />
      </ToastProvider>
    </React.StrictMode>,
  );
}

void bootstrap();
