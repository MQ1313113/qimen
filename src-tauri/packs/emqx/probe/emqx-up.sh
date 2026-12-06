#!/usr/bin/env bash
# 本机的 EMQX 起来了吗？0 = 是；1 = 还没有（标准输出原因）；2 = 查不出来（没有 docker / 容器不存在）。
set -uo pipefail
command -v docker >/dev/null 2>&1 || { echo "Docker 不可用"; exit 2; }
docker inspect "emqx${QIMEN_SUFFIX:-}" >/dev/null 2>&1 || { echo "容器 emqx${QIMEN_SUFFIX:-} 不存在"; exit 2; }
docker exec "emqx${QIMEN_SUFFIX:-}" curl -sf -m 3 "http://${QIMEN_NODE_HOST:?}:${DASHBOARD_PORT:-18083}/status" >/dev/null 2>&1 && exit 0
st=$(docker inspect -f '{{.State.Status}}' "emqx${QIMEN_SUFFIX:-}" 2>/dev/null)
echo "EMQX 还没有就绪（容器状态 ${st:-未知}）；日志：docker logs emqx${QIMEN_SUFFIX:-} 或 ${DATA_DIR:-/data/emqx}/log/"
exit 1
