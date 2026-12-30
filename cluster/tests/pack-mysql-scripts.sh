#!/usr/bin/env bash
# 离线测试 MySQL 部署包的节点脚本（src-tauri/packs/mysql/remote/agent.sh）里新写的部分：服务器清单怎么变成实例列表、
# 校验、预检查、保留端口、准备安装包（在线 / 离线）、调用 MySQL Shell 的方式、切主 / 移除 / 恢复的参数检查、
# VIP 的优先级和对端、重新计算配置、卸载、连接信息。系统命令（systemctl / ip / ss / sysctl …）和 mysqlsh / curl 都是假的。
# 原样带过来的节点库另有回归（cluster/tests/run-all.sh mysql）。
# 不连任何主机，不往仓库里写东西。证明不了真实的 MySQL / systemd / keepalived 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-mysql-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/mysql"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-mysql-scripts.XXXXXX")
TMP=$(cd "$TMP" && pwd -P)   # 去掉路径里的 //（目录参数的格式检查不认）
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | tail -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | tail -5 | sed 's/^/        /'; return; fi
  ok "$what"
}
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
check() { local what=$1; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }

# ---------------- 沙箱 ----------------
# 节点脚本读写的系统路径换到每台「服务器」自己的目录（$FAKE_ROOT）下
AGENT="$TMP/agent.sh"
sed -e 's#/etc/keepalived#$FAKE_ROOT/etc/keepalived#g' -e 's#/sys/class/net#$FAKE_ROOT/sys/class/net#g' -e 's#/etc/sysctl\.d#$FAKE_ROOT/etc/sysctl.d#g' \
    -e 's#/usr/local/mysql-shell#$FAKE_ROOT/usr/local/mysql-shell#g' -e 's#/usr/local/bin/mysql-#$FAKE_ROOT/usr/local/bin/mysql-#g' \
    -e 's#/etc/systemd/system#$FAKE_ROOT/etc/systemd/system#g' -e 's#/etc/profile\.d#$FAKE_ROOT/etc/profile.d#g' -e 's#CRED_DIR=/root/#CRED_DIR=$FAKE_ROOT/root/#' \
    -e 's#^export PATH="/usr/local/sbin:/usr/sbin:/sbin:\$PATH"$#: "节点上会把 sbin 放到 PATH 前面；测试里不要，否则本机真的 sysctl 会排到假的前面"#' \
    "$PACK/remote/agent.sh" >"$AGENT"

