# ClickHouse 高可用集群一键部署

Docker Compose + ClickHouse Keeper + HAProxy（可选 keepalived VIP），节点可分布在任意多台机器上，N 分片 × M 副本可配置，按每台机器的 CPU/内存自动调优。

支持系统：CentOS 7+/Rocky/AlmaLinux/RHEL、Ubuntu 18.04+、Debian 10+。控制机（执行脚本的机器）可以是 macOS 或 Linux。

## 架构

```
              客户端 (JDBC / HTTP / native)
                         │
                   VIP (keepalived)
              ┌──────────┴──────────┐
          HAProxy-1             HAProxy-2      leastconn 负载均衡，/ping 健康检查，故障节点 6 秒内摘除
              └──────────┬──────────┘
      ┌──────────────────┼──────────────────┐
  分片1: r1  r2       分片2: r1  r2       ...   ReplicatedMergeTree 副本互备 + Distributed 汇总查询
      └──────────────────┼──────────────────┘
               Keeper ×3 (Raft，容忍 1 台故障)
```

- 所有容器使用 host 网络，跨机直连，无 NAT 开销。
- 任意一个 ClickHouse 副本、一台 Keeper、一台 HAProxy 宕机，读写都不中断。

## 快速开始

```bash
cp cluster.conf.example cluster.conf
vi cluster.conf                 # 填节点 IP、角色、密码
ssh-copy-id root@<每个节点>      # 控制机到各节点免密 SSH（非 root 需免密 sudo）
./deploy.sh all                 # check → prepare → render → push → up → smoke
./deploy.sh status
```

分步执行：

| 命令 | 说明 |
|---|---|
| `./deploy.sh check` | 校验清单；检查 SSH、系统、CPU/内存/磁盘、端口占用、时钟偏差；配了 VIP 时还检查两台 proxy 的 keepalived 有没有被别人占用、`VIP_IFACE` 网卡在不在 |
| `./deploy.sh prepare` | 安装 Docker、内核调优、关闭 THP、时间同步、建目录、防火墙放行 |
| `./deploy.sh render` | SSH 探测硬件并生成 `build/<host>/`；`--assume-cpu 16 --assume-mem-gb 64` 可离线生成审阅 |
| `./deploy.sh push` | 分发配置到 `BASE_DIR`，拉取（或离线加载）镜像。集群运行中也可以执行，见下方「push 与热加载」。配了 VIP 时先把两台 proxy 都检查一遍，有一台不能配就整体停下，一个文件都不分发 |
| `./deploy.sh up` | 按 keeper → clickhouse → proxy 顺序启动，逐级等待就绪 |
| `./deploy.sh restart` | **滚动重启**：逐台重启并等待复制追平，业务不中断。开始前先检查所有 Keeper 和 ClickHouse 节点，有不健康的就不开始（`--force` 可跳过） |
| `./deploy.sh rolling-upgrade ch clickhouse/clickhouse-server:26.3` | 滚动升级版本 |
| `./deploy.sh smoke [--keep]` | 建复制表/分布式表，写 10 万行，校验每个副本数据一致 |
| `./deploy.sh down` | 停止集群（数据保留） |

**修改配置的标准流程**：编辑 `cluster.conf` → `render` → `push` → `restart`。

**push 与热加载**：`push` 把新配置原地同步进 `BASE_DIR`（先传到 `BASE_DIR/.incoming`，再逐个文件替换，不删除也不重建目录）。`clickhouse/config.d` 和 `clickhouse/users.d` 是按目录挂进容器的，所以运行中的 ClickHouse 会在几秒内热加载其中支持热加载的部分（账号与密码、集群拓扑等）；其余配置，以及 Keeper、HAProxy 的配置，要等 `restart` 重建容器后才生效。改密钥类配置（`INTERSERVER_PASSWORD`、`CLUSTER_SECRET`）时各节点生效有先后，期间节点间请求会短暂失败，建议在业务低峰操作。

