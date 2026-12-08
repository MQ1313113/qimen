# Qimen 设计方案 v0.6

> v0.6（2026-12-05）：§5.5「部署编排」按五套脚本的实际代码重新核对并修订。脚本已入库 `cluster/`、修复缺陷并配了离线回归；修正了 v0.5 里「各包都能直接在节点上渲染」「用 Qimen 的驱动做健康探测」等与实际不符的假设；新增部署状态、主机级资源、三态探测、带参数的命令；迁移之前先做真机验证。
> v0.5（2026-12-02）：新增 M3.5「部署编排」（§5.5）：把用户现有的五套集群部署脚本抽象成「部署包 + 通用引擎」，面向后续不断新增的产品设计。
> v0.4（2026-12-02）：M3 数据库客户端详细设计（§5.3.1）；按用户实际连接分布把 ClickHouse 提前到第一批。
> v0.3（2026-11-30）：按「最好、最兼容、最稳定」复审。修正达梦/Oracle 驱动在 macOS 不可行的问题，引入 JDBC 桥；补充老服务器兼容、凭据主密钥、稳定性与测试策略。

> 跨平台「连接工作台」：SSH 终端 + 数据库客户端 + Redis 客户端，三合一，统一管理连接、凭据和隧道。

## 1. 定位与目标

| 维度 | 目标 |
|---|---|
| 平台 | **macOS 10.15+（Universal：Apple Silicon + Intel）+ Windows 10 1803+ / 11 x64，同时发布** |
| 体验 | 启动 < 1s、内存占用低；遵循各平台习惯（macOS 用 ⌘、Windows 用 Ctrl），深色模式 |
| 核心价值 | **一个连接树管所有资源**：同一台服务器下挂 SSH、MySQL、Redis，数据库/Redis 可一键走该服务器的 SSH 隧道 |
| 不做（v1） | 团队协作/云同步、ER 设计器、数据迁移/ETL、可视化报表、RDP/VNC |

交互参考：
- SSH：**Xshell、MobaXterm**
- 数据库：**Navicat、TablePlus**
- Redis：**Navicat**

## 2. 技术选型：Tauri 2 + Rust + React/TypeScript

| 层 | 选型 | 理由 |
|---|---|---|
| 壳 | Tauri 2（锁定 2.12.x，插件生态跟上后再整体升级） | macOS 用系统 WebKit，Windows 用 WebView2（Win10/11 自带，安装器兜底引导安装）；包体 ~10–20MB |
| 后端 | Rust + tokio | 协议实现、连接池、隧道都在这里，性能和稳定性好 |
| SSH / SFTP | `russh` / `russh-sftp` | 纯 Rust，两平台行为一致；**legacy 算法全部开启但排在现代算法之后**（dh-group1/14-sha1、ssh-rsa、aes-cbc、3des），CentOS 6、老交换机也能连 |
| 终端编码 | `encoding_rs` | UTF-8 / GBK / GB18030 / Big5，每个会话单独设置 |
| Redis | `redis-rs`（含 cluster / sentinel / TLS） | 成熟 |
| 数据库 | 见第 3 节 | |
| 终端渲染 | xterm.js（WebGL 渲染器） | VS Code 同款，兼容性最好 |
| SQL 编辑器 | Monaco 或 CodeMirror 6 | 补全、高亮、多光标 |
| 大表格 | 虚拟滚动表格（Glide Data Grid 或 TanStack Table + 虚拟化） | 百万行结果不卡 |
| 本地存储 | SQLite（连接配置、历史、收藏） | 单文件、可备份 |
| 凭据 | 系统凭据库只存**一把主密钥**（`keyring`）；密码/私钥 AES-256-GCM 加密存 SQLite，AAD 绑定「连接ID\|字段」 | 只弹一次钥匙串授权；绕开 Windows 凭据单条 2560 字节上限；明文永不回传前端 |
| TLS | `native-tls`（系统 TLS） | 比 rustls 更容易连上 TLS 1.0 老服务端；支持自签和客户端证书 |
| JDBC 桥 | Java 子进程 + stdio JSON-RPC（见第 3 节） | 国产库、Oracle、老版本服务端的兼容兜底 |

不选 Electron：包体 150MB+、内存占用高，正是现有 Mac 客户端"用着不舒服"的主要原因之一。
不选 SwiftUI：无法出 Windows 包。

## 3. 数据库驱动策略

| 数据库 | 接入方式 | 分级 | 备注 |
|---|---|---|---|
| MySQL / MariaDB | `mysql_async`（或 `sqlx`） | 内置 | 纯 Rust |
| PostgreSQL | `tokio-postgres` | 内置 | 纯 Rust |
| 人大金仓 Kingbase | 复用 PG 驱动 | 内置 | PG 协议兼容，方言差异单独处理 |
| SQLite | `rusqlite`（bundled） | 内置 | 本地文件 |
| SQL Server | `tiberius` | 内置 | 纯 Rust |
| ClickHouse | HTTP 接口（`clickhouse` crate） | 内置 | 纯 Rust |
| MongoDB | 官方 `mongodb` crate | 内置 | 文档模型，单独一套 UI（集合 / 文档 JSON 视图 + 表格视图） |
| Oracle | 官方 ojdbc11（JDBC 桥） | 按需安装 | 一个 jar 覆盖 11g–23ai；Instant Client 23 不再支持老服务端，故不用 |
| 达梦 DM | 官方 DmJdbcDriver（JDBC 桥） | 按需安装 | 达梦 DPI/ODBC/Go 驱动均无 macOS 版，Mac 上只有 JDBC 可行 |
| 其他长尾 | 自定义 JDBC（用户指定 jar + 驱动类） | 按需 | DBeaver 做法；ODBC 在 Mac 上缺驱动，不采用 |