BIN="$TMP/bin"; mkdir -p "$BIN"
cp "$ROOT/cluster/tests/bench/fake-remote-mysql/"* "$BIN/"
export FAKE_STATE="$TMP/state" FAKE_LOG="$TMP/calls.log"
cat >"$BIN/ss" <<'EOF'
#!/bin/bash
# 假 ss：FAKE_BUSY 里列出的端口有人在监听
echo "State Recv-Q Send-Q Local Address:Port Peer Address:Port"
for p in ${FAKE_BUSY:-}; do echo "LISTEN 0 128 0.0.0.0:$p 0.0.0.0:* users:((\"nginx\",pid=1,fd=3))"; done
EOF
cat >"$BIN/curl" <<'EOF'
#!/bin/bash
# 假 curl：记下地址；FAKE_DL_FAIL 里列出的域名下载失败，其余给一个真的小压缩包
out="" url=""
while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift ;; http*) url=$1 ;; esac; shift; done
echo "curl $url" >>"$FAKE_LOG"
host=${url#*://}; host=${host%%/*}
case " ${FAKE_DL_FAIL:-} " in *" $host "*) exit 22 ;; esac
if [ -n "${FAKE_DL_GARBAGE:-}" ]; then echo "<html>not a tarball</html>" >"$out"; exit 0; fi
cp "$FAKE_TARBALL" "$out"
EOF
cat >"$BIN/uname" <<'EOF'
#!/bin/bash
case "${1:-}" in -m) echo "${FAKE_ARCH:-x86_64}" ;; -r) echo 5.14.0-427.el9.x86_64 ;; *) echo Linux ;; esac
EOF
chmod +x "$BIN"/*
mkdir -p "$TMP/tb/mysql-x"; echo x >"$TMP/tb/mysql-x/README"
(cd "$TMP/tb" && tar -czf "$TMP/fake.tar" mysql-x)
export FAKE_TARBALL="$TMP/fake.tar"
ORIG_PATH=$PATH
export PATH="$BIN:$PATH"

H1=10.0.0.11 H2=10.0.0.12 H3=10.0.0.13
THREE="$H1 22 db,router -
$H2 22 db,router 3306
$H3 22 db 3306"
PWS="Root_pw_12345 Adm1n:~:2024 Router_pw_123 App_pw_12345"

base_env() {
  export CLUSTER_NAME=prod_cluster INSTALL_MODE=online MYSQL_VERSION=8.4.6 MYSQL_MIRROR=https://cdn.mysql.com/Downloads
  export OPT_DIR="$TMP/node/opt/mysql" BASE_DIR="$TMP/node/usr/local/mysql" DATA_ROOT="$TMP/node/data/mysql" ROUTER_DIR="$TMP/node/data/mysqlrouter"
  export ROOT_PASSWORD=Root_pw_12345 ROOT_HOST=% CLUSTER_ADMIN_USER=clusteradmin CLUSTER_ADMIN_PASSWORD='Adm1n:~:2024' ADMIN_HOST=% ROUTER_USER=mysqlrouter ROUTER_PASSWORD=Router_pw_123
  export VRRP_PASSWORD=Vrrp1234 APP_DB="" APP_USER="" APP_PASSWORD=App_pw_12345 APP_HOST=% VIP="" VIP_IFACE="" VIP_PREFIX="" VRRP_ROUTER_ID=53
  export LOWER_CASE_TABLE_NAMES=0 DEFAULT_TIME_ZONE=+08:00 CHARACTER_SET=utf8mb4 COLLATION=utf8mb4_0900_ai_ci TRANSACTION_ISOLATION=READ-COMMITTED BINLOG_EXPIRE_DAYS=7
  export INSTANCE_MEM_MB="" MEM_LIMIT_MB="" DISK_TYPE="" MAX_CONNECTIONS="" ROUTER_MAX_CONNECTIONS=20000 MYCNF_EXTRA="" MGR_CONSISTENCY=BEFORE_ON_PRIMARY_FAILOVER MGR_EXPEL_TIMEOUT=5 MGR_AUTO_REJOIN_TRIES=3
  export OS_TUNE=false FIREWALL_ACTION=skip SELINUX_ACTION=skip ALLOW_SMALL_CLUSTER=false
  export QIMEN_NODES="$THREE" QIMEN_ASSUME_CPU=16 QIMEN_ASSUME_MEM_MB=65536 QIMEN_NOW; QIMEN_NOW=$(date +%s)
  unset TLS_CERT TLS_KEY TLS_CA FAKE_RELOAD_FAIL FAKE_TLS_UNKNOWN FAKE_ROUTER_DEAD
  unset TARGET FORCE PURGE FAKE_BUSY FAKE_DL_FAIL FAKE_DL_GARBAGE FAKE_ARCH FAKE_SH_RC QIMEN_ALLOW_NONROOT QIMEN_JS_ONLY FAKE_NATIVE_OFF
  rm -rf "$TMP/node" "$TMP/roots" "$FAKE_STATE"; mkdir -p "$FAKE_STATE"; : >"$FAKE_LOG"
  as $H1
}
# as <地址>：接下来以这台服务器的身份执行
as() {
  export QIMEN_NODE_HOST=$1 FAKE_HOST=$1 FAKE_ROOT="$TMP/roots/$1"
  mkdir -p "$FAKE_ROOT/etc/keepalived" "$FAKE_ROOT/etc/sysctl.d" "$FAKE_ROOT/sys/class/net" "$FAKE_ROOT/usr/local/bin" "$FAKE_ROOT/etc/systemd/system" "$FAKE_ROOT/etc/profile.d"
  : >"$FAKE_ROOT/sys/class/net/eth0"; : >"$FAKE_ROOT/sys/class/net/lo"
}
# 标准输入给空的：引擎执行节点脚本时就是这样
run() { bash "$AGENT" "$@" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
no_secret_in() { local f=$1 p; for p in $PWS; do if grep -qF -- "$p" "$f"; then return 1; fi; done; return 0; }
# 装一个假的 MySQL Shell：记下命令行，把收到的脚本留一份，并记下脚本文件当时的权限
fake_mysqlsh() {
  mkdir -p "$FAKE_ROOT/usr/local/mysql-shell/bin"
  cat >"$FAKE_ROOT/usr/local/mysql-shell/bin/mysqlsh" <<'EOF'
#!/bin/bash
echo "mysqlsh $*" >>"$FAKE_LOG"
f="${@: -1}"
cp "$f" "$FAKE_STATE/job.js"
{ stat -f %Lp "$f" 2>/dev/null || stat -c %a "$f"; } >"$FAKE_STATE/job.perm"
dirname "$f" >"$FAKE_STATE/job.dir"
echo "（假的 MySQL Shell 输出）"
exit "${FAKE_SH_RC:-0}"
EOF
  chmod +x "$FAKE_ROOT/usr/local/mysql-shell/bin/mysqlsh"
}
tmp_left() { ls -d /tmp/mysql-cluster.* 2>/dev/null | wc -l | tr -d ' '; }
TMP_BEFORE=$(tmp_left)

echo "== 服务器清单和参数的校验 =="
base_env
expect "3 台各一个实例 + 2 台 Router" 0 "校验通过：数据库实例 3 个（3 台服务器），Router 2 台，VIP 未配置；初始主节点 10.0.0.11:3306" run validate
expect "实例端口不填就是 3306；同机多实例用逗号" 0 "数据库实例 4 个（2 台服务器）" with "QIMEN_NODES=$H1 22 db -
$H2 22 db 3306,3307,3308" 'run validate'
expect "所有实例在同一台：提醒防不了机器故障" 0 "只能防实例故障，不能防机器故障" with "QIMEN_NODES=$H1 22 db 3306,3307,3308" 'run validate'
expect "一台机器占了一半实例：提醒" 0 "这台机器宕机会导致集群失去多数派" with "QIMEN_NODES=$H1 22 db 3306,3307
$H2 22 db -
$H3 22 db -" 'run validate'
expect "只有 Router 角色的服务器也认" 0 "Router 1 台" with "QIMEN_NODES=$H1 22 db -
$H2 22 db -
$H3 22 db -
10.0.0.21 22 router -" 'run validate'
expect "少于 3 个实例：拒绝" 1 "至少需要 3 个实例" with "QIMEN_NODES=$H1 22 db -
$H2 22 db -" 'run validate'
expect "少于 3 个实例：明确允许后可以" 0 "数据库实例 2 个" with ALLOW_SMALL_CLUSTER=true "QIMEN_NODES=$H1 22 db -
$H2 22 db -" 'run validate'
expect "超过 9 个实例" 1 "组复制最多 9 个成员" with "QIMEN_NODES=$H1 22 db 3301,3302,3303,3304,3305
$H2 22 db 3301,3302,3303,3304,3305" 'run validate'
expect "实例端口写法不对" 1 "「实例端口」写法不对：33o6" with "QIMEN_NODES=$H1 22 db 33o6" 'run validate'
expect "实例端口里有空格" 1 "不能有空格" with "QIMEN_NODES=$H1 22 db 3306 3307" 'run validate'
expect "端口超范围（管理端口 = 端口 + 20000 会越界）" 1 "端口需在 1025-35535 之间" with "QIMEN_NODES=$H1 22 db 40000
$H2 22 db -
$H3 22 db -" 'run validate'
expect "实例端口撞上 Router 的端口" 1 "与 Router 端口" with "QIMEN_NODES=$H1 22 db 6446
$H2 22 db -
$H3 22 db -" 'run validate'
expect "同一台上端口重复" 1 "重复" with "QIMEN_NODES=$H1 22 db 3306,3306
$H2 22 db -
$H3 22 db -" 'run validate'
expect "地址不是 IP" 1 "格式应为 IP:端口" with "QIMEN_NODES=db-a 22 db -
$H2 22 db -
$H3 22 db -" 'run validate'
expect "没有数据库服务器" 1 "至少要有一台数据库服务器" with "QIMEN_NODES=$H1 22 router -" 'run validate'
expect "配了 VIP 但只有 1 台 Router" 1 "配置 VIP 至少需要 2 台 Router 服务器" with VIP=10.0.0.100 "QIMEN_NODES=$H1 22 db,router -
$H2 22 db -
$H3 22 db -" 'run validate'
expect "填了业务账号没填业务库" 1 "APP_DB 也必须设置" with APP_USER=shop 'run validate'
expect "密码里有不允许的字符" 1 "ROOT_PASSWORD 长度需 6-64" with 'ROOT_PASSWORD=bad pass"1234' 'run validate'
expect "别的动作遇到错误的清单也拒绝（不只在第一步查）" 1 "至少需要 3 个实例" with "QIMEN_NODES=$H1 22 db -" 'run access'
out=$(run access 2>&1); printf '%s' "$out" | grep -q 'WARN' && bad "别的动作不该重复打印校验时的提醒" || ok "别的动作不重复打印校验的提醒"
expect "不认识的动作" 1 "未知动作: nope" run nope
expect "不是由引擎执行（没有本机地址）" 1 "缺少 QIMEN_NODE_HOST" bash -c 'unset QIMEN_NODE_HOST; bash "$0" validate </dev/null' "$AGENT"

echo "== 预检查 =="
base_env
expect "干净的服务器通过" 0 "预检查通过" run precheck
out=$(run precheck 2>&1)
printf '%s' "$out" | grep -qE '^(EPOCH|HOSTNAME|ARCH|GLIBC)=' && bad "给程序看的那几行不该出现在输出里" || ok "输出里没有给程序看的 EPOCH= / GLIBC= 那几行"
printf '%s' "$out" | grep -q '硬件: CPU 16 核，内存 65536 MB' && ok "报出硬件" || bad "没有报出硬件"
expect "实例端口被别的程序占用" 1 "端口 3306 已被占用" with FAKE_BUSY=3306 'run precheck'
expect "管理端口（端口 + 20000）被占用也算" 1 "端口 23306 已被占用" with FAKE_BUSY=23306 'run precheck'
expect "Router 端口被占用（本机是 Router）" 1 "Router 端口 6446 已被占用" with FAKE_BUSY=6446 'run precheck'
as $H3
expect "本机不是 Router 时不查 Router 端口" 0 "预检查通过" with FAKE_BUSY=6446 'run precheck'
as $H1; : >"$FAKE_STATE/$H1.active.mysqld@3306"
expect "端口是本工具装的实例在用：不算占用（重复安装）" 0 "实例 3306 已由本工具部署并在运行" with FAKE_BUSY=3306 'run precheck'
rm -f "$FAKE_STATE/$H1.active.mysqld@3306"
expect "和运行 Qimen 的电脑时间差太多：提醒" 0 "时间相差约" with QIMEN_NOW=1000000000 'run precheck'
out=$(run precheck 2>&1); printf '%s' "$out" | grep -q '时间相差' && bad "时间一致时不该提醒" || ok "时间一致时不提醒"
expect "配了 VIP、网卡名写错：预检查就拦住" 1 "网卡 bond9 不存在（本机网卡：eth0 lo）" with VIP=10.0.0.100 VIP_IFACE=bond9 'run precheck'
printf '# managed-by: clickhouse-cluster/ck\n' >"$FAKE_ROOT/etc/keepalived/keepalived.conf"
expect "配了 VIP、本机的 keepalived 已被别的集群占用：预检查就拦住" 1 "已被 clickhouse-cluster/ck 使用" with VIP=10.0.0.100 'run precheck'
expect "不支持的 CPU 架构" 1 "不支持的 CPU 架构: riscv64" with FAKE_ARCH=riscv64 'run precheck'
expect "端口被占着：说出占用者是谁" 1 "端口 3306 已被占用（占用者：nginx）" with FAKE_BUSY=3306 'run precheck'
mkdir -p "$DATA_ROOT"; : >"$DATA_ROOT/other.db"
expect "数据目录里有别的东西、又没有这套部署的实例目录：拦住" 1 "数据目录 $DATA_ROOT 里已经有别的东西（other.db），不是这套部署放的" run precheck
rm -f "$DATA_ROOT/other.db"; mkdir -p "$DATA_ROOT/3306"; : >"$DATA_ROOT/3306/my.cnf"
expect "数据目录里只有按端口命名的实例目录（之前装过）：放行" 0 "预检查通过" run precheck

echo "== 系统准备：保留端口 =="
base_env
RP="$FAKE_ROOT/etc/sysctl.d/99-zz-reserved-ports.conf"
printf '# 别的工具写的\nnet.ipv4.ip_local_reserved_ports = 1883,4370\n' >"$RP"
echo "1883,4370,7000" >"$FAKE_ROOT/kernel_reserved_ports"
expect "数据库 + Router 的服务器" 0 "跳过 THP / limits / IO 调度器调优" with QIMEN_ALLOW_NONROOT=1 'run prepare'
val=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RP")
[ "$val" = "1883,23306,3306,33306,4370,6446-6450,7000,8443" ] && ok "实例端口、管理端口、X 端口、Router 端口都保留了；文件里别人的 1883 / 4370、内核里已有的 7000 都还在（${val}）" || bad "保留端口不对：$val"
as $H3
expect "只有数据库的服务器" 0 "" with QIMEN_ALLOW_NONROOT=1 'run prepare'
[ "$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$FAKE_ROOT/etc/sysctl.d/99-zz-reserved-ports.conf")" = "23306,3306,33306" ] && ok "没有 Router 的服务器不保留 Router 端口" || bad "只有数据库的服务器保留端口不对"
as $H1
cat >"$BIN/id.nonroot" <<'EOF'
#!/bin/bash
if [ "${1:-}" = -u ]; then echo 1000; exit 0; fi
exec /usr/bin/id "$@"
EOF
chmod +x "$BIN/id.nonroot"; mkdir -p "$TMP/bin-nonroot"; cp "$BIN/id.nonroot" "$TMP/bin-nonroot/id"
expect "不是 root：拒绝改系统" 1 "需要 root 权限" with "PATH=$TMP/bin-nonroot:$PATH" 'run prepare'

echo "== 准备安装包 =="
base_env; export QIMEN_ALLOW_NONROOT=1
expect "在线：本机下载 Server、Shell、Router 三个包" 0 "已下载 mysql-router-8.4.6-linux-glibc2.28-x86_64.tar.xz" run fetch
ls "$OPT_DIR/packages" | tr '\n' ' ' | grep -q 'mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz mysql-router-8.4.6-linux-glibc2.28-x86_64.tar.xz mysql-shell-8.4.6-linux-glibc2.28-x86-64bit.tar.gz' \
  && ok "包名按本机的架构和 glibc 拼出来，放在 <软件目录>/packages" || bad "下载的包不对：$(ls "$OPT_DIR/packages" | tr '\n' ' ')"
grep -q '^curl https://cdn.mysql.com/Downloads/MySQL-8.4/mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz$' "$FAKE_LOG" && grep -q '^curl https://cdn.mysql.com/Downloads/MySQL-Shell/' "$FAKE_LOG" && grep -q '^curl https://cdn.mysql.com/Downloads/MySQL-Router/' "$FAKE_LOG" \
  && ok "下载地址的目录按产品分（MySQL-8.4 / MySQL-Shell / MySQL-Router）" || bad "下载地址不对"
: >"$FAKE_LOG"
expect "再执行一次：已有的不再下载" 0 "本机已有 mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz" run fetch
grep -q '^curl' "$FAKE_LOG" && bad "已有安装包时不该再下载" || ok "没有再发起下载"
base_env; export QIMEN_ALLOW_NONROOT=1; as $H3
expect "只有数据库的服务器不下载 Router" 0 "" run fetch
ls "$OPT_DIR/packages" | grep -q router && bad "不是 Router 的服务器下载了 Router" || ok "只下载了 Server 和 Shell"
base_env; export QIMEN_ALLOW_NONROOT=1
expect "ARM 服务器：包名换成 aarch64 / arm-64bit" 0 "已下载 mysql-shell-8.4.6-linux-glibc2.28-arm-64bit.tar.gz" with FAKE_ARCH=aarch64 'run fetch'
base_env; export QIMEN_ALLOW_NONROOT=1
expect "镜像下载不到：接着试官方 CDN 和官方归档" 0 "已下载" with MYSQL_MIRROR=https://mirror.corp.example/mysql "FAKE_DL_FAIL=mirror.corp.example cdn.mysql.com" 'run fetch'
grep -q '^curl https://mirror.corp.example/mysql/MySQL-8.4/' "$FAKE_LOG" && grep -q '^curl https://cdn.mysql.com/Downloads/MySQL-8.4/' "$FAKE_LOG" && grep -q '^curl https://downloads.mysql.com/archives/get/p/23/file/mysql-8.4.6-' "$FAKE_LOG" \
  && ok "顺序：镜像 → 官方 CDN → 官方归档" || bad "下载源的顺序不对"
base_env; export QIMEN_ALLOW_NONROOT=1
expect "全都下载不到：失败" 1 "无法下载" with "FAKE_DL_FAIL=cdn.mysql.com downloads.mysql.com" 'run fetch'
expect "下载到的不是压缩包（比如被网关换成了网页）：不当成安装包" 1 "无法下载" with FAKE_DL_GARBAGE=1 'run fetch'
[ -z "$(ls "$OPT_DIR/packages" 2>/dev/null)" ] && ok "没有留下不完整的文件" || bad "留下了坏文件：$(ls "$OPT_DIR/packages")"
: >"$FAKE_LOG"
expect "离线模式、本机没有包：说明要放哪个文件" 1 "离线模式：这台服务器上没有安装包 $OPT_DIR/packages/mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz" with INSTALL_MODE=offline 'run fetch'
grep -q '^curl' "$FAKE_LOG" && bad "离线模式不该联网" || ok "离线模式没有联网"
mkdir -p "$OPT_DIR/packages"; for f in mysql-8.4.6-linux-glibc2.28-x86_64.tar.xz mysql-shell-8.4.6-linux-glibc2.28-x86-64bit.tar.gz mysql-router-8.4.6-linux-glibc2.28-x86_64.tar.xz; do cp "$FAKE_TARBALL" "$OPT_DIR/packages/$f"; done
expect "离线模式、包已经放好" 0 "本机已有 mysql-router-8.4.6-linux-glibc2.28-x86_64.tar.xz" with INSTALL_MODE=offline 'run fetch'

echo "== 调用 MySQL Shell =="
base_env; fake_mysqlsh
expect "建集群" 0 "（假的 MySQL Shell 输出）" run init
grep -q '^mysqlsh --no-wizard --js --file /tmp/mysql-cluster\.[A-Za-z0-9]*/job\.js$' "$FAKE_LOG" && ok "脚本经文件交给 MySQL Shell" || bad "调用方式不对：$(grep '^mysqlsh' "$FAKE_LOG")"
no_secret_in "$FAKE_LOG" && ok "密码没有出现在命令行上" || bad "密码出现在了命令行上"
[ "$(cat "$FAKE_STATE/job.perm")" = 600 ] && ok "脚本文件（里面有密码）权限是 600" || bad "脚本文件权限是 $(cat "$FAKE_STATE/job.perm")"
[ ! -e "$(cat "$FAKE_STATE/job.dir")" ] && ok "执行完临时目录已删掉（脚本不留在服务器上）" || bad "临时目录没有删掉"
grep -q 'nodes: \[{host: "10.0.0.11", port: 3306}, {host: "10.0.0.12", port: 3306}, {host: "10.0.0.13", port: 3306}\]' "$FAKE_STATE/job.js" && grep -q 'dba.createCluster' "$FAKE_STATE/job.js" && ok "脚本里是这个部署的实例列表" || bad "脚本内容不对"
grep -qF "ALTER USER 'root'@'localhost' \" + authBy + \" '$ROOT_PASSWORD'" "$FAKE_STATE/job.js" && grep -q "if (\"%\" !== \"localhost\")" "$FAKE_STATE/job.js" && grep -q "CREATE USER IF NOT EXISTS 'root'@'%' \" + authBy" "$FAKE_STATE/job.js" && grep -q 'mysql_native_password' "$FAKE_STATE/job.js" && ok "脚本里：root 允许从 % 登录，插件可用时用 mysql_native_password" || bad "脚本里没有 root 的远程登录 / 老认证方式"
expect "root 只能本机登录（ROOT_HOST=localhost）：脚本里不建 root@'%'" 0 "" with ROOT_HOST=localhost 'run init'
grep -q "'root'@'%'" "$FAKE_STATE/job.js" && bad "ROOT_HOST=localhost 时不该有 root@'%'" || ok "ROOT_HOST=localhost：脚本里只有 root@localhost"
expect "收紧到内网段：脚本里是这个网段" 0 "" with ROOT_HOST=10.0.0.% 'run init'
grep -q "if (\"10.0.0.%\" !== \"localhost\")" "$FAKE_STATE/job.js" && grep -q "CREATE USER IF NOT EXISTS 'root'@'10.0.0.%'" "$FAKE_STATE/job.js" && ok "ROOT_HOST=10.0.0.% 进了脚本" || bad "ROOT_HOST 没有进脚本"
expect "MySQL Shell 失败：如实失败" 1 "集群初始化失败" with FAKE_SH_RC=1 'run init'
[ ! -e "$(cat "$FAKE_STATE/job.dir")" ] && ok "失败时临时目录也删掉了" || bad "失败时临时目录留下了"
expect "偶数个实例：建完提醒凑成奇数" 0 "建议再加一个实例凑成奇数" with "QIMEN_NODES=$H1 22 db 3306,3307
$H2 22 db -
$H3 22 db -" 'run init'
expect "状态" 0 "（假的 MySQL Shell 输出）" run status
grep -q 'c.listRouters()' "$FAKE_STATE/job.js" && ok "状态脚本" || bad "状态脚本不对"
expect "状态取不到：失败" 1 "获取集群状态失败" with FAKE_SH_RC=1 'run status'
rm -rf "$FAKE_ROOT/usr/local/mysql-shell"
expect "本机没装 MySQL Shell：说明原因" 1 "本机没有安装 MySQL Shell（先执行「安装 / 扩容」）" run status

