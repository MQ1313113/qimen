#!/usr/bin/env bash
# 在目标节点上以 root 执行：生成这个节点的部署文件到 <BASE_DIR>/.incoming
# （namesrv.conf、broker.conf、rmq-proxy.json、start.sh、tools.yml、dashboard 账号、docker-compose.yml）。
# 由 Qimen 部署引擎经标准输入调用；参数全部来自环境变量。
# 渲染函数是从原来的 cluster/mq-cluster/products/rocketmq.sh 里原样摘出来的（只改了指标开关的写法和注释里的工具名），
# 与原来控制机上的渲染逐字节等价，见 cluster/tests/pack-rocketmq-render.sh。
set -euo pipefail

H=$(hostname)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
need() { [ -n "${!1:-}" ] || die "缺少参数 $1"; }
for v in CLUSTER_NAME BASE_DIR DATA_DIR TZ_NAME MEM_SHARE ROCKETMQ_IMAGE DASHBOARD_IMAGE ADMIN_USER ADMIN_PASSWORD APP_USER APP_PASSWORD \
  UI_USER UI_PASSWORD NAMESRV_PORT CONTROLLER_PORT BROKER_PORT HA_PORT METRICS_PORT PROXY_METRICS_PORT GRPC_PORT PROXY_REMOTING_PORT \
  DASHBOARD_PORT FILE_RESERVED_HOURS DELETE_WHEN DISK_MAX_USED_RATIO MAX_MESSAGE_SIZE AUTO_CREATE_TOPIC MIN_INSYNC_REPLICAS \
  QIMEN_NODES QIMEN_NODE_HOST QIMEN_NODE_ROLES; do
  need "$v"
done
: "${BROKER_HEAP_MB:=}" "${NAMESRV_HEAP_MB:=}" "${PROXY_HEAP_MB:=}" "${METRICS_ENABLE:=true}"
# 内存上限（MB，说的是 broker）：空 / 0 = 不限制，生成的文件和没有这个参数时一模一样。大于 0 时：
#   broker：调优用的内存 = min(原来算出来的, 上限)；堆最多占上限的一半、堆外直接内存最多 20%（其余留给文件缓存，
#           它也算在容器的用量里）；容器 mem_limit = 上限。
#   NameServer 固定 768m（堆最多 384m）、Proxy 固定 1024m（堆最多 512m、堆外 256m）、管理界面固定 768m（堆 512m）。
: "${MEM_LIMIT_MB:=0}"
case "$MEM_LIMIT_MB" in *[!0-9]*) die "「内存上限」要填数字（MB）" ;; esac
LIMIT=$((10#$MEM_LIMIT_MB))
if [ "$LIMIT" -gt 0 ] && [ "$LIMIT" -lt 1024 ]; then die "「内存上限」至少 1024（MB）：再小 broker 起不来。不想限制就填 0"; fi
NS_LIMIT=768 PROXY_LIMIT=1024 DASH_LIMIT=768
NS_EXTRA="" PROXY_EXTRA=""
DASH_JAVA_OPTS="-Xms512m -Xmx1g"
if [ "$LIMIT" -gt 0 ]; then
  NS_EXTRA=" -XX:MaxDirectMemorySize=$((NS_LIMIT / 4))m"
  PROXY_EXTRA=" -XX:MaxDirectMemorySize=$((PROXY_LIMIT / 4))m"
  DASH_JAVA_OPTS="-Xms256m -Xmx512m"
fi
# mem_limit_line <MB>：设了内存上限才输出这一行
mem_limit_line() { if [ "$LIMIT" -gt 0 ]; then echo "    mem_limit: ${1}m"; fi; }
# TLS：用户自己提供证书，引擎把它们传到 <部署目录>/.certs/{cert,key,ca}/ 下（文件名不变）。
# 选了证书 = 打开 TLS；`certs.sh` 那一步已经检查过它们能用。
# （原脚本是在控制机上给每台节点各签一张证书；现在所有节点用同一张用户给的证书。）
: "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}" "${TLS_MODE:=permissive}"
TLS_ENABLE=0
if [ -n "$TLS_CERT" ]; then TLS_ENABLE=1; fi
case "$TLS_MODE" in permissive | enforcing) ;; *) die "TLS_MODE 只能是 permissive（明文和加密都收）或 enforcing（只收加密）" ;; esac
# tls_node <主机> <输出目录>：把用户的文件放成 node.crt / node.key / ca.crt（RocketMQ 的 Netty TLS 就认这三个）
tls_node() {
  [ "$TLS_ENABLE" = 1 ] || return 0
  local dest=$2 src="${BASE_DIR%/}/.certs"
  [ -n "$TLS_KEY" ] || die "选了证书却没有选私钥"
  { [ -s "$src/cert/$TLS_CERT" ] && [ -s "$src/key/$TLS_KEY" ]; } || die "节点上找不到传上来的证书或私钥（${src}）"
  if [ -n "$TLS_CA" ] && [ ! -s "$src/ca/$TLS_CA" ]; then die "节点上找不到传上来的 CA 证书（${src}/ca）"; fi
  mkdir -p "$dest"
  ( umask 077
    cat "$src/cert/$TLS_CERT" >"$dest/node.crt"
    cat "$src/key/$TLS_KEY" >"$dest/node.key"
    # 没给 CA 时用证书文件本身（里面带着中间证书），节点之间靠它互相验证
    if [ -n "$TLS_CA" ]; then cat "$src/ca/$TLS_CA" >"$dest/ca.crt"; else cat "$src/cert/$TLS_CERT" >"$dest/ca.crt"; fi )
  chmod 644 "$dest/ca.crt"
}
P_NAME=rocketmq
P_UID=3000                     # apache/rocketmq 镜像内 rocketmq 用户
RMQ_HOME_IN=/home/rocketmq     # 容器内用户目录（日志、存储均在其下）
RMQ_CONF_IN=$RMQ_HOME_IN/mq-conf

