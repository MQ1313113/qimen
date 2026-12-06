# Qimen

跨平台连接工作台：SSH 终端 + 数据库客户端 + Redis 客户端。用中文沟通。

## 目标与原则

- 同时出 **macOS（Universal）和 Windows** 安装包；Windows 包由用户在自己的 Windows 电脑上打（`docs/build-windows.md`），不用 CI。
- 用户要求：技术和功能实现都要「**最好、最兼容、最稳定**」。选型时优先兼容老服务端、优先稳定版本。
- 交互参考：SSH 学 Xshell / MobaXterm；数据库和 Redis 学 Navicat / TablePlus。
- 完整方案见 `docs/design.md`（当前 v0.6）。里程碑：M0 骨架 ✅ → M1 SSH ✅（终端 / 端口转发 / SFTP / 分屏 / rz-sz / 导入 / 备份 / 设置页）→ M2 Redis → M3 DB 第一批 → M4 DB 第二批 + JDBC 桥 → M5 打磨。
- M1 收尾时用户点名补齐的功能已全部完成（2026-12-01）；多会话命令广播和命令片段已完成（2026-12-05）；远程转发（服务器上监听 → 本机）和动态转发（本地 SOCKS5）已完成（2026-12-05）。会话恢复已完成（2026-12-05，重启后恢复标签和分屏布局，不恢复终端历史）。**终端底部的服务器状态栏已完成（2026-12-06，参考 MobaXterm）。**M5 剩余：签名公证、自动更新。
- M2 Redis：单机模式已可用（键树 / 类型化编辑 / 命令行 / 经 SSH 隧道，2026-12-01）。第一批体验功能已补（新建键、JSON 格式化、右键菜单、TTL 倒计时、大 key 截断提示与字段筛选、按模式批量删除、命令行补全、生产保护、MEMORY USAGE）。**集群和哨兵已支持（2026-12-05，在本机真实的哨兵组和 3 主 3 从集群上测过，含故障切换）**。**INFO 监控面板和慢日志已完成（2026-12-05，`redis/monitor.rs` + `src/features/redis/Monitor.tsx`）**：按数据节点取（`Backend::on_each_node`，集群是每个主节点），某个节点取不到只影响它自己那一行；指标换算在前端做；清空慢日志在生产连接上要确认。**Pub/Sub、值解码器、TLS 自定义证书已完成（2026-12-05）**；MONITOR、Protobuf 解码、读从节点还没做。
- M3 数据库第一批代码已收齐（2026-12-02）：框架 + **MySQL / MariaDB、ClickHouse、PostgreSQL / 人大金仓、SQLite、SQL Server 已可用**（对象树、数据网格排序 / 分页 / 筛选、结构页、SQL 编辑器 CodeMirror 6、多结果集、取消、历史、只读模式、生产保护）。PostgreSQL 走 PG 协议（PKG 驱动 + rustls），一个连接绑定一个库，「库」列表展示的是该库下的 schema；DDL 由系统目录拼出（PG 没有 SHOW CREATE TABLE）。SQL Server 走 TDS 协议（tiberius + 系统 TLS 库），**还没在真实 SQL Server 上跑过集成测试**（本机无 Docker，测试用 `QIMEN_MSSQL=host,port,user,password[,db]` 指向现成服务器）；**行内编辑、导出（CSV / Excel / SQL）、导入 CSV、表设计器（含新建表）、查询收藏、对象列表页已完成（2026-12-05）**；外键 / 主键变更 / 列顺序留后。查询收藏存在配置库 `query_favorites` 表（迁移 v3，按连接、连接删除时级联删），**已进 `.qimen-backup`（2026-12-06，用户要求）**；查询历史不在备份里。
- **M3.5 部署编排（脚本已入库并修过缺陷；用户 2026-12-05 决定：真机验证先不做，先把功能做出来）**：引擎核心已有（`src-tauri/src/deploy/`，见「部署引擎」一节）；**第一个部署包 ClickHouse 已完成（2026-12-06，`src-tauri/packs/clickhouse/`，节点侧渲染与旧版逐字节一致）**。**部署的保存、后端命令和界面已完成（2026-12-06，侧栏最上面的「连接 / 部署」开关进入）**。**第二个包 EMQX 已完成（2026-12-06，`src-tauri/packs/emqx/`）**。**MQ 拆成三个独立的包，Kafka、RocketMQ、RabbitMQ 都已完成（2026-12-06，`src-tauri/packs/kafka/`、`rocketmq/`、`rabbitmq/`）**。**Redis Cluster 包已完成（2026-12-06，`src-tauri/packs/redis/`）**。**MySQL InnoDB Cluster 包已完成（2026-12-06，`src-tauri/packs/mysql/`）——五套脚本的包都齐了**。**上传文件（附件）已完成（2026-12-06）：`file` 类型参数 + `action = "upload"`，已接进 Redis（离线镜像包）和 MySQL（三个安装包）**；**ClickHouse / EMQX / Kafka / RocketMQ / RabbitMQ 的离线镜像包也已接上（2026-12-06）**。**部署已进 `.qimen-backup`（2026-12-06，备份格式 v2；查询收藏和命令片段也一起进了）**。**执行记录落盘已完成（2026-12-06，`deploy/history.rs`）**。**用户 2026-12-06 要求：每个包都要支持三种装法——单台机器上「单机装」和「集群装」、多台机器上「集群装」。**第一批已完成（2026-12-06）：部署方式（`[[layout]]`）+ 7 个包的单节点 + Redis 单机版 + Redis / MySQL 的单机集群。第二批（2026-12-06）：引擎支持「一台服务器上预设多个节点」+ ClickHouse 的单机集群。第三批（2026-12-06）：EMQX / RabbitMQ / RocketMQ / Kafka 的单机集群。**至此 7 个包都支持单节点 / 单机集群 / 多机集群三种装法。**用户 2026-12-06 还定了一条：**无论单机还是集群，对外原则上只有一个入口**——有入口的包（ClickHouse / EMQX / RabbitMQ 的 HAProxy、MySQL 的 Router、RocketMQ 的 Proxy）单机集群只把入口的端口映射出来；Kafka 和 Redis Cluster 的协议要求客户端直连每个节点，做不到严格一个入口（应用里只填一个地址，但各节点端口要对外开），已向用户说明并得到同意。**同一台服务器上几套部署的冲突检查已完成（2026-12-06，`deploy/claims.rs`）**。**第八个包「服务器准备」（部署前置）已完成（2026-12-06，`src-tauri/packs/server/`，用户要求：环境检查、软件源、常用工具、Docker、Nginx、防火墙、SSH 端口、改密码、固定 IP；同日补了主机名、时区、对时、下发公钥、禁止密码登录）。****TLS 证书：用户 2026-12-06 定了「自己提供证书」（不做 Qimen 自动签）；EMQX、RabbitMQ、Kafka 已接上，其余包还没做。**五套集群部署脚本在仓库 `cluster/`（ClickHouse、EMQX、MQ〔Kafka / RocketMQ / RabbitMQ〕、MySQL、Redis）。`cluster/*.tar.gz` 是用户给的原始压缩包，**不要改**（离线回归拿它做对照）；用户自己的原件在 `../服务器底座脚本构建/服务器底座脚本构建/`。2026-12-05 已逐个修缺陷，并配了离线回归 `cluster/tests/run-all.sh`（不连任何主机）。**五套都还没在真实 Linux 节点上跑过**：需要用户提供 3～4 台测试机（本机 Docker 不可用）。方案是「部署包 + 通用引擎」（见 `docs/design.md` §5.5，v0.6 已按实际代码修订）：控制机侧逻辑用 Rust 重做（Windows 可用、复用 russh / 凭据库 / 跳板），节点侧保持 bash 并**在节点上渲染**（目前只有 MySQL 是节点渲染，其余四套迁移时要把渲染代码挪到节点侧）；后续新增产品只写 `pack.toml` + 节点脚本，不改 Rust。首批包顺序 ClickHouse → EMQX / MQ → Redis → MySQL。`cluster/` 目前没有提交进 git（是否提交待用户决定）。
- 侧栏树（连接树、Redis 键树、数据库对象树）**默认全部收起**，每个树的工具条上有一键「展开全部 / 收起全部」；新建连接、移入分组、新建键后自动展开对应路径；按模式过滤时 Redis 键树自动全展开。
- 「环境」简化为连接设置里的**「生产环境（危险操作需二次确认）」勾选框**：勾上 = env `prod`（标红 + 生产保护），不勾 = `local`。`test` 只作为旧数据 / 导入保留值，按普通处理，界面不再出现三选一下拉。
- 用户决定：SFTP「跟随终端目录」**不向 shell 注入命令**，只被动识别 OSC 7，另有「同步到终端目录」按钮（读服务器 `/proc`）。known_hosts：读系统文件、只写 Qimen 自己的文件。

## 技术栈

- Tauri **2.12.x**（Rust crate `tauri ~2.12`，npm `@tauri-apps/api`/`cli` 精确锁 2.12.x）。2.13 刚发布时插件未跟上，**升级时前后端必须同步**，否则打包报版本不一致。
- 后端 Rust（`src-tauri/`，工具链由 `rust-toolchain.toml` 锁定）；前端 React 19 + TS + Vite + Tailwind 4 + zustand + Radix。
- Rust 通过 Homebrew 的 rustup 安装，PATH 需包含 `/opt/homebrew/opt/rustup/bin`（已写入 `~/.zshrc`；非交互 shell 里要手动 export）。

## 常用命令

