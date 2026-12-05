# EMQX 高可用集群部署脚本

Docker Compose 部署 EMQX 5.8 集群，节点可以分布在不同机器上。控制机（macOS / Linux）通过 SSH 操作所有节点，节点上不需要预装任何东西。

```
              设备 / App / 后端服务
                      │  mqtt://VIP:1883   ws://VIP:8083   (可选 8883 / 8084)
           ┌──────────┴──────────┐
     HAProxy+keepalived    HAProxy+keepalived      ← 主备，VIP 漂移
           └──────────┬──────────┘   PROXY protocol v2，每节点多个内部端口
       ┌──────────────┼──────────────┐
   emqx@10.0.0.11  emqx@10.0.0.12  emqx@10.0.0.13   ← 3 个 core，静态发现，autoheal
```

## 快速开始

```bash
cd emqx-cluster
cp cluster.conf.example cluster.conf
vi cluster.conf                     # 至少修改 NODES、VIP、VIP_IFACE、MQTT_USERS
./deploy.sh render --assume-cpu 8 --assume-mem-gb 16   # 可选：离线预览配置，看 build/
./deploy.sh all                     # check → prepare → render → push → up → smoke
```

前提：控制机能用 SSH 密钥免密登录所有节点（root，或带免密 sudo 的用户）。节点系统支持 CentOS/Rocky/Alma/RHEL/Anolis 和 Ubuntu/Debian。

完成后会打印接入地址。Dashboard 的初始密码、Erlang cookie 等自动生成的凭据保存在 `output/<集群名>/credentials`（权限 600）。

## 命令

| 命令 | 作用 |
|---|---|
| `check` | 校验清单；检查 SSH、系统、CPU/内存/磁盘、端口占用、时钟、节点互通；配了 VIP 时还检查两台 lb 的 keepalived 有没有被别人占用、`VIP_IFACE` 网卡在不在 |
| `prepare` | 并发初始化节点：Docker、内核调优（百万连接档）、目录、防火墙、keepalived |
| `render` | 按各节点硬件生成配置到 `build/<ip>/`，并打印容量估算 |
| `push` | 分发配置，拉取镜像（或用 `OFFLINE_IMAGES_DIR` 离线导入）。配了 VIP 时先把两台 lb 都检查一遍，有一台不能配就整体停下，一个文件都不分发；某台节点分发失败会点名报出来，命令以失败退出 |
| `up` | 先起种子 core，再起其余节点，等集群组建完成，初始化认证与账号，最后起 HAProxy |
| `status` | 容器、集群成员、各节点连接数、HAProxy 后端健康、VIP 当前所在机器 |
| `smoke` | 冒烟测试：跨节点保留消息同步；经 VIP 和直连验证账号能登录、错误密码和匿名被拒；HAProxy 后端全部 UP |
| `restart` | 逐台滚动重启（种子节点最后），每台都等它重新入群；HAProxy 平滑 reload |
| `upgrade <镜像>` | 滚动升级 |
| `bench conn\|pub\|sub ...` | 在 lb 节点上用 emqtt-bench 压测入口 |
| `down` | 停止集群（数据保留） |

**改配置的流程**：编辑 `cluster.conf` → `render` → `push` → `restart`。

## 容量：3 个节点能撑多少

### 一台设备 = 一条连接吗？

基本是。每台设备用一个固定的 clientid 保持一条 MQTT 长连接（同一个 clientid 再次连上时，旧连接会被踢掉）。有两个例外：
- **网关**：下面挂几十个子设备，但只占 1 条连接；
- **后端服务、App** 也会占连接。后端订阅设备数据时建议用共享订阅 `$share/组名/topic`，起多个实例分摊消息。

### 只看连接数不够

| 维度 | 怎么估 | 影响 |
|---|---|---|
| 在线连接数 | 设备数 + 后端/App 连接数 | 主要消耗内存（空闲连接每条约 28KB） |
| 消息吞吐 | 设备数 ÷ 上报周期。例：10 万台、每 10 秒报一次 = 1 万条/秒 | 主要消耗 CPU |
| 消息大小 | 超过 1KB 时吞吐按比例下降 | 带宽、CPU |
| QoS | QoS1 比 QoS0 多一次确认，QoS2 再多两次 | CPU |
| TLS | 握手很吃 CPU，**断网恢复后大量设备同时重连**时最明显 | 脚本对每个节点的新建连接速率做了限制 |
| 规则引擎、离线会话 | 用得越多，单机能承载的越少 | CPU、内存 |

### 估算（EMQX 5.8，参数已调优，小报文 QoS1）

`render` 会按实际硬件算出下面这些数：

| 单机配置 | 单机连接上限 | 3 节点推荐在线连接* | 3 节点消息吞吐（经验值） |
|---|---|---|---|
| 4C8G | 约 21 万 | 约 33 万 | 3–5 万条/秒 |
| 8C16G | 约 42 万 | 约 67 万 | 8–15 万条/秒 |
| 16C32G | 约 84 万 | 约 134 万 | 20–30 万条/秒 |

