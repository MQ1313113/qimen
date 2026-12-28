# 发布新版本 / 自动更新

Qimen 的自动更新走 **GitHub Releases**：程序启动 30 秒后（一天最多一次）以及设置页「版本与更新 → 检查更新」时，去读仓库最新 Release 里的 `latest.json`；有更新的版本就提示用户，用户点了才下载，下载完校验**更新包签名**，通过才安装。

## 一条命令发布（推荐，每次推送都跑）

```bash
npm run release
```

工作区先提交干净、在 `main` 上，然后它会：

1. 当前版本已经发布过就自动把 patch 版本号 +1（`package.json`、`tauri.conf.json`、`Cargo.toml` 和两个 lock 文件一起改）；还没有 tag 就用当前版本号
2. 打 macOS Universal 包（`npm run build:mac`）
3. 生成 `latest.json`（更新说明默认用上次发布以来的提交标题）
4. 提交「发布 vX.Y.Z」、推送 `main`、打 tag `vX.Y.Z` 并推送
5. `gh release create` 直接发布，带上 `latest.json`、`Qimen.app.tar.gz(.sig)`、`Qimen_<版本>_universal.dmg`

常用选项：

- `npm run release -- --notes "这一版的说明"`，或 `--notes-file 说明.txt`
- `npm run release -- --bump minor`（或 `major`）——手动指定升哪一位
- `npm run release -- --win ~/qimen-win`——把同一版本的 Windows 安装包（`Qimen_<版本>_x64-setup.exe` 和 `.sig`）一起发出去；不写时自动看 `~/qimen-win` 里有没有
- `npm run release -- --skip-build`——用已经打好的包（不重新打包）

打包失败时会把版本号改回去、什么都不推。没带 Windows 包时只发 macOS，Windows 用户这一版收不到更新。

下面的手动步骤留着备用。

## 一次性准备

### 1. 签名密钥（已经生成，千万别丢、别提交）

- 私钥：`~/.tauri/qimen.key`（本机；**不要拷进仓库、不要上传 GitHub、不要放进任何备份压缩包**）
- 公钥：已经写进 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`
- 私钥丢了就没法再签更新包：已经装了旧版本的用户只能手动下载新安装包（新版要换公钥重新发）。**请把 `~/.tauri/qimen.key` 备份到安全的地方。**
- 换了电脑打包：把 `qimen.key` 拷到新电脑的 `~/.tauri/qimen.key`（或设环境变量 `TAURI_SIGNING_PRIVATE_KEY` 指向它）。
- 在 Windows 上打包也要用同一把私钥（`$env:TAURI_SIGNING_PRIVATE_KEY = "C:\path\qimen.key"`，密码留空）。

### 2. 把代码传到 GitHub

1. 在 GitHub 建一个仓库（建议就叫 `qimen`，公开 / 私有都行——**私有仓库**的话自动更新读不到 `latest.json`，需要额外配 token，现在没做；要自动更新请用公开仓库）。
2. 在本机把更新源改成你的仓库：

   ```bash
   npm run update:repo -- <GitHub 用户名>/<仓库名>
   ```

   会把 `src-tauri/tauri.conf.json` 里的 `endpoints` 改成 `https://github.com/<用户名>/<仓库名>/releases/latest/download/latest.json`。
3. 推上去：

   ```bash
   git remote add origin https://github.com/<用户名>/<仓库名>.git
   git push -u origin main
   ```

上传前的检查：

- **不要提交**：`~/.tauri/qimen.key`、`.env*`、`*.key`（`.gitignore` 已经排除了）、`src-tauri/target/`、`node_modules/`、`dist/`、`test-results/`。
- 仓库里的连接、部署配置都不在代码里（在本机的数据目录），不会被带上去。测试里的 IP / 域名都是示例。
- 第一次发版后，**把 `latest.json` 也要传到 Release 里**（没有它旧版查不到更新）。

## 发一个版本

假设版本号从 `0.1.0` 升到 `0.2.0`：

### 1. 改版本号（三处一起改）

```bash
npm run version:set -- 0.2.0
```

改的是 `package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`，三处必须一致（有单元测试守着）。

### 2. 在 Mac 上打 macOS 包

```bash
npm run build:mac
```

`scripts/tauri-build.mjs` 会自动把 `~/.tauri/qimen.key` 填进 `TAURI_SIGNING_PRIVATE_KEY`。产物在 `src-tauri/target/universal-apple-darwin/release/bundle/`：

