#!/usr/bin/env bash
# 在目标节点上以 root 执行：生成这个节点的部署文件到 <BASE_DIR>/.incoming
# （server.properties、start.sh、admin / app.properties、JMX 规则、docker-compose.yml）。
# 由 Qimen 部署引擎经标准输入调用；参数全部来自环境变量。
# 与原来控制机上的渲染（cluster/mq-cluster/products/kafka.sh 的 p_render）逐字节等价，见 cluster/tests/pack-kafka-render.sh。
set -euo pipefail

H=$(hostname)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
need() { [ -n "${!1:-}" ] || die "缺少参数 $1"; }
for v in CLUSTER_NAME CLUSTER_ID BASE_DIR DATA_DIR TZ_NAME MEM_SHARE KAFKA_IMAGE KAFKA_UI_IMAGE KAFKA_EXPORTER_IMAGE \
  ADMIN_USER ADMIN_PASSWORD APP_USER APP_PASSWORD UI_USER UI_PASSWORD BROKER_PORT CONTROLLER_PORT JMX_EXPORTER_PORT UI_PORT \
  KAFKA_EXPORTER_PORT REPLICATION_FACTOR MIN_INSYNC_REPLICAS LOG_RETENTION_HOURS LOG_RETENTION_BYTES MESSAGE_MAX_BYTES \
  AUTO_CREATE_TOPICS JMX_AGENT_VERSION QIMEN_NODES QIMEN_NODE_HOST QIMEN_NODE_ROLES; do
  need "$v"
done
: "${DEFAULT_PARTITIONS:=}" "${BROKER_HEAP_MB:=}" "${CONTROLLER_HEAP_MB:=}" "${METRICS_ENABLE:=true}"
# 内存上限（MB）：空 / 0 = 不限制，生成的文件和没有这个参数时一模一样。大于 0 时：
#   调优用的内存 = min(原来算出来的, 上限)；Kafka 的堆最多占上限的一半（其余留给堆外内存和文件缓存，
#   文件缓存也算在容器的用量里，不留的话读写会变慢）；堆外直接内存最多占上限的 20%；容器写 mem_limit。
#   管理界面固定 768m（堆 512m）、消费延迟指标固定 256m。
: "${MEM_LIMIT_MB:=0}"
case "$MEM_LIMIT_MB" in *[!0-9]*) die "「内存上限」要填数字（MB）" ;; esac
LIMIT=$((10#$MEM_LIMIT_MB))
if [ "$LIMIT" -gt 0 ] && [ "$LIMIT" -lt 512 ]; then die "「内存上限」至少 512（MB）：再小 Kafka 起不来。不想限制就填 0"; fi
T_DIRECT_OPT=""
UI_JAVA_OPTS="-Xms512m -Xmx1g"
if [ "$LIMIT" -gt 0 ]; then
  T_DIRECT_OPT=" -XX:MaxDirectMemorySize=$((LIMIT * 20 / 100))m"
  UI_JAVA_OPTS="-Xms256m -Xmx512m"
fi
# mem_limit_line <MB>：设了内存上限才输出这一行
mem_limit_line() { if [ "$LIMIT" -gt 0 ]; then echo "    mem_limit: ${1}m"; fi; }
# TLS（SASL_SSL）：用户自己提供证书，引擎把它们传到 <部署目录>/.certs/{cert,key,ca}/ 下（文件名不变）。
# 选了证书 = 打开 TLS；`certs.sh` 那一步已经检查过它们能用。
# （原脚本是在控制机上给每台节点各签一张证书；现在所有节点用同一张用户给的证书。）
: "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}" "${TLS_VERIFY_HOSTNAME:=true}"
TLS_ENABLE=0
if [ -n "$TLS_CERT" ]; then TLS_ENABLE=1; fi
# 客户端 / 节点之间校不校验证书里的主机名。一张证书给所有节点用时，证书里通常只有域名、没有各节点的地址，
# 而 Kafka 的节点之间是按节点地址互连的——这时要关掉（加密和 CA 校验照旧，只是不比对名字）
ENDPOINT_ID=https
case "$TLS_VERIFY_HOSTNAME" in false | no | 0) ENDPOINT_ID="" ;; esac
# tls_node <主机> <输出目录>：把用户的文件放成 node.crt / node.key / ca.crt，再拼出 Kafka 的 PEM keystore（node.pem）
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
    if [ -n "$TLS_CA" ]; then cat "$src/ca/$TLS_CA" >"$dest/ca.crt"; else cat "$src/cert/$TLS_CERT" >"$dest/ca.crt"; fi
    # PEM 格式的 keystore = 私钥 + 证书链；证书文件里本身就带中间证书
    cat "$dest/node.key" "$dest/node.crt" >"$dest/node.pem"
    if [ -n "$TLS_CA" ]; then cat "$dest/ca.crt" >>"$dest/node.pem"; fi )
  chmod 644 "$dest/ca.crt"
}
P_NAME=kafka

