# Qimen 设计方案 v0.5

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
- 多标签 + 分屏 ✅；会话恢复（重启后恢复打开的标签）— M5
- 配置加密导出/导入备份 ✅

### 5.2 SSH 客户端（Xshell / MobaXterm 风格）
| 优先级 | 功能 |
|---|---|
| P0 | 左侧会话管理器树 + 顶部**快速连接栏**（输入 `user@host:port` 回车即连） |
| P0 | 密码/私钥（OpenSSH、PEM、PuTTY .ppk，可浏览选择文件）/ssh-agent（macOS SSH_AUTH_SOCK；Windows OpenSSH agent + Pageant）/ **keyboard-interactive（OTP、JumpServer 堡垒机）**、known_hosts 校验、xterm 终端、多标签、断线重连、主题/字体/编码 |
| P0 | 跳板机（多跳）、本地端口转发 |
| P0 | **终端左侧 SFTP 侧栏，跟随终端当前目录**（MobaXterm 式），拖拽上传下载、传输队列 |
| P1 ✅ | **rz/sz（ZMODEM）** |
| P1 | 多会话命令广播（Xshell 撰写栏 / MobaXterm MultiExec）、命令片段 |
| P1 ✅ | 会话导入：`~/.ssh/config`、Xshell `.xsh`、MobaXterm `.mxtsessions` |
| P2 | 远程/动态转发（SOCKS）、服务器资源监控小面板、X11 转发、Telnet、串口 |

### 5.3 数据库客户端（Navicat / TablePlus 风格）
| 优先级 | 功能 |
|---|---|
| P0 | 连接树展开 库 → 模式 → 表/视图/函数/存储过程 |
| P0 | 选中节点后主区显示**对象列表页**（Navicat 式：表名、行数、大小、引擎、注释） |
| P0 | 双击表打开数据网格：筛选栏、排序、分页、虚拟滚动；复制为 CSV/JSON/INSERT |
| P0 | SQL 编辑器：高亮、基于元数据的补全、执行选中/当前语句、多结果集、执行计划 |
| P1 | 网格行内编辑，**提交前显示待执行 SQL**（TablePlus 式 ⌘S/Ctrl+S 提交） |
| P1 | 表设计器（字段/索引/外键 GUI 编辑，生成 ALTER 预览） |
| P1 | 导出 CSV/Excel/SQL、导入 CSV；查询历史、收藏 |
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
| P0 | 单机 / Sentinel / Cluster / TLS / ACL 用户名；db 切换 |
| P0 | 左侧 key 按 `:` 分组成树，SCAN 分页加载（绝不 KEYS *）、模式过滤 |
| P0 | 右侧按类型的值编辑器：String（JSON 格式化/十六进制）、Hash、List、Set、ZSet、Stream；TTL 设置 |
| P0 | 底部命令行（补全 + 历史） |
| P1 | 批量删除（按模式，带预览）、内存占用分析 |
| P1 | 值解码器：JSON / MsgPack / Java 序列化 / gzip / Protobuf（需 schema） |
| P2 | INFO 监控面板、慢日志、Pub/Sub 订阅、MONITOR |

### 5.5 部署编排（M3.5）

**来源**：用户已有五套集群部署脚本（`服务器底座脚本构建/`：ClickHouse、EMQX、MQ×3、Redis Cluster、MySQL InnoDB Cluster），共约 8800 行 bash。控制机侧约 7700 行（解析 cluster.conf、SSH 下发、渲染、按序启动、等待健康、滚动重启、冒烟），节点侧约 1100 行（node-prepare.sh、agent.sh、模板，在 Linux 节点上跑）。脚本自身说明：**尚未在真实 Linux 集群端到端验证**。

**目标**：后续产品不止这五套。所以不做五个写死的功能，而是做「**部署包（pack）+ 通用引擎**」：新增一个产品 = 写一个包（清单 + 节点侧脚本 + 模板），**不改 Rust、不发新版本**。

**原则**
- 控制机侧逻辑由 Rust 引擎承担（Windows 也能用；复用 russh、跳板、凭据库、隧道池）。节点侧脚本保持 bash，原样复用；**渲染配置在节点上做**（节点探测自己的硬件，用自己的 bash 渲染模板），控制机不需要 bash。
- 节点 = 连接树里已有的 SSH 连接（凭据、跳板、known_hosts 全部复用）；部署成功后自动生成对应的 Redis / MySQL / ClickHouse 连接。
- 密码进凭据库，只在推送那一刻解密渲染；不在控制机落盘明文（替代脚本里的 credentials.conf）。
- 危险步骤（down / destroy / upgrade / purge）走 `NeedsConfirm` 确认框，替代脚本里的 `read -r`。
- 健康等待优先用 Qimen 自己的驱动探（ClickHouse HTTP、MySQL、Redis），其次 TCP / HTTP / 远程命令退出码。

**部署包结构**（一个目录，可 zip；放在应用数据目录 `packs/<id>/`，也可从文件导入）