# ---- 节点清单（每行「内网IP SSH端口 角色 broker组名」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); NODE_COUNT=0
while read -r host _ roles a1 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
$QIMEN_NODES
EOF
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do [ "${N_HOST[$i]}" = "$QIMEN_NODE_HOST" ] && { SELF=$i; break; }; done
[ -n "$SELF" ] || die "本机 ${QIMEN_NODE_HOST} 不在节点清单里"

is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
idx_with_role() {
  local i out=""
  for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done
  echo "$out"
}
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() {
  local role=$1 port=$2 sep=${3:-,} i out=""
  for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done
  echo "$out"
}

grp() { echo "${N_A1[$1]}"; }

namesrv_addr() { hosts_with_role namesrv "$NAMESRV_PORT" ";"; }

controller_addr() { hosts_with_role namesrv "$CONTROLLER_PORT" ";"; }

broker_groups() { local i; for i in $(idx_with_role broker); do grp "$i"; done | sort -u; }

group_members() { local i; for i in $(idx_with_role broker); do [ "$(grp "$i")" = "$1" ] && printf '%s ' "$i"; done; }

group_size() { set -- $(group_members "$1"); echo $#; }

# ---------- 调优 ----------
# tune_rmq <cores> <mem_mb> <下标>：同机多角色时按角色分摊内存
tune_rmq() {
  local cores=$1 mem=$2 i=$3
  T_NS_HEAP=0 T_BROKER_HEAP=0 T_DIRECT=0 T_PROXY_HEAP=0
  has_role "$i" namesrv && T_NS_HEAP=${NAMESRV_HEAP_MB:-$(clamp $((mem * 4 / 100)) 1024 2048)}
  has_role "$i" grpc && T_PROXY_HEAP=${PROXY_HEAP_MB:-$(clamp $((mem * 10 / 100)) 1024 4096)}
  if has_role "$i" broker; then
    # broker 读写依赖 mmap + page cache，堆与直接内存合计不超过内存的 40%
    T_BROKER_HEAP=${BROKER_HEAP_MB:-$(clamp $((mem * 25 / 100)) 2048 16384)}
    T_DIRECT=$(clamp $((mem * 15 / 100)) 1024 8192)
  fi
  T_SEND_THREADS=$(clamp "$cores" 4 16)
  T_PULL_THREADS=$(clamp $((cores * 2 + 16)) 32 128)
  T_WORKER_THREADS=$(clamp "$cores" 8 32)
  T_SELECTOR_THREADS=$(clamp $((cores / 4)) 3 8)
  T_PROCESS_THREADS=$(clamp "$cores" 8 64)
}

auth_lines() {
  # 认证与授权（ACL 2.0），broker 和 proxy 共用的键
  cat <<EOF
authenticationEnabled=true
authenticationProvider=org.apache.rocketmq.auth.authentication.provider.DefaultAuthenticationProvider
authorizationEnabled=true
authorizationProvider=org.apache.rocketmq.auth.authorization.provider.DefaultAuthorizationProvider
EOF
}

render_namesrv() {
  local i=$1 out=$2 j k=0 peers="" self=""
  for j in $(idx_with_role namesrv); do
    peers="$peers${peers:+;}n$k-${N_HOST[$j]}:$CONTROLLER_PORT"
    [ "$j" = "$i" ] && self=n$k
    k=$((k + 1))
  done
  cat >"$out/rocketmq/namesrv.conf" <<EOF
# 由 Qimen 生成：NameServer + 内嵌 Controller
listenPort=$NAMESRV_PORT
serverWorkerThreads=$T_WORKER_THREADS
serverSelectorThreads=$T_SELECTOR_THREADS
defaultThreadPoolNums=$(clamp $((T_PROCESS_THREADS / 2)) 16 32)
clientRequestThreadPoolNums=$(clamp $((T_PROCESS_THREADS / 2)) 8 32)
# 秒级感知 broker 下线
scanNotActiveBrokerInterval=5000

enableControllerInNamesrv=true
controllerDLegerGroup=${CLUSTER_NAME}-controller
controllerDLegerPeers=$peers
controllerDLegerSelfId=$self
controllerStorePath=$RMQ_HOME_IN/controller
# 只从 SyncStateSet 中选主，保证切主不丢消息
enableElectUncleanMaster=false
notifyBrokerRoleChanged=true
EOF
}

render_broker() {
  local i=$1 out=$2 host=${N_HOST[$i]} g
  g=$(grp "$i")
  {
    cat <<EOF
# 由 Qimen 生成：$host broker 组 $g
brokerClusterName=$CLUSTER_NAME
brokerName=$g
# Controller 模式：brokerId 由 Controller 分配并持久化，主从角色由 Controller 选举
brokerId=-1
brokerRole=SLAVE
brokerIP1=$host
brokerIP2=$host
listenPort=$BROKER_PORT
haListenPort=$HA_PORT
namesrvAddr=$(namesrv_addr)

############################ 自动主从切换 ############################
enableControllerMode=true
controllerAddr=$(controller_addr)
# 消息复制到 SyncStateSet 中全部副本才返回成功，主宕机切换不丢消息
allAckInSyncStateSet=true
minInSyncReplicas=$MIN_INSYNC_REPLICAS
haMaxTimeSlaveNotCatchup=15000
syncFromLastFile=false

############################ 存储 ############################
storePathRootDir=$RMQ_HOME_IN/store
storePathCommitLog=$RMQ_HOME_IN/store/commitlog
# 多副本同步复制 + 异步刷盘：吞吐高且主从同时掉电之外不丢消息
flushDiskType=ASYNC_FLUSH
mappedFileSizeCommitLog=1073741824
deleteWhen=$DELETE_WHEN
fileReservedTime=$FILE_RESERVED_HOURS
diskMaxUsedSpaceRatio=$DISK_MAX_USED_RATIO
maxMessageSize=$MAX_MESSAGE_SIZE
warmMapedFileEnable=false
transientStorePoolEnable=false

############################ 性能（${CORES}核 / 堆 ${T_BROKER_HEAP}MB） ############################
sendMessageThreadPoolNums=$T_SEND_THREADS
useReentrantLockWhenPutMessage=true
pullMessageThreadPoolNums=$T_PULL_THREADS
litePullMessageThreadPoolNums=$T_PULL_THREADS
sendThreadPoolQueueCapacity=50000
pullThreadPoolQueueCapacity=100000
serverWorkerThreads=$T_WORKER_THREADS
serverSelectorThreads=$T_SELECTOR_THREADS
serverSocketBacklog=8192
# 快速失败：page cache 繁忙或发送排队超时立即返回让客户端重试其他 broker，避免雪崩
brokerFastFailureEnable=true
osPageCacheBusyTimeOutMills=1000
waitTimeMillsInSendQueue=1000
slaveReadEnable=true
accessMessageInMemoryMaxRatio=40
autoCreateTopicEnable=$AUTO_CREATE_TOPIC
autoCreateSubscriptionGroup=true
traceTopicEnable=true

############################ 认证与授权（ACL 2.0） ############################
$(auth_lines)
authenticationMetadataProvider=org.apache.rocketmq.auth.authentication.provider.LocalAuthenticationMetadataProvider
authorizationMetadataProvider=org.apache.rocketmq.auth.authorization.provider.LocalAuthorizationMetadataProvider
initAuthenticationUser={"username":"$ADMIN_USER","password":"$ADMIN_PASSWORD"}
innerClientAuthenticationCredentials={"accessKey":"$ADMIN_USER","secretKey":"$ADMIN_PASSWORD"}
EOF
    if is_yes "$METRICS_ENABLE"; then
      cat <<EOF

############################ 指标 ############################
metricsExporterType=PROM
metricsPromExporterPort=$METRICS_PORT
metricsPromExporterHost=0.0.0.0
EOF
    fi
  } >"$out/rocketmq/broker.conf"
}

# Proxy 的 gRPC 端口一定要有一张证书才起得来（它同一个端口上明文和 TLS 都收）：
#   没开 TLS：用 Proxy 自己在内存里现签的那张（tlsTestModeEnable=true，也是 RocketMQ 自己的默认值）；
#   开了 TLS：指到我们放进去的证书和私钥。
# 原来固定写 false 又没给证书，Proxy 去找自带路径下的 conf/tls/rocketmq.key，找不到就退出、反复重启
# （2026-12-09 真机上：grpc tls set failed: …/conf/tls/rocketmq.key）
proxy_grpc_tls() {
  if [ "$TLS_ENABLE" = 1 ]; then
    printf '  "tlsTestModeEnable": false,\n  "tlsKeyPath": "%s/tls/node.key",\n  "tlsCertPath": "%s/tls/node.crt",' "$RMQ_CONF_IN" "$RMQ_CONF_IN"
  else
    printf '  "tlsTestModeEnable": true,'
  fi
}

render_proxy() {
  local out=$1   # $2 = 主机，用作 proxyName
  {
    cat <<EOF
{
  "rocketMQClusterName": "$CLUSTER_NAME",
  "namesrvAddr": "$(namesrv_addr)",
  "proxyMode": "cluster",
  "grpcServerPort": $GRPC_PORT,
  "remotingListenPort": $PROXY_REMOTING_PORT,
$(proxy_grpc_tls)
  "grpcBossLoopNum": 1,
  "grpcWorkerLoopNum": $(clamp "$CORES" 4 32),
  "grpcThreadPoolNums": $(clamp $((CORES * 4)) 16 128),
  "grpcThreadPoolQueueCapacity": 100000,
  "remotingSendMessageThreadPoolNums": $(clamp $((CORES * 2)) 8 64),
  "remotingPullMessageThreadPoolNums": $(clamp $((CORES * 2)) 8 64),
  "authenticationEnabled": true,
  "authenticationProvider": "org.apache.rocketmq.auth.authentication.provider.DefaultAuthenticationProvider",
  "authenticationMetadataProvider": "org.apache.rocketmq.proxy.auth.ProxyAuthenticationMetadataProvider",
  "authorizationEnabled": true,
  "authorizationProvider": "org.apache.rocketmq.auth.authorization.provider.DefaultAuthorizationProvider",
  "authorizationMetadataProvider": "org.apache.rocketmq.proxy.auth.ProxyAuthorizationMetadataProvider",
  "enableAclRpcHookForClusterMode": true,
  "innerClientAuthenticationCredentials": "{\"accessKey\":\"$ADMIN_USER\",\"secretKey\":\"$ADMIN_PASSWORD\"}",
EOF
    if is_yes "$METRICS_ENABLE"; then
      printf '  "metricsExporterType": "PROM",\n  "metricsPromExporterPort": %s,\n' "$PROXY_METRICS_PORT"
    fi
    printf '  "proxyName": "%s"\n' "$2"
    echo '}'
  } >"$out/rocketmq/rmq-proxy.json"
}

# 启动脚本：版本目录 ROCKETMQ_HOME 由镜像决定，运行时把 tools.yml 放进去供 mqadmin 认证
# TLS 的配置（和原脚本一字不差）：permissive 同时接受明文和 TLS，enforcing 只接受 TLS
render_tls_props() {
  local out=$1
  [ "$TLS_ENABLE" = 1 ] || return 0
  tls_node "$2" "$out/rocketmq/tls"
  cat >"$out/rocketmq/tls.properties" <<EOF
# RocketMQ Netty TLS（${TLS_MODE}：permissive 同时接受明文与 TLS，enforcing 只接受 TLS）
tls.test.mode.enable=false
tls.server.mode=$TLS_MODE
tls.server.need.client.auth=none
tls.server.keyPath=$RMQ_CONF_IN/tls/node.key
tls.server.certPath=$RMQ_CONF_IN/tls/node.crt
tls.server.trustCertPath=$RMQ_CONF_IN/tls/ca.crt
tls.client.trustCertPath=$RMQ_CONF_IN/tls/ca.crt
tls.client.authServer=true
EOF
}

render_start() {
  local out=$1
  cat >"$out/rocketmq/start.sh" <<EOF
#!/bin/bash
# 用法：start.sh namesrv|broker|proxy
set -e
cd "\$ROCKETMQ_HOME/bin"
cp -f $RMQ_CONF_IN/tools.yml "\$ROCKETMQ_HOME/conf/tools.yml"
case \$1 in
  namesrv) export HEAP_OPTS="-Xms${T_NS_HEAP}m -Xmx${T_NS_HEAP}m$NS_EXTRA"
           exec ./mqnamesrv -c $RMQ_CONF_IN/namesrv.conf ;;
  broker)  export HEAP_OPTS="-Xms${T_BROKER_HEAP}m -Xmx${T_BROKER_HEAP}m -XX:MaxDirectMemorySize=${T_DIRECT}m"
           exec ./mqbroker -c $RMQ_CONF_IN/broker.conf ;;
  proxy)   export HEAP_OPTS="-Xms${T_PROXY_HEAP}m -Xmx${T_PROXY_HEAP}m$PROXY_EXTRA"
           exec ./mqproxy -pc $RMQ_CONF_IN/rmq-proxy.json ;;
