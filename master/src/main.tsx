// 前端入口：挂载 React 应用并注入全局 Toast 能力。
//
// v2 为单进程单二进制：界面与 core 同进程，启动时不再有「同步连接配置到
// Rust 侧」这一步，直接渲染即可。
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ToastProvider } from "./components/ui/toast";
import { applyTheme, installThemeSync, loadTheme } from "./lib/theme";
import "./index.css";

// 首屏渲染前套上已保存主题，避免先闪一帧浅色；随后监听系统深浅色变化（仅 system 模式生效）。
applyTheme(loadTheme());
installThemeSync();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ToastProvider>
      <App />
    </ToastProvider>
  </React.StrictMode>,
);
