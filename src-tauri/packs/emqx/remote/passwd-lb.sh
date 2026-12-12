#!/usr/bin/env bash
# 修改账号密码的最后一步。在入口节点上以 root 执行：改的是 HAProxy 状态页密码时平滑 reload（已有连接不断开），
# 让新的 haproxy.cfg 生效；改的是别的账号时入口不用动。
set -euo pipefail
case "${ACCOUNT:-}" in
  stats) ;;
  *) echo "改的不是状态页密码：入口不用动"; exit 0 ;;
esac
cd "${BASE_DIR:?}"
[ -f .env ] || { echo "$BASE_DIR/.env 不存在（还没有安装）" >&2; exit 1; }
docker compose up -d haproxy
docker kill -s HUP "emqx-haproxy${QIMEN_SUFFIX:-}" >/dev/null
echo "HAProxy 已平滑 reload，状态页换上了新密码"
sleep 3
