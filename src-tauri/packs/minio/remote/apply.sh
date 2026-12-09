#!/usr/bin/env bash
# 在目标节点上以 root 执行：把渲染出来的暂存目录（<BASE_DIR>/.incoming）放进部署目录。
# 同名文件覆盖、别的文件不动。改过的配置要「滚动重启」才生效。
#
# 一条底线：MinIO 装好之后，节点和每台的硬盘数不能改（硬盘的分组在第一次启动时就定下来了，
# 换一份列表启动它会拒绝，或者更糟——认不出原来的数据）。所以这里发现列表变了、而数据目录里已经有 MinIO 的数据时，直接拒绝。
set -euo pipefail
die() { echo "apply: $*" >&2; exit 1; }
case "${BASE_DIR:-}" in /) die "部署目录不能是 /" ;; /*) ;; *) die "部署目录必须是绝对路径" ;; esac
BASE_DIR=${BASE_DIR%/}
STAGE="$BASE_DIR/.incoming"
[ -d "$STAGE" ] || die "找不到暂存目录 ${STAGE}（生成配置那一步没有成功？）"
{ [ -f "$STAGE/docker-compose.yml" ] && [ -f "$STAGE/.env" ]; } || die "暂存目录不完整（缺 docker-compose.yml 或 .env），部署目录未改动"

old="$BASE_DIR/minio/endpoints.txt"
new="$STAGE/minio/endpoints.txt"
if [ -f "$old" ] && [ -f "$new" ] && ! cmp -s "$old" "$new" && [ -d "${DATA_DIR:-/nonexistent}/data1/.minio.sys" ]; then
  echo "原来的硬盘列表：" >&2; sed 's/^/  /' "$old" >&2
  echo "现在算出来的：" >&2; sed 's/^/  /' "$new" >&2
  die "MinIO 装好之后不能改节点和每台的硬盘数（数据目录里已经有数据了）。请把部署里的服务器和「每台的硬盘数」改回原来的；部署目录未改动"
fi

chmod 700 "$BASE_DIR"
tar -C "$STAGE" -cf - . | tar -C "$BASE_DIR" -xf - --no-same-owner
chmod 600 "$BASE_DIR/.env"
for d in "$BASE_DIR"/*/; do
  [ -d "$d" ] || continue
  d=${d%/}
  chown -R 0:0 "$d"
  chmod -R u=rwX,go= "$d"
done
# 这台不再是入口 / 不再是 MinIO 节点时，以前的配置不留着
if [ ! -d "$STAGE/haproxy" ]; then rm -rf "$BASE_DIR/haproxy"; fi
rm -rf "$STAGE"
echo "配置已同步到 $BASE_DIR"