echo "== 切主 / 移除 / 整体恢复 =="
base_env; fake_mysqlsh
expect "切主" 0 "" with TARGET=10.0.0.12:3306 'run switchover'
grep -q 'c.setPrimaryInstance(conn(parseAddr("10.0.0.12:3306")))' "$FAKE_STATE/job.js" && ok "切到填的那个实例" || bad "切主脚本不对"
: >"$FAKE_LOG"
expect "切主：填的实例不在这个部署里" 1 "不在这个部署的数据库实例里" with TARGET=10.0.0.19:3306 'run switchover'
expect "切主：没填" 1 "格式是 IP:端口" run switchover
expect "切主：格式不对" 1 "格式是 IP:端口" with 'TARGET=10.0.0.12' 'run switchover'
expect "切主：想夹带别的内容" 1 "格式是 IP:端口" with 'TARGET=10.0.0.12:3306"));dba.dropMetadataSchema();//' 'run switchover'
grep -q '^mysqlsh' "$FAKE_LOG" && bad "参数不对时不该调用 MySQL Shell" || ok "参数不对时没有调用 MySQL Shell"
expect "移除实例" 0 "" with TARGET=10.0.0.13:3306 'run remove'
grep -q 'c.removeInstance(conn(parseAddr("10.0.0.13:3306")), {force: false});' "$FAKE_STATE/job.js" && ok "默认不强制" || bad "移除脚本不对"
expect "强制移除" 0 "" with TARGET=10.0.0.13:3306 FORCE=true 'run remove'
grep -q '{force: true}' "$FAKE_STATE/job.js" && ok "勾了强制" || bad "强制移除没有生效"
expect "移除失败：提示可以强制" 1 "可以勾选「强制移除」" with TARGET=10.0.0.13:3306 FAKE_SH_RC=1 'run remove'
: >"$FAKE_LOG"
expect "停掉被移除的实例：不在本机就跳过" 0 "不在本机，跳过" with TARGET=10.0.0.13:3306 'run stop-removed'
grep -q 'systemctl' "$FAKE_LOG" && bad "别的服务器不该动任何服务" || ok "别的服务器没有动任何服务"
as $H3
expect "停掉被移除的实例：在本机就停" 0 "实例 3306 已停止并取消开机自启" with TARGET=10.0.0.13:3306 QIMEN_ALLOW_NONROOT=1 'run stop-removed'
grep -q "^$H3 systemctl disable --now mysqld@3306$" "$FAKE_LOG" && ok "停的是那个端口的实例" || bad "没有停对实例"
expect "还在服务器清单里：提醒去掉，否则会被加回来" 0 "否则下次「安装 / 扩容」会把它加回集群" with TARGET=10.0.0.13:3306 QIMEN_ALLOW_NONROOT=1 'run stop-removed'
as $H1; fake_mysqlsh
expect "整体恢复（不指定）" 0 "" run recover
grep -q '^var primary = "";$' "$FAKE_STATE/job.js" && grep -q 'rebootClusterFromCompleteOutage' "$FAKE_STATE/job.js" && ok "不指定时由 MySQL Shell 判断" || bad "恢复脚本不对"
expect "整体恢复（指定实例）" 0 "" with TARGET=10.0.0.12:3306 'run recover'
grep -q '^var primary = "10.0.0.12:3306";$' "$FAKE_STATE/job.js" && ok "指定了以哪个实例为准" || bad "恢复脚本没有带上指定的实例"
expect "整体恢复：指定的实例不在部署里" 1 "不在这个部署的数据库实例里" with TARGET=10.0.0.19:3306 'run recover'

echo "== VIP =="
base_env; export VIP=10.0.0.100 QIMEN_ALLOW_NONROOT=1
expect "检查：可以部署" 0 "本机可以部署 VIP" run vip-check
expect "第一台 Router" 0 "keepalived 已启动" run vip
K1="$FAKE_ROOT/etc/keepalived/keepalived.conf"
as $H2
expect "第二台 Router" 0 "keepalived 已启动（BACKUP，优先级 90）" run vip
K2="$FAKE_ROOT/etc/keepalived/keepalived.conf"
[ "$(head -1 "$K1")" = '# managed-by: mysql-cluster/prod_cluster' ] && grep -q 'priority 100' "$K1" && grep -q 'priority 90' "$K2" && ok "归属标记在第一行；优先级按清单顺序 100 / 90" || bad "标记或优先级不对"
grep -q "unicast_src_ip $H1" "$K1" && grep -A1 unicast_peer "$K1" | grep -q "$H2" && grep -A1 unicast_peer "$K2" | grep -q "$H1" && ! grep -q "$H3" "$K1" && ok "对端是另一台 Router（不是 Router 的数据库服务器不算）" || bad "对端不对"
grep -q 'auth_pass Vrrp1234' "$K1" && grep -q '10.0.0.100/24 dev eth0' "$K1" && [ "$(perm "$K1")" = 600 ] && ok "口令、VIP、网卡正确，文件权限 600" || bad "keepalived.conf 内容或权限不对"
[ "$(perm "$(dirname "$K1")/check_mysqlrouter.sh")" = 700 ] && grep -q '/dev/tcp/127.0.0.1/6446' "$(dirname "$K1")/check_mysqlrouter.sh" && ok "健康检查脚本已写入（查 Router 的读写端口）" || bad "健康检查脚本不对"
as $H3
expect "不是 Router 的服务器不能部署 VIP" 1 "本机不是 Router 服务器" run vip
as $H2; printf '# managed-by: clickhouse-cluster/ck\nglobal_defs {\n}\n' >"$K2"; cp "$K2" "$TMP/ka.before"; : >"$FAKE_LOG"
expect "检查：keepalived 已被别的集群占用" 1 "已被 clickhouse-cluster/ck 使用" run vip-check
expect "硬要部署也拒绝" 1 "已被 clickhouse-cluster/ck 使用" run vip
cmp -s "$K2" "$TMP/ka.before" && ! grep -q 'restart keepalived' "$FAKE_LOG" && ok "别人的配置原样没动，也没有重启 keepalived" || bad "动了别人的 keepalived"
expect "没配 VIP 时这两个动作直接拒绝" 1 "没有配置 VIP" with VIP= 'run vip'