esac
EOF
  printf 'accessKey: %s\nsecretKey: %s\n' "$ADMIN_USER" "$ADMIN_PASSWORD" >"$out/rocketmq/tools.yml"
}

rmq_service() {
  # rmq_service <服务名> <角色参数> <日志目录名> <健康检查端口> <停止宽限>
  local name=$1 arg=$2 logs=$3 port=$4 grace=$5 tlsopt=""
  [ "$TLS_ENABLE" = 1 ] && tlsopt="-Dtls.config.file=$RMQ_CONF_IN/tls.properties -Dtls.enable=true"
  cat <<EOF
  $name:
    <<: *common
    image: \${ROCKETMQ_IMAGE}
    container_name: rmq-$name
EOF
  case $name in
    namesrv) mem_limit_line "$NS_LIMIT" ;;
    broker) mem_limit_line "$LIMIT" ;;
    proxy) mem_limit_line "$PROXY_LIMIT" ;;
  esac
  cat <<EOF
    entrypoint: ["bash", "$RMQ_CONF_IN/start.sh", "$arg"]
    environment:
      TZ: "$TZ_NAME"
      JAVA_OPT: "-Duser.home=$RMQ_HOME_IN -Drocketmq.client.logRoot=$RMQ_HOME_IN/logs $tlsopt"
    volumes:
      - ./rocketmq:$RMQ_CONF_IN:ro
      - \${DATA_DIR}/$logs:$RMQ_HOME_IN/logs
