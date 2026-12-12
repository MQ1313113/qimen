#!/usr/bin/env bash
# 离线测试 Kafka 部署包（src-tauri/packs/kafka）里的节点脚本：用假的 docker / curl 模拟容器和 Kafka 命令行工具，
# 把校验规则、滚动身份、探测的三种结果、授权、停止顺序、换镜像、冒烟测试、下载监控组件、同步配置都跑一遍。
# 不连任何主机，不往仓库里写东西。证明不了真实 Docker / Kafka 的行为（那要真机）。
#
# 用法：/bin/bash cluster/tests/pack-kafka-scripts.sh
#       QIMEN_TEST_PACK=<副本目录> 可以指到一份改过的副本上，验证测试本身抓得到问题
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/kafka"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-kafka-scripts.XXXXXX")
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
  inspect) [ "${FAKE_CONTAINER:-1}" = 1 ] || exit 1; echo "${FAKE_HEALTH:-healthy}"; exit 0 ;;
  exec) ;;
  ps) case " $* " in *" -a "*) exit 0 ;; esac; for n in ${FAKE_PS:-}; do echo "$n"; done; exit 0 ;;
  stats)
    [ -z "${FAKE_STATS_FAIL:-}" ] || { echo "Cannot connect to the Docker daemon" >&2; exit 1; }
    for n in "$@"; do case "$n" in kafka*) echo "    ${n}：812MiB / 2GiB（39.65%）" ;; esac; done; exit 0 ;;
  compose)
    [ -z "${FAKE_COMPOSE_FAIL:-}" ] || exit 1
    # 重建管理界面：它从这一刻的 docker-compose.yml 里拿登录密码（和真的一样，不重建就还是旧的）
    case "$*" in *"--force-recreate kafka-ui"*) sed -n 's/^ *SPRING_SECURITY_USER_PASSWORD: "\(.*\)"$/\1/p' docker-compose.yml >"$STATE/ui-pass" ;; esac
    exit 0 ;;
  *) exit 0 ;;
esac
cmd="${@: -1}"   # docker exec kafka bash -c "<命令>"
# 带状态的账号：$STATE/scram-<账号> 里是它现在的密码。新密码只从标准输入进来（和真的一样），命令行上没有
user_of() { printf '%s' "$cmd" | sed -n 's/.*--entity-name \([A-Za-z0-9_.-]*\).*/\1/p'; }
case "$cmd" in
  *kafka-configs.sh*--describe*)
    [ -z "${FAKE_ADMIN_BAD:-}" ] || { echo "org.apache.kafka.common.errors.SaslAuthenticationException: Authentication failed during authentication due to invalid credentials with SASL mechanism SCRAM-SHA-512" >&2; exit 1; }
    u=$(user_of); [ ! -f "$STATE/scram-$u" ] || echo "SCRAM credential configs for user-principal '$u' are SCRAM-SHA-512=iterations=4096"
    exit 0 ;;
  *kafka-configs.sh*--add-config-file*)
    line=$(cat)
    n=$(cat "$STATE/alter-count" 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" >"$STATE/alter-count"
    [ -z "${FAKE_ADMIN_BAD:-}" ] || { echo "SaslAuthenticationException: Authentication failed" >&2; exit 1; }
    [ "${FAKE_ALTER_FAIL_NTH:-0}" != "$n" ] || { echo "org.apache.kafka.common.errors.TimeoutException: Timed out waiting for a node assignment" >&2; exit 1; }
    case "$line" in SCRAM-SHA-512=password=?*) ;; *) echo "Invalid credential property" >&2; exit 1 ;; esac
    u=$(user_of); printf '%s' "${line#SCRAM-SHA-512=password=}" >"$STATE/scram-$u"
    echo "Completed updating config for user $u."; exit 0 ;;
  *kafka-configs.sh*--delete-config*)
    [ -z "${FAKE_DELETE_FAIL:-}" ] || exit 1
    rm -f "$STATE/scram-$(user_of)"; exit 0 ;;
  *kafka-topics.sh*--list*)
    line=$(cat)
    [ -z "${FAKE_LOGIN_FAIL:-}" ] || exit 1
    u=$(printf '%s' "$line" | sed -n 's/.*username="\([^"]*\)".*/\1/p'); p=$(printf '%s' "$line" | sed -n 's/.*password="\([^"]*\)".*/\1/p')
    [ -f "$STATE/scram-$u" ] && [ "$(cat "$STATE/scram-$u")" = "$p" ] || exit 1
    exit 0 ;;
  *kafka-topics.sh*--under-replicated-partitions*)
    [ -z "${FAKE_URP_FAIL:-}" ] || exit 1
    i=0; while [ $i -lt "${FAKE_URP:-0}" ]; do echo "	Topic: t	Partition: $i	Leader: 101	Replicas: 101,102	Isr: 101"; i=$((i + 1)); done ;;
  *kafka-metadata-quorum.sh*"describe --replication"*)
    [ -z "${FAKE_QUORUM_FAIL:-}" ] || exit 1
    echo "NodeId	DirectoryId	LogEndOffset	Lag	LastFetchTimestamp	LastCaughtUpTimestamp	Status"
    echo "1	dirA	500	0	1	1	Leader"
    echo "2	dirB	500	${FAKE_LAG:-0}	1	1	Follower"
    [ -n "${FAKE_QUORUM_SHORT:-}" ] || echo "3	dirC	500	0	1	1	Follower" ;;
  *kafka-metadata-quorum.sh*"describe --status"*)
    [ -z "${FAKE_LEADER_FAIL:-}" ] || exit 1
    echo "ClusterId:              abc"; echo "LeaderId:               ${FAKE_LEADER-1}" ;;
  *kafka-broker-api-versions.sh*)
    [ -z "${FAKE_API_FAIL:-}" ] || exit 1
    for id in ${FAKE_REGISTERED-101 102 103}; do echo "10.0.0.x:9092 (id: $id rack: az1) -> ("; done ;;
  *kafka-acls.sh*) exit "${FAKE_ACL_RC:-0}" ;;
  *kafka-topics.sh*--create*) touch "$STATE/topic" ;;
  *kafka-topics.sh*--delete*) rm -f "$STATE/topic" ;;
  *kafka-topics.sh*"--describe --topic"*) echo "	Topic: x	Partition: 0	Leader: 101	Replicas: 101,102,103	Isr: 101,102,103" ;;
  *kafka-producer-perf-test.sh*) echo "20000 records sent, 51282.1 records/sec" ;;
  *kafka-console-consumer.sh*) echo "${FAKE_CONSUMED:-20000}" ;;
  *kafka-consumer-groups.sh*) : ;;
