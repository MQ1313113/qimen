#!/usr/bin/env bash
# Kafka 4.x（KRaft 模式，无 ZooKeeper）
# 清单列：主机  SSH端口  角色(controller,broker,ui)  node_id  机架(可选)
#   controller：KRaft 元数据仲裁节点，奇数且 ≥3
#   broker    ：数据节点，≥3（3 副本 + min.insync.replicas=2，任意 1 台宕机不影响读写）
#   ui        ：kafka-ui 管理界面 + kafka-exporter 消费延迟指标（无需 node_id）

P_NAME=kafka
P_PREFIX=kafka
P_ROLES="controller broker ui"
P_UID=1000                     # apache/kafka 镜像内 appuser
P_SECRETS="ADMIN_PASSWORD APP_PASSWORD UI_PASSWORD"
P_IMAGE_VAR=KAFKA_IMAGE
P_MIN_MEM_MB=7500

p_defaults() {
  : "${KAFKA_IMAGE:=apache/kafka:4.1.0}"
  : "${KAFKA_UI_IMAGE:=kafbat/kafka-ui:v1.3.0}"
  : "${KAFKA_EXPORTER_IMAGE:=danielqsj/kafka-exporter:v1.9.0}"
  : "${BROKER_PORT:=9092}" "${CONTROLLER_PORT:=9093}" "${JMX_EXPORTER_PORT:=7071}"
  : "${UI_PORT:=8080}" "${KAFKA_EXPORTER_PORT:=9308}"
  : "${ADMIN_USER:=admin}" "${ADMIN_PASSWORD:=}" "${APP_USER:=app}" "${APP_PASSWORD:=}"
  : "${UI_USER:=admin}" "${UI_PASSWORD:=}"
  : "${REPLICATION_FACTOR:=3}" "${MIN_INSYNC_REPLICAS:=2}" "${DEFAULT_PARTITIONS:=}"
  : "${LOG_RETENTION_HOURS:=168}" "${LOG_RETENTION_BYTES:=-1}" "${MESSAGE_MAX_BYTES:=10485760}"
  : "${AUTO_CREATE_TOPICS:=false}" "${BROKER_HEAP_MB:=}" "${CONTROLLER_HEAP_MB:=}"
  : "${METRICS_ENABLE:=1}" "${JMX_AGENT_VERSION:=1.0.1}" "${OFFLINE_FILES_DIR:=}"
}

kafka_proto() { [ "$TLS_ENABLE" = 1 ] && echo SASL_SSL || echo SASL_PLAINTEXT; }
nid() { echo "${N_A1[$1]}"; }
rack() { [ "${N_A2[$1]}" = - ] && echo "" || echo "${N_A2[$1]}"; }
broker_count() { count_role broker; }
eff_rf() { min "$REPLICATION_FACTOR" "$(broker_count)"; }
eff_isr() { local rf; rf=$(eff_rf); [ "$rf" -le 1 ] && echo 1 || min "$MIN_INSYNC_REPLICAS" $((rf - 1)); }

p_validate() {
  local i ids dup cc bc
  for ((i = 0; i < NODE_COUNT; i++)); do
    if has_role "$i" controller || has_role "$i" broker; then
      is_uint "$(nid "$i")" || die "${N_HOST[$i]} 是 controller/broker，第 4 列 node_id 必须是数字"
    fi
  done
  # 循环体用 if：写成 `is_uint … && echo …` 时，清单最后一行如果是没有 node_id 的节点（比如单独一台 ui），
  # 循环的退出码就是 1，在 pipefail + set -e 下整个工具会不带任何提示直接退出
  ids=$(for ((i = 0; i < NODE_COUNT; i++)); do if is_uint "${N_A1[$i]}"; then echo "${N_A1[$i]}"; fi; done | sort | uniq -d)
  [ -z "$ids" ] || die "node_id 重复：$ids"
  cc=$(count_role controller); bc=$(broker_count)
  [ "$cc" -ge 1 ] || die "至少需要 1 个 controller（高可用需 3 个）"
  [ $((cc % 2)) -eq 1 ] || die "controller 数量必须为奇数（当前 ${cc}）"
  [ "$cc" -ge 3 ] || warn "只有 $cc 个 controller，元数据仲裁不具备高可用，生产建议 3 个"
  [ "$bc" -ge 1 ] || die "至少需要 1 个 broker"
  [ "$bc" -ge 3 ] || warn "只有 $bc 个 broker，副本数将降为 $(eff_rf)，不满足 3 副本高可用"
  for i in $(idx_with_role controller); do
    has_role "$i" broker && { warn "${N_HOST[$i]} controller 与 broker 混部（combined 模式），生产建议分开部署"; break; }
  done
  [ "$MIN_INSYNC_REPLICAS" -lt "$REPLICATION_FACTOR" ] || die "MIN_INSYNC_REPLICAS 必须小于 REPLICATION_FACTOR，否则任意 1 台宕机即不可写"
  case $AUTO_CREATE_TOPICS in true|false) ;; *) die "AUTO_CREATE_TOPICS 只能是 true/false" ;; esac
  [ "$ADMIN_USER" != "$APP_USER" ] || die "ADMIN_USER 与 APP_USER 不能相同"
  [ "$(count_role ui)" -le 1 ] || warn "多个 ui 节点各自独立运行，无需负载均衡"
  return 0
}