**JDBC 桥**：`qimen-jdbc-bridge` Java 子进程，stdio JSON-RPC 通信，结果分批流式返回，崩溃自动重启不影响主程序。运行环境为 jlink 裁剪的 Temurin JRE 17（约 45MB），首次使用 JDBC 时下载，不进安装包。

**每个连接都有「驱动：内置 / JDBC」开关**：MySQL 5.1、SQL Server 2008 等老版本内置驱动握手失败时，一键切到官方 JDBC 驱动。人大金仓默认用 PG 驱动，Oracle 兼容模式/国密认证时切官方 JDBC。MongoDB Rust 驱动只支持 4.0+，更老的走 JDBC 桥（P2）。

设计要点：
- 统一 `trait DbDriver { connect / list_schemas / list_objects / describe / execute_stream / cancel }`，新增数据库只实现 trait。
- **方言层**单独抽象：补全关键字、分页语法（LIMIT / TOP / ROWNUM / FETCH）、元数据查询、标识符引号。
- 驱动管理页：查看已安装驱动、版本、下载/删除按需驱动。

## 4. 架构

```
┌──────────────────── 前端 (React/TS, WebView) ────────────────────┐
│ 连接树 │ 标签页容器 │ 终端(xterm) │ SQL编辑器+结果表 │ Redis浏览器 │
└────────────────────────────┬─────────────────────────────────────┘
                 Tauri IPC（命令 + 事件流 / Channel）
┌────────────────────────────┴─────────────────────────────────────┐
│ Rust Core                                                         │
│  ├─ ConnectionManager   连接配置 CRUD、分组、标签、导入导出        │
│  ├─ SecretStore         Keychain / Credential Manager 封装         │
│  ├─ TunnelManager       SSH 本地转发 / 跳板链，供 DB/Redis 复用    │
│  ├─ SshService          会话、PTY、SFTP、端口转发、ZMODEM          │
│  ├─ DbService           DbDriver trait + 方言层 + 驱动管理         │
│  ├─ RedisService        SCAN 浏览、类型化读写、命令执行、监控      │
│  └─ Storage (SQLite)    配置、查询历史、命令历史、片段             │
└───────────────────────────────────────────────────────────────────┘
```

关键设计点：
- **隧道是一等公民**：任何 DB/Redis 连接都可选"经由 SSH 连接 X"（可多跳），TunnelManager 复用同一 SSH 会话，按引用计数关闭。
- **流式结果**：查询结果按批（如 500 行）推给前端，支持中途取消。
- **终端数据通道**：PTY 输出用 Tauri Channel 二进制推送，不走 JSON，保证大量输出和 `top` 刷新流畅。

## 5. 功能规划

### 5.1 通用
- 左侧连接树：分组 / 标签 / 环境颜色（本地/测试/生产，TablePlus 式配色，生产红色警示）/ 搜索
- 快速打开（⌘K / Ctrl+K）
- 多标签 + 分屏 ✅；会话恢复 ✅（2026-12-05，重启后恢复标签和分屏布局，不恢复终端里的历史输出）
- 配置加密导出/导入备份 ✅

### 5.2 SSH 客户端（Xshell / MobaXterm 风格）
| 优先级 | 功能 |
|---|---|
| P0 | 左侧会话管理器树 + 顶部**快速连接栏**（输入 `user@host:port` 回车即连） |
| P0 | 密码/私钥（OpenSSH、PEM、PuTTY .ppk，可浏览选择文件）/ssh-agent（macOS SSH_AUTH_SOCK；Windows OpenSSH agent + Pageant）/ **keyboard-interactive（OTP、JumpServer 堡垒机）**、known_hosts 校验、xterm 终端、多标签、断线重连、主题/字体/编码 |
| P0 | 跳板机（多跳）、本地端口转发 |
| P0 | **终端左侧 SFTP 侧栏，跟随终端当前目录**（MobaXterm 式），拖拽上传下载、传输队列 |
| P1 ✅ | **rz/sz（ZMODEM）** |
| P1 ✅ | 多会话命令广播（撰写栏：发到当前窗格 / 当前标签 / 所有终端；同步键盘输入）、命令片段（2026-12-05） |
| P2 ✅ | 远程转发（服务器上监听 → 本机）、动态转发（本地 SOCKS5）（2026-12-05） |
| P1 ✅ | 会话导入：`~/.ssh/config`、Xshell `.xsh`、MobaXterm `.mxtsessions` |
| P2 | 远程 / 动态转发（SOCKS）✅（2026-12-05）；服务器资源监控小面板、X11 转发、Telnet、串口未做 |

### 5.3 数据库客户端（Navicat / TablePlus 风格）
| 优先级 | 功能 |
|---|---|
| P0 | 连接树展开 库 → 模式 → 表/视图/函数/存储过程 |
| P0 ✅ | 主区显示**对象列表页**（Navicat 式：表名、行数、大小、引擎、注释；可筛选、排序）。入口：库的右键菜单 / 悬停按钮 |
| P0 | 双击表打开数据网格：筛选栏、排序、分页、虚拟滚动；复制为 CSV/JSON/INSERT |
| P0 | SQL 编辑器：高亮、基于元数据的补全、执行选中/当前语句、多结果集、执行计划 |
| P1 ✅ | 网格行内编辑，**提交前显示待执行 SQL**（TablePlus 式 ⌘S/Ctrl+S 提交）；一个事务、逐条核对影响 1 行；无主键的表和 ClickHouse 只能新增 |
| P1 | 表设计器（字段 / 索引 GUI 编辑 + 新建表，生成 SQL 预览）✅；外键、主键变更、列顺序未做 |
| P1 ✅ | 导出 CSV/Excel/SQL、导入 CSV；查询历史、收藏 |
| P1 | 生产库危险语句二次确认（无 WHERE 的 UPDATE/DELETE、DROP、TRUNCATE） |
| P2 | 结构对比、数据对比 |