```bash
export PATH=/opt/homebrew/opt/rustup/bin:$PATH
npm run tauri dev          # 开发（DeskCode 服务面板里已注册为「Qimen 开发版」）
npm run lint               # eslint + tsc
npx playwright test        # 前端 UI 测试（WebKit + 模拟 IPC；复用 1420 端口已有的 vite，没有则以 QIMEN_NO_WATCH=1 自己起一个）
cargo test --lib db::itest -- --ignored --test-threads=1    # 数据库集成测试：自动起临时 mysqld / clickhouse / postgresql（brew install mysql clickhouse postgresql@17）；SQL Server 用 QIMEN_MSSQL=host,port,user,password[,db] 指向现成实例，没设就跳过
cd src-tauri && cargo test && cargo clippy --all-targets -- -D warnings
cargo test -- --ignored keyring   # 真实钥匙串往返测试
cargo test --lib ssh::itest -- --ignored --test-threads=1   # SSH/SFTP/rz-sz 集成测试：自动起本机 sshd（高位端口，不需 root）；rz/sz 用例需要 lrzsz
cargo test --lib deploy::itest -- --ignored --test-threads=1 # 部署引擎集成测试：对着本机 sshd 跑脚本 / 推文件 / 整条命令
cargo test --lib redis::itest -- --ignored --test-threads=1 # Redis 集成测试：自动起本机 redis-server（brew install redis），含经 sshd 隧道的用例
npm run build:mac          # macOS Universal .app + .dmg
/bin/bash cluster/tests/run-all.sh   # 部署脚本离线回归（不连任何主机）；可只跑部分套件：syntax apply ch-flow ch-vip emqx mq mysql redis docker
/bin/bash cluster/tests/pack-ch-render.sh # ClickHouse 包：节点侧渲染与旧 control 机渲染逐字节比对（不连任何主机）
/bin/bash cluster/tests/pack-emqx-render.sh # EMQX 包：同上（8 种拓扑，含带 TLS 证书的 3 种）
/bin/bash cluster/tests/pack-rabbitmq-render.sh # RabbitMQ 包：新旧渲染比对（7 种拓扑，含带 TLS 证书的 2 种；密码哈希遮掉后比对，另验哈希算得对）
/bin/bash cluster/tests/pack-rabbitmq-scripts.sh # RabbitMQ 包的节点脚本离线测试（假 docker / curl，104 项；支持 QIMEN_TEST_PACK）
/bin/bash cluster/tests/pack-images.sh # 五个 Compose 包共用的 remote/pull.sh（在线拉取 / 离线镜像包导入，37 项；QIMEN_TEST_PACK 指到某个包的副本）
/bin/bash cluster/tests/pack-local.sh # 单机集群的通用脚本 remote/local.sh + ClickHouse 包里跟着部署方式变的几处（假 docker / ip / ss，64 项；QIMEN_TEST_PACK 指到 ClickHouse 包的副本）
/bin/bash cluster/tests/pack-mysql-render.sh # MySQL 包：节点库一字不差 + my.cnf / keepalived.conf / MySQL Shell 管理脚本新旧比对（30 项）
/bin/bash cluster/tests/pack-mysql-scripts.sh # MySQL 包节点脚本里新写部分的离线测试（假 systemctl / ip / ss / curl / mysqlsh，131 项；支持 QIMEN_TEST_PACK）
/bin/bash cluster/tests/pack-redis-render.sh # Redis 包：拓扑规划和 redis.conf 新旧比对（5 种拓扑，含扩容）
/bin/bash cluster/tests/pack-redis-scripts.sh # Redis 包的节点脚本离线测试（假 docker 里有一个带状态的假 redis-cli，123 项；支持 QIMEN_TEST_PACK）
/bin/bash cluster/tests/pack-rocketmq-render.sh # RocketMQ 包：新旧渲染逐字节比对（4 种拓扑）
/bin/bash cluster/tests/pack-rocketmq-scripts.sh # RocketMQ 包的节点脚本离线测试（假 docker 模拟 mqadmin，84 项；支持 QIMEN_TEST_PACK）
/bin/bash cluster/tests/pack-kafka-render.sh # Kafka 包：新旧渲染逐字节比对（6 种拓扑，含带 TLS 证书的 2 种）
/bin/bash cluster/tests/pack-kafka-scripts.sh # Kafka 包的节点脚本离线测试（假 docker 模拟 Kafka 命令行工具，106 项；同样支持 QIMEN_TEST_PACK）
/bin/bash cluster/tests/pack-server-scripts.sh # 「服务器准备」包的节点脚本离线测试（假 sshd / systemctl / firewall-cmd / ufw / nmcli / netplan / apt / yum，237 项；支持 QIMEN_TEST_PACK）
/bin/bash cluster/tests/pack-emqx-scripts.sh # EMQX 包的节点脚本离线测试（假 docker 模拟管理接口）；QIMEN_TEST_PACK=<副本目录> 可指到改过的副本上做反向验证
```

## 测试环境

- 集成测试用 `/usr/sbin/sshd` 以当前用户起临时实例，密钥由 `src/ssh/testkeys.rs` 运行时生成（**仓库里不放任何私钥**）。
- DeskCode 服务面板有「测试 sshd」：`127.0.0.1:2222`，用户名为本机用户，私钥 `/tmp/qimen-sshd/client_key`，仅私钥登录。
- Docker（colima）已安装但虚拟机镜像从 GitHub 下载反复超时，**尚未可用**。因此以下还没用真实服务器验证：密码登录、键盘交互/堡垒机、CentOS 6 / Dropbear、GBK 文件名的 Linux 服务器、`/proc` 目录同步、Windows 上的 Agent。
- **集成测试起的服务必须收干净**（2026-12-05 踩过两次，都有回归测试守着）：
  - `clickhouse server` 默认会分出看门狗，我们启动的是看门狗、真正的服务是它的子进程，只杀得到看门狗。测试里用 `CLICKHOUSE_WATCHDOG_ENABLE=0` 关掉，并按配置路径兜底清理。漏掉的话每跑一条测试留一个 300 多 MB 的进程，机器变慢后 Playwright 会出现偶发失败。
  - PostgreSQL 要用 SIGINT 正常关闭，不能直接强杀：它占着一个 System V 共享内存段，强杀不释放，macOS 全系统只有 32 个名额，漏满后 `initdb` 报 `could not create shared memory segment: No space left on device`。清理办法：`ipcs -m` 查看，`ipcrm -m <id>` 释放。
  - Playwright 偶发失败时先看 `uptime` 的负载和有没有残留进程，再怀疑代码。
- Redis 集群的集成测试：Redis 8.x 不开 TLS 的集群要加 `--cluster-bus-port-protected-mode no` 才肯启动（测试里先带这个选项、起不来再去掉，兼容老版本）；节点端口要低于 55535（还要占「端口 + 10000」）；`--cluster-replica-validity-factor 0`，否则刚建好的集群里从节点会拒绝接班。
- macOS APFS 不允许非 UTF-8 文件名，GBK 文件名的 SFTP 测试在 macOS 上会自动跳过。
- **开发版服务以 `QIMEN_NO_WATCH=1` 运行时没有文件监听**：vite 不会感知源码改动，改完前端代码必须重启「Qimen 开发版」服务，再跑 Playwright（它复用这个 vite），否则测的是旧代码。
- **vite 启动卡死（端口一直不监听）**：本机曾出现 `open(~/Documents)` 在 node 进程里永久阻塞（TCC / 沙箱对 Documents 的访问仲裁挂住），vite 的 FSEvents 监听要打开所有父目录，于是整个启动卡在那里；`ls` 等其他进程正常。处理：Playwright 的 webServer 用 `QIMEN_NO_WATCH=1 npm run dev` 关闭监听（测试不需要 HMR）；开发时若 `npm run tauri dev` 一直「Waiting for your frontend dev server」，先删 `node_modules/.vite/lock`，仍不行就重启 DeskCode / 重新登录让 TCC 状态复位。

## 代码约定

- 凭据：系统凭据库只存一把主密钥（service `com.qimen.app`）；密码/私钥 AES-256-GCM 加密存 SQLite `secrets` 表。**明文只进不出**，不要新增把明文返回前端的命令。
- 配置库迁移在 `src-tauri/src/store/migrations.rs`，**只追加，不改已发布的迁移**。
- 后端错误统一 `AppError`（序列化为 `{code, message}`，message 直接给用户看，用中文）。
- 日志不得包含密码；连接串先过 `logging::redact_url`。
- 新增 IPC 命令时同步改 `src/lib/ipc.ts` 和 `e2e/mock-ipc.js`。
- 快捷键用 `useShortcuts`，`mod` = macOS ⌘ / Windows Ctrl；焦点在终端时 Windows 自动要求加 Shift（把 Ctrl+字母留给 shell）。
- zustand 选择器必须返回稳定引用（不要在选择器里 `filter`/`map`），否则无限重渲染。
- Tauri 前后端版本必须一致：Rust `tauri ~2.12` + 插件 `~2.x`，npm 精确版本；加插件后用 `cargo tree`/`npm ls` 核对。
- russh：加密后端用 `ring`（不用 aws-lc-rs，Windows 不需装 CMake/NASM）；russh-sftp 开 `raw-string`（路径按字节，GBK 文件名才正确）。
- 私钥：`ssh::client::decode_key` 先交给 russh，失败再经 `keyfix` 把显式曲线参数的 ECDSA PKCS#8 转标准格式。
- 分屏：所有 SSH 窗格由 `PaneLayer` 在同一层渲染、key 固定为窗格 ID；标签只决定窗格的位置和可见性。合并 / 拆出标签时窗格不卸载、会话不重连。**不要**改回按标签分别渲染。
- 远程转发 / 动态转发（`tunnel/mod.rs` 的 `ForwardRouter` / `start_remote_forward` / `start_socks`，2026-12-05）：
  - 远程转发要在**连接时**把 `ForwardRouter` 交给 SSH 层（`ConnectCtx.forwarded` 只给最后一跳），服务器之后转来的连接走 Handler 的 `server_channel_open_forwarded_tcpip` → 路由器按服务器端口找到本机目标。没配置的一律拒绝（默认拒绝比默认放行安全）。
  - **先连本机目标，连上了才接受通道**；连不上直接 `reject(ConnectFailed)`，客户端立刻断开。反过来（先接受再默默丢掉）客户端会一直等——这是踩过的坑。
  - 取消：`RemoteForward` 丢弃时先从路由器摘掉，再异步 `cancel_tcpip_forward`。测试里等这件事必须用异步等待（测试运行时单线程，同步阻塞会让任务根本没机会跑）。
  - OpenSSH 对「不允许转发」和「绑定失败」都只回一句笼统的拒绝，`start_remote_forward` 里按经验归类成中文说明。
  - SOCKS5：只做 CONNECT + 无认证（不实现 BIND / UDP 中转；客户端只给用户名密码认证时回 0xFF）；域名原样交给服务器解析（内网域名也能用）；IPv6 按 RFC 5952 压缩写法。协议解析是纯函数（`tunnel::socks`），有单元测试。
  - 连接设置里是 `options.remoteForwards`（数组）和 `options.socks`（对象或 null）。
