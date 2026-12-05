#!/usr/bin/env bash
# RabbitMQ 4.x：classic_config 自动组建集群 + 仲裁队列（Raft 多副本）+ HAProxy/keepalived VIP 统一入口
# 清单列：主机  SSH端口  角色(rabbit,proxy)
#   rabbit：集群节点，奇数且 ≥3（仲裁队列多数派存活即可读写，3 节点容忍 1 台、5 节点容忍 2 台宕机）
#   proxy ：HAProxy 入口，2 台 + VIP 主备漂移；客户端只连 VIP，节点故障自动摘除
# 节点名：主机写 IP 时使用 Erlang 长名 rabbit@<IP>，不依赖 DNS；写主机名时各节点需能互相解析

P_NAME=rabbitmq
P_PREFIX=rabbitmq
P_ROLES="rabbit proxy"
P_UID=999                      # 官方镜像内 rabbitmq 用户
P_SECRETS="ADMIN_PASSWORD APP_PASSWORD MONITOR_PASSWORD ERLANG_COOKIE"
P_IMAGE_VAR=RABBITMQ_IMAGE
P_MIN_MEM_MB=3800

p_defaults() {
  : "${RABBITMQ_IMAGE:=rabbitmq:4.1-management}"
  : "${HAPROXY_IMAGE:=haproxy:2.8-alpine}"
  : "${AMQP_PORT:=5672}" "${AMQPS_PORT:=5671}" "${MGMT_PORT:=15672}" "${PROM_PORT:=15692}"
  : "${PROXY_AMQP_PORT:=5672}" "${PROXY_AMQPS_PORT:=5671}" "${PROXY_MGMT_PORT:=15672}" "${PROXY_STATS_PORT:=8405}"
  : "${PROXY_TIMEOUT_CLIENT:=3h}" "${PROXY_TIMEOUT_SERVER:=3h}" "${PROXY_THREADS:=4}" "${PROXY_SERVER_MAXCONN:=20000}"
  : "${ADMIN_USER:=admin}" "${ADMIN_PASSWORD:=}" "${APP_USER:=app}" "${APP_PASSWORD:=}"
  : "${MONITOR_USER:=monitor}" "${MONITOR_PASSWORD:=}" "${ERLANG_COOKIE:=}" "${STATS_PASSWORD:=}"
  : "${APP_VHOST:=/}" "${MEM_WATERMARK:=60}" "${DISK_FREE_LIMIT:=5GB}"
  : "${QUORUM_GROUP_SIZE:=3}" "${DELIVERY_LIMIT:=20}" "${MAX_MESSAGE_SIZE:=16777216}"
}

node_name() { echo "rabbit@$1"; }
use_longname() { is_ipv4 "${N_HOST[$(first_with_role rabbit)]}"; }
rabbit_count() { count_role rabbit; }