p_node_desc() {
  local i=$1 d=""
  is_uint "$(nid "$i")" && d="node_id=$(nid "$i")"
  [ -n "$(rack "$i")" ] && d="$d rack=$(rack "$i")"
  echo "$d"
}

p_ports() {
  local i=$1 p=""
  has_role "$i" broker && p="$p $BROKER_PORT"
  has_role "$i" controller && p="$p $CONTROLLER_PORT"
  if [ "$METRICS_ENABLE" = 1 ] && { has_role "$i" broker || has_role "$i" controller; }; then p="$p $JMX_EXPORTER_PORT"; fi
  has_role "$i" ui && p="$p $UI_PORT $KAFKA_EXPORTER_PORT"
  echo "$p" | tr ' ' '\n' | sort -nu | tr '\n' ' '
}

p_dirs() {
  local i=$1
  if has_role "$i" broker || has_role "$i" controller; then echo "$DATA_DIR/data:$P_UID $DATA_DIR/logs:$P_UID"; fi
}

p_dir_owner() { case $1 in public) echo 0 ;; *) echo "$P_UID" ;; esac; }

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

p_render_prepare() {
  local cid
  cid=$(state_get CLUSTER_ID)
  if [ -z "$cid" ]; then
    # KRaft cluster.id：16 字节随机数的 base64url（22 字符）
    cid=$(openssl rand 16 | base64 | tr '+/' '-_' | tr -d '=\n')
    state_set CLUSTER_ID "$cid"
    log "生成 KRaft 集群 ID：$cid"
  fi
  CLUSTER_ID=$cid
  JMX_JAR=""
  [ "$METRICS_ENABLE" = 1 ] || return 0
  local name="jmx_prometheus_javaagent-$JMX_AGENT_VERSION.jar" cache="$ROOT/cache"
  mkdir -p "$cache"
  if [ ! -s "$cache/$name" ]; then
    if [ -n "$OFFLINE_FILES_DIR" ] && [ -f "$OFFLINE_FILES_DIR/$name" ]; then
      cp "$OFFLINE_FILES_DIR/$name" "$cache/$name"
    else
      log "下载 $name"
      curl -fsSL --max-time 120 -o "$cache/$name.tmp" \
        "https://repo1.maven.org/maven2/io/prometheus/jmx/jmx_prometheus_javaagent/$JMX_AGENT_VERSION/$name" \
        && mv "$cache/$name.tmp" "$cache/$name" \
        || { rm -f "$cache/$name.tmp"; die "下载 $name 失败：放到 OFFLINE_FILES_DIR 中，或设 METRICS_ENABLE=0"; }
    fi
  fi
  JMX_JAR="$cache/$name"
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
  fi
}