echo "== Router / VIP 状态、连接信息 =="
base_env
: >"$FAKE_STATE/$H1.active.mysqlrouter"
cat >"$BIN/systemctl" <<'EOF'
#!/bin/bash
echo "${FAKE_HOST:-local} systemctl $*" >>"$FAKE_LOG"
case " $* " in
  *" is-active "*)
    for a in "$@"; do unit=$a; done
    if [ -f "$FAKE_STATE/$FAKE_HOST.active.$unit" ]; then case " $* " in *" --quiet "*) ;; *) echo active ;; esac; exit 0; fi
    case " $* " in *" --quiet "*) ;; *) echo inactive ;; esac; exit 3 ;;
esac
exit 0
EOF
expect "Router 在运行" 0 "$H1        mysqlrouter: active" run router-status
as $H2
expect "Router 没在运行：如实显示，命令本身不失败" 0 "mysqlrouter: inactive" run router-status
as $H1
expect "连接信息：没有 VIP 时列出各台 Router" 0 "10.0.0.11,10.0.0.12（任选，或在应用连接串中配置多个） 端口 6446" run access
expect "连接信息：有 VIP 时给 VIP" 0 "10.0.0.100 端口 6446" with VIP=10.0.0.100 'run access'
expect "连接信息：没有 Router" 0 "<主节点> 端口 6446" with "QIMEN_NODES=$H1 22 db -
$H2 22 db -
$H3 22 db -" 'run access'
expect "连接信息：有业务账号时带上" 0 "业务账号                     shop → 库 shop_db" with APP_USER=shop APP_DB=shop_db 'run access'
expect "连接信息：root 默认别的电脑也能连" 0 "root                         来源 %（别的电脑也能用 root 连；密码在 Qimen 的部署页面上复制）" run access
expect "连接信息：root 收紧到本机" 0 "root                         只能在本机登录" with ROOT_HOST=localhost 'run access'
run access >"$TMP/access.txt" 2>&1; no_secret_in "$TMP/access.txt" && ok "连接信息里不带任何密码" || bad "连接信息里出现了密码"

echo "== 重新计算配置 =="
base_env; export QIMEN_ALLOW_NONROOT=1
expect "实例还没装：新配置写到 my.cnf.new" 0 "实例 3306 还没有安装" run reconfigure
N="$DATA_ROOT/3306/my.cnf.new"
[ -f "$N" ] && [ "$(perm "$N")" = 640 ] && grep -q '^server_id *= *11307$' "$N" && grep -q "^report_host *= *$H1$" "$N" && ok "my.cnf.new 权限 640，server_id 和 report_host 是本机的" || bad "my.cnf.new 不对"
cp "$N" "$DATA_ROOT/3306/my.cnf"
expect "和正在用的一致：不留 .new" 0 "和现在的参数一致，不用改" run reconfigure
[ ! -e "$N" ] && ok "my.cnf.new 已删掉" || bad "一致时不该留下 my.cnf.new"
cp "$DATA_ROOT/3306/my.cnf" "$TMP/mycnf.before"
expect "改了参数：新配置放旁边，正在用的不动" 0 "正在用的 $DATA_ROOT/3306/my.cnf 没有动" with MAX_CONNECTIONS=1234 'run reconfigure'
cmp -s "$DATA_ROOT/3306/my.cnf" "$TMP/mycnf.before" && grep -q '^max_connections *= *1234$' "$N" && ok "正在用的 my.cnf 没有被改，新值在 my.cnf.new 里" || bad "重新计算的结果不对"
expect "同机多实例：每个实例各算一份" 0 "实例 3307 还没有安装" with "QIMEN_NODES=$H1 22 db 3306,3307,3308
$H2 22 db -" 'run reconfigure'
as 10.0.0.21
expect "只有 Router 的服务器跳过" 0 "本机没有数据库实例，跳过" with "QIMEN_NODES=$THREE
10.0.0.21 22 router -" 'run reconfigure'

echo "== 预览配置 =="
base_env
out=$(with VIP=10.0.0.100 'run preview' 2>&1); rc=$?
[ $rc = 0 ] && printf '%s' "$out" | grep -q "^########## $H1:3306 的 my.cnf（本机 1 个实例）##########$" && printf '%s' "$out" | grep -q "^########## $H1 的 keepalived.conf ##########$" && ok "数据库 + Router 的服务器：my.cnf 和 keepalived.conf" || bad "预览不对（退出码 $rc）"
[ ! -e "$DATA_ROOT" ] && [ ! -s "$FAKE_ROOT/etc/keepalived/keepalived.conf" ] && ok "预览没有写任何文件" || bad "预览不该写文件"
as $H3
out=$(with VIP=10.0.0.100 'run preview' 2>&1); printf '%s' "$out" | grep -q 'keepalived.conf' && bad "不是 Router 的服务器不该有 keepalived.conf" || ok "不是 Router 的服务器只有 my.cnf"

echo "== 卸载 =="
base_env; export QIMEN_ALLOW_NONROOT=1
mkdir -p "$DATA_ROOT/3306/data" "$ROUTER_DIR" "$OPT_DIR/mysql-8.4.6-linux-glibc2.28-x86_64"; echo x >"$DATA_ROOT/3306/data/ibdata1"; echo "x" >"$DATA_ROOT/3306/my.cnf"
printf '# managed-by: mysql-cluster/prod_cluster\n' >"$FAKE_ROOT/etc/keepalived/keepalived.conf"
expect "默认保留数据" 0 "卸载完成" run uninstall
grep -q "^$H1 systemctl disable --now mysqld@3306$" "$FAKE_LOG" && grep -q "^$H1 systemctl disable --now mysqlrouter$" "$FAKE_LOG" && grep -q "^$H1 systemctl disable --now keepalived$" "$FAKE_LOG" && ok "停了实例、Router 和本集群的 keepalived" || bad "卸载停的服务不对"
[ -f "$DATA_ROOT/3306/data/ibdata1" ] && [ -d "$ROUTER_DIR" ] && [ -d "$OPT_DIR/mysql-8.4.6-linux-glibc2.28-x86_64" ] && ok "数据、Router 目录、软件都还在" || bad "默认卸载删了不该删的"
ls "$FAKE_ROOT/etc/keepalived/" | grep -q 'keepalived.conf.removed' && ok "本集群的 keepalived.conf 已移走" || bad "keepalived.conf 没有移走"
printf '# managed-by: clickhouse-cluster/ck\n' >"$FAKE_ROOT/etc/keepalived/keepalived.conf"; : >"$FAKE_LOG"
expect "勾选删除数据" 0 "实例 3306 已停止并删除数据" with PURGE=true 'run uninstall'
[ ! -e "$DATA_ROOT/3306" ] && [ ! -e "$ROUTER_DIR" ] && [ ! -e "$OPT_DIR/mysql-8.4.6-linux-glibc2.28-x86_64" ] && ok "数据、Router 目录、软件都删了" || bad "勾选删除数据后还有残留"
[ -f "$FAKE_ROOT/etc/keepalived/keepalived.conf" ] && ! grep -q 'disable --now keepalived' "$FAKE_LOG" && ok "别的集群的 keepalived 没有动" || bad "卸载动了别人的 keepalived"
as $H3; : >"$FAKE_LOG"
expect "不是 Router 的服务器" 0 "卸载完成" run uninstall
grep -q 'mysqlrouter' "$FAKE_LOG" && bad "不是 Router 的服务器不该去停 Router" || ok "没有去停 Router"
# 单节点改成 Docker 之后，清单里只有 db 这个角色；以前装的那一套带着 Router，「卸载旧的安装包版」要连它一起卸
: >"$FAKE_LOG"
expect "卸载旧的安装包版：清单里没有 Router 角色也照样卸 Router" 0 "卸载完成" with "QIMEN_NODES=$H1 22 db 3306" QIMEN_NODE_HOST=$H1 FAKE_HOST=$H1 "FAKE_ROOT=$TMP/roots/$H1" ALLOW_SMALL_CLUSTER=true 'run uninstall-legacy'
grep -q "systemctl disable --now mysqld@3306$" "$FAKE_LOG" && grep -q "systemctl disable --now mysqlrouter$" "$FAKE_LOG" && ok "实例和 Router 都停了" || bad "旧的安装包版没有卸干净"

