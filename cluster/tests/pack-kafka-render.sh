#!/usr/bin/env bash
# 离线比对：新的节点侧渲染（src-tauri/packs/kafka/remote/render.sh）和原来控制机上的渲染
# （cluster/mq-cluster 的 ./mq.sh kafka render）对同一份配置生成的每个文件必须一致。
# 不连任何主机。TLS 不在比对范围内（新包这一版不支持）。
#
# 用法：/bin/bash cluster/tests/pack-kafka-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/mq-cluster"
NEW="$ROOT/src-tauri/packs/kafka/remote/render.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-kafka-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# 假的 JMX agent（内容无所谓，只要新旧拿到的是同一个文件）
mkdir -p "$TMP/files"
printf 'fake-jmx-agent-jar\n' >"$TMP/files/jmx_prometheus_javaagent-1.0.1.jar"

# mk_conf <文件> <METRICS 0|1> <MEM_SHARE> <副本数> <默认分区> <BROKER_HEAP> <自动建topic> <NODES>
mk_conf() {
  cat >"$1" <<EOF
CLUSTER_NAME=kafka_prod
KAFKA_IMAGE=apache/kafka:4.1.0
KAFKA_UI_IMAGE=kafbat/kafka-ui:v1.3.0
KAFKA_EXPORTER_IMAGE=danielqsj/kafka-exporter:v1.9.0
BASE_DIR=/opt/mq/kafka
DATA_DIR=/data/kafka
TZ_NAME=Asia/Shanghai
MEM_SHARE=$3
SSH_USER=root
SSH_KEY=""
TLS_ENABLE=0
ADMIN_USER=admin
ADMIN_PASSWORD=Admin_Pass_12345
APP_USER=app
APP_PASSWORD=App_Pass_12345
UI_USER=uiadmin
UI_PASSWORD=Ui_Pass_12345
BROKER_PORT=9092
CONTROLLER_PORT=9093
JMX_EXPORTER_PORT=7071
UI_PORT=8080
KAFKA_EXPORTER_PORT=9308
REPLICATION_FACTOR=$4
MIN_INSYNC_REPLICAS=2
DEFAULT_PARTITIONS="$5"
LOG_RETENTION_HOURS=168
LOG_RETENTION_BYTES=-1
MESSAGE_MAX_BYTES=10485760
AUTO_CREATE_TOPICS=$7
BROKER_HEAP_MB="$6"
CONTROLLER_HEAP_MB=""
METRICS_ENABLE=$2
JMX_AGENT_VERSION=1.0.1
OFFLINE_FILES_DIR="$TMP/files"
NODES="$8"
EOF
}

# 注释行里的工具名和操作说明不同，不算差异
normalize() {
  find "$1" -type f ! -name '*.jar' | while read -r f; do
    LC_ALL=C sed -E 's/^# 由 (mq\.sh|Qimen) 生成.*(：.*)?$/# 由部署工具生成/' "$f" >"$f.norm" && mv "$f.norm" "$f"
  done
}

# compare <名称> <核数> <内存GB> <mk_conf 的其余参数…>
compare() {
  local name=$1 cpu=$2 memgb=$3; shift 3
  local metrics=$1 share=$2 nodes=$7
  echo "== ${name} =="
  local work="$TMP/$name"
  mkdir -p "$work"
  cp -R "$OLD_SRC" "$work/old"
  rm -rf "$work/old/build" "$work/old/cache"
  mk_conf "$work/kafka.conf" "$@"
  if ! (cd "$work/old" && ./mq.sh kafka -c "$work/kafka.conf" render --assume-cpu "$cpu" --assume-mem-gb "$memgb") >"$work/old.log" 2>&1; then
    bad "旧的渲染没有跑成功：$(grep -v '^$' "$work/old.log" | tail -4)"
    return
  fi
  local build="$work/old/build/kafka-kafka_prod" cid
  cid=$(sed -n 's/^CLUSTER_ID=//p' "$build/state" | tail -1)
  [ -n "$cid" ] || { bad "旧工具没有生成集群 ID"; return; }

  local table n=0 host port roles a1 a2
  table=$(printf '%s\n' "$nodes" | awk 'NF >= 3 { print $1, $2, $3, (NF >= 4 ? $4 : "-"), (NF >= 5 ? $5 : "-") }')
  while read -r host port roles a1 a2; do
    [ -n "${host:-}" ] || continue
    n=$((n + 1))
    mkdir -p "$work/new/$host/.cache"
    cp "$TMP/files/jmx_prometheus_javaagent-1.0.1.jar" "$work/new/$host/.cache/"
    ( set -a; . "$work/kafka.conf"; set +a
      unset NODES
      if [ "$metrics" = 1 ]; then METRICS_ENABLE=true; else METRICS_ENABLE=false; fi
      export METRICS_ENABLE
      CLUSTER_ID="$cid" QIMEN_NODES="$table" QIMEN_NODE_HOST="$host" QIMEN_NODE_ROLES="$roles" \
      QIMEN_ASSUME_CPU="$cpu" QIMEN_ASSUME_MEM_MB="$((memgb * 1024))" QIMEN_ALLOW_NONROOT=1 \
      BASE_DIR="$work/new/$host" bash "$NEW" ) >"$work/new-$host.log" 2>&1 \
      || { bad "$host 的新渲染失败：$(tail -3 "$work/new-$host.log")"; continue; }
    local out="$work/new/$host/.incoming"
    normalize "$build/$host"; normalize "$out"
    if diff -r "$build/$host" "$out" >"$work/diff-$host.txt" 2>&1; then
      ok "${host}（${roles}）的生成文件一致（$(find "$out" -type f | wc -l | tr -d ' ') 个）"
    else
      bad "$host 的生成文件不一致："
      head -24 "$work/diff-$host.txt" | sed 's/^/        /'
    fi
  done <<EOF
$table
EOF
  [ "$n" -gt 0 ] || bad "没有读到节点清单"
}

SPLIT="
10.0.0.11  22  controller        1    -
10.0.0.12  22  controller        2    -
10.0.0.13  22  controller        3    -
10.0.0.21  22  broker            101  az1
10.0.0.22  22  broker            102  az2
10.0.0.23  22  broker,ui         103  az3
"
COMBINED="
10.0.0.11  22  controller,broker      1  az1
10.0.0.12  22  controller,broker      2  az2
10.0.0.13  22  controller,broker,ui   3  az3
"
SMALL="
10.0.0.11  22  controller,broker  1
10.0.0.12  22  broker             2
10.0.0.31  22  ui
"

compare "controller 与 broker 分开" 16 64 1 100 3 "" "" false "$SPLIT"
compare "combined 三台、不带监控、与别的服务混部" 8 16 0 60 3 "" "" false "$COMBINED"
compare "小规模（副本数自动降低）、手工指定堆和分区、自动建 topic" 4 8 1 100 3 12 2048 true "$SMALL"
compare "小内存（堆取下限）" 2 4 1 100 3 "" "" false "$COMBINED"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
