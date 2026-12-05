# mq-cluster：Kafka / RocketMQ / RabbitMQ 高可用集群部署

控制机通过 SSH 把 Docker Compose 部署下发到各节点。节点可以分散在多台主机上，也可以把多个角色放在同一台主机；三套 MQ 也能部署在同一批机器上（目录、端口、compose 项目互相独立）。

| 产品 | 高可用机制 | 默认可靠性 | 入口 |
|---|---|---|---|
| Kafka 4.1（KRaft） | 3 个 controller Raft 仲裁 + 分区多副本 | RF=3，min.insync=2，unclean 选举关闭 | 客户端直连全部 broker |
| RocketMQ 5.3 | NameServer 内嵌 Controller（DLedger），broker 组自动切主 | allAckInSyncStateSet=true，同步复制，切主不丢消息 | NameServer 列表 / gRPC Proxy |
| RabbitMQ 4.1 | 仲裁队列（Raft），pause_minority 防脑裂 | 默认 quorum 队列 3 副本 | HAProxy ×2 + keepalived VIP |

默认开启认证（Kafka SCRAM-SHA-512 + ACL、RocketMQ ACL 2.0、RabbitMQ 删除 guest 并建立分级账号）。TLS 是可选项。三套都提供管理界面和 Prometheus 指标。

## 快速开始

```bash
cd mq-cluster
cp conf/kafka.conf.example conf/kafka.conf     # 修改 NODES 等
./mq.sh kafka all                              # check → prepare → render → push → up → smoke
```

RocketMQ、RabbitMQ 的用法相同，把命令里的 `kafka` 换成 `rocketmq` / `rabbitmq` 即可。

前提：
- 控制机：bash（macOS 自带的 3.2 也能用）、ssh、openssl、curl
- 节点：CentOS/Rocky/Alma/RHEL/Anolis、Ubuntu、Debian
- 控制机能用 root 或免密 sudo 账号 SSH 登录各节点
- 节点之间网络互通

## 命令

```
./mq.sh <产品> [-c 配置] [-y] check | prepare | render | push | up | down | restart | status | smoke | rolling-upgrade <镜像> | all
```

- **修改配置**：编辑 conf → `render` → `push` → `restart`。滚动重启时每台都确认集群恢复后，才处理下一台。
  - Kafka：先等 URP 归零，controller 最后重启 leader。未同步分区或 KRaft leader 查不出来（broker 连不上、认证失败）时会停下并说明原因，不会当成「已追平」继续重启。
  - RocketMQ：每组先重启从节点，主节点最后重启。
  - RabbitMQ：重启前执行 `await_online_quorum_plus_one` + `drain`。
- **离线审阅配置**：`render --assume-cpu 16 --assume-mem-gb 64` 不连接节点，直接生成到 `build/`。
- **密码**：配置里留空时，首次 `render` 自动生成并保存在 `build/<产品>-<集群>/state`。**`build/` 目录要和配置一起备份**，里面还有 KRaft 集群 ID、Erlang cookie、自签 CA。
- **离线环境**：把 `docker save` 导出的镜像放进 `OFFLINE_IMAGES_DIR`；Kafka 的 JMX agent jar 放进 `OFFLINE_FILES_DIR`。
- **在节点上手工执行 Kafka 命令行工具**：容器里带着给 broker 用的 `KAFKA_OPTS`（开启监控时含 `-javaagent`）和堆大小设置，`docker exec` 会原样继承，命令行工具带着它们会去抢 broker 已经占用的指标端口而起不来。先去掉这三个变量再执行（本工具自己的查询也是这样做的）：
  `docker exec kafka bash -c 'unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS; /opt/kafka/bin/kafka-topics.sh --bootstrap-server <IP>:<端口> --command-config /etc/kafka/mq/admin.properties --list'`

## 调优要点（render 时按各节点 CPU/内存自动计算）

- **节点**：swappiness=1、关闭 THP、max_map_count=655360、nofile 655350、somaxconn/backlog 65535、TCP 缓冲 16MB、dirty 页参数、CPU performance 调频、chrony 时间同步。
- **Kafka**：
  - 堆内存为内存的 25%，范围 [1G, 8G]，其余留给 page cache；G1 收集器，MaxGCPauseMillis=20。
  - 网络/IO/副本拉取线程数按核数设置；socket 缓冲 1MB；段文件 1GB；刷盘交给操作系统。
- **RocketMQ**：
  - broker 堆为内存的 25%，范围 [2G, 16G]，直接内存 15%。
  - 发送/拉取线程按核数设置；开启快速失败（PageCache 繁忙 1s、队列等待 1s）；异步刷盘 + 同步复制。
- **RabbitMQ**：
  - 内存水位按绝对值设置（默认 60%），并按 MEM_SHARE 折算。
  - acceptor 数量等于核数；分发缓冲 128MB；Erlang 调度器关闭忙等；统计采集间隔 10s；leader 均衡分布。
- **混部**：同一台机器上跑多套服务时，设置 `MEM_SHARE`（如 50），所有内存参数按这个比例折算。

## 拓扑建议

- **Kafka**：3 个 controller + ≥3 个 broker，分开部署；小规模可以 3 台 combined。`机架` 列填可用区，副本会跨区分布。
- **RocketMQ**：3 台 namesrv；broker 按 `组名` 分组，每组 ≥2 台（同组会自动分到不同主机）；需要更高吞吐就加组。
- **RabbitMQ**：3 或 5 个 rabbit 节点 + 2 台 proxy（VIP）。proxy 也可以和 rabbit 同机，此时 `PROXY_*_PORT` 要改成不同的端口。

## 注意

