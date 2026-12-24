# Qimen

跨平台连接工作台：SSH 终端 + 数据库客户端 + Redis 客户端，另带集群部署编排、烧录、压测等工具。基于 Tauri 2（Rust）+ React 19，支持 macOS（Universal）和 Windows。

## 下载

到 [Releases](../../releases) 下载最新版本：macOS 用 `.dmg`，Windows 用 `-setup.exe`。装好之后程序会自己检查新版本（设置 → 版本与更新）。

> **macOS 装好后请去掉下载隔离属性**（现在还没做 Apple 签名公证）：把 `Qimen.app` 拖进「应用程序」后，在终端执行
> `xattr -dr com.apple.quarantine /Applications/Qimen.app`。不去掉的话 macOS 会把程序放到只读的临时位置（App Translocation）里跑，自动更新会装不上。

## 开发

```bash
npm ci
npm run tauri:dev       # 开发（端口 1430，数据目录和装好的正式版分开）
npm run lint            # eslint + tsc
cd src-tauri && cargo test
npx playwright test     # 界面测试
```

需要 Node.js 20+ 和 Rust（版本由 `src-tauri/rust-toolchain.toml` 锁定）。

## 打包与发版

- macOS：`npm run build:mac`
- Windows：见 [docs/build-windows.md](docs/build-windows.md)
- 发布新版本 / 自动更新：见 [docs/release.md](docs/release.md)

打包需要更新包签名私钥（不在仓库里）。
