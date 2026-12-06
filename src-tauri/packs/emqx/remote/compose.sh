#!/usr/bin/env bash
# 在目标节点上以 root 执行：在部署目录里执行 docker compose，参数原样传给它
# （up -d keeper / up -d clickhouse / stop haproxy / down …）。镜像版本等都在同目录的 .env 里。
set -euo pipefail
[ -n "${BASE_DIR:-}" ] || { echo "缺少 BASE_DIR" >&2; exit 2; }
case "$BASE_DIR" in /*) ;; *) echo "BASE_DIR 必须是绝对路径" >&2; exit 2 ;; esac
cd "$BASE_DIR"
exec docker compose "$@"