# ---- 节点清单（每行「内网IP SSH端口 角色 node_id 机架」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); N_A2=(); NODE_COUNT=0
while read -r host _ roles a1 a2 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}; N_A2[NODE_COUNT]=${a2:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
# 本节点在清单里的下标和 node_id
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ] && { SELF=$i; break; }; done
my_nid() { [ -n "$SELF" ] && echo "${N_A1[$SELF]}"; }
[ -n "$SELF" ] || die "本机 ${QIMEN_NODE_HOST} 不在节点清单里"

kafka_proto() { [ "$TLS_ENABLE" = 1 ] && echo SASL_SSL || echo SASL_PLAINTEXT; }
nid() { echo "${N_A1[$1]}"; }
rack() { [ "${N_A2[$1]}" = - ] && echo "" || echo "${N_A2[$1]}"; }
broker_count() { count_role broker; }
eff_rf() { min "$REPLICATION_FACTOR" "$(broker_count)"; }
eff_isr() { local rf; rf=$(eff_rf); [ "$rf" -le 1 ] && echo 1 || min "$MIN_INSYNC_REPLICAS" $((rf - 1)); }

# ---------- 调优 ----------
# tune_kafka <cores> <mem_mb> <is_broker> <is_controller>
tune_kafka() {
  local cores=$1 mem=$2 b=$3 c=$4
  T_HEAP=0
  # broker 堆不宜过大：Kafka 依赖 page cache，内存大部分留给操作系统
  if [ "$b" = 1 ]; then
    T_HEAP=${BROKER_HEAP_MB:-$(clamp $((mem * 25 / 100)) 1024 8192)}
  fi
  if [ "$c" = 1 ]; then
    T_HEAP=$((T_HEAP + ${CONTROLLER_HEAP_MB:-$(clamp $((mem * 10 / 100)) 1024 2048)}))
  fi
  T_NET_THREADS=$(clamp $((cores / 2)) 3 32)
  T_IO_THREADS=$(clamp "$cores" 8 64)
  T_FETCHERS=$(clamp $((cores / 4)) 2 8)
  T_RECOVERY=$(clamp $((cores / 2)) 2 16)
  T_BG_THREADS=$(clamp "$cores" 10 32)
  T_QUEUED=$(clamp $((cores * 200)) 1000 5000)
  T_PARTITIONS=${DEFAULT_PARTITIONS:-$(max $(($(broker_count) * 2)) 6)}
}

jaas_scram() { printf 'org.apache.kafka.common.security.scram.ScramLoginModule required username="%s" password="%s";' "$1" "$2"; }

