# RabbitMQ 高可用集群（Qimen 部署包）

从 `cluster/mq-cluster/`（`./mq.sh rabbitmq`，bash 版）迁移而来。原来 Kafka / RocketMQ / RabbitMQ 三个产品共用一个入口，
这里拆成各自独立的包。

- **RabbitMQ 4.x**：静态节点列表自动组成集群，默认用**仲裁队列**（多副本，多数存活即可读写）；Docker Compose，网络用 host
- **HAProxy** 统一入口（AMQP + 管理界面），只把连接分给没有内存 / 磁盘告警的节点
- **keepalived**（可选）：两台入口节点主备漂移 VIP；一台机器只能给一套集群做 VIP

**状态：未经真机验证。** 配置渲染和原来控制机上的渲染一致（见 `cluster/tests/pack-rabbitmq-render.sh`，5 种拓扑；
账号定义文件里的密码哈希除外，见下），但 Docker、RabbitMQ、keepalived 在真实 Linux 节点上的行为还没有端到端跑过。

## 用起来是什么样

1. 选这个包，填参数。密码、节点间 Cookie、VRRP 口令都自动生成。
2. 从连接树勾选服务器、指派角色：
   - **rabbit 节点**：奇数台，高可用要 3 台或 5 台（3 台容忍 1 台宕机，5 台容忍 2 台）。
   - **入口节点**：可以没有（客户端自己配全部节点地址）；要 VIP 时恰好 2 台。入口和 rabbit 放同一台机器时，入口的两个端口要改成不同的。
   - rabbit 节点的地址要么全是 IP、要么全是主机名（写主机名时各节点要能互相解析）。
3. 点「安装」。之后可以「状态」「更新配置」「滚动重启」「冒烟测试」「滚动升级」「停止集群」。

## 原来命令的对应关系

| 原 `./mq.sh rabbitmq …` | 现在 |
|---|---|
| `check` | 安装里的「校验节点和参数」+「检查每台节点」 |
| `prepare` | 「初始化节点」 |
| `render` | 「在本机生成配置」 |
| `push` | VIP 检查 →「同步配置到部署目录、写入节点间 Cookie」→ 安装 keepalived →「拉取镜像」 |
| `up` | 启动各节点 → 等成员到齐 → 启用特性开关、删 guest、确认账号 → 启动 HAProxy → VIP |
| `status` | 「状态」 |
| `restart` | 「滚动重启」：每台先查多数派、进维护模式、重建、退出维护模式，等成员到齐再等 10 秒才动下一台；然后均衡队列 leader、逐台重建 HAProxy |
| `down` | 「停止集群」 |
| `smoke [--keep]` | 「冒烟测试」（可勾选保留测试队列） |
| `rolling-upgrade <镜像>` | 「滚动升级」，输入新镜像 |

## 节点不能上网时

在能上网的机器上把这个包用到的镜像（参数「镜像」一组里的那几个）用 `docker save 镜像1 镜像2 … -o images.tar` 导出到**同一个文件**，
拷到运行 Qimen 的电脑上，在参数「离线镜像包」里选它。安装时 Qimen 把它传到每台节点的 `<部署目录>/.images/` 下
（传完核对校验值；节点上已有相同的就不再传），节点上缺镜像时从它 `docker load`，**不再联网**；导入后还缺哪个镜像会报出来。
升级同理：先把新版本的镜像导出成包、在参数里换成它，再点升级。Docker 本身的离线安装不在这个包的范围内。

## 和原脚本不一样的地方

- **配置在节点上渲染**，按本机 CPU / 内存算调优参数（渲染函数是从原脚本里原样摘出来的）。
- **账号定义文件里的密码哈希**：RabbitMQ 要的格式是「4 字节盐 + sha256(盐 + 密码)」。原来在控制机上用随机盐生成一次、
  各节点共用同一份文件；现在每台节点各自渲染，盐改成从「节点间 Cookie + 密码」单向派生——每台算出来的文件完全一样，
  重复渲染也不会变。不依赖 openssl。
- **VRRP 通告口令**由 Qimen 生成并保存（原来留空时从状态页密码派生）。
- 「查不出来」和「成员没到齐」分开说，查不出来一律不放行。

## 这一版还不支持

- **TLS（AMQPS）**：节点证书要在本机签发再传到节点，引擎还没有「附件」和签发证书的功能。

## 文件

- `pack.toml`：参数、角色、探测、步骤、命令
- `remote/render.sh`：本机渲染
- `remote/node-prepare.sh`：装 Docker、内核调优、时间同步、目录、防火墙（原样复用，参数改为从环境变量算）
- `remote/vip.sh`：keepalived 归属检查、安装、启停（**和 ClickHouse / EMQX 包里的一字不差，改动时几处一起改**）
- `remote/apply.sh`、`post-up.sh`、`recreate-rabbit.sh`、`recreate-proxy.sh`、`enable-flags.sh`、`rebalance.sh`、`status.sh`、`smoke.sh`、`check-*.sh`、`compose.sh`、`pull.sh`
- `probe/rabbit-healthy.sh`、`cluster-full.sh`
