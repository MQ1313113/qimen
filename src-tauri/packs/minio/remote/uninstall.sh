#!/usr/bin/env bash
# 卸载：把这台服务器上这套部署的容器停掉并移除。在目标服务器上以 root 执行，每个节点各做一遍。
# 这个脚本在六个 Compose 部署的包（ClickHouse / EMQX / Kafka / RocketMQ / RabbitMQ / MinIO）里内容相同，改动时一起改。
#
#   uninstall.sh [数据目录 …]
#
# 默认只动容器：数据目录、部署目录（配置、证书、离线镜像包）都留着，再点「安装」会接着用。
# PURGE=true（用户勾了「同时删除数据」）时把参数里列的数据目录和部署目录一起删掉，不可恢复。
# 不删镜像（别的部署可能在用），不动防火墙里已经放行的端口。
set -euo pipefail
H=$(hostname 2>/dev/null || echo node)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
is_yes() { case "${1:-}" in yes | y | true | 1) return 0 ;; esac; return 1; }
if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then die "需要 root 权限"; fi   # QIMEN_ALLOW_NONROOT 只给离线测试用
[ -n "${BASE_DIR:-}" ] || die "缺少参数 BASE_DIR"

# 要删的目录必须是规整的绝对路径、至少两层（/data/clickhouse 可以，/data 不行），而且不是系统目录
safe_dir() {
  local d=$1
  case "$d" in /*) ;; *) return 1 ;; esac
  case "$d" in *//* | */./* | */../* | */. | */.. | *" "* | *'*'* | *'?'*) return 1 ;; esac
  d=${d%/}
  case "$d" in
    '' | /bin* | /boot* | /dev* | /etc* | /lib* | /proc* | /root | /run* | /sbin* | /sys* | /usr | /usr/bin* | /usr/lib* | /usr/sbin* | /usr/share* | /var | /var/lib | /var/log | /var/lib/docker* | /home) return 1 ;;
  esac
  # 至少两层：去掉开头的 / 之后还要有一个 /
  case "${d#/}" in */*) return 0 ;; esac
  return 1
}
BASE=${BASE_DIR%/}
safe_dir "$BASE" || die "部署目录不对，不敢动：${BASE_DIR}"
PURGE_DIRS=()
for d in "$@"; do
  [ -n "$d" ] || continue
  PURGE_DIRS[${#PURGE_DIRS[@]}]=${d%/}
done
if is_yes "${PURGE:-false}"; then
  # 先全部检查完再动手：有一个目录不对就一个都不删
  for d in ${PURGE_DIRS[@]+"${PURGE_DIRS[@]}"}; do
    safe_dir "$d" || die "数据目录「${d}」不能整个删掉（要是至少两层的绝对路径，如 /data/服务名，且不是系统目录）。什么都没有动：不勾「同时删除数据」可以只卸载容器，数据请手工处理"
  done
fi

# ---- 容器 ----
if [ -f "$BASE/docker-compose.yml" ]; then
  command -v docker >/dev/null 2>&1 || die "这台服务器上找不到 docker 命令，没法移除容器。什么都没有动"
  log "停止并移除这套部署的容器..."
  ( cd "$BASE" && docker compose down -t "${QIMEN_DOWN_TIMEOUT:-60}" --remove-orphans ) || die "移除容器失败（docker compose down）。数据和配置都没有动"
  left=""
  if out=$(cd "$BASE" && docker compose ps -aq 2>/dev/null); then left=$(printf '%s' "$out" | tr -d '[:space:]'); fi
  [ -z "$left" ] || die "还有容器没有移除掉（docker compose ps -a 还列得出来）。数据和配置都没有动"
  log "容器已移除"
else
  log "这台服务器上没有这套部署的容器配置（${BASE}/docker-compose.yml 不在）：没有装过，或者已经卸载了"
fi

# ---- 单机集群的内部网络：最后一个节点卸完才删得掉，前面几个节点删不掉是正常的 ----
if [ "${QIMEN_LAYOUT:-}" = local ] && command -v docker >/dev/null 2>&1; then
  case "${LOCAL_SUBNET:-}" in
    '' | *[!0-9.]*) ;;
    *)
      net="qimen-$(echo "$LOCAL_SUBNET" | tr . -)"
      if docker network inspect "$net" >/dev/null 2>&1; then
        if docker network rm "$net" >/dev/null 2>&1; then log "内部网络 ${net} 已删除"; fi
      fi
      ;;
  esac
fi

# ---- 数据和配置 ----
if is_yes "${PURGE:-false}"; then
  for d in ${PURGE_DIRS[@]+"${PURGE_DIRS[@]}"}; do
    if [ -e "$d" ]; then rm -rf -- "$d" || die "删除 ${d} 失败"; log "已删除数据目录 ${d}"; fi
  done
  rm -rf -- "$BASE" || die "删除 ${BASE} 失败"
  log "已删除部署目录 ${BASE}"
  # 单机集群：每个节点的目录是「<目录>/n1」这样的，全卸完后把空的上一层也收掉
  if [ -n "${QIMEN_INSTANCE:-}" ]; then
    for d in ${PURGE_DIRS[@]+"${PURGE_DIRS[@]}"} "$BASE"; do rmdir -- "$(dirname "$d")" 2>/dev/null || true; done
  fi
  log "已卸载，数据和配置都删掉了（镜像没有删；防火墙里放行过的端口没有动）"
else
  kept="$BASE"
  for d in ${PURGE_DIRS[@]+"${PURGE_DIRS[@]}"}; do kept="${kept}、${d}"; done
  log "已卸载（只移除了容器）。数据和配置都留着：${kept}——再点「安装」会接着用；确定不要了，重新点「卸载」并勾「同时删除数据」"
fi