client_props() {
  # client_props <用户> <密码>
  cat <<EOF
security.protocol=$(kafka_proto)
sasl.mechanism=SCRAM-SHA-512
sasl.jaas.config=$(jaas_scram "$1" "$2")
EOF
  if [ "$TLS_ENABLE" = 1 ]; then
    echo "ssl.truststore.type=PEM"
    echo "ssl.truststore.location=/etc/kafka/mq/tls/ca.crt"
    if [ -z "$ENDPOINT_ID" ]; then echo "ssl.endpoint.identification.algorithm="; fi
  fi
}

render_server_properties() {
  local i=$1 out=$2 b=$3 c=$4 host=${N_HOST[$1]} proto roles="" listeners="" r
  proto=$(kafka_proto)
  [ "$b" = 1 ] && { roles=broker; listeners="BROKER://0.0.0.0:$BROKER_PORT"; }
  [ "$c" = 1 ] && { roles="$roles${roles:+,}controller"; listeners="$listeners${listeners:+,}CONTROLLER://0.0.0.0:$CONTROLLER_PORT"; }
  # 单机集群：broker 的地址是内部的，外面的客户端连不到。另开一个监听（EXTERNAL），对外通告「服务器地址:这个 broker 的对外端口」
  local ext=""
  if [ "$b" = 1 ] && [ "${QIMEN_LAYOUT:-}" = local ] && [ -n "${EXTERNAL_PORT:-}" ]; then
    ext=$EXTERNAL_PORT
    [ -n "${QIMEN_SERVER_HOST:-}" ] || die "不知道这台服务器的地址（QIMEN_SERVER_HOST），没法给外面的客户端通告地址"
    listeners="$listeners,EXTERNAL://0.0.0.0:$ext"
  fi
  local voters="" j
  for j in $(idx_with_role controller); do voters="$voters${voters:+,}$(nid "$j")@${N_HOST[$j]}:$CONTROLLER_PORT"; done
  r=$(rack "$i")
  {
    cat <<EOF
# 由 Qimen 生成：${host}（${N_ROLES[$i]}）
############################ KRaft ############################
process.roles=$roles
node.id=$(nid "$i")
controller.quorum.voters=$voters
controller.listener.names=CONTROLLER
listeners=$listeners
EOF
    if [ "$b" = 1 ]; then
      echo "advertised.listeners=BROKER://$host:$BROKER_PORT${ext:+,EXTERNAL://$QIMEN_SERVER_HOST:$ext}"
      echo "inter.broker.listener.name=BROKER"
      echo "sasl.mechanism.inter.broker.protocol=SCRAM-SHA-512"
      [ -n "$r" ] && echo "broker.rack=$r"
    fi
    cat <<EOF
listener.security.protocol.map=BROKER:$proto,CONTROLLER:$proto${ext:+,EXTERNAL:$proto}
log.dirs=/var/lib/kafka/data

############################ 认证与授权 ############################
# 客户端与 broker 间：SCRAM-SHA-512；controller 链路：PLAIN（仅集群内部使用 admin 账号）
sasl.mechanism.controller.protocol=PLAIN
listener.name.broker.sasl.enabled.mechanisms=SCRAM-SHA-512
listener.name.broker.scram-sha-512.sasl.jaas.config=$(jaas_scram "$ADMIN_USER" "$ADMIN_PASSWORD")
EOF
    if [ -n "$ext" ]; then
      echo "listener.name.external.sasl.enabled.mechanisms=SCRAM-SHA-512"
      echo "listener.name.external.scram-sha-512.sasl.jaas.config=$(jaas_scram "$ADMIN_USER" "$ADMIN_PASSWORD")"
    fi
    cat <<EOF
listener.name.controller.sasl.enabled.mechanisms=PLAIN
listener.name.controller.plain.sasl.jaas.config=org.apache.kafka.common.security.plain.PlainLoginModule required username="$ADMIN_USER" password="$ADMIN_PASSWORD" user_$ADMIN_USER="$ADMIN_PASSWORD";
authorizer.class.name=org.apache.kafka.metadata.authorizer.StandardAuthorizer
super.users=User:$ADMIN_USER
allow.everyone.if.no.acl.found=false
EOF
    if [ "$TLS_ENABLE" = 1 ]; then
      cat <<EOF
ssl.keystore.type=PEM
ssl.keystore.location=/etc/kafka/mq/tls/node.pem
ssl.truststore.type=PEM
ssl.truststore.location=/etc/kafka/mq/tls/ca.crt
ssl.endpoint.identification.algorithm=$ENDPOINT_ID
ssl.enabled.protocols=TLSv1.3,TLSv1.2
EOF
    fi
    cat <<EOF

############################ 高可用 ############################
default.replication.factor=$(eff_rf)
min.insync.replicas=$(eff_isr)
offsets.topic.replication.factor=$(eff_rf)
transaction.state.log.replication.factor=$(eff_rf)
transaction.state.log.min.isr=$(eff_isr)
share.coordinator.state.topic.replication.factor=$(eff_rf)
share.coordinator.state.topic.min.isr=$(eff_isr)
unclean.leader.election.enable=false
auto.create.topics.enable=$AUTO_CREATE_TOPICS
auto.leader.rebalance.enable=true
leader.imbalance.check.interval.seconds=300
controlled.shutdown.enable=true
replica.lag.time.max.ms=30000
num.partitions=$T_PARTITIONS
offsets.topic.num.partitions=50
group.initial.rebalance.delay.ms=3000

############################ 性能（${CORES}核 / 堆 ${T_HEAP}MB） ############################
num.network.threads=$T_NET_THREADS
num.io.threads=$T_IO_THREADS
num.replica.fetchers=$T_FETCHERS
num.recovery.threads.per.data.dir=$T_RECOVERY
background.threads=$T_BG_THREADS
queued.max.requests=$T_QUEUED
socket.send.buffer.bytes=1048576
socket.receive.buffer.bytes=1048576
socket.request.max.bytes=104857600
socket.listen.backlog.size=8192
replica.socket.receive.buffer.bytes=1048576
replica.fetch.max.bytes=$(max "$MESSAGE_MAX_BYTES" 10485760)
message.max.bytes=$MESSAGE_MAX_BYTES
max.connections.per.ip=10000
compression.type=producer
# 刷盘交给操作系统 page cache + 多副本保证可靠性（官方推荐，不设置 log.flush.*）

############################ 存储与保留 ############################
log.retention.hours=$LOG_RETENTION_HOURS
log.retention.bytes=$LOG_RETENTION_BYTES
log.segment.bytes=1073741824
log.retention.check.interval.ms=300000
log.cleaner.threads=$(clamp $((CORES / 8)) 1 4)
log.cleaner.dedupe.buffer.size=268435456
delete.topic.enable=true
EOF
  } >"$out/kafka/server.properties"
}

