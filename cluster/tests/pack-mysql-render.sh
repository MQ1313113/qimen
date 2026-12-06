#!/usr/bin/env bash
# 离线比对：MySQL 包的节点脚本（src-tauri/packs/mysql/remote/agent.sh）和原来的 cluster/mysql-cluster：
#   1. 节点侧的 7 个库在包里一个字没改
#   2. 同一份配置算出的 my.cnf、keepalived.conf 一致（原来用 ./deploy.sh render 预览，现在用「预览配置」）
#   3. 交给 MySQL Shell 的集群管理脚本一致（建集群 / 状态 / 切主 / 移除 / 整体恢复；只有提示里的旧命令名换了叫法）
# 不连任何主机，不往仓库里写东西。
#
# 用法：/bin/bash cluster/tests/pack-mysql-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/mysql-cluster"
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/mysql"}
AGENT="$PACK/remote/agent.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-mysql-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# 原脚本放到临时目录里跑（它会在自己目录下写 credentials.conf）
cp -R "$OLD_SRC" "$TMP/old"
rm -rf "$TMP/old/.state" "$TMP/old/logs" "$TMP/old/credentials.conf" "$TMP/old/cluster.conf"
# 「预览配置」要确认 VIP 网卡存在：给一个假的 ip
mkdir -p "$TMP/bin"
cat >"$TMP/bin/ip" <<'EOF'
#!/bin/bash
if [ "${1:-}" = link ]; then exit 0; fi
exit 0
EOF
chmod +x "$TMP/bin/ip"

echo "== 节点侧的库原样带进了包 =="
for f in common os_detect os_tune tune install router keepalived; do
  awk -v a="# ======== 以下原样取自 cluster/mysql-cluster/lib/$f.sh ========" -v b="# ======== $f.sh 结束 ========" '$0 == b { f = 0 } f { print } $0 == a { f = 1 }' "$AGENT" >"$TMP/lib-$f.sh"
  if [ -s "$TMP/lib-$f.sh" ] && cmp -s "$TMP/lib-$f.sh" "$OLD_SRC/lib/$f.sh"; then ok "lib/$f.sh 一字不差"; else bad "lib/$f.sh 和原来的不一样了"; fi
done
for t in check_mysqlrouter.sh disable-thp.service 'mysqld@.service' mysqlrouter.service; do
  awk -v a="cat >\"\$AGENT_DIR/templates/$t\" <<'QIMEN_TPL_EOF'" '$0 == "QIMEN_TPL_EOF" { f = 0 } f { print } $0 == a { f = 1 }' "$AGENT" >"$TMP/tpl"
  if [ -s "$TMP/tpl" ] && cmp -s "$TMP/tpl" "$OLD_SRC/templates/$t"; then ok "templates/$t 一字不差"; else bad "templates/$t 和原来的不一样了"; fi
done

# mk_conf <文件>：读环境里的场景变量，写出原脚本要的 cluster.conf
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME="$S_NAME"
DB_NODES="$S_DB"
ROUTER_NODES="$S_ROUTER"
VIP="$S_VIP"
VIP_IFACE="${S_VIP:+eth0}"
VIP_PREFIX="${S_VIP:+24}"
VRRP_ROUTER_ID=$S_VRID
INSTALL_MODE="online"
MYSQL_VERSION="8.4.6"
OPT_DIR="/opt/mysql"
BASE_DIR="/usr/local/mysql"
DATA_ROOT="/data/mysql"
ROUTER_DIR="/data/mysqlrouter"
ROOT_PASSWORD="Root_pw_12345"
CLUSTER_ADMIN_USER="clusteradmin"
CLUSTER_ADMIN_PASSWORD='Adm1n:~:2024'
ADMIN_HOST="$S_ADMIN_HOST"
ROUTER_USER="mysqlrouter"
ROUTER_PASSWORD="Router_pw_123"
VRRP_PASSWORD="Vrrp1234"
APP_DB="$S_APP_DB"
APP_USER="$S_APP_USER"
APP_PASSWORD="App_pw_12345"
APP_HOST="%"
LOWER_CASE_TABLE_NAMES=$S_LCTN
DEFAULT_TIME_ZONE="$S_TZ"
CHARACTER_SET="utf8mb4"
COLLATION="utf8mb4_0900_ai_ci"
TRANSACTION_ISOLATION="$S_ISO"
BINLOG_EXPIRE_DAYS=$S_BINLOG
INSTANCE_MEM_MB="$S_INST_MEM"
DISK_TYPE=""
MAX_CONNECTIONS="$S_MAXCONN"
ROUTER_MAX_CONNECTIONS=20000
MGR_CONSISTENCY="$S_CONS"
MGR_EXPEL_TIMEOUT=$S_EXPEL
MGR_AUTO_REJOIN_TRIES=3
MYCNF_EXTRA="$S_EXTRA"
OS_TUNE=1
FIREWALL_ACTION="open"
SELINUX_ACTION="permissive"
ALLOW_SMALL_CLUSTER=$S_SMALL
EOF
}
defaults() {
  S_NAME=prod_cluster S_DB="10.0.0.11:3306 10.0.0.12:3306 10.0.0.13:3306" S_ROUTER="10.0.0.11 10.0.0.12" S_VIP="" S_VRID=53
  S_ADMIN_HOST=% S_APP_DB="" S_APP_USER="" S_LCTN=0 S_TZ=+08:00 S_ISO=READ-COMMITTED S_BINLOG=7 S_INST_MEM="" S_MAXCONN=""
  S_CONS=BEFORE_ON_PRIMARY_FAILOVER S_EXPEL=5 S_EXTRA="" S_SMALL=0
}