#### 5.3.1 M3 详细设计（2026-12-02）

**范围与顺序**：框架 + MySQL → ClickHouse → PostgreSQL（人大金仓复用）→ SQLite → SQL Server。每种库一个提交，带真实服务端集成测试（本机 Homebrew 的 mysqld / clickhouse，随机端口、临时数据目录，测试结束销毁）。第一批不做行内编辑、表设计器、导入导出。

**驱动（全部纯 Rust，Windows 不需装任何东西）**

| 库 | crate | 说明 |
|---|---|---|
| MySQL / MariaDB | `mysql_async`（rustls-ring） | 文本协议 `Value` 枚举，动态类型直接转字符串；支持 mysql_native_password / caching_sha2 / sha256，老到 5.1 |
| ClickHouse | HTTP 接口（`reqwest` rustls） | `FORMAT JSONCompactEachRowWithNamesAndTypes`，一行一行流式解析；8123 端口，兼容所有版本 |
| PostgreSQL / 金仓 | `tokio-postgres` + rustls | 用 simple_query 文本模式拿字符串，RowDescription 拿列类型 |
| SQLite | `rusqlite`（已有） | 本地文件 |
| SQL Server | `tiberius` | TDS 7.x，2008 起 |

**后端抽象（`src-tauri/src/db/`）**

```rust
#[async_trait]
trait Driver: Send + Sync {
    async fn ping(&self) -> AppResult<ServerInfo>;            // 版本、当前库
    async fn schemas(&self) -> AppResult<Vec<Schema>>;        // MySQL：database；PG：database + schema；CH：database
    async fn tables(&self, schema: &str) -> AppResult<Vec<TableInfo>>;   // 名称、类型（表/视图）、行数估计、大小、引擎、注释
    async fn columns(&self, schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>>;
    async fn indexes(&self, schema, table) -> AppResult<Vec<IndexInfo>>;
    async fn ddl(&self, schema, table) -> AppResult<String>;  // SHOW CREATE TABLE 等
    async fn query(&self, sql: &str, limit: usize, cancel: CancelToken) -> AppResult<QueryResult>;
    fn dialect(&self) -> &dyn Dialect;
}
trait Dialect { fn quote_ident(&str) -> String; fn page_sql(base, order, limit, offset) -> String; fn count_sql(..); fn explain_sql(..); fn keywords() -> &[&str]; }
```

- `QueryResult { columns: Vec<Column{name, type_name, nullable}>, rows: Vec<Vec<Cell>>, truncated: bool, affected: Option<u64>, elapsed_ms, more_results }`。`Cell` 是 JSON：null / 字符串 / 数字 / 布尔；二进制转十六进制；日期时间按服务端文本原样。
- 每个连接一个 `DbSession`（驱动 + 可选隧道租约 + protected 标记），`DbManager` 管会话，与 Redis 同构；命令层是薄封装，业务逻辑在 `impl DbManager`，集成测试直接调。
- **结果分页**：`query` 默认最多取 `limit` 行（默认 500），多出一行即标记 `truncated`；表数据网格走 `page_sql` 做服务端分页（LIMIT/OFFSET 或 TOP/FETCH），排序和筛选拼进 SQL（标识符经 `quote_ident`，值走参数或方言转义）。
- **取消**：每个查询有 token；MySQL 用另一条连接 `KILL QUERY`，ClickHouse 带 `query_id` 后 `KILL QUERY WHERE query_id=`，PG 用 `cancel_token`。
- **多语句**：前端按分号拆分（忽略字符串 / 注释里的分号），逐条执行，每条一个结果集。
- **生产保护**：复用 `AppError::NeedsConfirm`。拦截规则：`DROP / TRUNCATE / ALTER ... DROP`、无 WHERE 的 `UPDATE / DELETE`、`FLUSH / SHUTDOWN`。规则在 Rust 里做（`db/guard.rs`），前端只负责确认后带 `confirmed=true` 重发。
- **只读模式**：连接选项 `readOnly`，开启时只放行 SELECT / SHOW / DESCRIBE / EXPLAIN / WITH。

**前端（`src/features/db/`）**

- `DbView`：左侧对象树（库 → 表 / 视图，可搜索，显示行数估计），右侧多个内部标签：**数据** / **结构** / **查询**。
- 数据网格：虚拟滚动（只渲染可见行），列宽拖拽，点表头排序（服务端），顶部筛选栏（列 + 运算符 + 值，拼 WHERE），分页条（每页 500，显示总数来自 `count_sql`，大表允许「跳过计数」）。单元格双击弹出完整值（长文本 / JSON 格式化）。复制：单元格、整行（TSV）、选区为 CSV / JSON / INSERT。
- 结构页：字段表（名、类型、可空、默认、注释、键）、索引表、DDL 只读（可复制）。
- 查询页：CodeMirror 6 + `@codemirror/lang-sql`（按库选方言），补全来自对象树元数据（表名、字段名）+ 关键字；⌘↵ 执行当前语句 / 选中；多结果集用结果标签切换；底部显示耗时、行数、截断提示；错误定位到行。执行计划：`EXPLAIN` 按钮，结果同网格展示。查询历史存 SQLite（`query_history` 表，按连接）。
- 危险语句确认框、只读提示、「经 SSH 隧道」标记、生产保护徽标与 Redis 一致。

