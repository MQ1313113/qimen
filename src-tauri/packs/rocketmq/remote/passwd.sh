#!/usr/bin/env bash
# 修改账号密码。由 Qimen 的部署引擎经标准输入送到节点上以 root 执行。
#   passwd.sh change   在第一台 namesrv 上：ACCOUNT=app 时到每台 broker 上把业务账号的密码改成 NEW_PASSWORD
#                      （账号是每台 broker 各存一份的），再用新密码到每台 broker 上真的认证一次；
#                      哪台上没有这个账号就在那台上新建并授权。ACCOUNT=ui 时这里只做检查。
#   passwd.sh ui       在管理界面节点上（配置已经按新密码重新生成之后）：重建管理界面的容器，用新密码登录验证。
# 这一步成功之后引擎才把新密码存进部署。管理员账号不在这里改：broker 之间、Proxy、管理界面都拿它互相认证，见 README。
#
# 已知限制（和 setup-user.sh 一样）：mqadmin 只能从命令行收密码。密码放在环境变量里传进容器（不出现在服务器上 docker 的命令行里），
# 但容器里 mqadmin 那个 Java 进程自己的命令行上还是会带着它，持续一两秒。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
# ---- 节点清单（每行「内网IP SSH端口 角色 broker组名」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); NODE_COUNT=0
while read -r host _ roles a1 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do if [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ]; then SELF=$i; break; fi; done
my_group() { if [ -n "$SELF" ]; then echo "${N_A1[$SELF]}"; fi; }
broker_groups() { local i; for i in $(idx_with_role broker); do echo "${N_A1[$i]}"; done | sort -u; }
group_size() { local i n=0; for i in $(idx_with_role broker); do if [ "${N_A1[$i]}" = "$1" ]; then n=$((n + 1)); fi; done; echo "$n"; }
# ---- mqadmin：在本机的 RocketMQ 容器里以管理员身份执行（凭据是容器里的 tools.yml，不进命令行）----
NS_ADDR=$(hosts_with_role namesrv "${NAMESRV_PORT:-9876}" ";")
# 本机用哪个容器：有 broker 用 broker，其次 namesrv，再次 proxy
# 在哪个容器里跑 mqadmin：本节点担任的角色里**现在在运行的**那个（broker 优先，其次 namesrv、proxy）。
# 只按角色挑不行：单节点部署时这台既是 namesrv 又是 broker，而安装是先起 namesrv、等 Controller 选出 leader、
# 再起 broker——等的时候 broker 的容器还不存在（2026-12-09 用户真机上「No such container: rmq-broker」）
rmq_container() {
  local c want=""
  if my_role broker; then want="$want rmq-broker"; fi
  if my_role namesrv; then want="$want rmq-namesrv"; fi
  want="$want rmq-proxy"
  for c in $want; do
    if [ "$(docker inspect -f '{{.State.Running}}' "$c${QIMEN_SUFFIX:-}" 2>/dev/null | tr -d '[:space:]')" = true ]; then echo "$c${QIMEN_SUFFIX:-}"; return 0; fi
  done
  # 一个都没在运行：还是报出按角色该用的那个，后面的报错才看得懂
  for c in $want; do echo "$c${QIMEN_SUFFIX:-}"; return 0; done
}
# mqadmin 自己的退出码不可靠，调用方一律按输出判断；这里返回非 0 只表示「根本没跑起来」（容器不存在 / 没在运行）
mqadmin() { docker exec "$(rmq_container)" bash -c "cd \$ROCKETMQ_HOME/bin && { ./mqadmin $* 2>&1 | grep -v -e '^OpenJDK' -e 'RocketMQLog:WARN'; true; }"; }
# Controller 的 leader 地址（挨个问每台 namesrv，问到为止）。返回：0 并输出地址；1 还没有选出 leader；2 查不出来
controller_leader() {
  local i out l
  for i in $(idx_with_role namesrv); do
    out=$(mqadmin "getControllerMetaData -a '${N_HOST[$i]}:${CONTROLLER_PORT:-9878}'") || return 2
    l=$(printf '%s\n' "$out" | awk -F'\t' '/#ControllerLeaderAddress/{print $2}' | tr -d ' \r')
    if [ -n "$l" ] && [ "$l" != null ]; then echo "$l"; return 0; fi
  done
  return 1
}
# sync_state <组名>：输出「主地址 同步副本数」（向 Controller leader 查）。返回值同 controller_leader
sync_state() {
  local l out rc=0
  l=$(controller_leader) || rc=$?
  [ $rc -eq 0 ] || return $rc
  out=$(mqadmin "getSyncStateSet -a '$l' -b $1") || return 2
  printf '%s\n' "$out" | awk -F'\t' '/#MasterAddr/{m=$2} /#SyncStateSetNums/{s=$2} END{gsub(/ /,"",m); gsub(/[ \r]/,"",s); print (m==""?"-":m), (s==""?0:s)}'
}
# group_state <组名>：这个 broker 组有主、且同步副本数达到组里的台数。0 是；1 不是（原因）；2 查不出来
group_state() {
  local g=$1 st rc=0 want
  st=$(sync_state "$g") || rc=$?
  if [ $rc -eq 1 ]; then echo "Controller 还没有选出 leader"; return 1; fi
  if [ $rc -ne 0 ]; then echo "查询 broker 组 ${g} 的同步状态失败（容器没在运行？）"; return 2; fi
  want=$(group_size "$g")
  # shellcheck disable=SC2086
  set -- $st
  if [ "${1:--}" = - ] || [ "${1:-}" = null ]; then echo "broker 组 ${g} 还没有选出主"; return 1; fi
  if ! is_uint "${2:-}" || [ "$2" -lt "$want" ]; then echo "broker 组 ${g} 的同步副本 ${2:-0}/${want}（主 $1）"; return 1; fi
  return 0
}
# container_state <容器名>：0 健康；1 不健康；2 容器不存在
container_state() {
  local st
  st=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}' "$1" 2>/dev/null) || { echo "容器 $1 不存在"; return 2; }
  st=$(printf '%s' "$st" | tr -d '[:space:]')
  case "$st" in healthy|running) return 0 ;; esac
  echo "容器 $1 状态 ${st}$(container_why "$1")；日志在 ${DATA_DIR:-/data/rocketmq}/ 下的 logs-* 目录"
  return 1
}
# container_why <容器名>：容器不健康时，把「为什么」接在状态后面（一行）：有没有在反复重启、是不是内存不够被系统杀掉、
# 进程退出前最后说了什么。只读；什么都查不出来就什么都不说。
# （2026-12-09 用户真机上 rmq-proxy 一直是 starting：只说状态看不出原因，要用户自己上服务器翻日志）
container_why() {
  local info n oom said
  info=$(docker inspect -f '{{.RestartCount}} {{.State.OOMKilled}} {{.State.ExitCode}}' "$1" 2>/dev/null) || return 0
  # shellcheck disable=SC2086
  set -- "$1" $info
  n=${2:-0}; oom=${3:-false}
  case "$n" in ''|*[!0-9]*) n=0 ;; esac
  if [ "$oom" = true ]; then
    printf '%s' "，内存不够、被系统杀掉了（这台服务器上别的服务占的内存太多，或者给它的堆太大）"
  elif [ "$n" -gt 0 ]; then
    printf '%s' "，进程一启动就退出、已经自己重启了 ${n} 次（上次退出码 ${4:-?}）"
  fi
  # 进程最后的输出：优先挑报错的那几行（Java 的异常栈很长，最后几行通常只是调用位置）
  said=$(docker logs --tail 80 "$1" 2>&1 | grep -v -e '^OpenJDK' -e '^[[:space:]]*$' -e '^[[:space:]]*at ' | grep -i -e exception -e error -e 'caused by' -e fail -e 'cannot' -e 'denied' -e 'in use' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  if [ -z "$said" ]; then
    said=$(docker logs --tail 80 "$1" 2>&1 | grep -v -e '^OpenJDK' -e '^[[:space:]]*$' | tail -n 3 | cut -c1-300 | tr '\n' '|' | sed 's/|$//; s/|/ ‖ /g') || said=""
  fi
  if [ -n "$said" ]; then printf '%s' "；它最后的输出：${said}"; fi
  return 0
}
action=${1:-change}
ACCOUNT=${ACCOUNT:-app}
NEW=${NEW_PASSWORD:-}
STEP=${QIMEN_PASSWD_STEP:-3}       # 只给离线测试用
UI_WAIT=${QIMEN_UI_WAIT_SECS:-240}
safe_name() { case "$2" in '' | *[!A-Za-z0-9_.-]*) die "$1「$2」写法不对（只能含字母、数字和 _ . -）。没有改任何东西" ;; esac; }
safe_password() {
  case "$2" in '' | *[!A-Za-z0-9_@+.:-]*) die "$1 里有不能用的字符（只能含字母、数字和 _ @ + . : -）。没有改任何东西" ;; esac
  if [ "${#2}" -lt 6 ]; then die "$1 至少 6 位。没有改任何东西"; fi
}
# mqadmin 的输出里可能带着账号的密码（getUser / listUser 会把密码打出来），所以这里从不把它原样打出来，只挑报错的那一行
why_of() { printf '%s\n' "$1" | grep -i -e 'exception' -e 'error' -e 'DESC' | grep -v '^[[:space:]]*at ' | head -n 2 | cut -c1-300 | tr '\n' ' ' || true; }

