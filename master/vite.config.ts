// Vite 前端构建配置：React 插件 + Tailwind v4 插件 + Tauri 开发服务器约定。
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  // Tauri 约定：不清屏、固定端口、暴露 TAURI_ 前缀环境变量
  clearScreen: false,
  envPrefix: ["TAURI_"],
  server: {
    // 双栈监听 "::"：WebView2 打开 localhost 时可能先走 ::1、再回落 127.0.0.1。
    // 只绑其中一个回环地址就会出现“localhost - 网络错误”。
    // 注意 devUrl 必须继续用 localhost：localStorage 按 origin 隔离，
    // 改成 127.0.0.1 会让用户已有会话“消失”。
    host: "::",
    port: 1420,
    strictPort: true,
  },
  build: {
    target: "chrome105",
    outDir: "dist",
  },
});
