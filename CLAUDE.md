# Qimen

跨平台连接工作台：SSH 终端 + 数据库客户端 + Redis 客户端。用中文沟通。

## 目标与原则

- 同时出 **macOS（Universal）和 Windows** 安装包；Windows 包由用户在自己的 Windows 电脑上打（`docs/build-windows.md`），不用 CI。
- 用户要求：技术和功能实现都要「**最好、最兼容、最稳定**」。选型时优先兼容老服务端、优先稳定版本。
- 交互参考：SSH 学 Xshell / MobaXterm；数据库和 Redis 学 Navicat / TablePlus。
- 完整方案见 `docs/design.md`（当前 v0.3）。里程碑：M0 骨架 ✅ → M1 SSH → M2 Redis → M3 DB 第一批 → M4 DB 第二批 + JDBC 桥 → M5 打磨。

## 技术栈

- Tauri **2.12.x**（Rust crate `tauri ~2.12`，npm `@tauri-apps/api`/`cli` 精确锁 2.12.x）。2.13 刚发布时插件未跟上，**升级时前后端必须同步**，否则打包报版本不一致。
- 后端 Rust（`src-tauri/`，工具链由 `rust-toolchain.toml` 锁定）；前端 React 19 + TS + Vite + Tailwind 4 + zustand + Radix。
- Rust 通过 Homebrew 的 rustup 安装，PATH 需包含 `/opt/homebrew/opt/rustup/bin`（已写入 `~/.zshrc`；非交互 shell 里要手动 export）。

## 常用命令

```bash
export PATH=/opt/homebrew/opt/rustup/bin:$PATH
npm run tauri dev          # 开发（DeskCode 服务面板里已注册为「Qimen 开发版」）
npm run lint               # eslint + tsc
npx playwright test        # 前端 UI 测试（WebKit + 模拟 IPC，需 1420 端口的 vite）
cd src-tauri && cargo test && cargo clippy --all-targets -- -D warnings
cargo test -- --ignored keyring   # 真实钥匙串往返测试
npm run build:mac          # macOS Universal .app + .dmg
```

## 代码约定

- 凭据：系统凭据库只存一把主密钥（service `com.qimen.app`）；密码/私钥 AES-256-GCM 加密存 SQLite `secrets` 表。**明文只进不出**，不要新增把明文返回前端的命令。
- 配置库迁移在 `src-tauri/src/store/migrations.rs`，**只追加，不改已发布的迁移**。
- 后端错误统一 `AppError`（序列化为 `{code, message}`，message 直接给用户看，用中文）。
- 日志不得包含密码；连接串先过 `logging::redact_url`。
- 新增 IPC 命令时同步改 `src/lib/ipc.ts` 和 `e2e/mock-ipc.js`。
- 快捷键用 `useShortcuts`，`mod` = macOS ⌘ / Windows Ctrl。