- **改 `DEFAULT_PASSWORD`**：照标准流程走即可。容器内 `clickhouse-client` 用的 `clickhouse/client.xml` 是按单个文件挂进容器的，`push` 对它是原地改写内容（不换文件），所以新密码和服务端热加载的账号同时生效，`status`、`smoke` 和 `restart` 开始前的检查不会因为密码对不上而失败。
- **改端口（`CH_*_PORT` 等）**：做不到业务无感知，请安排停机窗口。`push` 之后、`restart` 之前，容器内客户端 / 健康检查用的端口和服务端实际监听的端口可能对不上，`restart` 开始前的检查会报「容器健康，但查询执行不了」或「容器状态 unhealthy」，确认后加 `--force` 重启。
- `restart` 开始前的检查不通过时，会在括号里写明每台节点的原因（容器状态、查询执行不了、复制表只读 / 延迟 / 队列）。

## 节点清单规则

```
# 主机  SSH端口  角色  分片  副本  keeper_id
10.0.0.11 22 ch,keeper 1 1 1
```

- 角色可组合：`ch`、`keeper`、`proxy`；一台主机只写一行。
- Keeper 必须为奇数（推荐 3，大集群可 5）；建议与 ClickHouse 分别放在不同磁盘。
- 分片号从 1 连续编号，各分片副本数一致；同一分片的副本放在不同物理机/机架上。
- 主机写 IP 最稳妥；写主机名则必须在所有节点上互相可解析（`/etc/hosts` 或 DNS）。
- 启用 `VIP` 时 proxy 节点必须写 IP（keepalived 单播通告需要），且 VIP 与两台 proxy 在同一二层网段；公有云 VPC 通常不支持 VRRP，改用云厂商的内网负载均衡（SLB/CLB）指向两台 proxy。
- 一台机器只能给一套集群做 VIP（keepalived.conf 只有一份），详见下方「VIP 与 keepalived」。
- proxy 机器上还跑着别的集群的 HAProxy 时，`PROXY_STATS_PORT`（默认 8405）要改成不同的端口。
- proxy 与 ch 同机时，`PROXY_*_PORT` 需改成与 `CH_*_PORT` 不同。
- 最小高可用规模：3 台机器 = 1 分片 3 副本 + 3 keeper（每行 `ch,keeper,proxy` 需改 proxy 端口）。

## VIP 与 keepalived

keepalived 直接装在 proxy 机器上（不在容器里），`/etc/keepalived/keepalived.conf` 全机只有一份。本工具生成的这份文件第一行是归属标记 `# managed-by: clickhouse-cluster/<CLUSTER_NAME>`，EMQX / MQ / MySQL 几套部署工具用的是同一种写法，靠它互相识别。

`check` 和 `push` 会在两台 proxy 上各看一遍，规则如下：

| proxy 机器上现有的 keepalived.conf | 处理 |
|---|---|
| 没有，或者标记是本集群 | 正常写入 / 更新 |
| 标记是别的集群 | **拒绝**：不覆盖、不重启它。请换机器，或先让对方让出（见下） |
| 没有标记，keepalived 没在运行 | 换成本集群的配置，原文件先备份为 `keepalived.conf.bak.<时间>` |
| 没有标记，但里面已经是本集群的 VIP（本工具旧版本生成的） | 同上，备份后更新 |
| 没有标记，是安装包自带的样例文件 | 同上，备份后替换 |
| 没有标记，keepalived 正在运行，里面也没有本集群的 VIP | **拒绝**：多半是别的用途的 VIP 正在生效。确认不要了，先在那台机器上 `systemctl stop keepalived` 再重试 |

