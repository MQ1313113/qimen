import { defineConfig, devices } from "@playwright/test";

// 前端 UI 测试：WebKit（与 macOS 上 Tauri 使用的 WKWebView 同引擎）+ 模拟 IPC。
export default defineConfig({
  testDir: "e2e",
  use: { baseURL: "http://localhost:1430", viewport: { width: 1280, height: 800 }, locale: "zh-CN" },
  projects: [{ name: "webkit", use: { ...devices["Desktop Safari"], viewport: { width: 1280, height: 800 } } }],
  // 测试不需要 HMR：关掉文件监听，避免 FSEvents 在异常挂载下阻塞启动
  webServer: { command: "QIMEN_NO_WATCH=1 npm run dev", url: "http://localhost:1430", reuseExistingServer: true, timeout: 60000 },
});
