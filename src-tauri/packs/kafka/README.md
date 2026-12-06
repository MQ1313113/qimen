# Kafka 高可用集群（Qimen 部署包）

从 `cluster/mq-cluster/`（`./mq.sh kafka`，bash 版）迁移而来。原来 Kafka / RocketMQ / RabbitMQ 三个产品共用一个入口，
这里拆成各自独立的包。

- **Kafka 4.x，KRaft 模式**（没有 ZooKeeper），Docker Compose，网络用 host
- 认证：客户端和 broker 之间 SCRAM-SHA-512；默认拒绝没有授权的访问（ACL）
- 可选：**kafka-ui** 管理界面 + **kafka-exporter** 消费延迟指标；JMX 监控指标（Prometheus）

**状态：未经真机验证。** 配置渲染和原来控制机上的渲染逐字节一致（见 `cluster/tests/pack-kafka-render.sh`，4 种拓扑），
但 Docker、Kafka 在真实 Linux 节点上的行为还没有端到端跑过。

## 用起来是什么样

1. 选这个包，填参数。三个密码和集群 ID 都自动生成。
2. 从连接树勾选服务器、指派角色：
   - **controller**：元数据仲裁节点，奇数台，高可用要 3 台。要填 node_id。
   - **broker**：数据节点，高可用要 3 台（3 副本 + 最少 2 个同步副本，任意 1 台宕机不影响读写）。要填 node_id，可以填机架
     （同机架 / 可用区写一样的值，副本会分散到不同机架）。
   - **管理界面**：不用填 node_id。
   - 小规模可以 controller 和 broker 放同一台（3 台即可）。node_id 在整个集群里不能重复。
3. 点「安装」。之后可以「状态」「更新配置」「滚动重启」「冒烟测试」「滚动升级」「停止集群」。

## 原来命令的对应关系

| 原 `./mq.sh kafka …` | 现在 |
|---|---|
| `check` | 安装里的「校验节点和参数」+「检查每台节点」 |
| `prepare` | 「初始化节点」 |
| `render` | 「下载监控组件」+「在本机生成配置」 |
| `push` | 「同步配置到部署目录」+「拉取镜像」 |
| `up` | 先起 controller 并等它就绪 → 起 broker → 等 KRaft 仲裁 → 等 broker 注册 → 给业务账号授权 → 启动管理界面 |
| `status` | 「状态」 |
| `restart` | 「滚动重启」：纯 controller 先（leader 最后），再 broker；开始前要求没有未同步分区，每台之后等重新注册、副本追平、仲裁正常 |
| `down` | 「停止集群」 |
| `smoke [--keep]` | 「冒烟测试」（可勾选保留测试 topic） |
| `rolling-upgrade <镜像>` | 「滚动升级」，输入新镜像 |

## 节点不能上网时

在能上网的机器上把这个包用到的镜像（参数「镜像」一组里的那几个）用 `docker save 镜像1 镜像2 … -o images.tar` 导出到**同一个文件**，
拷到运行 Qimen 的电脑上，在参数「离线镜像包」里选它。安装时 Qimen 把它传到每台节点的 `<部署目录>/.images/` 下
（传完核对校验值；节点上已有相同的就不再传），节点上缺镜像时从它 `docker load`，**不再联网**；导入后还缺哪个镜像会报出来。
升级同理：先把新版本的镜像导出成包、在参数里换成它，再点升级。Docker 本身的离线安装不在这个包的范围内。

## 和原脚本不一样的地方

- **配置在节点上渲染**，按本机 CPU / 内存算调优参数。
- **JMX agent 由每台节点自己下载**（原来在控制机下载一次再分发）。节点访问不了 Maven 中央仓库时：手工把
  `jmx_prometheus_javaagent-<版本>.jar` 放到 `<部署目录>/.cache/` 下，或在参数里关掉「监控指标」。
- 集群 ID 由 Qimen 生成并保存在部署的参数里（原来存在控制机的 `build/…/state`）。
- 「未同步分区查不出来」和「查到了有未同步分区」分开说，查不出来一律不放行（原脚本修过的缺陷，这里从结构上保证）。
- 停止集群时，同时是 controller 的 broker 留到最后和 controller 一起停（原来也是这个顺序）。

## 这一版还不支持

- **TLS**：节点证书要在本机签发再传到节点，引擎还没有「附件」和签发证书的功能。

## 文件

- `pack.toml`：参数、角色、探测、步骤、命令
- `remote/render.sh`：本机渲染（原 `products/kafka.sh` 的渲染部分 + 公共头）
- `remote/node-prepare.sh`：装 Docker、内核调优、时间同步、目录、防火墙（原样复用，参数改为从环境变量算）
- `remote/fetch-jmx.sh`、`apply.sh`、`grant-acl.sh`、`recreate-kafka.sh`、`stop-broker.sh`、`status.sh`、`smoke.sh`、`check-*.sh`、`compose.sh`、`pull.sh`
- `probe/kafka-healthy.sh`、`quorum.sh`、`registered.sh`、`rolling-ready.sh`、`recovered.sh`、`identity.sh`

## 部署方式

新建部署时选。选了之后不能改（要换就新建一个部署）。

- **单节点**：一台服务器上 controller 和 broker 合在一个进程里，带管理界面；副本数自动降为 1。
- **单机集群**：一台服务器上起 3 个节点，每个都是 controller + broker，第 3 个带管理界面。每个节点在内部 Docker 网络里有自己的地址（默认网段 172.30.73）。Kafka 的客户端要直连每个 broker，所以**每个 broker 各有一个对外端口**（默认 19092 / 19093 / 19094，可在参数里改），broker 对外通告的是「服务器地址:自己的对外端口」；应用的连接地址填「服务器地址:19092」（填任意一个都行，建议三个都写上）。服务器换了地址后要「更新配置」再「滚动重启」。内存按 3 个 broker 平分；监控用的 jar 每个节点各下载一份。
- **多机集群**：自己挑服务器、指派角色。
