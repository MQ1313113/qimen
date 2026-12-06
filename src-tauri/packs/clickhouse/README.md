# ClickHouse 高可用集群（Qimen 部署包）

从 `cluster/clickhouse-cluster/`（bash 版）迁移而来。同一套拓扑、同一份配置：

- **ClickHouse Server**（Docker Compose，网络用 host）
- **ClickHouse Keeper**（3 节点多数派，可与数据节点同机）
- **HAProxy**（HTTP + Native TCP 两个入口，状态页 + Prometheus 指标）
- **keepalived**（可选，两台 proxy 主备漂移 VIP；一台机器只能给一套集群做 VIP）

**状态：未经真机验证。** 配置渲染和原来控制机上的渲染逐字节一致（见 `cluster/tests/pack-ch-render.sh`），
但 Docker、keepalived、各产品本身在真实 Linux 节点上的行为还没有端到端跑过。

## 用起来是什么样

1. 选这个包，填参数（密码全部自动生成，可以在界面里查看 / 复制）。
2. 从连接树勾选服务器、指派角色：
   - **数据节点**：填分片号、副本号（分片从 1 连续，每个分片副本数一致）
   - **协调节点**：填 Keeper 编号（数量必须是奇数，编号不能重复）
   - **入口节点**：不用填；要 VIP 时恰好 2 台，并填 VIP 地址和网卡
3. 点「安装」：引擎按顺序校验 → 检查每台 → 初始化 → 在本机生成配置 → 分发 → 拉镜像 →
   启动 Keeper（等多数派）→ 启动 ClickHouse（等健康、确认与 Keeper 连通）→ 启动 HAProxy（启用 VIP）。
4. 之后可以「状态」「滚动重启」「停止集群」「冒烟测试」「滚动升级」。

## 原来命令的对应关系

| 原 deploy.sh | 现在 |
|---|---|
| `check` | 安装里的「校验节点和参数」+「检查每台节点」 |
| `prepare` | 安装里的「初始化节点」 |
| `render` | 「在本机生成配置」（探测硬件也在节点上做） |
| `push` | 「同步配置到部署目录」+「拉取镜像」+ VIP 检查 / 安装 |
| `up` | 「启动 Keeper」→「等待多数派」→「启动 ClickHouse」→「等待就绪」→ Keeper 连通检查 → HAProxy → VIP |
| `status` | 「状态」命令 |
| `restart` | 「滚动重启」：Keeper 先 follower 后 leader（按 Keeper 自己的回答排序），ClickHouse 每台恢复后才动下一台，最后 HAProxy |
| `down` | 「停止集群」：先让出 VIP、停 HAProxy，再停 ClickHouse、Keeper，最后移除容器（数据保留） |
| `smoke` | 「冒烟测试」（可勾选保留测试库） |
| `rolling-upgrade ch/keeper <镜像>` | 两个命令「滚动升级 ClickHouse / Keeper」，输入新镜像 |

## 节点不能上网时

在能上网的机器上把这个包用到的镜像（参数「镜像」一组里的那几个）用 `docker save 镜像1 镜像2 … -o images.tar` 导出到**同一个文件**，
拷到运行 Qimen 的电脑上，在参数「离线镜像包」里选它。安装时 Qimen 把它传到每台节点的 `<部署目录>/.images/` 下
（传完核对校验值；节点上已有相同的就不再传），节点上缺镜像时从它 `docker load`，**不再联网**；导入后还缺哪个镜像会报出来。
升级同理：先把新版本的镜像导出成包、在参数里换成它，再点升级。Docker 本身的离线安装不在这个包的范围内。

## 和原脚本不一样的地方

- **配置在节点上渲染**：不再有控制机上的 `build/` 目录。每个节点自己探测 CPU / 内存、生成自己那份配置到
  `$BASE_DIR/.incoming`，再由 `apply-config.sh` 原地同步（同一个逻辑，脚本原样复用）。
- **并发与串行由引擎调度**：原来脚本里「某台失败却报成功」「查询失败当成健康」这类问题从结构上不会再出现。
  探测分三态：健康 / 不健康（带原因）/ 查不出来；查不出来一律不放行。
  需要的话要先做「附件」上传（设计文档 §5.5）。