render_start_script() {
  local out=$1 c=$2 scram=""
  # 首次启动时格式化存储；SCRAM 账号作为 KRaft 引导元数据写入 controller（仅集群首次 format 生效）
  [ "$c" = 1 ] && scram="--add-scram 'SCRAM-SHA-512=[name=$ADMIN_USER,password=$ADMIN_PASSWORD]' --add-scram 'SCRAM-SHA-512=[name=$APP_USER,password=$APP_PASSWORD]'"
  cat >"$out/kafka/start.sh" <<EOF
#!/bin/bash
set -e
if [ ! -f /var/lib/kafka/data/meta.properties ]; then
  echo "格式化 KRaft 存储（cluster.id=${CLUSTER_ID}）"
  eval /opt/kafka/bin/kafka-storage.sh format --ignore-formatted -t $CLUSTER_ID -c /etc/kafka/mq/server.properties $scram
fi
exec /opt/kafka/bin/kafka-server-start.sh /etc/kafka/mq/server.properties
EOF
  client_props "$ADMIN_USER" "$ADMIN_PASSWORD" >"$out/kafka/admin.properties"
  client_props "$APP_USER" "$APP_PASSWORD" >"$out/kafka/app.properties"
}

render_jmx() {
  local out=$1
  [ -n "$JMX_JAR" ] || return 0
  cp "$JMX_JAR" "$out/kafka/jmx_prometheus_javaagent.jar"
  cat >"$out/kafka/jmx-exporter.yml" <<'EOF'
# Kafka JMX → Prometheus 规则（broker 与 controller 通用）
lowercaseOutputName: true
lowercaseOutputLabelNames: true
rules:
  - pattern: kafka.(\w+)<type=(.+), name=(.+)PerSec\w*, (.+)=(.+), (.+)=(.+)><>Count
    name: kafka_$1_$2_$3_total
    type: COUNTER
    labels: { "$4": "$5", "$6": "$7" }
  - pattern: kafka.(\w+)<type=(.+), name=(.+)PerSec\w*, (.+)=(.+)><>Count
    name: kafka_$1_$2_$3_total
    type: COUNTER
    labels: { "$4": "$5" }
  - pattern: kafka.(\w+)<type=(.+), name=(.+)PerSec\w*><>Count
    name: kafka_$1_$2_$3_total
    type: COUNTER
  - pattern: kafka.(\w+)<type=(.+), name=(.+), (.+)=(.+), (.+)=(.+)><>Value
    name: kafka_$1_$2_$3
    type: GAUGE
    labels: { "$4": "$5", "$6": "$7" }
  - pattern: kafka.(\w+)<type=(.+), name=(.+), (.+)=(.+)><>Value
    name: kafka_$1_$2_$3
    type: GAUGE
    labels: { "$4": "$5" }
  - pattern: kafka.(\w+)<type=(.+), name=(.+)><>Value
    name: kafka_$1_$2_$3
    type: GAUGE
  - pattern: kafka.(\w+)<type=(.+), name=(.+), (.+)=(.+)><>(Count|Mean|50thPercentile|99thPercentile|Max)
    name: kafka_$1_$2_$3_$6
    type: GAUGE
    labels: { "$4": "$5" }
  - pattern: kafka.(\w+)<type=(.+), name=(.+)><>(Count|Mean|50thPercentile|99thPercentile|Max)
    name: kafka_$1_$2_$3_$4
    type: GAUGE
EOF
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

render_compose_kafka() {
  local i=$1 out=$2 b=$3 c=$4 bootstrap jaas
  cat >"$out/.env" <<EOF
KAFKA_IMAGE=$KAFKA_IMAGE
KAFKA_UI_IMAGE=$KAFKA_UI_IMAGE
KAFKA_EXPORTER_IMAGE=$KAFKA_EXPORTER_IMAGE
DATA_DIR=$DATA_DIR
EOF
  bootstrap=$(hosts_with_role broker "$BROKER_PORT")
  {
    compose_header "$P_NAME-$CLUSTER_NAME"
    if [ "$b" = 1 ] || [ "$c" = 1 ]; then
      local agent=""
      [ -n "$JMX_JAR" ] && agent="-javaagent:/etc/kafka/mq/jmx_prometheus_javaagent.jar=$JMX_EXPORTER_PORT:/etc/kafka/mq/jmx-exporter.yml"
      cat <<EOF
  kafka:
    <<: *common
    image: \${KAFKA_IMAGE}
    container_name: kafka
EOF
      mem_limit_line "$LIMIT"
      cat <<EOF
    command: ["bash", "/etc/kafka/mq/start.sh"]
    environment:
      TZ: "$TZ_NAME"
      KAFKA_HEAP_OPTS: "-Xms${T_HEAP}m -Xmx${T_HEAP}m"
      KAFKA_JVM_PERFORMANCE_OPTS: "-server -XX:+UseG1GC -XX:MaxGCPauseMillis=20 -XX:InitiatingHeapOccupancyPercent=35 -XX:G1HeapRegionSize=16M -XX:MetaspaceSize=96m -XX:MinMetaspaceFreeRatio=50 -XX:MaxMetaspaceFreeRatio=80 -XX:+ExplicitGCInvokesConcurrent -XX:+AlwaysPreTouch -XX:+ParallelRefProcEnabled -Djava.awt.headless=true$T_DIRECT_OPT"
      KAFKA_OPTS: "$agent"
      LOG_DIR: /var/log/kafka
    volumes:
      - ./kafka:/etc/kafka/mq:ro
      - \${DATA_DIR}/data:/var/lib/kafka/data
      - \${DATA_DIR}/logs:/var/log/kafka
    # 受控关闭需要迁移分区 leader，给足时间
    stop_grace_period: 5m
    healthcheck:
      test: ["CMD-SHELL", "bash -c 'exec 3<>/dev/tcp/127.0.0.1/$( [ "$b" = 1 ] && echo "$BROKER_PORT" || echo "$CONTROLLER_PORT")'"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 120s

EOF
    fi
    if has_role "$i" ui; then
      jaas=$(jaas_scram "$ADMIN_USER" "$ADMIN_PASSWORD")
      cat <<EOF
  kafka-ui:
    <<: *common
    image: \${KAFKA_UI_IMAGE}
    container_name: kafka-ui
EOF
      mem_limit_line 768
      cat <<EOF
    environment:
      TZ: "$TZ_NAME"
      SERVER_PORT: "$UI_PORT"
      DYNAMIC_CONFIG_ENABLED: "false"
      AUTH_TYPE: LOGIN_FORM
      SPRING_SECURITY_USER_NAME: "$UI_USER"
      SPRING_SECURITY_USER_PASSWORD: "$UI_PASSWORD"
      KAFKA_CLUSTERS_0_NAME: "$CLUSTER_NAME"
      KAFKA_CLUSTERS_0_BOOTSTRAPSERVERS: "$bootstrap"
      KAFKA_CLUSTERS_0_PROPERTIES_SECURITY_PROTOCOL: "$(kafka_proto)"
      KAFKA_CLUSTERS_0_PROPERTIES_SASL_MECHANISM: SCRAM-SHA-512
      KAFKA_CLUSTERS_0_PROPERTIES_SASL_JAAS_CONFIG: '$jaas'
      JAVA_OPTS: "$UI_JAVA_OPTS"
EOF
      if [ "$TLS_ENABLE" = 1 ]; then
        cat <<'EOF'
      KAFKA_CLUSTERS_0_PROPERTIES_SSL_TRUSTSTORE_TYPE: PEM
      KAFKA_CLUSTERS_0_PROPERTIES_SSL_TRUSTSTORE_LOCATION: /mq-public/ca.crt
    volumes:
      - ./public:/mq-public:ro
EOF
        if [ -z "$ENDPOINT_ID" ]; then echo '      KAFKA_CLUSTERS_0_PROPERTIES_SSL_ENDPOINT_IDENTIFICATION_ALGORITHM: ""'; fi
      fi
      echo
      cat <<EOF
  kafka-exporter:
    <<: *common
    image: \${KAFKA_EXPORTER_IMAGE}
    container_name: kafka-exporter
EOF
      mem_limit_line 256
      cat <<EOF
    command:
EOF
      local j
      for j in $(idx_with_role broker); do echo "      - --kafka.server=${N_HOST[$j]}:$BROKER_PORT"; done
      cat <<EOF
      - --sasl.enabled
      - --sasl.mechanism=scram-sha512
      - --sasl.username=$ADMIN_USER
      - --sasl.password=$ADMIN_PASSWORD
      - --web.listen-address=:$KAFKA_EXPORTER_PORT
EOF
      if [ "$TLS_ENABLE" = 1 ]; then
        echo "      - --tls.enabled"
        echo "      - --tls.ca-file=/mq-public/ca.crt"
        # 不校验主机名时，监控也照做：它连的是各节点的地址，证书里不一定有
        if [ -z "$ENDPOINT_ID" ]; then echo "      - --tls.insecure-skip-tls-verify"; fi
        cat <<'EOF'
    volumes:
      - ./public:/mq-public:ro
EOF
      fi
      echo
    fi
  } >"$out/docker-compose.yml"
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

b=0 c=0
has_role "$SELF" broker && b=1
has_role "$SELF" controller && c=1

# 监控用的 JMX agent：由「下载监控组件」那一步放在部署目录的缓存里
JMX_JAR=""
if is_yes "$METRICS_ENABLE" && { [ "$b" = 1 ] || [ "$c" = 1 ]; }; then
  JMX_JAR="$BASE_DIR/.cache/jmx_prometheus_javaagent-$JMX_AGENT_VERSION.jar"
  [ -s "$JMX_JAR" ] || die "找不到 ${JMX_JAR}（「下载监控组件」那一步没有成功？离线环境可以手工把这个 jar 放到该路径，或在参数里关掉「监控指标」）"
fi

# 单机集群：几个 broker 挤在一台服务器上，内存和 CPU 按 broker 的个数平分（不然每个都按整台机器算堆）
if [ "${QIMEN_LAYOUT:-}" = local ]; then
  # shellcheck disable=SC2046
  set -- $(idx_with_role broker)
  if [ $# -gt 1 ]; then
    cores=$((cores / $#)); mem=$((mem / $#))
    if [ "$cores" -lt 1 ]; then cores=1; fi
  fi
fi

OUT="$BASE_DIR/.incoming"
rm -rf "$OUT"
mkdir -p "$OUT"
CORES=$cores
T_HEAP=0
if [ "$b" = 1 ] || [ "$c" = 1 ]; then
  # MEM_SHARE：与其他服务混部时，本产品可使用的内存百分比
  avail=$((mem * MEM_SHARE / 100))
  if [ "$LIMIT" -gt 0 ] && [ "$avail" -gt "$LIMIT" ]; then avail=$LIMIT; fi
  tune_kafka "$cores" "$avail" "$b" "$c"
  # 堆（broker 和 controller 在同一个进程里，是合在一起的一个堆）最多占上限的一半：手工填的堆超了也按这个压
  if [ "$LIMIT" -gt 0 ] && [ "$T_HEAP" -gt $((LIMIT / 2)) ]; then T_HEAP=$((LIMIT / 2)); fi
  mkdir -p "$OUT/kafka"
  render_server_properties "$SELF" "$OUT" "$b" "$c"
  render_start_script "$OUT" "$c"
  render_jmx "$OUT"
  tls_node "${N_HOST[$SELF]}" "$OUT/kafka/tls"
fi
# 管理界面也要能验证书：把 CA 放进它挂载的 public 目录（没有单独给 CA 时用证书文件本身）
if has_role "$SELF" ui && [ "$TLS_ENABLE" = 1 ]; then
  mkdir -p "$OUT/public"
  if [ -n "$TLS_CA" ]; then cat "${BASE_DIR%/}/.certs/ca/$TLS_CA" >"$OUT/public/ca.crt"; else cat "${BASE_DIR%/}/.certs/cert/$TLS_CERT" >"$OUT/public/ca.crt"; fi
fi
render_compose_kafka "$SELF" "$OUT" "$b" "$c"
echo "$cores $mem" >"$OUT/.hardware"
note=""
[ "$T_HEAP" -gt 0 ] && note="，Kafka 堆 ${T_HEAP}MB"
if [ "$LIMIT" -gt 0 ]; then note="${note}，内存上限 ${LIMIT}MB（容器超过会被系统杀掉重启）"; fi
log "已生成配置（${cores} 核 / $((mem / 1024)) GB，可用 ${MEM_SHARE}%${note}），暂存在 $OUT"
