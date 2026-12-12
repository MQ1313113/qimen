#!/usr/bin/env bash
# 离线测试 RocketMQ 部署包（src-tauri/packs/rocketmq）里的节点脚本：用假的 docker 模拟容器和 mqadmin，
# 把校验规则、滚动身份、探测的三种结果、建账号、重建 / 换镜像、冒烟测试、同步配置都跑一遍。
# 不连任何主机，不往仓库里写东西。证明不了真实 Docker / RocketMQ 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-rocketmq-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/rocketmq"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-rmq-scripts.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }
# expect <说明> <期望退出码> <输出里要有的文字（可空）> <命令…>
expect() {
  local what=$1 want=$2 text=$3 out rc; shift 3
  out=$("$@" 2>&1); rc=$?
  if [ "$rc" != "$want" ]; then bad "${what}：退出码 ${rc}，期望 ${want}"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  if [ -n "$text" ] && ! printf '%s' "$out" | grep -qF -- "$text"; then bad "${what}：输出里没有「${text}」"; printf '%s\n' "$out" | head -5 | sed 's/^/        /'; return; fi
  ok "$what"
}

# ---------------- 假命令 ----------------
BIN="$TMP/bin"; mkdir -p "$BIN"
STATE="$TMP/state"; mkdir -p "$STATE"
export STATE CALLS="$TMP/calls.log"
: >"$CALLS"

cat >"$BIN/docker" <<'EOS'
#!/bin/bash
echo "docker $*" >>"$CALLS"
case "$1" in
  inspect)
    [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1
    # 问「在不在运行」：只有 FAKE_RUNNING 里的容器在（默认三个都在）。不在的和真的一样：标准输出一个空行、报错、退出码 1
    case "$*" in *State.Running*)
      case " ${FAKE_RUNNING-rmq-broker rmq-namesrv rmq-proxy} " in *" ${@: -1} "*) echo true; exit 0 ;; esac
      echo; echo "Error response from daemon: No such container: ${@: -1}" >&2; exit 1 ;;
    esac
    case "$*" in *RestartCount*) echo "${FAKE_RESTARTS:-0} ${FAKE_OOM:-false} 1"; exit 0 ;; esac
    echo "${FAKE_HEALTH:-healthy}"; exit 0 ;;
  logs) printf '%s\n' "${FAKE_LOGS:-}"; exit 0 ;;
  ps) case " $* " in *" -a "*) exit 0 ;; esac; case "$*" in *'{{.Names}}'*) [ -n "${FAKE_PS:-}" ] && printf '%s\n' $FAKE_PS ;; esac; exit 0 ;;
  stats)
    [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
    for n in "$@"; do case "$n" in rmq-*) echo "    ${n}：512MiB / 2GiB（25%）" ;; esac; done; exit 0 ;;
  compose)
    [ -z "${FAKE_COMPOSE_FAIL:-}" ] || exit 1
    # 重建管理界面：它启动时读挂进去的 users.properties（文件换了、容器不重建的话里面还是旧的）
    case "$*" in *"--force-recreate dashboard"*) grep -v '^[[:space:]]*$' dashboard/users.properties >"$STATE/ui-pass" 2>/dev/null || : ;; esac
    exit 0 ;;
  exec)
    [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1
    # 往一个不存在的容器里 exec：和真的一样失败
    box=""; for x in "$@"; do case "$x" in rmq-*) box=$x; break ;; esac; done
    case " ${FAKE_RUNNING-rmq-broker rmq-namesrv rmq-proxy} " in *" $box "*) ;; *) echo "Error response from daemon: No such container: $box" >&2; exit 1 ;; esac ;;
  *) exit 0 ;;