- 两台 proxy 里只要有一台被拒绝，或者 `VIP_IFACE` 指定的网卡不存在，`push` 就整体停下，所有节点上一个文件都不动。
- `up` / `restart` / `down` 只动本集群名下的 keepalived。轮到某台 proxy 时发现它的 keepalived 不是本集群的，`up` / `restart` 会停下并说明原因（本集群的 VIP 还没有配到这台机器上），`down` 则跳过它。
- **去掉 VIP**：把 `VIP` 改成空 → `render` → `push` → `restart`（或 `up`）。`restart` / `up` 时会把本集群名下的 keepalived 停掉并取消开机自启，配置改名为 `keepalived.conf.released.<时间>`，这台机器就可以给别的集群配 VIP 了。只有带本集群归属标记的才会自动让出；本工具旧版本生成的（没有标记）需要手工 `systemctl disable --now keepalived`。
- **把 proxy 角色从一台机器挪走**：那台机器不再是 proxy 之后，本工具不会再去动它上面的 keepalived 和 HAProxy 容器。挪之前先在那台机器上执行 `systemctl disable --now keepalived` 和 `docker rm -f ch-haproxy`，否则它会继续抢 VIP。
- 改了 `VIP` / `VIP_IFACE` 之后要重新 `render` 再 `push`；`push` 发现 `build/` 和当前配置里的 VIP 设置对不上会要求先 `render`。
- **从旧版本升级**：两台 proxy 之间的通告口令（`auth_pass`）以前直接取 `CLUSTER_SECRET` 的前 8 位（而这个口令在网络上和 keepalived.conf 里都是明文），现在改为单向派生（或用 `VRRP_PASS` 指定）。升级后第一次 `render` → `push` → `restart` 时，两台 proxy 是先后换上新口令的，中间有几秒两台都认为自己是主，VIP 会抖动一下，请在业务低峰做。

## 建表规范

```sql
CREATE TABLE db.events_local ON CLUSTER ck_cluster
( ts DateTime, user_id UInt64, ... )
ENGINE = ReplicatedMergeTree          -- 路径自动为 /clickhouse/tables/{shard}/{database}/{table}
PARTITION BY toYYYYMM(ts)
ORDER BY (user_id, ts);

CREATE TABLE db.events ON CLUSTER ck_cluster AS db.events_local
ENGINE = Distributed(ck_cluster, db, events_local, cityHash64(user_id));
```

- 读写都走 `db.events`（分布式表）；超大批量写入可直接写各分片的 `_local` 表以提高吞吐。
- 写入尽量批量（每批 ≥1 万行）；小批高频写入用 `app` 账号（已开启 `async_insert`，服务端攒批）。

## 账号

| 账号 | 用途 | 说明 |
|---|---|---|
| `default` | 管理员 | 可执行 SQL 创建用户/授权（`access_management=1`） |
| `APP_USER`（默认 app） | 业务读写 | 异步写入、单查询线程数和执行时间受限 |
| `RO_USER`（默认 reader） | 只读报表 | `readonly=1` |

节点上运维：`docker exec -it ch-server clickhouse-client`（已内置 default 凭据）。

## 自动调优内容

| 项 | 规则 |
|---|---|
| 服务器内存上限 | 物理内存 85%（与 keeper 同机 80%） |
| `max_concurrent_queries` | 核数×25，范围 [200, 1000]；HAProxy 每后端 `maxconn` 限流，超出排队 30 秒 |
| `mark_cache_size` | 内存 8%，范围 [512MiB, 10GiB] |
| 后台合并/拉取线程 | `background_pool_size`=max(核数,16)，`background_fetches_pool_size`=max(核数/2,16) 等 |
| 单查询内存 | 内存 40%；GROUP BY / ORDER BY 超过内存 20% 时落盘，避免 OOM |
| 业务账号 `max_threads` | max(核数/2, 4)，避免单个大查询占满 CPU |
| 系统日志 | query_log 等保留 `SYSTEM_LOG_TTL_DAYS` 天 |
| 系统 | THP=never、swappiness=1、nofile=262144、somaxconn=65535、CPU performance 调频、Docker live-restore |

