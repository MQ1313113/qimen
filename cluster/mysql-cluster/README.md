# MySQL 高可用集群一键部署

MySQL 8.4 LTS **InnoDB Cluster**（组复制 MGR 单主 + MySQL Shell）+ **MySQL Router** 读写分离 + **Keepalived VIP**。
在一台中控机上填好 `cluster.conf`，通过 SSH 部署到所有节点。节点可以分布在多台机器上，也可以在同一台机器上跑多个实例。

- 支持系统：RHEL 系（CentOS 7+/Rocky/AlmaLinux/麒麟/openEuler/Anolis）、Ubuntu 18.04+/Debian 10+，x86_64 / aarch64
- 安装方式：官方通用二进制包（tarball），**离线、在线都支持**；RPM 系和 DEB 系同一套流程
- 中控机：macOS 或任意 Linux（bash 3.2+、ssh、curl）；中控机本身也可以是节点

## 架构

```
                     应用
                      │
              VIP (keepalived, 可选)
           ┌──────────┴──────────┐
      Router-1               Router-2        6446 读写 → 主节点
           └──────────┬──────────┘           6447 只读 → 从节点轮询
     ┌────────────────┼────────────────┐     6450 自动读写分离
  MySQL (PRIMARY)  MySQL (SECONDARY)  MySQL (SECONDARY)
     └──────── 组复制 MGR（Paxos 多数派，强一致）────────┘
```

| 故障 | 结果 |
|---|---|
| 主节点宕机 | 约 10 秒内（故障检测约 5 秒 + `MGR_EXPEL_TIMEOUT` 5 秒 + 选主）自动选出新主，Router 自动切换，**已提交事务不丢** |
| 从节点宕机 | 只读流量自动绕开；恢复后自动重新加入（`autoRejoinTries`） |
| 一台 Router 宕机 | VIP 约 6 秒内漂到另一台（健康检查 2 秒 × 3 次） |
| 多数派丢失（3 节点挂 2 个） | 集群拒绝写入（防脑裂），恢复节点后自动恢复；全部宕过机用 `./deploy.sh recover` |

## 快速开始

```bash
cd mysql-cluster
cp cluster.conf.example cluster.conf
vi cluster.conf                     # 至少改 DB_NODES / ROUTER_NODES / VIP
ssh-copy-id root@<每个节点>          # 中控机免密登录各节点（非 root 用户需免密 sudo）
./deploy.sh all                     # precheck → install → init → router → vip → status
```

密码留空会自动生成，保存在 `credentials.conf`（600 权限）。**请备份这个文件。**

分步执行（每一步都可重复执行，失败修复后重跑即可）：

| 命令 | 做什么 |
|---|---|
| `./deploy.sh precheck` | SSH、系统、glibc、端口占用、磁盘、内存、时间差 |
| `./deploy.sh install` | 系统调优 → 安装 MySQL / Shell → 生成 my.cnf → 初始化并启动实例 → 建管理账号 |
| `./deploy.sh init` | 创建集群并用 clone 加入其余实例；建 Router 账号、业务库和账号 |
| `./deploy.sh router` | 部署并 bootstrap MySQL Router |
| `./deploy.sh vip` | 部署 keepalived |
| `./deploy.sh status` | 集群成员、角色、延迟；Router 状态；VIP 当前所在 |
| `./deploy.sh render --mem 65536 --cpu 16 --disk nvme` | 不连节点，本机预览 my.cnf / keepalived.conf |

日志在 `logs/<时间>-<命令>/`；并行安装时可 `tail -f` 对应文件。

## 拓扑写法

```bash
# 推荐：3 台机器各 1 个实例，Router 和 DB 同机
DB_NODES="10.0.0.11:3306 10.0.0.12:3306 10.0.0.13:3306"
ROUTER_NODES="10.0.0.11 10.0.0.12"
VIP="10.0.0.100"

# 同机多实例（测试 / 资源有限）：只防实例故障，不防整机故障
DB_NODES="10.0.0.11:3306 10.0.0.11:3307 10.0.0.11:3308"

# 混合：5 实例分在 3 台机器（任何一台机器上都不要放一半或以上的实例）
DB_NODES="10.0.0.11:3306 10.0.0.12:3306 10.0.0.13:3306 10.0.0.11:3307 10.0.0.12:3307"
```

同机多实例时，内存和 CPU 按实例数均分，每个实例的端口、数据目录、systemd 服务都是独立的。

## 端口

