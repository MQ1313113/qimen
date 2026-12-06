#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/rocketmq/remote/render.sh）和原来控制机上的渲染
# （cluster/mq-cluster 的 ./mq.sh rocketmq render）对同一份配置生成的每个文件必须一致。
# 不连任何主机。TLS 不在比对范围内（新包这一版不支持）。
#
# 用法：/bin/bash cluster/tests/pack-rocketmq-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/mq-cluster"
NEW="$ROOT/src-tauri/packs/rocketmq/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-rmq-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# mk_conf <文件> <METRICS 0|1> <MEM_SHARE> <BROKER_HEAP> <自动建topic> <最少同步副本> <NODES>
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME=rmq_prod
ROCKETMQ_IMAGE=apache/rocketmq:5.3.2
DASHBOARD_IMAGE=apacherocketmq/rocketmq-dashboard:2.0.0
BASE_DIR=/opt/mq/rocketmq
DATA_DIR=/data/rocketmq
TZ_NAME=Asia/Shanghai
MEM_SHARE=$3
SSH_USER=root
SSH_KEY=""
TLS_ENABLE=0
ADMIN_USER=rocketmq
ADMIN_PASSWORD=Admin_Pass_12345
APP_USER=app
APP_PASSWORD=App_Pass_12345
UI_USER=uiadmin
UI_PASSWORD=Ui_Pass_12345
NAMESRV_PORT=9876
CONTROLLER_PORT=9878
BROKER_PORT=10911
HA_PORT=10912
METRICS_PORT=5557
PROXY_METRICS_PORT=5558
GRPC_PORT=8081
PROXY_REMOTING_PORT=8082
DASHBOARD_PORT=8180
FILE_RESERVED_HOURS=72
DELETE_WHEN=04
DISK_MAX_USED_RATIO=85
MAX_MESSAGE_SIZE=4194304
AUTO_CREATE_TOPIC=$5
MIN_INSYNC_REPLICAS=$6
BROKER_HEAP_MB="$4"
NAMESRV_HEAP_MB=""
PROXY_HEAP_MB=""
METRICS_ENABLE=$2
NODES="$7"
EOF
}

# 注释行里的工具名和操作说明不同，不算差异
normalize() {
  find "$1" -type f | while read -r f; do
    LC_ALL=C sed -E 's/^# 由 (mq\.sh|Qimen) 生成(，镜像版本.*)?/# 由部署工具生成/' "$f" >"$f.norm" && mv "$f.norm" "$f"
  done
}

# compare <名称> <核数> <内存GB> <mk_conf 的其余参数…>
compare() {
  local name=$1 cpu=$2 memgb=$3; shift 3
  local metrics=$1 nodes=$6
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build" "$work/old/cache"
  mk_conf "$work/rocketmq.conf" "$@"
  if ! (cd "$work/old" && ./mq.sh rocketmq -c "$work/rocketmq.conf" render --assume-cpu "$cpu" --assume-mem-gb "$memgb") >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(grep -v '^$' "$work/old.log" | tail -4)"
    return
  fi
  local build="$work/old/build/rocketmq-rmq_prod"
  local table n=0 host port roles a1
  table=$(printf '%s\n' "$nodes" | awk 'NF >= 3 { print $1, $2, $3, (NF >= 4 ? $4 : "-") }')
  while read -r host port roles a1; do
    [ -n "${host:-}" ] || continue
    n=$((n + 1))
    ( set -a; . "$work/rocketmq.conf"; set +a
      unset NODES
      if [ "$metrics" = 1 ]; then METRICS_ENABLE=true; else METRICS_ENABLE=false; fi
      export METRICS_ENABLE
      QIMEN_NODES="$table" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" \
      QIMEN_ASSUME_CPU="$cpu" QIMEN_ASSUME_MEM_MB="$((memgb * 1024))" QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/$host" bash "$NEW" ) >"$work/new-$host.log" 2>&1 \
      || { bad "${host} 的新渲染失败：$(tail -3 "$work/new-$host.log")"; continue; }
    local out="$work/new/$host/.incoming"
    normalize "$build/$host"; normalize "$out"
    if diff -r "$build/$host" "$out" >"$work/diff-$host.txt" 2>&1; then
      ok "${host}（${roles}）的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "${host} 的生成文件不一致："
      head -24 "$work/diff-$host.txt" | sed 's/^/        /'
    fi
  done <<EOF
$table
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

EXAMPLE="
10.0.0.31  22  namesrv,broker            broker-a
10.0.0.32  22  namesrv,broker            broker-a
10.0.0.33  22  namesrv,broker,grpc       broker-b
10.0.0.34  22  broker,grpc,dashboard     broker-b
"
SPLIT="
10.0.0.11  22  namesrv
10.0.0.12  22  namesrv
10.0.0.13  22  namesrv
10.0.0.21  22  broker     broker-a
10.0.0.22  22  broker     broker-a
10.0.0.23  22  broker     broker-a
10.0.0.41  22  grpc
10.0.0.42  22  dashboard
"
SMALL="
10.0.0.11  22  namesrv,broker,grpc,dashboard  broker-a
"

compare "示例配置（两个 broker 组，角色混部）" 16 64 1 100 "" false 1 "$EXAMPLE"
compare "角色全部分开、不带监控、与别的服务混部" 8 16 0 60 "" false 2 "$SPLIT"
compare "单机全角色、手工指定堆、自动建 topic" 4 8 1 100 3072 true 1 "$SMALL"
compare "小内存（堆取下限）" 2 4 1 100 "" false 1 "$EXAMPLE"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