# mq_pw <密码> <mqadmin 的参数>：密码经环境变量 QIMEN_PW 进容器，参数里写 "\$QIMEN_PW" 让容器里的 shell 展开
mq_pw() { QIMEN_PW=$1 docker exec -e QIMEN_PW "$(rmq_container)" bash -c "cd \$ROCKETMQ_HOME/bin && { ./mqadmin $2 2>&1 | grep -v -e '^OpenJDK' -e 'RocketMQLog:WARN'; true; }"; }
# set_pw <broker 地址> <密码>：0 改了；3 这台 broker 上没有这个账号；1 没改成（原因在 SAID）；2 mqadmin 根本没跑起来
set_pw() {
  local out
  out=$(mq_pw "$2" "updateUser -n '$NS_ADDR' -b $1 -u $APP_USER -p \"\$QIMEN_PW\"") || return 2
  case "$out" in
    *"update user to"*"success"*) return 0 ;;
    *"not exist"*) return 3 ;;
  esac
  SAID=$(why_of "$out"); return 1
}
# new_user <broker 地址> <密码>：在这台 broker 上新建账号并授和安装时一样的权限
new_user() {
  local out
  out=$(mq_pw "$2" "createUser -n '$NS_ADDR' -b $1 -u $APP_USER -p \"\$QIMEN_PW\" -t Normal") || return 2
  case "$out" in *"create user to"*"success"*) ;; *) SAID=$(why_of "$out"); return 1 ;; esac
  out=$(mqadmin "createAcl -n '$NS_ADDR' -b $1 -s User:$APP_USER -r 'Topic:*,Group:*' -a 'Pub,Sub,Get' -d Allow") || return 2
  case "$out" in *"create acl to"*"success"*) return 0 ;; esac
  SAID="授权没有成功：$(why_of "$out")"; return 1
}
drop_user() {
  local out
  mqadmin "deleteAcl -n '$NS_ADDR' -b $1 -s User:$APP_USER" >/dev/null 2>&1 || true
  out=$(mqadmin "deleteUser -n '$NS_ADDR' -b $1 -u $APP_USER") || return 1
  case "$out" in *"delete user to"*"success"*) return 0 ;; esac
  return 1
}
# login <broker 地址> <密码>：用业务账号的身份向这台 broker 发一个请求（brokerStatus），看它认不认这个密码。
# 做法：在容器里临时放一份业务账号的 tools.yml（只有自己能读，用完就删），让 mqadmin 改用它（-Drocketmq.home.dir）。
# broker 先认证、再看权限：密码不对回的是「check signature failed」；密码对了，这个请求业务账号没有权限也没关系
# （回的是「has no permission」），说明认证已经过了。返回：0 认；1 不认；2 查不出来
login() {
  local out
  out=$(QIMEN_PW=$2 docker exec -e QIMEN_PW "$(rmq_container)" bash -c "umask 077; d=\$(mktemp -d /tmp/.qimen-login.XXXXXX) || exit 97; trap 'rm -rf \"\$d\"' EXIT; mkdir \"\$d/conf\" || exit 97; printf \"accessKey: '$APP_USER'\\nsecretKey: '%s'\\n\" \"\$QIMEN_PW\" >\"\$d/conf/tools.yml\" || exit 97; cd \$ROCKETMQ_HOME/bin && { JAVA_OPT=\"\${JAVA_OPT:-} -Drocketmq.home.dir=\$d\" ./mqadmin brokerStatus -n '$NS_ADDR' -b $1 2>&1 | grep -v -e '^OpenJDK' -e 'RocketMQLog:WARN'; true; }") || return 2
  case "$out" in
    *"check signature failed"* | *"is not found"* | *"is disabled"*) return 1 ;;
    *"has no permission"*) return 0 ;;
    *Exception* | *ERROR* | "") SAID=$(why_of "$out"); return 2 ;;
  esac
  return 0
}

