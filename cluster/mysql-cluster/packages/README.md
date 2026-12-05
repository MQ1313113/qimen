# 离线安装包

`INSTALL_MODE=offline` 时只使用本目录的文件；`auto` 模式下本目录有就用，没有才下载。
文件名必须和官方一致（脚本按 `MYSQL_VERSION`、目标机架构、glibc 版本拼文件名）。

## 1. MySQL 三件套（必需）

先确认目标机的架构和 glibc：`uname -m`、`ldd --version | head -1`。
- glibc ≥ 2.28（CentOS/Rocky 8+、麒麟 V10、openEuler、Ubuntu 20.04+、Debian 10+）→ 用 `glibc2.28`
- glibc 2.17 ~ 2.27（CentOS 7、Ubuntu 18.04）→ 用 `glibc2.17`

以 8.4.6、x86_64、glibc 2.28 为例（ARM 把 `x86_64` 换成 `aarch64`，Shell 的 `x86-64bit` 换成 `arm-64bit`）：

```
mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz          # Server，DB 节点需要
mysql-shell-8.4.6-linux-glibc2.28-x86-64bit.tar.gz # Shell，DB 节点需要
mysql-router-8.4.6-linux-glibc2.28-x86_64.tar.xz   # Router，Router 节点需要
```

在能上网的机器上下载：

```bash
V=8.4.6
curl -LO https://downloads.mysql.com/archives/get/p/23/file/mysql-$V-linux-glibc2.28-x86_64.tar.xz
curl -LO https://downloads.mysql.com/archives/get/p/43/file/mysql-shell-$V-linux-glibc2.28-x86-64bit.tar.gz
curl -LO https://downloads.mysql.com/archives/get/p/41/file/mysql-router-$V-linux-glibc2.28-x86_64.tar.xz
```

也可以在中控机联网时先跑一次 `./deploy.sh install`，包会自动下载到这里，之后整个目录拷到内网使用。

可选：放一个 `SHA256SUMS`（格式同 `sha256sum` 输出，哈希值可在官网下载页查到），脚本会按它校验；没有就只检查压缩包是否完整。

## 2. 系统依赖（目标机没有 yum/apt 源、且缺少这些库时才需要）

MySQL 需要 `libaio` 和 `libnuma`，解压需要 `xz`。最小化安装的系统可能没有。

```
deps/rpm/   libaio-*.rpm  numactl-libs-*.rpm  xz-*.rpm          # RHEL 系
deps/deb/   libaio1*.deb  libnuma1_*.deb  xz-utils_*.deb        # Ubuntu/Debian（24.04 为 libaio1t64）
```

获取方法（在一台同版本、能联网的机器上）：
- RHEL 系：`dnf download libaio numactl-libs xz`（或 `yumdownloader`）
- Debian 系：`apt-get download libaio1t64 libnuma1 xz-utils`

## 3. keepalived（配置了 VIP、且目标机没有软件源时才需要）

```
keepalived/rpm/   keepalived 及其依赖（net-snmp-libs、lm_sensors-libs 等，用 dnf download --resolve keepalived 获取）
keepalived/deb/   keepalived 及其依赖（apt-get download keepalived libsnmp40 ...）
```
