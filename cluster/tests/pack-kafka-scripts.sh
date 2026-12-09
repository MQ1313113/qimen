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
  *) exit 0 ;;
esac
cmd="${@: -1}"   # docker exec kafka bash -c "<命令>"
case "$cmd" in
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

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