echo "== 冒烟测试（集群）：成员都在线 + 主节点上写入、读回、删掉 =="
# 假的 mysql 客户端（带状态）：成员表读 $FAKE_STATE/members；临时库在不在记在 $FAKE_STATE/smoke-db。
# 记下每次是拿哪个配置文件（= 哪个账号、连哪台）来的，以及那个文件当时的权限。
smoke_env() {
  base_env
  mkdir -p "$BASE_DIR/bin" "$FAKE_ROOT/root/.mysql-cluster"
  : >"$FAKE_ROOT/root/.mysql-cluster/3306.cnf"
  cat >"$BASE_DIR/bin/mysql" <<'EOS'
#!/bin/bash
cnf=""; for a in "$@"; do case "$a" in --defaults-extra-file=*) cnf=${a#--defaults-extra-file=} ;; esac; done
sql=$(cat)
who=local-root
if grep -q '^host = ' "$cnf" 2>/dev/null; then
  who="$(sed -n 's/^user = //p' "$cnf")@$(sed -n 's/^host = //p' "$cnf"):$(sed -n 's/^port = //p' "$cnf")"
  { stat -f %Lp "$cnf" 2>/dev/null || stat -c %a "$cnf"; } >"$FAKE_STATE/smoke-cnf.perm"
  cp "$cnf" "$FAKE_STATE/smoke-cnf.copy"; echo "$cnf" >"$FAKE_STATE/smoke-cnf.path"
  [ -z "${FAKE_REMOTE_DOWN:-}" ] || { echo "ERROR 2003 (HY000): Can't connect to MySQL server on '10.0.0.12:3306' (111)" >&2; exit 1; }
fi
# -e 里带的 SQL
for a in "$@"; do case "$a" in SELECT*|ALTER*|CREATE*|DROP*) sql=$a ;; esac; done
# 记的是「命令行上有什么」：从标准输入送进来的 SQL 里的密码不算在命令行上（记的时候遮掉）；写在 -e 里的原样记
echo "mysql[$who] $* :: $(printf '%s' "$sql" | head -1 | sed -e "s/IDENTIFIED WITH mysql_native_password BY '[^']*'/IDENTIFIED WITH mysql_native_password BY '<stdin>'/" -e "s/IDENTIFIED BY '[^']*'/IDENTIFIED BY '<stdin>'/")" >>"$FAKE_LOG"
printf '%s\n' "$sql" >>"$FAKE_STATE/sql-smoke"
# 有密码状态时（改密码的用例）：和真 MySQL 一样核对登录
if [ -f "$FAKE_STATE/rootpw" ]; then
  ou=$(sed -n 's/^user = //p' "$cnf" 2>/dev/null); opw=$(sed -n 's/^password = "\(.*\)"$/\1/p' "$cnf" 2>/dev/null)
  [ -n "$ou" ] || ou=root
  [ -z "${FAKE_MYSQL_DOWN:-}" ] || { echo "ERROR 2002 (HY000): Can't connect to local MySQL server through socket" >&2; exit 1; }
  if [ -f "$FAKE_STATE/alter-done" ] && [ ! -f "$FAKE_STATE/once" ] && [ -n "${FAKE_LOGIN_FAIL_AFTER_ALTER:-}" ]; then
    : >"$FAKE_STATE/once"; echo "ERROR 1045 (28000): Access denied for user '$ou'@'127.0.0.1' (using password: YES)" >&2; exit 1
  fi
  if [ "$ou" = root ]; then
    [ "$opw" = "$(cat "$FAKE_STATE/rootpw")" ] || { echo "ERROR 1045 (28000): Access denied for user 'root'@'localhost' (using password: YES)" >&2; exit 1; }
  else
    [ -f "$FAKE_STATE/acct-$ou" ] && [ "$opw" = "$(cat "$FAKE_STATE/acct-$ou")" ] || { echo "ERROR 1045 (28000): Access denied for user '$ou'@'127.0.0.1' (using password: YES)" >&2; exit 1; }
  fi
fi
case "$sql" in
  *"information_schema.PLUGINS"*)
    if [ -n "${FAKE_NATIVE_OFF:-}" ]; then echo 0; else echo 1; fi; exit 0 ;;
  *"SELECT COUNT(*) FROM mysql.user WHERE user"*)
    u=$(printf '%s' "$sql" | sed -n "s/^SELECT COUNT(\*) FROM mysql.user WHERE user = '\([^']*\)'.*/\1/p" | head -1)
    if [ -f "$FAKE_STATE/acct-$u" ]; then echo 1; else echo 0; fi; exit 0 ;;
  *authentication_string*)
    u=$(printf '%s' "$sql" | sed -n "s/^SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '\([^']*\)'.*/\1/p" | head -1)
    [ -f "$FAKE_STATE/acct-$u" ] && echo "hash-$(cat "$FAKE_STATE/acct-$u")"; exit 0 ;;
  *"ALTER USER 'root'@'localhost' IDENTIFIED"*)
    printf '%s\n' "$sql" | sed -n "s/^ALTER USER 'root'@'localhost' IDENTIFIED.* BY '\(.*\)';$/\1/p" | head -1 | tr -d '\n' >"$FAKE_STATE/rootpw"
    printf '%s\n' "$sql" | grep -q 'IDENTIFIED WITH mysql_native_password BY' && : >"$FAKE_STATE/auth-native"
    printf '%s\n' "$sql" | sed -n "s/^ALTER USER 'root'@'\([^']*\)'.*/\1/p" >>"$FAKE_STATE/root-hosts"
    printf '%s\n' "$sql" | grep -q "^GRANT ALL PRIVILEGES ON \*\.\* TO 'root'@'" && : >"$FAKE_STATE/root-grant"
    : >"$FAKE_STATE/alter-done"; exit 0 ;;
  *"CREATE USER"*)
    [ -z "${FAKE_CREATE_FAIL:-}" ] || { echo "ERROR 1396 (HY000): Operation CREATE USER failed" >&2; exit 1; }
    u=$(printf '%s' "$sql" | sed -E -n "s/^CREATE USER (IF NOT EXISTS )?'([^']*)'@.*/\2/p" | head -1)
    p=$(printf '%s' "$sql" | sed -n "s/^CREATE USER .* BY '\([^']*\)';$/\1/p" | head -1)
    printf '%s' "$p" >"$FAKE_STATE/acct-$u"; : >"$FAKE_STATE/alter-done"; exit 0 ;;
  *"ALTER USER '"*" BY"*)
    u=$(printf '%s' "$sql" | sed -n "s/^ALTER USER '\([^']*\)'@.*/\1/p" | head -1)
    p=$(printf '%s' "$sql" | sed -n "s/^ALTER USER .* BY '\([^']*\)';$/\1/p" | head -1)
    [ -f "$FAKE_STATE/acct-$u" ] || { echo "ERROR 1396 (HY000): Operation ALTER USER failed" >&2; exit 1; }
    printf '%s' "$p" >"$FAKE_STATE/acct-$u"; : >"$FAKE_STATE/alter-done"; exit 0 ;;
  *"DROP USER"*)
    u=$(printf '%s' "$sql" | sed -n "s/^DROP USER '\([^']*\)'@.*/\1/p" | head -1)
    rm -f "$FAKE_STATE/acct-$u"; exit 0 ;;
esac
case "$sql" in
  *replication_group_members*)
    [ -z "${FAKE_MYSQL_DOWN:-}" ] || { echo "ERROR 2002 (HY000): Can't connect to local MySQL server through socket" >&2; exit 1; }
    cat "$FAKE_STATE/members" 2>/dev/null; exit 0 ;;
esac
db=$(printf '%s' "$sql" | grep -o 'qimen_smoke_[0-9_]*' | head -1)
case "$sql" in
  *"CREATE DATABASE"*)
    [ -z "${FAKE_SMOKE_WRITE_FAIL:-}" ] || { echo "ERROR 1290 (HY000): The MySQL server is running with the --super-read-only option so it cannot execute this statement" >&2; exit 1; }
    echo "$db $who" >"$FAKE_STATE/smoke-db"; exit 0 ;;
  *GROUP_CONCAT*)
    [ -f "$FAKE_STATE/smoke-db" ] || { echo "ERROR 1146 (42S02): Table doesn't exist" >&2; exit 1; }
    if [ -n "${FAKE_SMOKE_WRONG:-}" ]; then printf '2\t3\tqimen-smoke-a,qimen-smoke-b\n'; else printf '3\t6\tqimen-smoke-a,qimen-smoke-b,qimen-smoke-c\n'; fi; exit 0 ;;
  *"DROP DATABASE"*)
    [ -z "${FAKE_SMOKE_DROP_FAIL:-}" ] || { echo "ERROR 1010 (HY000): Error dropping database" >&2; exit 1; }
    rm -f "$FAKE_STATE/smoke-db"; exit 0 ;;
  *information_schema.schemata*) if [ -f "$FAKE_STATE/smoke-db" ]; then echo 1; else echo 0; fi; exit 0 ;;
esac
exit 0
EOS
  chmod +x "$BASE_DIR/bin/mysql"
  unset FAKE_MYSQL_DOWN FAKE_REMOTE_DOWN FAKE_SMOKE_WRITE_FAIL FAKE_SMOKE_WRONG FAKE_SMOKE_DROP_FAIL
  unset FAKE_CREATE_FAIL FAKE_LOGIN_FAIL_AFTER_ALTER ACCOUNT NEW_PASSWORD
  members "$H1 3306 ONLINE PRIMARY" "$H2 3306 ONLINE SECONDARY" "$H3 3306 ONLINE SECONDARY"
}
members() { local m; : >"$FAKE_STATE/members"; for m in "$@"; do printf '%s\n' "$m" | tr ' ' '\t' >>"$FAKE_STATE/members"; done; }
smoke_env
out=$(run smoke 2>&1); rc=$?
check "主节点在本机：成员都在线，写入、读回、删掉" [ $rc = 0 ]
printf '%s' "$out" | grep -q "成员 3/3 在线，在本机的主节点 10.0.0.11:3306上建临时库、写入 3 行、读回一致，临时库已删除" && ok "说清在哪台上做了什么" || bad "冒烟测试的输出不对：$(printf '%s' "$out" | tail -3)"
[ ! -e "$FAKE_STATE/smoke-db" ] && ok "临时库删掉了" || bad "临时库没删"
grep -q '^mysql\[local-root\] .*CREATE DATABASE `qimen_smoke_[0-9]*_[0-9]*`;' "$FAKE_LOG" && ! grep -q '^mysql\[clusteradmin@' "$FAKE_LOG" && ok "主节点在本机：走本机的 root（socket），没有连别的服务器" || bad "主节点在本机时的连接方式不对"
grep -v 'qimen_smoke_' "$FAKE_STATE/sql-smoke" | grep -qi 'drop\|delete\|truncate' && bad "冒烟测试里有不针对临时库的删除语句" || ok "只动自己建的临时库"
no_secret_in "$FAKE_LOG" && ! printf '%s' "$out" | grep -qF -e "$ROOT_PASSWORD" -e "$CLUSTER_ADMIN_PASSWORD" && ok "密码不在命令行上，也不在输出里" || bad "密码出现在命令行或输出里"
# 主节点切到了别的服务器上
smoke_env; members "$H1 3306 ONLINE SECONDARY" "$H2 3306 ONLINE PRIMARY" "$H3 3306 ONLINE SECONDARY"
out=$(run smoke 2>&1); rc=$?
check "主节点不在本机：用集群管理账号连过去做" [ $rc = 0 ]
printf '%s' "$out" | grep -q "主节点 10.0.0.12:3306（不在本机，用集群管理账号 clusteradmin 连过去）" && ok "如实说明主节点不在本机、是怎么连的" || bad "没有说明主节点不在本机：$(printf '%s' "$out" | tail -3)"
grep -q '^mysql\[clusteradmin@10.0.0.12:3306\] .*CREATE DATABASE' "$FAKE_LOG" && ok "写入发到了主节点 10.0.0.12:3306" || bad "写入没有发到主节点"
[ "$(cat "$FAKE_STATE/smoke-cnf.perm")" = 600 ] && grep -qF "password = \"$CLUSTER_ADMIN_PASSWORD\"" "$FAKE_STATE/smoke-cnf.copy" && grep -q '^protocol = tcp$' "$FAKE_STATE/smoke-cnf.copy" && ok "账号密码在一个 600 的临时配置文件里交给 mysql" || bad "临时配置文件不对（权限 $(cat "$FAKE_STATE/smoke-cnf.perm")）"
[ ! -e "$(cat "$FAKE_STATE/smoke-cnf.path")" ] && ok "脚本结束后那个带密码的临时文件删掉了" || bad "带密码的临时文件留下了：$(cat "$FAKE_STATE/smoke-cnf.path")"
no_secret_in "$FAKE_LOG" && ! printf '%s' "$out" | grep -qF "$CLUSTER_ADMIN_PASSWORD" && ok "集群管理账号的密码不在命令行上，也不在输出里" || bad "集群管理账号的密码漏出来了"
expect "主节点不在本机又连不过去：失败并说明" 1 "写不进去（在主节点 10.0.0.12:3306" with FAKE_REMOTE_DOWN=1 'run smoke'
# 各种不该做写入的情况
smoke_env; members "$H1 3306 ONLINE PRIMARY" "$H2 3306 RECOVERING SECONDARY" "$H3 3306 ONLINE SECONDARY"
: >"$FAKE_LOG"
expect "有成员不在线：不做写入测试，指出是哪个" 1 "有成员不在线：10.0.0.12:3306（RECOVERING）" run smoke
grep -q 'CREATE DATABASE' "$FAKE_LOG" && bad "有成员不在线还是做了写入" || ok "没有写入"
smoke_env; members "$H1 3306 ONLINE SECONDARY" "$H2 3306 ONLINE SECONDARY"
expect "没有主节点" 1 "集群现在没有主节点" run smoke
smoke_env; : >"$FAKE_STATE/members"
expect "实例还没加入集群（成员表是空的）" 1 "还没有加入集群" run smoke
smoke_env
expect "本机的实例连不上" 1 "连不上本机的实例 3306" with FAKE_MYSQL_DOWN=1 'run smoke'
expect "写不进去：说清原因" 1 "写不进去（在本机的主节点 10.0.0.11:3306上建临时库 / 建表 / 插入失败）" with FAKE_SMOKE_WRITE_FAIL=1 'run smoke'
expect "读回来的不一样：失败" 1 "读回来的和写进去的不一样" with FAKE_SMOKE_WRONG=1 'run smoke'
[ ! -e "$FAKE_STATE/smoke-db" ] && ok "读回来不一样时也把临时库删掉了" || bad "失败时留下了临时库"
expect "临时库删不掉：算通过，但让用户手工删" 0 "请手工删：DROP DATABASE qimen_smoke_" with FAKE_SMOKE_DROP_FAIL=1 'run smoke'
smoke_env; members "$H1 3306 ONLINE PRIMARY" "$H2 3306 ONLINE SECONDARY"
expect "成员数和清单对不上：提醒，照常测" 0 "集群里有 2 个成员，这个部署的清单里是 3 个实例" run smoke
smoke_env; rm -f "$BASE_DIR/bin/mysql"
expect "还没安装 MySQL" 1 "本机没有安装 MySQL" run smoke
smoke_env; rm -f "$FAKE_ROOT/root/.mysql-cluster/3306.cnf"
expect "实例还没安装" 1 "实例 3306 还没有安装" run smoke
smk=$(awk '/^\[\[step\]\]/{on=0} /^id = "smoke"/{on=1} on' "$PACK/pack.toml" | awk '/^\[\[command\]\]/{exit} {print}')
printf '%s' "$smk" | grep -q '^single = true$' && printf '%s' "$smk" | grep -q '^on = \["db"\]$' && printf '%s' "$smk" | grep -q '^layouts = \["local", "cluster"\]$' && ok "清单：只在第一台数据库服务器上做，单节点不走这一步" || bad "清单里的 smoke 步骤不对"

