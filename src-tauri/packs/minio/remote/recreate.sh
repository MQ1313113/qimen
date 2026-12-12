#!/usr/bin/env bash
# 在一台节点上以 root 执行：重建容器，让新配置（或新镜像）生效。
#   recreate.sh minio     重建 MinIO：先确认停掉这台之后集群还能读写（不能就不动），重建，等它重新响应
#   recreate.sh haproxy   重建入口
# 环境变量 IMAGE 有值时（滚动升级）先把 .env 里的 MinIO 镜像换掉。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
# ---- 节点清单（每行「地址 SSH端口 角色」）----
N_HOST=(); N_ROLES=(); NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF_NODES
${QIMEN_NODES:-}
EOF_NODES
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
first_minio() { local i; for i in $(idx_with_role minio); do echo "${N_HOST[$i]}"; return 0; done; }
C="minio${QIMEN_SUFFIX:-}"
API=${API_PORT:-9002}
# 容器在不在：看退出码，不看输出（新版 Docker 查不到容器时会往标准输出打一个空行）
container_exists() { docker inspect "$C" >/dev/null 2>&1; }
# 问健康接口（不要账号）。输出 HTTP 状态码；问不到是 000。
# 先从服务器上问：不依赖镜像里有没有 curl（官方镜像从 Docker Hub 撤掉之后，各家重新打的镜像里不一定带）；
# 单机集群里节点的端口在它自己的内部地址上。服务器上问不到（没装 curl、被拦）再进容器用它自带的 curl 问。
health_code() {
  local out="" at=127.0.0.1
  if [ "${QIMEN_LAYOUT:-}" = local ] && [ -n "${QIMEN_NODE_HOST:-}" ]; then at=$QIMEN_NODE_HOST; fi
  if command -v curl >/dev/null 2>&1; then
    out=$(curl -s -o /dev/null -m 5 -w '%{http_code}' "http://$at:$API/minio/health/$1" 2>/dev/null) || true
    out=$(printf '%s' "$out" | tr -d '[:space:]')
  fi
  case "$out" in
    [1-9][0-9][0-9]) echo "$out"; return 0 ;;
  esac
  out=$(docker exec "$C" curl -s -o /dev/null -m 5 -w '%{http_code}' "http://127.0.0.1:$API/minio/health/$1" 2>/dev/null) || true
  out=$(printf '%s' "$out" | tr -d '[:space:]')
  case "$out" in [1-9][0-9][0-9]) echo "$out" ;; *) echo 000 ;; esac
}
# 容器起不来时它最后说了什么（一行）：优先挑报错的
container_said() {
  local out said
  out=$(docker logs --tail 60 "$C" 2>&1) || return 0
  said=$(printf '%s\n' "$out" | grep -i -e error -e fatal -e 'unable' -e 'invalid' -e 'denied' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  if [ -z "$said" ]; then
    said=$(printf '%s\n' "$out" | grep -v '^[[:space:]]*$' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  fi
  if [ -n "$said" ]; then printf '%s' "；它最后的输出：${said}"; fi
  return 0
}
# 在容器里用它自带的 mc，以管理员身份连本节点。账号密码经环境变量传进容器（docker 的命令行上没有），不落盘
mc_() { MC_HOST_local="http://${ROOT_USER:-}:${ROOT_PASSWORD:-}@127.0.0.1:$API" docker exec -i -e MC_HOST_local "$C" mc "$@"; }
svc=${1:-}
case "$svc" in minio | haproxy) ;; *) die "用法：recreate.sh minio|haproxy" ;; esac
[ -f "${BASE_DIR:?}/.env" ] || die "$BASE_DIR/.env 不存在（还没有安装）"
cd "$BASE_DIR"

if [ "$svc" = haproxy ]; then
  docker compose up -d --force-recreate haproxy || die "重建入口失败"
  echo "入口已重建"
  exit 0
fi

# 多台时：问 MinIO「这台下线的话还够不够数」。412 = 不够，不动它；别的回答（包括问不出来）也不动
# 这台自己本来就没在响应时不用问：它已经不在线了，重建它不会让情况更糟
if [ "$(count_role minio)" -gt 1 ] && container_exists && [ "$(health_code live)" = 200 ]; then
  code=$(health_code 'cluster?maintenance=true')
  case "$code" in
    200) ;;
    412) die "现在停掉这台，在线的硬盘就不够数了（别的节点或硬盘有不在线的）。没有动它；先点「状态」看是哪台有问题" ;;
    *) die "问不出「停掉这台行不行」（健康接口返回 ${code}）。没有动它" ;;
  esac
fi

IMG=${IMAGE:-}
if [ -n "$IMG" ]; then
  case "$IMG" in *[!A-Za-z0-9._/:@-]*) die "镜像名不对：${IMG}" ;; esac
  tmp=$(mktemp .env.XXXXXX)
  awk -v img="$IMG" '/^MINIO_IMAGE=/{print "MINIO_IMAGE=" img; next} {print}' .env >"$tmp"
  grep -q "^MINIO_IMAGE=${IMG}\$" "$tmp" || { rm -f "$tmp"; die "修改 .env 失败"; }
  chmod 600 "$tmp"; mv -f "$tmp" .env
  echo "镜像换成 ${IMG}"
fi
docker compose up -d --force-recreate minio || die "重建 MinIO 失败（docker compose up）"
i=0
while :; do
  if [ "$(health_code live)" = 200 ]; then break; fi
  if [ "$i" -ge "${QIMEN_WAIT_SECS:-180}" ]; then die "重建之后等了 ${QIMEN_WAIT_SECS:-180} 秒，MinIO 还没有开始响应$(container_said)"; fi
  sleep "${QIMEN_WAIT_STEP:-3}"; i=$((i + ${QIMEN_WAIT_STEP:-3}))
done
echo "MinIO 已重建并开始响应"
