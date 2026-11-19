// 前端入口：挂载 React 应用并注入全局 Toast 能力。
//
// v2 为单进程单二进制：界面与 core 同进程，启动时不再有「同步连接配置到
// Rust 侧」这一步，直接渲染即可。
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ToastProvider } from "./components/ui/toast";
import "./index.css";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ToastProvider>
      <App />
    </ToastProvider>
  </React.StrictMode>,
);