计算结果在 `build/<host>/clickhouse/config.d/performance.xml`，可在 push 前审阅。

## 端口

| 端口 | 用途 | 节点 |
|---|---|---|
| 8123 / 9000 | HTTP / Native 客户端 | ch、proxy |
| 9009 | 副本间数据复制 | ch |
| 9363 | ClickHouse Prometheus 指标 | ch |
| 9181 / 9234 | Keeper 客户端 / Raft | keeper |
| 9364 | Keeper Prometheus 指标 | keeper |
| 8405 | HAProxy 状态页 `/stats`、指标 `/metrics` | proxy |

节点间这些端口需互通；对外只需开放 proxy 的 8123/9000（或 VIP）。

## 目录

| 路径 | 内容 |
|---|---|
| `BASE_DIR`（/opt/chcluster） | docker-compose.yml、.env、全部配置 |
| `DATA_DIR/data`、`DATA_DIR/logs` | ClickHouse 数据与日志 |
| `KEEPER_DIR/data`、`KEEPER_DIR/logs` | Keeper 日志与快照 |

## 离线 / 内网部署

在有网机器上：

```bash
docker pull clickhouse/clickhouse-server:25.8 clickhouse/clickhouse-keeper:25.8 haproxy:2.8-alpine
docker save clickhouse/clickhouse-server:25.8 -o images/ch.tar
docker save clickhouse/clickhouse-keeper:25.8 -o images/keeper.tar
docker save haproxy:2.8-alpine -o images/haproxy.tar
```

在 `cluster.conf` 中设 `OFFLINE_IMAGES_DIR=./images`。Docker 本身的安装需要节点能访问 `DOCKER_REPO`（可指向内网镜像源），或提前装好 Docker（prepare 检测到已安装会跳过）。

## 故障演练（上线前建议做）

```bash
# 1. 停一个副本：查询与写入不受影响，HAProxy 自动摘除
ssh 10.0.0.12 docker stop ch-server
curl "http://<VIP>:8123/?user=app&password=..." --data "SELECT count() FROM db.events"
ssh 10.0.0.12 docker start ch-server      # 恢复后自动追平
./deploy.sh status

# 2. 停一台 keeper：其余两台重新选主，写入继续
ssh 10.0.0.11 docker stop ch-keeper; ./deploy.sh status; ssh 10.0.0.11 docker start ch-keeper

# 3. 停主 HAProxy 节点：VIP 漂移到备节点（约 3~6 秒）
ssh 10.0.0.21 systemctl stop keepalived
```

## 扩容

- **加副本**：在清单中给某分片增加一行 → `prepare` → `render` → `push` → `up` → `restart`（让所有节点加载新拓扑）。然后在新节点上执行与其他副本相同的 `CREATE DATABASE` / `CREATE TABLE`（不带 `ON CLUSTER`），新副本会自动从其他副本拉取全部数据。
- **加分片**：流程同上；新分片初始为空，之后写入的数据会按分片键分布到新分片，旧数据不会自动重新分布。
- Keeper 节点数不建议在线变更；如需调整，先停止写入再 `render` → `push` → `restart`。

## 注意事项

- `cluster.conf` 和 `build/` 含明文密码，已加入 `.gitignore`，请妥善保管。
- 与其他集群工具共用机器时，`/etc/docker/daemon.json` 只由一套工具负责：谁先在这台机器上执行 `prepare` 谁负责（各工具在 `/etc/docker/` 下留有 `.*-managed` 标记文件；同时存在多个标记时，按文件名排在最前的那个负责）。其余工具不改这份文件，镜像加速（`REGISTRY_MIRROR`）等设置要在负责的那套工具的配置里改。
- 删除超过 50GB 的表/分区需在节点上创建 `DATA_DIR/data/flags/force_drop_table` 标记（ClickHouse 默认保护）。
- 不要在 `ON CLUSTER` DDL 执行期间滚动重启。