# 把同一份配置变成引擎会送给节点脚本的环境变量，再执行节点脚本：new_run <conf> <本机地址> <动作…>
new_run() {
  local conf=$1 host=$2; shift 2
  (
    set -a; . "$conf"; set +a
    # 服务器清单：按 DB_NODES 的顺序，同一台的端口用逗号并起来
    nodes="" seen=""
    for hp in $DB_NODES; do
      h=${hp%:*}
      case " $seen " in *" $h "*) continue ;; esac
      seen="$seen $h"; ports=""
      for x in $DB_NODES; do if [ "${x%:*}" = "$h" ]; then ports="$ports,${x##*:}"; fi; done
      roles=db
      case " $ROUTER_NODES " in *" $h "*) roles=db,router ;; esac
      nodes="$nodes$h 22 $roles ${ports#,}
"
    done
    for h in $ROUTER_NODES; do
      case " $seen " in *" $h "*) ;; *) nodes="$nodes$h 22 router -
" ;; esac
    done
    if [ "$OS_TUNE" = 1 ]; then OS_TUNE=true; else OS_TUNE=false; fi
    if [ "$ALLOW_SMALL_CLUSTER" = 1 ]; then ALLOW_SMALL_CLUSTER=true; else ALLOW_SMALL_CLUSTER=false; fi
    export OS_TUNE ALLOW_SMALL_CLUSTER QIMEN_NODES="$nodes" QIMEN_NODE_HOST="$host" QIMEN_ALLOW_NONROOT=1 PATH="$TMP/bin:$PATH"
    export MYSQL_MIRROR=https://cdn.mysql.com/Downloads
    bash "$AGENT" "$@" </dev/null
  )
}

# 生成时间那一行每次都不同
strip_time() { grep -v '^# 生成时间: '; }

# render_case <名称> <内存MB> <核数> <磁盘> <NUMA>
render_case() {
  local name=$1 mem=$2 cpu=$3 disk=$4 numa=$5 work
  work="$TMP/r$pass$failn"; mkdir -p "$work"
  echo "== ${name} =="
  mk_conf "$work/cluster.conf"
  if ! (cd "$TMP/old" && NO_COLOR=1 ./deploy.sh -c "$work/cluster.conf" render --mem "$mem" --cpu "$cpu" --disk "$disk" --numa "$numa") >"$work/old.txt" 2>"$work/old.err"; then
    bad "原来的预览没有跑成功：$(tail -3 "$work/old.err")"; return
  fi
  local first=${S_DB%% *}
  if ! FACT_MEM_MB=$mem FACT_CPU=$cpu FACT_DISK=$disk FACT_NUMA=$numa new_run "$work/cluster.conf" "${first%:*}" preview >"$work/new-all.txt" 2>"$work/new.err"; then
    bad "新的预览失败：$(tail -3 "$work/new.err")"; return
  fi
  # 原来只预览第一个实例；现在预览本机的每个实例——取第一个实例的那一段（以及 keepalived 那一段）来比
  awk -v n=0 '/^########## .* 的 my\.cnf/ { n++ } /^########## .* 的 keepalived\.conf/ { n = 1; k = 1 } n == 1 { print }' "$work/new-all.txt" >"$work/new.txt"
  # 第二个实例的段落前没有空行，keepalived 段前有一个空行：原输出也是这样
  if diff <(strip_time <"$work/old.txt") <(strip_time <"$work/new.txt") >"$work/diff.txt" 2>&1; then
    ok "my.cnf$([ -n "$S_VIP" ] && echo " 和 keepalived.conf") 一致（$(grep -vc '^#' "$work/new.txt") 行有效内容）"
  else
    bad "生成的配置不一致："; head -20 "$work/diff.txt" | sed 's/^/        /'
  fi
  LAST_WORK=$work
}

defaults; S_VIP=10.0.0.100
render_case "3 台各 1 个实例，64G / 16 核 / SSD，带 Router 和 VIP" 65536 16 ssd 1
grep -q '^server_id *= *11307$' "$LAST_WORK/new.txt" && ok "server_id 由地址和端口算出（10.0.0.11:3306 → 11307）" || bad "server_id 不对：$(grep '^server_id' "$LAST_WORK/new.txt")"
grep -q 'priority 100' "$LAST_WORK/new.txt" && grep -A2 'unicast_peer' "$LAST_WORK/new.txt" | grep -q '10.0.0.12' && ok "第一台 Router 优先级 100，对端是另一台" || bad "keepalived 的优先级或对端不对"