```
clickhouse-cluster/
  pack.toml          清单：元信息、参数表单、节点角色与约束、步骤流水线、健康探测、产出
  remote/*.sh        节点侧脚本（原样保留）
  templates/**       配置模板（在节点上用 envsubst / bash 渲染）
  README.md          在界面里显示的说明
```

`pack.toml` 要点（TOML，便于人手写；serde 解析，加载时整体校验并给出中文错误）：
- `[pack]` id / name / version / products（部署后要生成的连接类型）/ min_qimen。
- `[[param]]` 表单字段：key、label、type（string / int / bool / password / enum / list / text）、default、required、validate（正则或范围）、group（表单分组）、hint。`password` 类型自动进凭据库。
- `[[role]]` 角色：id、label、min / max 数量、`odd=true` 这类约束、每个角色额外字段（如 ch 的 shard / replica、keeper 的 id）。跨角色约束用 `[[constraint]]` 写成小表达式（如 `count(keeper) % 2 == 1`、`same_replica_count(ch, shard)`），内置常用谓词，不引入脚本语言。
- `[[step]]` 流水线：id、label、`on`（角色选择器）、`mode`（serial / parallel / rolling）、`action`（`run` 远程脚本 / `push` 文件目录 / `render` 节点上渲染 / `wait` 探测 / `confirm` / `local_sql` 用驱动执行 SQL）、`env`（传给节点的变量，可引用参数、节点属性、同角色节点列表）、`wait`（成功条件与超时）、`danger=true`、`continue_on_error`。
- `[[command]]` 把步骤编成用户可点的命令：install、status、restart、upgrade、down、smoke …（对应现有脚本的子命令）。
- `[outputs]` 部署完成要展示的入口信息、要自动创建的连接（host / port / 用户名 / 密码参数引用）。

**引擎（Rust，`src-tauri/src/deploy/`）**
- `pack.rs` 解析与校验；`inventory.rs` 部署清单（存 SQLite，含参数值；密码存 secrets 表）；`runner.rs` 步骤运行器：按 mode 调度，每节点独立日志流（Tauri Channel），失败即停、可从失败步骤重跑、可取消（kill 远程进程）、幂等重入；`transport.rs` 基于 russh 的执行 / 推送（替代 rsh / rscript / rpush_dir，脚本经 stdin 送入 `bash -s`，目录用 tar 流）；`probe.rs` 健康探测。
- 滚动模式：逐节点执行，每台执行完等 `wait` 条件满足再下一台；角色内可指定顺序（如 keeper 先 follower 后 leader，由脚本在节点上判断角色后返回标记）。

**界面**：左侧栏新增「部署」分区。一个部署 = 选包 + 填参数 + 从连接树勾选 SSH 连接并指派角色（拓扑约束实时校验、画出拓扑图）→ 命令按钮（安装 / 状态 / 滚动重启 / 升级 / 停止）→ 步骤面板（每步每节点状态、日志、耗时）→ 完成后展示入口与一键建连接。「包管理」页：已装的包、导入 zip、查看 README、校验结果。

**迁移现有五套脚本**：把每套的控制机侧 deploy.sh 翻译成 `pack.toml` 的步骤（命令结构一一对应），节点侧脚本和模板原样搬入 `remote/`、`templates/`，模板里的 `$VAR` 改由节点上渲染。顺序：ClickHouse（结构最干净、Qimen 有驱动可探测）→ EMQX、MQ（同形态）→ Redis → MySQL（mysqlsh 在节点上跑，switchover / recover 做成独立命令）。

**前置**：需要真实 Linux 测试节点（本机 Docker 不可用）。建议云上 3 台最小规格 + 1 台做代理，或本机 multipass 起 3 台 Ubuntu 虚拟机。引擎的单元测试用本机 sshd 即可；包的端到端测试必须在真实节点上跑。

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
| M1 SSH ✅ | 终端、四种认证、主机指纹、多级跳板、旧算法兼容、编码、背压、端口转发、共享连接池、SFTP（队列 / 续传 / 递归 / GBK 文件名 / 被动跟随目录）、自动重连、分屏、设置页、rz/sz、导入 ssh config / Xshell / MobaXterm、加密备份 | 2026-12-01 完成；多会话广播、会话恢复留在 M5 |
| M2 Redis ✅ | 浏览/编辑/命令行，支持走 SSH 隧道；新建键、JSON、右键、TTL 倒计时、大 key 筛选、批量删除、补全、生产保护 | 2026-12-01 完成；集群 / 哨兵 / INFO 面板留后 |
| M3 DB 第一批 | **MySQL / MariaDB、ClickHouse** 先行（用户现有连接最多），然后 PostgreSQL（含人大金仓）、SQLite、SQL Server | 日常查询可用 |
| M3.5 部署编排 | 通用部署引擎 + 部署包格式；首批包：ClickHouse → EMQX / MQ（Kafka、RocketMQ、RabbitMQ）→ Redis → MySQL；用户后续自行新增产品只写包不改 Rust | 在 Qimen 里一键部署 / 滚动重启 / 升级 / 看状态 |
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
