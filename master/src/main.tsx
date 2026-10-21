// 前端入口：挂载 React 应用并注入全局 Toast 能力。
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ToastProvider } from "./components/ui/toast";
import { applyConnection, loadConnection } from "./lib/apiClient";
import "./index.css";

// 启动流程：先把本地保存的连接配置同步到 Rust 侧托管状态，再挂载界面。
// 必须先完成同步：否则首轮会话请求可能仍使用上一次的旧配置，
// 导致「配置已改但页面仍显示旧数据」的竞态。同步失败也继续渲染，
// 由首页空态提示用户检查连接，不在这里吞掉界面。
async function bootstrap(): Promise<void> {
  try {
    await applyConnection(loadConnection());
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
