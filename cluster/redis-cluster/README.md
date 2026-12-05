# Redis Cluster 一键部署

Docker（host 网络）+ 多主机 + 控制机 SSH 免密分发。支持 CentOS / Rocky / Alma / 麒麟 / openEuler / Ubuntu / Debian。

## 快速开始

```bash
cp cluster.conf.example cluster.conf
vi cluster.conf                 # 至少改 HOSTS
./deploy.sh plan                # 查看节点分布和高可用校验（不连主机）
./deploy.sh all                 # 预检 → 系统调优 → 装 Docker → 起实例 → 建集群 → 打印状态
./deploy.sh info                # 客户端连接信息
```

控制机要求：bash（macOS 自带 3.2 即可）、ssh，已对所有节点配置免密登录（root，或可免密 sudo 的用户）。
节点无需预装任何东西；能联网时会自动安装 Docker 并拉镜像。离线环境见下文。

## 节点数量怎么定

| 场景 | 建议 |
|---|---|
| 起步 / 一般业务 | 3 台主机，`MASTERS=3 REPLICAS_PER_MASTER=1`（3 主 3 从，每台 1 主 1 从） |
| 单机内存或写 QPS 不够 | 增加 `MASTERS`（6、9…），主机够就加主机，不够就单机多实例 |
| 读多 / 要求更高可用 | `REPLICAS_PER_MASTER=2`，任意两台主机故障仍可能存活（需 ≥ 4 台主机） |

- **MASTERS 最少 3**：故障转移需要过半主节点投票。
- **比数量更重要的是分布**：同一分片的主从不在同一台主机；任意一台主机宕机后存活的主节点仍过半。`plan` 会自动校验，不满足时其他命令会拒绝执行（测试环境可加 `--force`）。
- 单实例内存建议 ≤ 25GB；数据量大时增加分片，而不是把单实例做大（fork、全量同步、重启加载都会变慢）。

## 自动完成的调优

**系统**（`OS_TUNE=yes`）：`vm.overcommit_memory=1`、`somaxconn/tcp_max_syn_backlog=65535`、`swappiness=1`、TCP keepalive、文件句柄；关闭透明大页（systemd 单元，重启后仍生效）；`ip_local_reserved_ports` 预留 Redis 端口，防止被临时端口抢占（这个内核参数整机只有一个值，写在各套集群部署工具共用的 `/etc/sysctl.d/99-zz-reserved-ports.conf` 里，每次在已有内容上合并，不覆盖同机其他集群保留的端口；旧版本写的 `99-redis-ports.conf` 会并入后删除）。

**Redis**（`templates/redis.conf.tpl`）：
- 高可用：`cluster-node-timeout 5000`、`cluster-require-full-coverage no`（部分槽故障时其余槽继续服务）、副本迁移、`repl-backlog-size 256mb`（短暂断线走增量同步）、无盘复制
- 高并发：`io-threads` 按每实例可用核数自动计算、`tcp-backlog 65535`、`maxclients 50000`、全部 lazyfree、`activedefrag`
- 持久化：AOF everysec + RDB 混合（`PERSISTENCE` 可选 aof/rdb/none）
- 内存：`maxmemory` = 主机内存 × 0.6 ÷ 该机实例数，容器内存上限 = maxmemory × 1.5
- 安全：强密码（自动生成）、`masterauth`、禁用 FLUSHALL/FLUSHDB/KEYS、防火墙只对集群主机和 `ALLOW_CIDR` 放行（数据端口：集群主机 + `ALLOW_CIDR`；总线端口：只有集群主机。`ALLOW_CIDR` 是在集群主机之外追加客户端来源，不需要把集群主机自己再写进去）

**容器**：`--network host`（无 NAT 开销）、`--restart unless-stopped`、`nofile=100000`、日志轮转 100MB×5。

## 运维