**测试**：Rust 集成测试起临时 mysqld（`--initialize-insecure`，约 1s）和 clickhouse server（约 6s），覆盖连接 / 元数据 / 分页 / 取消 / 类型转换（NULL、二进制、日期、JSON、超大整数）/ 生产保护；Playwright 用 mock 覆盖树、网格排序分页、编辑器执行与多结果集、确认框。

### 5.4 Redis 客户端（Navicat Redis 风格）
| 优先级 | 功能 |
|---|---|
| P0 ✅ | 单机 / Sentinel / Cluster / TLS / ACL 用户名；db 切换（集群、哨兵 2026-12-05 完成：自动跟随主节点切换和槽位迁移；TLS 自定义 CA / 客户端证书 / 校验级别同日完成；读从节点未做） |
| P0 | 左侧 key 按 `:` 分组成树，SCAN 分页加载（绝不 KEYS *）、模式过滤 |
| P0 | 右侧按类型的值编辑器：String（JSON 格式化/十六进制）、Hash、List、Set、ZSet、Stream；TTL 设置 |
| P0 | 底部命令行（补全 + 历史） |
| P1 | 批量删除（按模式，带预览）、内存占用分析 |
| P1 ✅ | 值解码器：JSON / MsgPack / gzip / zlib / Java 序列化（只列类名和字符串）/ 十六进制（2026-12-05）；Protobuf 未做（需要 schema） |
| P2 | INFO 监控面板 ✅、慢日志 ✅、Pub/Sub 订阅 ✅（2026-12-05）；MONITOR 未做 |

### 5.5 部署编排（M3.5）

**来源与现状（2026-12-05）**：用户的五套集群部署脚本已放进仓库 `cluster/`（ClickHouse、EMQX、MQ〔Kafka / RocketMQ / RabbitMQ〕、MySQL InnoDB Cluster、Redis Cluster；原始压缩包保留在 `cluster/*.tar.gz`）。共约 1.03 万行 bash：控制机侧约 7700 行，节点侧约 2600 行（Redis 的节点侧命令是内嵌在控制机脚本里拼出来的，算在控制机侧）。逐个通读后已修掉一批缺陷（某台节点失败却报成功、查询失败被当成「健康」、同一台机器上几套工具互相覆盖 keepalived / Docker / 内核参数等），并配了离线回归 `cluster/tests/run-all.sh`（9 组 373 项：ssh / docker / systemctl 全部换成假的，不连任何主机；原始压缩包在场时还会跑「对照」，证明每个缺陷在原件里确实存在）。

**进展（2026-12-06）**：引擎内核（清单 / SSH 传输 / 调度与三态探测）已实现并有集成测试；第一个部署包 ClickHouse 已迁移（`src-tauri/packs/clickhouse/`），**节点侧渲染与旧版控制机渲染逐字节一致**（`cluster/tests/pack-ch-render.sh`）。第二个包 EMQX 同日迁移（`src-tauri/packs/emqx/`，渲染同样逐字节一致；为它给引擎加了「采集各节点输出交给后面的步骤」和多段滚动顺序；TLS 接入和压测暂不支持）。用户决定真机验证后置。部署的保存（配置库迁移 v5，密码加密）、后端命令和界面也已完成（侧栏最上面的「连接 / 部署」开关进入）。MQ 拆成三个独立的包，Kafka、RocketMQ、RabbitMQ 都已迁移（`src-tauri/packs/kafka/`、`rocketmq/`、`rabbitmq/`）。Redis Cluster 也已迁移（`src-tauri/packs/redis/`：拓扑文件改为保存在每台主机的数据目录下，规划前先从各主机读回；拓扑和 redis.conf 与旧版一致）。MySQL InnoDB Cluster 也已迁移（`src-tauri/packs/mysql/`：原脚本本来就是「节点上跑 agent」，节点库原样带过去，控制机侧的拓扑 / 选包 / 生成管理脚本挪到节点上；安装包改由各节点自己准备）。**五套脚本的包都齐了。**附件也已实现：`file` 类型的参数（本机文件）+ `action = "upload"` 的步骤，流式传输、节点上核对 SHA-256 后才生效、已有相同文件不重传；已接进全部七个包：Redis 和五个 Compose 包的离线镜像包、MySQL 的安装包。TLS 证书：用户定了「自己提供证书」，EMQX、RabbitMQ、Kafka 已接上（EMQX：选证书和私钥两个文件即打开 8883 / 8084，生成配置前先在节点上检查证书；与原脚本渲染一致），其余四个包同日也已接上：Redis（每个实例另开加密端口，集群内部不加密，Cluster 模式要 7.2 以上）、MySQL（「应用 TLS 证书」：实例 SET PERSIST + RELOAD TLS 不重启，Router 换证书后重启）、ClickHouse（新增 HTTPS 8443 / Native 9440，入口原样转发）、RocketMQ（端口不变，permissive / enforcing）。七个包都支持用户自己提供的证书；都没有在真实节点上验证过握手。部署、查询收藏、命令片段已进 `.qimen-backup`（备份格式 v2；部署带密码，重名改名、执行中拒绝覆盖；收藏和片段按名字合并）。部署方式（`[[layout]]`：single 单节点 / local 单机集群 / cluster 多机集群）已加：7 个包都能单节点装，Redis 有了单机版，Redis / MySQL 能单机集群装；引擎已支持「一台服务器上预设多个节点」（节点 ID `连接ID#序号`、每个节点自己的地址和参数、共用一条连接），ClickHouse 的单机集群已做（每个节点一个内部网络地址，只有入口对外）；EMQX / RabbitMQ / RocketMQ / Kafka 的单机集群也已做（Kafka 每个 broker 另开一个对外监听）。七个包都支持三种装法。执行记录已落盘（`<数据目录>/deploy-runs/`，每次执行一个 jsonl，已打码，每个部署留最近 50 次，可在界面上回看）。主机级资源冲突检查已做（清单里的 `[[claim]]` + `deploy/claims.rs`：端口、目录、内部网段、独占的东西；详情里提醒、安装前确认）。第八个包「服务器准备」（`src-tauri/packs/server/`，部署前置）：环境检查、软件源、常用工具、Docker、Nginx、防火墙、SSH 端口（分两步，只有已从新端口连进来才关旧端口）、改密码、固定 IP（先定 5 分钟后自动改回，确认后才取消）；每条命令是一件独立的事；用户同日要求「每一项做厚」，于是补了：工具组预设、Docker 的 daemon.json 结构化选项（数据目录 / 日志轮转 / 地址池 / iptables，仍只在文件不存在时写）、SSH 常用选项（drop-in，先检查再生效）、按参数生成 Nginx 站点（含 HTTPS 证书）、防火墙按服务放行 / 限来源 / 列出 / 关闭、swap、自定义内核参数、limits、hosts、自定义源文件、自定义脚本；公钥支持一次多把。2026-12-07 又加了「开启 root 登录」（密钥 / 密码 / 关闭），配合引擎新支持的「sudo 要密码」，只能用普通账号登录的服务器也能用了；同日加了数据盘的查看 / 挂载 / 卸载（临时或永久，只格式化空盘，不碰系统盘），「设置 SSH 选项」在主配置不读 sshd_config.d 的老系统（CentOS 7 / 8）上改成写进主配置里 Qimen 自己的一段。引擎同日加了三样：命令参数的可选值到服务器上去读（`optionsFrom`，挂盘时直接在下拉框里选盘）、命令分组（`group`）、「按顺序做一遍」（`[[plan]]`：勾选要做的，一条一条执行，失败的不耽误后面的）；并且打开部署页面不再去读系统钥匙串。「服务器准备」同日支持离线安装：系统安装光盘挂成软件源、离线软件包、Docker 静态包和 Compose 单文件；勾上「这台服务器不能上网」后装软件只用离线源。SSH 终端底部加了服务器状态栏（另开通道取样，不碰用户的 shell）。还没做：步骤产出的状态（`[[state]]`）、失败后从某一步重跑。