render_server_properties() {
  local i=$1 out=$2 b=$3 c=$4 host=${N_HOST[$i]} proto roles="" listeners="" r
  proto=$(kafka_proto)
  [ "$b" = 1 ] && { roles=broker; listeners="BROKER://0.0.0.0:$BROKER_PORT"; }
  [ "$c" = 1 ] && { roles="$roles${roles:+,}controller"; listeners="$listeners${listeners:+,}CONTROLLER://0.0.0.0:$CONTROLLER_PORT"; }
  local voters="" j
  for j in $(idx_with_role controller); do voters="$voters${voters:+,}$(nid "$j")@${N_HOST[$j]}:$CONTROLLER_PORT"; done
  r=$(rack "$i")
  {
    cat <<EOF
# 由 mq.sh 生成：${host}（${N_ROLES[$i]}）
############################ KRaft ############################
process.roles=$roles
node.id=$(nid "$i")
controller.quorum.voters=$voters
controller.listener.names=CONTROLLER
listeners=$listeners
EOF
    if [ "$b" = 1 ]; then
      echo "advertised.listeners=BROKER://$host:$BROKER_PORT"
      echo "inter.broker.listener.name=BROKER"
      echo "sasl.mechanism.inter.broker.protocol=SCRAM-SHA-512"
      [ -n "$r" ] && echo "broker.rack=$r"
    fi
    cat <<EOF
listener.security.protocol.map=BROKER:$proto,CONTROLLER:$proto
log.dirs=/var/lib/kafka/data

############################ 认证与授权 ############################
# 客户端与 broker 间：SCRAM-SHA-512；controller 链路：PLAIN（仅集群内部使用 admin 账号）
sasl.mechanism.controller.protocol=PLAIN
listener.name.broker.sasl.enabled.mechanisms=SCRAM-SHA-512
listener.name.broker.scram-sha-512.sasl.jaas.config=$(jaas_scram "$ADMIN_USER" "$ADMIN_PASSWORD")
listener.name.controller.sasl.enabled.mechanisms=PLAIN
listener.name.controller.plain.sasl.jaas.config=org.apache.kafka.common.security.plain.PlainLoginModule required username="$ADMIN_USER" password="$ADMIN_PASSWORD" user_$ADMIN_USER="$ADMIN_PASSWORD";
authorizer.class.name=org.apache.kafka.metadata.authorizer.StandardAuthorizer
super.users=User:$ADMIN_USER
allow.everyone.if.no.acl.found=false
EOF
    if [ "$TLS_ENABLE" = 1 ]; then
      cat <<'EOF'
ssl.keystore.type=PEM
ssl.keystore.location=/etc/kafka/mq/tls/node.pem
ssl.truststore.type=PEM
ssl.truststore.location=/etc/kafka/mq/tls/ca.crt
ssl.endpoint.identification.algorithm=https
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
    command: ["bash", "/etc/kafka/mq/start.sh"]
    environment:
      TZ: "$TZ_NAME"
      KAFKA_HEAP_OPTS: "-Xms${T_HEAP}m -Xmx${T_HEAP}m"
      KAFKA_JVM_PERFORMANCE_OPTS: "-server -XX:+UseG1GC -XX:MaxGCPauseMillis=20 -XX:InitiatingHeapOccupancyPercent=35 -XX:G1HeapRegionSize=16M -XX:MetaspaceSize=96m -XX:MinMetaspaceFreeRatio=50 -XX:MaxMetaspaceFreeRatio=80 -XX:+ExplicitGCInvokesConcurrent -XX:+AlwaysPreTouch -XX:+ParallelRefProcEnabled -Djava.awt.headless=true"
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
      JAVA_OPTS: "-Xms512m -Xmx1g"
EOF
      if [ "$TLS_ENABLE" = 1 ]; then
        cat <<'EOF'
      KAFKA_CLUSTERS_0_PROPERTIES_SSL_TRUSTSTORE_TYPE: PEM
      KAFKA_CLUSTERS_0_PROPERTIES_SSL_TRUSTSTORE_LOCATION: /mq-public/ca.crt
    volumes:
      - ./public:/mq-public:ro
EOF
      fi
      echo
      cat <<EOF
  kafka-exporter:
    <<: *common
    image: \${KAFKA_EXPORTER_IMAGE}
    container_name: kafka-exporter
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
        cat <<'EOF'
      - --tls.enabled
      - --tls.ca-file=/mq-public/ca.crt
    volumes:
      - ./public:/mq-public:ro
EOF
      fi
      echo
    fi
  } >"$out/docker-compose.yml"
}

