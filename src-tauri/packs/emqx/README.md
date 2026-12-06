# EMQX 高可用集群（Qimen 部署包）

从 `cluster/emqx-cluster/`（bash 版）迁移而来。同一套拓扑、同一份配置：

- **EMQX**（MQTT 消息服务器，Docker Compose，网络用 host，静态集群发现）
- **HAProxy**（MQTT / WebSocket / Dashboard 入口，PROXY protocol 传递客户端真实 IP，内部端口池突破单后端 6.4 万连接的限制）
- **keepalived**（可选，两台入口节点主备漂移 VIP；一台机器只能给一套集群做 VIP）

**状态：未经真机验证。** 配置渲染和原来控制机上的渲染逐字节一致（见 `cluster/tests/pack-emqx-render.sh`，
5 种拓扑），但 Docker、EMQX、keepalived 在真实 Linux 节点上的行为还没有端到端跑过。

## 用起来是什么样

1. 选这个包，填参数。密码、节点间 Cookie、管理接口 Key 都自动生成；MQTT 业务账号按 `用户名:密码[:super]` 填（可以先不填，装好后在 Dashboard 里加）。
2. 从连接树勾选服务器、指派角色：
   - **EMQX 节点**：「类型」不填就是 core（开源版都是 core；replicant 需要 License）。**清单里第一个 core 是种子节点**，集群从它开始组建。
   - **入口节点**：可以没有（客户端直连各节点）；要 VIP 时恰好 2 台。入口和 EMQX 放同一台机器时必须配 VIP。
   - 节点地址必须是机器自己的内网 IPv4（节点名是 `emqx@IP`）。经公网连接的，在「集群内地址」里填内网 IP。
3. 点「安装」。之后可以「状态」「更新配置」「滚动重启」「冒烟测试」「滚动升级」「停止集群」。

## 原来命令的对应关系

| 原 deploy.sh | 现在 |
|---|---|
| `check` | 安装里的「校验节点和参数」+「检查每台节点」 |
| `prepare` | 「初始化节点」（各节点同时做） |
| `render` | 「采集各节点硬件」+「在本机生成配置」 |
| `push` | VIP 检查 →「同步配置到部署目录」→ 安装 keepalived →「拉取镜像」 |
| `up` | 先起种子节点并等它就绪 → 起其余节点 → 等集群组建 → 启用认证并建账号 → 启动 HAProxy → VIP |
| `status` | 「状态」 |
| `restart` | 「滚动重启」：replicant → 其余 core → 种子节点；每台重新入群后再等 15 秒才动下一台；最后 HAProxy 平滑 reload |
| `down` | 「停止集群」 |
| `smoke` | 「冒烟测试」 |
| `upgrade <镜像>` | 「滚动升级」，输入新镜像 |

## 节点不能上网时

在能上网的机器上把这个包用到的镜像（参数「镜像」一组里的那几个）用 `docker save 镜像1 镜像2 … -o images.tar` 导出到**同一个文件**，
拷到运行 Qimen 的电脑上，在参数「离线镜像包」里选它。安装时 Qimen 把它传到每台节点的 `<部署目录>/.images/` 下
（传完核对校验值；节点上已有相同的就不再传），节点上缺镜像时从它 `docker load`，**不再联网**；导入后还缺哪个镜像会报出来。
升级同理：先把新版本的镜像导出成包、在参数里换成它，再点升级。Docker 本身的离线安装不在这个包的范围内。

## 和原脚本不一样的地方

- **配置在节点上渲染**。HAProxy 的连接上限和端口池大小取决于所有 EMQX 节点的容量，所以渲染前多了一步
  「采集各节点硬件」，引擎把结果汇总后交给每台节点（环境变量 `QIMEN_COLLECT_HW`）。
- 需要「只在一台上做」的事（先启动种子、建账号、冒烟测试）是在每台 EMQX 节点上都执行同一个脚本，
  脚本自己判断「我是不是种子节点」，不是就跳过。
- 冒烟测试里的 MQTT 登录从种子节点发起（原来从第一台入口节点），测的目标不变：入口地址 + 各节点直连。
- 滚动升级：镜像在每台节点重建之前才换（和原来一样）。中途失败时，还没轮到的节点镜像和容器都没有动。

## 这一版还不支持

- **TLS 接入（8883 / 8084）**：证书要从本机传到节点，引擎还没有「附件」功能。8883 / 8084 两个端口先保留着不让别的用。
- **压测（bench）**：要长时间占着终端看输出，不适合放进步骤面板。需要时在入口节点上手工跑 `emqx/emqtt-bench`。

## 文件

- `pack.toml`：参数、角色、探测、步骤、命令
- `remote/render.sh`：本机渲染（原 `lib/render.sh` + `lib/tune.sh` 合并）
- `remote/node-prepare.sh`：装 Docker、内核调优、目录、防火墙（原样复用，参数改为从环境变量算）
- `remote/vip.sh`：keepalived 归属检查、安装、启停（**和 ClickHouse 包里的一字不差，改动时几处一起改**）
- `remote/hw.sh`、`apply.sh`、`up-seed.sh`、`setup-auth.sh`、`recreate-emqx.sh`、`reload-lb.sh`、`lb-backends.sh`、`status.sh`、`smoke.sh`、`check-*.sh`、`compose.sh`、`pull.sh`
- `probe/seed-up.sh`、`emqx-up.sh`、`cluster-formed.sh`、`identity.sh`

## 部署方式

新建部署时选。选了之后不能改（要换就新建一个部署）。

- **单节点**：一台服务器上一个 EMQX 节点，客户端直连它。
- **单机集群**：还不支持（一台服务器上只能放一个 EMQX 节点）。
- **多机集群**：自己挑服务器、指派角色。