\* 推荐在线连接按 **N-1** 算：任意一台宕机后，它上面的设备会重连到另外两台，另外两台仍要留 20% 余量。HAProxy 和 EMQX 同机时，入口容量会更小，`render` 会提示。

这些是按硬件推算的值，**上线前请用 `bench` 实测**，例如：

```bash
./deploy.sh bench conn -c 50000 -i 2          # 5 万连接，每 2ms 建一条
./deploy.sh bench pub -c 1000 -I 100 -t 'bench/%i' -s 256 -q 1   # 1000 个发布者，每 100ms 一条 256B
```

单台压测机到同一个地址最多约 6 万条连接；要压更多连接，需要多台压测机，或者用 `--ifaddr` 绑定多个源 IP。

### 免费版能用什么

EMQX 从 **5.9 起改用 BSL 许可**：默认只允许单节点，组集群必须有商业 License。**5.8.x 是最后一个 Apache 2.0 版本**，可以免费组集群，所以脚本默认用 `emqx/emqx:5.8.9`。

5.8 开源版包含：集群、MQTT 3.1/3.1.1/5.0、TLS/WebSocket、认证（内置库/MySQL/PostgreSQL/Redis/MongoDB/JWT/HTTP）、ACL、规则引擎、Webhook、MQTT 桥接、Prometheus 监控。

5.8 开源版**不含**：Kafka/数据库等数据集成（开源版可以先用 Webhook 把数据推给自己的服务，再由服务入库）、core+replicant 架构（超大集群用）、消息持久化到磁盘。官方建议开源版集群不超过 3 个 core 节点，对百万级以内的连接，这已经够用。

如果以后要用 5.9+/6.x 企业功能：在 `EMQX_LICENSE` 填入 License，再改 `EMQX_IMAGE` 即可；也可以在清单里加 `replicant` 节点扩容。

## 设计要点

- **网络**：容器使用 host 网络，没有 NAT 开销。节点名是 `emqx@<内网IP>`，集群发现用 static seeds。节点间的 Erlang 分布式端口 4370、RPC 端口 5369 都是固定端口，防火墙只对集群内节点放行。
- **HAProxy 端口池**：一台 HAProxy 连到同一个后端 IP:端口，最多只能建约 6 万条连接（受源端口数限制）。所以每个 EMQX 节点会额外开 N 个只接受 PROXY protocol 的内部端口（从 20000 开始，N 按连接上限自动算）。这样单台 lb 也能承载上百万连接，EMQX 也能拿到客户端的真实 IP。内部端口只允许 lb 节点访问，防止有人伪造 PROXY 头冒充别的 IP。
- **故障切换**：HAProxy 每 2 秒对每个节点做一次健康检查（`/status`），连续 3 次失败就判定节点宕机，并主动断开该节点上的客户端，客户端会立刻重连到健康节点。lb 宕机时，keepalived 在 3 秒左右把 VIP 漂移到备机（单播 VRRP，云环境也能用）。
- **重连风暴保护**：`max_conn_rate` 限制每个节点每秒新建连接数；`flapping_detect` 封禁 1 分钟内重连超过 15 次的客户端；`overload_protection` 在过载时优先保住已有连接。
- **安全**：默认启用内置数据库密码认证（sha256 加盐），匿名连接在握手阶段直接拒绝；默认 ACL 禁止普通客户端订阅 `$SYS/#` 和 `#`。Dashboard 和 cookie 使用随机密码。脚本调用管理 API 用的是预置的 API key，凭据通过 stdin 传给 curl，不会出现在进程列表里。
- **内核**：`fs.nr_open` 和 nofile 设为 4M；每条 TCP 连接的默认收发缓冲调小到 4KB（百万连接能省几 GB 内存）；`nf_conntrack_max` 设为 4M；关闭 THP；`ip_local_reserved_ports` 保留所有监听端口，避免被临时端口占用。

## 端口

| 端口 | 位置 | 放行范围 | 用途 |
|---|---|---|---|
| 1883 / 8083 | VIP（lb）；`DIRECT_LISTENER=yes` 时 emqx 节点也开 | 客户端 | MQTT / WebSocket |
| 8883 / 8084 | 同上，配置了 TLS 才开 | 客户端 | MQTT TLS / WSS |
| 18083 | VIP、各 emqx 节点 | 运维 | Dashboard、REST API、`/api/v5/prometheus/stats` |
| 8405 | lb | 运维 | HAProxy 状态页 `/stats`、指标 `/metrics` |
| 4370、5369 | emqx | 只对集群节点 | Erlang 分布式、集群 RPC |
| 20000–20399 | emqx | 只对 lb 节点 | HAProxy 内部端口池 |
| VRRP（协议 112） | lb | 两台 lb 之间 | keepalived |