p_render() {
  local i=$1 out=$2 cores=$3 mem=$4 b=0 c=0
  has_role "$i" broker && b=1
  has_role "$i" controller && c=1
  CORES=$cores
  if [ "$b" = 1 ] || [ "$c" = 1 ]; then
    tune_kafka "$cores" "$mem" "$b" "$c"
    mkdir -p "$out/kafka"
    render_server_properties "$i" "$out" "$b" "$c"
    render_start_script "$out" "$c"
    render_jmx "$out"
    tls_node "${N_HOST[$i]}" "$out/kafka/tls"
  fi
  if has_role "$i" ui && [ "$TLS_ENABLE" = 1 ]; then
    mkdir -p "$out/public"; cp "$(tls_dir)/ca.crt" "$out/public/"
  fi
  render_compose_kafka "$i" "$out" "$b" "$c"
}

p_post_push() { :; }

# ---------- 运维命令 ----------
# kcli <下标> <命令...>：在节点 kafka 容器内执行 Kafka 命令行工具（admin 身份）
# docker exec 会继承容器的环境变量，而 Kafka 的每个命令行工具都会把这三个变量加到自己的 JVM 上，所以先去掉：
#   KAFKA_OPTS                  带着监控用的 -javaagent（METRICS_ENABLE=1 时），命令行工具也会去监听同一个指标端口，
#                               端口已被 broker 占着，工具直接起不来（Address already in use），所有查询都变成“失败”
#   KAFKA_HEAP_OPTS / KAFKA_JVM_PERFORMANCE_OPTS   是给 broker 的堆大小和 AlwaysPreTouch，每查一次都要先占满同样大的内存
# 去掉后工具用自带的默认值（堆 256MB）。
kcli() {
  local i=$1; shift
  dexec "$i" kafka "unset KAFKA_OPTS KAFKA_HEAP_OPTS KAFKA_JVM_PERFORMANCE_OPTS; cd /opt/kafka/bin && $*"
}
any_broker() {
  local i
  for i in $(idx_with_role broker); do
    container_healthy "$i" kafka && { echo "$i"; return 0; }
  done
  first_with_role broker
}
admin_args() { echo "--bootstrap-server ${N_HOST[$1]}:$BROKER_PORT --command-config /etc/kafka/mq/admin.properties"; }

# 所有 controller 均为 Leader/Follower 且复制延迟 < 1000
quorum_ok() {
  local b out n; b=$(any_broker)
  out=$(kcli "$b" "./kafka-metadata-quorum.sh $(admin_args "$b") describe --replication") || return 1
  n=$(echo "$out" | awk 'NR>1 && ($NF=="Leader" || $NF=="Follower") && $4 < 1000' | wc -l | tr -d ' ')
  [ "$n" -eq "$(count_role controller)" ]
}

# 节点 broker 已注册到集群
broker_registered() {
  local i=$1 b; b=$(any_broker)
  kcli "$b" "./kafka-broker-api-versions.sh $(admin_args "$b") 2>/dev/null | grep -q '(id: $(nid "$i") rack'"
}

# 未同步分区数。查询本身失败（broker 连不上、认证失败、超时）时返回非 0、不输出数字：
# 不能把“没查到”当成“0 个未同步分区”，否则滚动重启的健康闸门就形同虚设。
urp_count() {
  local b out; b=$(any_broker)
  out=$(kcli "$b" "./kafka-topics.sh $(admin_args "$b") --describe --under-replicated-partitions 2>/dev/null") || return 1
  printf '%s\n' "$out" | grep -c 'Partition:' || true
}
urp_zero() { local n; n=$(urp_count) || return 1; [ "$n" = 0 ]; }