**还没做到的**：五套脚本**都没有在真实 Linux 集群上端到端跑过**。离线回归能证明流程、判断、退出码和报错文案是对的，证明不了 Docker、systemd、keepalived 和各产品本身的行为。真机验证是 M3.5 的第一步，排在引擎之前。

**目标**：后续产品不止这五套。所以不做五个写死的功能，而是做「**部署包（pack）+ 通用引擎**」：新增一个产品 = 写一个包（清单 + 节点侧脚本），**不改 Rust、不发新版本**。

**五套脚本的实际形态**（v0.5 是按印象写的，这里按代码核对过）

| 包 | 部署形态 | 清单里的角色 | 配置在哪里生成 | 控制机上要长期保存的东西 |
|---|---|---|---|---|
| ClickHouse | Docker Compose + Keeper + HAProxy + keepalived | `ch` `keeper` `proxy`，可同机；每台带分片 / 副本 / keeper 编号 | 控制机（先 SSH 探测 CPU、内存） | `cluster.conf` 里手填的密码 |
| EMQX | Docker Compose + HAProxy + keepalived | `emqx`（core / replicant）、`lb` | 控制机 | 自动生成的密码、Erlang cookie、API key |
| MQ | Docker Compose；RabbitMQ 另有 HAProxy + keepalived | Kafka：`controller` `broker` `ui`；RocketMQ：`namesrv` `broker` `grpc` `dashboard`；RabbitMQ：`rabbit` `proxy` | 控制机 | 密码、Erlang cookie、KRaft 集群 ID、自签 CA 私钥 |
| MySQL | systemd（二进制包安装）+ Router + keepalived | 实例 `IP:端口` 列表、Router 列表 | **节点**（节点上的 agent 自己探测硬件、生成 my.cnf） | `credentials.conf`、各节点探测结果 |
| Redis | `docker run`，一台主机多个实例 | 主机列表 + 自动规划的主从分布 | 控制机 | 密码、主从分布表 `topology.txt` |

**v0.5 与实际对不上、这一版修正的地方**
1. **渲染**：v0.5 以为各包都有模板、可以直接拿到节点上渲染。实际只有 MySQL 在节点上生成配置；其余四套没有独立的模板文件，配置是控制机上的 bash 直接拼出来的，调优参数也在控制机上算。方向不变（在节点上渲染），但迁移时要把这四套的渲染代码挪到节点侧，见下面「节点自渲染」。
2. **健康探测**：v0.5 打算优先用 Qimen 自己的驱动去探。实际各产品的探测都是在节点上通过 `docker exec <产品自带的命令行>` 做的：Qimen 没有 Kafka / RabbitMQ / EMQX 客户端，不少端口也只对集群内开放。探测改为以节点侧脚本为主。
3. **命令带参数**：`rolling-upgrade <镜像>`、`restart [目标]`、`switchover IP:端口`、`add-node`、`remove-node … --force`、`recover`、`destroy --purge-data`、`smoke --keep`、`bench …`。v0.5 的命令只是一个按钮。
4. **一台机器多套集群**：v0.5 没考虑。实际这是缺陷最集中的地方（见「主机级资源」）。
5. **部署状态**：v0.5 没有这个概念。实际每套脚本都在控制机上留着一份「丢了就再也管不了这套集群」的东西（上表最后一列）。

