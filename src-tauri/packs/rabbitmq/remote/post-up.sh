#!/usr/bin/env bash
# 在第一台 rabbit 节点上以 root 执行：集群组建好之后的收尾——启用全部特性开关、删掉默认的 guest 账号、
# 确认业务账号已经从定义文件导入。可以重复执行。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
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
# 特性开关：新集群直接生效；升级后也要再执行一次
rctl "rabbitmqctl -q enable_feature_flag all" >/dev/null || echo "[WARN] 启用特性开关失败，可以稍后在节点上手工执行 rabbitmqctl enable_feature_flag all" >&2
rctl "rabbitmqctl -q delete_user guest" >/dev/null 2>&1 || true
users=$(rctl "rabbitmqctl -q list_users") || die "查询账号失败（docker logs rabbitmq${QIMEN_SUFFIX:-} 看原因）"
printf '%s\n' "$users" | grep -q "^${APP_USER:?}" || die "业务账号没有导入，检查 definitions.json 和节点日志（docker logs rabbitmq${QIMEN_SUFFIX:-}）"
echo "账号已导入：${ADMIN_USER:-admin}（管理员）/ ${APP_USER}（业务）/ ${MONITOR_USER:-monitor}（监控）"
