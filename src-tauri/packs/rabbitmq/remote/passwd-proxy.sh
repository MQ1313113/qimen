#!/usr/bin/env bash
# 修改账号密码的最后一步。在一台入口节点上以 root 执行：改的是监控账号（HAProxy 的健康检查用它）或状态页密码时，
# 重建 HAProxy 让新的 haproxy.cfg 生效；改的是别的账号时入口不用动。
set -euo pipefail
case "${ACCOUNT:-}" in
  monitor | stats) ;;
  *) echo "改的不是监控账号 / 状态页密码：入口不用动"; exit 0 ;;
esac
cd "${BASE_DIR:?}"
[ -f .env ] || { echo "$BASE_DIR/.env 不存在（还没有安装）" >&2; exit 1; }
docker compose up -d --force-recreate haproxy
echo "入口已换上新密码"
