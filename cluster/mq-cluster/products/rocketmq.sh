#!/usr/bin/env bash
# RocketMQ 5.x：NameServer 内嵌 Controller（DLedger Raft）+ Broker 自动主从切换（RIP-44）
# 清单列：主机  SSH端口  角色(namesrv,broker,grpc,dashboard)  broker组名(broker 角色必填)
#   namesrv  ：路由中心 + 内嵌 Controller，≥3 且为奇数（Controller 多数派存活才能切主）
#   broker   ：同一组名的多台 broker 组成一个副本组（1 主 N 从，Controller 自动选主），每组 ≥2 台
#              多组 broker 横向扩展写入吞吐；一台主机只写一行，天然满足同组副本不同机
#   grpc     ：RocketMQ Proxy（5.x gRPC 客户端接入点，cluster 模式，无状态，可多台）
#   dashboard：rocketmq-dashboard 管理界面

P_NAME=rocketmq
P_PREFIX=rmq
P_ROLES="namesrv broker grpc dashboard"
P_UID=3000                     # apache/rocketmq 镜像内 rocketmq 用户
P_SECRETS="ADMIN_PASSWORD APP_PASSWORD UI_PASSWORD"
P_IMAGE_VAR=ROCKETMQ_IMAGE
P_MIN_MEM_MB=7500

RMQ_HOME_IN=/home/rocketmq     # 容器内用户目录（日志、存储均在其下）
RMQ_CONF_IN=$RMQ_HOME_IN/mq-conf

p_defaults() {
  : "${ROCKETMQ_IMAGE:=apache/rocketmq:5.3.2}"
  : "${DASHBOARD_IMAGE:=apacherocketmq/rocketmq-dashboard:2.0.0}"
  : "${NAMESRV_PORT:=9876}" "${CONTROLLER_PORT:=9878}" "${BROKER_PORT:=10911}" "${HA_PORT:=10912}"
  : "${METRICS_PORT:=5557}" "${PROXY_METRICS_PORT:=5558}"
  : "${GRPC_PORT:=8081}" "${PROXY_REMOTING_PORT:=8082}" "${DASHBOARD_PORT:=8180}"
  : "${ADMIN_USER:=rocketmq}" "${ADMIN_PASSWORD:=}" "${APP_USER:=app}" "${APP_PASSWORD:=}"
  : "${UI_USER:=admin}" "${UI_PASSWORD:=}"
  : "${FILE_RESERVED_HOURS:=72}" "${DELETE_WHEN:=04}" "${DISK_MAX_USED_RATIO:=85}"
  : "${MAX_MESSAGE_SIZE:=4194304}" "${AUTO_CREATE_TOPIC:=false}" "${MIN_INSYNC_REPLICAS:=1}"
  : "${BROKER_HEAP_MB:=}" "${NAMESRV_HEAP_MB:=}" "${PROXY_HEAP_MB:=}" "${RMQ_TLS_MODE:=permissive}"
  : "${METRICS_ENABLE:=1}"
}

grp() { echo "${N_A1[$1]}"; }
namesrv_addr() { hosts_with_role namesrv "$NAMESRV_PORT" ";"; }
controller_addr() { hosts_with_role namesrv "$CONTROLLER_PORT" ";"; }
broker_groups() { local i; for i in $(idx_with_role broker); do grp "$i"; done | sort -u; }
group_members() { local i; for i in $(idx_with_role broker); do [ "$(grp "$i")" = "$1" ] && printf '%s ' "$i"; done; }
group_size() { set -- $(group_members "$1"); echo $#; }

p_validate() {
  local i nc g n
  nc=$(count_role namesrv)
  [ "$nc" -ge 1 ] || die "至少需要 1 个 namesrv（高可用需 3 个）"
  [ $((nc % 2)) -eq 1 ] || die "namesrv（内嵌 Controller）数量必须为奇数（当前 ${nc}）"
  [ "$nc" -ge 3 ] || warn "只有 $nc 个 namesrv，Controller 无容错，任意一台宕机后 broker 无法自动切主"
  [ "$(count_role broker)" -ge 1 ] || die "至少需要 1 个 broker"
  for i in $(idx_with_role broker); do
    g=$(grp "$i")
    [ "$g" != - ] || die "${N_HOST[$i]} 是 broker，第 4 列必须填写 broker 组名（如 broker-a）"
    case "$g" in *[!A-Za-z0-9_-]*) die "broker 组名 $g 只能包含字母、数字、_ 和 -" ;; esac
  done
  for g in $(broker_groups); do
    n=$(group_size "$g")
    [ "$n" -ge 2 ] || warn "broker 组 $g 只有 $n 台，该组无副本，宕机期间该组队列不可写"
  done
  is_uint "$MIN_INSYNC_REPLICAS" && [ "$MIN_INSYNC_REPLICAS" -ge 1 ] || die "MIN_INSYNC_REPLICAS 需为 ≥1 的整数"
  case $AUTO_CREATE_TOPIC in true|false) ;; *) die "AUTO_CREATE_TOPIC 只能是 true/false" ;; esac
  case $RMQ_TLS_MODE in permissive|enforcing) ;; *) die "RMQ_TLS_MODE 只能是 permissive/enforcing" ;; esac
  [ "$ADMIN_USER" != "$APP_USER" ] || die "ADMIN_USER 与 APP_USER 不能相同"
  for i in $(idx_with_role grpc); do
    has_role "$i" dashboard && [ "$PROXY_REMOTING_PORT" = "$DASHBOARD_PORT" ] && die "PROXY_REMOTING_PORT 与 DASHBOARD_PORT 冲突"
  done
  return 0
}

