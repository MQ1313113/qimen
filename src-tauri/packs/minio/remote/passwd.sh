#!/usr/bin/env bash
# 「修改账号密码」这条命令的三步，在每台 MinIO 节点上以 root 执行：
#   passwd.sh change   业务账号：第一台节点上用管理员登录 → 把密码设成新的（账号不存在就新建并给读写权限）→ 用新密码真的连一次；
#                      验证不过就改回去。别的节点什么都不做（账号存在集群里，改一处全集群生效）。
#                      管理员：只做检查（每台：容器在、在响应；第一台：现在的管理员密码能登录），不改任何东西。
#   passwd.sh root     管理员：把 minio/minio.env 里的密码换成新的并重建容器（每台都做，而且要一起做——
#                      MinIO 节点之间也用管理员密码互相认证，新旧混着的时候它们互相不认）。业务账号：什么都不做。
#   passwd.sh verify   管理员：第一台上用新密码登录验证。业务账号：什么都不做（已经验证过了）。
# 环境变量：ACCOUNT（app / admin）、NEW_PASSWORD（引擎保证有值、字符集合规），以及清单里的参数。
# 密码不上任何命令行：给 mc 的连接地址经环境变量传进容器，业务账号的新密码走标准输入。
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
stage=${1:-}
case "$stage" in change | root | verify) ;; *) die "用法：passwd.sh change|root|verify" ;; esac
my_role minio || exit 0
NEW=${NEW_PASSWORD:-}
[ -n "$NEW" ] || die "没有收到新密码。没有改任何东西"
case "$NEW" in *[!A-Za-z0-9_.~-]*) die "新密码只能含字母、数字和 _ . ~ -（它要拼进连接地址）。没有改任何东西" ;; esac
if [ "${#NEW}" -lt 8 ] || [ "${#NEW}" -gt 64 ]; then die "新密码要 8～64 位（MinIO 自己要求至少 8 位）。没有改任何东西"; fi
FIRST=0
if [ "${QIMEN_NODE_HOST:-}" = "$(first_minio)" ]; then FIRST=1; fi
said() { printf '%s' "$1" | grep -v '^[[:space:]]*$' | tail -n 2 | cut -c1-300 | tr '\n' ' '; }
# 以某个账号的身份连本节点列一下存储桶：验证这组账号密码真的能用。连接地址经环境变量传进容器
login_as() { MC_HOST_qimencheck="http://$1:$2@127.0.0.1:$API" docker exec -i -e MC_HOST_qimencheck "$C" mc ls qimencheck </dev/null; }
admin_denied() {
  case "$1" in
    *"Access Key Id"* | *"signature"* | *"Signature"* | *"access denied"* | *"Access Denied"*) return 0 ;;
  esac
  return 1
}

case "${ACCOUNT:-}" in
  app) ;;
  admin) ;;
  *) die "不认识的账号：${ACCOUNT:-（空）}（只能是 app / admin）。没有改任何东西" ;;
esac

# ============================ 业务账号 ============================
if [ "$ACCOUNT" = app ]; then
  [ "$stage" = change ] || exit 0
  [ "$FIRST" = 1 ] || exit 0
  U=${APP_USER:-}
  [ -n "$U" ] || die "这个部署还没有填业务账号：先在「编辑部署」里填上「业务账号」。没有改任何东西"
  case "$U" in *[!A-Za-z0-9_.-]*) die "业务账号的名字不对：${U}。没有改任何东西" ;; esac
  [ "$U" != "${ROOT_USER:-}" ] || die "业务账号不能和管理员账号同名。没有改任何东西"
  [ -n "${ROOT_USER:-}" ] && [ -n "${ROOT_PASSWORD:-}" ] || die "缺少管理员账号或密码。没有改任何东西"
  container_exists || die "容器 ${C} 不存在（还没有安装，或者已经停止）。没有改任何东西"
  out=$(mc_ admin info local </dev/null 2>&1) || {
    if admin_denied "$out"; then die "用部署里的管理员账号登录不了 MinIO（改业务账号的密码要靠它）。没有改任何东西"; fi
    die "连不上本机的 MinIO：$(said "$out")。没有改任何东西"
  }
  existed=0
  if mc_ admin user info local "$U" </dev/null >/dev/null 2>&1; then existed=1; fi
  # 改回去：原来就有的账号把密码设回 Qimen 里保存的那个；这次新建的直接删掉
  undo() {
    if [ "$existed" = 1 ]; then
      if [ -n "${APP_PASSWORD:-}" ] && printf '%s\n' "$APP_PASSWORD" | mc_ admin user add local "$U" >/dev/null 2>&1; then
        echo "已经改回原来的密码（Qimen 里保存的那个）"
      else
        echo "没能改回去：现在服务里 ${U} 的密码是这次的新密码，而 Qimen 里保存的还是旧的。再点一次这条命令（填一个你知道的新密码）把两边对齐"
      fi
    else
      if mc_ admin user remove local "$U" </dev/null >/dev/null 2>&1; then
        echo "这次新建的账号 ${U} 已经删掉"
      else
        echo "这次新建的账号 ${U} 没能删掉，它现在的密码是这次的新密码，而 Qimen 里没有保存。再点一次这条命令把两边对齐"
      fi
    fi
  }
  out=$(printf '%s\n' "$NEW" | mc_ admin user add local "$U" 2>&1) || die "设置 ${U} 的密码失败：$(said "$out")。没有改成，原来的密码照旧"
  mc_ admin policy attach local readwrite --user "$U" </dev/null >/dev/null 2>&1 || true
  out=$(mc_ admin user info local "$U" </dev/null 2>&1) || die "密码设上了，但查不出账号 ${U}：$(said "$out")。$(undo)"
  case "$out" in
    *readwrite*) ;;
    *) die "账号 ${U} 的读写权限没有给上。$(undo)" ;;
  esac
  if ! out=$(login_as "$U" "$NEW" 2>&1); then
    die "密码设上了，但用新密码连不上：$(said "$out")。$(undo)"
  fi
  if [ "$existed" = 1 ]; then
    echo "业务账号 ${U} 的密码已经改成新的，并用新密码连接验证过。不用重启；正在用旧密码的应用要跟着改（新密码在部署页面上点「复制」）"
  else
    echo "业务账号 ${U} 原来不存在，已经新建（读写所有存储桶）并用新密码连接验证过。如果是改了账号名：原来那个名字的账号还在、密码没变，不用了请手工删（docker exec -it ${C} mc admin user remove …，或者在管理界面里删）"
  fi
  exit 0
