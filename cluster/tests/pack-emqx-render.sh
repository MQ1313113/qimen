#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/emqx/remote/render.sh）和原来控制机上的渲染
# （cluster/emqx-cluster/lib/render.sh + tune.sh）对同一份配置生成的每个文件必须一致。
# 不连任何主机。TLS 接入不在比对范围内（新包这一版不支持）。
#
# 用法：/bin/bash cluster/tests/pack-emqx-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/emqx-cluster"
PACK="$ROOT/src-tauri/packs/emqx"
NEW="$PACK/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-emqx-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# mk_conf <文件> <VIP> <ALLOW_CIDR> <ENABLE_WS> <DIRECT_LISTENER> <ALLOW_ANONYMOUS> <连接上限> <NODES（旧格式）>
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME=emqxcl
EMQX_IMAGE=emqx/emqx:5.8.9
EMQX_LICENSE=""
HAPROXY_IMAGE=haproxy:2.8-alpine
BASE_DIR=/opt/emqxcluster
DATA_DIR=/data/emqx
SSH_USER=root
SSH_KEY=""
DASHBOARD_PASSWORD=Dash_12345678
ERLANG_COOKIE=cookieCOOKIE1234567890
HAPROXY_STATS_PASSWORD=Stats_12345678
ALLOW_ANONYMOUS=$6
MQTT_USERS="app:App_12345678"
ALLOW_CIDR="$3"
TLS_CERT_DIR=""
MQTT_PORT=1883
WS_PORT=8083
DASHBOARD_PORT=18083
LB_STATS_PORT=8405
DIST_PORT=4370
RPC_PORT=5369
ENABLE_WS=$4
DIRECT_LISTENER=$5
UPSTREAM_PORT_BASE=20000
UPSTREAM_POOL_SIZE=""
VIP="$2"
VIP_IFACE=eth0
VIP_ROUTER_ID=52
LB_IDLE_TIMEOUT=10m
MAX_CONN_PER_NODE="$7"
CONN_RATE_PER_NODE=""
MAX_PACKET_SIZE=1MB
SESSION_EXPIRY=2h
MAX_MQUEUE_LEN=1000
MAX_INFLIGHT=32
NODES="$8"
EOF
}

yn() { if [ "$1" = yes ]; then echo true; else echo false; fi; }

# 生成时间无关的注释行里工具名不同，不算差异
normalize() {
  find "$1" -type f | while read -r f; do
    LC_ALL=C sed -E 's/由 (deploy\.sh|Qimen) 生成/由部署工具生成/; s/push 覆盖配置后/分发配置后/' "$f" >"$f.norm" && mv "$f.norm" "$f"
  done
}

# compare <名称> <核数> <内存GB> <mk_conf 的其余参数…>
compare() {
  local name=$1 cpu=$2 memgb=$3; shift 3
  local vip=$1 cidr=$2 ws=$3 direct=$4 anon=$5 maxconn=$6 nodes=$7
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build" "$work/old/output"
  mk_conf "$work/cluster.conf" "$vip" "$cidr" "$ws" "$direct" "$anon" "$maxconn" "$nodes"
  if ! (cd "$work/old" && ./deploy.sh -c "$work/cluster.conf" render --assume-cpu "$cpu" --assume-mem-gb "$memgb") >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(tail -3 "$work/old.log")"
    return
  fi
  # 旧工具自动生成的凭据（API key、VRRP 口令）读出来交给新渲染
  local cred="$work/old/output/emqxcl/credentials"
  [ -f "$cred" ] || { bad "旧工具没有生成 credentials"; return; }

  # 旧格式「内网IP SSH地址 SSH端口 角色 类型」→ 引擎给节点的「内网IP SSH端口 角色 类型」
  local table hw
  table=$(printf '%s\n' "$nodes" | awk 'NF == 5 { print $1, $3, $4, $5 }')
  hw=$(printf '%s\n' "$table" | awk -v c="$cpu" -v m="$((memgb * 1024))" '{ print $1, c, m }')

  local n=0 ip port roles type
  while read -r ip port roles type; do
    [ -n "${ip:-}" ] || continue
    n=$((n + 1))
    ( set -a; . "$work/cluster.conf"; . "$cred"; set +a
      unset NODES TLS_CERT_DIR
      ENABLE_WS=$(yn "$ws") DIRECT_LISTENER=$(yn "$direct") ALLOW_ANONYMOUS=$(yn "$anon") \
      QIMEN_NODES="$table" QIMEN_COLLECT_HW="$hw" QIMEN_NODE_HOST="$ip" QIMEN_NODE_ROLES="$roles" QIMEN_FIELD_TYPE="$type" \
      QIMEN_ALLOW_NONROOT=1 BASE_DIR="$work/new/$ip" bash "$NEW" ) >"$work/new-$ip.log" 2>&1 \
      || { bad "$ip 的新渲染失败：$(tail -3 "$work/new-$ip.log")"; continue; }
    local out="$work/new/$ip/.incoming"
    # 部署目录在新渲染里是临时目录：.env 里的 DATA_DIR 等不受影响，无需替换
    normalize "$work/old/build/$ip"
    normalize "$out"
    if diff -r "$work/old/build/$ip" "$out" >"$work/diff-$ip.txt" 2>&1; then
      ok "$ip 的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "$ip 的生成文件不一致："
      head -24 "$work/diff-$ip.txt" | sed 's/^/        /'
    fi
  done <<EOF
$table
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

if cmp -s "$OLD_SRC/remote/vip.sh" "$PACK/remote/vip.sh"; then ok "remote/vip.sh 与原包一致"; else bad "remote/vip.sh 与原包不一致"; fi
if cmp -s "$PACK/remote/vip.sh" "$ROOT/src-tauri/packs/clickhouse/remote/vip.sh"; then ok "remote/vip.sh 与 ClickHouse 包里的一致"; else bad "remote/vip.sh 与 ClickHouse 包里的不一致（三处要一起改）"; fi

SPLIT="
10.0.0.11  -  22  emqx     core
10.0.0.12  -  22  emqx     core
10.0.0.13  -  22  emqx     core
10.0.0.21  -  22  lb       -
10.0.0.22  -  22  lb       -
"
MIXED="
10.0.0.11  -  22  emqx,lb  core
10.0.0.12  -  22  emqx,lb  core
10.0.0.13  -  22  emqx     core
"
ONE_LB="
10.0.0.11  -  22  emqx     core
10.0.0.12  -  22  emqx     core
10.0.0.21  -  22  lb       -
"
NO_LB="
10.0.0.11  -  22  emqx     core
10.0.0.12  -  22  emqx     core
"

compare "独立 lb + VIP" 8 16 10.0.0.100 "" yes yes no "" "$SPLIT"
compare "lb 与 emqx 同机 + VIP" 4 8 10.0.0.100 "10.0.0.0/8 192.168.0.0/16" yes yes no "" "$MIXED"
compare "单 lb、无 VIP、关闭直连和 WebSocket、匿名" 16 64 "" "" no no yes "" "$ONE_LB"
compare "没有 lb、手工指定连接上限" 2 4 "" "" yes yes no 120000 "$NO_LB"
compare "大内存（端口池多于 1 个）" 32 128 10.0.0.100 "" yes yes no "" "$SPLIT"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