CHANGED="" CREATED=""
# 把这次动过的 broker 恢复原样：改过密码的改回 Qimen 里保存的那个，新建的账号删掉。输出一句结果
undo() {
  local a left=""
  for a in $CHANGED; do
    if [ -n "${APP_PASSWORD:-}" ] && set_pw "$a" "$APP_PASSWORD" && login "$a" "$APP_PASSWORD"; then :; else left="$left $a"; fi
  done
  for a in $CREATED; do
    if drop_user "$a"; then :; else left="$left $a"; fi
  done
  if [ -z "$CHANGED$CREATED" ]; then
    echo "没有改任何东西"
  elif [ -z "$left" ]; then
    echo "已经把动过的 broker 都恢复原样（改过的改回 Qimen 里保存的密码并核对过，新建的账号删掉了），等于没有改"
  else
    echo "有 broker 没能恢复原样：${left# }。这几台上业务账号 ${APP_USER} 现在可能是刚才的新密码，而 Qimen 里保存的还是旧的，各台之间也可能不一致。先点「状态」看集群是不是正常，再点一次「修改账号密码」（填一个新密码）把它们对齐"
  fi
}

change_app() {
  local c why a rc brokers="" i n=0 made=0
  safe_name "业务账号" "${APP_USER:-}"
  if [ "$APP_USER" = "${ADMIN_USER:-}" ]; then die "业务账号和管理员账号同名，这里不改管理员。没有改任何东西"; fi
  c=$(rmq_container)
  if why=$(container_state "$c"); then :; else die "这台节点上没有能用来执行管理命令的 RocketMQ 容器（${why}）。没有改任何东西"; fi
  for i in $(idx_with_role broker); do brokers="$brokers ${N_HOST[$i]}:${BROKER_PORT:-10911}"; n=$((n + 1)); done
  [ "$n" -gt 0 ] || die "节点清单里没有 broker。没有改任何东西"
  echo "到 ${n} 台 broker 上改业务账号 ${APP_USER} 的密码（账号是每台 broker 各存一份的）"
  for a in $brokers; do
    rc=0; SAID=""; set_pw "$a" "$NEW" || rc=$?
    case "$rc" in
      0) CHANGED="$CHANGED $a" ;;
      3)
        echo "broker ${a} 上没有账号 ${APP_USER}（在「编辑部署」里改过账号名？）：新建它，并授和原来一样的权限"
        rc=0; SAID=""; new_user "$a" "$NEW" || rc=$?
        # 建到一半（账号有了、授权没成）也算动过：恢复时把它删掉
        CREATED="$CREATED $a"; made=1
        if [ "$rc" != 0 ]; then die "在 broker ${a} 上新建账号没有成功：${SAID:-管理命令没有跑起来}。$(undo)"; fi
        ;;
      2) die "管理命令没有跑起来（容器 ${c} 没在运行？）。$(undo)" ;;
      *) die "在 broker ${a} 上改密码没有成功（它不在线？部署里保存的管理员密码和集群里的不一样？）：${SAID:-没有回应}。$(undo)" ;;
    esac
  done
  for a in $brokers; do
    rc=0; SAID=""; login "$a" "$NEW" || rc=$?
    case "$rc" in
      0) ;;
      1) die "新密码设进去了，但 broker ${a} 不认它。$(undo)" ;;
      *) die "新密码设进去了，但没法在 broker ${a} 上验证（${SAID:-管理命令没有跑起来}）。$(undo)" ;;
    esac
  done
  if [ "$made" = 1 ]; then
    echo "已新建业务账号 ${APP_USER} 并授权（全部 Topic 收发、全部消费组）。原来那个名字的账号还在各台 broker 上、密码没变：不用了的话要手工删（mqadmin deleteUser / deleteAcl）"
  fi
  echo "业务账号 ${APP_USER} 的密码已经改好，在 ${n} 台 broker 上都用新密码认证通过。马上生效，不用重启；正在用旧密码的业务系统要跟着改"
}

