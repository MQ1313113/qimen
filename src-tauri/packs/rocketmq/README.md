# RocketMQ 高可用集群（Qimen 部署包）

从 `cluster/mq-cluster/`（`./mq.sh rocketmq`，bash 版）迁移而来。原来 Kafka / RocketMQ / RabbitMQ 三个产品共用一个入口，
这里拆成各自独立的包。

- **RocketMQ 5.x**：NameServer 内嵌 Controller（Raft），broker 自动主从切换；Docker Compose，网络用 host
- 同步复制（消息复制到全部同步副本才算成功），切主不丢消息；认证和授权用 ACL 2.0
- 可选：**gRPC Proxy**（5.x gRPC 客户端的接入点）、**rocketmq-dashboard** 管理界面、Prometheus 指标

**状态：未经真机验证。** 配置渲染和原来控制机上的渲染逐字节一致（见 `cluster/tests/pack-rocketmq-render.sh`，4 种拓扑），
但 Docker、RocketMQ 在真实 Linux 节点上的行为还没有端到端跑过。

## 用起来是什么样

1. 选这个包，填参数。三个密码都自动生成。
2. 从连接树勾选服务器、指派角色：
   - **NameServer**：路由中心 + Controller，奇数台，高可用要 3 台（Controller 多数存活才能切主）。
   - **broker**：要填 broker 组名（如 broker-a）。同一个组名的几台组成一个副本组（1 主多从，自动选主），每组至少 2 台才有副本；
     多个组横向扩展写入吞吐。
   - **gRPC Proxy**、**管理界面**：可选。
   - 一台服务器可以同时担任多个角色。
3. 点「安装」。之后可以「状态」「更新配置」「滚动重启」「冒烟测试」「滚动升级」「停止集群」。

## 原来命令的对应关系

| 原 `./mq.sh rocketmq …` | 现在 |
|---|---|
| `check` | 安装里的「校验节点和参数」+「检查每台节点」 |
| `prepare` | 「初始化节点」 |
| `render` | 「在本机生成配置」 |
| `push` | 「同步配置到部署目录」+「拉取镜像」 |
| `up` | 起 NameServer → 等 Controller 选主 → 起 broker → 等各组选主并同步 → 建业务账号 → 起 Proxy 和管理界面 |
| `status` | 「状态」 |
| `restart` | 「滚动重启」：NameServer 先 follower 后 leader；broker 先从后主；然后 Proxy、管理界面 |
| `down` | 「停止集群」 |
| `smoke [--keep]` | 「冒烟测试」（可勾选保留测试 topic） |
| `rolling-upgrade <镜像>` | 「滚动升级」，输入新镜像 |

## 节点不能上网时

在能上网的机器上把这个包用到的镜像（参数「镜像」一组里的那几个）用 `docker save 镜像1 镜像2 … -o images.tar` 导出到**同一个文件**，
拷到运行 Qimen 的电脑上，在参数「离线镜像包」里选它。安装时 Qimen 把它传到每台节点的 `<部署目录>/.images/` 下
（传完核对校验值；节点上已有相同的就不再传），节点上缺镜像时从它 `docker load`，**不再联网**；导入后还缺哪个镜像会报出来。
升级同理：先把新版本的镜像导出成包、在参数里换成它，再点升级。Docker 本身的离线安装不在这个包的范围内。

## 和原脚本不一样的地方

- **配置在节点上渲染**，按本机 CPU / 内存算调优参数（渲染函数是从原脚本里原样摘出来的）。
- **broker 的滚动顺序**：原来是一个组做完再做下一个组（组内先从后主）；现在是所有组的从先做、所有组的主后做。
  每台之后都要等它所在的组恢复同步，安全条件一样。
- **滚动升级时镜像逐台更换**（原来先把所有节点的镜像都改掉再逐台重启）：中途失败时，还没轮到的节点没有被改动。
- 查 Controller leader 时挨个问每台 NameServer，问到为止（原来只问第一台健康的）。
- 「查不出来」和「没同步」分开说，查不出来一律不放行。

## 已知限制

- **建业务账号时密码会短暂出现在容器里的进程命令行上**：RocketMQ 的 `mqadmin createUser` 只能从命令行收密码。
  这里把密码放在环境变量里传进容器（不出现在节点上 docker 命令的命令行里），但容器里 mqadmin 的 Java 进程自己还是带着它，持续一两秒。
- **证书由 Qimen 自动签**：只支持你自己提供证书（见下面）。原脚本是在控制机上给每台节点各签一张，现在不做了。

## TLS 加密接入（你自己提供证书）

在参数的「TLS 加密接入」里选**证书**和**私钥**两个文件（PEM 格式），然后「安装」；已经装好的集群是「更新配置」再「滚动重启」。

- 选了证书 = NameServer、Broker、Proxy 都打开 TLS，**端口不变**：客户端把 TLS 打开后连原来的端口。
- 「TLS 接入方式」默认 `permissive`：明文和加密都接受，方便老客户端慢慢切过来；切完之后可以改成 `enforcing`（只接受加密）。
- 所有节点用同一张证书。节点之间也用它互相连接、并且会校验证书——**没选 CA 证书时，用证书文件本身当信任的 CA**；
  公共机构签的证书这样行不行**没有在真实的 RocketMQ 上验证过**，起不来的话请把签发它的 CA 证书选到「CA 证书」里。