esac
cmd="${@: -1}"   # docker exec [-e VAR] <容器> bash -c "<命令>"
case " $* " in *" -e APP_PASSWORD "*) echo "PWENV=${APP_PASSWORD:+已传入}" >>"$CALLS" ;; esac
# 容器里的 bash 会把 $APP_PASSWORD / $QIMEN_PW 展开（-e 传进去的环境变量）；这里照样展开
cmd=${cmd//\\\$APP_PASSWORD/${APP_PASSWORD:-}}
cmd=${cmd//\$APP_PASSWORD/${APP_PASSWORD:-}}
cmd=${cmd//\\\$QIMEN_PW/${QIMEN_PW:-}}
cmd=${cmd//\$QIMEN_PW/${QIMEN_PW:-}}
tab=$'\t'
arg() { printf '%s\n' "$cmd" | sed -n "s/.* $1 '\{0,1\}\([^' ]*\)'\{0,1\}.*/\1/p"; }
case "$cmd" in
  *"mqadmin getControllerMetaData"*)
    asked=$(arg -a)
    leader=${FAKE_LEADER-10.0.0.31:9878}
    # FAKE_LEADER_KNOWN_BY：只有这台 namesrv 答得出 leader（别的还没跟上）
    if [ -n "${FAKE_LEADER_KNOWN_BY:-}" ] && [ "$asked" != "$FAKE_LEADER_KNOWN_BY" ]; then leader=""; fi
    echo "OpenJDK 64-Bit Server VM warning: ignore me"
    echo "#ControllerGroup${tab}rmq_prod-controller"
    echo "#ControllerLeaderId${tab}n0"
    echo "#ControllerLeaderAddress${tab}${leader}" ;;
  *"mqadmin getSyncStateSet"*)
    g=$(arg -b); key=$(printf '%s' "$g" | tr -c 'A-Za-z0-9' '_')
    m="FAKE_MASTER_$key"; s="FAKE_SYNC_$key"
    case "$g" in broker-a) dm=10.0.0.31:10911 ;; *) dm=10.0.0.33:10911 ;; esac
    echo "#BrokerName${tab}$g"
    echo "#MasterAddr${tab}${!m-$dm}"
    echo "#MasterEpoch${tab}3"
    echo "#SyncStateSetNums${tab}${!s-2}" ;;
  *"mqadmin createUser"*|*"mqadmin updateUser"*)
    # 账号是每台 broker 各存一份的：$STATE/users-<地址> 里每行「账号 密码」
    a=$(arg -b); u=$(arg -u); p=$(printf '%s' "$cmd" | sed -n "s/.* -p \"\([^\"]*\)\".*/\1/p")
    [ ! -f "$STATE/fail-user-$a" ] || { echo "org.apache.rocketmq.remoting.exception.RemotingConnectException: connect to $a failed"; exit 0; }
    if [ "$(printf '%s' "$cmd" | grep -o 'updateUser' | head -1)" = updateUser ]; then
      # 这台 broker 上没有这个账号（文件不在也算没有）：和真的一样拒绝
      grep -qs "^$u " "$STATE/users-$a" || { echo "The user is not exist"; exit 0; }
    fi
    grep -v "^$u " "$STATE/users-$a" 2>/dev/null >"$STATE/u.tmp" || :; printf '%s %s\n' "$u" "$p" >>"$STATE/u.tmp"; mv "$STATE/u.tmp" "$STATE/users-$a"
    case "$cmd" in
      *updateUser*) echo "update user to $a success." ;;
      *) echo "create user to $a success." ;;
    esac ;;
  *"mqadmin createAcl"*) a=$(arg -b); [ -z "${FAKE_ACL_FAIL:-}" ] || { echo "create acl to $a failed"; exit 0; }; echo "create acl to $a success." ;;
  *"mqadmin deleteUser"*) a=$(arg -b); u=$(arg -u); grep -v "^$u " "$STATE/users-$a" 2>/dev/null >"$STATE/u.tmp" || :; mv "$STATE/u.tmp" "$STATE/users-$a"; echo "delete user to $a success." ;;
  *"mqadmin listUser"*)
    if [ -z "${FAKE_NO_USER:-}" ]; then a=$(arg -b); awk '{ printf "%s  Normal  enable\n", $1 }' "$STATE/users-$a" 2>/dev/null; fi ;;
  *"mqadmin brokerStatus"*)
    # 业务账号拿新密码来认证：tools.yml 里的账号密码（这里从命令行上解析出来的那份）对不对
    a=$(arg -b); u=$(printf '%s' "$cmd" | sed -n "s/.*accessKey: '\([^']*\)'.*/\1/p"); p=${QIMEN_PW:-}
    # 模拟「新密码设进去了、broker 却不认」：只对这次的新密码生效（旧密码照样能登录，回滚才不会误判）
    if [ -n "${FAKE_LOGIN_BROKEN:-}" ] && [ "$p" = "${NEW_PASSWORD:-}" ]; then p="${p}broken"; fi
    if [ -n "${FAKE_LOGIN_ALL_BROKEN:-}" ]; then p="${p}broken"; fi
    if ! grep -q "^$u " "$STATE/users-$a" 2>/dev/null; then echo "javax.security.auth.login.LoginException: check signature failed"; exit 0; fi
    if [ -n "$(awk -v u="$u" -v p="$p" '$1 == u && $2 == p { print 1 }' "$STATE/users-$a")" ]; then echo "org.apache.rocketmq.acl.common.AclException: $u has no permission to access brokerStatus"; else echo "javax.security.auth.login.LoginException: check signature failed"; fi ;;
  *"mqadmin createUser"*) echo "ok" ;;
  *"mqadmin updateTopic"*) if [ -n "${FAKE_TOPIC_FAIL:-}" ]; then echo "create topic failed: no broker"; else : >"$STATE/topic"; echo "create topic to 10.0.0.31:10911 success."; fi ;;
  *"mqadmin sendMessage"*)
    n=$(($(cat "$STATE/sent" 2>/dev/null || echo 0) + 1))
    if [ "$n" -le "${FAKE_SEND_OK:-10}" ]; then
      echo "$n" >"$STATE/sent"
      printf '%s\n' "$cmd" | sed -n "s/.* -p '\([^']*\)'.*/\1/p" >>"$STATE/bodies"
      echo "#Broker Name  #QID  #Send Result  #MsgId"; echo "broker-a  0  SEND_OK  7F0000010001"
    else
      echo "org.apache.rocketmq.client.exception.MQBrokerException: CODE: 215 not enough in-sync replicas"
    fi ;;
  *"mqadmin consumeMessage"*) head -n "${FAKE_CONSUME:-10}" "$STATE/bodies" 2>/dev/null | sed 's/^/MSGID: x BODY: /' ;;
  *"mqadmin deleteTopic"*) rm -f "$STATE/topic" ;;
  *"mqadmin clusterList"*) echo "#Cluster Name  #Broker Name  #BID  #Addr"; echo "rmq_prod  broker-a  0  10.0.0.31:10911" ;;
esac
exit 0
EOS
cat >"$BIN/curl" <<'EOS'
#!/bin/bash
echo "curl $*" >>"$CALLS"
if [ " $* " != "${*#* -K -}" ] || [ " $* " != "${*//-K -/}" ]; then :; fi
case " $* " in *" -K - "*)
  cfg=$(cat)
  # 管理界面登录：账号密码从标准输入来（-K -）。界面用的是它上次重建时读的那个 users.properties
  [ -z "${FAKE_UI_DOWN:-}" ] && [ -f "$STATE/ui-pass" ] || exit 7
  u=$(printf '%s\n' "$cfg" | sed -n 's/^data-urlencode = "username=\(.*\)"$/\1/p')
  p=$(printf '%s\n' "$cfg" | sed -n 's/^data-urlencode = "password=\(.*\)"$/\1/p')
  if [ "$(cat "$STATE/ui-pass")" = "$u=$p,1" ]; then echo '{"status":0,"data":{"username":"'"$u"'"}}'; else echo '{"status":1,"errMsg":"Bad username or password!"}'; fi
  exit 0 ;;