- 多终端广播（`src/features/ssh/broadcast.ts` + `ComposeBar.tsx`，2026-12-05）：每个终端窗格挂载时登记一个「发送口」，广播就是对范围内每个已连接的窗格各调一次，直接写进各自的会话（不经过别的终端的输入处理，不会来回转发）。撰写栏（标签栏右侧的喇叭按钮 / `mod+shift+b`）发整条命令；「同步键盘输入」在 `term.onData` 里转发按键。几条不能破的规则：**关掉撰写栏一定停止同步**（看不到开关时不能还在往别的终端发）；范围内的窗格要有红框和标记；发到多个终端且含生产环境、或打开同步时范围里有生产环境，都要先确认；`isTerminalReport()` 挑出终端自己回给程序的应答（设备属性、光标位置、焦点、OSC / DCS、鼠标上报）不转发，否则别的终端里会出现乱码——xterm 的这些应答和键盘输入走同一个出口。命令片段存配置库 `snippets` 表（迁移 v4，全局的），已进 `.qimen-backup`（2026-12-06）。
- 会话恢复（`src/stores/tabs.ts` 的 `snapshot()` / `restore()` + 模块级 `useTabs.subscribe` 防抖 300ms 写 localStorage）：只存标签结构和连接 ID，不存任何终端内容；含快速连接（connId 为空）的标签整个跳过（重启后连不上）。启动恢复在连接列表加载完之后做一次（`restored` ref 防 StrictMode 双挂载时恢复两遍），按现存连接过滤，被删掉的连接所在标签直接跳过。设置项 `terminal.restoreSessions` 关闭时启动不恢复、标签再变化时清空快照。e2e 的 mock 把连接 / 分组 / 凭据存 localStorage（真实的配置库本来就是持久的），刷新页面后才能测恢复。
- 终端底部的服务器状态栏（`ssh/monitor.rs` + `src/features/ssh/MonitorBar.tsx`，2026-12-06）：命令 `ssh_monitor(sessionId)` 在这条 SSH 连接上**另开一个通道**执行一段写死的只读脚本（不拼接任何外部输入，**不往用户的 shell 里输入任何东西**，和「同步到终端目录」同一个原则），按 `##段名` 分段输出、纯函数 `parse` 解析。后端只给原始计数（CPU 累计时间片、网卡累计字节），**CPU 使用率和网速由前端拿相邻两次取样的差去算**，后端不记状态；所以第一次取样时这两项显示「…」。取不到的项是 null、界面上不显示那一项（macOS / BSD 只有系统、核数、内存总量、负载、硬盘）；整个取不到（受限的 shell）时栏里说明原因、30 秒后再试，不留旧数据。每 3 秒取一次，只在已连接且标签可见时取；设置项 `terminal.monitorBar`（默认开）。硬盘去掉 tmpfs / overlay / loop / Docker 目录这类，同一设备挂几处只算一次；栏里只放根目录和最满的两个，全部的在悬停说明里。e2e 的 mock：`__QIMEN_MOCK__.monitor` 放一份采样、`monitorStep` 是每次调用各计数涨多少（开发模式下 StrictMode 会让 effect 跑两遍，「放一串采样挨个取」的写法会被多取一次打乱——踩过）。**没在真实 Linux 服务器上看过**（解析用的是照 /proc 格式写的样本；本机 sshd 上只验证了 macOS 那一支）。
- 终端焦点：任何「把焦点还给终端」的逻辑都要先过 `userTypingElsewhere()`，否则会抢走快速连接栏 / 对话框里的输入（曾导致间歇性 UI 测试失败）。
- 弹框（`Prompt`）新增类型时三处同步：`ssh/prompt.rs`、`lib/ipc.ts` 的 `Prompt`、`PromptDialogs.tsx` 的 switch。
- 备份文件 `.qimen-backup`：Argon2id（19MB/2 轮）+ AES-256-GCM，信封字段做 AAD；恢复按原 ID 合并。**格式 v2（2026-12-06）起带部署**（参数、节点清单、密码类参数的明文都在密文里）**、查询收藏和命令片段**：v1 的备份照常能恢复；版本号比程序认识的新时拒绝并提示升级（所以以后往备份里加东西要升版本号，旧版本才不会悄悄丢数据）。部署的恢复规则：按 ID 合并，放在连接之后；「覆盖」时密码整个换成备份里的（本机多出来的也清掉）；名字被本机另一个部署占着时改名为「…（来自备份）」并在结果里告诉用户，不覆盖、不报错；**要覆盖的部署正在执行命令时，整个恢复在动任何东西之前就拒绝**（`backup::restore` 的 `running` 参数，命令层传 `DeployManager::is_running`）。`file` 类型参数只存了本机路径，换电脑后要重新选。查询收藏按「连接 + 名字」、命令片段按名字合并（它们的自增 ID 不进备份）：内容一样的不动也不计数；不一样时「跳过」保留本机的、「覆盖」换成备份里的；本机多出来的两种模式都不删。查询历史仍不在备份里。
- rz/sz：`ssh/zmodem.rs` 的 `Detector` 在输出写入终端前识别 `**\x18B00/01`；集成测试依赖 `brew install lrzsz`，缺失时自动跳过。
- Redis：`redis/mod.rs` 里业务逻辑是 `impl RedisManager` 的方法，`#[tauri::command]` 只是薄封装（集成测试直接调方法）。一个连接一个会话，命令串行（SELECT 会改共享连接的状态）。密码只在内存，不进日志。经隧道时用 `TunnelManager::forward` 开本地端口，隧道的提问会话 ID 为 `redis-tunnel-<connId>`，前端 `RedisView` 用同前缀的 `PromptHost` 显示。
- Redis 三种接入方式在 `redis/backend.rs`：`Backend`（单机 / 哨兵 / 集群）实现了 redis 库的 `ConnectionLike`，上层 `cmd(..).query_async(conn)` 的写法不用区分模式。要点：
  - redis 库在 `req_packed_command` 这一层把服务器错误当成普通返回值 `Value::ServerError`，到 `query_async` 才转成 `Err`。要按 MOVED / ASK / READONLY 做判断必须先过 `lift()`，否则重定向逻辑永远不会触发。
  - **SELECT 不发给服务器，而是带着新库号重开连接**：`ConnectionManager` 断线重连后会回到建连时的库，只发 SELECT 的话一次重连就会悄悄回到原来的库。
  - 哪些情况会重发命令：MOVED / ASK / READONLY（服务器明确说没执行）和「还没连上这个节点」。**连接中途断开不重发**（命令可能已执行），只刷新主节点 / 槽位分布，让后面的命令去对的节点；所以故障切换后头一两条命令会如实报错。
  - 哨兵和集群的节点连接用 `fail_fast`（只快速重试一次）：节点挂了要尽快报错好去问「现在该连谁」。
  - 集群：没有键的命令发给第一个主节点；`DBSIZE / KEYS / FLUSHDB / FLUSHALL` 对所有主节点执行并合并；键不在第一个参数的命令在 `route()` 里单列（MEMORY USAGE、OBJECT、EVAL、XREAD…），新增这类命令要补进去。扫描游标 = 节点序号（高位）+ 节点内游标（低 44 位），整体不超过 2^53。批量删除逐键发（多键命令要求同槽位）。事务管道不支持。
  - 经 SSH 隧道时每个节点各开一个本地转发端口（`Forwarder`），共用同一条 SSH 连接。
  - 没做：读从节点、集群 / 哨兵的 TLS 自定义证书、NAT 环境下的地址映射（节点登记的是内网地址时要经 SSH 隧道）。