```bash
./deploy.sh status                    # 每个节点的角色、状态、内存、连接数、OPS、槽位
./deploy.sh check                     # 健康检查，退出码 0 正常 / 1 故障 / 2 告警
./deploy.sh restart                   # 滚动重启：从节点先重启；主节点先 CLUSTER FAILOVER 再重启，业务不中断
./deploy.sh restart 10.0.0.11:7000    # 只重启一个实例（目标也可以是整台主机 IP）
./deploy.sh restore-masters           # 故障恢复后让初始主节点重新接管，避免主节点集中到少数主机
./deploy.sh stop|start [目标]
./deploy.sh destroy [--purge-data]    # 删除容器；--purge-data 同时删除数据（不可恢复）
```

**修改配置**：改 `cluster.conf` 或模板 → `./deploy.sh install`（只下发配置，不动运行中的实例）→ `./deploy.sh restart` 滚动生效。

**扩容**：在 `cluster.conf` 中追加 `HOSTS` 和/或调大 `MASTERS` → `./deploy.sh plan` 预览 → `./deploy.sh add-node`。新分片加入后自动 rebalance，在线迁移槽位，无需停机。已有节点不会被移动（拓扑记录在 `output/<集群名>/topology.txt`）。

**监控接入**：`*/1 * * * * /path/deploy.sh check >/dev/null || 告警脚本`。

## 离线部署

```bash
docker pull redis:7.4 && docker save redis:7.4 -o redis-7.4.tar   # 在能联网的机器上
# cluster.conf: IMAGE_TAR=/path/redis-7.4.tar
```
节点上没有 Docker 时需提前装好，或配置内网 `DOCKER_REPO` 镜像源。

## 输出文件

`output/<集群名>/` 下（已加入 .gitignore，权限 700）：`credentials` 密码、`topology.txt` 节点分布、`conf/` 渲染后的配置、`hostinfo/` 主机信息、`deploy-*.log` 每次操作的日志。

## 常见问题

- **建集群报 `Node is not empty`**：实例残留旧数据或 nodes.conf。确认数据不需要后 `destroy --purge-data` 再重装。
- **跨机房 / 公网 SSH**：`HOSTS` 填内网 IP（Redis 通信用），`SSH_HOSTS` 填控制机能连的地址。
- **客户端连不上**：必须使用 Cluster 模式客户端；检查 `ALLOW_CIDR` 是否包含客户端网段；客户端要能访问所有节点的 IP:端口。
- **当数据库而不是缓存用**：把 `MAXMEMORY_POLICY` 改为 `noeviction`，避免内存满时数据被淘汰。
- **与其他集群共用机器**：`/etc/docker/daemon.json` 只在节点上没有这个文件时才写（只写镜像加速和 live-restore），已经有了就不动，所以不会和 ClickHouse / EMQX / MQ 等工具写的内容打架。新写入后用 `systemctl reload docker` 热加载生效，不重启 Docker，本机已有的容器不受影响；只有热加载没生效（Docker 太老）时才退回重启。保留端口与同机其他工具合并写在同一个文件里（见上）。
- **`status` / `check` 里个别实例显示不可达**：属于正常的状态报告，不再伴随「第 N 行执行失败」之类的提示；只有脚本真的异常中断时，才会在最后给出一条「意外退出（出错位置，退出码）」。

## 尚未验证（需在真实主机上确认）

本脚本在 macOS 控制机上完成了语法检查、拓扑与配置渲染、远端命令拼接的模拟测试；**未在真实 Linux 主机上执行过**。首次使用请先在测试环境跑通 `all`，并确认：
1. `sysctl -a | grep -E 'overcommit|somaxconn'` 与 `cat /sys/kernel/mm/transparent_hugepage/enabled` 已生效（重启后再确认一次）
2. `./deploy.sh status` 显示 3 主 3 从，16384 个槽位全部正常，每对主从不在同一主机
3. 故障演练：在一台主机上 `docker stop` 全部实例，约 5～15 秒后 `check` 应显示从节点升主、`cluster_state=ok`；恢复后执行 `restore-masters`
4. 压测：`redis-benchmark -h <IP> -p 7000 -a <密码> --cluster -t set,get -c 200 -n 1000000 -P 16`