p_node_desc() { [ "$(grp "$1")" != - ] && has_role "$1" broker && echo "组=$(grp "$1")"; return 0; }

p_ports() {
  local i=$1 p=""
  has_role "$i" namesrv && p="$p $NAMESRV_PORT $CONTROLLER_PORT"
  # 10909 为 fastRemoting 端口（listenPort-2），老版本客户端 VIP 通道使用
  has_role "$i" broker && p="$p $BROKER_PORT $((BROKER_PORT - 2)) $HA_PORT"
  has_role "$i" broker && [ "$METRICS_ENABLE" = 1 ] && p="$p $METRICS_PORT"
  has_role "$i" grpc && p="$p $GRPC_PORT $PROXY_REMOTING_PORT"
  has_role "$i" grpc && [ "$METRICS_ENABLE" = 1 ] && p="$p $PROXY_METRICS_PORT"
  has_role "$i" dashboard && p="$p $DASHBOARD_PORT"
  echo "$p" | tr ' ' '\n' | sort -nu | tr '\n' ' '
}

p_dirs() {
  local i=$1 d=""
  has_role "$i" namesrv && d="$d $DATA_DIR/controller:$P_UID $DATA_DIR/logs-namesrv:$P_UID"
  has_role "$i" broker && d="$d $DATA_DIR/store:$P_UID $DATA_DIR/logs-broker:$P_UID"
  has_role "$i" grpc && d="$d $DATA_DIR/logs-proxy:$P_UID"
  has_role "$i" dashboard && d="$d $DATA_DIR/dashboard:0"
  echo "$d"
}

p_dir_owner() { case $1 in dashboard|public) echo 0 ;; *) echo "$P_UID" ;; esac; }

p_render_prepare() { :; }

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
# 由 mq.sh 生成：NameServer + 内嵌 Controller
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
# 由 mq.sh 生成：$host broker 组 $g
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
    if [ "$METRICS_ENABLE" = 1 ]; then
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
    if [ "$METRICS_ENABLE" = 1 ]; then
      printf '  "metricsExporterType": "PROM",\n  "metricsPromExporterPort": %s,\n' "$PROXY_METRICS_PORT"
    fi
    printf '  "proxyName": "%s"\n' "$2"
    echo '}'
  } >"$out/rocketmq/rmq-proxy.json"
}

render_tls_props() {
  local out=$1
  [ "$TLS_ENABLE" = 1 ] || return 0
  tls_node "$2" "$out/rocketmq/tls"
  cat >"$out/rocketmq/tls.properties" <<EOF
# RocketMQ Netty TLS（${RMQ_TLS_MODE}：permissive 同时接受明文与 TLS，enforcing 只接受 TLS）
tls.test.mode.enable=false
tls.server.mode=$RMQ_TLS_MODE
tls.server.need.client.auth=none
tls.server.keyPath=$RMQ_CONF_IN/tls/node.key
tls.server.certPath=$RMQ_CONF_IN/tls/node.crt
tls.server.trustCertPath=$RMQ_CONF_IN/tls/ca.crt
tls.client.trustCertPath=$RMQ_CONF_IN/tls/ca.crt
tls.client.authServer=true
EOF
}