esac
exit 0
EOS
cat >"$BIN/sleep" <<'EOS'
#!/bin/bash
exit 0
EOS
cat >"$BIN/chown" <<'EOS'
#!/bin/bash
echo "chown $*" >>"$CALLS"
EOS
cat >"$BIN/sed" <<'EOS'
#!/bin/bash
# macOS 的 sed -i 要多一个参数；节点上是 GNU sed
if [ "$1" = -i ]; then shift; exec /usr/bin/sed -i '' "$@"; fi
exec /usr/bin/sed "$@"
EOS
chmod +x "$BIN"/*
export PATH="$BIN:$PATH"

EXAMPLE="10.0.0.31 22 namesrv,broker broker-a
10.0.0.32 22 namesrv,broker broker-a
10.0.0.33 22 namesrv,broker,grpc broker-b
10.0.0.34 22 broker,grpc,dashboard broker-b"

base_env() {
  export BASE_DIR="$TMP/base" DATA_DIR=/data/rocketmq CLUSTER_NAME=rmq_prod
  export ADMIN_USER=rocketmq ADMIN_PASSWORD=Admin_Pass_12345 APP_USER=app APP_PASSWORD=App_Pass_12345 UI_PASSWORD=Ui_Pass_12345
  export NAMESRV_PORT=9876 CONTROLLER_PORT=9878 BROKER_PORT=10911 HA_PORT=10912 METRICS_PORT=5557 PROXY_METRICS_PORT=5558
  export GRPC_PORT=8081 PROXY_REMOTING_PORT=8082 DASHBOARD_PORT=8180 MIN_INSYNC_REPLICAS=1 AUTO_CREATE_TOPIC=false METRICS_ENABLE=true
  export QIMEN_NODES="$EXAMPLE" QIMEN_NODE_HOST=10.0.0.31 QIMEN_NODE_ROLES=namesrv,broker
  unset FAKE_CONTAINER FAKE_HEALTH FAKE_LEADER FAKE_LEADER_KNOWN_BY FAKE_NO_USER FAKE_TOPIC_FAIL FAKE_SEND_OK FAKE_CONSUME IMAGE SMOKE_KEEP \
    FAKE_MASTER_broker_a FAKE_SYNC_broker_a FAKE_MASTER_broker_b FAKE_SYNC_broker_b \
    FAKE_STATS_FAIL FAKE_COMPOSE_FAIL FAKE_USER_FAIL FAKE_ACL_FAIL FAKE_LOGIN_BROKEN FAKE_LOGIN_ALL_BROKEN FAKE_UI_DOWN FAKE_PS \
    ACCOUNT NEW_PASSWORD MEM_LIMIT_MB BROKER_HEAP_MB NAMESRV_HEAP_MB PROXY_HEAP_MB QIMEN_LAYOUT \
    TLS_CERT TLS_KEY TLS_CA TLS_MODE
  rm -rf "$TMP/base"; mkdir -p "$TMP/base"; rm -f "$STATE"/*; : >"$CALLS"
}
# 标准输入给空的：引擎执行节点脚本时就是这样，脚本不该等着读它
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
as() { echo "QIMEN_NODE_HOST=$1 QIMEN_NODE_ROLES=$2"; }

echo "== 校验节点和参数 =="
base_env
expect "示例清单通过，列出每个组的台数" 0 "namesrv 3 台，broker 4 台（组：broker-a×2 broker-b×2），grpc 2 台，dashboard 1 台" run remote/check-inventory.sh
expect "namesrv 是偶数台" 1 "数量必须为奇数（当前 2）" with "QIMEN_NODES=10.0.0.31 22 namesrv,broker broker-a
10.0.0.32 22 namesrv,broker broker-a" 'run remote/check-inventory.sh'
expect "broker 没填组名" 1 "必须填 broker 组名" with "QIMEN_NODES=10.0.0.31 22 namesrv,broker -" 'run remote/check-inventory.sh'
expect "组名里有不允许的字符" 1 "只能包含字母、数字、_ 和 -" with "QIMEN_NODES=10.0.0.31 22 namesrv,broker a.b" 'run remote/check-inventory.sh'
expect "没有 broker" 1 "至少需要 1 个 broker" with "QIMEN_NODES=10.0.0.31 22 namesrv -" 'run remote/check-inventory.sh'
expect "一个组只有 1 台只是提醒" 0 "该组无副本" with "QIMEN_NODES=10.0.0.31 22 namesrv,broker broker-a" 'run remote/check-inventory.sh'
expect "最少同步副本数大于组里的台数：提醒会一直写不进去" 0 "会一直写不进去" with MIN_INSYNC_REPLICAS=3 'run remote/check-inventory.sh'
expect "同一台上 grpc 和管理界面端口冲突" 1 "不能相同" with DASHBOARD_PORT=8082 'run remote/check-inventory.sh'
expect "管理员和业务账号同名" 1 "不能相同" with APP_USER=rocketmq 'run remote/check-inventory.sh'
expect "密码太短" 1 "UI_PASSWORD 至少 6 位" with UI_PASSWORD=short 'run remote/check-inventory.sh'

echo "== 滚动身份 =="
base_env
expect "namesrv：自己是 Controller leader" 0 "leader" run probe/namesrv-identity.sh
expect "namesrv：别人是 leader" 0 "follower" with $(as 10.0.0.32 namesrv,broker) 'run probe/namesrv-identity.sh'
expect "namesrv：查不到 leader 时问不出身份（引擎会排到最后）" 1 "" with FAKE_LEADER= 'run probe/namesrv-identity.sh'
expect "namesrv：只有第三台答得出 leader 也能问到" 0 "follower" with $(as 10.0.0.32 namesrv,broker) FAKE_LEADER_KNOWN_BY=10.0.0.33:9878 'run probe/namesrv-identity.sh'
expect "broker：自己是组里的主" 0 "master" run probe/broker-identity.sh
expect "broker：组里的从" 0 "slave" with $(as 10.0.0.32 namesrv,broker) 'run probe/broker-identity.sh'
expect "broker：另一个组的主（按自己的组查）" 0 "master" with $(as 10.0.0.33 namesrv,broker,grpc) 'run probe/broker-identity.sh'
expect "broker：切主之后原来的从成了主" 0 "master" with $(as 10.0.0.32 namesrv,broker) FAKE_MASTER_broker_a=10.0.0.32:10911 'run probe/broker-identity.sh'
expect "broker：组里还没有主时问不出身份" 1 "" with FAKE_MASTER_broker_a= 'run probe/broker-identity.sh'
expect "broker：容器没在运行时问不出身份" 1 "" with FAKE_CONTAINER=0 'run probe/broker-identity.sh'

echo "== 探测的三种结果 =="
base_env
CRASH_LOG=$(printf 'java.net.BindException: Address already in use\n\tat sun.nio.ch.Net.bind0(Native Method)\n\tat x.y.z(A.java:1)')
for svc in namesrv broker proxy; do
  expect "rmq-${svc} 容器健康" 0 "" run "probe/$svc-healthy.sh"
  expect "rmq-${svc} 还在启动 = 不健康" 1 "容器 rmq-$svc 状态 starting" with FAKE_HEALTH=starting "run probe/$svc-healthy.sh"
  expect "rmq-${svc} 不存在 = 查不出来" 2 "容器 rmq-$svc 不存在" with FAKE_CONTAINER=0 "run probe/$svc-healthy.sh"
  expect "rmq-${svc} 在反复重启：说出重启了几次" 1 "已经自己重启了 7 次" with FAKE_HEALTH=starting FAKE_RESTARTS=7 "run probe/$svc-healthy.sh"
  expect "rmq-${svc} 被系统因为内存杀掉：直说" 1 "内存不够" with FAKE_HEALTH=starting FAKE_RESTARTS=3 FAKE_OOM=true "run probe/$svc-healthy.sh"
  expect "rmq-${svc} 退出前的报错带出来（挑报错那一行，不是调用位置）" 1 "它最后的输出：java.net.BindException: Address already in use；" with FAKE_HEALTH=starting FAKE_RESTARTS=2 "FAKE_LOGS=$CRASH_LOG" "run probe/$svc-healthy.sh"
  expect "rmq-${svc} 只是还在启动、没重启过：不多说" 1 "状态 starting；日志在" with FAKE_HEALTH=starting "run probe/$svc-healthy.sh"
done
expect "Controller 有 leader" 0 "" run probe/controller-ok.sh
expect "Controller 还没选出 leader = 不健康" 1 "还没有选出 leader" with FAKE_LEADER= 'run probe/controller-ok.sh'
expect "leader 是 null 也算没选出来" 1 "还没有选出 leader" with FAKE_LEADER=null 'run probe/controller-ok.sh'
expect "容器没在运行 = 查不出来" 2 "查询 Controller 失败" with FAKE_CONTAINER=0 'run probe/controller-ok.sh'
# 单节点：这台既是 namesrv 又是 broker。安装时先起 namesrv、等 Controller 选主、再起 broker——
# 等的时候 broker 的容器还不存在，要在 namesrv 的容器里问（原来固定用 rmq-broker，真机上「No such container」）
: >"$CALLS"
expect "单节点、broker 还没起：在 namesrv 的容器里问，照样查得出 leader" 0 "" with $(as 10.0.0.31 namesrv,broker,grpc,dashboard) FAKE_RUNNING=rmq-namesrv 'run probe/controller-ok.sh'
if grep -q '^docker exec rmq-namesrv ' "$CALLS" && ! grep -q '^docker exec rmq-broker ' "$CALLS"; then ok "用的是 rmq-namesrv，没有去碰还不存在的 rmq-broker"; else bad "容器挑错了：$(grep '^docker exec' "$CALLS" | head -3)"; fi
: >"$CALLS"
with $(as 10.0.0.31 namesrv,broker) 'run probe/controller-ok.sh' >/dev/null 2>&1
if grep -q '^docker exec rmq-broker ' "$CALLS"; then ok "broker 在运行时照旧用 rmq-broker"; else bad "broker 在运行却没用它：$(grep '^docker exec' "$CALLS" | head -3)"; fi
expect "一个容器都没在运行 = 查不出来（不是「健康」）" 2 "查询 Controller 失败" with $(as 10.0.0.31 namesrv,broker) FAKE_RUNNING= 'run probe/controller-ok.sh'
expect "组有主且副本全部同步" 0 "" run probe/group-synced.sh
expect "同步副本不够 = 不健康，给出数量和主" 1 "broker 组 broker-a 的同步副本 1/2（主 10.0.0.31:10911）" with FAKE_SYNC_broker_a=1 'run probe/group-synced.sh'
expect "组里没有主 = 不健康" 1 "还没有选出主" with FAKE_MASTER_broker_a= 'run probe/group-synced.sh'
expect "另一个组不同步不影响这个组" 0 "" with FAKE_SYNC_broker_b=1 'run probe/group-synced.sh'
expect "另一个组的 broker 看的是自己的组" 1 "broker 组 broker-b 的同步副本 1/2" with $(as 10.0.0.34 broker,grpc,dashboard) FAKE_SYNC_broker_b=1 'run probe/group-synced.sh'
expect "Controller 没有 leader 时不能当成已同步" 1 "Controller 还没有选出 leader" with FAKE_LEADER= 'run probe/group-synced.sh'
expect "容器没在运行 = 查不出来，不当成已同步" 2 "查询 broker 组 broker-a 的同步状态失败" with FAKE_CONTAINER=0 'run probe/group-synced.sh'
expect "broker 重启后：容器健康且组已同步" 0 "" run probe/broker-recovered.sh
expect "broker 重启后：容器还没好" 1 "状态 starting" with FAKE_HEALTH=starting 'run probe/broker-recovered.sh'
expect "broker 重启后：组还没同步" 1 "同步副本 1/2" with FAKE_SYNC_broker_a=1 'run probe/broker-recovered.sh'
expect "namesrv 重启后：容器健康且有 leader" 0 "" run probe/namesrv-recovered.sh
expect "namesrv 重启后：还没有 leader" 1 "还没有选出 leader" with FAKE_LEADER= 'run probe/namesrv-recovered.sh'

echo "== mqadmin 的调用方式 =="
base_env; run probe/group-synced.sh >/dev/null 2>&1
grep '^docker exec rmq-broker bash -c' "$CALLS" | grep -q "getControllerMetaData -a '10.0.0.31:9878'" && ok "有 broker 的节点用 rmq-broker 容器" || bad "容器选得不对"
: >"$CALLS"; with $(as 10.0.0.41 grpc) 'run probe/controller-ok.sh' >/dev/null 2>&1
grep -q '^docker exec rmq-proxy ' "$CALLS" && ok "只有 Proxy 的节点用 rmq-proxy 容器" || bad "只有 Proxy 的节点容器选得不对"

echo "== 创建业务账号 =="
base_env
expect "建账号、同步密码、授权" 0 "账号与 ACL 已下发" run remote/setup-user.sh
[ "$(grep -c 'mqadmin createUser\|mqadmin updateUser\|mqadmin createAcl' "$CALLS")" = 3 ] && ok "createUser → updateUser → createAcl 各一次" || bad "建账号的命令不对"
if grep '^docker ' "$CALLS" | grep -q 'App_Pass_12345'; then bad "密码出现在了 docker 的命令行上"; else ok "密码没有出现在 docker 的命令行上"; fi
[ "$(grep -c '^PWENV=已传入' "$CALLS")" = 2 ] && ok "密码经环境变量传进了容器（两条带密码的命令）" || bad "密码没有经环境变量传进容器"
grep 'mqadmin createUser' "$CALLS" | grep -q -- '-p "\$APP_PASSWORD" -t Normal' && ok "命令里写的是变量名，由容器里的 shell 展开" || bad "createUser 的密码传法不对"
grep 'mqadmin createAcl' "$CALLS" | grep -q -- "-s User:app -r 'Topic:\*,Group:\*' -a 'Pub,Sub,Get' -d Allow" && ok "授权范围：全部 Topic 和消费组的收发" || bad "授权命令不对"
expect "建完查不到账号要失败" 1 "业务账号创建失败" with FAKE_NO_USER=1 'run remote/setup-user.sh'

echo "== 重建 / 换镜像 =="
base_env
printf 'ROCKETMQ_IMAGE=apache/rocketmq:5.3.2\nDASHBOARD_IMAGE=apacherocketmq/rocketmq-dashboard:2.0.0\nDATA_DIR=/data/rocketmq\n' >"$TMP/base/.env"
expect "不带镜像 = 只重建指定的服务" 0 "" run remote/recreate.sh broker
grep -q '^docker compose up -d --force-recreate broker$' "$CALLS" && grep -q '^ROCKETMQ_IMAGE=apache/rocketmq:5.3.2$' "$TMP/base/.env" && ok "只重建 broker，镜像没动" || bad "重启不该改镜像"
expect "升级：镜像写进 .env 再重建" 0 "镜像已改为 apache/rocketmq:5.3.3" with IMAGE=apache/rocketmq:5.3.3 'run remote/recreate.sh namesrv'
grep -q '^ROCKETMQ_IMAGE=apache/rocketmq:5.3.3$' "$TMP/base/.env" && grep -q '^DASHBOARD_IMAGE=apacherocketmq/rocketmq-dashboard:2.0.0$' "$TMP/base/.env" && ok ".env 里只改了 RocketMQ 镜像" || bad ".env 改得不对"
printf 'ROCKETMQ_IMAGE=apache/rocketmq:5.3.2\nDASHBOARD_IMAGE=apacherocketmq/rocketmq-dashboard:2.0.0\n' >"$TMP/base/.env"
expect "重建管理界面时不碰 RocketMQ 镜像" 0 "" with IMAGE=apache/rocketmq:5.3.3 'run remote/recreate.sh dashboard'
grep -q '^ROCKETMQ_IMAGE=apache/rocketmq:5.3.2$' "$TMP/base/.env" && ok "管理界面那一步没有改镜像" || bad "重建管理界面时不该改 RocketMQ 镜像"
: >"$CALLS"
expect "服务名不认识" 1 "服务名只能是" run remote/recreate.sh kafka
expect "镜像名里有奇怪的字符" 1 "不支持的字符" with 'IMAGE=apache/rocketmq:5.3.3;reboot' 'run remote/recreate.sh broker'
grep -q force-recreate "$CALLS" && bad "被拒绝时不该重建容器" || ok "被拒绝时没有动容器"
rm -f "$TMP/base/.env"
expect "还没安装时说明原因" 1 "还没有安装" run remote/recreate.sh broker

echo "== 冒烟测试 =="
base_env
expect "发 10 条、读回 10 条" 0 "冒烟测试通过" run remote/smoke.sh
[ ! -f "$STATE/topic" ] && ok "测试 topic 用完已删除" || bad "测试 topic 没有删掉"
[ "$(grep -c 'mqadmin sendMessage' "$CALLS")" = 10 ] && ok "发了 10 条" || bad "发送次数不对"
base_env
expect "有消息没发成功（副本不足）要失败" 1 "发送成功 7/10 条" with FAKE_SEND_OK=7 'run remote/smoke.sh'
[ ! -f "$STATE/topic" ] && ok "失败时测试 topic 也删掉了" || bad "失败时测试 topic 留在了集群里"
base_env
expect "读回的条数不够要失败" 1 "读回 8 条，期望 10" with FAKE_CONSUME=8 'run remote/smoke.sh'
base_env
expect "建 topic 失败要失败并给出原因" 1 "创建 topic 失败：create topic failed" with FAKE_TOPIC_FAIL=1 'run remote/smoke.sh'
base_env
expect "勾了保留就不删" 0 "已保留测试 topic" with SMOKE_KEEP=true 'run remote/smoke.sh'
[ -f "$STATE/topic" ] && ok "测试 topic 还在" || bad "勾了保留却删掉了"

echo "== 状态 =="
base_env
expect "第一台 namesrv 打印 Controller、各组同步状态、clusterList" 0 "broker-b     主 / 同步副本数 = 10.0.0.33:10911 2    期望副本 = 2" run remote/status.sh
expect "别的节点只打印自己的容器" 0 "== 10.0.0.34（broker,grpc,dashboard）==" with $(as 10.0.0.34 broker,grpc,dashboard) 'run remote/status.sh'
expect "查不出来时写「查询失败」，不写成 0" 0 "主 / 同步副本数 = 查询失败" with FAKE_LEADER= 'run remote/status.sh'

echo "== 同步配置 =="
base_env
mkdir -p "$TMP/base/rocketmq" "$TMP/base/.incoming/rocketmq" "$TMP/base/.incoming/dashboard"
echo old >"$TMP/base/rocketmq/broker.conf"
echo new >"$TMP/base/.incoming/rocketmq/broker.conf"; echo "admin=x,1" >"$TMP/base/.incoming/dashboard/users.properties"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"
expect "暂存目录不完整（缺 .env）时什么都不动" 1 "暂存目录不完整" run remote/apply.sh
[ "$(cat "$TMP/base/rocketmq/broker.conf")" = old ] && ok "部署目录没有被改动" || bad "不完整时不该改部署目录"
echo "ROCKETMQ_IMAGE=x" >"$TMP/base/.incoming/.env"
expect "完整时同步进去" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/rocketmq/broker.conf")" = new ] && [ ! -d "$TMP/base/.incoming" ] && ok "配置换成新的，暂存目录已清掉" || bad "同步结果不对"
grep -q "^chown -R 3000:3000 $TMP/base/rocketmq$" "$CALLS" && grep -q "^chown -R 0:0 $TMP/base/dashboard$" "$CALLS" && ok "rocketmq 目录归容器用户（3000），dashboard 目录归 root" || bad "目录属主不对"

echo "== 初始化脚本从环境变量算出的目录和端口 =="
prep_vars() { ( eval "$(awk '/^\[ -n "\$PRODUCT" \]/{exit} NR>1{print}' "$PACK/remote/node-prepare.sh" | grep -v '^set -euo')"; echo "product=$PRODUCT dirs=[$DIRS] ports=[$PORTS]" ); }
base_env
expect "namesrv + broker" 0 "product=rocketmq dirs=[/data/rocketmq/controller:3000 /data/rocketmq/logs-namesrv:3000 /data/rocketmq/store:3000 /data/rocketmq/logs-broker:3000] ports=[5557 9876 9878 10909 10911 10912 ]" prep_vars
expect "broker + grpc + 管理界面" 0 "dirs=[/data/rocketmq/store:3000 /data/rocketmq/logs-broker:3000 /data/rocketmq/logs-proxy:3000 /data/rocketmq/dashboard:0] ports=[5557 5558 8081 8082 8180 10909 10911 10912 ]" with $(as 10.0.0.34 broker,grpc,dashboard) prep_vars
expect "关掉监控就不放行指标端口" 0 "ports=[8081 8082 ]" with $(as 10.0.0.41 grpc) METRICS_ENABLE=false prep_vars

echo "== TLS 证书（用户自己提供的） =="
EMQX_PACK="$(cd "$(dirname "$0")/../.." && pwd)/src-tauri/packs/emqx"
cmp -s "$PACK/remote/certs.sh" "$EMQX_PACK/remote/certs.sh" && ok "检查证书的脚本和 EMQX 包里的一字不差（它的用例在 pack-emqx-scripts.sh 里）" || bad "remote/certs.sh 和 EMQX 包里的不一样（几个包要一起改）"
base_env
expect "选了证书没选私钥" 1 "选了 TLS 证书却没有选私钥" with TLS_CERT=a.crt 'run remote/check-inventory.sh'
expect "只选了私钥" 1 "却没有选 TLS 证书" with TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "证书和私钥都选了：通过" 0 "" with TLS_CERT=a.crt TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "接入方式写错了" 1 "只能是 permissive 或 enforcing" with TLS_MODE=strict 'run remote/check-inventory.sh'
ku=$(awk '/^id = "key-upload"$/{f=1; next} f && /^id = /{exit} f && /^on = /{print; exit}' "$PACK/pack.toml")
case "$ku" in
  *'"namesrv"'*'"broker"'*'"grpc"'*) ok "私钥只传到 namesrv / broker / grpc 节点（管理界面只拿证书和 CA）" ;;
  *) bad "私钥上传的范围不对：${ku}" ;;
esac
case "$ku" in *dashboard*) bad "私钥传到了管理界面节点" ;; esac
for c in install reconfigure; do
  awk -v c="$c" '$0 == "id = \"" c "\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"cert-upload", "key-upload", "ca-upload", "certs", "render"' && ok "${c}：先传证书、检查，再生成配置" || bad "${c} 的步骤里证书没有排在生成配置之前"
done
base_env
mkdir -p "$TMP/base/rocketmq/tls"; echo OLDKEY >"$TMP/base/rocketmq/tls/node.key"
mkdir -p "$TMP/base/.incoming/rocketmq"; echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"; echo conf >"$TMP/base/.incoming/rocketmq/broker.conf"
expect "这次的配置不带证书（TLS 关了）" 0 "配置已同步" run remote/apply.sh
[ ! -e "$TMP/base/rocketmq/tls" ] && ok "以前放进去的证书和私钥清掉了" || bad "TLS 关掉之后旧私钥还留在节点上"
mkdir -p "$TMP/base/.incoming/rocketmq/tls"; echo NEWKEY >"$TMP/base/.incoming/rocketmq/tls/node.key"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"
expect "这次的配置带证书" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/rocketmq/tls/node.key")" = NEWKEY ] && [ "$(stat -f %Lp "$TMP/base/rocketmq/tls/node.key" 2>/dev/null || stat -c %a "$TMP/base/rocketmq/tls/node.key")" = 600 ] && ok "证书放进部署目录，别人读不了" || bad "证书没有放好或者权限不对"

echo "== 内存上限 =="
# 真的跑一遍生成配置
render_env() {
  export TZ_NAME=Asia/Shanghai MEM_SHARE=100 ROCKETMQ_IMAGE=apache/rocketmq:5.3.2 DASHBOARD_IMAGE=apacherocketmq/rocketmq-dashboard:2.0.0 \
    FILE_RESERVED_HOURS=72 DELETE_WHEN=04 DISK_MAX_USED_RATIO=85 MAX_MESSAGE_SIZE=4194304 QIMEN_ALLOW_NONROOT=1 QIMEN_ASSUME_CPU=8 \
    QIMEN_ASSUME_MEM_MB=65536 QIMEN_NODES="$EXAMPLE"
  export UI_USER=uiadmin METRICS_PORT=5557 PROXY_METRICS_PORT=5558
}
Y="$TMP/base/.incoming/docker-compose.yml"
S="$TMP/base/.incoming/rocketmq/start.sh"
heaps() { sed -n 's/.*HEAP_OPTS="-Xms\([0-9]*\)m -Xmx[0-9]*m\( -XX:MaxDirectMemorySize=[0-9]*m\)\?".*/\1\2/p' "$S" | tr '\n' '|'; }
base_env; render_env
expect "不设上限：照常生成" 0 "已生成配置" run remote/render.sh
cp "$Y" "$TMP/compose-nolimit.yml"; cp "$S" "$TMP/start-nolimit"
if [ "$(grep -c 'MaxDirectMemorySize' "$S")" = 1 ] && ! grep -q 'mem_limit' "$Y"; then ok "不设上限：没有 mem_limit，JVM 参数只有 broker 原来那条堆外上限"; else bad "没设上限却写了 mem_limit / 多出来的堆外上限：$(grep -c MaxDirectMemorySize "$S")"; fi
grep -q 'HEAP_OPTS="-Xms16384m -Xmx16384m -XX:MaxDirectMemorySize=8192m"' "$S" && grep -q 'HEAP_OPTS="-Xms2048m -Xmx2048m"' "$S" && ok "不设上限：堆照旧（64G → broker 16G + 堆外 8G，NameServer 2G）" || bad "不设上限时的堆变了：$(grep HEAP_OPTS "$S" | tr '\n' ' ')"
expect "上限填 0 = 不限制" 0 "" with MEM_LIMIT_MB=0 'run remote/render.sh'
cmp -s "$Y" "$TMP/compose-nolimit.yml" && cmp -s "$S" "$TMP/start-nolimit" && ok "填 0 和不填生成的文件一模一样" || bad "填 0 和不填不一样"
expect "上限 2048：说明里带上限" 0 "内存上限：broker 2048MB" with MEM_LIMIT_MB=2048 'run remote/render.sh'
awk '/container_name: rmq-broker$/{getline; print}' "$Y" | grep -qx '    mem_limit: 2048m' && ok "broker 容器的硬上限 = 2048m" || bad "broker 的 mem_limit 不对：$(grep -n mem_limit "$Y")"
grep -q 'HEAP_OPTS="-Xms1024m -Xmx1024m -XX:MaxDirectMemorySize=409m"' "$S" && ok "broker：堆 1024（下限 2G 压到上限的一半）+ 堆外 409 = 上限的 70%" || bad "broker 的堆没有压下来：$(heaps)"
grep -q 'HEAP_OPTS="-Xms384m -Xmx384m -XX:MaxDirectMemorySize=192m"' "$S" && ok "NameServer：堆 384 + 堆外 192（容器 768m 之内）" || bad "NameServer 的堆不对：$(heaps)"
awk '/container_name: rmq-namesrv$/{getline; print}' "$Y" | grep -qx '    mem_limit: 768m' && ok "NameServer 的容器上限 768m" || bad "NameServer 的上限不对：$(grep -n -B1 mem_limit "$Y" | tr '\n' ' ')"
# Proxy 和管理界面在 10.0.0.34 上
with MEM_LIMIT_MB=2048 "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/render.sh' >/dev/null 2>&1
awk '/container_name: rmq-proxy$/{getline; print}' "$Y" | grep -qx '    mem_limit: 1024m' && awk '/container_name: rmq-dashboard$/{getline; print}' "$Y" | grep -qx '    mem_limit: 768m' && awk '/container_name: rmq-broker$/{getline; print}' "$Y" | grep -qx '    mem_limit: 2048m' && ok "Proxy 1024m、管理界面 768m、broker 2048m" || bad "辅助容器的上限不对：$(grep -n -B1 mem_limit "$Y" | tr '\n' ' ')"
grep -q 'JAVA_OPTS: "-Xms256m -Xmx512m"' "$Y" && ok "管理界面的堆降到 512m" || bad "管理界面的堆没有跟着变"
grep -q 'HEAP_OPTS="-Xms512m -Xmx512m -XX:MaxDirectMemorySize=256m"' "$S" && ok "Proxy：堆 512 + 堆外 256（容器 1024m 之内）" || bad "Proxy 的堆不对：$(grep HEAP_OPTS "$S" | tr '\n' ' ')"
with MEM_LIMIT_MB=2048 "QIMEN_NODE_HOST=10.0.0.31" "QIMEN_NODE_ROLES=namesrv,broker" 'run remote/render.sh' >/dev/null 2>&1
grep -q '堆：namesrv 1024MB、broker 8192MB、proxy 1024MB；内存上限' "$TMP/base/.incoming/rocketmq/namesrv.conf" "$TMP/base/incoming.log" 2>/dev/null || true
if command -v ruby >/dev/null 2>&1; then
  ruby -ryaml -e 's = File.read(ARGV[0]); begin; YAML.load(s, aliases: true); rescue ArgumentError; YAML.load(s); end' "$Y" 2>/dev/null && ok "带上限的 docker-compose.yml 是合法的 YAML" || bad "带上限的 docker-compose.yml 不是合法的 YAML"