p_validate() {
  local i rc ip=0 name=0
  rc=$(rabbit_count)
  [ "$rc" -ge 1 ] || die "至少需要 1 个 rabbit 节点"
  [ $((rc % 2)) -eq 1 ] || die "rabbit 节点数必须为奇数（当前 ${rc}），偶数节点在网络分区时 pause_minority 会使全部节点暂停"
  [ "$rc" -ge 3 ] || warn "只有 $rc 个 rabbit 节点，仲裁队列不具备高可用，生产建议 3 或 5 个"
  for i in $(idx_with_role rabbit); do
    if is_ipv4 "${N_HOST[$i]}"; then ip=1; else name=1; fi
    if has_role "$i" proxy; then
      for p in "$PROXY_AMQP_PORT:$AMQP_PORT" "$PROXY_MGMT_PORT:$MGMT_PORT" "$PROXY_AMQPS_PORT:$AMQPS_PORT"; do
        [ "${p%:*}" != "${p#*:}" ] || die "${N_HOST[$i]} 同时是 rabbit 和 proxy，PROXY_*_PORT 不能与节点端口相同（${p%:*}）"
      done
    fi
  done
  [ $((ip + name)) -le 1 ] || die "rabbit 节点要么全部写 IP，要么全部写主机名（Erlang 长短名不能混用）"
  validate_proxy
  is_uint "$MEM_WATERMARK" && [ "$MEM_WATERMARK" -ge 20 ] && [ "$MEM_WATERMARK" -le 80 ] || die "MEM_WATERMARK 需为 20~80"
  [ "$QUORUM_GROUP_SIZE" -le "$rc" ] || QUORUM_GROUP_SIZE=$rc
  case "$APP_VHOST" in *[\"\'\ ]*) die "APP_VHOST 不能包含引号或空格" ;; esac
  return 0
}

p_node_desc() { has_role "$1" rabbit && echo "$(node_name "${N_HOST[$1]}")"; return 0; }

p_ports() {
  local i=$1 p=""
  if has_role "$i" rabbit; then
    # 4369 epmd、25672 节点间通信、35672-35682 CLI 工具
    p="$p $AMQP_PORT $MGMT_PORT $PROM_PORT 4369 $((AMQP_PORT + 20000)) 35672-35682"
    [ "$TLS_ENABLE" = 1 ] && p="$p $AMQPS_PORT"
  fi
  if has_role "$i" proxy; then
    p="$p $PROXY_AMQP_PORT $PROXY_MGMT_PORT $PROXY_STATS_PORT"
    [ "$TLS_ENABLE" = 1 ] && p="$p $PROXY_AMQPS_PORT"
  fi
  echo "$p" | tr ' ' '\n' | sort -nu | tr '\n' ' '
}

p_dirs() { has_role "$1" rabbit && echo "$DATA_DIR/data:$P_UID"; return 0; }

p_dir_owner() { case $1 in rabbitmq) echo "$P_UID" ;; *) echo 0 ;; esac; }

p_render_prepare() { :; }

# RabbitMQ 定义文件中的密码：base64(4 字节盐 + sha256(盐 + 密码))
rabbit_hash() {
  local t; t=$(mktemp -d)
  openssl rand 4 >"$t/salt"
  { cat "$t/salt"; printf '%s' "$1"; } | openssl dgst -sha256 -binary >"$t/h"
  cat "$t/salt" "$t/h" | base64 | tr -d '\n'
  rm -rf "$t"
}

render_definitions() {
  local out=$1
  # 哈希每次 render 都会变化（随机盐），已有则复用，避免每次重启重新导入
  local f="$BUILD/definitions.json" key
  key=$(sha256_str "$ADMIN_USER:$ADMIN_PASSWORD:$APP_USER:$APP_PASSWORD:$MONITOR_USER:$MONITOR_PASSWORD:$APP_VHOST:$QUORUM_GROUP_SIZE:$DELIVERY_LIMIT")
  if [ ! -f "$f" ] || [ "$(state_get DEFINITIONS_KEY)" != "$key" ]; then
    cat >"$f" <<EOF
{
  "rabbit_version": "4.1",
  "users": [
    { "name": "$ADMIN_USER", "password_hash": "$(rabbit_hash "$ADMIN_PASSWORD")", "hashing_algorithm": "rabbit_password_hashing_sha256", "tags": ["administrator"] },
    { "name": "$APP_USER", "password_hash": "$(rabbit_hash "$APP_PASSWORD")", "hashing_algorithm": "rabbit_password_hashing_sha256", "tags": ["management"] },
    { "name": "$MONITOR_USER", "password_hash": "$(rabbit_hash "$MONITOR_PASSWORD")", "hashing_algorithm": "rabbit_password_hashing_sha256", "tags": ["monitoring"] }
  ],
  "vhosts": [
    { "name": "/", "default_queue_type": "quorum", "metadata": { "default_queue_type": "quorum", "description": "default", "tags": [] } }$( [ "$APP_VHOST" != / ] && printf ',\n    { "name": "%s", "default_queue_type": "quorum", "metadata": { "default_queue_type": "quorum", "description": "app", "tags": [] } }' "$APP_VHOST")
  ],
  "permissions": [
    { "user": "$ADMIN_USER", "vhost": "/", "configure": ".*", "write": ".*", "read": ".*" },
$( [ "$APP_VHOST" != / ] && printf '    { "user": "%s", "vhost": "%s", "configure": ".*", "write": ".*", "read": ".*" },' "$ADMIN_USER" "$APP_VHOST")
    { "user": "$APP_USER", "vhost": "$APP_VHOST", "configure": ".*", "write": ".*", "read": ".*" },
    { "user": "$MONITOR_USER", "vhost": "/", "configure": "^\$", "write": "^\$", "read": ".*" }
  ],
  "policies": [
    { "vhost": "$APP_VHOST", "name": "quorum-defaults", "pattern": ".*", "apply-to": "quorum_queues", "priority": 0,
      "definition": { "delivery-limit": $DELIVERY_LIMIT, "target-group-size": $QUORUM_GROUP_SIZE } }
  ],
  "parameters": [],
  "global_parameters": [ { "name": "cluster_name", "value": "$CLUSTER_NAME" } ],
  "queues": [], "exchanges": [], "bindings": []
}
EOF
    state_set DEFINITIONS_KEY "$key"
  fi
  cp "$f" "$out/rabbitmq/definitions.json"
}

