#!/usr/bin/env bash
# 在第一台 MinIO 节点上执行：确认管理员能登录；填了的话建好存储桶、业务账号。可以重复执行。
# 业务账号的密码从标准输入交给 mc（不上任何命令行）；每次都按部署里保存的密码重设一遍。
set -uo pipefail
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
if [ "${QIMEN_NODE_HOST:-}" != "$(first_minio)" ]; then exit 0; fi
[ -n "${ROOT_USER:-}" ] && [ -n "${ROOT_PASSWORD:-}" ] || die "缺少管理员账号或密码"
container_exists || die "容器 ${C} 不存在"

out=$(mc_ admin info local </dev/null 2>&1) || {
  case "$out" in
    *"Access Key Id"* | *"signature"* | *"Signature"* | *"access denied"* | *"Access Denied"*)
      die "用部署里的管理员账号登录不了 MinIO。多半是数据目录里的数据是以前留下的、当时的管理员账号密码和现在的不一样：把参数改回当时的，或者（数据不要了）清空各台的数据目录后重新安装" ;;
    *) die "连不上本机的 MinIO：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')" ;;
  esac
}
echo "管理员账号可以登录"

if [ -n "${BUCKET:-}" ]; then
  out=$(mc_ mb --ignore-existing "local/$BUCKET" </dev/null 2>&1) || die "建存储桶 ${BUCKET} 失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')"
  echo "存储桶 ${BUCKET} 已就绪"
fi

if [ -n "${APP_USER:-}" ]; then
  [ -n "${APP_PASSWORD:-}" ] || die "缺少业务账号密码"
  out=$(printf '%s\n' "$APP_PASSWORD" | mc_ admin user add local "$APP_USER" 2>&1) || die "建业务账号 ${APP_USER} 失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')"
  # 给它读写权限（内置的 readwrite：所有存储桶）。已经给过时 mc 会报错，所以以「查出来确实有」为准
  mc_ admin policy attach local readwrite --user "$APP_USER" </dev/null >/dev/null 2>&1 || true
  out=$(mc_ admin user info local "$APP_USER" </dev/null 2>&1) || die "查不出业务账号 ${APP_USER}：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')"
  case "$out" in
    *readwrite*) echo "业务账号 ${APP_USER} 已就绪（读写所有存储桶），密码和这个部署里保存的一致" ;;
    *) die "业务账号 ${APP_USER} 建好了，但读写权限没有给上：$(printf '%s' "$out" | tr '\n' ' ')" ;;
  esac
else
  echo "没有填业务账号：应用先用管理员账号，或者之后在参数里填上再点一次「安装」"
fi
