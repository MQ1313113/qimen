#!/usr/bin/env bash
# 在一台 controller / broker 节点上以 root 执行：重建 kafka 容器（滚动重启 / 滚动升级的每一台都走这里）。
# 环境变量 IMAGE 有值时先把镜像换成它（升级），没有就按现有版本重建（重启）。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
cd "${BASE_DIR:?}"
[ -f .env ] || die "$BASE_DIR/.env 不存在（还没有安装）"
IMG=${IMAGE:-}
if [ -n "$IMG" ]; then
  case "$IMG" in *[!A-Za-z0-9._:/@-]*) die "镜像「${IMG}」含有不支持的字符" ;; esac
  sed -i "s#^KAFKA_IMAGE=.*#KAFKA_IMAGE=${IMG}#" .env
  grep -q "^KAFKA_IMAGE=${IMG}$" .env || die "修改 .env 失败"
  docker image inspect "$IMG" >/dev/null 2>&1 || docker pull -q "$IMG" >/dev/null
  echo "镜像已改为 $IMG"
fi
docker compose up -d --force-recreate kafka
