#!/usr/bin/env bash
# 在入口节点上以 root 执行：让 HAProxy 用上新配置（平滑 reload，已有连接不断开）。
set -euo pipefail
cd "${BASE_DIR:?}"
docker compose up -d haproxy
docker kill -s HUP "emqx-haproxy${QIMEN_SUFFIX:-}" >/dev/null
echo "HAProxy 已平滑 reload"
# 给它一点时间把新进程起稳，再动下一台
sleep 3
