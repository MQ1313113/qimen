#!/usr/bin/env bash
# 在目标节点上以 root 执行：把要用的镜像准备好。
#   pull.sh            安装时：本节点 compose 文件里用到的全部镜像
#   pull.sh <镜像>     升级时：指定的那个镜像
# 没选「离线镜像包」：安装时照旧 docker compose pull；升级时什么都不做（重建容器的脚本自己会拉）。
# 选了「离线镜像包」（前一步已经传到 <部署目录>/.images/ 下）：绝不联网——本机缺镜像就从包里 docker load，
# 导入后还缺就报出缺哪几个。这个脚本在五个 Compose 部署的包里内容相同，改动时一起改。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
[ -n "${BASE_DIR:-}" ] || die "缺少 BASE_DIR"
cd "$BASE_DIR"
TAR=${IMAGE_TAR:-}

if [ -z "$TAR" ]; then
  if [ $# -eq 0 ]; then docker compose pull -q; fi
  exit 0
fi

case "$TAR" in */* | .* | -*) die "离线镜像包的文件名不对：${TAR}" ;; esac
if [ $# -gt 0 ]; then
  want="$*"
else
  want=$(docker compose config --images) || die "读不出本节点要用哪些镜像（docker compose config --images 失败；Docker Compose 版本太老？）"
  [ -n "$want" ] || die "本节点的 compose 文件里没有任何镜像"
fi
missing_of() {
  local img out=""
  for img in $want; do
    if ! docker image inspect "$img" >/dev/null 2>&1; then out="$out $img"; fi
  done
  echo "$out"
}
missing=$(missing_of)
if [ -z "$missing" ]; then
  echo "要用的镜像本机都已经有了，不用导入"
  exit 0
fi
file="$BASE_DIR/.images/$TAR"
[ -f "$file" ] || die "离线镜像包没有传到这台节点：${file}"
echo "从离线镜像包 ${TAR} 导入（本机缺：${missing# }）..."
docker load -i "$file" >/dev/null || die "导入离线镜像包失败：${file}"
missing=$(missing_of)
[ -z "$missing" ] || die "离线镜像包里没有这些镜像：${missing# }。请用 docker save 把它们一起导出到同一个包里（镜像名和版本要和参数里写的一模一样）"
echo "镜像已从离线镜像包导入"