**云主机**：要在安全组里放行上表端口；VIP 需要用云厂商的 HAVIP（阿里云/腾讯云都支持），或者不用 keepalived，改用云 SLB 指向两台 lb 的 1883 端口。

## 运维

- **设备账号**：Dashboard → 访问控制 → 客户端认证 → 内置数据库 → 用户管理，支持 CSV/JSON 批量导入。设备量大或已有账号体系时，可以改用 MySQL/Redis/HTTP 认证。
- **ACL**：Dashboard → 访问控制 → 客户端授权。建议按 `${clientid}` 或 `${username}` 限制每个设备只能访问自己的主题。
- **监控**：用 Prometheus 采集各节点 `:18083/api/v5/prometheus/stats` 和 lb 的 `:8405/metrics`。重点关注连接数、消息丢弃数、`overload_protection` 和 `conn_congestion` 告警。
- **扩容**：在 `NODES` 里加一行 → `prepare` → `render` → `push`。然后在新节点上执行 `docker compose up -d emqx`，最后 `restart`，让所有节点和 HAProxy 都更新 seeds 和后端列表。
- **与其他集群共用机器**：一台机器只能给一套集群做 VIP（keepalived.conf 只有一份），规则见下方「VIP 与 keepalived」；HAProxy 状态端口 `LB_STATS_PORT`（默认 8405）也要错开。保留端口（`ip_local_reserved_ports`）与同机的 MySQL / Redis 等工具合并写在 `/etc/sysctl.d/99-zz-reserved-ports.conf`，互不覆盖。`/etc/docker/daemon.json` 只由一套工具负责：谁先在这台机器上执行 `prepare` 谁负责（各工具在 `/etc/docker/` 下留有 `.*-managed` 标记文件；同时存在多个标记时，按文件名排在最前的那个负责），其余工具不改这份文件，镜像加速（`REGISTRY_MIRROR`）等设置要在负责的那套工具的配置里改。
- **配置优先级**：`emqx.conf` 由脚本生成。在 Dashboard 上修改的配置写在 `data/configs/cluster.hocon`，但重启后 emqx.conf 里出现的项会覆盖它；所以文件里出现的项请改 `cluster.conf`。认证、ACL、规则等文件里没有的项，可以放心在 Dashboard 改。

## VIP 与 keepalived

keepalived 直接装在 lb 机器上（不在容器里），`/etc/keepalived/keepalived.conf` 全机只有一份。本工具生成的这份文件第一行是归属标记 `# managed-by: emqx-cluster/<CLUSTER_NAME>`，ClickHouse / MQ / MySQL 几套部署工具用的是同一种写法，靠它互相识别。

`check` 和 `push` 会在两台 lb 上各看一遍，规则如下：

| lb 机器上现有的 keepalived.conf | 处理 |
|---|---|
| 没有，或者标记是本集群 | 正常写入 / 更新 |
| 标记是别的集群 | **拒绝**：不覆盖、不重启它。请换机器，或先让对方让出（见下） |
| 没有标记，keepalived 没在运行 | 换成本集群的配置，原文件先备份为 `keepalived.conf.bak.<时间>` |
| 没有标记，但里面已经是本集群的 VIP（本工具旧版本生成的） | 同上，备份后更新 |
| 没有标记，是安装包自带的样例文件 | 同上，备份后替换 |
| 没有标记，keepalived 正在运行，里面也没有本集群的 VIP | **拒绝**：多半是别的用途的 VIP 正在生效。确认不要了，先在那台机器上 `systemctl stop keepalived` 再重试 |

- 两台 lb 里只要有一台被拒绝，或者 `VIP_IFACE` 指定的网卡不存在，`push` 就整体停下，所有节点上一个文件都不动。
- `up` / `restart` / `down` 只动本集群名下的 keepalived。轮到某台 lb 时发现它的 keepalived 不是本集群的，`up` / `restart` 会停下并说明原因（本集群的 VIP 还没有配到这台机器上），`down` 则跳过它。
- **去掉 VIP**：把 `VIP` 改成空 → `render` → `push` → `restart`（或 `up`）。`restart` / `up` 时会把本集群名下的 keepalived 停掉并取消开机自启，配置改名为 `keepalived.conf.released.<时间>`，这台机器就可以给别的集群配 VIP 了。只有带本集群归属标记的才会自动让出；本工具旧版本生成的（没有标记）需要手工 `systemctl disable --now keepalived`。
- **把 lb 角色从一台机器挪走**：那台机器不再是 lb 之后，本工具不会再去动它上面的 keepalived 和 HAProxy 容器。挪之前先在那台机器上执行 `systemctl disable --now keepalived` 和 `docker rm -f emqx-haproxy`，否则它会继续抢 VIP。
- 改了 `VIP` / `VIP_IFACE` 之后要重新 `render` 再 `push`；`push` 发现 `build/` 和当前配置里的 VIP 设置对不上会要求先 `render`。