- Redis TLS：redis 库的异步 TLS 必须开 `tokio-rustls-comp`（只开 `tls-rustls` 时一连就报 `InvalidClientConfig`——2026-12-05 之前「使用 TLS 连接」其实从没生效过）。连接选项 `tlsVerify`（full / chain / none）、`tlsCaPath`、`tlsCertPath`、`tlsKeyPath`，证书是文件路径、连接时才读（`load_tls`），只收 PEM，私钥不能带口令。填了 CA 就只信任它。**经 SSH 隧道时不校验主机名**（实际连的是 127.0.0.1 的转发端口，redis 库不能把连接地址和校验用的名字分开），证书链照常校验。握手失败的原因在 `tls_problem()` 里翻成中文；对没开 TLS 的端口用 TLS 只会表现为超时（服务器不回应），提示里已写明。集群 / 哨兵沿用同一套设置，但**没在带 TLS 的集群 / 哨兵上测过**。
- Redis 值解码（`redis/decode.rs` + `Decode.tsx`）：纯计算的命令 `redis_decode(data, format)`，前端把手里的值（字符串或 `{"$binaryHex"}`）送回来解。自动识别按文件头：gzip / zlib（最多套 3 层）→ Java 序列化 → MsgPack → JSON / 文本 → 十六进制。MsgPack 是自己按规范写的；自动模式只在开头是映射 / 数组时才当 MsgPack（任何小于 0x80 的字节本身都是合法的 MsgPack 整数）。输入不可信：解压上限 16MB、嵌套上限 64 层、元素个数不能超过剩余字节数。二进制的字符串值在界面上不给文本框和保存按钮（按文本保存会写坏），集合里二进制的项不给「修改」。
- Redis 发布 / 订阅（`redis/pubsub.rs` + `PubSub.tsx`）：每个订阅另开一条专用连接（`Opener::pubsub`，同样的认证 / TLS / 隧道），哨兵连当前主节点、集群连第一个主节点。消息每 100ms 一批、每批最多 500 条，经事件 `redis://pubsub` 送出，多出来的丢弃并计数。**断开后不自动重连**（期间的消息已经丢了），发 `closed` 让用户自己重新订阅。连接关闭时它名下的订阅一起停。测试里等「本进程的异步任务做完某事」要用 `wait_async`，不能用阻塞的 `wait_until`（测试运行时是单线程的）。
- Redis 生产保护：连接 env=prod 时会话 `protected=true`，`DANGEROUS` 列表里的命令（FLUSHALL/FLUSHDB/CONFIG/DEBUG…）未带 `confirmed=true` 执行会返回 `AppError::NeedsConfirm`（code `needs_confirm`），前端弹确认后重发。批量删除走 `keys_preview` + `keys_delete`（UNLINK，老版本回退 DEL），拒绝空模式和 `*`。
- Redis 命令行：补全表在 `src/features/redis/commands.ts`（`completeCommand` / `describeCommand`）；输入框 Enter 必须 `preventDefault`，否则 keypress 会落到刚弹出的确认框按钮上把它立刻关掉。
- 非 SSH 的标签视图（如 `RedisView`、`DbView`）在 `TabArea` 里切换标签时只隐藏不卸载，避免反复重连。
- 数据库：`db/mod.rs` 里 `Driver` 是闭集枚举（Mysql / ClickHouse …），新增数据库 = 加变体 + 在新文件里实现同名的 inherent async 方法，不用 trait object。`Dialect` 只管引号、字面量、分页、数字类型判断。用户 SQL 由 `db/guard.rs` 拆分并分类：只读连接拒绝写操作，生产连接的危险语句返回 `NeedsConfirm`，整批先检查再执行（不会执行一半）。所有值转 JSON：DECIMAL 和 64 位整数保持字符串避免精度丢失；二进制 `{"$hex"}`。
- 数据网格行内编辑（`db/edit.rs` + `DbView` 的 `TableTab`）：改动先攒在前端（`Pending`，只对当次读到的那一页有效；有未提交改动时翻页 / 排序 / 筛选 / 刷新都锁住），提交前用 `db_edit_preview` 给用户看 SQL，`db_edit_apply` 在一个事务里执行，每条 UPDATE / DELETE 必须恰好影响 1 行，否则整批回滚。**SQL 只在后端生成**（前端只送列名和值）；定位行只用主键或「全部列非空的唯一索引」（`pick_key`），后端会核对前端送来的定位列，没有键的表只能新增。ClickHouse 主键不唯一又没有事务：只能新增。UPDATE 影响 0 行时再 `SELECT COUNT(*)` 确认行还在（MySQL 新旧值相同时报 0）。提交期间拿 `Session::gate` 写锁，普通查询拿读锁，别的语句不会混进事务。含换行或超过 200 字的值不走单行输入框（换行会丢），走弹框里的多行编辑。
- 导出 / 导入（`db/transfer.rs` + `src/features/db/Transfer.tsx`）：文件读写全在后端。整表导出按页读、边读边写，有单列主键 / 唯一键且没指定排序时用键集翻页，否则 OFFSET；先写 `<目标>.qimen-part`，写完才改名，失败或取消就删掉。xlsx 是自己拼的（zip + XML，不引新依赖）：超过 15 位有效数字的数写成文本、超行数上限直接报错、超长单元格截断并提示。导入 CSV 整个文件读进内存（上限 256MB），自动识别编码（BOM → UTF-8 → GBK）和分隔符，200 行一条 INSERT，有事务的库整批一个事务。进度走事件 `db://transfer`（`{jobId, rows}`），取消走 `db_transfer_cancel`。
- 表设计器（`db/design.rs` + `src/features/db/TableDesigner.tsx`）：前端只送「改了什么」（`DesignOp` 列表 / `TableDef`），SQL 在后端按各库语法生成，先 `db_design_preview` 给用户看再 `db_design_apply`。**只动改了的那一项，不重写整列定义**：MySQL 的 MODIFY / CHANGE 必须给完整定义，做法是从 `SHOW CREATE TABLE` 取该列原文、只替换改动的片段（`mysql_rewrite`），字符集 / 自增 / ON UPDATE 才不会丢——改这段时不要退回「按元数据重新拼整列」。默认值走单独的 `ALTER COLUMN … SET / DROP DEFAULT`；界面上默认值是用户手写的 SQL 表达式原文，已有默认值只当占位提示、不回填（各库返回的格式不一，回填会有歧义）。用户手写的类型 / 默认值片段过 `check_fragment`（引号括号配对、不许分号和注释）。PG / SQLite / SQL Server 的 DDL 放进事务；MySQL / ClickHouse 不能回滚，失败时如实说明前几条已生效。做不到的直接拒绝并说明：SQLite 改已有列属性、ClickHouse 的索引、SQL Server 的列注释和删默认值、MySQL 生成列。SQL Server 这条路径**未经真机验证**。
- 连接对话框的「测试连接」（`conntest.rs`，命令 `connection_test`）：用没保存的设置真连一次，不落库。密码没填时在后端取已保存的那份（明文不回前端）；过程中的提问用会话 ID `conn-test-<testId>`，对话框里有对应的 `PromptHost`。连接参数的解析和正式连接共用（`db::spec_from_connection`、`redis::spec_from_connection`、`ssh::manager::hop_from_parts`），改一边时两边都会跟着变。SQLite 测试是只读打开，文件不存在时不创建。测试结果只对测的那份设置有效，表单一改就隐藏。
- SQLite 驱动自己拆分号（`sqlite::split_sql`，认引号和注释、没有反斜杠转义）；`guard::split_statements` 是 MySQL 口味（反斜杠算转义），PG / SQL Server / SQLite 里以反斜杠结尾的字符串后面跟分号会被它拆错——**已知问题，未修**。
- PostgreSQL 简单查询协议的一个坑：结果截断或语句出错后**不能直接丢掉消息流**，服务端仍会把这批消息发完，连接会停在半截，之后任何请求（如 `prepare`）都永远挂起。`pg::execute` 里用 draining 处理：截断时先发取消请求（5 秒上限），再只读不存地把流读完（30 秒上限，超时就把连接标记作废）；出错时同样先 drain 再返回错误。改这段代码时不要退回「break 后丢弃 stream」的写法。
- 用户 SQL 执行有 `QUERY_TIMEOUT`（600 秒）硬上限，超时返回 `AppError::Timeout`；「停止」按钮走驱动的 cancel，不受这个上限影响。
- 数据库集成测试在 `db/itest.rs`：起临时 mysqld（`--initialize-insecure`，**不能加 `--skip-name-resolve`**，否则 root@localhost 不匹配 127.0.0.1）和 clickhouse server（自写 config.xml / users.xml）。
- 图标按钮必须有 `title`（或 `aria-label`）作为悬停描述：全局 `TooltipLayer`（`src/components/TooltipLayer.tsx`，挂在 `App` 里）在悬停 250ms 后于按钮下方显示，展示期间临时移除 `title` 抑制系统慢提示，移开后恢复。新增图标按钮只写 `title` 即可，不要另外实现提示。
- SFTP 从系统拖入：监听 Tauri 的四条事件（`tauri://drag-enter/-over/-drop/-leave`）。wry 在 macOS 给的是**逻辑坐标**、Windows 可能是物理像素，命中判断两种换算都试；落点在某一行带 `data-drop-path` 的文件夹上时上传进该文件夹，否则上传到当前目录。**从应用往 Finder 拖出下载 Tauri 2 还不支持**，下载仍走双击 / 右键 / 按钮。
- 弹框保存后展开新连接所属分组：快照要在**对话框打开那一刻**记录（保存时 store 先刷新、对话框后关闭），不能逐次渲染刷新快照，否则新连接会被当成旧的。
- React 19 的 lint 规则禁止在 effect 里同步 setState：异步加载用「请求指纹 + 结果带指纹」派生 loading（见 `DbView` 的 `TableTab`），列宽 / 选中这类随数据集重置的状态用「带 key 的 override」派生（见 `DataGrid`）。

## 部署引擎（src-tauri/src/deploy/，2026-12-05 起）