sha256_str() {
  if command -v sha256sum >/dev/null 2>&1; then printf '%s' "$1" | sha256sum | awk '{print $1}'
  else printf '%s' "$1" | shasum -a 256 | awk '{print $1}'; fi
}

render_rabbit_conf() {
  local i=$1 out=$2 cores=$3 mem=$4 j k=1
  {
    cat <<EOF
# 由 mq.sh 生成：$(node_name "${N_HOST[$i]}")
cluster_name = $CLUSTER_NAME

## ---------- 集群组建（静态节点列表，首次启动自动组成集群） ----------
cluster_formation.peer_discovery_backend = classic_config
EOF
    for j in $(idx_with_role rabbit); do
      echo "cluster_formation.classic_config.nodes.$k = $(node_name "${N_HOST[$j]}")"; k=$((k + 1))
    done
    cat <<EOF
# 网络分区时少数派暂停，避免脑裂（节点数需为奇数）
cluster_partition_handling = pause_minority

## ---------- 高可用：默认仲裁队列，副本数 ${QUORUM_GROUP_SIZE}，leader 均衡分布 ----------
default_queue_type = quorum
queue_leader_locator = balanced
quorum_queue.continuous_membership_reconciliation.enabled = true
quorum_queue.continuous_membership_reconciliation.target_group_size = $QUORUM_GROUP_SIZE
quorum_queue.continuous_membership_reconciliation.auto_remove = false

## ---------- 账号：定义文件导入，内容不变时跳过 ----------
definitions.import_backend = local_filesystem
definitions.local.path = /etc/rabbitmq/definitions.json
definitions.skip_if_unchanged = true
loopback_users = none

## ---------- 连接与并发（${cores}核） ----------
listeners.tcp.default = $AMQP_PORT
num_acceptors.tcp = $(clamp "$cores" 10 64)
tcp_listen_options.backlog = 4096
tcp_listen_options.nodelay = true
tcp_listen_options.keepalive = true
tcp_listen_options.exit_on_close = false
heartbeat = 60
channel_max = 2047
handshake_timeout = 20000
max_message_size = $MAX_MESSAGE_SIZE

## ---------- 资源告警：内存 ${MEM_WATERMARK}%（本机可用 ${mem}MB），磁盘剩余 $DISK_FREE_LIMIT ----------
vm_memory_high_watermark.absolute = $((mem * MEM_WATERMARK / 100))MB
disk_free_limit.absolute = $DISK_FREE_LIMIT

## ---------- 管理与监控 ----------
management.tcp.port = $MGMT_PORT
# 高并发下降低统计采集开销
collect_statistics_interval = 10000
management.rates_mode = basic
prometheus.tcp.port = $PROM_PORT
prometheus.return_per_object_metrics = false

log.console = true
log.console.level = info
log.file = false
EOF
    if [ "$TLS_ENABLE" = 1 ]; then
      cat <<EOF

## ---------- TLS（AMQPS ${AMQPS_PORT}） ----------
listeners.ssl.default = $AMQPS_PORT
num_acceptors.ssl = $(clamp "$cores" 10 64)
ssl_options.cacertfile = /etc/rabbitmq/mq/tls/ca.crt
ssl_options.certfile = /etc/rabbitmq/mq/tls/node.crt
ssl_options.keyfile = /etc/rabbitmq/mq/tls/node.key
ssl_options.verify = verify_none
ssl_options.fail_if_no_peer_cert = false
ssl_options.versions.1 = tlsv1.3
ssl_options.versions.2 = tlsv1.2
EOF
    fi
  } >"$out/rabbitmq/rabbitmq.conf"
  echo '[rabbitmq_management,rabbitmq_prometheus].' >"$out/rabbitmq/enabled_plugins"
}