fi
expect "手工填的堆超过上限的一半也压下来" 0 "" with MEM_LIMIT_MB=2048 BROKER_HEAP_MB=16000 'run remote/render.sh'
grep -q 'HEAP_OPTS="-Xms1024m -Xmx1024m -XX:MaxDirectMemorySize=409m"' "$S" && ok "手工填的 16000 被压到 1024" || bad "手工填的堆没有压：$(heaps)"
expect "机器比上限小：按机器算，上限照写" 0 "" with MEM_LIMIT_MB=8192 QIMEN_ASSUME_MEM_MB=4096 'run remote/render.sh'
awk '/container_name: rmq-broker$/{getline; print}' "$Y" | grep -qx '    mem_limit: 8192m' && grep -q 'HEAP_OPTS="-Xms2048m -Xmx2048m' "$S" && ok "容器上限仍是填的那个数，堆按机器算（4G 的 25% 不到下限，取 2G）" || bad "机器小时的上限 / 堆不对"
expect "不带 broker 的节点：没有 broker 的上限" 0 "" with MEM_LIMIT_MB=2048 "QIMEN_NODES=10.0.0.31 22 namesrv -" "QIMEN_NODE_HOST=10.0.0.31" "QIMEN_NODE_ROLES=namesrv" 'run remote/render.sh'
[ "$(grep -c '^    mem_limit: ' "$Y")" = 1 ] && grep -qx '    mem_limit: 768m' "$Y" && ok "只有 NameServer 的节点上只有它的上限" || bad "只有 NameServer 的节点的上限不对：$(grep mem_limit "$Y")"
expect "上限太小直接拒绝" 1 "至少 1024" with MEM_LIMIT_MB=512 'run remote/render.sh'
expect "上限不是数字" 1 "要填数字" with MEM_LIMIT_MB=2g 'run remote/render.sh'
awk '/^key = "MEM_LIMIT_MB"$/{f=1} f && /^default = /{print; exit}' "$PACK/pack.toml" | grep -qx 'default = "2048"' && ok "清单里内存上限默认 2048" || bad "清单里没有 MEM_LIMIT_MB 或默认值不对"

