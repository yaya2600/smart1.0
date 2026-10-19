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
    port: 1420,
    strictPort: true,
  },
  build: {
    target: "chrome105",
    outDir: "dist",
  },
});
