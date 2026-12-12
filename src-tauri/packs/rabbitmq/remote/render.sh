#!/usr/bin/env bash
# 在目标节点上以 root 执行：生成这个节点的部署文件到 <BASE_DIR>/.incoming
# （rabbitmq.conf、definitions.json、enabled_plugins、haproxy.cfg、keepalived、docker-compose.yml）。
# 由 Qimen 部署引擎经标准输入调用；参数全部来自环境变量。
# 渲染函数是从原来的 cluster/mq-cluster（products/rabbitmq.sh、lib/proxy.sh、lib/common.sh）里原样摘出来的，
# 只改了注释里的工具名；与原来控制机上的渲染逐字节等价（账号定义文件里的密码哈希除外，见下），
# 见 cluster/tests/pack-rabbitmq-render.sh。
set -euo pipefail

H=$(hostname)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
need() { [ -n "${!1:-}" ] || die "缺少参数 $1"; }
for v in CLUSTER_NAME BASE_DIR DATA_DIR TZ_NAME MEM_SHARE RABBITMQ_IMAGE HAPROXY_IMAGE ADMIN_USER ADMIN_PASSWORD APP_USER APP_PASSWORD \
  MONITOR_USER MONITOR_PASSWORD ERLANG_COOKIE STATS_PASSWORD APP_VHOST AMQP_PORT MGMT_PORT PROM_PORT PROXY_AMQP_PORT PROXY_MGMT_PORT \
  PROXY_STATS_PORT PROXY_TIMEOUT_CLIENT PROXY_TIMEOUT_SERVER PROXY_SERVER_MAXCONN QUORUM_GROUP_SIZE DELIVERY_LIMIT MEM_WATERMARK \
  DISK_FREE_LIMIT MAX_MESSAGE_SIZE QIMEN_NODES QIMEN_NODE_HOST QIMEN_NODE_ROLES; do
  need "$v"
done
: "${VIP:=}" "${VIP_IFACE:=}" "${VIP_ROUTER_ID:=61}" "${VRRP_PASS:=}" "${AMQPS_PORT:=5671}" "${PROXY_AMQPS_PORT:=5671}"
# TLS（AMQPS）：用户自己提供证书，引擎把它们传到 <部署目录>/.certs/{cert,key,ca}/ 下（文件名不变）。
# 选了证书 = 打开 TLS；`certs.sh` 那一步已经检查过它们能用。
# （原脚本是在控制机上给每台节点各签一张证书；现在所有节点用同一张用户给的证书。）
: "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}" "${TLS_VERIFY_PEER:=false}"
TLS_ENABLE=0
if [ -n "$TLS_CERT" ]; then TLS_ENABLE=1; fi
TLS_VERIFY=verify_none TLS_FAIL_NO_CERT=false
case "$TLS_VERIFY_PEER" in yes | y | true | 1) TLS_VERIFY=verify_peer TLS_FAIL_NO_CERT=true ;; esac
# tls_node <主机> <输出目录>：把用户的文件按固定的名字放好（node.crt / node.key / ca.crt）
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
    # 没给 CA 时用证书文件本身：里面的中间证书够服务器把证书链发全，不要求客户端证书时也用不着别的
    if [ -n "$TLS_CA" ]; then cat "$src/ca/$TLS_CA" >"$dest/ca.crt"; else cat "$src/cert/$TLS_CERT" >"$dest/ca.crt"; fi )
}
P_NAME=rabbitmq
P_PREFIX=rabbitmq
P_UID=999                      # 官方镜像内 rabbitmq 用户

# ---- 节点清单（每行「内网IP SSH端口 角色」）----
N_HOST=(); N_ROLES=(); NODE_COUNT=0
while read -r host _ roles _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
$QIMEN_NODES
EOF
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do [ "${N_HOST[$i]}" = "$QIMEN_NODE_HOST" ] && { SELF=$i; break; }; done
[ -n "$SELF" ] || die "本机 ${QIMEN_NODE_HOST} 不在节点清单里"

clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_ipv4() { echo "$1" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'; }
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
idx_with_role() {
  local i out=""
  for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done
  echo "$out"
}
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
first_with_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo "${1:-}"; }
hosts_with_role() {
  local role=$1 port=$2 sep=${3:-,} i out=""
  for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done
  echo "$out"
}
sha256_hex() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s' "$1" | sha256sum | awk '{print $1}'
  else
    printf '%s' "$1" | shasum -a 256 | awk '{print $1}'
  fi
}