EOF
  case $name in
    namesrv) echo "      - \${DATA_DIR}/controller:$RMQ_HOME_IN/controller" ;;
    broker) echo "      - \${DATA_DIR}/store:$RMQ_HOME_IN/store" ;;
  esac
  cat <<EOF
    stop_grace_period: $grace
    healthcheck:
      test: ["CMD-SHELL", "bash -c 'exec 3<>/dev/tcp/127.0.0.1/$port'"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 90s

EOF
}

render_compose_rmq() {
  local i=$1 out=$2 j k=0
  cat >"$out/.env" <<EOF
ROCKETMQ_IMAGE=$ROCKETMQ_IMAGE
DASHBOARD_IMAGE=$DASHBOARD_IMAGE
DATA_DIR=$DATA_DIR
EOF
  {
    compose_header "$P_NAME-$CLUSTER_NAME"
    has_role "$i" namesrv && rmq_service namesrv namesrv logs-namesrv "$NAMESRV_PORT" 60s
    has_role "$i" broker && rmq_service broker broker logs-broker "$BROKER_PORT" 3m
    has_role "$i" grpc && rmq_service proxy proxy logs-proxy "$GRPC_PORT" 60s
    if has_role "$i" dashboard; then
      cat <<EOF
  dashboard:
    <<: *common
    image: \${DASHBOARD_IMAGE}
    container_name: rmq-dashboard
EOF
      mem_limit_line "$DASH_LIMIT"
      cat <<EOF
    environment:
      TZ: "$TZ_NAME"
      JAVA_OPTS: "$DASH_JAVA_OPTS"
      SERVER_PORT: "$DASHBOARD_PORT"
      ROCKETMQ_CONFIG_LOGINREQUIRED: "true"
      ROCKETMQ_CONFIG_DATAPATH: /rocketmq-console/data
      ROCKETMQ_CONFIG_ACCESSKEY: "$ADMIN_USER"
      ROCKETMQ_CONFIG_SECRETKEY: "$ADMIN_PASSWORD"
      ROCKETMQ_CONFIG_ISVIPCHANNEL: "false"
EOF
      for j in $(idx_with_role namesrv); do
        echo "      ROCKETMQ_CONFIG_NAMESRVADDRS_$k: \"${N_HOST[$j]}:$NAMESRV_PORT\""
        k=$((k + 1))
      done
      cat <<EOF
    volumes:
      - ./dashboard/users.properties:/rocketmq-console/data/users.properties:ro
      - \${DATA_DIR}/dashboard:/rocketmq-console/data/dashboard

EOF
    fi
  } >"$out/docker-compose.yml"
}

