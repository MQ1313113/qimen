#!/usr/bin/env bash
# 在 proxy 节点上以 root 执行：停止 HAProxy 前先让出 VIP。只动本集群名下的 keepalived，别的集群的不碰。
set -uo pipefail
CONF=/etc/keepalived/keepalived.conf
if [ -f "$CONF" ]; then
  owner=$(awk 'sub(/^# managed-by: /, "") { print; exit }' "$CONF")
  if [ "$owner" = "clickhouse-cluster/${CLUSTER_NAME:-}" ] || { [ -n "${VIP:-}" ] && grep -qwF -- "$VIP" "$CONF"; }; then
    systemctl stop keepalived >/dev/null 2>&1 || true
    echo "已停止本机的 keepalived（让出 VIP）"
  fi
fi
cd "${BASE_DIR:?}"
docker compose stop haproxy