- NODES 里请写**节点本机网卡上的内网 IP**（`check` 会检查）。集群会把这个地址通告给客户端，keepalived 也依赖它。
- 云上 VIP 需要用云厂商的 HAVIP；不支持 VIP 时，可以把 `VIP` 留空，改用云 SLB 指向两台 proxy。
- **一台机器只能给一套集群做 VIP**：keepalived.conf 全机只有一份，规则见下方「VIP 与 keepalived（RabbitMQ）」。
- **与其他集群共用机器**：clickhouse-cluster（`PROXY_STATS_PORT`）、emqx-cluster（`LB_STATS_PORT`）和这里 RabbitMQ 的 HAProxy 状态页端口默认都是 8405，同一台机器跑多套时要错开（RabbitMQ 改 `conf/rabbitmq.conf` 里的 `PROXY_STATS_PORT`）。Docker 的 `/etc/docker/daemon.json` 只由一套工具负责：谁先在这台机器上执行 `prepare` 谁负责（各工具在 `/etc/docker/` 下留有 `.*-managed` 标记文件；同时存在多个标记时，按文件名排在最前的那个负责）。其余工具不改这份文件，镜像加速（`REGISTRY_MIRROR`）等设置要在负责的那套工具的配置里改。
- RocketMQ TLS 默认 `RMQ_TLS_MODE=permissive`（明文和 TLS 都接受），主从复制端口不加密。
- Kafka 新增账号用 `kafka-configs.sh --alter --add-config 'SCRAM-SHA-512=[password=...]' --entity-type users`；RocketMQ 用 `mqadmin createUser/createAcl`；RabbitMQ 可以在管理界面添加，也可以修改 definitions。
- 已知限制（密码会出现在节点的进程命令行里，节点上任何本地账号用 `ps` 都能看到）：
  - Kafka 首次启动 format 时的 `--add-scram`（只在那几秒内）、RocketMQ 建账号的 `mqadmin ... -p`（每次 `up` 的几秒内）：这两个工具不支持从 stdin 读密码。
  - Kafka 的 `kafka-exporter`（部署在 `ui` 角色的节点上）：管理员密码写在它的启动参数 `--sasl.password=` 里，只要它在运行就一直看得到。请把 `ui` 角色放在只有运维能登录的机器上（它不必和 broker 同机）。
  - RabbitMQ 走管理 API（凭据经 stdin 传给 curl），没有这个问题。

## VIP 与 keepalived（RabbitMQ）

keepalived 直接装在 proxy 机器上（不在容器里），`/etc/keepalived/keepalived.conf` 全机只有一份。本工具生成的这份文件第一行是归属标记 `# managed-by: mq-cluster/rabbitmq/<CLUSTER_NAME>`，ClickHouse / EMQX / MySQL 几套部署工具用的是同一种写法，靠它互相识别。

`check` 和 `push` 会在两台 proxy 上各看一遍，规则如下：

| proxy 机器上现有的 keepalived.conf | 处理 |
|---|---|
| 没有，或者标记是本集群 | 正常写入 / 更新 |
| 标记是别的集群（包括本工具部署的另一个产品 / 另一套集群） | **拒绝**：不覆盖、不重启它。请换机器，或先让对方让出（见下） |
| 没有标记，keepalived 没在运行 | 换成本集群的配置，原文件先备份为 `keepalived.conf.bak.<时间>` |
| 没有标记，但里面已经是本集群的 VIP（本工具旧版本生成的） | 同上，备份后更新 |
| 没有标记，是安装包自带的样例文件 | 同上，备份后替换 |
| 没有标记，keepalived 正在运行，里面也没有本集群的 VIP | **拒绝**：多半是别的用途的 VIP 正在生效。确认不要了，先在那台机器上 `systemctl stop keepalived` 再重试 |

- 两台 proxy 里只要有一台被拒绝，或者 `VIP_IFACE` 指定的网卡不存在，`push` 就整体停下，所有节点上一个文件都不动。
- `up` / `restart` / `rolling-upgrade` / `down` 只动本集群名下的 keepalived。轮到某台 proxy 时发现它的 keepalived 不是本集群的，`up` / `restart` / `rolling-upgrade` 会停下并说明原因（本集群的 VIP 还没有配到这台机器上），`down` 则跳过它。
- **去掉 VIP**：把 `VIP` 改成空 → `render` → `push` → `restart`（或 `up`）。`restart` / `up` 时会把本集群名下的 keepalived 停掉并取消开机自启，配置改名为 `keepalived.conf.released.<时间>`，这台机器就可以给别的集群配 VIP 了。只有带本集群归属标记的才会自动让出；本工具旧版本生成的（没有标记）需要手工 `systemctl disable --now keepalived`。
- **把 proxy 角色从一台机器挪走**：那台机器不再是 proxy 之后，本工具不会再去动它上面的 keepalived 和 HAProxy 容器。挪之前先在那台机器上执行 `systemctl disable --now keepalived` 和 `docker rm -f rabbitmq-haproxy`，否则它会继续抢 VIP。
- 改了 `VIP` / `VIP_IFACE` 之后要重新 `render` 再 `push`；`push` 发现 `build/` 和当前配置里的 VIP 设置对不上会要求先 `render`。
- **从旧版本升级**：两台 proxy 之间的通告口令（`auth_pass`）以前直接取状态页密码的前 8 位（而这个口令在网络上和 keepalived.conf 里都是明文），现在改为单向派生（或用 `VRRP_PASS` 指定）。升级后第一次 `render` → `push` → `restart` 时，两台 proxy 是先后换上新口令的，中间有几秒两台都认为自己是主，VIP 会抖动一下，请在业务低峰做。