p_up() {
  local i
  log "启动 KRaft controller"
  for i in $(idx_with_role controller); do compose "$i" "up -d kafka"; done
  for i in $(idx_with_role controller); do wait_healthy "$i" kafka 300; done
  log "启动 broker"
  for i in $(idx_with_role broker); do has_role "$i" controller || compose "$i" "up -d kafka"; done
  for i in $(idx_with_role broker); do wait_healthy "$i" kafka 300; done
  wait_for 300 "KRaft 仲裁" quorum_ok
  ok "KRaft 仲裁就绪：$(count_role controller) 个 controller"
  for i in $(idx_with_role broker); do wait_for 180 "${N_HOST[$i]} broker 注册" broker_registered "$i"; done
  ok "$(broker_count) 个 broker 已注册"

  local b; b=$(any_broker)
  log "授予业务账号 $APP_USER 权限（全部 topic / 消费组 / 事务 ID）"
  kcli "$b" "./kafka-acls.sh $(admin_args "$b") --add --allow-principal User:$APP_USER --operation All --topic '*' --group '*' --transactional-id '*' >/dev/null"
  kcli "$b" "./kafka-acls.sh $(admin_args "$b") --add --allow-principal User:$APP_USER --operation IdempotentWrite --operation Describe --cluster >/dev/null"

  if [ "$(count_role ui)" -gt 0 ]; then
    log "启动 kafka-ui / kafka-exporter"
    for i in $(idx_with_role ui); do compose "$i" "up -d kafka-ui kafka-exporter"; done
  fi
  print_endpoints
}

print_endpoints() {
  local ui="" i
  for i in $(idx_with_role ui); do ui="$ui http://${N_HOST[$i]}:$UI_PORT"; done
  cat <<EOF

================ Kafka 集群已就绪 ================
bootstrap.servers : $(hosts_with_role broker "$BROKER_PORT")
security.protocol : $(kafka_proto)    sasl.mechanism : SCRAM-SHA-512
账号              : ${ADMIN_USER}（超级管理员）/ ${APP_USER}（业务，读写全部 topic）  密码见 $(state_file) 或配置文件
生产者建议        : acks=all enable.idempotence=true linger.ms=5 batch.size=131072 compression.type=lz4
副本策略          : replication.factor=$(eff_rf) min.insync.replicas=$(eff_isr)，unclean 选举关闭
管理界面          : ${ui:-未部署（添加 ui 角色）}  账号 $UI_USER
监控              : 各节点 :$JMX_EXPORTER_PORT/metrics（JMX）$( [ "$(count_role ui)" -gt 0 ] && echo "，ui 节点 :$KAFKA_EXPORTER_PORT/metrics（消费延迟）")
==================================================
EOF
  [ "$TLS_ENABLE" = 1 ] && echo "TLS：客户端 ssl.truststore.type=PEM ssl.truststore.location=<$(tls_dir)/ca.crt>"
  return 0
}

p_down() {
  local i
  for i in $(idx_with_role ui); do compose "$i" "stop kafka-ui kafka-exporter" || true; done
  for i in $(idx_with_role broker); do has_role "$i" controller || compose "$i" "stop kafka" || true; done
  for i in $(idx_with_role controller); do compose "$i" "stop kafka" || true; done
}

quorum_leader_id() {
  local b; b=$(any_broker)
  kcli "$b" "./kafka-metadata-quorum.sh $(admin_args "$b") describe --status" 2>/dev/null | awk -F': *' '/^LeaderId/{print $2}'
}

restart_node() {
  local i=$1 image=$2
  log "重启 ${N_HOST[$i]}（${N_ROLES[$i]}）"
  [ -n "$image" ] && set_remote_image "$i" KAFKA_IMAGE "$image"
  compose "$i" "up -d --force-recreate kafka"
  wait_healthy "$i" kafka 600
  if has_role "$i" broker; then
    wait_for 300 "${N_HOST[$i]} broker 注册" broker_registered "$i"
    wait_for 1800 "${N_HOST[$i]} 副本追平（URP=0）" urp_zero
  fi
  wait_for 300 "KRaft 仲裁" quorum_ok
  ok "${N_HOST[$i]} 已恢复"
}

p_restart() {
  local image=$1 i leader order="" urp
  urp=$(urp_count) || die "查询未同步分区失败（broker 连不上或认证失败），无法确认集群是否健康，已停止。先用 ./mq.sh kafka status 排查"
  [ "$urp" = 0 ] || die "当前存在未同步分区（URP=${urp}），先处理再滚动重启"
  # 顺序：纯 controller（leader 最后）→ broker（含 combined）
  # leader 查不出来时不能继续：既排不出「leader 最后」的顺序，也说明仲裁本身有问题（原先这里会不带任何提示直接退出）
  leader=$(quorum_leader_id) || die "查询 KRaft leader 失败，无法确定重启顺序，已停止。先用 ./mq.sh kafka status 排查"
  for i in $(idx_with_role controller); do
    has_role "$i" broker && continue
    [ "$(nid "$i")" = "$leader" ] || order="$order $i"
  done
  for i in $(idx_with_role controller); do
    has_role "$i" broker || { [ "$(nid "$i")" = "$leader" ] && order="$order $i"; }
  done
  for i in $(idx_with_role broker); do order="$order $i"; done
  for i in $order; do restart_node "$i" "$image"; done
  for i in $(idx_with_role ui); do compose "$i" "up -d --force-recreate kafka-ui kafka-exporter"; done
}