| 端口 | 用途 | 防火墙 |
|---|---|---|
| `<端口>`（如 3306） | MySQL 协议 + 组复制通信（MYSQL 通信栈，不需要 33061） | 放行 |
| `<端口>+30000`（如 33306） | X 协议 | 放行 |
| `<端口>+20000`（如 23306） | 管理端口，只监听 127.0.0.1，连接打满时 root 仍能登录 | 不放行 |
| 6446 / 6447 / 6450 | Router 读写 / 只读 / 自动读写分离 | 放行 |
| 6448 / 6449 | Router X 协议读写 / 只读 | 放行 |
| VRRP（IP 协议 112） | keepalived | firewalld 自动放行；ufw 需手工放行 |

这些端口都会加入内核的 `ip_local_reserved_ports`，避免被随机源端口占用导致实例起不来。这个内核参数整机只有一个值，所以写在各套集群部署工具共用的 `/etc/sysctl.d/99-zz-reserved-ports.conf` 里，每次都是在已有内容上合并，不会覆盖同机其他集群（EMQX / Redis 等）保留的端口。

## 配置是怎么算出来的

`install` 在每台机器上探测 CPU 核数、内存、数据盘类型（nvme/ssd/hdd）、NUMA，**再除以本机实例数**，然后生成 my.cnf：

| 参数 | 规则 |
|---|---|
| 每实例内存 | （总内存 − 系统预留 10%，范围 512MB-4GB − 同机 Router 512MB）÷ 实例数 |
| `innodb_buffer_pool_size` | 每实例内存的 50%（<4GB）/ 65%（<16GB）/ 75%（≥16GB） |
| `innodb_buffer_pool_instances` | 每 GB 一个，最多 16 |
| `innodb_redo_log_capacity` | buffer pool 的 1/4，限制在 512MB-16GB |
| `max_connections` | 每实例内存(MB) ÷ 16，限制在 300-8000 |
| `innodb_io_capacity(_max)` | nvme 10000/20000，ssd 4000/8000，hdd 400/2000 |
| `replica_parallel_workers` | 每实例 CPU 核数，限制在 4-32 |
| 持久性 | `sync_binlog=1` + `innodb_flush_log_at_trx_commit=1`（双 1） |
| 组复制 | 一致性 `BEFORE_ON_PRIMARY_FAILOVER`、失联 5 秒踢出、被踢出后 `OFFLINE_MODE` 拒绝业务连接、`paxosSingleLeader` |
| Router | 总连接数 512 → 20000，`max_connect_errors` 100 → 100000 |

系统调优：关闭 THP、`vm.swappiness=1`、文件句柄 / 进程数上限、TCP 队列和 keepalive、数据盘 IO 调度器（nvme→none，其他→mq-deadline）、SELinux 改为 permissive、firewalld/ufw 放行端口。

可以在 `cluster.conf` 里固定 `INSTANCE_MEM_MB`、`MAX_CONNECTIONS`、`DISK_TYPE`，或用 `MYCNF_EXTRA` 追加 / 覆盖任意参数。**云主机的云盘常被识别为 hdd，请设置 `DISK_TYPE=ssd`。**

my.cnf 已存在时，重跑 `install` 不会覆盖，新算出来的配置会写到 `my.cnf.new` 供对比。

## 节点上的文件

| 路径 | 内容 |
|---|---|
| `/data/mysql/<端口>/my.cnf` | 实例配置（组复制参数由 MySQL Shell 持久化在 `data/mysqld-auto.cnf`） |
| `/data/mysql/<端口>/{data,binlog,relaylog,log,tmp,run}` | 数据、binlog、错误日志 `log/error.log`、慢日志 `log/slow.log` |
| `/opt/mysql/` | 解压后的 Server / Shell / Router，及安装包缓存 `packages/` |
| `/usr/local/mysql`、`/usr/local/mysql-shell`、`/usr/local/mysql-router` | 指向当前版本的软链接 |
| `/data/mysqlrouter/` | Router 配置 `mysqlrouter.conf` 与日志 |
| `/root/.mysql-cluster/<端口>.cnf` | 本机 root 登录凭据（600） |
| `mysql-<端口>` 命令 | 以 root 登录本机实例，例如 `mysql-3306` |

服务：`systemctl {status|restart} mysqld@3306`、`mysqlrouter`、`keepalived`。

## 运维

```bash
./deploy.sh status                       # 日常巡检
./deploy.sh switchover 10.0.0.12:3306    # 计划内切主（维护主节点前先做）
./deploy.sh recover                      # 全部节点宕过机后重新拉起集群
./deploy.sh recover 10.0.0.12:3306       # 指定数据最新的实例作为主
```