- `dmg/Qimen_0.2.0_universal.dmg` —— 给人手动下载安装的
- `macos/Qimen.app.tar.gz`、`macos/Qimen.app.tar.gz.sig` —— 自动更新用的（Universal，Intel 和 Apple 芯片共用一个）

### 3. 在 Windows 电脑上打 Windows 包

按 `docs/build-windows.md` 准备好环境，设好签名私钥（见上），然后：

```powershell
npm run build:win
```

产物在 `src-tauri\target\release\bundle\nsis\`：

- `Qimen_0.2.0_x64-setup.exe`、`Qimen_0.2.0_x64-setup.exe.sig`

（Windows 上自动更新会用这个安装包静默升级并自己重启 Qimen；macOS 上装完后用户在设置页点「立即重启」。）

### 4. 生成 `latest.json`

把 Windows 打好的 `nsis` 目录拷到 Mac（比如 `~/qimen-win/`），然后：

```bash
node scripts/make-latest-json.mjs \
  --mac src-tauri/target/universal-apple-darwin/release/bundle/macos \
  --win ~/qimen-win \
  --notes-file 这一版的更新说明.txt
```

会生成 `latest.json`（`--out` 可以指定别的位置）。不传 `--win` 也会生成，但只有 macOS 的条目——Windows 用户这次收不到更新。`--notes` 也可以直接写说明文字，会显示在设置页的更新提示里。

### 5. 建 GitHub Release 并上传

1. GitHub 仓库 → Releases → Draft a new release
2. Tag：`v0.2.0`（要和版本号一致，带 `v` 前缀）
3. 上传下面这些文件（**一个都不能少**）：
   - `latest.json`（自动更新找它）
   - `Qimen.app.tar.gz`、`Qimen.app.tar.gz.sig`
   - `Qimen_0.2.0_x64-setup.exe`、`Qimen_0.2.0_x64-setup.exe.sig`
   - 给手动下载用的 `Qimen_0.2.0_universal.dmg`（可选）
4. 点 Publish release。

### 6. 验证

1. 在装了旧版本（比如 0.1.0）的电脑上打开 Qimen → 设置 →「版本与更新」→ 检查更新
2. 应该显示「发现新版本 v0.2.0」、更新说明，点「下载并安装」→ 进度走完 →「立即重启」
3. 重启后设置里版本号变成 0.2.0

## 常见问题：自动更新报「Read-only file system」/「App Translocation」

原因：直接从 `.dmg` 安装盘里双击打开的 Qimen（或者带着隔离属性、没有放进「应用程序」的），macOS 会把它放到
`/private/var/folders/…/T/AppTranslocation/…` 这个**只读**的临时位置运行——程序替换不了自己，自动更新装不上
（诊断：`ps` 里 Qimen 的路径是 `…/AppTranslocation/…`，`mount | grep Qimen` 能看到安装盘还挂着）。
解决办法：退出 Qimen，在访达里**推出 Qimen 的安装盘**，把 `Qimen.app` 拖进「应用程序」，从那里打开。
如果已经是从「应用程序」打开的还是这样，再执行

```bash
xattr -dr com.apple.quarantine /Applications/Qimen.app
```

程序检测到自己在 App Translocation 里时也会提示上面这些。
彻底解决要等做 Apple 开发者签名 + 公证（见 CLAUDE.md 的 M5）。

## 说明

- **更新源地址是在打包时编进程序里的**：改了 `npm run update:repo` 之后要重新打包才生效。
- 启动时自动检查只有「检查」，不会自己下载安装（设置页「版本与更新」里可以关掉自动检查）。
- 包里的 `latest.json` 找不到（404）、网络不通、签名不对各有中文提示，不会装错东西。
- 国内直连 GitHub 经常超时：检查更新和下载更新包时，除了直连，还会同时试几个 GitHub 加速镜像（`src-tauri/src/updater.rs` 的 `MIRRORS`：`ghproxy.net`、`gh-proxy.com`、`gh-proxy.org`，前缀式，把 GitHub 地址原样接在后面），谁先正常回应就用谁；下载到一半断了会换下一个源、用 Range 接着下。镜像只是搬运，更新包仍然按程序里的公钥验签，签名里的版本号也要和清单一致。镜像都连不上时才会报「连接更新服务器超时 / 连不上更新服务器」。