- 四块：`pack.rs`（`pack.toml` 清单解析和校验、节点清单 / 参数检查）、`transport.rs`（经 SSH 执行脚本、推文件）、`runner.rs`（按清单在一组节点上跑一条命令）、`mod.rs`（部署包从哪来、保存、准备、执行、前端命令）。业务逻辑是普通函数（`save` / `prepare` / `run` / `execute`），`#[tauri::command]` 只是薄封装，集成测试直接调函数。
- 部署包怎么到用户手里：`build.rs` 把 `src-tauri/packs/` 下的文件编进程序（`BUILTIN_PACKS`），启动时释放到数据目录的 `packs-builtin/`（**每次启动整个重写**，那里的改动会丢）；用户自己的包放数据目录的 `packs/<目录>/`。清单有问题或 id 重复的包也会列出来并带原因，不悄悄消失。
- 部署存配置库（迁移 v5）：`deployments`（名称唯一、包、非密码参数 JSON、节点清单 JSON、是否生产）和 `deployment_secrets`（密码类参数，AES-256-GCM，AAD 是 `deploy:<部署ID>|<参数名>`，随部署级联删除）。**密码明文只进不出**：前端只知道哪些密码「已保存」；要用时点「复制」，由后端直接写系统剪贴板（`deploy_secret_copy`），30 秒后如果剪贴板里还是它就清空。标了 `generate` 的密码第一次保存时生成一次，之后不变。已有部署不能换包。部署和它的密码都在 `.qimen-backup` 里（见「备份文件」一条）。
- 节点 = 连接树里的 SSH 连接（`DeployNode.connId`）+ 角色 + 字段 + 可选的「集群内地址」（经公网连、集群内走内网时填；不填用连接的主机地址）。登录用户不是 root 时命令走 `sudo -n`。
- 执行一条命令（`run`）：校验（问题一次列全）→ 危险命令没确认就返回 `NeedsConfirm`（文字里带部署名、台数，生产环境有【生产环境】前缀）→ **先逐台连上所有节点**（提问一个一个来；有一台连不上就什么都不做，步骤 ID `connect`）→ 按清单执行 → 断开。同一个部署同时只跑一条命令，执行中不能改、不能删。进度经事件 `deploy://run`（`{runId, event}`）送出，`runId` 由前端生成（先监听再发起）；连接过程的提问会话 ID 是 `deploy-<runId>`。命令本身跑完才返回。
- 前端：`src/stores/deploy.ts`（部署列表 + 每个部署最近一次执行的步骤 / 节点状态 / 日志，事件每 50ms 攒一批更新，日志最多留 5000 行）、`src/features/deploy/DeployWorkspace.tsx`（列表、命令按钮、密码复制、进度和输出）、`DeployEditor.tsx`（选包、参数按分组、服务器与角色表）。工作区是盖在连接树和标签上面的一层，下面的终端 / 查询标签不卸载（被盖住时加 `inert`）。入口是侧栏最上面的「连接 / 部署」开关（`App.tsx` 的 `WorkspaceSwitch`；用户嫌状态栏右下角的按钮不好找，2026-12-06 改的）。**盖在上面的那一层所在的容器必须有 `isolate`**：对话框挂在 body 末尾、自己没有 z-index，不隔开的话会被 z-20 的工作区盖住，表现为「点了新建部署没反应」。这种问题 Playwright 的点击查不出来（对话框打开时页面其余部分 `pointer-events: none`，命中检查会穿过去），要用 `e2e/deploy.spec.ts` 里的 `expectOnTop` 单独查；以后再加「盖一层」的界面时照此处理。允许保存草稿（节点、角色没填全也能存），不能执行的原因由 `deploy_check` 给出、显示在命令按钮上方。「跳过开始前的检查」只出现在含滚动步骤的危险命令的确认框里，每次都要重新勾。以前的执行记录见下面「执行记录」一条。
- **部署方式（`[[layout]]`，2026-12-06）**：清单里每个 `[[layout]]` 是一种装法，`id` 只有三种：`single`（单节点）/ `local`（单机集群）/ `cluster`（多机集群）；一个都没写的包只有多机集群。`single` / `local` 要写一个 `[[layout.node]]`（预设的角色和字段）：**用户只挑一台服务器，保存时角色和字段一律换成预设的**（`deploy::save`）；`[layout.params]` 是这种方式下固定的参数：**不存进部署**（保存时剔掉），执行时由 `prepare` 用包里的值覆盖——所以以后改包里的固定值，老部署跟着走；界面上这些参数不显示。部署存 `layout`（配置库迁移 v6，老部署默认 `cluster`；备份里也带，没有这一项的旧备份按 `cluster`）；**建好之后不能改部署方式**（和不能换包同理：单机版 Redis 变不成 Cluster）。节点脚本拿到 `QIMEN_LAYOUT`。清单校验：预设节点要过得了 `check_nodes`，固定的参数要存在、值合规、不能是密码或文件。`every_builtin_pack_is_valid` 要求每个内置包都有 `single` 和 `cluster`；`builtin_packs_reconfigure_through_the_engine` 现在按各包 `single` / `local` 的预设真跑。前端：`DeployEditor` 的「部署方式」是一组单选按钮（**不能包在 `Field` 里**：`Field` 是 `<label>`，第一个按钮的可访问名字会被标签文字顶掉），有预设时用「装在哪台 + 对外地址」代替服务器表。
- **一台服务器上预设多个节点（2026-12-06）**：`[[layout.node]]` 写多个，每个要有 `address`（可写 `${参数}`，通常是内部网段里的一个 IP）和 `[layout.node.params]`（只对这个节点生效的参数，如 `BASE_DIR = "${BASE_DIR}/n1"`）。`deploy::preset_nodes` 把用户挑的那一台服务器展开：节点 ID 是 `连接ID#序号`（`runner::conn_of` / `instance_of` 拆开），名字是「连接名 #序号」，地址取预设的。存进部署的仍然只是那一台服务器（角色记各预设节点的并集，只为了列表里看着明白）；**展开只在 `prepare` 里做**。引擎这边：同一台服务器的几个节点共用一条 SSH 连接（只连一次、只断一次）；`Run::params_for(node)` = 部署的参数盖上节点自己的，环境变量、`args`、`dest` 都用它；多给两个环境变量 `QIMEN_INSTANCE`（序号）和 `QIMEN_SUFFIX`（`-序号`；只有一个节点时两个都是空的）；**有节点共用服务器时，本来并行的步骤一律逐个做**（同时装 Docker、改内核参数会打架）。步骤和参数都可以写 `layouts = ["local"]`：步骤只在这几种部署方式下执行，参数只在这几种方式下显示。前端 `nameOf` 认 `#序号`，输出筛选按这次执行里实际出现的节点。
- **单机集群的通用做法（`remote/local.sh`，要在几个 Compose 包里保持一字不差，`cluster/tests/pack-local.sh` 会比对）**：`local.sh net` 建一个 Docker 网络 `qimen-<网段>`（参数 `LOCAL_SUBNET`，各包默认值错开：ClickHouse 172.30.71）；网段已在服务器路由表里、或同名网络是别的网段时拒绝。`local.sh compose 角色:端口…` 在「生成配置」之后改 `.incoming/docker-compose.yml`：每个节点多一个只占地址的 `net` 容器（用本节点已有的镜像跑 `tail -f /dev/null`，固定 IP），其余容器 `network_mode: "service:net"`——**于是每个节点像一台独立的机器，各节点端口不用错开，渲染脚本一行不用改**；容器名加 `QIMEN_SUFFIX`，compose 项目名 `<包>-<集群名>-<序号>`；只有担任指定角色的节点把端口映射到服务器上（对外的入口）。认不出的 compose 写法（没有那一行 `network_mode: host`、已有 `networks` / `depends_on`）直接停下。包里其余脚本要跟着改三处：容器名一律写成 `"名字${QIMEN_SUFFIX:-}"`；从服务器上连本节点端口的地方，`local` 时用 `QIMEN_NODE_HOST` 代替 127.0.0.1；预检查和放行端口在 `local` 时只算入口的端口。渲染按硬件算内存的包，`local` 时要按同机的节点数平分（ClickHouse 在 `render.sh` 末尾做了）。**整套做法没有在真实 Docker 上跑过。**
- 其余四个包的单机集群预设（内部网段各不相同，同一台服务器上可以并存）：**EMQX**（172.30.72）n1～n3 = emqx、n4 = lb，对外是入口的 MQTT / WebSocket / 管理界面 / 状态页，`hw.sh` 里把硬件按 emqx 节点数平分；**RabbitMQ**（172.30.75）n1～n3 = rabbit、n4 = proxy，内存在 `render.sh` 末尾按 rabbit 节点数平分；**RocketMQ**（172.30.74）n1、n2 = namesrv + broker（同一个组 broker-a）、n3 = namesrv + grpc + dashboard，对外只有 Proxy（8081 / 8082）和管理界面——**直连 NameServer 的老式客户端从服务器外面用不了**，内存按 broker 个数平分；**Kafka**（172.30.73）n1～n3 = controller + broker、n3 带 ui。
- **Kafka 单机集群的对外监听**：客户端要直连每个 broker，所以每个 broker 多一个监听 `EXTERNAL://0.0.0.0:<对外端口>`，通告成「服务器地址:对外端口」（默认 19092～19094，参数 `EXTERNAL_PORT_1..3`）；服务器地址来自引擎给的 `QIMEN_SERVER_HOST`（`preset_nodes` 放进每个预设节点的参数里；不是预设节点时等于节点自己的地址）。每个节点自己的端口走 `[layout.node.params] EXTERNAL_PORT = "${EXTERNAL_PORT_N}"`；`EXTERNAL_PORT` 这个参数在 `[layout.params]` 里固定成空，所以表单里不出现。**往渲染脚本的 heredoc 里加「有条件才输出的行」时，不要用 `$(if …; fi)`：条件不成立时会留下一个空行**，新旧逐字节比对当场挂了 14 项（改成先结束 heredoc、`if` 里 `echo`、再开一个 heredoc）。
- compose 文件开头已有 `name:`（RabbitMQ / Kafka / RocketMQ 的写法）时 `local.sh` 是替换不是再加一个。
- ClickHouse 单机集群的预设：n1、n2 = ch + keeper（1 分片 2 副本），n3 = keeper，n4 = proxy（入口单独一个节点：它和 ClickHouse 默认端口相同，同一个节点里会撞）；VIP 固定为空。
- Redis 单机版（`STANDALONE=true`，由 `single` 部署方式固定）：一个实例、redis.conf 里去掉所有 `cluster-` 开头的行（`instances.sh` 的 `finish_conf`）；各脚本开头算出 `SA`，为 1 时走单机版分支（规划只放一个实例、`create.sh` 只核对 `redis_mode:standalone`、状态 / 健康检查 / 探测 / 重启 / 连接信息各有一段）。数据目录里已经有 Cluster 拓扑（多于一个实例）时拒绝按单机版装。
- **不要在这个仓库里跑 prettier**：项目没有用它的排版，一跑整个文件都会变（2026-12-06 手滑过一次，还原后重打的修改）。
- **冲突检查（`deploy/claims.rs`，2026-12-06）**：包在清单里用 `[[claim]]` 声明「我在服务器上占什么」：`kind` = `port`（值写 `8123` 或 `20000-20399`，可带 `offset` / `span`）/ `dir`（相同或一个在另一个里面都算撞）/ `subnet` / `exclusive`（一台服务器上只能有一份，值是给人看的名字）；值来自 `value`（可写 `${参数}`，节点自己的参数优先）或节点的 `field`（逗号分隔的多个值各算一个，如 MySQL 的实例端口；没填用 `default`）；可按 `on`（角色）、`layouts`、`when` / `unless` 限定。`claims::holdings` 算出一套部署在每台服务器上占着什么（算不出来的项直接跳过，草稿不会报出一堆看不懂的冲突），`claims::conflicts` 两两比：和别的部署比全部四类；**同一套部署里放在同一台服务器上的不同节点之间只比端口和目录**（内部网段、独占的东西是整套部署共用的）；同一个节点自己的声明之间不比（那是包的校验脚本的事）。`deploy::conflicts(部署)` 是纯计算、不连服务器、不解密密码——**只知道 Qimen 里保存的部署，服务器上别的程序占着什么它不知道**（那由各包「检查每台节点」去查）。用在两处：部署详情里常驻一条提醒（命令 `deploy_conflicts`；别的部署改了也要重新查，所以前端按全部部署的 `updatedAt` 触发）；命令标了 `checkConflicts = true`（各包的「安装」）时，撞了要用户确认才执行（和危险命令共用 `NeedsConfirm`，两件事都有时合在一个确认框里）——**是提醒不是硬拦**，因为那套部署可能已经不用了。声明时要注意：单机集群（`local`）里节点的端口在各自的内部地址上，不占服务器的端口，所以节点端口的声明都写 `layouts = ["single", "cluster"]`，只有映射出来的入口端口三种方式都算。五个 Compose 包的容器名是固定的，各有一条 `exclusive`（同一台服务器上同一种产品只能装一套部署）；Redis 的容器名带集群名、MySQL 按端口分实例，可以并存。Redis 的实例端口按「起始端口起的 32 个」估。
- **执行记录（`deploy/history.rs`，2026-12-06）**：每次执行（过了校验和确认、真的开始了的）记到 `<数据目录>/deploy-runs/<部署ID>/<开始时间补零到15位>-<执行ID>.jsonl`，目录 700、文件 600。每行一个 JSON：第一行是概况（部署名、包、命令、节点），中间是送给界面的事件原样，最后一行是结果；**没有最后一行 = 执行到一半 Qimen 退出了，状态算「中断」**。几条规则：`execute` 里把 `emit` 包了一层，**事件先统一打码（`history::sanitize`，连步骤 / 节点的报错和探测原因也过一遍）再同时交给界面和记录文件**，所以两边是同一份、文件里没有密码；**记录写不成（磁盘满、没权限）只打一条警告，绝不影响执行**；每个部署留最近 50 次，单个文件到 20MB 后不再记脚本输出（步骤和结果照记）；读回来给界面时输出只带最后 5000 行；半行、坏文件跳过，不让整个列表读不出来；执行 ID / 部署 ID 要拼进文件名，只收字母数字和连字符（`safe_id`）；删除部署时记录一起删；记录不进 `.qimen-backup`。命令 `deploy_runs`（列表，正在执行的那一次不列）/ `deploy_run_log`。前端：`DeployRun.history` 有值 = 这是读回来的旧记录（`runFromLog` 把事件重放一遍；没做完的步骤改成「没做完」，不转圈）；部署详情打开时如果还没有任何执行，自动把最近一次的记录放上（`showHistory`，等待期间用户点了命令就不换）；标题栏的「执行记录」按钮列出全部，点一条换到右边。因此 `runner::Event` / `Health` / `NodeState` / `transport::Stream` 现在既能序列化也能反序列化——**改这些类型的字段等于改记录文件的格式，旧记录会读不出来（读不出来的行被跳过）**。
- 清单用 `deny_unknown_fields`：写错字段名直接报错，不悄悄忽略。校验把所有问题一次列出来，用中文。密码类参数不许出现在 `args` / `dest`（会进节点的进程列表），不许写默认值。
- 传输：脚本和环境变量都经标准输入送进 `bash -s`，命令行上只有位置参数。脚本整体包在 `{ … }` 里（bash 先读完再执行，脚本里读标准输入的命令不会把后半段脚本吃掉）。脚本第一行报告自己的进程号，**取消 / 超时时另开通道把远程进程树杀掉**（只断开通道的话远程进程还在跑）。非 root 走 `sudo -n`，要密码时报错说明。推文件用自己拼的 tar（ustar），不引新依赖。
- 调度：探测三态（退出码 0 健康 / 1 不健康且标准输出是原因 / 其他、超时、连不上都算「查不出来」），查不出来一律不放行。带 `precheck` 的步骤先在所有目标节点上探测，有一台没过就一台都不动。`force` 只跳过滚动开始前的整体检查，跳不过每台之后的 `gate`。一步失败后面的步骤都不做。送给界面的输出里密码已打码（不到 4 个字符的不换）。
- 交给节点脚本的环境变量：包的参数原样 + `QIMEN_NODE_HOST / QIMEN_NODE_INDEX / QIMEN_NODE_ROLES / QIMEN_NODES`（每台一行「地址 SSH端口 角色 字段…」，和原来 cluster.conf 的 NODES 同格式）`/ QIMEN_FIELD_<字段> / QIMEN_FORCE / QIMEN_PACK_ID / QIMEN_NODE_SSH_PORT`（Qimen 连这台服务器用的端口）`/ QIMEN_NODE_AUTH`（Qimen 用什么方式登录它；这一项是放在节点自己的参数里送过去的）。
- **上传文件（附件，2026-12-06）**：参数类型 `file` = 运行 Qimen 的电脑上的一个文件，保存的是本机路径（普通参数，不是密码）；步骤 `action = "upload"` + `file = "<参数名>"` + `dest`（节点上的目录）把它传过去，文件名不变。几条规则：**节点脚本拿到的环境变量是文件名，不是本机路径**（`Run::env_for` 里换掉；本机目录不出现在输出里）；`file` 参数不许进 `args` / `dest`，不许写 default / pattern；文件名只收字母、数字、中日韩文字和 `. _ - + @`（`pack::file_name_of`），不合规让用户改名；参数没填时这一步跳过（不用再写 `when`）；执行前 `prepare` 会检查这条命令要传的文件在本机还在。传输在 `transport::upload_file`：本机边读边算 SHA-256 → 节点上已有同名且校验值相同就不传 → 否则写到同目录的 `.<名字>.qimen-part`，节点上算出的校验值一致才改名换上去（权限 600）；取消 / 超时会结束节点上的接收进程并清掉临时文件；不把整个文件读进内存；每 10% 报一次进度。为此 `transport::exec` 的标准输入从 `Vec<u8>` 改成了流（`Box<dyn AsyncRead>`）。**一个 `file` 参数只对应一个文件**：各节点要的文件不一样时（如 MySQL 不同架构的安装包）现在做不到，README 里写了。
- **五个 Compose 包（ClickHouse / EMQX / Kafka / RocketMQ / RabbitMQ）的离线镜像包**：参数 `IMAGE_TAR`（file），安装时 `image-upload` 把它传到 `<部署目录>/.images/`，然后 `remote/pull.sh`（**五个包里内容相同，改动时一起改，`pack-images.sh` 会比对**）：没选包 = 照旧 `docker compose pull`；选了包 = 绝不联网，用 `docker compose config --images` 列出本节点要的镜像，缺的从包里 `docker load`，导入后还缺就报出缺哪几个。升级命令前面加了 `image-upload` + `image-load`（`pull.sh <新镜像>`），所以离线升级是「先把参数里的包换成含新镜像的，再点升级」。所有镜像要导出到同一个文件；每台节点都会收到整个包（哪怕它只用其中一个镜像）。`docker compose config --images` **未经真机验证**。
- 用正则批量改测试里的期望文字很容易改过头（2026-12-06 给提示加「」时，把整句的开头也包进了引号）：改完先跑一遍看差异，别直接信。
- 做「故意改坏」验证时，改法本身要真的构成破坏：有一次把「到上限后不再写」的标志位改掉，测试没报，查下来是改完行为等价（只是多写几行标记），换成去掉大小判断才是有效的验证。
- 离线测试脚本开了 `set -u` 时，脚本自己写错（比如变量后紧跟中文没加花括号）会在半路直接退出、没有汇总行——看结果要看最后一行是不是「全部通过」，做「故意改坏」验证前先确认原版是全部通过的，否则「抓到 0 项」可能只是脚本没跑完。
- 测试里判断「节点上还有没有某个进程」时，用来匹配的字样要带上进程号之类的唯一标记：`pgrep -f` 会连启动测试的那条 shell 命令行一起匹配到（2026-12-06 踩过，查了半天其实代码没问题）。
- 步骤还有几个开关：`single`（只在第一台目标节点上执行，如冒烟测试）、`when` / `unless`（某个参数有值 / 没值时整步跳过，如没配 VIP 就不碰 keepalived）、滚动时 `order` 指定一个探测来问每台「现在是什么身份」（第一行输出），列在 `orderLast` 里的（如 leader）和问不出身份的排最后。
- 交给节点脚本的还有 `QIMEN_NOW`（控制机的当前时间，节点用它比对时钟偏差）。
- `collect = "名字"`（只能配 run）：把每台节点标准输出的最后一行非空内容记下来，交给**同一条命令里**后面的步骤，环境变量 `QIMEN_COLLECT_<名字>`，每台一行「地址 那一行」。用于「每台节点生成配置时要知道别的节点的情况」（EMQX 的 HAProxy 上限取决于所有节点的硬件）。该输出却什么都没输出的当场报错。不跨命令保留。
- `orderLast` 是有顺序的：不在列表里的身份先动，在列表里的越靠后越晚（EMQX 用 `["core", "seed"]`：replicant → 其余 core → 种子），问不出身份的排最最后。
- 被 `when` / `unless` 跳过的步骤只发一次「开始 + 结束」，结束里带「已跳过」的说明（在 `run_command` 里处理；曾经在 `run_step` 里也发了一次，变成两次）。
- **「只在某一台上做」的事有两种写法**：随便哪台都行的用 `single`（取第一台目标节点）；必须是特定那台的（EMQX 的种子节点 = 清单里第一个 core），让步骤在该角色的所有节点上跑同一个脚本，脚本自己判断「是不是我」，不是就 `exit 0`（探测同理）。
- 节点脚本里**变量后面紧跟中文一律写 `${var}`**：节点是 bash 4+ 本来没事，但离线测试在 macOS 的 bash 3.2 上跑，`$var：` 会把多字节字符并进变量名。
- 离线测试用的钩子（部署时不会设置，不要拿来做别的）：`QIMEN_ALLOW_NONROOT`（渲染脚本不要求 root）、`QIMEN_ASSUME_CPU / QIMEN_ASSUME_MEM_MB`（ClickHouse 渲染）、`QIMEN_ASSUME_HW`（EMQX 的硬件采集）。
- **内置包在 `src-tauri/packs/`**（`clickhouse/`、`emqx/`、`kafka/`、`mysql/`、`rabbitmq/`、`redis/`、`rocketmq/`、`server/`），`deploy::pack` 的单元测试会加载每个包的真实清单做全量校验（新增包要把 id 加进 `every_builtin_pack_is_valid` 的列表）；集成测试 `builtin_packs_reconfigure_through_the_engine` 用真实引擎对着本机 sshd 跑每个包的「更新配置」（单节点、不带 VIP），验证包和引擎接得上。角色 ID 用 `ch` / `keeper` / `proxy`，和原 cluster.conf 一致——节点脚本按这些名字判断角色，改 ID 要连脚本一起改。
- ClickHouse 包（`src-tauri/packs/clickhouse/`，2026-12-06）：渲染改在节点上做（`remote/render.sh`，原 `lib/render.sh` + `lib/tune.sh` 合并，参数从环境变量取；性能调优按本机 CPU / 内存算）；`node-prepare.sh` / `apply-config.sh` / `vip.sh` 原样复用（`node-prepare.sh` 只把参数默认值改成从环境变量取）；节点脚本判角色一律用 `ch` 这个名字。**新旧渲染对同一份配置逐字节一致**，由 `cluster/tests/pack-ch-render.sh` 比对（带 VIP 和不带 VIP 两份配置，改渲染时先跑它）。离线镜像走 `IMAGE_TAR`（见下面「五个 Compose 包的离线镜像包」）。**包里的脚本没有在真实 Linux 节点上跑过**，包里 `verified = []` 不许改成非空，除非真机验证过。
- EMQX 包（`src-tauri/packs/emqx/`，2026-12-06）：角色 `emqx`（字段 `type`：core / replicant，不填 = core）和 `lb`；节点地址必须是机器自己的内网 IPv4（节点名 `emqx@IP`）。渲染前有一步「采集各节点硬件」（`hw.sh` + `collect = "HW"`）。种子节点 = 清单里第一个 core：先启动它、建账号、冒烟测试都只在它上面做。管理接口一律在节点上 `docker exec -i emqx curl -K -`（凭据和请求体走标准输入）。**新旧渲染逐字节一致**（`pack-emqx-render.sh`）；节点脚本另有离线测试（`pack-emqx-scripts.sh`，114 项）。`remote/vip.sh` 和 ClickHouse 包、原 `cluster/` 里的一字不差（测试会比对）。**TLS 接入已接上（2026-12-06，见下一条）。不支持**：压测 bench。**没有在真实 Linux 节点上跑过**。
- **TLS 证书的通用做法（用户自己提供，2026-12-06 先在 EMQX 上做了，随后是 RabbitMQ、Kafka）**：三个 `file` 参数 `TLS_CERT` / `TLS_KEY` / `TLS_CA`（文件名随意）+ `TLS_VERIFY_PEER`；**选了证书 = 打开 TLS**，不另设开关。步骤顺序固定：`cert-upload` / `key-upload` / `ca-upload`（传到 `<部署目录>/.certs/{cert,key,ca}/`，三个目录分开——用户的证书和私钥可能同名）→ `certs`（`remote/certs.sh`，只读：PEM 格式、私钥不带口令、没过期、和私钥是一对；不通过就什么都不改）→ `render`（把文件按固定名字 `cert.pem` / `key.pem` / `cacert.pem` 放进暂存目录，umask 077）；「安装」和「更新配置」都要带这几步（换证书走更新配置）。`apply.sh` 在这次的配置不带证书时把部署目录里以前的证书和私钥删掉。端口：检查节点、放行防火墙、`[[claim]]` 都要把 TLS 端口算上（`when = "TLS_CERT"`——**占用声明的 `when` / `unless` 现在可以引用 file 类型的参数**，只看有没有值；`value` 里仍然不行）；单机集群用 `local.sh compose` 新加的写法 `?参数名:角色:端口`（参数有值才映射）。`certs.sh` 要兼容老 openssl：**不要用 `openssl x509 -ext`**（CentOS 7 的 1.0.2 和 LibreSSL 没有），从 `-text` 的输出里找；老版本的 subject 写法是「 /CN=x」。离线测试用本机 openssl 现签证书，新老两种 openssl 都要跑一遍（`PATH=/usr/bin:/bin:$PATH` 时用的是系统自带的 LibreSSL，它做不出过期证书，那一项会跳过）。EMQX 的 TLS 在 EMQX 上终结，HAProxy 原样转发（原脚本就是这么做的），渲染结果和原脚本的 `TLS_CERT_DIR` 逐字节一致。**没在真实 EMQX 上验证过 TLS 握手**；冒烟测试不测 TLS 端口。`remote/certs.sh` **在 EMQX、RabbitMQ、Kafka 三个包里内容相同**（`pack-rabbitmq-scripts.sh` 会比对；它的用例在 `pack-emqx-scripts.sh` 里），以后别的包接 TLS 直接复制。RabbitMQ：原脚本是控制机给每台节点各签一张证书（`lib/tls.sh`），现在所有节点用用户给的同一张；`render.sh` 里的 `tls_node` 换成「把用户的文件放成 node.crt / node.key / ca.crt」，没给 CA 时 `ca.crt` 就是证书文件本身（**这一点没在真实 RabbitMQ 上验证过**）；不再生成 `node.pem`（私钥 + 证书链的合订本，RabbitMQ 用不着）；参数 `AMQPS_PORT` / `PROXY_AMQPS_PORT`，入口和 rabbit 同机时两者要不同。新旧比对的办法：把旧工具签出来的三个文件当成「用户提供的」喂给新渲染，连证书文件一起逐字节比。Kafka：参数多一个 `TLS_VERIFY_HOSTNAME`（默认 true = 和原脚本一样 `ssl.endpoint.identification.algorithm=https`）——**一张证书给所有节点用时，证书里通常没有各节点的内网地址，而 Kafka 节点之间按节点地址互连，开着校验集群会起不来**，所以关掉时写空的 `ssl.endpoint.identification.algorithm=`、管理界面的 `KAFKA_CLUSTERS_0_PROPERTIES_SSL_ENDPOINT_IDENTIFICATION_ALGORITHM: ""`、监控加 `--tls.insecure-skip-tls-verify`（加密和 CA 校验照旧）。`tls_node` 拼出 node.pem = 私钥 + 证书链（+ CA），和原脚本一致；私钥只传到 broker / controller（`key-upload` 的 `on`），证书和 CA 传到所有节点（管理界面的 public/ca.crt 从本节点的 .certs 读）；`public/` 和 `kafka/tls/` 在这次的配置不带证书时由 `apply.sh` 删掉。`certs.sh` 里新加了「节点的地址在不在证书的适用名单里」的提醒，**只在设了 `TLS_VERIFY_HOSTNAME` 的包（Kafka）里才出**；地址要整段比（`10.0.0.1` 不能被 `10.0.0.100` 算作覆盖）。
- 写清单测试时用 awk 取某一节里的某一行，**要在这个节的 `id =` 处停下**（`/^id = /{exit}`）：否则那一行被删掉后会匹配到下一个步骤里的同名行，测试就成了摆设（Kafka 的 key-upload 踩过）。
- Kafka 包（`src-tauri/packs/kafka/`，2026-12-06）：原 `cluster/mq-cluster` 是三个产品共用一个入口，迁移时**拆成三个独立的包**（RocketMQ、RabbitMQ 还没做）。角色 `controller`（奇数台）/ `broker` / `ui`，字段 `node-id`（controller 和 broker 必填，全集群不能重复——跨角色的重复由 `check-inventory.sh` 查）和 `rack`。集群 ID 是普通参数 `CLUSTER_ID`，`generate = "b64url:16"`（引擎新增的生成格式：N 个随机字节的 base64url），第一次保存时生成、之后不变。Kafka 命令行工具一律 `docker exec kafka bash -c "unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS; …"`（不去掉的话工具会抢 broker 的监控端口起不来），凭据用容器里挂载的 `admin.properties`。滚动顺序：纯 controller → 当前 KRaft leader → broker（`orderLast = ["leader", "broker"]`；查不到 leader 的纯 controller 按 leader 排）。开始前的检查 `rolling-ready`（URP=0 且查得到 leader）、每台之后 `recovered`（重新注册、URP=0、仲裁正常，最长等 30 分钟）；**未同步分区查不出来一律算「查不出来」，不当成 0**。JMX agent 由每台节点自己下载到 `<部署目录>/.cache/`（`fetch-jmx.sh`，`when = "METRICS_ENABLE"`）。**新旧渲染逐字节一致**（`pack-kafka-render.sh`）。TLS（SASL_SSL）已接上（见「TLS 证书的通用做法」）。**没有在真实 Linux 节点上跑过**。
- RocketMQ 包（`src-tauri/packs/rocketmq/`，2026-12-06）：角色 `namesrv`（奇数台，内嵌 Controller）/ `broker`（字段 `group` = broker 组名，必填）/ `grpc` / `dashboard`。**渲染脚本里的函数是用脚本从原 `products/rocketmq.sh` 里按函数原样摘出来的**（只改了指标开关的写法和注释里的工具名），比手抄可靠——以后迁移别的包优先这么做。`mqadmin` 在本机容器里跑（有 broker 用 rmq-broker，其次 rmq-namesrv、rmq-proxy），它自己的退出码不可靠、一律按输出判断；`docker exec` 失败才算「查不出来」。查 Controller leader 时挨个问每台 namesrv。滚动重启三段：`roll-namesrv`（follower 先、leader 最后，每台之后等 Controller 有 leader 再等 5 秒）→ `roll-broker`（所有组的从先、所有组的主后；开始前要求每台所在的组已同步，每台之后等它的组恢复同步，最长 25 分钟）→ `roll-proxy`。升级和重启用同一组步骤，镜像在每台重建前才换（`recreate.sh <服务>`，dashboard 不换）。**已知限制**：`mqadmin createUser` 只能从命令行收密码，这里用 `docker exec -e APP_PASSWORD` 传进容器、命令里写 `"\$APP_PASSWORD"` 让容器里的 shell 展开——不出现在节点上 docker 的命令行里，但容器里 mqadmin 的 Java 进程自己还带着它一两秒。**新旧渲染逐字节一致**（`pack-rocketmq-render.sh`）。不支持 TLS。**没有在真实 Linux 节点上跑过**。
- RabbitMQ 包（`src-tauri/packs/rabbitmq/`，2026-12-06）：角色 `rabbit`（奇数台）/ `proxy`（HAProxy 入口，VIP 时恰好 2 台）；rabbit 节点的地址要么全是 IP 要么全是主机名。`vip.sh` 的归属标记是 `mq-cluster/rabbitmq/<集群名>`（和原脚本一致）。**账号定义文件 `definitions.json` 里的密码哈希**（base64(4 字节盐 + sha256(盐 + 密码))）：原来在控制机上用随机盐生成一次、各节点共用；现在每台节点各自渲染，盐从「节点间 Cookie + 密码」单向派生，每台算出的文件完全相同、重复渲染不变，只用 sha256sum + printf（不依赖 openssl）。**节点间 Cookie 由 `apply.sh` 写到 `<数据目录>/data/.erlang.cookie`**（先写临时文件、设好属主 999 和权限 400 再改名；Cookie 为空时在动任何文件之前就拒绝——空 Cookie 会让 RabbitMQ 起不来）。滚动的每一台在 `recreate-rabbit.sh` 里按顺序做：查「停掉它队列仍有多数派」（不满足就不动）→ 进维护模式（drain）→ 换镜像（升级时）→ 重建 → 等容器健康（最多 10 分钟）→ 退出维护模式（revive）；之后引擎等 `cluster-full` 再等 10 秒。VIP 的 keepalived 重启和 HAProxy 重建都用 `mode = "rolling"` + `settle = 5` 逐台做，两台不同时断。冒烟测试用业务账号经入口的 HTTP API，凭据走 `curl -K -`。**渲染与旧版一致**（`pack-rabbitmq-render.sh`，密码哈希除外）。TLS（AMQPS）已接上（见「TLS 证书的通用做法」）。**没有在真实 Linux 节点上跑过**。
- Redis 包（`src-tauri/packs/redis/`，2026-12-06）：只有一个角色 `redis`（主机），每台主机上放几个实例由拓扑规划决定。**拓扑文件在每台主机的 `<数据目录>/topology.txt`**（每台一份、内容相同，只追加）：`topo-read`（`collect = "TOPO"`，每台把自己那份压成一行）→ `plan.sh` 每台各算一遍并保存（各台不一致时只接受「一份是另一份的开头」，取长的；别的情况拒绝）。规划、渲染、建集群 / 扩容对账、健康检查、归位的函数都是从原脚本原样摘的；**这个包的脚本由 `/tmp` 里的一次性生成器拼出来，每个脚本自带公共片段，改公共逻辑要每个脚本都改**。redis-cli 一律在本机的一个实例容器里跑（`pick_local` 优先挑在运行的），访问别的主机也从这里连；密码在容器里从 redis.conf 读。滚动重启按主机逐台（`restart-host.sh`：先从后主，主先切走，等同步完），开始前和每台之后都要过 `cluster-ok` 探测，最后归位。扩容 = 改部署后再点「安装」。没有 BASE_DIR（东西都在数据目录）。**新旧拓扑和 redis.conf 一致**（`pack-redis-render.sh`）。离线镜像包走 `IMAGE_TAR`（file 参数，传到 `<数据目录>/.images/`，本机没有镜像时 `docker load`）。不支持按单台 / 单实例操作、换镜像。**没有在真实 Linux 节点上跑过**。
- MySQL 包（`src-tauri/packs/mysql/`，2026-12-06）：不用 Docker（官方二进制包 + systemd）。角色 `db`（字段 `ports`：实例端口，不填 = 3306，同机多实例写 `3306,3307`；清单里第一个实例是初始主节点）和 `router`。**整个包只有一个节点脚本 `remote/agent.sh <动作>`**，分四段：参数整理 → 原 `cluster/mysql-cluster/lib/` 的 7 个节点库（**原样，夹在「以下原样取自 … / … 结束」两行标记之间，测试会逐字节核对；要改库就两边一起改**）→ 从控制机侧摘来的函数（校验、拓扑、包名、MySQL Shell 的 JS）→ 各动作。安装包由每台服务器自己准备（online = 自己下载；offline = 手工放到 `<软件目录>/packages/`，缺了报出完整路径）。MySQL Shell 的管理脚本在节点上生成到 `mktemp` 的 700 目录里（文件 600），退出时删。`TARGET`（切主 / 移除 / 恢复的命令参数）必须是 `IP:端口`，脚本里再校验一遍（会拼进 JS）。「移除实例」= 移出集群 → 实例所在的那台把它停掉 → 提醒用户从部署里去掉。「重新计算配置」（命令 id 仍叫 `reconfigure`）只写 `my.cnf.new`，不覆盖正在用的。**新旧 my.cnf / keepalived.conf / JS 一致**（`pack-mysql-render.sh`）。三个安装包可以在参数里选（`SERVER_PKG` / `SHELL_PKG` / `ROUTER_PKG`，传到 `<软件目录>/packages/`，脚本不用改——它本来就按文件名在那里找）。不支持分发依赖和 keepalived 的离线包、不同架构混用、滚动重启。**没有在真实 Linux 节点上跑过**；安装实例、Router bootstrap 这两段连离线测试都没有覆盖（只靠原样的库）。
- 「服务器准备」包（`src-tauri/packs/server/`，2026-12-06）：和别的包不一样，**每条命令是一件独立的事**（没有一条龙的「安装」），整个包一个节点脚本 `remote/agent.sh <动作>`；角色只有 `host`，部署方式 `single`（一台）/ `cluster`（多台，每台各做一遍）；没有 `[[claim]]`。安装 Docker 的函数原样取自 Redis 包的 `prepare.sh`（夹在两行标记之间，测试会比对，要改两边一起改）。**三件会把人关在外面的事各有保护，改这几段时不能削弱**：①改 SSH 端口分两步——`ssh-port-add` 只加不减（先 SELinux / 防火墙放行，配置在副本上改、`sshd -T` 的端口集合和预期一模一样才换上去，重新加载后没在听就改回去；新端口行写在文件最前面，写在末尾会落进 `Match` 块），用户自己把连接端口改成新的，`ssh-port-drop` **只有这次就是从新端口连进来的才肯关旧的**（先看服务器自己的 `SSH_CONNECTION`，走 sudo 拿不到时退回引擎给的 `QIMEN_NODE_SSH_PORT`——为这个新加的环境变量）；②`fw-enable` 先放行 `sshd -T` 查出的端口再打开，查不出来不开，CentOS 系有容器在运行时拒绝；③`ip-static` 先用 `systemd-run` 定一个 5 分钟后的自动改回，再改（实际生效放到后台 2 秒后做，脚本要先把话说完），`ip-confirm` 核对地址确实是新的才取消定时器；只支持 netplan 和 NetworkManager。④`ssh-password-off`（禁止密码登录）**只有 Qimen 这次不是靠密码登录的才肯做**：引擎在 `prepare` 里把连接的登录方式放进每个节点的参数 `QIMEN_NODE_AUTH`（password / key / agent / interactive；预设节点展开时也带上），不是 key / agent 一律拒绝；`PasswordAuthentication no` 写在主配置最前面（sshd 以先出现的为准，`sshd_config.d` 里云厂商写的盖不过它）。其余几件：`hostname`（顺手把自己加进 `/etc/hosts`；多台时走角色字段 `hostname`）、`timezone`、`timesync`（chrony；原来的 pool / server 行注释掉，自己那几行夹在 `# >>> qimen` / `# <<< qimen` 之间整段替换，起不来改回去）、`ssh-key`（按「类型 + 内容」查重，备注不同也算同一把）。**脚本开了 `set -euo pipefail`：`x=$(会失败的命令 | awk …)` 会让整个脚本不带任何说明直接退出**（做禁止密码登录时测出来的），要么函数里先 `out=$(命令) || return 0` 再处理，要么后面跟 `|| x=""`。固定 IP 的输入有两路：命令参数 `NEW_IP / GATEWAY / DNS_SERVERS / IFACE`（一台时用；多台时填了 `NEW_IP` 直接拒绝）和角色字段 `ip / gateway / iface`（多台时各填各的；`single` 的预设会把字段清掉，所以一台时只能走命令参数）。改密码的新密码是**命令自己的密码类参数**（不保存，经环境变量 → `chpasswd` 的标准输入）。软件源只会配 Ubuntu / Debian / CentOS 7、8（存档）/ Rocky / AlmaLinux，别的如实拒绝。脚本里 `/etc`、`/var` 前面都带 `$R`（`QIMEN_TEST_ROOT`，离线测试的钩子，部署时不设）；测试在 macOS 上跑，所以脚本里不用 `sed -i`、不用 `\s`。**整个包没有在真实 Linux 上跑过**，连 apt / yum / firewalld / sshd / nmcli / netplan 的真实行为都没验证。
- 测试里的临时目录要先 `cd … && pwd -P` 规整一下：macOS 的 `$TMPDIR` 以 `/` 结尾，拼出来的路径带 `//`，过不了包里「目录必须是规整的绝对路径」的检查。节点脚本会把 `/usr/sbin` 放到 PATH 最前面的，测试里要把那一行换掉，否则本机真的 `sysctl` 会排到假命令前面。
- **挂了 `trap … EXIT` 的脚本里不要用 `${变量:?}` 做检查**：bash 3.2 下失败时退出码会变成 0（做 Redis 包时测出来的），用 `[ -n … ] || die`。
- 用脚本从原 bash 源码里按函数摘代码时，**函数的结束要认 heredoc**：JSON、keepalived 配置这类 heredoc 里有顶格的 `}`，按「第一行单独的 `}`」找结尾会把函数截断（做 RabbitMQ 时踩到，当场报错没有流出去）。
- 节点脚本的离线测试里，**执行脚本时标准输入要给空的**（`</dev/null`）：引擎执行节点脚本时就是这样；不这么做的话，脚本里某个命令一旦去读标准输入，测试会一直卡住。
- 迁移 Kafka 时在原脚本 `cluster/mq-cluster/products/kafka.sh` 里发现并修了一个缺陷：清单最后一行是没有 node_id 的节点（单独一台 ui）时，`for … do is_uint x && echo x; done | sort` 的退出码是 1，在 pipefail + set -e 下整个工具不带任何提示直接退出。已按约定在 `cluster/tests/bench/test-mq.sh` 里补了回归（F 组）和对照。**写 bash 循环体时不要用 `条件 && 动作` 收尾，用 `if`**。
- 集成测试 `cargo test --lib deploy::itest -- --ignored --test-threads=1`（对着本机 sshd）。测试里的几台「节点」其实是同一台机器，所以测试包的分发步骤是逐台的。只验证引擎本身；**包里的脚本在真实 Linux 上的行为没有验证过**。

