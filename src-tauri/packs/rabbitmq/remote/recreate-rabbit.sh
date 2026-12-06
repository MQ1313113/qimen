#!/usr/bin/env bash
# 在一台 rabbit 节点上以 root 执行：重建 rabbitmq 容器（滚动重启 / 滚动升级的每一台都走这里）。
#   1. 先确认停掉这台之后，每个仲裁队列仍然保有多数派；不满足就不动它
#   2. 进入维护模式：把队列 leader 转走、断开客户端（客户端经 HAProxy 自动重连到别的节点）
#   3. 重建容器（环境变量 IMAGE 有值时先换镜像），等它健康
#   4. 退出维护模式
# 做完之后引擎还会等「集群成员全部在线」才动下一台。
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
cd "${BASE_DIR:?}"
[ -f .env ] || die "$BASE_DIR/.env 不存在（还没有安装）"
IMG=${IMAGE:-}
if [ -n "$IMG" ]; then case "$IMG" in *[!A-Za-z0-9._:/@-]*) die "镜像「${IMG}」含有不支持的字符" ;; esac; fi

rctl "rabbitmq-upgrade -q --timeout 300 await_online_quorum_plus_one" >/dev/null \
  || die "停掉这台会让一部分仲裁队列失去多数派，没有动它（在节点上用 rabbitmq-queues check_if_node_is_quorum_critical 查看）"
rctl "rabbitmq-upgrade -q drain" >/dev/null || echo "[WARN] 进入维护模式失败，继续重启" >&2

if [ -n "$IMG" ]; then
  sed -i "s#^RABBITMQ_IMAGE=.*#RABBITMQ_IMAGE=${IMG}#" .env
  grep -q "^RABBITMQ_IMAGE=${IMG}$" .env || die "修改 .env 失败"
  docker image inspect "$IMG" >/dev/null 2>&1 || docker pull -q "$IMG" >/dev/null
  echo "镜像已改为 $IMG"
fi
docker compose up -d --force-recreate rabbitmq

# 等容器健康（最多 10 分钟）
t=0
until container_state "rabbitmq${QIMEN_SUFFIX:-}" >/dev/null; do
  t=$((t + 3))
  [ "$t" -lt 600 ] || die "rabbitmq 容器 600 秒内没有恢复健康：$(container_state "rabbitmq${QIMEN_SUFFIX:-}" || true)"
  sleep 3
done
rctl "rabbitmq-upgrade -q revive" >/dev/null 2>&1 || true
echo "已重建并退出维护模式"