**原则**
- 控制机侧逻辑由 Rust 引擎承担：Windows 也能用，不依赖控制机上的 bash / ssh / openssl 命令行；复用 russh、跳板、凭据库、隧道池。节点侧保持 bash。
- **节点自渲染**：引擎把「参数 + 清单 + 密钥」经 SSH 标准输入交给每个节点；节点探测自己的硬件，用包里的渲染脚本生成自己那一份配置到暂存目录，再原地同步进部署目录。四套在控制机渲染的包，迁移时把 `lib/render.sh`、`lib/tune.sh` 挪到节点侧——渲染函数本来就是按「第 i 个节点」写的，改动集中在入口。原来的「离线审阅配置」改成：在节点上渲染到暂存目录，把文件清单和内容（密码打码）取回来给用户看，确认后再生效。
- 节点 = 连接树里已有的 SSH 连接（凭据、跳板、known_hosts 全部复用）。一台主机可以同时担任多个角色，也可以同时属于多个部署。
- **部署状态进配置库**：自动生成的密码、cookie、集群 ID、CA 私钥、主从分布表等全部存 SQLite，密文用主密钥加密（同 `secrets` 表），随 `.qimen-backup` 一起备份；控制机上不再有明文的 `cluster.conf` / `credentials.conf` / `build/…/state`。密钥只经标准输入下发，不进命令行参数，不进日志（引擎知道所有密钥的值，写日志前逐个替换掉）。个别产品自带工具只能从命令行收密码的，写进该包 README 的「已知限制」。
- **探测是三态**：健康 / 不健康（带原因）/ 查不出来。「查不出来」一律按不通过处理并如实显示，绝不当成健康——这次修掉的最危险的一类缺陷就是「查询失败 → 当成 0 个未同步分区 → 继续滚动重启」。
- **先整体检查，再动手**：任何会改动节点的命令，先在所有相关节点上做完只读检查，有一台不通过就一台都不动。
- 并发、串行、滚动都由引擎调度，包里的脚本只管「在一台节点上做一件事」并如实返回退出码。脚本里自己做并发、自己吞掉失败的那类缺陷从结构上不再出现。
- 危险步骤（down / destroy / upgrade / purge）走 `NeedsConfirm` 确认框，替代脚本里的 `read -r`；标了「生产环境」的部署，销毁类操作要求输入集群名。

**主机级资源**：一台机器上只有一份的东西，五套脚本原先各管各的。引擎里做成一等概念：包在清单里声明要占用什么；引擎知道每台主机上的全部部署，在规划阶段、动手之前就能发现冲突。节点上的归属标记继续保留，作为第二道防线（防的是 Qimen 之外部署的东西）。

| 资源 | 现在脚本里的约定（已统一） | 引擎里的做法 |
|---|---|---|
| keepalived（整机一份 `keepalived.conf`） | 首行 `# managed-by: <工具>/<集群>`。别人的不覆盖、不重启、不停；没有标记的，只有「没在运行 / 里面已是本集群的 VIP / 安装包自带样例」才备份后替换；ClickHouse / EMQX / MQ 去掉 VIP 后自动让出（MySQL 需手工停） | 一台主机只允许一个部署声明 keepalived；VRRP router-id 由引擎在同网段内分配，不会重复 |
| 保留端口 `ip_local_reserved_ports`（整机一个值） | EMQX / MySQL / Redis 合并写入 `/etc/sysctl.d/99-zz-reserved-ports.conf`；ClickHouse / MQ 目前没有保留自己的监听端口（RocketMQ、RabbitMQ 有几个默认端口落在临时端口范围内） | 引擎取本机所有部署的并集统一写 |
| `/etc/docker/daemon.json` | 旁路标记 `/etc/docker/.*-managed`，先来的负责，其余不改；Redis 只在文件不存在时写 | 由引擎自带的节点工具统一负责，包只声明需要哪些设置 |
| 监听端口 | 靠说明文档提醒错开（如三套工具的 HAProxy 状态页默认都是 8405） | 引擎按主机汇总所有部署的端口，重复就报错 |
| 内核参数 | 各写各的 `/etc/sysctl.d/99-<工具>.conf`，同名参数谁生效取决于执行先后和文件名顺序（如 `somaxconn`、`ip_local_port_range` 各套取值不同） | 同名参数由引擎合并（取更大的上限），取舍不了时提示用户 |

**部署包结构**（一个目录，可 zip；放在应用数据目录 `packs/<id>/`，也可从文件导入）

```
clickhouse-cluster/
  pack.toml          清单：元信息、参数表单、角色与约束、主机级资源、密钥与状态、探测、步骤、命令、产出
  remote/*.sh        节点侧脚本：初始化、渲染、各个探测、滚动重启前后的钩子
  templates/**       随包分发的静态文件（SQL、服务单元、配置模板）
  README.md          在界面里显示的说明（含「已知限制」）
```