render_haproxy_rabbit() {
  local out=$1 j auth servers="" servers_tls="" servers_mgmt=""
  auth=$(printf '%s:%s' "$MONITOR_USER" "$MONITOR_PASSWORD" | base64 | tr -d '\n')
  for j in $(idx_with_role rabbit); do
    local h=${N_HOST[$j]} n="r$((j + 1))"
    servers="$servers    server $n $h:$AMQP_PORT check port $MGMT_PORT inter 3s fall 3 rise 2 maxconn $PROXY_SERVER_MAXCONN on-marked-down shutdown-sessions
"
    servers_tls="$servers_tls    server $n $h:$AMQPS_PORT check port $MGMT_PORT inter 3s fall 3 rise 2 maxconn $PROXY_SERVER_MAXCONN on-marked-down shutdown-sessions
"
    servers_mgmt="$servers_mgmt    server $n $h:$MGMT_PORT check inter 3s fall 3 rise 2
"
  done
  # 健康检查：节点无内存/磁盘告警才接收新连接（告警节点会阻塞发布者）
  local chk="    option httpchk
    http-check send meth GET uri /api/health/checks/local-alarms hdr Authorization \"Basic $auth\"
    http-check expect status 200"
  local body="# ---------- AMQP ----------
frontend amqp
    bind *:$PROXY_AMQP_PORT
    mode tcp
    option tcplog
    option clitcpka
    default_backend amqp_nodes

backend amqp_nodes
    mode tcp
    balance leastconn
    option srvtcpka
$chk
${servers}"
  if [ "$TLS_ENABLE" = 1 ]; then
    body="$body
# ---------- AMQPS（TLS 透传到节点） ----------
frontend amqps
    bind *:$PROXY_AMQPS_PORT
    mode tcp
    option tcplog
    option clitcpka
    default_backend amqps_nodes

backend amqps_nodes
    mode tcp
    balance leastconn
    option srvtcpka
$chk
${servers_tls}"
  fi
  body="$body
# ---------- 管理界面 / HTTP API ----------
frontend mgmt
    bind *:$PROXY_MGMT_PORT
    mode http
    option httplog
    option forwardfor
    timeout client 60s
    default_backend mgmt_nodes

backend mgmt_nodes
    mode http
    balance roundrobin
    timeout server 60s
$chk
${servers_mgmt}"
  proxy_render_haproxy "$out" "$body"
}