- Keeper 的滚动顺序由它自己当前的身份决定（问 follower / leader），问不出来的排在最后——不假设谁是谁。
- 参数里的密码由 Qimen 生成并加密保存（部署状态），不再有明文的 `cluster.conf`。

## TLS 加密接入（你自己提供证书）

原脚本没有这个功能，是新加的。在参数的「TLS 加密接入」里选**证书**和**私钥**两个文件（PEM 格式），然后「安装」；
已经装好的集群是「更新配置」再「滚动重启」。

- 选了证书 = 多出两个加密端口：**HTTPS 8443**（JDBC / HTTP 客户端）和 **Native 安全端口 9440**（clickhouse-client `--secure`、native 驱动）。
  原来不加密的 8123 / 9000 照常能用。
- 加密在 ClickHouse 上做，入口（HAProxy）原样转发；证书只放在 ClickHouse 节点上，入口和 Keeper 节点不拿私钥。
- **副本之间的数据同步、ClickHouse 和 Keeper 之间不加密**（没有动）。
- 所有 ClickHouse 节点用同一张证书，证书要对得上客户端填的地址（入口的域名 / VIP）。
- 公共机构签的证书要用**带中间证书**的那份（常叫 `fullchain.pem`）；私钥**不能带口令**。
- 生成配置 / 换证书之前，每台要用证书的服务器都会先检查它（格式、口令、有没有过期、和私钥配不配），不通过就什么都不改。
- 入口和 ClickHouse 放在同一台服务器上时，入口的两个加密端口要和 ClickHouse 的不同（校验会拦）。
- 「要求客户端证书」（双向认证）一般不用开；开的话要再选一张 CA 证书。
- **换证书**：重新选文件 →「更新配置」→「滚动重启」。**关掉**：清空两个文件 →「更新配置」→「滚动重启」；
  同步配置时节点上的证书、私钥和 `openssl.xml` 会被自动清掉（本来就会删「这次不再生成的旧文件」）。
- 冒烟测试只测不加密的端口。

这是新写的配置，没有旧脚本可以比对：离线测试检查了生成的 XML / YAML 合法、内容符合预期，
但 **ClickHouse 认不认这份 `openssl.xml`、加密端口通不通，没有在真实的 ClickHouse 上验证过**。

## 文件

- `pack.toml`：参数、角色、探测、步骤、命令
- `remote/render.sh`：本机渲染（原 `lib/render.sh` + `lib/tune.sh` 合并，参数从环境变量取）
- `remote/node-prepare.sh`：装 Docker、内核调优、目录、防火墙（原样复用，参数默认值改为从环境变量取）
- `remote/apply-config.sh`：暂存目录原地同步进部署目录（原样复用；按目录挂载的容器配置不能删了重建）
- `remote/vip.sh`：keepalived 归属检查、安装、启停（原样复用；三个包里内容相同）
- `remote/compose.sh` / `pull.sh` / `set-image.sh` / `status.sh` / `smoke.sh` / `check-*.sh` / `stop-proxy.sh`
- `probe/keeper-quorum.sh` / `keeper-mode.sh` / `ch-container.sh` / `ch-ready.sh`

## 部署方式

新建部署时选。选了之后不能改（要换就新建一个部署）。

- **单节点**：一台服务器上一个 ClickHouse + 一个 Keeper（1 分片 1 副本），没有副本。
- **单机集群**：一台服务器上起 4 个节点——2 个 ClickHouse 副本（各带一个 Keeper）、第 3 个 Keeper、1 个入口（HAProxy）。每个节点在一个内部 Docker 网络里有自己的地址（默认网段 172.30.71，可在参数「内部网段」里改），所以各节点的端口不用错开；**对外只开入口的端口**（HTTP / TCP / 状态页），应用连「服务器地址 + 入口端口」。每个节点的文件在 `<部署目录>/n1`～`n4`、`<数据目录>/n1`～`n4` 下，容器名带 `-1`～`-4` 的后缀。内存和 CPU 按 ClickHouse 的个数平分。一个实例挂了不影响服务，但防不了整台机器出问题。
- **多机集群**：自己挑服务器、指派角色。