- 公共机构签的证书要用**带中间证书**的那份（常叫 `fullchain.pem`）；私钥**不能带口令**。
- 生成配置 / 换证书之前，每台要用证书的服务器都会先检查它（格式、口令、有没有过期、和私钥配不配），不通过就什么都不改。
- 证书只传到 NameServer / Broker / Proxy 节点，管理界面节点不拿私钥。
- **换证书**：重新选文件 →「更新配置」→「滚动重启」。**关掉**：清空两个文件 →「更新配置」→「滚动重启」，节点上的证书和私钥一起清掉。

生成的 `tls.properties` 和各服务的启动参数，与原脚本开 TLS 时逐字节一致（`cluster/tests/pack-rocketmq-render.sh`，permissive / enforcing 都比了）。

## 内存上限

参数「资源」里的「内存上限（MB）」（默认 2048，0 = 不限制）说的是**每个 broker 容器**：

- broker：调优用的内存 = min(原来算出来的，上限)；堆最多占上限的**一半**（手工填的堆超了也压下来），堆外直接内存最多 **20%**，
  其余留给文件缓存（也算在容器用量里）。容器写 `mem_limit`。
- 填了之后辅助容器固定：NameServer 768MB（堆最多 384MB + 堆外 192MB）、Proxy 1024MB（堆最多 512MB + 堆外 256MB）、
  管理界面 768MB（堆 512MB）。
- 0 = 和以前完全一样：按整台机器的内存算，容器不设上限。下限 1024MB（再小 broker 起不来）。
- 「状态」里会列出每个容器现在用了多少 / 上限多少（`docker stats`；查不出来不影响别的）。

## 修改账号密码

命令「修改账号密码」，选**业务账号**或**管理界面账号**（新密码留空自动生成）。新密码**验证能用之后**才保存进部署，
验证不过会改回去。

- **业务账号**：账号是**每台 broker 各存一份**的，命令在第一台 namesrv 上逐台用 `mqadmin updateUser` 改（密码经环境变量
  传进容器，不出现在服务器上 `docker` 的命令行里；容器里 `mqadmin` 那个 Java 进程自己的命令行上会带着它一两秒——受工具限制）。
  改完在每台上都用业务账号的身份真的发一个请求核对（密码不对时 broker 回的是「check signature failed」）。
  **马上生效，不用重启**；正在用旧密码的业务系统会被拒绝。某台 broker 没有这个账号（改过账号名？）就在那台上新建并授权；
  旧名字的账号不删（输出里提示手工删）。
- 各节点上的配置文件里**没有**业务账号的密码（它只存在各台 broker 的账号库里），所以不用换文件、不用重启。
- 哪台改不了 / 验证不过：改过的会改回 Qimen 里保存的那个密码（并核对能登录），新建的删掉；哪台连恢复都失败会指名道姓说出来。
- **管理界面账号**：重新生成配置（账号密码在 `dashboard/users.properties`，是单个文件挂进容器的）→ 同步 → 重建管理界面的容器 →
  用新密码真的登录一次（POST `/login/login.do`，密码经标准输入交给 curl）。界面会断一下，RocketMQ 本身不受影响。
- **管理员账号不支持改**：broker 之间、Proxy 连 broker、管理界面连集群都拿它互相认证（`broker.conf` 的
  `initAuthenticationUser` / `innerClientAuthenticationCredentials`、`rmq-proxy.json`、`tools.yml`、管理界面的
  `ROCKETMQ_CONFIG_ACCESSKEY/SECRETKEY`），改它要协调所有节点 + 滚动重启，中途容易起不来。需要换管理员时目前要新建一套部署。
- **没在真实 RocketMQ 上验证过**：`updateUser -b` 逐台改、业务账号认证失败时的报错文字、管理界面登录接口的返回。

## 文件

- `pack.toml`：参数、角色、探测、步骤、命令
- `remote/render.sh`：本机渲染
- `remote/node-prepare.sh`：装 Docker、内核调优、时间同步、目录、防火墙（原样复用，参数改为从环境变量算）
- `remote/apply.sh`、`setup-user.sh`、`recreate.sh`、`status.sh`、`smoke.sh`、`check-*.sh`、`compose.sh`、`pull.sh`
- `probe/`：三个容器健康探测、`controller-ok`、`namesrv-recovered`、`group-synced`、`broker-recovered`、两个身份探测

## 部署方式

新建部署时选。选了之后不能改（要换就新建一个部署）。

- **单节点**：一台服务器上 NameServer、一个 broker（组 `broker-a`）、Proxy、管理界面。
- **单机集群**：一台服务器上起 3 个节点——n1、n2 各一个 NameServer + broker（同一个组，一主一从，自动切主），n3 是 NameServer + Proxy + 管理界面。每个节点在内部 Docker 网络里有自己的地址（默认网段 172.30.74）。**对外只开 Proxy（gRPC 8081、Remoting 8082）和管理界面的端口**，应用经 Proxy 接入；直连 NameServer 的老式客户端从服务器外面用不了。内存按 broker 的个数平分。
- **多机集群**：自己挑服务器、指派角色。