`pack.toml` 要点（TOML，便于人手写；serde 解析，加载时整体校验并给出中文错误）：
- `[pack]` id / name / version / products（部署后要生成的连接类型）/ min_qimen / verified（在哪些系统上端到端验证过；空着的包在界面上标「未经真机验证」）。
- `[[param]]` 表单字段：key、label、type（string / int / bool / password / enum / list / text）、default、required、validate（正则或范围）、group（表单分组）、hint。`password` 类型进凭据库；留空时由引擎按 `gen`（随机密码 / 十六进制 / KRaft 集群 ID 等）生成一次并存入部署状态，之后保持不变。
- `[[role]]` 角色：id、label、min / max 数量、`odd=true` 这类约束、每个角色的额外字段（如 ch 的 shard / replica、keeper 的 id、Kafka 的机架）。一台主机可担任多个角色；MySQL / Redis 这种「一台主机多个实例」用端口列表展开。跨角色约束用 `[[constraint]]` 写成小表达式（如 `count(keeper) % 2 == 1`、`same_replica_count(ch, shard)`），内置常用谓词，不引入脚本语言。
- `[[claim]]` 主机级资源声明：keepalived、保留端口、监听端口、Docker 设置、内核参数（见上表）。
- `[[state]]` 步骤产出、需要长期保存的值（如 Redis 的主从分布表）：节点脚本按 `key=value` 输出，引擎存入部署状态，后续步骤可引用。
- `[[probe]]` 探测：节点脚本 + 超时。退出码约定：0 健康；1 不健康，标准输出是给用户看的原因；其他（含超时、输出不合约定）一律算「查不出来」。
- `[[step]]` 流水线：id、label、`on`（角色选择器）、`mode`（serial / parallel / rolling）、`action`（`run` 远程脚本 / `push` 文件目录 / `render` 节点自渲染 / `wait` 探测 / `confirm` / `local_sql` 用驱动执行 SQL）、`env`（传给节点的变量，可引用参数、节点属性、同角色节点列表、部署状态）、`precheck`（只读检查，全部节点通过才开始）、`danger=true`、`continue_on_error`。
- 滚动（`mode = "rolling"`）另有：`order`（按探测返回的当前身份排序，如 follower 先、leader 最后；RocketMQ 每组先从后主）、`before` / `after` 钩子（如 RabbitMQ 的 drain / revive）、`gate`（每处理完一台必须满足的探测，如 Kafka 未同步分区归零、ClickHouse 复制追平）、`settle`（额外等待秒数）、`force` 可跳过开始前的检查但不跳过 `gate`。
- `[[command]]` 把步骤编成用户可点的命令：install、status、restart、upgrade、down、smoke …（对应现有脚本的子命令）。命令可带自己的参数表单（镜像、目标节点、`force`、`purge`）。
- `[outputs]` 部署完成要展示的入口信息、要自动创建的连接（host / port / 用户名 / 密码参数引用）。

**引擎（Rust，`src-tauri/src/deploy/`）**
- `pack.rs` 解析与校验；`inventory.rs` 部署清单与部署状态（存 SQLite，密文进 secrets 表）；`claims.rs` 主机级资源汇总与冲突检查；`runner.rs` 步骤运行器：按 mode 调度，每节点独立日志流（Tauri Channel），失败即停、可从失败步骤重跑、可取消（kill 远程进程）、幂等重入；`transport.rs` 基于 russh 的执行 / 推送（替代 rsh / rscript / rpush_dir：脚本经 stdin 送入 `bash -s`，目录用 tar 流，非 root 账号走 sudo：免密的直接用，要密码的在连上之后先问清并验过，密码经标准输入交给 sudo，不进命令行、不落盘）；`probe.rs` 三态探测。
- `toolkit/`：引擎自带的节点侧小工具，对应现在几个包里各有一份、内容几乎相同的脚本——配置目录原地同步（已有目录不删不重建；按单个文件挂进容器的文件原地改写）、keepalived 归属检查与启停、保留端口合并、Docker 设置。收成一份，包直接引用。
- CA 与节点证书用 Rust 生成（rcgen，底层 ring），不调用 openssl 命令行；CA 私钥存部署状态。
- 离线环境：镜像包、安装包、jar 等登记为部署的「附件」，带 sha256，由引擎流式传到节点；下载或复制到一半的文件不会被当成可用。

**界面**：左侧栏新增「部署」分区。一个部署 = 选包 + 填参数 + 从连接树勾选 SSH 连接并指派角色（拓扑约束和主机级资源冲突实时校验、画出拓扑图）→ 命令按钮（安装 / 状态 / 滚动重启 / 升级 / 停止）→ 步骤面板（每步每节点状态、日志、耗时；探测结果区分「不健康」和「查不出来」）→ 完成后展示入口与一键建连接。「包管理」页：已装的包、导入 zip、查看 README、校验结果、是否经过真机验证。

**迁移顺序**
0. **先真机验证现有脚本**：在真实节点上把 `cluster/` 里的五套 bash 脚本原样跑通，把离线测不到的问题修完。这一步不依赖引擎。
1. 引擎骨架 + 节点工具 + ClickHouse 包（结构最干净；Qimen 有驱动，部署完可以从本机连一次做验证）。
2. EMQX、MQ（同一种形态：Compose + HAProxy + keepalived）。
3. Redis（主从规划挪到节点上算，结果存部署状态）。
4. MySQL（本来就是节点 agent 形态，改动最小；switchover / recover / add-node / remove-node 做成带参数的命令）。

每迁一个包，用同一份参数分别跑 bash 版和包版，逐个文件对比两边生成的配置，完全一致才算迁完；包自己的节点脚本继续用 `cluster/tests/` 这套离线回归守着。

**前置**：需要 3～4 台真实 Linux 测试机（本机 Docker 不可用），建议 4 核 8G 以上，最好同时有 CentOS / Rocky 系和 Ubuntu 系。VIP 漂移要在同一个二层网段里才能验证（本地虚拟机或物理机可以；云主机一般不行，除非用云厂商的 HAVIP），其余部分云主机即可。引擎的单元测试用本机 sshd；包的端到端测试必须在真实节点上跑。