p_render() {
  local i=$1 out=$2 cores=$3 mem=$4
  cat >"$out/.env" <<EOF
RABBITMQ_IMAGE=$RABBITMQ_IMAGE
HAPROXY_IMAGE=$HAPROXY_IMAGE
DATA_DIR=$DATA_DIR
EOF
  if has_role "$i" rabbit; then
    mkdir -p "$out/rabbitmq"
    render_rabbit_conf "$i" "$out" "$cores" "$mem"
    render_definitions "$out"
    tls_node "${N_HOST[$i]}" "$out/rabbitmq/tls"
  fi
  if has_role "$i" proxy; then
    PROXY_THREADS=$(clamp "$cores" 1 16)
    render_haproxy_rabbit "$out"
    proxy_render_keepalived "$i" "$out"
  fi
  {
    compose_header "$P_NAME-$CLUSTER_NAME"
    if has_role "$i" rabbit; then
      local longname=false
      use_longname && longname=true
      cat <<EOF
  rabbitmq:
    <<: *common
    image: \${RABBITMQ_IMAGE}
    container_name: rabbitmq
    environment:
      TZ: "$TZ_NAME"
      RABBITMQ_NODENAME: "$(node_name "${N_HOST[$i]}")"
      RABBITMQ_USE_LONGNAME: "$longname"
      RABBITMQ_DIST_PORT: "$((AMQP_PORT + 20000))"
      # 节点间分发缓冲 128MB：仲裁队列高吞吐复制时避免 busy_dist_port
      RABBITMQ_DISTRIBUTION_BUFFER_SIZE: "128000"
      # 进程上限提高；关闭调度器忙等，降低空闲 CPU 占用
      RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS: "+P 2000000 +sbwt none +sbwtdcpu none +sbwtdio none"
    volumes:
      - ./rabbitmq/rabbitmq.conf:/etc/rabbitmq/conf.d/90-mq-cluster.conf:ro
      - ./rabbitmq/enabled_plugins:/etc/rabbitmq/enabled_plugins:ro
      - ./rabbitmq/definitions.json:/etc/rabbitmq/definitions.json:ro
      - ./rabbitmq:/etc/rabbitmq/mq:ro
      - \${DATA_DIR}/data:/var/lib/rabbitmq
    stop_grace_period: 3m
    healthcheck:
      test: ["CMD", "rabbitmq-diagnostics", "-q", "check_port_connectivity"]
      interval: 15s
      timeout: 15s
      retries: 6
      start_period: 120s

EOF
    fi
    if has_role "$i" proxy; then proxy_compose_service; fi
  } >"$out/docker-compose.yml"
}

# Erlang cookie 必须在全部节点一致；经 stdin 写入数据目录，不出现在命令行
p_post_push() {
  local i=$1 f="$DATA_DIR/data/.erlang.cookie"
  has_role "$i" rabbit || return 0
  # 空 cookie 写下去，RabbitMQ 重启后直接起不来（Too short cookie string），宁可在这里停下
  [ -n "$ERLANG_COOKIE" ] || die "ERLANG_COOKIE 为空，拒绝向 ${N_HOST[$i]} 下发空的 Erlang cookie（先执行 render）"
  printf '%s' "$ERLANG_COOKIE" | rstdin "$i" "bash -c 'mkdir -p $DATA_DIR/data; umask 077; cat > $f.tmp && chown $P_UID:$P_UID $f.tmp && chmod 400 $f.tmp && mv -f $f.tmp $f'"
}

# ---------- 运维命令 ----------
rctl() { local i=$1; shift; dexec "$i" rabbitmq "$*"; }

running_nodes() {
  rctl "$1" "rabbitmq-diagnostics -q cluster_status --formatter json" 2>/dev/null \
    | grep -o '"running_nodes":\[[^]]*\]' | grep -o 'rabbit@' | wc -l | tr -d ' '
}
cluster_full() { [ "$(running_nodes "$1")" = "$(rabbit_count)" ]; }
any_rabbit() {
  local i
  for i in $(idx_with_role rabbit); do container_healthy "$i" rabbitmq && { echo "$i"; return 0; }; done
  first_with_role rabbit
}

p_up() {
  local i first
  log "启动 RabbitMQ 节点（classic_config 自动组建集群）"
  for i in $(idx_with_role rabbit); do compose "$i" "up -d rabbitmq"; done
  for i in $(idx_with_role rabbit); do wait_healthy "$i" rabbitmq 300; done
  first=$(first_with_role rabbit)
  wait_for 300 "集群成员全部在线" cluster_full "$first"
  ok "集群已组建：$(rabbit_count) 个节点在线"
  # 启用全部特性开关（新集群直接生效；升级后同样需要）
  rctl "$first" "rabbitmqctl -q enable_feature_flag all" >/dev/null || warn "启用 feature flags 失败，可稍后手动执行"
  rctl "$first" "rabbitmqctl -q delete_user guest" >/dev/null 2>&1 || true
  rctl "$first" "rabbitmqctl -q list_users" | grep -q "^$APP_USER" || die "业务账号未导入，检查 definitions.json 与节点日志（docker logs rabbitmq）"
  ok "账号已导入：${ADMIN_USER}（管理员）/ ${APP_USER}（业务）/ ${MONITOR_USER}（监控）"
  proxy_start_all
  print_endpoints
}