# 启动脚本：版本目录 ROCKETMQ_HOME 由镜像决定，运行时把 tools.yml 放进去供 mqadmin 认证
render_start() {
  local out=$1
  cat >"$out/rocketmq/start.sh" <<EOF
#!/bin/bash
# 用法：start.sh namesrv|broker|proxy
set -e
cd "\$ROCKETMQ_HOME/bin"
cp -f $RMQ_CONF_IN/tools.yml "\$ROCKETMQ_HOME/conf/tools.yml"
case \$1 in
  namesrv) export HEAP_OPTS="-Xms${T_NS_HEAP}m -Xmx${T_NS_HEAP}m"
           exec ./mqnamesrv -c $RMQ_CONF_IN/namesrv.conf ;;
  broker)  export HEAP_OPTS="-Xms${T_BROKER_HEAP}m -Xmx${T_BROKER_HEAP}m -XX:MaxDirectMemorySize=${T_DIRECT}m"
           exec ./mqbroker -c $RMQ_CONF_IN/broker.conf ;;
  proxy)   export HEAP_OPTS="-Xms${T_PROXY_HEAP}m -Xmx${T_PROXY_HEAP}m"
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
    environment:
      TZ: "$TZ_NAME"
      JAVA_OPTS: "-Xms512m -Xmx1g"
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

p_render() {
  local i=$1 out=$2 cores=$3 mem=$4
  CORES=$cores
  tune_rmq "$cores" "$mem" "$i"
  if has_role "$i" namesrv || has_role "$i" broker || has_role "$i" grpc; then
    mkdir -p "$out/rocketmq"
    has_role "$i" namesrv && render_namesrv "$i" "$out"
    has_role "$i" broker && render_broker "$i" "$out"
    has_role "$i" grpc && render_proxy "$out" "${N_HOST[$i]}"
    render_tls_props "$out" "${N_HOST[$i]}"
    render_start "$out"
  fi
  if has_role "$i" dashboard; then
    mkdir -p "$out/dashboard"
    # 格式：用户名=密码,1（1 为管理员）
    printf '%s=%s,1\n' "$UI_USER" "$UI_PASSWORD" >"$out/dashboard/users.properties"
  fi
  render_compose_rmq "$i" "$out"
}

p_post_push() { :; }

# ---------- 运维命令 ----------
# mqadmin <下标> <参数...>：在节点任一 RocketMQ 容器内执行 mqadmin（admin 身份，tools.yml）
rmq_container() {
  local i=$1
  if has_role "$i" broker; then echo rmq-broker
  elif has_role "$i" namesrv; then echo rmq-namesrv
  else echo rmq-proxy; fi
}
mqadmin() {
  local i=$1; shift
  # 退出码恒为 0，调用方按输出判断结果
  dexec "$i" "$(rmq_container "$i")" "cd \$ROCKETMQ_HOME/bin && { ./mqadmin $* 2>&1 | grep -v -e '^OpenJDK' -e 'RocketMQLog:WARN'; true; }"
}
any_ns() {
  local i
  for i in $(idx_with_role namesrv); do container_healthy "$i" rmq-namesrv && { echo "$i"; return 0; }; done
  first_with_role namesrv
}

controller_leader() {
  local n; n=$(any_ns)
  mqadmin "$n" "getControllerMetaData -a '${N_HOST[$n]}:$CONTROLLER_PORT'" | awk -F'\t' '/#ControllerLeaderAddress/{print $2}' | tr -d ' \r'
}
controller_ok() { local l; l=$(controller_leader); [ -n "$l" ] && [ "$l" != null ]; }

# sync_state <组名>：输出 "主地址 同步副本数"（向 Controller leader 查询）
sync_state() {
  local n l; n=$(any_ns); l=$(controller_leader)
  [ -n "$l" ] || { echo "- 0"; return 0; }
  mqadmin "$n" "getSyncStateSet -a '$l' -b $1" | awk -F'\t' '
    /#MasterAddr/{m=$2} /#SyncStateSetNums/{s=$2} END{gsub(/ /,"",m); print (m==""?"-":m), (s==""?0:s)}'
}
group_master_ok() { set -- $(sync_state "$1"); [ "$1" != - ] && [ "$1" != null ]; }
group_synced() { local g=$1 want; want=$(group_size "$g"); set -- $(sync_state "$g"); [ "$1" != - ] && [ "${2:-0}" -ge "$want" ]; }

