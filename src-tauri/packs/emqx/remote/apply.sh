#!/usr/bin/env bash
# 在目标节点上以 root 执行：把渲染出来的暂存目录（<BASE_DIR>/.incoming）放进部署目录。
# 和原来的 push 同一种做法：同名文件覆盖、别的文件不动，然后设好属主和权限。
# （emqx.conf 是按单个文件挂进容器的，运行中的 EMQX 不会读到新内容，要「滚动重启」才生效；
#   haproxy 是按目录挂载的，平滑 reload 就能用上新配置。）
set -euo pipefail
die() { echo "apply: $*" >&2; exit 1; }
EMQX_UID=1000
case "${BASE_DIR:-}" in /) die "部署目录不能是 /" ;; /*) ;; *) die "部署目录必须是绝对路径" ;; esac
BASE_DIR=${BASE_DIR%/}
STAGE="$BASE_DIR/.incoming"
[ -d "$STAGE" ] || die "找不到暂存目录 ${STAGE}（生成配置那一步没有成功？）"
# 渲染中断时暂存目录不完整，此时什么都不动
{ [ -f "$STAGE/docker-compose.yml" ] && [ -f "$STAGE/.env" ]; } || die "暂存目录不完整（缺 docker-compose.yml 或 .env），部署目录未改动"

chmod 700 "$BASE_DIR"
# 这次的配置里没有证书（TLS 关掉了）：以前放进去的证书和私钥不留着
if [ ! -d "$STAGE/emqx/certs" ]; then rm -rf "$BASE_DIR/emqx/certs"; fi
tar -C "$STAGE" -cf - . | tar -C "$BASE_DIR" -xf - --no-same-owner
chmod 600 "$BASE_DIR/.env"
if [ -d "$BASE_DIR/emqx" ]; then chown -R "$EMQX_UID:$EMQX_UID" "$BASE_DIR/emqx"; chmod -R u=rwX,go= "$BASE_DIR/emqx"; fi
if [ -d "$BASE_DIR/haproxy" ]; then chmod -R u=rwX,go= "$BASE_DIR/haproxy"; fi
rm -rf "$STAGE"
echo "配置已同步到 $BASE_DIR"