compose_header() {
  cat <<EOF
# 由 Qimen 生成，镜像版本见同目录 .env；修改请改部署参数后执行「更新配置」→「滚动重启」
name: $1

x-common: &common
  network_mode: host
  restart: always
  ulimits:
    nofile: { soft: 655350, hard: 655350 }
    nproc: { soft: 655350, hard: 655350 }
    memlock: { soft: -1, hard: -1 }
  logging:
    driver: json-file
    options: { max-size: "100m", max-file: "5" }

services:
EOF
}

# ---------- 入口 ----------
# QIMEN_ALLOW_NONROOT 只给离线比对测试用，部署时不会设置
if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then
  die "需要 root 权限"
fi
if [ -n "${QIMEN_ASSUME_CPU:-}" ] && [ -n "${QIMEN_ASSUME_MEM_MB:-}" ]; then
  cores=$QIMEN_ASSUME_CPU mem=$QIMEN_ASSUME_MEM_MB
else
  cores=$(nproc)
  mem=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
fi

# 单机集群：几个 broker 挤在一台服务器上，内存和 CPU 按 broker 的个数平分（不然每个都按整台机器算堆）
if [ "${QIMEN_LAYOUT:-}" = local ] && [ "$(count_role broker)" -gt 1 ]; then
  cores=$((cores / $(count_role broker))); mem=$((mem / $(count_role broker)))
  if [ "$cores" -lt 1 ]; then cores=1; fi
