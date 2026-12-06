#!/usr/bin/env bash
# 在一台 EMQX 节点上以 root 执行：重建 emqx 容器（滚动重启 / 滚动升级的每一台都走这里）。
# 环境变量 IMAGE 有值时先把镜像换成它（升级），没有就按现有版本重建（重启）。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
cd "${BASE_DIR:?}"
[ -f .env ] || die "$BASE_DIR/.env 不存在（还没有安装）"
IMG=${IMAGE:-}
if [ -n "$IMG" ]; then
  case "$IMG" in *[!A-Za-z0-9._:/@-]*) die "镜像「${IMG}」含有不支持的字符" ;; esac
  tag=${IMG##*:}
  case "$tag" in latest|"$IMG") die "镜像 $IMG 必须写明版本号（如 emqx/emqx:5.8.9），不能用 latest" ;; esac
  # 5.9 起改为 BSL 许可，默认只允许单节点：没有 License 就不能升上去
  major=$(echo "$tag" | sed -n 's/^\([0-9]*\)\..*/\1/p'); minor=$(echo "$tag" | sed -n 's/^[0-9]*\.\([0-9]*\).*/\1/p')
  if ! { is_uint "$major" && is_uint "$minor"; } || [ "$major" -gt 5 ] || { [ "$major" -eq 5 ] && [ "$minor" -ge 9 ]; }; then
    [ -n "${EMQX_LICENSE:-}" ] || die "$IMG 属于 5.9+（BSL 许可），组集群必须先在部署参数里填写 License；免费集群请用 5.8.x"
  fi
  sed -i "s#^EMQX_IMAGE=.*#EMQX_IMAGE=${IMG}#" .env
  grep -q "^EMQX_IMAGE=${IMG}$" .env || die "修改 .env 失败"
  docker image inspect "$IMG" >/dev/null 2>&1 || docker pull -q "$IMG"
  echo "镜像已改为 $IMG"
fi
docker compose up -d --force-recreate emqx