p_up() {
  local i g n
  log "启动 NameServer + Controller"
  for i in $(idx_with_role namesrv); do compose "$i" "up -d namesrv"; done
  for i in $(idx_with_role namesrv); do wait_healthy "$i" rmq-namesrv 300; done
  wait_for 180 "Controller 选主" controller_ok
  ok "Controller 就绪，leader=$(controller_leader)"

  log "启动 broker"
  for i in $(idx_with_role broker); do compose "$i" "up -d broker"; done
  for i in $(idx_with_role broker); do wait_healthy "$i" rmq-broker 300; done
  for g in $(broker_groups); do
    wait_for 300 "broker 组 $g 选主" group_master_ok "$g"
    wait_for 300 "broker 组 $g 副本同步" group_synced "$g"
    ok "broker 组 ${g}：master=$(sync_state "$g" | awk '{print $1}')，$(group_size "$g") 副本同步"
  done

  n=$(any_ns)
  log "创建业务账号 $APP_USER 并授权（全部 Topic 收发、全部消费组）"
  # 已存在时 createUser 报错，随后 updateUser 同步密码；两步都幂等
  mqadmin "$n" "createUser -n '$(namesrv_addr)' -c $CLUSTER_NAME -u $APP_USER -p $APP_PASSWORD -t Normal" >/dev/null
  mqadmin "$n" "updateUser -n '$(namesrv_addr)' -c $CLUSTER_NAME -u $APP_USER -p $APP_PASSWORD" >/dev/null
  mqadmin "$n" "createAcl -n '$(namesrv_addr)' -c $CLUSTER_NAME -s User:$APP_USER -r 'Topic:*,Group:*' -a 'Pub,Sub,Get' -d Allow" >/dev/null
  mqadmin "$n" "listUser -n '$(namesrv_addr)' -c $CLUSTER_NAME" | grep -q "$APP_USER" || die "业务账号创建失败，查看 broker 日志 $DATA_DIR/logs-broker"
  ok "账号与 ACL 已下发到全部 broker"

  if [ "$(count_role grpc)" -gt 0 ]; then
    log "启动 Proxy（gRPC 接入）"
    for i in $(idx_with_role grpc); do compose "$i" "up -d proxy"; done
    for i in $(idx_with_role grpc); do wait_healthy "$i" rmq-proxy 300; done
  fi
  if [ "$(count_role dashboard)" -gt 0 ]; then
    log "启动 dashboard"
    for i in $(idx_with_role dashboard); do compose "$i" "up -d dashboard"; done
  fi
  print_endpoints
}

print_endpoints() {
  local ui="" grpc="" i
  for i in $(idx_with_role dashboard); do ui="$ui http://${N_HOST[$i]}:$DASHBOARD_PORT"; done
  grpc=$(hosts_with_role grpc "$GRPC_PORT" ";")
  cat <<EOF

================ RocketMQ 集群已就绪 ================
NameServer   : $(namesrv_addr)        （4.x/5.x Remoting 客户端）
gRPC Proxy   : ${grpc:-未部署（添加 grpc 角色）}        （5.x gRPC 客户端 endpoints）
集群名       : $CLUSTER_NAME    broker 组：$(broker_groups | tr '\n' ' ')
账号         : ${ADMIN_USER}（超级管理员）/ ${APP_USER}（业务：全部 Topic 收发）  密码见 $(state_file) 或配置文件
               客户端使用 AclClientRPCHook(new SessionCredentials(ak, sk)) 或 5.x SessionCredentialsProvider
可靠性       : Controller 自动切主 + allAckInSyncStateSet=true（同步复制，切主不丢消息）
建 Topic     : ./mq.sh rocketmq ... 或 mqadmin updateTopic -c $CLUSTER_NAME -t <topic> -r 8 -w 8（AUTO_CREATE_TOPIC=${AUTO_CREATE_TOPIC}）
管理界面     : ${ui:-未部署（添加 dashboard 角色）}  账号 $UI_USER
监控         : broker :$METRICS_PORT/metrics，proxy :$PROXY_METRICS_PORT/metrics
=====================================================
EOF
}

p_down() {
  local i
  for i in $(idx_with_role dashboard); do compose "$i" "stop dashboard" || true; done
  for i in $(idx_with_role grpc); do compose "$i" "stop proxy" || true; done
  for i in $(idx_with_role broker); do compose "$i" "stop broker" || true; done
  for i in $(idx_with_role namesrv); do compose "$i" "stop namesrv" || true; done
}

