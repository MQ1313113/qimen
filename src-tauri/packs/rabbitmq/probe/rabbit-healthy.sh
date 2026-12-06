#!/usr/bin/env bash
# 本机的 rabbitmq 容器健康吗？0 = 是；1 = 还没有（原因）；2 = 容器不存在（查不出来）
set -uo pipefail
container_state() {
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$1" 2>/dev/null) || { echo "容器 $1 不存在"; return 2; }
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器 $1 状态 ${st}（docker logs $1 看原因）"
  return 1
}
container_state "rabbitmq${QIMEN_SUFFIX:-}"