print_endpoints() {
  local entry nodes vhost
  entry=$(proxy_entry_host)
  nodes=$(hosts_with_role rabbit "$AMQP_PORT")
  vhost=$APP_VHOST; [ "$vhost" = / ] && vhost=%2F
  cat <<EOF

================ RabbitMQ 集群已就绪 ================
EOF
  if [ -n "$entry" ]; then
    echo "AMQP 入口   : amqp://$APP_USER:<密码>@$entry:$PROXY_AMQP_PORT/$vhost$( [ "$TLS_ENABLE" = 1 ] && echo "    AMQPS: $entry:$PROXY_AMQPS_PORT")"
    echo "管理界面    : http://$entry:$PROXY_MGMT_PORT   HAProxy 状态 http://$entry:$PROXY_STATS_PORT/stats"
  else
    echo "AMQP 节点   : ${nodes}（客户端配置全部地址）"
  fi
  cat <<EOF
账号        : ${ADMIN_USER}（管理员）/ ${APP_USER}（业务，vhost ${APP_VHOST}）/ ${MONITOR_USER}（监控）  密码见 $(state_file) 或配置文件
队列        : 默认仲裁队列（$QUORUM_GROUP_SIZE 副本，多数派确认），生产者开启 publisher confirms，消费者手动 ack + prefetch(100~500)
监控        : 各节点 :$PROM_PORT/metrics（Prometheus）
=====================================================
EOF
}

p_down() {
  proxy_stop_all
  local i
  for i in $(idx_with_role rabbit); do compose "$i" "stop rabbitmq" || true; done
}

p_restart() {
  local image=$1 i first
  first=$(first_with_role rabbit)
  cluster_full "$first" || die "集群当前不是全部节点在线，先处理再滚动重启"
  for i in $(idx_with_role rabbit); do
    log "重启 $(node_name "${N_HOST[$i]}")"
    # 确保停掉该节点后每个仲裁队列仍保有多数派
    rctl "$i" "rabbitmq-upgrade -q --timeout 300 await_online_quorum_plus_one" >/dev/null \
      || die "${N_HOST[$i]} 停机会导致部分仲裁队列失去多数派，已中止（rabbitmq-queues check_if_node_is_quorum_critical 查看）"
    # 维护模式：转移队列 leader、断开客户端连接，客户端经 HAProxy 自动重连到其他节点
    rctl "$i" "rabbitmq-upgrade -q drain" >/dev/null || warn "drain 失败，继续重启"
    [ -n "$image" ] && set_remote_image "$i" RABBITMQ_IMAGE "$image"
    compose "$i" "up -d --force-recreate rabbitmq"
    wait_healthy "$i" rabbitmq 600
    rctl "$i" "rabbitmq-upgrade -q revive" >/dev/null 2>&1 || true
    wait_for 300 "集群成员全部在线" cluster_full "$i"
    ok "${N_HOST[$i]} 已恢复"
    sleep 10
  done
  [ -n "$image" ] && { rctl "$first" "rabbitmqctl -q enable_feature_flag all" >/dev/null || warn "启用 feature flags 失败"; }
  # 重新均衡仲裁队列 leader
  rctl "$first" "rabbitmq-queues -q rebalance quorum" >/dev/null || true
  proxy_restart_all
}

