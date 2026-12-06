#!/usr/bin/env bash
# 在任意一台 ch 节点上以 root 执行：确认 ClickHouse 能连上 Keeper。
set -euo pipefail
docker exec -i "ch-server${QIMEN_SUFFIX:-}" clickhouse-client --query "SELECT count() FROM system.zookeeper WHERE path = '/'" >/dev/null
echo "ClickHouse ↔ Keeper 连通"
