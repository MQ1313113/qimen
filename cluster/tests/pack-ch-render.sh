#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/clickhouse/remote/render.sh）和原来控制机上的渲染
# （cluster/clickhouse-cluster/lib/render.sh）对同一份配置生成的每个文件必须一致。
# 不连任何主机。
#
# 用法：/bin/bash cluster/tests/pack-ch-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/clickhouse-cluster"
NEW="$ROOT/src-tauri/packs/clickhouse/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-ch-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# 两份配置：一份带 VIP（会生成 keepalived），一份不带
mk_conf() { # <文件> <VIP> <网卡>
  cat >"$1" <<EOF
CLUSTER_NAME=ck_cluster
CH_IMAGE=clickhouse/clickhouse-server:25.8
KEEPER_IMAGE=clickhouse/clickhouse-keeper:25.8
HAPROXY_IMAGE=haproxy:2.8-alpine
DOCKER_REPO=https://mirrors.aliyun.com/docker-ce
REGISTRY_MIRROR=""
OFFLINE_IMAGES_DIR=""
BASE_DIR=/opt/chcluster
DATA_DIR=/data/clickhouse
KEEPER_DIR=/data/clickhouse-keeper
SSH_USER=root
SSH_KEY=~/.ssh/id_rsa
DEFAULT_PASSWORD=Admin_1234
APP_USER=app
APP_PASSWORD=App_1234
RO_USER=reader
RO_PASSWORD=Reader_1234
INTERSERVER_PASSWORD=Inter_1234
CLUSTER_SECRET=Secret_1234
HAPROXY_STATS_PASSWORD=Stats_1234
ALLOW_NETWORKS="::/0"
CH_HTTP_PORT=8123
CH_TCP_PORT=9000
CH_INTERSERVER_PORT=9009
CH_METRICS_PORT=9363
KEEPER_PORT=9181
KEEPER_RAFT_PORT=9234
KEEPER_METRICS_PORT=9364
PROXY_HTTP_PORT=8123
PROXY_TCP_PORT=9000
PROXY_STATS_PORT=8405
VIP="$2"
VIP_IFACE="$3"
VIP_ROUTER_ID=51
VRRP_PASS="vrrpPass"
PROXY_SERVER_MAXCONN=1000
PROXY_TIMEOUT=900s
MAX_CONCURRENT_QUERIES=""
MAX_EXECUTION_TIME=600
SYSTEM_LOG_TTL_DAYS=30
NODES="
10.0.0.11  22  ch,keeper  1  1  1
10.0.0.12  22  ch,keeper  1  2  2
10.0.0.13  22  ch,keeper  2  1  3
10.0.0.14  22  ch         2  2  -
10.0.0.21  22  proxy      -  -  -
10.0.0.22  22  proxy      -  -  -
"
EOF
}

# 注释行里的工具名不算差异；冒烟 SQL 是新加的（旧渲染器不生成）
normalize() {
  find "$1" -name '*.xml' -o -name '*.conf' -o -name '*.cfg' -o -name '*.yml' -o -name '.env' -o -name '*.sh' | while read -r f; do
    sed -i '' -E 's/^# 由 (deploy\.sh|Qimen) 生成/# 由部署工具生成/; s/^<!-- 由 (deploy\.sh|Qimen) 按本机/<!-- 由部署工具按本机/' "$f" 2>/dev/null \
      || sed -i -E 's/^# 由 (deploy\.sh|Qimen) 生成/# 由部署工具生成/; s/^<!-- 由 (deploy\.sh|Qimen) 按本机/<!-- 由部署工具按本机/' "$f"
  done
}

compare() { # <名称> <VIP> <网卡>
  local name=$1 vip=$2 iface=$3
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build"
  mk_conf "$work/cluster.conf" "$vip" "$iface"
  if ! (cd "$work/old" && ./deploy.sh -c "$work/cluster.conf" render --assume-cpu 8 --assume-mem-gb 16) >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(tail -3 "$work/old.log")"
    return
  fi

  # 在子 shell 里读出 conf 的变量，逐个节点跑新渲染
  local nodes
  nodes=$(cd "$work" && . ./cluster.conf >/dev/null 2>&1 && printf '%s\n' "$NODES")
  local n=0
  while read -r host port roles shard replica kid; do
    [ -z "${host:-}" ] && continue
    case "$host" in \#*) continue ;; esac
    n=$((n + 1))
    ( cd "$work" && set -a && . ./cluster.conf && set +a && \
      QIMEN_NODES="$nodes" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" QIMEN_NODE_INDEX="$((n - 1))" \
      QIMEN_FIELD_SHARD="$shard" QIMEN_FIELD_REPLICA="$replica" QIMEN_FIELD_KEEPER_ID="$kid" \
      QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=16384 QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/$host" bash "$NEW" ) >"$work/new-$host.log" 2>&1 \
      || { bad "$host 的新渲染失败：$(tail -3 "$work/new-$host.log")"; continue; }
    # 新渲染写到 <BASE_DIR>/.incoming；冒烟 SQL 是新增的文件，旧渲染器不生成
    local out="$work/new/$host/.incoming"
    rm -rf "$out/sql"
    normalize "$work/old/build/$host"
    normalize "$out"
    if diff -r "$work/old/build/$host" "$out" >"$work/diff-$host.txt" 2>&1; then
      ok "$host 的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "$host 的生成文件不一致："
      head -20 "$work/diff-$host.txt" | sed 's/^/        /'
    fi
  done <<EOF
$nodes
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

# 包里的公共节点脚本必须和原包里的一字不差（node-prepare.sh 例外：参数改为从环境变量取）
for f in remote/vip.sh remote/apply-config.sh; do
  if cmp -s "$OLD_SRC/$f" "$ROOT/src-tauri/packs/clickhouse/$f"; then ok "$f 与原包一致"; else bad "$f 与原包不一致"; fi
done
if ! cmp -s "$OLD_SRC/remote/node-prepare.sh" "$ROOT/src-tauri/packs/clickhouse/remote/node-prepare.sh"; then
  echo "  [说明] remote/node-prepare.sh 有意改动：参数和端口默认为从引擎的环境变量取（见文件头）"
  pass=$((pass + 1))
fi

compare "带 VIP" 10.0.0.100 eth0
compare "不带 VIP" "" ""

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
