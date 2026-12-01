import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import process from "node:process";

const host = process.env.TAURI_DEV_HOST;

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [react(), tailwindcss()],

  // Tauri 开发约定：不清屏（保留 Rust 报错）、固定端口、不监听 src-tauri
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    // QIMEN_NO_WATCH=1：关闭文件监听（UI 测试用；机器上有挂死的卷时 FSEvents 会阻塞启动）
    watch: process.env.QIMEN_NO_WATCH ? null : { ignored: ["**/src-tauri/**"] },
  },
  // 与 Tauri 支持的最低 WebView 对齐：macOS 10.15 的 Safari 13、Windows 的 WebView2 (Chromium)
  build: { target: ["es2020", "safari13", "chrome105"] },
}));
