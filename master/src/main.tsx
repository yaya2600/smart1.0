// 前端入口：挂载 React 应用并注入全局 Toast 能力。
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ToastProvider } from "./components/ui/toast";
import { applyConnection, loadConnection } from "./lib/apiClient";
import "./index.css";

// 启动时把本地保存的连接配置同步到 Rust 侧托管状态，否则首次请求
// api_get 会因「teamserver connection is not configured」而失败。
// 这里不阻塞渲染：同步在后台进行，失败时首页会自动回落到演示数据。
void applyConnection(loadConnection()).catch(() => {
  // 忽略：teamserver 未启动或配置异常时，界面走演示数据分支
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ToastProvider>
      <App />
    </ToastProvider>
  </React.StrictMode>,
);