# ---------- 账号定义文件 ----------
# RabbitMQ 定义文件里的密码：base64(4 字节盐 + sha256(盐 + 密码))。
# 原来在控制机上用随机盐生成一次、所有节点共用同一份文件。现在每台节点各自渲染，所以盐改成从「节点间 Cookie + 密码」
# 单向派生：每台节点算出来的文件完全一样（definitions.skip_if_unchanged 才有意义），重复渲染也不会变。
# 只用 sha256sum 和 printf，不依赖 openssl。
hex_to_bin() { printf "$(printf '%s' "$1" | sed 's/../\\x&/g')"; }
rabbit_hash() {
  local salt digest
  salt=$(sha256_hex "qimen-rabbit-salt:$ERLANG_COOKIE:$1" | cut -c1-8)
  digest=$({ hex_to_bin "$salt"; printf '%s' "$1"; } | { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; } | awk '{print $1}')
  hex_to_bin "$salt$digest" | base64 | tr -d '\n'
}

render_definitions() {
  local out=$1
  cat >"$out/rabbitmq/definitions.json" <<EOF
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
}

node_name() { echo "rabbit@$1"; }

use_longname() { is_ipv4 "${N_HOST[$(first_with_role rabbit)]}"; }

rabbit_count() { count_role rabbit; }