echo "== 内存上限（MEM_LIMIT_MB）：集群只用它算 my.cnf，没有容器上限 =="
base_env
out=$(run preview 2>&1)
printf '%s' "$out" | grep -q '^innodb_buffer_pool_size = 45056M$' && ok "没填：照旧按服务器内存算（64GB 的 75% 左右）" || bad "没填时的缓冲池不对：$(printf '%s' "$out" | grep innodb_buffer_pool_size)"
expect "填 2048（没填「每个实例可用内存」）：按它算" 0 "innodb_buffer_pool_size = 1024M" with MEM_LIMIT_MB=2048 'run preview'
expect "填了「每个实例可用内存」：以它为准" 0 "innodb_buffer_pool_size = 1024M" with MEM_LIMIT_MB=4096 INSTANCE_MEM_MB=2048 'run preview'
expect "给得太小（MySQL 本身都不够）：拒绝并说明" 1 "至少要 512" with MEM_LIMIT_MB=300 'run preview'
expect "不是数字：拒绝" 1 "「内存上限（MB）」要填数字" with MEM_LIMIT_MB=1g 'run preview'
expect "填 0：不限制" 0 "innodb_buffer_pool_size = 45056M" with MEM_LIMIT_MB=0 'run preview'
check "集群不设容器上限：脚本里没有往 docker 加内存上限、也没有 mem_limit" /bin/bash -c '! grep -q -e "mem_limit" -e "docker update --memory" "$1"' _ "$PACK/remote/agent.sh"