p_status() {
  local i st n
  echo "== 容器 =="
  for ((i = 0; i < NODE_COUNT; i++)); do
    st=$(rsh "$i" "docker ps -a --filter name='^rabbitmq' --filter name='^rabbitmq-haproxy' --format '{{.Names}}={{.Status}}' | tr '\n' ' '" 2>&1 || echo "SSH 失败")
    [ -n "$VIP" ] && has_role "$i" proxy && st="$st $(rsh "$i" "ip -o addr | grep -qw $VIP && echo '[持有VIP]'" 2>/dev/null || true)"
    printf '  %-16s %s\n' "${N_HOST[$i]}" "$st"
  done
  n=$(any_rabbit)
  echo "== 集群状态（经 ${N_HOST[$n]}） =="
  rctl "$n" "rabbitmq-diagnostics -q cluster_status" | sed -n '/^Disk Nodes/,/^Feature flags/p' | grep -v '^Feature' | sed 's/^/  /' || warn "查询失败"
  echo "== 告警 =="
  for i in $(idx_with_role rabbit); do
    printf '  %-16s %s\n' "${N_HOST[$i]}" "$(rctl "$i" "rabbitmq-diagnostics -q check_local_alarms" 2>&1 | tail -1 || true)"
  done
  echo "== 副本不足的仲裁队列（在线成员 < ${QUORUM_GROUP_SIZE}） =="
  rctl "$n" "rabbitmqctl -q list_queues -p '$APP_VHOST' name type members online --no-table-headers" 2>/dev/null \
    | awk -F'\t' -v want="$QUORUM_GROUP_SIZE" '$2 == "quorum" { m = gsub(/rabbit@/, "", $3); o = gsub(/rabbit@/, "", $4); if (o < m || m < want) printf "  %s 成员=%d 在线=%d\n", $1, m, o }' | head -20
  echo "（无输出表示正常）"
}

p_smoke() {
  local keep=0 n host port q msgs=50 got vh token k api
  [ "${1:-}" = "--keep" ] && keep=1
  n=$(any_rabbit)
  host=$(proxy_entry_host); port=$PROXY_MGMT_PORT
  [ -n "$host" ] || { host=${N_HOST[$n]}; port=$MGMT_PORT; }
  vh=$APP_VHOST; [ "$vh" = / ] && vh=%2F
  q="mq_smoke_$(date +%s)"; token="smoke-$(gen_secret 8)"
  api="http://$host:$port/api"
  log "冒烟测试（经 $host:${port}，账号 ${APP_USER}）：声明仲裁队列 $q"
  # 在 rabbit 节点宿主机上用 curl 调用 HTTP API（凭据经 stdin 传入）
  local script
  script=$(cat <<EOF
set -e
U="\$(cat)"
# 账号密码经 curl 的配置（-K -，从 stdin 读）传入，不放在命令行上，避免出现在节点的进程列表里
c() { printf 'user = "%s"\n' "\$U" | curl -fsS -K - -H 'content-type: application/json' "\$@"; }
c -X PUT "$api/queues/$vh/$q" -d '{"durable":true,"arguments":{"x-queue-type":"quorum"}}' >/dev/null
for k in \$(seq 1 $msgs); do
  c -X POST "$api/exchanges/$vh/amq.default/publish" \
    -d "{\"properties\":{\"delivery_mode\":2},\"routing_key\":\"$q\",\"payload\":\"$token-\$k\",\"payload_encoding\":\"string\"}" | grep -q '"routed":true'
done
sleep 2
c -X POST "$api/queues/$vh/$q/get" -d '{"count":$((msgs * 2)),"ackmode":"ack_requeue_false","encoding":"auto"}' | grep -o "$token-[0-9]*" | sort -u | wc -l
EOF
)
  got=$(printf '%s:%s' "$APP_USER" "$APP_PASSWORD" | rstdin "$n" "bash -c $(printf '%q' "$script")") || die "HTTP API 调用失败（检查 $host:$port 与账号权限）"
  got=$(echo "$got" | tail -1 | tr -d ' ')
  [ "$got" = "$msgs" ] || die "读回 $got 条，期望 $msgs"
  ok "发布 $msgs 条（全部 routed）并读回一致"
  rctl "$n" "rabbitmq-queues -q quorum_status '$q' --vhost '$APP_VHOST'" | sed 's/^/  /' | head -10
  if [ $keep -eq 0 ]; then
    rctl "$n" "rabbitmqctl -q delete_queue '$q' --vhost '$APP_VHOST'" >/dev/null || true
    log "已删除测试队列 $q"
  fi
  ok "冒烟测试通过：入口、认证、仲裁队列多副本读写正常"
}