render_rabbit_conf() {
  local i=$1 out=$2 cores=$3 mem=$4 j k=1
  {
    cat <<EOF
# 由 Qimen 生成：$(node_name "${N_HOST[$i]}")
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
ssl_options.verify = $TLS_VERIFY
ssl_options.fail_if_no_peer_cert = $TLS_FAIL_NO_CERT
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
EOF
      # 内存上限：超了由系统杀掉这个容器（restart: always 会再拉起来），不拖垮整台机器
      if [ "$MEM_LIMIT_MB" -gt 0 ]; then echo "    mem_limit: ${MEM_LIMIT_MB}m"; fi
      cat <<EOF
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

# proxy_render_haproxy <输出目录> <frontend/backend 配置文本>
proxy_render_haproxy() {
  local out=$1 body=$2
  mkdir -p "$out/haproxy"
  cat >"$out/haproxy/haproxy.cfg" <<EOF
# 由 Qimen 生成
global
    maxconn 200000
    nbthread $(clamp "${PROXY_THREADS:-4}" 1 64)
    log stdout format raw local0 info
    stats timeout 30s
    tune.bufsize 32768

defaults
    log global
    mode tcp
    option dontlognull
    option redispatch
    retries 3
    timeout connect 5s
    timeout queue 30s
    timeout client $PROXY_TIMEOUT_CLIENT
    timeout server $PROXY_TIMEOUT_SERVER
    timeout check 3s

$body

# ---------- 状态页与 Prometheus 指标 ----------
frontend stats
    bind *:$PROXY_STATS_PORT
    mode http
    http-request use-service prometheus-exporter if { path /metrics }
    stats enable
    stats uri /stats
    stats refresh 10s
    stats auth admin:$STATS_PASSWORD
EOF
}

# 写在 keepalived.conf 第一行的归属标记。一台机器只有一份 keepalived.conf，
# 节点侧的 remote/vip.sh 据此识别“已被别的集群占用”：不覆盖、不重启、不停止。
keepalived_owner() { echo "mq-cluster/$P_NAME/$CLUSTER_NAME"; }

# keepalived 主备通告口令（最多 8 位）。VRRP 的 PASS 认证在网络上是明文，keepalived.conf 也是 644，
# 所以不能直接截取其他密码的前几位。未配置 VRRP_PASS 时由 STATS_PASSWORD 单向派生：
# 两台 proxy 算出的结果一致，且无法由它反推出密码。
vrrp_pass() {
  if [ -n "$VRRP_PASS" ]; then
    printf '%s' "$VRRP_PASS"
  else
    sha256_hex "vrrp:$P_NAME:$CLUSTER_NAME:$STATS_PASSWORD" | cut -c1-8
  fi
}

# proxy_render_keepalived <下标> <输出目录>
proxy_render_keepalived() {
  local i=$1 out=$2 j peer="" prio=100 first
  [ -n "$VIP" ] || return 0
  first=$(first_with_role proxy)
  for j in $(idx_with_role proxy); do [ "$j" != "$i" ] && peer=${N_HOST[$j]}; done
  [ "$i" = "$first" ] || prio=90
  mkdir -p "$out/keepalived"
  cat >"$out/keepalived/check_haproxy.sh" <<EOF
#!/bin/bash
# HAProxy 状态端口可连通即认为存活
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$PROXY_STATS_PORT' 2>/dev/null
EOF
  cat >"$out/keepalived/keepalived.conf" <<EOF
# managed-by: $(keepalived_owner)
global_defs {
    router_id ${P_NAME}_proxy_${N_HOST[$i]}
    script_user root
    enable_script_security
}

vrrp_script chk_haproxy {
    script "/etc/keepalived/check_haproxy.sh"
    interval 2
    timeout 3
    fall 3
    rise 2
}

vrrp_instance VI_${P_NAME}_${CLUSTER_NAME} {
    state BACKUP
    nopreempt
    interface $VIP_IFACE
    virtual_router_id $VIP_ROUTER_ID
    priority $prio
    advert_int 1
    # 单播通告，兼容禁用组播的云环境
    unicast_src_ip ${N_HOST[$i]}
    unicast_peer {
        $peer
    }
    authentication {
        auth_type PASS
        auth_pass $(vrrp_pass)
    }
    virtual_ipaddress {
        $VIP dev $VIP_IFACE
    }
    track_script {
        chk_haproxy
    }
}
EOF
}

# compose 服务片段
proxy_compose_service() {
  cat <<EOF
  haproxy:
    <<: *common
    image: \${HAPROXY_IMAGE}
    container_name: ${P_PREFIX}-haproxy
    user: root
EOF
  # 入口只转发，给一个固定的小上限（只在设了内存上限时写）
  if [ "$MEM_LIMIT_MB" -gt 0 ]; then echo "    mem_limit: ${PROXY_MEM_LIMIT_MB}m"; fi
  cat <<EOF
    volumes:
      - ./haproxy:/usr/local/etc/haproxy:ro
    healthcheck:
      test: ["CMD-SHELL", "wget -q -O /dev/null http://127.0.0.1:$PROXY_STATS_PORT/metrics"]
      interval: 30s
      timeout: 5s
      retries: 3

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

# 单机集群：几个 RabbitMQ 节点挤在一台服务器上，内存和 CPU 按节点数平分（不然每个都按整台机器算内存告警线）
if [ "${QIMEN_LAYOUT:-}" = local ] && [ "$(rabbit_count)" -gt 1 ]; then
  cores=$((cores / $(rabbit_count))); mem=$((mem / $(rabbit_count)))
  if [ "$cores" -lt 1 ]; then cores=1; fi
fi

# 内存上限（MEM_LIMIT_MB，0 / 没填 = 不限制，生成的东西和没有这个参数时一模一样）：
# 调优按「原来算出来的可用内存」和上限里小的那个算，RabbitMQ 容器再加一个硬上限。
MEM_LIMIT_MB=${MEM_LIMIT_MB:-0}
PROXY_MEM_LIMIT_MB=512
case "$MEM_LIMIT_MB" in '' | *[!0-9]*) die "「内存上限」要填数字（MB），0 = 不限制" ;; esac
if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$MEM_LIMIT_MB" -lt 256 ]; then die "「内存上限」太小（${MEM_LIMIT_MB}MB）：RabbitMQ 至少要 256MB 才起得来。填 0 = 不限制"; fi
avail=$((mem * MEM_SHARE / 100))
limited=0
if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$avail" -gt "$MEM_LIMIT_MB" ]; then avail=$MEM_LIMIT_MB; limited=1; fi

# 仲裁队列副本数不超过节点数
[ "$QUORUM_GROUP_SIZE" -le "$(rabbit_count)" ] || QUORUM_GROUP_SIZE=$(rabbit_count)
[ -z "$VIP" ] || [ -n "$VIP_IFACE" ] || die "启用 VIP 时必须填写 VIP 网卡"

OUT="$BASE_DIR/.incoming"
rm -rf "$OUT"
mkdir -p "$OUT"
# MEM_SHARE：与其他服务混部时，本产品可使用的内存百分比
p_render "$SELF" "$OUT" "$cores" "$avail"
echo "$cores $mem" >"$OUT/.hardware"
log "已生成配置（${cores} 核 / $((mem / 1024)) GB，可用 ${MEM_SHARE}%），暂存在 $OUT"
if [ "$MEM_LIMIT_MB" -gt 0 ]; then
  if [ "$limited" = 1 ]; then
    log "内存上限 ${MEM_LIMIT_MB}MB：内存告警线按它算（${MEM_WATERMARK}% = $((avail * MEM_WATERMARK / 100))MB），容器超过 ${MEM_LIMIT_MB}MB 会被系统杀掉重启"
  else
    log "内存上限 ${MEM_LIMIT_MB}MB 比这个节点本来可用的（${avail}MB）还大：内存告警线不变，容器的硬上限仍是 ${MEM_LIMIT_MB}MB"
  fi
fi
