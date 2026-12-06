#!/usr/bin/env bash
# 冒烟测试。在第一台 rabbit 节点上以 root 执行：用业务账号经入口（VIP / 第一台入口节点；没有入口就直连本节点）的 HTTP API
# 声明一个仲裁队列、发 50 条持久化消息再读回来核对，最后删掉测试队列（SMOKE_KEEP=true 时保留）。
# 账号密码经 curl 的配置（-K -，从标准输入读）传入，不放在命令行上。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
# ---- 节点清单（每行「地址 SSH端口 角色」）----
N_HOST=(); N_ROLES=(); NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }
first_rabbit() { local i; for i in $(idx_with_role rabbit); do echo "${N_HOST[$i]}"; return 0; done; }
# 入口地址：VIP > 第一台 proxy > 空（没有入口）
entry_host() { local i; if [ -n "${VIP:-}" ]; then echo "$VIP"; return 0; fi; for i in $(idx_with_role proxy); do echo "${N_HOST[$i]}"; return 0; done; }
# ---- 在本机的 rabbitmq 容器里执行管理命令（节点间用 Erlang cookie 认证，不需要账号密码）----
rctl() { docker exec "rabbitmq${QIMEN_SUFFIX:-}" bash -c "$*"; }
# 从本机看，在线的集群节点数。docker exec 失败（容器不存在 / 没在运行）时返回非 0
running_nodes() {
  local out
  out=$(rctl "rabbitmq-diagnostics -q cluster_status --formatter json" 2>/dev/null) || return 1
  printf '%s' "$out" | grep -o '"running_nodes":\[[^]]*\]' | grep -o 'rabbit@' | wc -l | tr -d ' '
}
# cluster_state：集群成员全部在线。0 是；1 不是（原因）；2 查不出来
cluster_state() {
  local n want
  want=$(count_role rabbit)
  n=$(running_nodes) || { echo "查询集群状态失败（容器没在运行？）"; return 2; }
  if [ "$n" = "$want" ]; then return 0; fi
  echo "集群只有 ${n}/${want} 个节点在线"
  return 1
}
# container_state <容器名>：0 健康；1 不健康；2 容器不存在
container_state() {
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$1" 2>/dev/null) || { echo "容器 $1 不存在"; return 2; }
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器 $1 状态 ${st}（docker logs $1 看原因）"
  return 1
}
: "${APP_USER:?}" "${APP_PASSWORD:?}"
msgs=50
host=$(entry_host); port=${PROXY_MGMT_PORT:-15672}
if [ -z "$host" ]; then host=${QIMEN_NODE_HOST:?}; port=${MGMT_PORT:-15672}; fi
vhost=${APP_VHOST:-/}
vh=$vhost; if [ "$vh" = / ]; then vh=%2F; fi
q="mq_smoke_$(date +%s)"
token="smoke-$( (LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null || true) | head -c 8)"
api="http://$host:$port/api"
c() { printf 'user = "%s:%s"\n' "$APP_USER" "$APP_PASSWORD" | curl -fsS -K - -H 'content-type: application/json' "$@"; }

echo "冒烟测试（经 ${host}:${port}，账号 ${APP_USER}）：声明仲裁队列 $q"
c -X PUT "$api/queues/$vh/$q" -d '{"durable":true,"arguments":{"x-queue-type":"quorum"}}' >/dev/null \
  || die "声明队列失败（检查 ${host}:${port} 通不通、业务账号的权限）"
cleanup() {
  if [ "${SMOKE_KEEP:-false}" = true ]; then echo "已保留测试队列 $q"; return 0; fi
  rctl "rabbitmqctl -q delete_queue '$q' --vhost '$vhost'" >/dev/null 2>&1 || true
  echo "已删除测试队列 $q"
}
trap cleanup EXIT
for ((k = 1; k <= msgs; k++)); do
  out=$(c -X POST "$api/exchanges/$vh/amq.default/publish" \
    -d "{\"properties\":{\"delivery_mode\":2},\"routing_key\":\"$q\",\"payload\":\"$token-$k\",\"payload_encoding\":\"string\"}") || die "第 ${k} 条消息发布失败"
  printf '%s' "$out" | grep -q '"routed":true' || die "第 ${k} 条消息没有被路由到队列"
done
sleep 2
out=$(c -X POST "$api/queues/$vh/$q/get" -d "{\"count\":$((msgs * 2)),\"ackmode\":\"ack_requeue_false\",\"encoding\":\"auto\"}") || die "读取消息失败"
got=$(printf '%s' "$out" | grep -o "$token-[0-9]*" | sort -u | wc -l | tr -d ' ')
[ "$got" = "$msgs" ] || die "读回 ${got} 条，期望 ${msgs}"
echo "发布 ${msgs} 条（全部路由到队列）并读回一致"
rctl "rabbitmq-queues -q quorum_status '$q' --vhost '$vhost'" 2>/dev/null | sed 's/^/  /' | head -10 || true
echo "冒烟测试通过：入口、认证、仲裁队列多副本读写正常"
