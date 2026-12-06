#!/usr/bin/env bash
# 在目标节点上以 root 执行：把渲染出来的暂存目录（<BASE_DIR>/.incoming）放进部署目录。
# 同名文件覆盖、别的文件不动（不删目录：rocketmq/ 是按目录挂进容器的）；每个子目录的属主是挂载它的容器用户。
# broker.conf / namesrv.conf 要「滚动重启」才生效。
set -euo pipefail
die() { echo "apply: $*" >&2; exit 1; }
P_UID=3000   # apache/rocketmq 镜像里的 rocketmq 用户
case "${BASE_DIR:-}" in /) die "部署目录不能是 /" ;; /*) ;; *) die "部署目录必须是绝对路径" ;; esac
BASE_DIR=${BASE_DIR%/}
STAGE="$BASE_DIR/.incoming"
[ -d "$STAGE" ] || die "找不到暂存目录 ${STAGE}（生成配置那一步没有成功？）"
{ [ -f "$STAGE/docker-compose.yml" ] && [ -f "$STAGE/.env" ]; } || die "暂存目录不完整（缺 docker-compose.yml 或 .env），部署目录未改动"
chmod 700 "$BASE_DIR"
# 这次的配置里没有证书（TLS 关掉了）：以前放进去的证书和私钥不留着
if [ ! -d "$STAGE/rocketmq/tls" ]; then rm -rf "$BASE_DIR/rocketmq/tls"; fi
tar -C "$STAGE" -cf - . | tar -C "$BASE_DIR" -xf - --no-same-owner
chmod 600 "$BASE_DIR/.env"
for d in "$BASE_DIR"/*/; do
  [ -d "$d" ] || continue
  d=${d%/}
  case "${d##*/}" in
    public) chown -R 0:0 "$d"; chmod -R a+rX "$d" ;;
    dashboard) chown -R 0:0 "$d"; chmod -R u=rwX,go= "$d" ;;   # dashboard 镜像以 root 运行
    *) chown -R "$P_UID:$P_UID" "$d"; chmod -R u=rwX,go= "$d" ;;
  esac
done
rm -rf "$STAGE"
echo "配置已同步到 $BASE_DIR"
