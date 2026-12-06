#!/usr/bin/env bash
# 在目标节点上以 root 执行：把渲染出来的暂存目录（<BASE_DIR>/.incoming）放进部署目录，rabbit 节点再写好 Erlang cookie。
# 同名文件覆盖、别的文件不动；rabbitmq/ 归容器里的 rabbitmq 用户，其余（haproxy、keepalived）归 root。
# rabbitmq.conf 要「滚动重启」才生效。
set -euo pipefail
die() { echo "apply: $*" >&2; exit 1; }
P_UID=999   # 官方镜像里的 rabbitmq 用户
case "${BASE_DIR:-}" in /) die "部署目录不能是 /" ;; /*) ;; *) die "部署目录必须是绝对路径" ;; esac
BASE_DIR=${BASE_DIR%/}
STAGE="$BASE_DIR/.incoming"
[ -d "$STAGE" ] || die "找不到暂存目录 ${STAGE}（生成配置那一步没有成功？）"
{ [ -f "$STAGE/docker-compose.yml" ] && [ -f "$STAGE/.env" ]; } || die "暂存目录不完整（缺 docker-compose.yml 或 .env），部署目录未改动"
is_rabbit=0
case ",${QIMEN_NODE_ROLES:-}," in *,rabbit,*) is_rabbit=1 ;; esac
# Erlang cookie 必须在全部节点一致。空的 cookie 写下去，RabbitMQ 重启后直接起不来（Too short cookie string），
# 所以在动任何文件之前先确认它不是空的
if [ "$is_rabbit" = 1 ] && [ -z "${ERLANG_COOKIE:-}" ]; then die "节点间 Cookie 是空的，拒绝下发（部署目录未改动）"; fi

chmod 700 "$BASE_DIR"
# 这次的配置里没有证书（TLS 关掉了）：以前放进去的证书和私钥不留着
if [ ! -d "$STAGE/rabbitmq/tls" ]; then rm -rf "$BASE_DIR/rabbitmq/tls"; fi
tar -C "$STAGE" -cf - . | tar -C "$BASE_DIR" -xf - --no-same-owner
chmod 600 "$BASE_DIR/.env"
for d in "$BASE_DIR"/*/; do
  [ -d "$d" ] || continue
  d=${d%/}
  case "${d##*/}" in
    rabbitmq) chown -R "$P_UID:$P_UID" "$d" ;;
    *) chown -R 0:0 "$d" ;;
  esac
  chmod -R u=rwX,go= "$d"
done
rm -rf "$STAGE"
echo "配置已同步到 $BASE_DIR"

if [ "$is_rabbit" = 1 ]; then
  # 先写临时文件、设好属主和权限，再改名换上去：不会出现半截的或别人可读的 cookie
  f="${DATA_DIR:?}/data/.erlang.cookie"
  mkdir -p "$DATA_DIR/data"
  ( umask 077; printf '%s' "$ERLANG_COOKIE" >"$f.tmp" )
  chown "$P_UID:$P_UID" "$f.tmp"
  chmod 400 "$f.tmp"
  mv -f "$f.tmp" "$f"
  echo "节点间 Cookie 已写入 $f"
fi
