#!/usr/bin/env bash
# 本机的 kafka 容器健康吗？0 = 是；1 = 还没有（原因）；2 = 容器不存在（查不出来）
set -uo pipefail
container_state() { # 返回：0 健康；1 不健康；2 容器不存在
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "kafka${QIMEN_SUFFIX:-}" 2>/dev/null) || { echo "容器 kafka${QIMEN_SUFFIX:-} 不存在"; return 2; }
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器状态 ${st}；日志：docker logs kafka${QIMEN_SUFFIX:-} 或 ${DATA_DIR:-/data/kafka}/logs/"
  return 1
}
container_state