## 部署脚本（cluster/）补充说明

- 控制机是 macOS 自带的 bash 3.2：不能用关联数组、`mapfile`、`${x,,}`；变量后面紧跟中文字符时必须写成 `${var}`（否则多字节字符会被并进变量名）。节点是 Linux bash 4+。
- 改完脚本跑 `cluster/tests/run-all.sh`。它把 `tests/bench/` 复制到临时目录，用假的 ssh / docker / systemctl 跑完整流程，不往仓库里写任何东西；原始压缩包在场时还会跑「对照」（证明缺陷在原件里确实存在）。修一个缺陷就补一条回归和一条对照。离线回归证明不了真实 Docker / systemd / keepalived / 各产品的行为，这类结论要写明「未经真机验证」。
- 同一台机器上几套工具共用的东西，各包必须按同一个约定来：
  - keepalived：`keepalived.conf` 首行 `# managed-by: <工具>/<集群>`。别人的不覆盖、不重启、不停；没有标记的只在「没在运行 / 里面已是本集群的 VIP / 安装包自带样例」时备份后替换。ClickHouse / EMQX / MQ 走 `remote/vip.sh`（**三个包里内容相同，改动时三处一起改**），MySQL 走 `lib/keepalived.sh`。
  - 保留端口：合并写入 `/etc/sysctl.d/99-zz-reserved-ports.conf`（文件 ∪ 内核当前值 ∪ 本次要加的），不覆盖别人的。
  - Docker：`/etc/docker/.*-managed` 标记，按文件名排在最前的那个工具负责 `daemon.json`，其余不改。