defaults; S_DB="10.0.0.11:3306 10.0.0.11:3307 10.0.0.11:3308" S_ROUTER="" S_EXTRA="
long_query_time = 0.5
max_allowed_packet = 256M
" S_ISO=REPEATABLE-READ S_LCTN=1 S_BINLOG=14
render_case "同一台 3 个实例，16G / 8 核 / 机械盘，追加自定义参数，不部署 Router" 16384 8 hdd 1
[ "$(grep -c '^########## 10.0.0.11:330[678] 的 my.cnf（本机 3 个实例）' "$LAST_WORK/new-all.txt")" = 3 ] && ok "现在的预览把本机 3 个实例都列出来" || bad "预览没有列全本机的实例"

defaults; S_ROUTER="" S_MAXCONN=5000 S_TZ="" S_INST_MEM=200000
render_case "256G / 64 核 / NVMe / 2 个 NUMA 节点，手工指定内存和连接数，不设时区" 262144 64 nvme 2

defaults; S_DB="10.0.0.11:3306 10.0.0.12:3306" S_SMALL=1 S_ROUTER="10.0.0.11"
render_case "小内存 4G / 2 核，只有 2 个实例（明确允许）" 4096 2 ssd 1

echo "== 交给 MySQL Shell 的集群管理脚本 =="
# 提示里的旧命令名换成了界面上的叫法，其余要完全一样
rename_cmds() {
  sed -e 's#可指定数据最新的实例重试: ./deploy.sh recover IP:端口#可以在「整体恢复」里填上数据最新的实例再试#' \
      -e 's#请执行 ./deploy.sh recover#请执行「整体恢复」#' -e 's#（执行 ./deploy.sh recover）#（执行「整体恢复」）#' \
      -e 's#请执行 ./deploy.sh init 补齐#请执行「安装 / 扩容」补齐#'
}
# js_case <名称> <原来的生成函数和参数> -- <现在的动作> [环境变量…]
js_case() {
  local name=$1 oldfn=$2 action=$3; shift 3
  local work="$TMP/js$pass$failn"; mkdir -p "$work"
  mk_conf "$work/cluster.conf"
  ( cd "$TMP/old"; NO_COLOR=1; . lib/common.sh; . lib/config.sh; . lib/mgr.sh; . "$work/cluster.conf"; set_defaults
    { js_prelude; eval "$oldfn"; } ) 2>"$work/old.err" | rename_cmds >"$work/old.js"
  ( for kv in "$@"; do export "$kv"; done; QIMEN_JS_ONLY=1 new_run "$work/cluster.conf" 10.0.0.11 "$action" ) >"$work/new.js" 2>"$work/new.err" \
    || { bad "${name}：新脚本生成失败：$(tail -2 "$work/new.err")"; return; }
  if [ -s "$work/old.js" ] && cmp -s "$work/old.js" "$work/new.js"; then ok "${name}（$(wc -l <"$work/new.js" | tr -d ' ') 行）"; else bad "${name}：不一致"; diff "$work/old.js" "$work/new.js" | head -10 | sed 's/^/        /'; fi
  LAST_WORK=$work
}
defaults
js_case "建集群 / 补齐成员（不建业务账号）" js_init init
grep -q './deploy.sh' "$LAST_WORK/new.js" && bad "脚本里还有旧的命令名" || ok "提示里没有旧的命令名了"
S_APP_USER=shop S_APP_DB=shop_db S_ADMIN_HOST=10.0.0.% S_CONS=BEFORE S_EXPEL=10
js_case "建集群，带业务库和账号、收紧管理账号来源、改一致性级别" js_init init
grep -q 'CREATE USER IF NOT EXISTS '"'"'shop'"'"'@' "$LAST_WORK/new.js" && grep -q 'consistency: "BEFORE"' "$LAST_WORK/new.js" && ok "业务账号和组复制参数进了脚本" || bad "业务账号或组复制参数没有进脚本"
defaults; S_DB="10.0.0.11:3306 10.0.0.11:3307 10.0.0.12:3306"
js_case "同机多实例的成员列表" js_init init
defaults
js_case "状态" js_status status
js_case "切主" 'js_switchover 10.0.0.12:3306' switchover TARGET=10.0.0.12:3306
js_case "移除实例" 'js_remove 10.0.0.13:3306 false' remove TARGET=10.0.0.13:3306 FORCE=false
js_case "强制移除" 'js_remove 10.0.0.13:3306 true' remove TARGET=10.0.0.13:3306 FORCE=true
js_case "移除一个已经不在清单里的实例" 'js_remove 10.0.0.19:3306 false' remove TARGET=10.0.0.19:3306
js_case "整体恢复（自动判断）" 'js_recover ""' recover
js_case "整体恢复（指定实例）" 'js_recover 10.0.0.12:3306' recover TARGET=10.0.0.12:3306

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