fi

# ============================ 管理员 ============================
ENVF="${BASE_DIR:?}/minio/minio.env"
case "$stage" in
  change)
    # 只检查，不改：有一台不满足，就一台都不动
    [ -n "${ROOT_USER:-}" ] && [ -n "${ROOT_PASSWORD:-}" ] || die "缺少管理员账号或密码。没有改任何东西"
    container_exists || die "容器 ${C} 不存在（还没有安装，或者已经停止）。没有改任何东西"
    [ -f "$ENVF" ] || die "找不到 ${ENVF}（还没有安装？）。没有改任何东西"
    grep -q '^MINIO_ROOT_PASSWORD=' "$ENVF" || die "${ENVF} 里没有 MINIO_ROOT_PASSWORD 那一行（不是 Qimen 生成的？）。没有改任何东西"
    code=$(health_code live)
    [ "$code" = 200 ] || die "这台的 MinIO 没有在响应（健康接口返回 ${code}）$(container_said)。先点「状态」把它弄好再改密码。没有改任何东西"
    if [ "$FIRST" = 1 ]; then
      code=$(health_code cluster)
      [ "$code" = 200 ] || die "集群现在不能正常读写（健康接口返回 ${code}）：先点「状态」看是哪台有问题。没有改任何东西"
      out=$(mc_ admin info local </dev/null 2>&1) || {
        if admin_denied "$out"; then die "用 Qimen 里保存的管理员密码登录不了 MinIO（和服务里的不一样）。没有改任何东西；先把部署参数里的管理员密码改回服务里现在用的那个"; fi
        die "连不上本机的 MinIO：$(said "$out")。没有改任何东西"
      }
      echo "现在的管理员密码核对无误"
    fi
    echo "检查通过，接下来各台一起换密码并重建容器（期间服务会中断十几秒到一两分钟）"
    ;;
  root)
    [ -f "$ENVF" ] || die "找不到 ${ENVF}"
    tmp="$ENVF.qimen-new"
    ( umask 077; awk -v pw="$NEW" '/^MINIO_ROOT_PASSWORD=/{print "MINIO_ROOT_PASSWORD=" pw; next} {print}' "$ENVF" >"$tmp" ) || { rm -f "$tmp"; die "写不了 ${tmp}。这台没有改，密码照旧"; }
    if ! grep -qxF "MINIO_ROOT_PASSWORD=$NEW" "$tmp"; then rm -f "$tmp"; die "改 minio.env 失败。这台没有改，密码照旧"; fi
    chmod 600 "$tmp"
    cp -p "$ENVF" "$ENVF.qimen-prev" || { rm -f "$tmp"; die "备份 minio.env 失败。这台没有改，密码照旧"; }
    mv -f "$tmp" "$ENVF" || { rm -f "$tmp"; die "换不了 minio.env。这台没有改，密码照旧"; }
    cd "$BASE_DIR" || die "进不了 ${BASE_DIR}"
    if ! docker compose up -d --force-recreate minio; then
      die "minio.env 已经换成新密码，但重建容器失败（docker compose up）：这台现在运行着的还是旧密码。Qimen 里保存的密码没有变；点「安装」会按 Qimen 里保存的密码把各台统一回去"
    fi
    i=0
    while :; do
      if [ "$(health_code live)" = 200 ]; then break; fi
      if [ "$i" -ge "${QIMEN_WAIT_SECS:-180}" ]; then
        die "这台已经换成新密码并重建，但等了 ${QIMEN_WAIT_SECS:-180} 秒还没有开始响应$(container_said)。Qimen 里保存的密码没有变；点「安装」会按 Qimen 里保存的密码把各台统一回去"
      fi
      sleep "${QIMEN_WAIT_STEP:-3}"; i=$((i + ${QIMEN_WAIT_STEP:-3}))
    done
    rm -f "$ENVF.qimen-prev"
    echo "这台已经换成新的管理员密码并重建，开始响应了"
    ;;
  verify)
    [ "$FIRST" = 1 ] || exit 0
    if ! out=$(MC_HOST_local="http://${ROOT_USER:-}:$NEW@127.0.0.1:$API" docker exec -i -e MC_HOST_local "$C" mc admin info local </dev/null 2>&1); then
      die "各台都已经换成新的管理员密码、Qimen 里保存的也是新密码，但用新密码登录验证不了：$(said "$out")。先点「状态」看集群是不是都起来了"
    fi
    echo "管理员 ${ROOT_USER:-} 的密码已经改成新的，并用新密码登录验证过。管理界面和用管理员账号的工具要用新密码（在部署页面上点「复制」）"
    ;;
esac
exit 0
