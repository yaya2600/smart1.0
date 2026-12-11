// Vite 前端构建配置：React 插件 + Tailwind v4 插件 + Tauri 开发服务器约定。
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

/**
 * 生成界面可读的构建时间戳（北京时间）。
 * 目的：状态栏显示“这个 exe 是哪次构建的”，避免旧二进制冒充新界面。
 */
function buildStamp(): string {
  return new Date().toLocaleString("zh-CN", {
    timeZone: "Asia/Shanghai",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

export default defineConfig({
  plugins: [react(), tailwindcss()],
  define: {
    // 构建期常量：每次 pnpm build / tauri build 都会刷新。
    __BUILD_STAMP__: JSON.stringify(buildStamp()),
  },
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
    rollupOptions: {
      output: {
        // 按第三方重依赖拆包，避免首屏生成 1.3 MB 单体 chunk，提升浏览器缓存与解析速度。
        manualChunks(id) {
          if (!id.includes("node_modules")) return undefined;
          if (id.includes("@xterm/")) return "vendor-xterm";
          if (id.includes("react-markdown") || id.includes("remark-") || id.includes("micromark") || id.includes("mdast") || id.includes("hast") || id.includes("unist")) {
            return "vendor-markdown";
          }
          if (id.includes("lucide-react")) return "vendor-icons";
          if (id.includes("@radix-ui/")) return "vendor-radix";
          if (id.includes("react-dom") || id.includes("react-router") || id.includes("/react/")) {
            return "vendor-react";
          }
          return undefined;
        },
      },
    },
  },
});