echo "== 状态里的内存用量 =="
base_env
out=$(with "FAKE_PS=rmq-broker rmq-namesrv" 'run remote/status.sh' 2>&1)
printf '%s' "$out" | grep -q 'rmq-broker：512MiB / 2GiB（25%）' && printf '%s' "$out" | grep -q 'rmq-namesrv：512MiB' && printf '%s' "$out" | grep -q '== Controller ==' && ok "列出每个容器用了多少 / 上限多少，别的照常" || bad "状态里没有内存用量：${out}"
out=$(with "FAKE_PS=rmq-broker" FAKE_STATS_FAIL=1 'run remote/status.sh' 2>&1)
printf '%s' "$out" | grep -q '查不出来（docker stats 失败）' && printf '%s' "$out" | grep -q '== Controller ==' && ok "docker stats 失败时说一声，不影响状态" || bad "docker stats 失败时没有说明"

echo "== 修改账号密码：业务账号（每台 broker 各改一遍） =="
NEWPW=New_Pass_67890; B31=10.0.0.31:10911; B32=10.0.0.32:10911; B33=10.0.0.33:10911; B34=10.0.0.34:10911
pw_env() { base_env; render_env; export ACCOUNT=app NEW_PASSWORD=$NEWPW QIMEN_PASSWD_STEP=0 QIMEN_UI_WAIT_SECS=0; for a in $B31 $B32 $B33 $B34; do printf 'app %s\n' "$APP_PASSWORD" >"$STATE/users-$a"; done; }
pw_env
out=$(run remote/passwd.sh change 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "在 4 台 broker 上都用新密码认证通过" && [ "$(awk '{print $2}' "$STATE/users-$B34")" = "$NEWPW" ] && [ "$(awk '{print $2}' "$STATE/users-$B31")" = "$NEWPW" ] && ok "4 台 broker 上的密码都改了，并用新密码逐台认证过" || bad "改密码没有成功（退出码 ${rc}）：${out}"
grep -q 'mqadmin brokerStatus' "$CALLS" && ok "真的用业务账号向 broker 发了请求（认证）" || bad "没有验证"
if grep -qF "$NEWPW" "$CALLS" || grep -qF "App_Pass_12345" "$CALLS" || grep -qF "Admin_Pass_12345" "$CALLS"; then bad "密码出现在了命令行上"; else ok "新旧密码都没有出现在服务器上 docker 的命令行里（经环境变量进容器）"; fi
if printf '%s' "$out" | grep -qF "$NEWPW"; then bad "新密码出现在了输出里"; else ok "新密码没有出现在输出里"; fi
grep -q 'mqadmin createUser\|mqadmin createAcl' "$CALLS" && bad "账号本来就在，不该重新建 / 授权" || ok "账号本来就在：不动它"

pw_env
printf 'app %s\n' "$NEWPW" >"$STATE/users-$B33"
# 第三台设成「改了但认不出来」：模拟设进去的和要的不一样
cat >"$BIN/curl2" <<EOS
EOS
rm -f "$BIN/curl2"
out=$(with FAKE_LOGIN_BROKEN=1 'run remote/passwd.sh change' 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "已经把动过的 broker 都恢复原样" && [ "$(awk '{print $2}' "$STATE/users-$B34")" = "$APP_PASSWORD" ] && [ "$(awk '{print $2}' "$STATE/users-$B31")" = "$APP_PASSWORD" ] && ok "有一台验证不过：改过的全部改回旧密码（并核对过旧密码能登录）" || bad "验证失败后没有回滚（退出码 ${rc}；34 号现在是 $(awk '{print $2}' "$STATE/users-$B34")）：${out}"
pw_env
out=$(with FAKE_LOGIN_ALL_BROKEN=1 'run remote/passwd.sh change' 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "有 broker 没能恢复原样" && printf '%s' "$out" | grep -q "把" && ok "旧密码也对不上（回滚失败）：如实说现在两边可能不一致、该怎么办" || bad "回滚失败时说得不清楚（退出码 ${rc}）：${out}"
pw_env
printf 'app %s\n' "$APP_PASSWORD" >"$STATE/fail-user-$B32"
out=$(run remote/passwd.sh change 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "在 broker 10.0.0.32:10911 上改密码没有成功" && [ "$(awk '{print $2}' "$STATE/users-$B31")" = "$APP_PASSWORD" ] && ok "有一台 broker 改不了：说清是哪台，前面改过的都改回去" || bad "单台失败时处理不对（退出码 ${rc}）：${out}"
pw_env
out=$(with FAKE_CONTAINER=0 'run remote/passwd.sh change' 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "没有改任何东西" && ok "容器没在运行：什么都不改" || bad "容器没在运行时没有拒绝（${rc}）：${out}"
expect "新密码里有不能用的字符" 1 "不能用的字符" with 'NEW_PASSWORD=bad"pw 123' 'run remote/passwd.sh change'
expect "不认识的账号" 1 "只支持 app / ui" with ACCOUNT=admin 'run remote/passwd.sh change'
expect "业务账号和管理员同名：拒绝" 1 "这里不改管理员" with "APP_USER=rocketmq" 'run remote/passwd.sh change'

pw_env; rm -f "$STATE/users-$B31" "$STATE/users-$B34"; export APP_USER=orders
printf 'orders %s\n' "$APP_PASSWORD" >"$STATE/users-$B32"; printf 'orders %s\n' "$APP_PASSWORD" >"$STATE/users-$B33"
out=$(run remote/passwd.sh change 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "broker 10.0.0.31:10911 上没有账号 orders" && printf '%s' "$out" | grep -q "已新建业务账号 orders 并授权" && printf '%s' "$out" | grep -q "要手工删" && [ "$(awk '{print $2}' "$STATE/users-$B31")" = "$NEWPW" ] && ok "哪台没有这个账号就在哪台新建（改过账号名）：按新名字建好并授权" || bad "账号不存在时没有新建（退出码 ${rc}）：${out}"
[ "$(grep -c 'mqadmin createAcl' "$CALLS")" = 2 ] && ok "只给缺账号的两台授权" || bad "授权次数不对：$(grep -c createAcl "$CALLS")"
pw_env; rm -f "$STATE/users-$B31"; export APP_USER=orders
out=$(with FAKE_ACL_FAIL=1 'run remote/passwd.sh change' 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "新建账号没有成功" && ! grep -qs '^orders ' "$STATE/users-$B31" && ok "新建后授权失败：把刚建的账号删掉" || bad "授权失败后处理不对（退出码 ${rc}；31 号还在吗 $(cat "$STATE/users-$B31" 2>/dev/null)）：${out}"

echo "== 修改账号密码：节点上的配置文件 =="
# 业务账号的密码只存在各台 broker 自己的账号库里，节点上没有哪个配置文件写着它：改完不用换文件、不用重启
pw_env; export APP_PASSWORD=$NEWPW
expect "重新生成配置" 0 "已生成配置" run remote/render.sh
if grep -rqF "$NEWPW" "$TMP/base/.incoming"; then bad "业务账号的密码出现在了节点的配置文件里：$(grep -rlF "$NEWPW" "$TMP/base/.incoming" | tr '\n' ' ')"; else ok "生成的配置文件里没有业务账号的密码（所以改它不用动任何文件）"; fi
expect "同步进部署目录" 0 "配置已同步" run remote/apply.sh
grep -qx 'secretKey: Admin_Pass_12345' "$TMP/base/rocketmq/tools.yml" && grep -qF '"secretKey":"Admin_Pass_12345"' "$TMP/base/rocketmq/broker.conf" && ok "管理员的凭据（tools.yml、broker.conf）没有动" || bad "管理员的凭据被改了"

echo "== 修改账号密码：管理界面账号 =="
pw_env; export ACCOUNT=ui
expect "第一步只做检查" 0 "后面的步骤重新生成配置" run remote/passwd.sh change
grep -q 'mqadmin createUser\|mqadmin updateUser' "$CALLS" && bad "改管理界面账号时不该动 RocketMQ 里的账号" || ok "没有动 RocketMQ 里的账号"
expect "部署里没有管理界面节点：拒绝" 1 "没有「管理界面」节点" with "QIMEN_NODES=10.0.0.31 22 namesrv,broker broker-a" 'run remote/passwd.sh change'
pw_env; export ACCOUNT=ui
( as 10.0.0.34 broker,grpc,dashboard >/dev/null )
with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/render.sh' >/dev/null 2>&1
with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/apply.sh' >/dev/null 2>&1
( cd "$TMP/base" && docker compose up -d --force-recreate dashboard )
[ "$(cat "$STATE/ui-pass" 2>/dev/null)" = "uiadmin=Ui_Pass_12345,1" ] || bad "测试准备：假的管理界面没有拿到旧密码（$(cat "$STATE/ui-pass" 2>/dev/null)）"
export UI_PASSWORD=$NEWPW
with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/render.sh' >/dev/null 2>&1
with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/apply.sh' >/dev/null 2>&1
: >"$CALLS"
out=$(with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/passwd.sh ui' 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "用新密码登录验证通过" && [ "$(cat "$STATE/ui-pass")" = "uiadmin=New_Pass_67890,1" ] && ok "管理界面：重建容器后用新密码登录验证通过" || bad "管理界面改密码没有成功（退出码 ${rc}）：${out}"
grep -q '^docker compose up -d --force-recreate dashboard$' "$CALLS" && ok "只重建了管理界面" || bad "重建的范围不对：$(grep compose "$CALLS")"
if grep -qF "$NEWPW" "$CALLS" || printf '%s' "$out" | grep -qF "$NEWPW"; then bad "管理界面的新密码出现在了命令行或输出里"; else ok "新密码没有出现在命令行和输出里（经标准输入交给 curl）"; fi
: >"$CALLS"
expect "改的是业务账号时，这一步什么都不做" 0 "这一步不用做" with ACCOUNT=app 'run remote/passwd.sh ui'
[ ! -s "$CALLS" ] && ok "没有重建管理界面" || bad "改业务账号时不该重建管理界面"
export UI_PASSWORD=Ui_Pass_12345
with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/render.sh' >/dev/null 2>&1
with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/apply.sh' >/dev/null 2>&1
export UI_PASSWORD=$NEWPW
expect "配置里不是新密码：登录验证失败，如实报" 1 "用新密码登录不了" with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" 'run remote/passwd.sh ui'
expect "界面一直起不来：说明没法验证、配置里已经是新密码" 1 "还连不上" with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" FAKE_UI_DOWN=1 'run remote/passwd.sh ui'
expect "重建容器失败" 1 "重建管理界面的容器没有成功" with "QIMEN_NODE_HOST=10.0.0.34" "QIMEN_NODE_ROLES=broker,grpc,dashboard" FAKE_COMPOSE_FAIL=1 'run remote/passwd.sh ui'

echo "== 修改账号密码：清单 =="
toml_cmd() { awk '/^id = "passwd"$/{seen++} seen == 2 {f=1} f && /^\[\[command\]\]$/{exit} f{print}' "$PACK/pack.toml"; }
toml_cmd | grep -qx 'steps = \["passwd", "render", "localize", "apply", "passwd-ui"\]' && ok "步骤：改密码 → 生成配置 → 同步 → 管理界面换上" || bad "passwd 命令的步骤不对"
toml_cmd | grep -qx 'after = "passwd"' && ok "改成之后当场保存，后面的步骤拿到的是新密码" || bad "saves.after 不对"
opts=$(toml_cmd | sed -n 's/^options = \[\(.*\)\]$/\1/p' | tr -d '" ' | tr ',' '\n')
miss=""; for o in $opts; do if ! toml_cmd | grep -q "^$o = \"[A-Z_]*_PASSWORD\"$"; then miss="$miss $o"; fi; done
[ -n "$opts" ] && [ -z "$miss" ] && ok "每个可选的账号都对应一个保存的密码（$(echo $opts)）" || bad "saves.to 没有覆盖：${miss}"
if printf '%s\n' "$opts" | grep -qx admin; then bad "管理员不该出现在可改的账号里"; else ok "管理员不在可改的账号里（broker 之间、Proxy、管理界面都拿它互相认证）"; fi
awk '/^id = "passwd"$/{f=1} f && /^single = /{print; exit} f && /^\[\[/{exit}' "$PACK/pack.toml" | grep -qx 'single = true' && ok "业务账号只在一台上改（账号是整个集群共用的）" || bad "passwd 步骤应该只在一台上做"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
