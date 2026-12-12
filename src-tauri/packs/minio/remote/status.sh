#!/usr/bin/env bash
# 在每台节点上执行（只读）：容器状态、这台在不在响应；第一台 MinIO 节点再打印整个集群的情况（各台、各盘在不在线）。
set -uo pipefail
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
h=${QIMEN_NODE_HOST:?}
echo "== ${h}（${QIMEN_NODE_ROLES:-}）=="
docker ps -a --filter name="^minio.*${QIMEN_SUFFIX:-}\$" --format '  {{.Names}}：{{.Status}}' 2>/dev/null || echo "  Docker 不可用"
# 各容器现在用了多少内存 / 上限多少（没设上限时「上限」显示的是整台机器的内存）。查不出来不影响别的
names=$(docker ps --filter name="^minio.*${QIMEN_SUFFIX:-}\$" --format '{{.Names}}' 2>/dev/null) || names=""
if [ -n "$names" ]; then
  # shellcheck disable=SC2086
  docker stats --no-stream --format '  内存 {{.Name}}：{{.MemUsage}}（{{.MemPerc}}）' $names 2>/dev/null || true
fi
my_role minio || exit 0
if ! container_exists; then echo "  容器 ${C} 不存在（还没有安装，或者已经停止并移除）"; exit 0; fi
code=$(health_code live)
if [ "$code" != 200 ]; then
  echo "  这台的 MinIO 没有在响应（健康接口返回 ${code}）$(container_said)"
  echo "  —— ${C} 最后 30 行输出 ——"
  docker logs --tail 30 "$C" 2>&1 | cut -c1-400 | sed 's/^/    /' || true
  exit 0
fi
case "$(health_code cluster)" in
  200) echo "  这台在响应；从这台看，集群可以正常读写" ;;
  *) echo "  这台在响应；但从这台看，在线的硬盘不够数，集群现在写不了" ;;
esac
[ "$h" = "$(first_minio)" ] || exit 0
echo "== 集群 =="
out=$(mc_ admin info local </dev/null 2>&1) || { echo "  查不出来（用部署里的管理员账号登录不了？）：$(printf '%s' "$out" | tail -n 1)"; exit 0; }
printf '%s\n' "$out" | sed '/^[[:space:]]*$/d; s/^/  /'
exit 0