esac
exit 0
EOS
cat >"$BIN/curl" <<'EOS'
#!/bin/bash
echo "curl $*" >>"$CALLS"
case " $* " in *" -K - "*)
  # 登录管理界面：账号密码从标准输入来。界面的密码是它上次重建时从配置里拿的那个
  cfg=$(cat)
  [ -z "${FAKE_UI_DOWN:-}" ] && [ -f "$STATE/ui-pass" ] || exit 7
  p=$(printf '%s\n' "$cfg" | sed -n 's/^data-urlencode = "password=\(.*\)"$/\1/p')
  if [ "$p" = "$(cat "$STATE/ui-pass")" ]; then printf 'HTTP/1.1 302 Found\r\nLocation: /\r\n\r\n'; else printf 'HTTP/1.1 302 Found\r\nLocation: /login?error\r\n\r\n'; fi
  exit 0 ;;
esac
out=""; while [ $# -gt 0 ]; do [ "$1" = -o ] && out=$2; shift; done
[ -z "${FAKE_CURL_FAIL:-}" ] || { echo partial >"$out"; exit 22; }
echo "jar-bytes" >"$out"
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

SPLIT="10.0.0.11 22 controller 1 -
10.0.0.12 22 controller 2 -
10.0.0.13 22 controller 3 -
10.0.0.21 22 broker 101 az1
10.0.0.22 22 broker 102 az2
10.0.0.23 22 broker,ui 103 az3"
COMBINED="10.0.0.11 22 controller,broker 1 az1
10.0.0.12 22 controller,broker 2 az2
10.0.0.13 22 controller,broker 3 az3
10.0.0.31 22 ui - -"

base_env() {
  export BASE_DIR="$TMP/base" DATA_DIR=/data/kafka CLUSTER_ID=AbCdEfGhIjKlMnOpQrStUv
  export ADMIN_USER=admin ADMIN_PASSWORD=Admin_Pass_12345 APP_USER=app APP_PASSWORD=App_Pass_12345 UI_PASSWORD=Ui_Pass_12345
  export BROKER_PORT=9092 CONTROLLER_PORT=9093 JMX_EXPORTER_PORT=7071 UI_PORT=8080 KAFKA_EXPORTER_PORT=9308
  export REPLICATION_FACTOR=3 MIN_INSYNC_REPLICAS=2 METRICS_ENABLE=true JMX_AGENT_VERSION=1.0.1
  export QIMEN_NODES="$SPLIT" QIMEN_NODE_HOST=10.0.0.21 QIMEN_NODE_ROLES=broker
  unset FAKE_CONTAINER FAKE_HEALTH FAKE_URP FAKE_URP_FAIL FAKE_QUORUM_FAIL FAKE_QUORUM_SHORT FAKE_LAG FAKE_LEADER FAKE_LEADER_FAIL \
    FAKE_API_FAIL FAKE_REGISTERED FAKE_ACL_RC FAKE_CONSUMED FAKE_CURL_FAIL IMAGE SMOKE_KEEP \
    FAKE_PS FAKE_STATS_FAIL FAKE_COMPOSE_FAIL FAKE_ADMIN_BAD FAKE_ALTER_FAIL_NTH FAKE_DELETE_FAIL FAKE_LOGIN_FAIL FAKE_UI_DOWN \
    ACCOUNT NEW_PASSWORD MEM_LIMIT_MB BROKER_HEAP_MB CONTROLLER_HEAP_MB QIMEN_LAYOUT \
    TLS_CERT TLS_KEY TLS_CA TLS_VERIFY_HOSTNAME
  rm -rf "$TMP/base"; mkdir -p "$TMP/base"; rm -f "$STATE"/*; : >"$CALLS"
}
# 标准输入给空的：引擎执行节点脚本时就是这样，脚本不该等着读它
run() { bash "$PACK/$1" "${@:2}" </dev/null; }
with() { ( for kv in "${@:1:$#-1}"; do export "$kv"; done; eval "${@: -1}" ); }
as() { echo "QIMEN_NODE_HOST=$1 QIMEN_NODE_ROLES=$2"; }

echo "== 校验节点和参数 =="
base_env
expect "controller 与 broker 分开的 6 台通过" 0 "controller 3 台，broker 3 台，ui 1 台；副本数 3" run remote/check-inventory.sh
expect "combined 三台 + 单独一台 ui（写在最后）通过" 0 "校验通过" with "QIMEN_NODES=$COMBINED" 'run remote/check-inventory.sh'
expect "controller 是偶数台" 1 "controller 数量必须为奇数（当前 2）" with "QIMEN_NODES=10.0.0.11 22 controller,broker 1 -
10.0.0.12 22 controller,broker 2 -" 'run remote/check-inventory.sh'
expect "node_id 重复（跨角色也不行）" 1 "node_id 重复：1" with "QIMEN_NODES=10.0.0.11 22 controller 1 -
10.0.0.21 22 broker 1 -" 'run remote/check-inventory.sh'
expect "broker 没填 node_id" 1 "必须填 node_id" with "QIMEN_NODES=10.0.0.11 22 controller 1 -
10.0.0.21 22 broker - -" 'run remote/check-inventory.sh'
expect "没有 broker" 1 "至少需要 1 个 broker" with "QIMEN_NODES=10.0.0.11 22 controller 1 -" 'run remote/check-inventory.sh'
expect "broker 不足 3 台只是提醒，副本数自动降低" 0 "副本数将降为 1" with "QIMEN_NODES=10.0.0.11 22 controller,broker 1 -" 'run remote/check-inventory.sh'
expect "最少同步副本数不小于副本数" 1 "必须小于「副本数」" with MIN_INSYNC_REPLICAS=3 'run remote/check-inventory.sh'
expect "管理员和业务账号同名" 1 "不能相同" with APP_USER=admin 'run remote/check-inventory.sh'
expect "密码里有不允许的字符" 1 "APP_PASSWORD 至少 6 位" with 'APP_PASSWORD=bad pass"1' 'run remote/check-inventory.sh'
expect "集群 ID 格式不对" 1 "集群 ID 应该是 22 个字符" with CLUSTER_ID=short 'run remote/check-inventory.sh'

echo "== 滚动身份（纯 controller 先、leader 其次、broker 最后） =="
base_env
expect "broker" 0 "broker" run probe/identity.sh
expect "controller 兼 broker 算 broker" 0 "broker" with $(as 10.0.0.11 controller,broker) "QIMEN_NODES=$COMBINED" 'run probe/identity.sh'
expect "纯 controller、不是 leader" 0 "controller" with $(as 10.0.0.12 controller) 'run probe/identity.sh'
expect "纯 controller、是当前 leader" 0 "leader" with $(as 10.0.0.11 controller) 'run probe/identity.sh'
expect "leader 换成 3 号时，1 号就是普通 controller" 0 "controller" with $(as 10.0.0.11 controller) FAKE_LEADER=3 'run probe/identity.sh'
expect "查不到 leader 时按 leader 排（宁可晚动）" 0 "leader" with $(as 10.0.0.12 controller) FAKE_LEADER_FAIL=1 'run probe/identity.sh'
expect "leader 查出来是空的也按 leader 排" 0 "leader" with $(as 10.0.0.12 controller) FAKE_LEADER= 'run probe/identity.sh'

echo "== 探测的三种结果 =="
base_env
expect "容器健康" 0 "" run probe/kafka-healthy.sh
expect "没有健康检查的容器在运行也算健康" 0 "" with FAKE_HEALTH=running 'run probe/kafka-healthy.sh'
expect "容器还在启动 = 不健康" 1 "容器状态 starting" with FAKE_HEALTH=starting 'run probe/kafka-healthy.sh'
expect "容器不存在 = 查不出来" 2 "容器 kafka 不存在" with FAKE_CONTAINER=0 'run probe/kafka-healthy.sh'
expect "仲裁正常" 0 "" run probe/quorum.sh
expect "仲裁里少一个 controller" 1 "只有 2/3 个" with FAKE_QUORUM_SHORT=1 'run probe/quorum.sh'
expect "有 controller 复制延迟太大" 1 "只有 2/3 个" with FAKE_LAG=5000 'run probe/quorum.sh'
expect "仲裁查询失败 = 查不出来" 2 "查询 KRaft 仲裁失败" with FAKE_QUORUM_FAIL=1 'run probe/quorum.sh'
expect "broker 已注册" 0 "" run probe/registered.sh
expect "broker 还没注册" 1 "broker 101 还没有注册" with "FAKE_REGISTERED=102 103" 'run probe/registered.sh'
expect "id 是 1010 不能当成 101 已注册" 1 "还没有注册" with "FAKE_REGISTERED=1010 102" 'run probe/registered.sh'
expect "注册查询失败 = 查不出来" 2 "查询已注册的 broker 失败" with FAKE_API_FAIL=1 'run probe/registered.sh'

echo "== 滚动重启开始前的整体检查 =="
base_env
expect "没有未同步分区、查得到 leader" 0 "" run probe/rolling-ready.sh
expect "有未同步分区 = 不健康，给出数量" 1 "URP=2" with FAKE_URP=2 'run probe/rolling-ready.sh'
expect "未同步分区查询失败 = 查不出来，不当成 0" 2 "查询未同步分区失败" with FAKE_URP_FAIL=1 'run probe/rolling-ready.sh'
expect "查不到 leader = 查不出来" 2 "查询 KRaft leader 失败" with FAKE_LEADER_FAIL=1 'run probe/rolling-ready.sh'
expect "leader 是空的 = 查不出来" 2 "查询 KRaft leader 失败" with FAKE_LEADER= 'run probe/rolling-ready.sh'
expect "纯 controller 节点上也能查" 0 "" with $(as 10.0.0.11 controller) 'run probe/rolling-ready.sh'

echo "== 滚动重启每台之后的检查 =="
base_env
expect "broker：都恢复了" 0 "" run probe/recovered.sh
expect "broker：容器还没好" 1 "容器状态 starting" with FAKE_HEALTH=starting 'run probe/recovered.sh'
expect "broker：还没重新注册" 1 "还没有注册" with "FAKE_REGISTERED=102 103" 'run probe/recovered.sh'
expect "broker：副本还没追平" 1 "副本还没有追平（URP=3）" with FAKE_URP=3 'run probe/recovered.sh'
expect "broker：未同步分区查询失败 = 查不出来，不当成追平了" 2 "查询未同步分区失败" with FAKE_URP_FAIL=1 'run probe/recovered.sh'
expect "broker：仲裁不正常" 1 "只有 2/3 个" with FAKE_QUORUM_SHORT=1 'run probe/recovered.sh'
expect "broker：仲裁查不出来" 2 "查询 KRaft 仲裁失败" with FAKE_QUORUM_FAIL=1 'run probe/recovered.sh'
expect "纯 controller：不看 broker 注册和副本（那些查不出来也不影响）" 0 "" with $(as 10.0.0.11 controller) FAKE_URP_FAIL=1 FAKE_API_FAIL=1 'run probe/recovered.sh'
expect "纯 controller：仲裁不正常照样拦住" 1 "只有 2/3 个" with $(as 10.0.0.11 controller) FAKE_QUORUM_SHORT=1 'run probe/recovered.sh'

echo "== 命令行工具的调用方式 =="
base_env; run probe/rolling-ready.sh >/dev/null 2>&1
grep '^docker exec' "$CALLS" | grep -q 'unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS' && ok "先去掉容器里给 broker 用的 JVM 变量（否则工具会抢监控端口起不来）" || bad "没有去掉 KAFKA_OPTS 等变量"
grep '^docker exec' "$CALLS" | grep -q -- '--bootstrap-server 10.0.0.21:9092,10.0.0.22:9092,10.0.0.23:9092 --command-config /etc/kafka/mq/admin.properties' && ok "连的是全部 broker，凭据用容器里的配置文件" || bad "bootstrap 或凭据的传法不对"
if grep -qE 'Admin_Pass_12345|App_Pass_12345' "$CALLS"; then bad "密码出现在了命令行上"; else ok "密码没有出现在命令行上"; fi

echo "== 授权、停止、重建 =="
base_env
expect "给业务账号授权" 0 "授权完成" run remote/grant-acl.sh
[ "$(grep -c 'kafka-acls.sh' "$CALLS")" = 2 ] && grep -q -- "--allow-principal User:app --operation All --topic '\*' --group '\*' --transactional-id '\*'" "$CALLS" && ok "两条授权（资源权限 + 集群级的幂等写）" || bad "授权命令不对"
expect "授权失败要如实失败" 1 "" with FAKE_ACL_RC=1 'run remote/grant-acl.sh'
: >"$CALLS"
expect "纯 broker：这一步就停" 0 "" run remote/stop-broker.sh
grep -q '^docker compose stop kafka$' "$CALLS" && ok "纯 broker 执行了 compose stop" || bad "纯 broker 没有停"
: >"$CALLS"
expect "同时是 controller 的 broker：留到下一步" 0 "留到下一步再停" with $(as 10.0.0.11 controller,broker) 'run remote/stop-broker.sh'
[ ! -s "$CALLS" ] && ok "它这一步没有碰 docker" || bad "controller 兼 broker 不该在这一步停"
printf 'KAFKA_IMAGE=apache/kafka:4.1.0\nKAFKA_UI_IMAGE=kafbat/kafka-ui:v1.3.0\nDATA_DIR=/data/kafka\n' >"$TMP/base/.env"
: >"$CALLS"
expect "不带镜像 = 只重建" 0 "" run remote/recreate-kafka.sh
grep -q '^docker compose up -d --force-recreate kafka$' "$CALLS" && grep -q '^KAFKA_IMAGE=apache/kafka:4.1.0$' "$TMP/base/.env" && ok "重建了容器，镜像没动" || bad "重启不该改镜像"
expect "升级：镜像写进 .env 再重建" 0 "镜像已改为 apache/kafka:4.1.1" with IMAGE=apache/kafka:4.1.1 'run remote/recreate-kafka.sh'
grep -q '^KAFKA_IMAGE=apache/kafka:4.1.1$' "$TMP/base/.env" && grep -q '^KAFKA_UI_IMAGE=kafbat/kafka-ui:v1.3.0$' "$TMP/base/.env" && ok ".env 里只改了 Kafka 镜像" || bad ".env 改得不对"
: >"$CALLS"
expect "镜像名里有奇怪的字符" 1 "不支持的字符" with 'IMAGE=apache/kafka:4.1.1;reboot' 'run remote/recreate-kafka.sh'
grep -q force-recreate "$CALLS" && bad "被拒绝的升级不该重建容器" || ok "被拒绝的升级没有动容器"
rm -f "$TMP/base/.env"
expect "还没安装时说明原因" 1 "还没有安装" run remote/recreate-kafka.sh

echo "== 冒烟测试 =="
base_env
expect "写入和读回一致" 0 "冒烟测试通过" run remote/smoke.sh
[ ! -f "$STATE/topic" ] && ok "测试 topic 用完已删除" || bad "测试 topic 没有删掉"
grep 'kafka-topics.sh' "$CALLS" | grep -q -- '--partitions 3 --replication-factor 3' && ok "按 broker 数建 3 分区 3 副本" || bad "建 topic 的参数不对"
grep 'kafka-producer-perf-test.sh' "$CALLS" | grep -q -- '--producer.config /etc/kafka/mq/app.properties' && ok "写入用的是业务账号" || bad "写入没有用业务账号"
base_env
expect "读回的条数不对要失败" 1 "消费到 19990 条，期望 20000" with FAKE_CONSUMED=19990 'run remote/smoke.sh'
[ ! -f "$STATE/topic" ] && ok "失败时测试 topic 也删掉了" || bad "失败时测试 topic 留在了集群里"
base_env
expect "勾了保留就不删" 0 "已保留测试 topic" with SMOKE_KEEP=true 'run remote/smoke.sh'
[ -f "$STATE/topic" ] && ok "测试 topic 还在" || bad "勾了保留却删掉了"
expect "只有 1 台 broker 时副本数降为 1" 0 "副本数 1" with "QIMEN_NODES=10.0.0.21 22 controller,broker 1 -" 'run remote/smoke.sh'

echo "== 下载监控组件 =="
base_env
expect "只跑管理界面的节点不需要" 0 "不需要监控组件" with $(as 10.0.0.31 ui) 'run remote/fetch-jmx.sh'
[ ! -d "$TMP/base/.cache" ] && ok "没有下载任何东西" || bad "ui 节点不该下载"
expect "下载并保存" 0 "已保存到" run remote/fetch-jmx.sh
[ -s "$TMP/base/.cache/jmx_prometheus_javaagent-1.0.1.jar" ] && grep -q 'repo1.maven.org/maven2/io/prometheus/jmx/jmx_prometheus_javaagent/1.0.1/jmx_prometheus_javaagent-1.0.1.jar' "$CALLS" && ok "从 Maven 中央仓库取对应版本" || bad "下载地址或保存位置不对"
: >"$CALLS"
expect "已经有了就不再下载" 0 "不用下载" run remote/fetch-jmx.sh
grep -q '^curl' "$CALLS" && bad "已有文件时不该再下载" || ok "没有再发起下载"
rm -rf "$TMP/base/.cache"
expect "下载失败：说明怎么办" 1 "手工把它放到" with FAKE_CURL_FAIL=1 'run remote/fetch-jmx.sh'
[ -z "$(ls "$TMP/base/.cache" 2>/dev/null)" ] && ok "下载到一半的文件没有留下（不会被当成可用）" || bad "留下了不完整的文件：$(ls "$TMP/base/.cache")"
expect "版本号里有奇怪的字符" 1 "不支持的字符" with 'JMX_AGENT_VERSION=1.0/../x' 'run remote/fetch-jmx.sh'

echo "== 同步配置 =="
base_env
mkdir -p "$TMP/base/kafka" "$TMP/base/.incoming/kafka" "$TMP/base/.cache"
echo old >"$TMP/base/kafka/server.properties"; echo keep >"$TMP/base/.cache/x.jar"
echo new >"$TMP/base/.incoming/kafka/server.properties"; echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"
expect "暂存目录不完整（缺 .env）时什么都不动" 1 "暂存目录不完整" run remote/apply.sh
[ "$(cat "$TMP/base/kafka/server.properties")" = old ] && ok "部署目录没有被改动" || bad "不完整时不该改部署目录"
echo "KAFKA_IMAGE=x" >"$TMP/base/.incoming/.env"
expect "完整时同步进去" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/kafka/server.properties")" = new ] && [ -f "$TMP/base/.cache/x.jar" ] && [ ! -d "$TMP/base/.incoming" ] && ok "配置换成新的，缓存的 jar 还在，暂存目录已清掉" || bad "同步结果不对"
grep -q "^chown -R 1000:1000 $TMP/base/kafka$" "$CALLS" && ok "kafka 目录属主改成容器里的用户（1000）" || bad "没有设置 kafka 目录的属主"
[ "$(stat -f %Lp "$TMP/base/.env" 2>/dev/null || stat -c %a "$TMP/base/.env")" = 600 ] && ok ".env 权限是 600" || bad ".env 权限不对"

echo "== 初始化脚本从环境变量算出的目录和端口 =="
# 只取脚本开头「算参数」的那一段来执行（后面要 root、要装软件，这里跑不了）
prep_vars() { ( eval "$(awk '/^\[ -n "\$PRODUCT" \]/{exit} NR>1{print}' "$PACK/remote/node-prepare.sh" | grep -v '^set -euo')"; echo "product=$PRODUCT dirs=[$DIRS] ports=[$PORTS] ka=$KEEPALIVED" ); }
base_env
expect "broker：数据目录 + broker 端口 + 监控端口" 0 "product=kafka dirs=[/data/kafka/data:1000 /data/kafka/logs:1000] ports=[7071 9092 ] ka=0" prep_vars
expect "controller 兼 broker 兼 ui：端口都放行" 0 "ports=[7071 8080 9092 9093 9308 ]" with $(as 10.0.0.13 controller,broker,ui) prep_vars
expect "只跑管理界面：没有数据目录" 0 "dirs=[] ports=[8080 9308 ]" with $(as 10.0.0.31 ui) prep_vars
expect "关掉监控就不放行监控端口" 0 "ports=[9093 ]" with $(as 10.0.0.11 controller) METRICS_ENABLE=false prep_vars

echo "== TLS 证书（用户自己提供的） =="
EMQX_PACK="$(cd "$(dirname "$0")/../.." && pwd)/src-tauri/packs/emqx"
cmp -s "$PACK/remote/certs.sh" "$EMQX_PACK/remote/certs.sh" && ok "检查证书的脚本和 EMQX 包里的一字不差（它的用例在 pack-emqx-scripts.sh 里）" || bad "remote/certs.sh 和 EMQX 包里的不一样（几个包要一起改）"
base_env
expect "选了证书没选私钥" 1 "选了 TLS 证书却没有选私钥" with TLS_CERT=a.crt 'run remote/check-inventory.sh'
expect "只选了私钥" 1 "却没有选 TLS 证书" with TLS_KEY=a.key 'run remote/check-inventory.sh'
expect "证书和私钥都选了：通过" 0 "" with TLS_CERT=a.crt TLS_KEY=a.key 'run remote/check-inventory.sh'
awk '/^id = "key-upload"$/{f=1; next} f && /^id = /{exit} f && /^on = /{print; exit}' "$PACK/pack.toml" | grep -q '\["broker", "controller"\]' && ok "私钥只传到 broker / controller 节点（管理界面只拿 CA）" || bad "私钥上传的范围不对"
for c in install reconfigure; do
  awk -v c="$c" '$0 == "id = \"" c "\"" {f=1} f && /^steps = /{print; exit}' "$PACK/pack.toml" | grep -q '"cert-upload", "key-upload", "ca-upload", "certs", "render"' && ok "${c}：先传证书、检查，再生成配置" || bad "${c} 的步骤里证书没有排在生成配置之前"
done

if command -v openssl >/dev/null 2>&1; then
  # 证书里写的是什么地址，决定「节点之间校验证书名字」会不会出问题
  C="$TMP/pki"; mkdir -p "$C" "$TMP/base/.certs/cert" "$TMP/base/.certs/key"
  openssl req -newkey rsa:2048 -nodes -keyout "$C/mqtt.key" -out "$C/mqtt.csr" -subj "/CN=mqtt.example.com" >/dev/null 2>&1
  printf 'subjectAltName=DNS:mqtt.example.com,IP:10.0.0.100\n' >"$C/mqtt.ext"
  openssl x509 -req -in "$C/mqtt.csr" -signkey "$C/mqtt.key" -days 365 -extfile "$C/mqtt.ext" -out "$C/mqtt.crt" >/dev/null 2>&1
  printf 'subjectAltName=DNS:mqtt.example.com,IP:10.0.0.21,IP:10.0.0.22\n' >"$C/all.ext"
  openssl x509 -req -in "$C/mqtt.csr" -signkey "$C/mqtt.key" -days 365 -extfile "$C/all.ext" -out "$C/all.crt" >/dev/null 2>&1
  cp "$C/mqtt.crt" "$TMP/base/.certs/cert/"; cp "$C/all.crt" "$TMP/base/.certs/cert/"; cp "$C/mqtt.key" "$TMP/base/.certs/key/"
  out=$(with TLS_CERT=mqtt.crt TLS_KEY=mqtt.key TLS_VERIFY_HOSTNAME=true QIMEN_NODE_HOST=10.0.0.21 'run remote/certs.sh' 2>&1); rc=$?
  [ "$rc" = 0 ] && printf '%s' "$out" | grep -q "证书不覆盖这台节点的地址 10.0.0.21" && ok "节点地址不在证书的适用名单里：提醒（校验开着时集群可能起不来）" || bad "没有提醒证书不覆盖节点地址（退出码 ${rc}）：${out}"
  out=$(with TLS_CERT=all.crt TLS_KEY=mqtt.key TLS_VERIFY_HOSTNAME=true QIMEN_NODE_HOST=10.0.0.21 'run remote/certs.sh' 2>&1)
  printf '%s' "$out" | grep -q "证书不覆盖" && bad "地址在证书里时不该提醒：${out}" || ok "地址在证书里：不提醒"
  out=$(with TLS_CERT=mqtt.crt TLS_KEY=mqtt.key TLS_VERIFY_HOSTNAME=false QIMEN_NODE_HOST=10.0.0.21 'run remote/certs.sh' 2>&1)
  printf '%s' "$out" | grep -q "证书不覆盖" && bad "关掉主机名校验时不该提醒：${out}" || ok "关掉主机名校验：不提醒"
  # 前缀相同的地址不算（10.0.0.1 不能因为证书里有 10.0.0.11、10.0.0.100 就算覆盖）
  out=$(with TLS_CERT=mqtt.crt TLS_KEY=mqtt.key TLS_VERIFY_HOSTNAME=true QIMEN_NODE_HOST=10.0.0.1 'run remote/certs.sh' 2>&1)
  printf '%s' "$out" | grep -q "证书不覆盖这台节点的地址 10.0.0.1" && ok "只按完整地址比（10.0.0.1 不算被 10.0.0.100 覆盖）" || bad "地址匹配不严：${out}"
else
  echo "  [跳过] 本机没有 openssl，证书提醒的用例没有跑"
fi

base_env
mkdir -p "$TMP/base/kafka/tls" "$TMP/base/public"; echo OLDKEY >"$TMP/base/kafka/tls/node.key"; echo OLDCA >"$TMP/base/public/ca.crt"
mkdir -p "$TMP/base/.incoming/kafka"; echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"; echo conf >"$TMP/base/.incoming/kafka/server.properties"
expect "这次的配置不带证书（TLS 关了）" 0 "配置已同步" run remote/apply.sh
[ ! -e "$TMP/base/kafka/tls" ] && [ ! -e "$TMP/base/public" ] && ok "以前放进去的证书、私钥和公开的 CA 清掉了" || bad "TLS 关掉之后旧私钥还留在节点上"
mkdir -p "$TMP/base/.incoming/kafka/tls" "$TMP/base/.incoming/public"; echo NEWKEY >"$TMP/base/.incoming/kafka/tls/node.key"; echo NEWCA >"$TMP/base/.incoming/public/ca.crt"
echo "x: 1" >"$TMP/base/.incoming/docker-compose.yml"; echo "A=1" >"$TMP/base/.incoming/.env"
expect "这次的配置带证书" 0 "配置已同步" run remote/apply.sh
[ "$(cat "$TMP/base/kafka/tls/node.key")" = NEWKEY ] && [ "$(stat -f %Lp "$TMP/base/kafka/tls/node.key" 2>/dev/null || stat -c %a "$TMP/base/kafka/tls/node.key")" = 600 ] && ok "证书放进部署目录，别人读不了" || bad "证书没有放好或者权限不对"
[ "$(cat "$TMP/base/public/ca.crt")" = NEWCA ] && [ "$(stat -f %Lp "$TMP/base/public/ca.crt" 2>/dev/null || stat -c %a "$TMP/base/public/ca.crt")" = 644 ] && ok "公开的 CA 谁都能读（管理界面要用）" || bad "公开的 CA 不对"

echo "== 内存上限 =="
# 真的跑一遍生成配置（不带监控，省得准备 jar）
render_env() {
  export CLUSTER_NAME=kafka_prod TZ_NAME=Asia/Shanghai MEM_SHARE=100 KAFKA_IMAGE=apache/kafka:4.1.0 KAFKA_UI_IMAGE=kafbat/kafka-ui:v1.3.0 \
    KAFKA_EXPORTER_IMAGE=danielqsj/kafka-exporter:v1.9.0 UI_USER=uiadmin LOG_RETENTION_HOURS=168 LOG_RETENTION_BYTES=-1 MESSAGE_MAX_BYTES=10485760 \
    AUTO_CREATE_TOPICS=false METRICS_ENABLE=false QIMEN_ALLOW_NONROOT=1 QIMEN_ASSUME_CPU=8 QIMEN_ASSUME_MEM_MB=65536 \
    QIMEN_NODES="$COMBINED3" QIMEN_NODE_HOST=10.0.0.13 QIMEN_NODE_ROLES=controller,broker,ui
}
COMBINED3="10.0.0.11 22 controller,broker 1 az1
10.0.0.12 22 controller,broker 2 az2
10.0.0.13 22 controller,broker,ui 3 az3"
Y="$TMP/base/.incoming/docker-compose.yml"
heap_of() { sed -n 's/.*KAFKA_HEAP_OPTS: "-Xms\([0-9]*\)m -Xmx\([0-9]*\)m"/\1 \2/p' "$Y"; }
base_env; render_env
expect "不设上限：照常生成" 0 "已生成配置" run remote/render.sh
cp "$Y" "$TMP/compose-nolimit.yml"; cp "$TMP/base/.incoming/kafka/server.properties" "$TMP/sp-nolimit"
if grep -q 'mem_limit\|MaxDirectMemorySize' "$Y"; then bad "没设上限却写了 mem_limit / 堆外上限"; else ok "不设上限：容器没有 mem_limit，JVM 参数没有多东西"; fi
[ "$(heap_of)" = "10240 10240" ] && grep -q 'JAVA_OPTS: "-Xms512m -Xmx1g"' "$Y" && ok "不设上限：堆照旧按整台机器算（64G → 8G + 2G），管理界面的堆照旧" || bad "不设上限时的调优变了：$(heap_of)"
expect "上限填 0 = 不限制" 0 "" with MEM_LIMIT_MB=0 'run remote/render.sh'
cmp -s "$Y" "$TMP/compose-nolimit.yml" && cmp -s "$TMP/base/.incoming/kafka/server.properties" "$TMP/sp-nolimit" && ok "填 0 和不填生成的文件一模一样" || bad "填 0 和不填不一样"
expect "上限 2048：说明里带上限" 0 "内存上限 2048MB" with MEM_LIMIT_MB=2048 'run remote/render.sh'
[ "$(grep -c '^    mem_limit: ' "$Y")" = 3 ] && awk '/container_name: kafka$/{getline; print}' "$Y" | grep -qx '    mem_limit: 2048m' && ok "Kafka 容器的硬上限 = 2048m" || bad "Kafka 容器的 mem_limit 不对：$(grep -n mem_limit "$Y")"
[ "$(heap_of)" = "1024 1024" ] && ok "堆压到上限的一半（1024MB；broker 和 controller 两个下限加起来本来是 2048）" || bad "堆没有压下来：$(heap_of)"
grep -q -- '-Djava.awt.headless=true -XX:MaxDirectMemorySize=409m"' "$Y" && ok "堆外直接内存也有上限（上限的 20%）：堆 + 堆外 ≤ 上限的 70%" || bad "没有限制堆外内存"
grep -q '堆 1024MB' "$TMP/base/.incoming/kafka/server.properties" && ok "配置文件里记的堆大小跟着变" || bad "server.properties 里的堆大小没跟着变"
awk '/container_name: kafka-ui$/{getline; print}' "$Y" | grep -qx '    mem_limit: 768m' && grep -q 'JAVA_OPTS: "-Xms256m -Xmx512m"' "$Y" && ok "管理界面：上限 768m，堆降到 512m" || bad "管理界面的上限 / 堆不对"
awk '/container_name: kafka-exporter$/{getline; print}' "$Y" | grep -qx '    mem_limit: 256m' && ok "消费延迟指标：上限 256m" || bad "kafka-exporter 的上限不对"
if command -v ruby >/dev/null 2>&1; then
  ruby -ryaml -e 's = File.read(ARGV[0]); begin; YAML.load(s, aliases: true); rescue ArgumentError; YAML.load(s); end' "$Y" 2>/dev/null && ok "带上限的 docker-compose.yml 是合法的 YAML" || bad "带上限的 docker-compose.yml 不是合法的 YAML"
fi
expect "手工填的堆超过上限的一半也压下来" 0 "堆 1024MB" with MEM_LIMIT_MB=2048 BROKER_HEAP_MB=6000 'run remote/render.sh'
expect "机器比上限小：按机器算，上限照写" 0 "堆 2048MB" with MEM_LIMIT_MB=8192 QIMEN_ASSUME_MEM_MB=4096 'run remote/render.sh'
grep -qx '    mem_limit: 8192m' "$Y" && ok "容器上限仍是填的那个数" || bad "机器小时 mem_limit 不对"
expect "只跑管理界面的节点：只有辅助容器的上限" 0 "" with MEM_LIMIT_MB=2048 QIMEN_NODE_HOST=10.0.0.31 QIMEN_NODE_ROLES=ui "QIMEN_NODES=$COMBINED" 'run remote/render.sh'
[ "$(grep -c '^    mem_limit: ' "$Y")" = 2 ] && ! grep -q 'mem_limit: 2048m' "$Y" && ok "管理界面节点上没有 Kafka 的上限" || bad "管理界面节点的上限不对"
expect "上限太小直接拒绝" 1 "至少 512" with MEM_LIMIT_MB=256 'run remote/render.sh'
expect "上限不是数字" 1 "要填数字" with MEM_LIMIT_MB=2g 'run remote/render.sh'
awk '/^key = "MEM_LIMIT_MB"$/{f=1} f && /^default = /{print; exit}' "$PACK/pack.toml" | grep -qx 'default = "2048"' && ok "清单里内存上限默认 2048" || bad "清单里没有 MEM_LIMIT_MB 或默认值不对"

echo "== 状态里的内存用量 =="
base_env
out=$(with "FAKE_PS=kafka kafka-ui" 'run remote/status.sh' 2>&1)
printf '%s' "$out" | grep -q 'kafka：812MiB / 2GiB（39.65%）' && printf '%s' "$out" | grep -q 'kafka-ui：812MiB' && printf '%s' "$out" | grep -q '== KRaft 仲裁 ==' && ok "列出每个容器用了多少 / 上限多少，别的照常" || bad "状态里没有内存用量：${out}"
expect "docker stats 失败不影响状态" 0 "== KRaft 仲裁 ==" with "FAKE_PS=kafka" FAKE_STATS_FAIL=1 'run remote/status.sh'
out=$(with "FAKE_PS=kafka" FAKE_STATS_FAIL=1 'run remote/status.sh' 2>&1)
printf '%s' "$out" | grep -q '查不出来（docker stats 失败）' && ok "查不出来时说一声" || bad "docker stats 失败时没有说明"

echo "== 修改账号密码：业务账号 =="
NEWPW=New_Pass_67890
pw_env() { base_env; export ACCOUNT=app NEW_PASSWORD=$NEWPW QIMEN_PASSWD_TRIES=2 QIMEN_PASSWD_STEP=0 QIMEN_UI_WAIT_SECS=0; printf '%s' "$APP_PASSWORD" >"$STATE/scram-app"; }
pw_env
out=$(run remote/passwd.sh change 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "用新密码登录验证通过" && [ "$(cat "$STATE/scram-app")" = "$NEWPW" ] && ok "改成功：Kafka 里已经是新密码，并用新密码登录过" || bad "改密码没有成功（退出码 ${rc}）：${out}"
grep -q 'kafka-topics.sh.*--list' "$CALLS" && ok "真的用新密码连了一次集群" || bad "没有用新密码验证"
if grep -qF "$NEWPW" "$CALLS" || grep -qF "App_Pass_12345" "$CALLS" || grep -qF "Admin_Pass_12345" "$CALLS"; then bad "密码出现在了命令行上"; else ok "新旧密码都没有出现在任何命令行上（从标准输入进容器）"; fi
if printf '%s' "$out" | grep -qF "$NEWPW"; then bad "新密码出现在了输出里"; else ok "新密码没有出现在输出里"; fi
grep -q 'kafka-acls.sh' "$CALLS" && bad "账号本来就在，不该重新授权" || ok "账号本来就在：不动它的权限"
grep 'kafka-configs.sh' "$CALLS" | grep -q -- '--add-config-file' && ! grep 'kafka-configs.sh' "$CALLS" | grep -q -- '--add-config ' && ok "用的是 --add-config-file（密码在容器里的临时文件里）" || bad "kafka-configs 的调用方式不对"

pw_env
expect "管理员登录不了（旧凭据不对）：什么都不改" 1 "没有改任何东西" with FAKE_ADMIN_BAD=1 'run remote/passwd.sh change'
[ "$(cat "$STATE/scram-app")" = App_Pass_12345 ] && ok "Kafka 里还是原来的密码" || bad "管理员登录不了时密码却变了"
pw_env
expect "改的那一下失败：明说密码还是原来的" 1 "密码还是原来的" with FAKE_ALTER_FAIL_NTH=1 'run remote/passwd.sh change'
[ "$(cat "$STATE/scram-app")" = App_Pass_12345 ] && ok "确实没变" || bad "失败了密码却变了"
pw_env
# 只让「新密码」登录不了：假 docker 里把新密码存成别的（模拟设进去的和要的不一样）
cat >"$BIN/docker-wrap" <<EOS
#!/bin/bash
"$BIN/docker.real" "\$@"; rc=\$?
case "\${@: -1}" in *--add-config-file*) [ "\$(cat "$STATE/scram-app" 2>/dev/null)" != "$NEWPW" ] || printf 'garbled' >"$STATE/scram-app" ;; esac
exit \$rc
EOS
chmod +x "$BIN/docker-wrap"; mv "$BIN/docker" "$BIN/docker.real"; mv "$BIN/docker-wrap" "$BIN/docker"
out=$(run remote/passwd.sh change 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "已经改回 Qimen 里保存的那个密码" && [ "$(cat "$STATE/scram-app")" = App_Pass_12345 ] && ok "新密码验证不过：真的改回了旧密码（旧密码又登录验证了一遍），退出码非 0 所以 Qimen 不保存新密码" || bad "验证失败后没有回滚（退出码 ${rc}，Kafka 里是 $(cat "$STATE/scram-app")）：${out}"
pw_env
out=$(with FAKE_ALTER_FAIL_NTH=2 'run remote/passwd.sh change' 2>&1); rc=$?
[ "$rc" = 1 ] && printf '%s' "$out" | grep -q "改回原来的密码也没有成功" && printf '%s' "$out" | grep -q "把两边对齐" && ok "改回去也失败：如实说现在两边可能不一致、该怎么办" || bad "回滚失败时说得不清楚（退出码 ${rc}）：${out}"
mv "$BIN/docker.real" "$BIN/docker"

pw_env; rm -f "$STATE/scram-app"; export APP_USER=orders
out=$(run remote/passwd.sh change 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "已新建业务账号 orders 并授权" && printf '%s' "$out" | grep -q "要手工删" && [ "$(cat "$STATE/scram-orders")" = "$NEWPW" ] && ok "账号不存在（改过账号名）：新建并设密码，提醒旧账号要手工删" || bad "账号不存在时没有新建（退出码 ${rc}）：${out}"
[ "$(grep -c 'kafka-acls.sh' "$CALLS")" = 2 ] && grep -q -- "--allow-principal User:orders --operation All" "$CALLS" && ok "新账号授了和安装时一样的两条权限" || bad "新账号的授权不对"
pw_env; rm -f "$STATE/scram-app"; export APP_USER=orders
expect "新建后授权失败：把刚建的账号删掉" 1 "已经把它删掉，等于没有改" with FAKE_ACL_RC=1 'run remote/passwd.sh change'
[ ! -f "$STATE/scram-orders" ] && ok "没有留下一个没权限的账号" || bad "授权失败后账号还留着"
pw_env
expect "容器没在运行：不改" 1 "没有改任何东西" with FAKE_CONTAINER=0 'run remote/passwd.sh change'
expect "新密码里有不能用的字符（引擎已经拦过，这里再拦一遍）" 1 "不能用的字符" with 'NEW_PASSWORD=bad"pw 123' 'run remote/passwd.sh change'
expect "不认识的账号" 1 "只支持 app / ui" with ACCOUNT=admin 'run remote/passwd.sh change'
[ "$(cat "$STATE/scram-app")" = App_Pass_12345 ] && ok "这几种情况都没有碰 Kafka 里的密码" || bad "被拒绝的请求却改了密码"

echo "== 修改账号密码：节点上的配置文件跟着换 =="
# 引擎在「修改密码」那一步成功之后保存新密码，后面的步骤拿到的 APP_PASSWORD 已经是新的：生成配置 → 同步
pw_env; render_env; export APP_PASSWORD=$NEWPW
mkdir -p "$TMP/base/kafka"; echo 'sasl.jaas.config=... password="App_Pass_12345";' >"$TMP/base/kafka/app.properties"
expect "重新生成配置" 0 "已生成配置" run remote/render.sh
expect "同步进部署目录" 0 "配置已同步" run remote/apply.sh
grep -qF "username=\"app\" password=\"$NEWPW\";" "$TMP/base/kafka/app.properties" && ! grep -qF App_Pass_12345 "$TMP/base/kafka/app.properties" && ok "app.properties（冒烟测试用的业务账号凭据）换成了新密码" || bad "app.properties 里还是旧密码"
grep -qF "name=app,password=$NEWPW" "$TMP/base/kafka/start.sh" && ok "start.sh 里的也一起换了" || bad "start.sh 里还是旧密码"
grep -qF 'username="admin" password="Admin_Pass_12345";' "$TMP/base/kafka/admin.properties" && ok "管理员的凭据没有动" || bad "管理员的凭据被改了"

echo "== 修改账号密码：管理界面账号 =="
pw_env; export ACCOUNT=ui
expect "第一步只做检查，不碰 Kafka 里的账号" 0 "后面的步骤重新生成配置" run remote/passwd.sh change
grep -q 'kafka-configs.sh' "$CALLS" && bad "改管理界面账号时不该动 Kafka 里的账号" || ok "没有动 Kafka 里的账号"
expect "部署里没有管理界面节点：拒绝" 1 "没有「管理界面」节点" with "QIMEN_NODES=10.0.0.11 22 controller,broker 1 -" 'run remote/passwd.sh change'
# 界面现在跑的是旧密码；保存后重新生成配置、同步，再到管理界面节点上重建
pw_env; render_env; export ACCOUNT=ui
run remote/render.sh >/dev/null 2>&1; run remote/apply.sh >/dev/null 2>&1
( cd "$TMP/base" && docker compose up -d --force-recreate kafka-ui )
[ "$(cat "$STATE/ui-pass")" = Ui_Pass_12345 ] || bad "测试准备：假的管理界面没有拿到旧密码"
export UI_PASSWORD=$NEWPW
run remote/render.sh >/dev/null 2>&1; run remote/apply.sh >/dev/null 2>&1
: >"$CALLS"
out=$(run remote/passwd.sh ui 2>&1); rc=$?
[ "$rc" = 0 ] && printf '%s' "$out" | grep -q "用新密码登录验证通过" && [ "$(cat "$STATE/ui-pass")" = "$NEWPW" ] && ok "管理界面：重建容器后用新密码登录验证通过" || bad "管理界面改密码没有成功（退出码 ${rc}）：${out}"
grep -q '^docker compose up -d --force-recreate kafka-ui$' "$CALLS" && ! grep -q 'force-recreate kafka$' "$CALLS" && ok "只重建了管理界面，Kafka 本身没有动" || bad "重建的范围不对：$(grep compose "$CALLS")"
if grep -qF "$NEWPW" "$CALLS" || printf '%s' "$out" | grep -qF "$NEWPW"; then bad "管理界面的新密码出现在了命令行或输出里"; else ok "新密码没有出现在命令行和输出里（经标准输入交给 curl）"; fi
: >"$CALLS"
expect "改的是业务账号时，这一步什么都不做" 0 "这一步不用做" with ACCOUNT=app 'run remote/passwd.sh ui'
[ ! -s "$CALLS" ] && ok "没有重建管理界面" || bad "改业务账号时不该重建管理界面"
# 配置没有换上新密码（「生成配置」「同步」没做对）时，验证要抓得到
export UI_PASSWORD=Ui_Pass_12345; run remote/render.sh >/dev/null 2>&1; run remote/apply.sh >/dev/null 2>&1; export UI_PASSWORD=$NEWPW
expect "配置里不是新密码：登录验证失败，如实报" 1 "用新密码登录不了" run remote/passwd.sh ui
expect "界面一直起不来：说明没法验证、配置里已经是新密码" 1 "还连不上" with FAKE_UI_DOWN=1 'run remote/passwd.sh ui'
expect "重建容器失败" 1 "重建管理界面的容器没有成功" with FAKE_COMPOSE_FAIL=1 'run remote/passwd.sh ui'

echo "== 修改账号密码：清单 =="
toml_cmd() { awk '/^id = "passwd"$/ && !f {seen++} seen == 2 {f=1} f && /^\[\[command\]\]$/{exit} f{print}' "$PACK/pack.toml"; }
toml_cmd | grep -qx 'steps = \["passwd", "fetch-jmx", "render", "localize", "apply", "passwd-ui"\]' && ok "步骤：改密码 → 生成配置 → 同步 → 管理界面换上（监控组件先下好，生成配置才不会因为缺 jar 失败）" || bad "passwd 命令的步骤不对"
toml_cmd | grep -qx 'after = "passwd"' && ok "改成之后当场保存，后面的步骤拿到的是新密码" || bad "saves.after 不对"
opts=$(toml_cmd | sed -n 's/^options = \[\(.*\)\]$/\1/p' | tr -d '" ' | tr ',' '\n')
miss=""; for o in $opts; do if ! toml_cmd | grep -q "^$o = \"[A-Z_]*_PASSWORD\"$"; then miss="$miss $o"; fi; done
[ -n "$opts" ] && [ -z "$miss" ] && ok "每个可选的账号都对应一个保存的密码（$(echo $opts)）" || bad "saves.to 没有覆盖：${miss}"
if printf '%s\n' "$opts" | grep -qx admin; then bad "管理员不该出现在可改的账号里"; else ok "管理员不在可改的账号里（它同时是节点之间认证用的）"; fi
awk '/^id = "passwd"$/{f=1} f && /^single = /{print; exit} f && /^\[\[/{exit}' "$PACK/pack.toml" | grep -qx 'single = true' && ok "业务账号只在一台 broker 上改（账号是整个集群共用的）" || bad "passwd 步骤应该只在一台上做"

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