fi

OUT="$BASE_DIR/.incoming"
rm -rf "$OUT"
mkdir -p "$OUT"
i=$SELF out=$OUT
CORES=$cores
# MEM_SHARE：与其他服务混部时，本产品可使用的内存百分比
avail=$((mem * MEM_SHARE / 100))
if [ "$LIMIT" -gt 0 ] && [ "$avail" -gt "$LIMIT" ]; then avail=$LIMIT; fi
tune_rmq "$cores" "$avail" "$i"
if [ "$LIMIT" -gt 0 ]; then
  # 各个下限（broker 堆 2G、堆外 1G、NameServer / Proxy 堆 1G）和手工填的堆都按各自容器的上限再压一遍
  if [ "$T_BROKER_HEAP" -gt $((LIMIT / 2)) ]; then T_BROKER_HEAP=$((LIMIT / 2)); fi
  if [ "$T_DIRECT" -gt $((LIMIT / 5)) ]; then T_DIRECT=$((LIMIT / 5)); fi
  if [ "$T_NS_HEAP" -gt $((NS_LIMIT / 2)) ]; then T_NS_HEAP=$((NS_LIMIT / 2)); fi
  if [ "$T_PROXY_HEAP" -gt $((PROXY_LIMIT / 2)) ]; then T_PROXY_HEAP=$((PROXY_LIMIT / 2)); fi
