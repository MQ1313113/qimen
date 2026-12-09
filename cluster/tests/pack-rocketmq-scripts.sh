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
  ps) case "$*" in *'{{.Names}}'*) [ -n "${FAKE_PS:-}" ] && printf '%s\n' $FAKE_PS ;; esac; exit 0 ;;
  exec)
    [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1
    # 往一个不存在的容器里 exec：和真的一样失败
    box=""; for x in "$@"; do case "$x" in rmq-*) box=$x; break ;; esac; done
    case " ${FAKE_RUNNING-rmq-broker rmq-namesrv rmq-proxy} " in *" $box "*) ;; *) echo "Error response from daemon: No such container: $box" >&2; exit 1 ;; esac ;;
  *) exit 0 ;;
esac
cmd="${@: -1}"   # docker exec [-e VAR] <容器> bash -c "<命令>"
case " $* " in *" -e APP_PASSWORD "*) echo "PWENV=${APP_PASSWORD:+已传入}" >>"$CALLS" ;; esac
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
  *"mqadmin createUser"*|*"mqadmin updateUser"*|*"mqadmin createAcl"*) echo "ok" ;;
  *"mqadmin listUser"*) [ -n "${FAKE_NO_USER:-}" ] || echo "app  Normal  enable" ;;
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

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
