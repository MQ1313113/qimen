#!/usr/bin/env bash
# 在每台节点上执行（只读）：容器状态；第一台 broker 再打印 KRaft 仲裁、在线 broker、未同步分区、无 leader 分区。
set -uo pipefail
# ---- 节点清单（每行「内网IP SSH端口 角色 node_id 机架」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); N_A2=(); NODE_COUNT=0
while read -r host _ roles a1 a2 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}; N_A2[NODE_COUNT]=${a2:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
# 本节点在清单里的下标和 node_id
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ] && { SELF=$i; break; }; done
my_nid() { [ -n "$SELF" ] && echo "${N_A1[$SELF]}"; }
# ---- Kafka 命令行工具：在本机的 kafka 容器里以管理员身份执行（凭据在容器里挂载的 admin.properties，不进命令行）----
# docker exec 会继承容器的环境变量，而 Kafka 的每个命令行工具都会把这三个变量加到自己的 JVM 上，所以先去掉：
#   KAFKA_OPTS 带着监控用的 -javaagent，工具也会去监听同一个指标端口，端口已被 broker 占着，工具直接起不来；
#   KAFKA_HEAP_OPTS / KAFKA_JVM_PERFORMANCE_OPTS 是给 broker 的堆大小，每查一次都要先占满同样大的内存。
kcli() { docker exec "kafka${QIMEN_SUFFIX:-}" bash -c "unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS; cd /opt/kafka/bin && $*"; }
BOOTSTRAP=$(hosts_with_role broker "${BROKER_PORT:-9092}")
ADMIN="--bootstrap-server $BOOTSTRAP --command-config /etc/kafka/mq/admin.properties"
# 未同步分区数。查询本身失败（broker 连不上、认证失败、超时）时返回非 0、不输出数字：
# 不能把「没查到」当成「0 个未同步分区」，否则滚动重启的健康闸门就形同虚设。
urp_count() { local out; out=$(kcli "./kafka-topics.sh $ADMIN --describe --under-replicated-partitions 2>/dev/null") || return 1; printf '%s\n' "$out" | grep -c 'Partition:' || true; }
# 所有 controller 均为 Leader / Follower 且复制延迟 < 1000。返回：0 是；1 不是；2 查不出来
quorum_state() {
  local out n
  out=$(kcli "./kafka-metadata-quorum.sh $ADMIN describe --replication" 2>/dev/null) || return 2
  n=$(printf '%s\n' "$out" | awk 'NR>1 && ($NF=="Leader" || $NF=="Follower") && $4 < 1000' | wc -l | tr -d ' ')
  [ "$n" -eq "$(count_role controller)" ] && return 0
  echo "KRaft 仲裁里状态正常的 controller 只有 ${n}/$(count_role controller) 个"
  return 1
}
# 本节点的 broker 已注册到集群。返回：0 是；1 还没有；2 查不出来
registered_state() {
  local out
  out=$(kcli "./kafka-broker-api-versions.sh $ADMIN 2>/dev/null") || return 2
  printf '%s\n' "$out" | grep -q "(id: $(my_nid) rack" && return 0
  echo "broker $(my_nid) 还没有注册到集群"
  return 1
}
container_state() { # 返回：0 健康；1 不健康；2 容器不存在
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "kafka${QIMEN_SUFFIX:-}" 2>/dev/null) || { echo "容器 kafka${QIMEN_SUFFIX:-} 不存在"; return 2; }
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器状态 ${st}；日志：docker logs kafka${QIMEN_SUFFIX:-} 或 ${DATA_DIR:-/data/kafka}/logs/"
  return 1
}
h=${QIMEN_NODE_HOST:?}
echo "== ${h}（${QIMEN_NODE_ROLES:-}）=="
docker ps -a --filter name="^kafka.*${QIMEN_SUFFIX:-}\$" --format '  {{.Names}}：{{.Status}}' 2>/dev/null || echo "  Docker 不可用"
# 每个容器现在用了多少内存 / 上限多少（没设上限时显示的是整台机器的内存）。查不出来不影响别的
names=$(docker ps --filter name="^kafka.*${QIMEN_SUFFIX:-}\$" --format '{{.Names}}' 2>/dev/null | tr '\n' ' ') || names=""
if [ -n "${names// /}" ]; then
  echo "  内存（现在用了 / 上限）："
  # shellcheck disable=SC2086
  docker stats --no-stream --format '    {{.Name}}：{{.MemUsage}}（{{.MemPerc}}）' $names 2>/dev/null || echo "    查不出来（docker stats 失败）"
fi
first_broker=""
for i in $(idx_with_role broker); do first_broker=${N_HOST[$i]}; break; done
[ "$first_broker" = "$h" ] || exit 0
echo "== KRaft 仲裁 =="
kcli "./kafka-metadata-quorum.sh $ADMIN describe --status" 2>&1 | sed 's/^/  /' || echo "  查询失败"
kcli "./kafka-metadata-quorum.sh $ADMIN describe --replication" 2>&1 | sed 's/^/  /' || true
echo "== 在线 broker =="
kcli "./kafka-broker-api-versions.sh $ADMIN 2>/dev/null | grep '(id:' | sed 's/ -> .*//'" | sed 's/^/  /' || true
echo "== 未同步分区（URP）：$(urp_count || echo 查询失败) =="
kcli "./kafka-topics.sh $ADMIN --describe --under-replicated-partitions" 2>/dev/null | head -20 | sed 's/^/  /' || true
echo "== 无 leader 分区 =="
kcli "./kafka-topics.sh $ADMIN --describe --unavailable-partitions" 2>/dev/null | head -20 | sed 's/^/  /' || true
echo "（未同步分区和无 leader 分区下面没有内容表示正常）"
exit 0