change_ui() {
  if [ "$(count_role dashboard)" -lt 1 ]; then die "这个部署没有「管理界面」节点，没有管理界面账号可改。没有改任何东西"; fi
  echo "管理界面的账号密码写在它的配置文件里：后面的步骤重新生成配置，再重建管理界面的容器，然后用新密码登录验证"
}

# 管理界面：0 新密码能登录；1 密码不对；2 连不上
ui_login() {
  local host=127.0.0.1 body
  if [ "${QIMEN_LAYOUT:-}" = local ]; then host=${QIMEN_NODE_HOST:-127.0.0.1}; fi
  # 账号密码经标准输入交给 curl（-K -），不上命令行
  body=$(printf 'url = "http://%s:%s/login/login.do"\ndata-urlencode = "username=%s"\ndata-urlencode = "password=%s"\n' "$host" "${DASHBOARD_PORT:-8082}" "$1" "$2" \
    | curl -sS -m 10 -K - 2>/dev/null) || return 2
  case "$body" in
    *"Bad username or password"*) return 1 ;;
    *'"status":0'*) return 0 ;;
  esac
  return 2
}
apply_ui() {
  if [ "$ACCOUNT" != ui ]; then echo "这次改的不是管理界面账号，这一步不用做"; return 0; fi
  safe_name "管理界面账号" "${UI_USER:-}"
  [ -n "${BASE_DIR:-}" ] || die "缺少 BASE_DIR"
  [ -f "$BASE_DIR/docker-compose.yml" ] || die "${BASE_DIR}/docker-compose.yml 不在（这台节点还没有安装）。新密码已经保存在 Qimen 里，装好之后就是它"
  # 账号文件是单个文件挂进容器的：文件换了之后容器里看到的还是旧的，必须重建
  ( cd "$BASE_DIR" && docker compose up -d --force-recreate dashboard ) >/dev/null || die "重建管理界面的容器没有成功（docker compose up）。配置里已经是新密码：再点一次「滚动重启」，起来之后就是新密码"
  if ! command -v curl >/dev/null 2>&1; then
    echo "管理界面已经按新密码重建。这台服务器上没有 curl，没法替你登录验证：请自己用新密码登录一次"
    return 0
  fi
  local i=0 rc
  while :; do
    rc=0; ui_login "$UI_USER" "$NEW" || rc=$?
    case "$rc" in
      0) echo "管理界面账号 ${UI_USER} 的密码已经改好：容器已重建，用新密码登录验证通过"; return 0 ;;
      1) die "管理界面已经按新配置重建，但用新密码登录不了（配置里和 Qimen 里保存的都已经是新密码）。点「更新配置」再点「滚动重启」重新生成一遍；还不行看容器的输出：docker logs rmq-dashboard${QIMEN_SUFFIX:-}" ;;
    esac
    if [ "$i" -ge "$UI_WAIT" ]; then die "管理界面重建后等了 ${UI_WAIT} 秒还连不上，没法验证新密码（配置里和 Qimen 里保存的都已经是新密码；它起来之后就是新密码）。看容器的输出：docker logs rmq-dashboard${QIMEN_SUFFIX:-}"; fi
    sleep "$STEP"; i=$((i + STEP))
  done
}

case "$action" in
  change)
    safe_password "新密码" "$NEW"
    case "$ACCOUNT" in
      app) change_app ;;
      ui) change_ui ;;
      *) die "不认识的账号：${ACCOUNT}（只支持 app / ui）。没有改任何东西" ;;
    esac
    ;;
  ui) safe_password "新密码" "$NEW"; apply_ui ;;
  *) die "passwd.sh：只认 change / ui" ;;
esac
