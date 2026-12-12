#!/usr/bin/env bash
# 在每台节点上执行（只读）：容器状态、入口节点是不是持有 VIP、rabbit 节点自己的告警；
# 第一台 rabbit 节点再打印集群成员和副本不足的仲裁队列。
set -uo pipefail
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
h=${QIMEN_NODE_HOST:?}
echo "== ${h}（${QIMEN_NODE_ROLES:-}）=="
docker ps -a --filter name="^rabbitmq.*${QIMEN_SUFFIX:-}\$" --format '  {{.Names}}：{{.Status}}' 2>/dev/null || echo "  Docker 不可用"
# 每个容器现在用了多少内存 / 上限多少（没设上限时上限是整台机器的内存）。查不出来不影响别的
if mem_out=$(docker stats --no-stream --format '{{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}' 2>/dev/null); then
  printf '%s\n' "$mem_out" | awk -F'\t' -v suf="${QIMEN_SUFFIX:-}" '
    { n = $1; if (suf != "") { if (substr(n, length(n) - length(suf) + 1) != suf) next; n = substr(n, 1, length(n) - length(suf)) }
      if (n == "rabbitmq" || n == "rabbitmq-haproxy") printf "  内存 %s：%s（%s）\n", $1, $2, $3 }'
fi
if my_role proxy && [ -n "${VIP:-}" ]; then
  if ip -o addr 2>/dev/null | grep -qw "$VIP"; then echo "  VIP：${VIP} 现在在这台机器上"; else echo "  VIP：${VIP} 不在这台机器上"; fi
fi
my_role rabbit || exit 0
echo "  告警：$(rctl "rabbitmq-diagnostics -q check_local_alarms" 2>&1 | tail -1 || echo 查询失败)"
[ "$(first_rabbit)" = "$h" ] || exit 0
echo "== 集群状态 =="
rctl "rabbitmq-diagnostics -q cluster_status" 2>&1 | sed -n '/^Disk Nodes/,/^Feature flags/p' | grep -v '^Feature' | sed 's/^/  /' || echo "  查询失败"
qs=${QUORUM_GROUP_SIZE:-3}; rc=$(count_role rabbit); if [ "$qs" -gt "$rc" ]; then qs=$rc; fi
echo "== 副本不足的仲裁队列（在线成员少于 ${qs}） =="
rctl "rabbitmqctl -q list_queues -p '${APP_VHOST:-/}' name type members online --no-table-headers" 2>/dev/null \
  | awk -F'\t' -v want="$qs" '$2 == "quorum" { m = gsub(/rabbit@/, "", $3); o = gsub(/rabbit@/, "", $4); if (o < m || m < want) printf "  %s 成员=%d 在线=%d\n", $1, m, o }' | head -20
echo "（下面没有内容表示正常）"
exit 0
