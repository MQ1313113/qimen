#!/usr/bin/env bash
# 在一台节点上以 root 执行：重建一个服务的容器。用法：recreate.sh namesrv|broker|proxy|dashboard
# 环境变量 IMAGE 有值时先把 RocketMQ 镜像换成它（升级）；dashboard 用的是另一个镜像，不受影响。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
SVC=${1:-}
case "$SVC" in namesrv|broker|proxy|dashboard) ;; *) die "recreate.sh：服务名只能是 namesrv / broker / proxy / dashboard" ;; esac
cd "${BASE_DIR:?}"
[ -f .env ] || die "$BASE_DIR/.env 不存在（还没有安装）"
IMG=${IMAGE:-}
if [ -n "$IMG" ] && [ "$SVC" != dashboard ]; then
  case "$IMG" in *[!A-Za-z0-9._:/@-]*) die "镜像「${IMG}」含有不支持的字符" ;; esac
  sed -i "s#^ROCKETMQ_IMAGE=.*#ROCKETMQ_IMAGE=${IMG}#" .env
  grep -q "^ROCKETMQ_IMAGE=${IMG}$" .env || die "修改 .env 失败"
  docker image inspect "$IMG" >/dev/null 2>&1 || docker pull -q "$IMG" >/dev/null
  echo "镜像已改为 $IMG"
fi
docker compose up -d --force-recreate "$SVC"