echo "== 修改账号密码（集群）：在主节点上改，别的服务器跳过；之后各台核对 =="
NROOT=Npw_Root_24680
pw_env() {
  smoke_env
  export APP_USER=app APP_DB=shop APP_PASSWORD=App_pw_12345 APP_HOST=%
  echo "$ROOT_PASSWORD" >"$FAKE_STATE/rootpw"
  # 本机 root 的登录配置（真实安装时由 write_client_cnf 写，里面有密码）
  ( umask 077; printf '[client]\nuser = root\npassword = "%s"\n' "$ROOT_PASSWORD" >"$FAKE_ROOT/root/.mysql-cluster/3306.cnf" )
  echo "$CLUSTER_ADMIN_PASSWORD" >"$FAKE_STATE/acct-clusteradmin"
  echo "$APP_PASSWORD" >"$FAKE_STATE/acct-app"
  : >"$FAKE_LOG"
}
pw_env
out=$(with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd' 2>&1); rc=$?
check "root：在主节点上改" [ $rc = 0 ]
printf '%s' "$out" | grep -q "root 的密码已改（主节点 10.0.0.11:3306）" && ok "说清在主节点上改的、验证过" || bad "输出不对：$(printf '%s' "$out" | tail -2)"
grep -qF "ALTER USER 'root'@'localhost' IDENTIFIED WITH mysql_native_password BY '$NROOT';" "$FAKE_STATE/sql-smoke" && grep -qF "ALTER USER 'root'@'%' IDENTIFIED WITH mysql_native_password BY '$NROOT';" "$FAKE_STATE/sql-smoke" && grep -qF "GRANT ALL PRIVILEGES ON *.* TO 'root'@'%' WITH GRANT OPTION;" "$FAKE_STATE/sql-smoke" && ok "root：本机和 % 一起改，用 mysql_native_password，% 授予全部权限" || bad "root 改密码的 SQL 不对：$(grep 'root' "$FAKE_STATE/sql-smoke" | head -5)"
[ -f "$FAKE_STATE/auth-native" ] && ok "记录：用的是 mysql_native_password" || bad "没有用 mysql_native_password"
printf '%s' "$out" | grep -q "root@'%'（别的电脑用 root 连的）也一起改成新密码了" && ok "说清别的来源的 root 也改了" || bad "输出没提 root@'%'"
[ "$(cat "$FAKE_STATE/rootpw")" = "$NROOT" ] && ok "运行中的 root 密码是新的" || bad "root 密码没改"
C1="$FAKE_ROOT/root/.mysql-cluster/3306.cnf"
[ "$(perm "$C1")" = 600 ] && grep -qF "password = \"$NROOT\"" "$C1" && ok "本机的 root 登录配置换成了新密码（600）" || bad "root 登录配置没有更新：$(cat "$C1" 2>/dev/null)"
no_secret_in "$FAKE_LOG" && ! grep -qF "$NROOT" "$FAKE_LOG" && ok "新旧密码都不在命令行上（root 走 socket，验证用 600 的临时配置文件）" || bad "密码出现在命令行上"
printf '%s' "$out" | grep -qF -e "$NROOT" -e "$ROOT_PASSWORD" && bad "输出里有密码" || ok "输出里没有密码"
# 不是主节点的那台：跳过
pw_env; as $H2; mkdir -p "$FAKE_ROOT/root/.mysql-cluster"; ( umask 077; printf '[client]\nuser = root\npassword = "%s"\n' "$ROOT_PASSWORD" >"$FAKE_ROOT/root/.mysql-cluster/3306.cnf" )
expect "不是主节点的服务器：跳过，什么都不改" 0 "本机的实例不是主节点" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
[ "$(cat "$FAKE_STATE/rootpw")" = "$ROOT_PASSWORD" ] && ok "密码没动" || bad "不是主节点的那台改了密码"
# 主节点先改完、复制已经把新密码带到这台（这台的登录配置还是旧密码）：不能因此整条命令失败
echo "$NROOT" >"$FAKE_STATE/rootpw"
expect "复制先到了（本机登录配置还是旧密码）：认出已经改完，跳过" 0 "已经是新的了" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
pw_env
out=$(with ROOT_HOST=localhost ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd' 2>&1); rc=$?
check "root 只允许本机（ROOT_HOST=localhost）：只改 root@localhost" [ $rc = 0 ]
grep -qF "ALTER USER 'root'@'localhost' IDENTIFIED WITH mysql_native_password BY '$NROOT';" "$FAKE_STATE/sql-smoke" && ! grep -q "root'@'%" "$FAKE_STATE/sql-smoke" && ok "没有动 root@'%'" || bad "ROOT_HOST=localhost 时不该改 root@'%'"
printf '%s' "$out" | grep -q "别的电脑用 root 连的" && bad "ROOT_HOST=localhost 时不该说改了 root@'%'" || ok "没提 root@'%'"
pw_env
out=$(with FAKE_NATIVE_OFF=1 ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd' 2>&1); rc=$?
check "插件没开：退回默认认证方式" [ $rc = 0 ]
grep -qF "ALTER USER 'root'@'localhost' IDENTIFIED BY '$NROOT';" "$FAKE_STATE/sql-smoke" && ! grep -q 'IDENTIFIED WITH mysql_native_password' "$FAKE_STATE/sql-smoke" && ok "SQL 里是 IDENTIFIED BY（没有用 native）" || bad "插件没开时的 SQL 不对"
printf '%s' "$out" | grep -q "allowPublicKeyRetrieval=true" && ok "提醒连接串要加 allowPublicKeyRetrieval=true" || bad "没有提醒 allowPublicKeyRetrieval"
pw_env; as $H2; mkdir -p "$FAKE_ROOT/root/.mysql-cluster"; ( umask 077; printf '[client]\nuser = root\npassword = "%s"\n' "$ROOT_PASSWORD" >"$FAKE_ROOT/root/.mysql-cluster/3306.cnf" ); echo "Someone_else_9" >"$FAKE_STATE/rootpw"
expect "本机的 root 密码既不是保存的也不是新的：如实失败" 1 "连不上本机的实例 3306" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
pw_env; as $H2; mkdir -p "$FAKE_ROOT/root/.mysql-cluster"; ( umask 077; printf '[client]\nuser = root\npassword = "%s"\n' "$ROOT_PASSWORD" >"$FAKE_ROOT/root/.mysql-cluster/3306.cnf" ); echo "$NROOT" >"$FAKE_STATE/acct-app"
expect "改的不是 root 时，登不进本机就是登不进（不拿新密码去试）" 1 "连不上本机的实例 3306" with FAKE_MYSQL_DOWN=1 ACCOUNT=app NEW_PASSWORD=$NROOT 'run passwd'
as $H1
# 业务账号 / 集群管理账号
pw_env
expect "业务账号：改密码并验证" 0 "app账号 app@'%' 的密码已改" with ACCOUNT=app NEW_PASSWORD=$NROOT 'run passwd'
[ "$(cat "$FAKE_STATE/acct-app")" = "$NROOT" ] && ok "业务账号运行中的密码是新的" || bad "业务账号密码没改"
grep -qF "ALTER USER 'app'@'%' IDENTIFIED WITH mysql_native_password BY '$NROOT';" "$FAKE_STATE/sql-smoke" && ok "业务账号改用 mysql_native_password（老驱动不用加 allowPublicKeyRetrieval）" || bad "业务账号改密码没有用 native：$(grep 'app' "$FAKE_STATE/sql-smoke" | head -2)"
grep -qF "$NROOT" "$FAKE_LOG" && bad "业务账号的新密码出现在 mysql 的命令行上" || ok "业务账号的新密码不在命令行上（SQL 从标准输入送）"
pw_env
expect "集群管理账号：改密码并验证" 0 "admin账号 clusteradmin@'%' 的密码已改" with ACCOUNT=admin NEW_PASSWORD=$NROOT 'run passwd'
[ "$(cat "$FAKE_STATE/acct-clusteradmin")" = "$NROOT" ] && ok "集群管理账号运行中的密码是新的" || bad "管理账号密码没改"
grep -qF "ALTER USER 'clusteradmin'@'%' IDENTIFIED WITH mysql_native_password BY '$NROOT';" "$FAKE_STATE/sql-smoke" && ok "集群管理账号也改用 mysql_native_password" || bad "管理账号改密码没有用 native"
pw_env; export APP_USER=shop2
out=$(with APP_USER=shop2 ACCOUNT=app NEW_PASSWORD=$NROOT 'run passwd' 2>&1); rc=$?
check "改了账号名（新名字的账号不存在）：新建它" [ $rc = 0 ]
[ "$(cat "$FAKE_STATE/acct-shop2" 2>/dev/null)" = "$NROOT" ] && ok "新名字的账号建好、密码是新的" || bad "新账号没建"
grep -qF "CREATE USER 'shop2'@'%' IDENTIFIED WITH mysql_native_password BY '$NROOT';" "$FAKE_STATE/sql-smoke" && ok "新建的账号也是 mysql_native_password" || bad "新建账号没有用 native：$(grep 'shop2' "$FAKE_STATE/sql-smoke" | head -2)"
printf '%s' "$out" | grep -q "原来还不存在（部署里改过账号名？）" && ok "说清是新建的、旧账号没删" || bad "没有说清旧账号的事"
[ "$(cat "$FAKE_STATE/acct-app")" = "$APP_PASSWORD" ] && ok "旧名字的账号没动" || bad "旧账号被改了"
pw_env
expect "账号只允许从别处连过来：核对密码字段确实变了" 0 "没法在本机试登录" with ACCOUNT=admin ADMIN_HOST=10.0.0.% NEW_PASSWORD=$NROOT 'run passwd'
[ "$(cat "$FAKE_STATE/acct-clusteradmin")" = "$NROOT" ] && ok "密码确实改了" || bad "密码没改"
# 各种不改的情况
pw_env; members "$H1 3306 ONLINE PRIMARY" "$H2 3306 RECOVERING SECONDARY" "$H3 3306 ONLINE SECONDARY"
expect "有成员不在线：一个都不改" 1 "有成员不在线：10.0.0.12:3306（RECOVERING）" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
[ "$(cat "$FAKE_STATE/rootpw")" = "$ROOT_PASSWORD" ] && ok "密码没变" || bad "不该改的改了"
pw_env; members "$H1 3306 ONLINE SECONDARY" "$H2 3306 ONLINE SECONDARY" "$H3 3306 ONLINE SECONDARY"
expect "没有主节点：一个都不改" 1 "集群现在没有主节点" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
pw_env
expect "本机的实例连不上：一个都不改" 1 "连不上本机的实例 3306" with FAKE_MYSQL_DOWN=1 ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
pw_env; rm -f "$FAKE_ROOT/root/.mysql-cluster/3306.cnf"
expect "实例还没安装" 1 "实例 3306 还没有安装" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd'
pw_env
expect "新建账号失败：如实报错，没有改" 1 "新建app账号失败" with APP_USER=shop2 ACCOUNT=app NEW_PASSWORD=$NROOT FAKE_CREATE_FAIL=1 'run passwd'
[ ! -e "$FAKE_STATE/acct-shop2" ] && ok "没有留下半个账号" || bad "失败时账号被建了"
pw_env
expect "改完验证不过：把原来的密码改回去" 1 "已经改回原来的密码" with ACCOUNT=root NEW_PASSWORD=$NROOT FAKE_LOGIN_FAIL_AFTER_ALTER=1 'run passwd'
[ "$(cat "$FAKE_STATE/rootpw")" = "$ROOT_PASSWORD" ] && ok "确实改回去了" || bad "没有改回去：$(cat "$FAKE_STATE/rootpw")"
pw_env
expect "不支持 Router 账号：说明是哪几个能改" 1 "不认识的账号" with ACCOUNT=router NEW_PASSWORD=$NROOT 'run passwd'
expect "没有拿到新密码：不改" 1 "没有拿到新密码" with ACCOUNT=root NEW_PASSWORD= 'run passwd'
expect "新密码里有引号（会拼进 SQL）：不改" 1 "长度需 6-64" with ACCOUNT=root "NEW_PASSWORD=a'b12345" 'run passwd'
expect "新密码太短：不改" 1 "长度需 6-64" with ACCOUNT=root NEW_PASSWORD=abc 'run passwd'
# passwd-files：每台服务器上核对并更新本机 root 登录配置
pw_env; echo "$NROOT" >"$FAKE_STATE/rootpw"
expect "passwd-files：用新密码在本机验证，更新 root 登录配置" 0 "1 个实例用新密码登录验证通过；本机的 root 登录配置已更新" with ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd-files'
grep -qF "password = \"$NROOT\"" "$FAKE_ROOT/root/.mysql-cluster/3306.cnf" && ok "本机 root 登录配置换成了新的" || bad "root 登录配置没有换"
pw_env
expect "复制还没跟上：等一会儿后失败，说清怎么办" 1 "复制还没跟上" with ACCOUNT=root NEW_PASSWORD=$NROOT QIMEN_PASSWD_WAIT_SECS=2 QIMEN_PASSWD_STEP=1 'run passwd-files'
pw_env; echo "$NROOT" >"$FAKE_STATE/acct-app"
expect "passwd-files：业务账号也能在各台核对" 0 "1 个实例用新密码登录验证通过" with ACCOUNT=app NEW_PASSWORD=$NROOT 'run passwd-files'
as 10.0.0.21
expect "不是数据库服务器的服务器：跳过" 0 "本机没有数据库实例" with "QIMEN_NODES=$THREE
10.0.0.21 22 router -" ACCOUNT=root NEW_PASSWORD=$NROOT 'run passwd-files'
as $H1

echo "== 临时目录 =="
[ "$(tmp_left)" = "$TMP_BEFORE" ] && ok "跑了这么多次，/tmp 下没有留下任何 mysql-cluster.* 临时目录" || bad "留下了临时目录：$(ls -d /tmp/mysql-cluster.* | head -3)"

echo "== TLS 证书（用户自己提供的）：换掉实例和 Router 自带的证书 =="
cmp -s "$PACK/remote/certs.sh" "$ROOT/src-tauri/packs/emqx/remote/certs.sh" && ok "检查证书的脚本和 EMQX 包里的一字不差（它的用例在 pack-emqx-scripts.sh 里）" || bad "remote/certs.sh 和 EMQX 包里的不一样（几个包要一起改）"
awk '/^id = "certs"$/{f=1; next} f && /^id = /{exit} f && /^args = /{print; exit}' "$PACK/pack.toml" | grep -qF 'args = ["${OPT_DIR}/.certs"]' && ok "检查证书时指到软件目录下" || bad "certs 步骤没有指定证书目录"
awk '/^id = "tls"$/{f=1; next} f && /^id = /{exit} f && /^mode = /{print; exit}' "$PACK/pack.toml" | grep -q 'mode = "serial"' && ok "换证书是一台一台做的（两台 Router 不同时重启）" || bad "tls 步骤不是逐台执行"
awk '$0 == "id = \"install\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"vip", "cert-upload", "key-upload", "ca-upload", "certs", "tls", "status"' && ok "安装的最后也会换上证书（装之前就选好了的话）" || bad "安装的步骤里没有证书"

# 假的 mysql 客户端：把收到的 SQL 记下来；「现在用的是哪张证书」按最后一次成功的 SET PERSIST ssl_cert 回答
tls_env() {
  base_env
  mkdir -p "$BASE_DIR/bin" "$DATA_ROOT/3306" "$ROUTER_DIR" "$OPT_DIR/.certs/cert" "$OPT_DIR/.certs/key" "$OPT_DIR/.certs/ca"
  cat >"$BASE_DIR/bin/mysql" <<'EOS'
#!/bin/bash
sql=""; while [ $# -gt 0 ]; do if [ "$1" = -e ]; then sql=$2; shift; fi; shift; done
echo "${FAKE_HOST:-local} mysql: $sql" >>"$FAKE_LOG"
case "$sql" in
  *"Current_tls_cert"*) if [ -z "${FAKE_TLS_UNKNOWN:-}" ]; then cat "$FAKE_STATE/cur-cert" 2>/dev/null; fi; exit 0 ;;
  *"SET PERSIST ssl_cert='"*)
    # 第一次带着新证书来的重新加载可以让它失败；之后「放回原来的」那一次照常成功
    if [ -n "${FAKE_RELOAD_FAIL:-}" ] && [ ! -e "$FAKE_STATE/reload-failed" ]; then touch "$FAKE_STATE/reload-failed"; echo "ERROR 3888 (HY000): Failed to set up SSL because of the following SSL library error: SSL_CTX_set_default_verify_paths failed" >&2; exit 1; fi
    echo "$sql" | sed -n "s/.*SET PERSIST ssl_cert='\([^']*\)'.*/\1/p" >"$FAKE_STATE/cur-cert"; exit 0 ;;
  *"SET GLOBAL ssl_cert=DEFAULT"*) echo server-cert.pem >"$FAKE_STATE/cur-cert"; exit 0 ;;
esac
exit 0
EOS
  chmod +x "$BASE_DIR/bin/mysql"
  printf '#!/bin/bash\necho "${FAKE_HOST:-local} chown $*" >>"$FAKE_LOG"\n' >"$BIN/chown"; chmod +x "$BIN/chown"
  # Router：bootstrap 时自己生成的那对证书，路径写在配置里
  printf '[DEFAULT]\nclient_ssl_mode=PREFERRED\nclient_ssl_cert=%s/router-cert.pem\nclient_ssl_key=%s/router-key.pem\n' "$ROUTER_DIR" "$ROUTER_DIR" >"$ROUTER_DIR/mysqlrouter.conf"
  echo ROUTER-OWN-CERT >"$ROUTER_DIR/router-cert.pem"; echo ROUTER-OWN-KEY >"$ROUTER_DIR/router-key.pem"; chmod 600 "$ROUTER_DIR/router-key.pem"
  touch "$FAKE_STATE/$H1.active.mysqlrouter"
  echo "CERT${1:-}" >"$OPT_DIR/.certs/cert/站点.crt"; echo "KEY${1:-}" >"$OPT_DIR/.certs/key/站点.key"; echo CA >"$OPT_DIR/.certs/ca/root.pem"
  export TLS_CERT=站点.crt TLS_KEY=站点.key
}
perm() { stat -f %Lp "$1" 2>/dev/null || stat -c %a "$1"; }
T="$TMP/node/data/mysql/3306/tls"

tls_env
expect "换上证书：实例不重启，Router 重启" 0 "实例 3306 已换成你的证书" run tls
[ "$(cat "$T/server-cert.pem")" = CERT ] && [ "$(cat "$T/server-key.pem")" = KEY ] && [ ! -e "$T/ca.pem" ] && [ "$(perm "$T/server-key.pem")" = 600 ] && [ "$(perm "$T")" = 700 ] \
  && ok "证书放在实例目录的 tls/ 下，私钥只有自己能读；没给 CA 就不放" || bad "实例的证书没放好或权限不对"
grep -q "mysql: SET PERSIST ssl_cert='$T/server-cert.pem'; SET PERSIST ssl_key='$T/server-key.pem'; SET GLOBAL ssl_ca=DEFAULT; RESET PERSIST IF EXISTS ssl_ca; ALTER INSTANCE RELOAD TLS;" "$FAKE_LOG" \
  && ok "用 SET PERSIST + ALTER INSTANCE RELOAD TLS 换（重启后也还是它）；没给 CA 时 CA 用回默认的" || bad "换证书的 SQL 不对：$(grep 'mysql:' "$FAKE_LOG" | head -2)"
grep -q "chown -R mysql:mysql $T.new" "$FAKE_LOG" && ok "证书归 mysql 用户" || bad "没有设置证书的属主"
! grep -q "systemctl.*restart.*mysqld\|systemctl stop" "$FAKE_LOG" && ok "没有重启任何 MySQL 实例" || bad "不该重启 MySQL"
[ "$(cat "$ROUTER_DIR/router-cert.pem")" = CERT ] && [ "$(cat "$ROUTER_DIR/router-key.pem")" = KEY ] && [ "$(perm "$ROUTER_DIR/router-key.pem")" = 600 ] && grep -q "systemctl restart mysqlrouter" "$FAKE_LOG" \
  && ok "Router 的那对证书换成用户的（权限不变），并重启了 Router" || bad "Router 的证书没换或没重启"
[ "$(cat "$ROUTER_DIR/router-cert.pem.qimen-orig")" = ROUTER-OWN-CERT ] && [ ! -e "$ROUTER_DIR/router-cert.pem.qimen-prev" ] && ok "Router 自己生成的那对留了底" || bad "Router 原来的证书没有留底"
if grep -q "KEY\b" "$FAKE_LOG" && grep -q "mysql:.*KEY$" "$FAKE_LOG"; then bad "私钥内容出现在了命令里"; else ok "私钥内容没有出现在任何命令里"; fi
: >"$FAKE_LOG"
expect "再来一次：已经是这张，不动" 0 "实例 3306 用的已经是这张证书" run tls
! grep -q "SET PERSIST\|restart mysqlrouter" "$FAKE_LOG" && ok "没有重新加载，Router 也没有重启" || bad "没变时不该重新加载 / 重启"
echo CERT2 >"$OPT_DIR/.certs/cert/站点.crt"; echo KEY2 >"$OPT_DIR/.certs/key/站点.key"
expect "换一张新证书（快到期时）" 0 "Router 已换成你的证书并重启" run tls
[ "$(cat "$T/server-cert.pem")" = CERT2 ] && [ "$(cat "$ROUTER_DIR/router-cert.pem")" = CERT2 ] && [ "$(cat "$ROUTER_DIR/router-cert.pem.qimen-orig")" = ROUTER-OWN-CERT ] && [ ! -e "$T.old" ] \
  && ok "两处都换成新的；留底的仍是 Router 最初自己生成的那对" || bad "换新证书的结果不对"
export TLS_CA=root.pem
expect "带上 CA" 0 "实例 3306 已换成你的证书" run tls
[ "$(cat "$T/ca.pem")" = CA ] && grep -q "SET PERSIST ssl_ca='$T/ca.pem'" "$FAKE_LOG" && ok "CA 也放进去并设上" || bad "CA 没有设上"
unset TLS_CA
expect "去掉 CA" 0 "实例 3306 已换成你的证书" run tls
[ ! -e "$T/ca.pem" ] && ok "CA 文件去掉了" || bad "去掉 CA 后文件还在"

tls_env
expect "先换上" 0 "已换成你的证书" run tls
echo BADCERT >"$OPT_DIR/.certs/cert/站点.crt"; : >"$FAKE_LOG"
expect "MySQL 不接受新证书：放回原来的" 1 "已经放回原来的" with FAKE_RELOAD_FAIL=1 'run tls'
[ "$(cat "$T/server-cert.pem")" = CERT ] && [ ! -e "$T.old" ] && [ ! -e "$T.new" ] && [ "$(grep -c 'ALTER INSTANCE RELOAD TLS' "$FAKE_LOG")" = 2 ] \
  && ok "实例目录里还是原来那张，并且让 MySQL 重新加载回去了" || bad "失败后没有放回原来的：$(cat "$T/server-cert.pem" 2>/dev/null)"
[ "$(cat "$ROUTER_DIR/router-cert.pem")" = CERT ] && ! grep -q "restart mysqlrouter" "$FAKE_LOG" && ok "实例那一步失败了，Router 没有动" || bad "实例失败后不该去动 Router"
tls_env; : >"$FAKE_LOG"
expect "第一次换就不接受：恢复成自带的" 1 "已经放回原来的" with FAKE_RELOAD_FAIL=1 'run tls'
[ ! -e "$T" ] && grep -q "mysql: SET GLOBAL ssl_cert=DEFAULT" "$FAKE_LOG" && ok "证书文件删掉了，MySQL 恢复用自带的" || bad "第一次失败后没有恢复成自带的"
tls_env
expect "Router 用新证书起不来：换回去" 1 "已经换回原来的并重启" bash -c 'rm -f "$FAKE_STATE/$FAKE_HOST.active.mysqlrouter"; bash "$0" tls </dev/null' "$AGENT"
[ "$(cat "$ROUTER_DIR/router-cert.pem")" = ROUTER-OWN-CERT ] && [ "$(cat "$ROUTER_DIR/router-key.pem")" = ROUTER-OWN-KEY ] && [ ! -e "$ROUTER_DIR/router-cert.pem.qimen-prev" ] \
  && ok "Router 的证书换回原来的" || bad "Router 起不来时没有换回去"
tls_env
expect "确认不了在用哪张：提醒，不当成成功" 0 "没能确认它在用" with FAKE_TLS_UNKNOWN=1 'run tls'

tls_env
cp -R "$TMP/node" "$TMP/node.before"
expect "选了证书没选私钥" 1 "却没有选私钥" with TLS_KEY= 'run tls'
expect "证书没传上来" 1 "找不到传上来的证书或私钥" with TLS_CERT=没有.crt 'run tls'
expect "CA 没传上来" 1 "找不到传上来的 CA 证书" with TLS_CA=没有.pem 'run tls'
expect "实例还没装" 1 "还没有安装" bash -c 'rm -rf "$DATA_ROOT/3306"; bash "$0" tls </dev/null; rc=$?; mkdir -p "$DATA_ROOT/3306"; exit $rc' "$AGENT"
diff -r "$TMP/node.before" "$TMP/node" >/dev/null 2>&1 && ok "这些情况下服务器上什么都没动" || bad "被拒绝时不该动任何文件：$(diff -r "$TMP/node.before" "$TMP/node" | head -3)"
rm -rf "$TMP/node.before"
sed -i '' -e '/^client_ssl_cert/d' -e '/^client_ssl_key/d' "$ROUTER_DIR/mysqlrouter.conf" 2>/dev/null || sed -i -e '/^client_ssl_cert/d' -e '/^client_ssl_key/d' "$ROUTER_DIR/mysqlrouter.conf"
expect "老版本 Router（配置里没有证书路径）：实例照换，Router 说明原因" 0 "没有换它的证书" run tls

tls_env
expect "先换上" 0 "已换成你的证书" run tls
unset TLS_CERT TLS_KEY; : >"$FAKE_LOG"
expect "不选证书再应用：恢复成自带的" 0 "已恢复成 MySQL 自带的证书" run tls
[ ! -e "$T" ] && grep -q "RESET PERSIST IF EXISTS ssl_cert" "$FAKE_LOG" && ok "实例恢复用自带的，用户的证书和私钥从服务器上删掉了" || bad "没有恢复实例的证书"
[ "$(cat "$ROUTER_DIR/router-cert.pem")" = ROUTER-OWN-CERT ] && [ ! -e "$ROUTER_DIR/router-cert.pem.qimen-orig" ] && grep -q "restart mysqlrouter" "$FAKE_LOG" && ok "Router 换回它自己生成的那对并重启" || bad "没有恢复 Router 的证书"
: >"$FAKE_LOG"
expect "从没换过、也没选证书：什么都不做" 0 "用它们自带的证书" run tls
! grep -q "mysql:\|restart" "$FAKE_LOG" && ok "没有执行 SQL，也没有重启 Router" || bad "没换过时不该做任何事：$(cat "$FAKE_LOG")"
expect "只选了私钥" 1 "却没有选 TLS 证书" with TLS_KEY=站点.key 'run tls'
rm -f "$BIN/chown"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
