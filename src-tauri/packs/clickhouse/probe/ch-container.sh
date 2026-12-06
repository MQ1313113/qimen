#!/usr/bin/env bash
# 本节点的 ClickHouse 容器健康吗？退出码：0 健康；1 不健康（标准输出原因）；2 查不出来（没有 docker / 容器不存在）。
set -uo pipefail
command -v docker >/dev/null 2>&1 || { echo "Docker 不可用"; exit 2; }
st=$(docker inspect -f '{{.State.Health.Status}}' "ch-server${QIMEN_SUFFIX:-}" 2>/dev/null) || { echo "容器 ch-server${QIMEN_SUFFIX:-} 不存在"; exit 2; }
case "$st" in
  healthy) exit 0 ;;
  starting) echo "容器还在启动（starting）"; exit 1 ;;
  unhealthy) echo "容器健康检查一直失败（unhealthy），查看日志：${DATA_DIR:-/var/lib/clickhouse}/logs/clickhouse-server.err.log"; exit 1 ;;
  *) echo "容器状态 $st"; exit 1 ;;
esac