- 任何会改动节点的命令先在所有相关节点上做完只读检查，有一台不通过就一台都不动（`push` / `vip` 的预检）。查询失败不能当成「健康」或「0」。
- 密码不进命令行参数、不进日志；节点侧脚本经 ssh 标准输入送入 `bash -s`。
- 绝不能提交：`build/`、`output/`、`.state/`、`logs/`、`cache/`、`cluster.conf`、`credentials.conf`、`conf/*.conf`（含密码、集群 ID、CA 私钥；各包 `.gitignore` 已排除）。

## SQLite 驱动补充说明

- 文件路径从连接选项 `filePath` 或 `database` 读取（前者优先）。
- 只读模式走 `SQLITE_OPEN_READ_ONLY`，读写模式走 `READ_WRITE | CREATE`。
- 一个连接一个文件；`ping()` 返回 schema 为 `main`，`schemas()` 只返回 `[main]`。
- `INTEGER PRIMARY KEY` 是 rowid 别名，SQLite 不为它建索引；`indexes()` 在 `PRAGMA index_list` 为空时，从 `PRAGMA table_info` 的 pk 列合成一条 `kind: "primary"` 的索引（与 Navicat / TablePlus 展示一致）。
- 多语句按分号拆分，前面的用 `execute()`，最后一条用 `prepare()` + `raw_query()` 以接住可能的结果集；前面语句出错时返回 `Err`（由 `DbManager::query` 包成带 error 的 ResultSet）。
- 取消：`InterruptHandle::interrupt()`（线程安全），`map_err` 把 `ErrorCode::OperationInterrupted` 转 `AppError::Cancelled`。
- 集成测试用 `randomblob(1000000)` 让每行生成慢下来，确保 1500ms 内能拦截；CTE 生成行太快，默认 500 行限制在取消前就完成了。
- `column_decltype` 特性必须启用，否则 `Statement::columns()` 迭代器不可用。
- `Connection` 是 `!Sync`（内有 RefCell），所有同步调用包在 `spawn_blocking` 里，连接用 `Arc<Mutex<Connection>>` 跨任务共享。