**扩容**：把新实例加到 `DB_NODES` → `./deploy.sh add-node 10.0.0.14:3306`（clone 全量拷贝，数据大时耗时较长）。
**缩容**：把实例从 `DB_NODES` 删掉 → `./deploy.sh remove-node 10.0.0.14:3306`（实例已不可达时加 `--force`）。实例会被停止，数据保留。

**修改 my.cnf / 滚动重启**：逐个在从节点上改配置并 `systemctl restart mysqld@<端口>`，等 `status` 显示 ONLINE 后再处理下一个；主节点最后处理，先 `switchover` 到别的节点。

**滚动升级小版本**（如 8.4.6 → 8.4.x）：把 `MYSQL_VERSION` 改成新版本并执行 `install`（新版本会解压，但软链接不会自动切换）→ 在每台机器上按"先从后主"的顺序：`systemctl stop mysqld@<端口>`，`ln -sfn /opt/mysql/<新版本目录> /usr/local/mysql`，`systemctl start mysqld@<端口>`，等 ONLINE 后再处理下一台（同机多实例共用这个软链接，切换后该机器上的实例要逐个重启）。

**故障演练**（上线前建议做一遍）：
1. 主节点 `systemctl stop mysqld@3306` → `status` 应在 10 秒内出现新主；应用经 6446 的写入只中断几秒
2. 拉起旧主 → 自动以 SECONDARY 重新加入
3. 停掉 VIP 所在机器的 `mysqlrouter` → VIP 漂到另一台
4. 同时停 2 个（共 3 个）实例 → 集群拒绝写入；拉起后恢复

## 离线安装

见 [packages/README.md](packages/README.md)。简单说：把 Server / Shell / Router 三个 tarball（按目标机的架构和 glibc 版本）放进 `packages/`，`INSTALL_MODE=offline`。

## 安全建议

- `ADMIN_HOST` 默认是 `%`（任意来源），建议收紧到内网段，例如 `10.0.0.%`；集群管理账号拥有全部权限
- 防火墙放行端口时没有限制来源，生产环境建议在安全组 / 防火墙上只对应用网段和集群节点开放
- `credentials.conf` 包含所有密码，不要提交到 git（已在 `.gitignore` 中）
- 默认没有部署备份。**组复制不能替代备份**（误删数据会同步到所有节点），请另行配置 xtrabackup / mysqldump / binlog 备份

## 已知限制

- 公有云 VPC 一般不支持 VRRP 漂移 IP：`VIP` 留空，改用云厂商的 HAVIP 或内网负载均衡指向各 Router 的 6446/6447，或把 Router 部署在每台应用服务器上
- 一台机器只能给一套集群做 VIP（`keepalived.conf` 整机只有一份，第一行的 `# managed-by:` 记着它属于谁）。`precheck` 和 `vip` 会先把所有 Router 机器看一遍，有一台不满足就一台都不部署：
  - 标记是别的集群（ClickHouse / EMQX / MQ，或另一套 MySQL 集群）：报错停下，不覆盖对方
  - 没有标记（手写的，或别的软件生成的），keepalived 正在运行，里面也没有本集群的 VIP：报错停下。多半是别的用途的 VIP 正在生效；确认不要了，先在那台机器上 `systemctl stop keepalived` 再重试
  - 没有标记的其他情况（keepalived 没在运行、里面已经是本集群的 VIP、安装包自带的样例文件）：换成本集群的配置，原文件先备份为 `keepalived.conf.bak.<时间>`
  - `uninstall` 只清理本集群自己的 keepalived 配置
- 把 `VIP` 改成空之后，`vip` 命令只是跳过，不会停掉以前部署的 keepalived：要在各 Router 机器上手工执行 `systemctl disable --now keepalived`，并把 `/etc/keepalived/keepalived.conf` 改名（这样这台机器才能给别的集群配 VIP）
- 同一网段里有多套 keepalived 时 `VRRP_ROUTER_ID` 不能重复。各工具的默认值已经错开：ClickHouse 51、EMQX 52、MySQL 53、MQ 60（RabbitMQ 示例配置 61）；同一种工具部署多套时要自己改
- `VIP_IFACE` 写了本机不存在的网卡名时，`precheck` 和 `vip` 会直接报错并列出本机网卡（否则 keepalived 能启动但 VIP 永远绑不上）
- 官方没有 glibc 2.17 的 aarch64 Router 包（老系统 + ARM 的组合请升级系统，或把 Router 放到 glibc ≥ 2.28 的机器上）
- 同一套配置只管理一个集群；ClusterSet（跨机房容灾）不在本工具范围内