## 6. 安全
- 密码、私钥口令只存系统凭据库；SQLite 中只存引用 ID
- 可选"打开生产连接需验证"：macOS Touch ID，Windows Hello（P2）
- known_hosts 严格校验，指纹变化明确告警
- 生产标记连接：只读模式开关、危险命令确认（`FLUSHALL`、`FLUSHDB`、`DROP`、无条件 `DELETE`）
- 日志中脱敏密码与连接串

## 6.1 稳定性
- 每个连接是独立 tokio 任务；连接、查询都有超时、可取消、有心跳保活；单个任务 panic 不影响其他连接（release 不用 `panic = "abort"`）
- SQLite 开 WAL，迁移前 `VACUUM INTO` 自动备份
- `tracing` 按天滚动日志（保留 14 天），连接串脱敏；设置里可一键导出日志
- `rust-toolchain.toml` 锁定 Rust 版本；提交 Cargo.lock、package-lock.json，Tauri 前后端版本精确对齐

## 6.2 测试
- Rust 单元测试：配置库增删改查/迁移、加解密、真实钥匙串往返（`--ignored`）
- 前端 UI：Playwright + WebKit（与 macOS WKWebView 同引擎）+ 模拟 IPC（tauri-driver 不支持 macOS）
- 集成测试（M1 起，Docker）：MySQL 5.6/5.7/8.0/8.4、MariaDB、PG 9.6–17、SQL Server 2017–2022、Redis 3–7（含 cluster/sentinel）、Mongo 4.4–7、ClickHouse、Oracle 21c/23ai、DM8、OpenSSH 5.3/7.4/9.x、Dropbear

## 7. 打包与发布
- **macOS**：`.dmg`（Universal），Apple Developer ID 签名 + 公证（否则用户需右键打开/手动放行）
- **Windows**：NSIS `.exe` 安装包，两个版本：在线版（自动下载 WebView2）和**离线版**（内置 WebView2 离线安装器，适合无外网内网）；代码签名证书（无证书会触发 SmartScreen 警告）
- Windows 包在用户自己的 Windows 电脑上打，步骤见 `docs/build-windows.md`
- `tauri-plugin-updater` 自动更新
- 平台差异统一处理：快捷键（⌘ ↔ Ctrl）在前端快捷键层映射；路径、换行、凭据库在 Rust 层封装

## 8. 里程碑

| 阶段 | 内容 | 产出 |
|---|---|---|
| M0 骨架 | Tauri 工程、连接树、凭据存储、SQLite 配置库、标签页框架；**CI 出双平台安装包** | 两个平台都能装的空壳，从第一天验证跨平台 |
| M1 SSH ✅ | 终端、四种认证、主机指纹、多级跳板、旧算法兼容、编码、背压、端口转发、共享连接池、SFTP（队列 / 续传 / 递归 / GBK 文件名 / 被动跟随目录）、自动重连、分屏、设置页、rz/sz、导入 ssh config / Xshell / MobaXterm、加密备份 | 2026-12-01 完成；多会话广播 2026-12-05 完成；会话恢复 2026-12-05 完成 |
| M2 Redis ✅ | 浏览/编辑/命令行，支持走 SSH 隧道；新建键、JSON、右键、TTL 倒计时、大 key 筛选、批量删除、补全、生产保护 | 2026-12-01 完成；集群 / 哨兵 2026-12-05 补上；INFO 面板、慢日志、Pub/Sub、解码器留后 |
| M3 DB 第一批 | **MySQL / MariaDB、ClickHouse** 先行（用户现有连接最多），然后 PostgreSQL（含人大金仓）、SQLite、SQL Server | 日常查询可用 |
| M3.5 部署编排 | **先在真实节点上验证 `cluster/` 里的五套脚本**，再做通用部署引擎 + 部署包格式；首批包：ClickHouse → EMQX / MQ（Kafka、RocketMQ、RabbitMQ）→ Redis → MySQL；用户后续自行新增产品只写包不改 Rust | 在 Qimen 里一键部署 / 滚动重启 / 升级 / 看状态 |
| M4 DB 第二批 | MongoDB、**JDBC 桥** + Oracle、达梦、自定义 JDBC、内置/JDBC 切换 | 数据库全覆盖 |
| M5 打磨 | 表设计器、导入导出、会话导入、rz/sz、签名公证、自动更新 | 1.0 |

## 9. 目录结构（预设）

```
Qimen/
├─ src-tauri/          # Rust
│  └─ src/{ssh,db,redis,tunnel,store,secret}/
│     └─ db/drivers/{mysql,postgres,sqlite,mssql,clickhouse,mongo,oracle,dm,odbc}/
├─ src/                # React 前端
│  ├─ features/{ssh,db,redis,connections}/
│  └─ components/
├─ .github/workflows/  # 双平台构建
└─ docs/
```

## 10. 待确认问题
1. 是否有 Apple 开发者账号（$99/年，用于签名公证）和 Windows 代码签名证书？没有的话前期可以先出未签名包自用。
2. 达梦、Oracle 需要支持的具体版本（影响驱动选型，例如达梦 DM8、Oracle 11g 还是 19c+）。
3. 是否需要多设备间同步连接配置（目前列为不做）。
4. 部署编排：自动生成的密码怎么交到用户手里。Kafka / RabbitMQ / EMQX 这些 Qimen 没有客户端的产品，用户要把密码填进自己的应用。建议做法：点「复制」时由后端直接写入系统剪贴板、30 秒后清空，明文不经过前端，不违反「明文只进不出」。
5. `cluster/` 是否提交进 git（目前未跟踪；各包的 `.gitignore` 已排除含密码的文件和渲染产物）。
6. 部署编排的测试机用云主机还是本地虚拟机（VIP 漂移只能在同一个二层网段里验证）。
