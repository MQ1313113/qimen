#!/usr/bin/env bash
# 在一台入口节点上以 root 执行：重建 HAProxy 容器（让新配置生效）。
set -euo pipefail
cd "${BASE_DIR:?}"
[ -f .env ] || { echo "$BASE_DIR/.env 不存在（还没有安装）" >&2; exit 1; }
docker compose up -d --force-recreate haproxy
