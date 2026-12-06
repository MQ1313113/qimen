#!/usr/bin/env bash
# 在目标节点上以 root 执行：升级前换镜像版本。用法：set-image.sh CH_IMAGE <镜像>（或 KEEPER_IMAGE）。
# 改同目录 .env 里的版本并确保镜像已在本机，随后的滚动重启按新版本重建容器。
set -euo pipefail
VAR=${1:-} IMG=${2:-}
case "$VAR" in CH_IMAGE|KEEPER_IMAGE) ;; *) echo "set-image.sh：变量名只能是 CH_IMAGE 或 KEEPER_IMAGE" >&2; exit 2 ;; esac
[ -n "$IMG" ] || { echo "set-image.sh：缺少镜像" >&2; exit 2; }
case "$IMG" in ''|*[!A-Za-z0-9._:/@-]*) echo "set-image.sh：镜像「${IMG}」含有不支持的字符" >&2; exit 2 ;; esac
cd "${BASE_DIR:?}"
[ -f .env ] || { echo "set-image.sh：$BASE_DIR/.env 不存在（还没有安装）" >&2; exit 1; }
sed -i "s#^${VAR}=.*#${VAR}=${IMG}#" .env
grep -q "^${VAR}=${IMG}$" .env || { echo "set-image.sh：修改 .env 失败" >&2; exit 1; }
docker image inspect "$IMG" >/dev/null 2>&1 || docker pull -q "$IMG"
echo "$VAR 已改为 $IMG"