p_status() {
  local i st b
  echo "== 容器 =="
  for ((i = 0; i < NODE_COUNT; i++)); do
    st=$(rsh "$i" "docker ps -a --filter name='^kafka' --format '{{.Names}}={{.Status}}' | tr '\n' ' '" 2>&1 || echo "SSH 失败")
    printf '  %-16s %s\n' "${N_HOST[$i]}" "$st"
  done
  b=$(any_broker)
  echo "== KRaft 仲裁（经 ${N_HOST[$b]}） =="
  kcli "$b" "./kafka-metadata-quorum.sh $(admin_args "$b") describe --status" | sed 's/^/  /' || warn "查询失败"
  kcli "$b" "./kafka-metadata-quorum.sh $(admin_args "$b") describe --replication" | sed 's/^/  /' || true
  echo "== 在线 broker =="
  kcli "$b" "./kafka-broker-api-versions.sh $(admin_args "$b") 2>/dev/null | grep '(id:' | sed 's/ -> .*//'" | sed 's/^/  /' || true
  echo "== 未同步分区（URP）：$(urp_count || echo 查询失败) =="
  kcli "$b" "./kafka-topics.sh $(admin_args "$b") --describe --under-replicated-partitions" | head -20 | sed 's/^/  /' || true
  echo "== 无 leader 分区 =="
  kcli "$b" "./kafka-topics.sh $(admin_args "$b") --describe --unavailable-partitions" | head -20 | sed 's/^/  /' || true
  echo "（无输出表示正常）"
}

p_smoke() {
  local keep=0 b topic n=20000 got parts
  [ "${1:-}" = "--keep" ] && keep=1
  b=$(any_broker)
  topic="mq_smoke_$(date +%s)"
  parts=$(max "$(broker_count)" 3)
  log "冒烟测试（经 ${N_HOST[$b]}）：创建 ${topic}（${parts} 分区，rf=$(eff_rf)）"
  kcli "$b" "./kafka-topics.sh $(admin_args "$b") --create --topic $topic --partitions $parts --replication-factor $(eff_rf)" >/dev/null
  local app="--bootstrap-server $(hosts_with_role broker "$BROKER_PORT")"
  log "以业务账号 $APP_USER 写入 $n 条（acks=all）"
  kcli "$b" "./kafka-producer-perf-test.sh --topic $topic --num-records $n --record-size 512 --throughput -1 \
    --producer.config /etc/kafka/mq/app.properties --producer-props bootstrap.servers=$(hosts_with_role broker "$BROKER_PORT") acks=all linger.ms=5 batch.size=131072 compression.type=lz4" | tail -1
  got=$(kcli "$b" "./kafka-console-consumer.sh $app --consumer.config /etc/kafka/mq/app.properties --topic $topic \
    --group mq_smoke_g --from-beginning --max-messages $n --timeout-ms 60000 2>/dev/null | wc -l" | tr -d ' ')
  [ "$got" = "$n" ] || die "消费到 $got 条，期望 $n"
  ok "写入/消费一致：$got 条"
  kcli "$b" "./kafka-topics.sh $(admin_args "$b") --describe --topic $topic" | awk '/Isr:/{print "  "$0}' | head -5
  if [ $keep -eq 0 ]; then
    kcli "$b" "./kafka-topics.sh $(admin_args "$b") --delete --topic $topic" >/dev/null
    kcli "$b" "./kafka-consumer-groups.sh $(admin_args "$b") --delete --group mq_smoke_g" >/dev/null 2>&1 || true
    log "已删除测试 topic $topic"
  fi
  ok "冒烟测试通过：SCRAM 认证、ACL、多副本写入与消费正常"
}
