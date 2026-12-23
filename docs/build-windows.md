# 在 Windows 上打包 Qimen

适用于 Windows 10 1803+ / Windows 11 x64。第一次准备环境约 30 分钟，之后每次打包约 3–5 分钟。

## 1. 一次性准备

1. **Visual Studio 2022 Build Tools**（Rust 在 Windows 上需要 MSVC 编译器）
   - 下载：https://visualstudio.microsoft.com/zh-hans/visual-cpp-build-tools/
   - 安装时勾选「**使用 C++ 的桌面开发**」，右侧确保选中 *MSVC v143* 和 *Windows 11 SDK*（或 Windows 10 SDK）
2. **Rust**
   - 下载运行 https://rustup.rs 的 `rustup-init.exe`，全部默认（会选 `x86_64-pc-windows-msvc`）
   - 不用手动选版本：项目里的 `src-tauri/rust-toolchain.toml` 会自动安装和 Mac 一致的 Rust 版本
3. **Node.js 20 或更高**（LTS 即可）：https://nodejs.org/zh-cn
4. **Git**：https://git-scm.com/download/win
5. WebView2：Windows 10/11 一般已自带，无需安装

装完后**重新打开**一个 PowerShell，检查：

```powershell
rustc -V
node -v
git --version
```

## 2. 获取代码

把 Mac 上的项目目录拷到 Windows（U 盘 / 共享盘 / git 仓库均可）。**不要拷 `node_modules`、`dist`、`src-tauri/target`**（它们是平台相关的，会在 Windows 上重新生成）。

> 路径建议用纯英文、无空格，例如 `C:\src\qimen`，可避开部分工具链的路径问题。

## 3. 打包

先准备**更新包签名私钥**（和 Mac 上用的是同一把，见 `docs/release.md`）：把 Mac 上的 `~/.tauri/qimen.key` 拷到 Windows 的 `%USERPROFILE%\.tauri\qimen.key`；或者每次打包前在 PowerShell 里设：

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = "C:\path\to\qimen.key"
```

没有私钥时打包会直接停下并提示（不签名的包装上之后收不到自动更新）。

```powershell
cd C:\src\qimen
npm ci                       # 严格按 package-lock.json 安装，保证和 Mac 版本一致
npm run build:win            # 在线版：安装时自动下载 WebView2（如缺失）
npm run build:win-offline    # 离线版：内置 WebView2 离线安装器，适合无外网的内网环境（安装包约大 130MB）
```

产物位置：

```
src-tauri\target\release\bundle\nsis\Qimen_0.1.0_x64-setup.exe
```

（两个命令输出同名文件，先打一个拷走再打另一个。）旁边的 `Qimen_<版本>_x64-setup.exe.sig` 是自动更新要用的签名，发布时一起上传（见 `docs/release.md`）。

## 4. 验证

1. 运行 `Qimen_0.1.0_x64-setup.exe` 安装（默认装到当前用户，不需要管理员权限）
2. 打开 Qimen，新建一个分组和一个 SSH 连接，填写密码后保存
3. 关闭再打开，连接仍在；编辑连接时密码框显示「已加密保存」
4. 打开「控制面板 → 凭据管理器 → Windows 凭据」，应只有一条 `com.qimen.app` 的条目（主密钥），没有逐个连接的密码
5. 数据文件位置：`%APPDATA%\com.qimen.app\qimen.db`；日志：`%LOCALAPPDATA%\com.qimen.app\logs\`

## 5. 常见问题

| 现象 | 处理 |
|---|---|
| `link.exe not found` | Build Tools 没勾「使用 C++ 的桌面开发」，重新运行安装器补装 |
| 安装时 SmartScreen 提示「Windows 已保护你的电脑」 | 未做代码签名导致。点「更多信息 → 仍要运行」。正式发布需购买代码签名证书 |
| `npm ci` 报 lock 文件不一致 | 不要在 Windows 上运行 `npm install`（会改 lock 文件），用 `npm ci` |
| 打包时下载 NSIS / WebView2 失败 | 首次打包需要访问 GitHub 下载 NSIS 工具；网络受限时配置代理后重试 |