p_restart() {
  local image=$1 i g leader master order
  [ -n "$image" ] && for ((i = 0; i < NODE_COUNT; i++)); do
    has_role "$i" namesrv || has_role "$i" broker || has_role "$i" grpc || continue
    set_remote_image "$i" ROCKETMQ_IMAGE "$image"
  done
  # NameServer/Controller：follower 先，leader 最后
  leader=$(controller_leader); order=""
  for i in $(idx_with_role namesrv); do [ "${N_HOST[$i]}:$CONTROLLER_PORT" = "$leader" ] || order="$order $i"; done
  for i in $(idx_with_role namesrv); do [ "${N_HOST[$i]}:$CONTROLLER_PORT" = "$leader" ] && order="$order $i"; done
  for i in $order; do
    log "重启 NameServer ${N_HOST[$i]}"
    compose "$i" "up -d --force-recreate namesrv"
    wait_healthy "$i" rmq-namesrv 300
    wait_for 180 "Controller 选主" controller_ok
    sleep 5
  done
  # broker：每组先重启从，最后重启主（主下线后 Controller 从 SyncStateSet 选出新主）
  for g in $(broker_groups); do
    group_synced "$g" || die "broker 组 $g 副本未完全同步（$(sync_state "$g")），先处理再滚动重启"
    master=$(sync_state "$g" | awk '{print $1}'); order=""
    for i in $(group_members "$g"); do [ "${N_HOST[$i]}:$BROKER_PORT" = "$master" ] || order="$order $i"; done
    for i in $(group_members "$g"); do [ "${N_HOST[$i]}:$BROKER_PORT" = "$master" ] && order="$order $i"; done
    for i in $order; do
      log "重启 broker ${N_HOST[$i]}（组 ${g}）"
      compose "$i" "up -d --force-recreate broker"
      wait_healthy "$i" rmq-broker 600
      wait_for 900 "broker 组 $g 恢复同步" group_synced "$g"
      ok "${N_HOST[$i]} 已恢复，组 $g master=$(sync_state "$g" | awk '{print $1}')"
    done
  done
  for i in $(idx_with_role grpc); do
    log "重启 Proxy ${N_HOST[$i]}"
    compose "$i" "up -d --force-recreate proxy"
    wait_healthy "$i" rmq-proxy 300
  done
  for i in $(idx_with_role dashboard); do compose "$i" "up -d --force-recreate dashboard"; done
}

p_status() {
  local i st n g
  echo "== 容器 =="
  for ((i = 0; i < NODE_COUNT; i++)); do
    st=$(rsh "$i" "docker ps -a --filter name='^rmq-' --format '{{.Names}}={{.Status}}' | tr '\n' ' '" 2>&1 || echo "SSH 失败")
    printf '  %-16s %s\n' "${N_HOST[$i]}" "$st"
  done
  n=$(any_ns)
  echo "== Controller =="
  mqadmin "$n" "getControllerMetaData -a '${N_HOST[$n]}:$CONTROLLER_PORT'" | sed '/^$/d; s/^/  /' || warn "查询失败"
  echo "== broker 副本组（SyncStateSet） =="
  for g in $(broker_groups); do
    printf '  %-12s master/同步副本数=%s  期望副本=%s\n' "$g" "$(sync_state "$g")" "$(group_size "$g")"
  done
  echo "== clusterList =="
  mqadmin "$n" "clusterList -n '$(namesrv_addr)'" | sed 's/^/  /' || true
}

p_smoke() {
  local keep=0 n topic token sent got k msgs=10
  [ "${1:-}" = "--keep" ] && keep=1
  n=$(first_with_role broker)
  topic="mq_smoke_$(date +%s)"; token="smoke-$(gen_secret 8)"
  log "冒烟测试：创建 ${topic}（每组 4 读写队列）"
  mqadmin "$n" "updateTopic -n '$(namesrv_addr)' -c $CLUSTER_NAME -t $topic -r 4 -w 4" | grep -q success || die "创建 topic 失败"
  sleep 3
  sent=0
  for ((k = 1; k <= msgs; k++)); do
    mqadmin "$n" "sendMessage -n '$(namesrv_addr)' -t $topic -p '$token-$k'" | grep -q SEND_OK && sent=$((sent + 1))
  done
  [ "$sent" = "$msgs" ] || die "发送成功 $sent/$msgs 条（allAckInSyncStateSet 下副本不足会失败，检查 status）"
  ok "发送 $sent 条全部 SEND_OK（已复制到同步副本）"
  got=$(mqadmin "$n" "consumeMessage -n '$(namesrv_addr)' -t $topic -g mq_smoke_g -c 100" | grep -c "BODY: $token-" || true)
  [ "$got" -ge "$msgs" ] || die "读回 $got 条，期望 $msgs"
  ok "读回校验一致：$got 条"
  if [ $keep -eq 0 ]; then
    mqadmin "$n" "deleteTopic -n '$(namesrv_addr)' -c $CLUSTER_NAME -t $topic" >/dev/null || true
    log "已删除测试 topic $topic"
  fi
  ok "冒烟测试通过：认证、Controller 选主、同步复制与读写正常"
}