fi
if has_role "$i" namesrv || has_role "$i" broker || has_role "$i" grpc; then
  mkdir -p "$out/rocketmq"
  if has_role "$i" namesrv; then render_namesrv "$i" "$out"; fi
  if has_role "$i" broker; then render_broker "$i" "$out"; fi
  if has_role "$i" grpc; then render_proxy "$out" "${N_HOST[$i]}"; fi
  render_tls_props "$out" "${N_HOST[$i]}"
  render_start "$out"
fi
if has_role "$i" dashboard; then
  mkdir -p "$out/dashboard"
  # 格式：用户名=密码,1（1 为管理员）
  printf '%s=%s,1\n' "$UI_USER" "$UI_PASSWORD" >"$out/dashboard/users.properties"
fi
render_compose_rmq "$i" "$out"
echo "$cores $mem" >"$OUT/.hardware"
log "已生成配置（${cores} 核 / $((mem / 1024)) GB，可用 ${MEM_SHARE}%；堆：namesrv ${T_NS_HEAP}MB、broker ${T_BROKER_HEAP}MB、proxy ${T_PROXY_HEAP}MB$(if [ "$LIMIT" -gt 0 ]; then echo "；内存上限：broker ${LIMIT}MB、NameServer ${NS_LIMIT}MB、Proxy ${PROXY_LIMIT}MB、管理界面 ${DASH_LIMIT}MB，容器超过会被系统杀掉重启"; fi)），暂存在 $OUT"