## SQL Server 驱动补充说明

- `db/mssql.rs`，tiberius 0.13，features `tds73, tds80, native-tls, winauth, sql-browser-tokio`，**不用 rustls**：老 SQL Server（2008 / 2012 未打补丁）只支持 TLS 1.0/1.1，rustls 连不上；系统库（macOS Security.framework / Windows SChannel）能连。也避免 tokio-rustls 默认拉进 aws-lc-rs。`cargo tree -i aws-lc-rs` 必须为空。
- TLS 选项：disable → `NotSupported`；prefer → `On`，服务端不支持加密时**回落明文重连**；require / verify → `Required`；只有 verify 校验证书（自签证书是 SQL Server 的常态）。
- `host\实例名` 写法走 SQL Browser（UDP 1434）找端口；用户名含 `\` 在 Windows 上走集成认证（SSPI），macOS 上退回 SQL 登录。
- 一个 `Client` 同时只能跑一个请求，`cancel_query` 又要独占借用，所以**取消 = 另开连接 `KILL <spid>`**（spid 连接时记下）。KILL 会结束整个会话：execute 收到断线后把 `dead` 置位并返回 `Cancelled`，下次 execute 自动重连。
- TDS 结果流不能半途丢（丢了连接就脏），截断后把剩余行读完再返回；多结果集只取第一个，其余读掉。`simple_query` 不回传 DONE 行数，DML 的 affected 再查一次 `@@ROWCOUNT`。
- 日期类型不引 chrono，自己换算：`datetime` 自 1900-01-01 按 1/300 秒；`date / datetime2 / datetimeoffset` 自 0001-01-01，小数位按列 scale；decimal 走整数 + scale 拼字符串，不经 f64。
- 分页：2012+（major ≥ 11）用 `OFFSET … FETCH`，没排序时 `ORDER BY (SELECT NULL)`；更老的回退 `ROW_NUMBER()` 包一层。
- 字符串字面量加 `N` 前缀（`N'…'`），否则 varchar 列里的中文会变问号。
- `guard.rs`：`EXEC sp_help* / sp_columns* / sp_tables* / sp_who` 算只读，其他 `EXEC` 当写操作。
- 「库」列表展示的是 schema（dbo 等）；一个连接绑定一个 database，切库要改连接设置。
