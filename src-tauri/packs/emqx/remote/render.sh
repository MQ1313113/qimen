#!/usr/bin/env bash
# 在目标节点上以 root 执行：生成这个节点的部署文件到 <BASE_DIR>/.incoming
# （emqx.conf、api_keys.txt、haproxy.cfg、keepalived、docker-compose.yml）。
# 由 Qimen 部署引擎经标准输入调用；参数全部来自环境变量。
# 与原来控制机上的渲染（cluster/emqx-cluster/lib/render.sh + tune.sh）逐字节等价，见 cluster/tests/pack-emqx-render.sh。
#
# 和 ClickHouse 不一样的地方：HAProxy 的连接上限、端口池大小取决于**所有** EMQX 节点的容量，
# 所以渲染前要有一步「采集硬件」（remote/hw.sh），引擎把各节点的结果放在 QIMEN_COLLECT_HW 里：
#   每行「内网IP 核数 内存MB」
# 其余依赖：QIMEN_NODES（每行「内网IP SSH端口 角色 类型」）、QIMEN_NODE_HOST、QIMEN_NODE_ROLES，以及清单里的全部参数。
set -euo pipefail

H=$(hostname)
log() { echo "[$H] $*"; }
die() { echo "[$H] $*" >&2; exit 1; }
need() { [ -n "${!1:-}" ] || die "缺少参数 $1"; }

for v in CLUSTER_NAME BASE_DIR DATA_DIR EMQX_IMAGE HAPROXY_IMAGE DASHBOARD_PASSWORD ERLANG_COOKIE HAPROXY_STATS_PASSWORD \
  API_KEY API_SECRET MQTT_PORT WS_PORT DASHBOARD_PORT LB_STATS_PORT DIST_PORT RPC_PORT UPSTREAM_PORT_BASE \
  LB_IDLE_TIMEOUT MAX_PACKET_SIZE SESSION_EXPIRY MAX_MQUEUE_LEN MAX_INFLIGHT QIMEN_NODES QIMEN_NODE_HOST QIMEN_NODE_ROLES QIMEN_COLLECT_HW; do
  need "$v"
done
: "${EMQX_LICENSE:=}" "${ALLOW_CIDR:=}" "${ALLOW_ANONYMOUS:=false}" "${ENABLE_WS:=true}" "${DIRECT_LISTENER:=true}"
: "${VIP:=}" "${VIP_IFACE:=}" "${VIP_ROUTER_ID:=52}" "${VRRP_PASS:=}" "${UPSTREAM_POOL_SIZE:=}"
: "${MAX_CONN_PER_NODE:=}" "${CONN_RATE_PER_NODE:=}" "${MQTTS_PORT:=8883}" "${WSS_PORT:=8084}"
# TLS 接入（8883 / 8084）：用户自己提供证书，引擎把它们传到 <部署目录>/.certs/{cert,key,ca}/ 下（文件名不变）。
# 选了证书 = 打开 TLS；`certs.sh` 那一步已经检查过它们能用
: "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}" "${TLS_VERIFY_PEER:=false}"

# ---------- 节点清单 ----------
N_IP=(); N_ROLES=(); N_TYPE=(); NODE_COUNT=0
while IFS= read -r line; do
  # shellcheck disable=SC2086
  set -- $line
  [ $# -eq 0 ] && continue
  [ $# -eq 4 ] || die "节点清单格式错误（需 4 列）：$line"
  N_IP[NODE_COUNT]=$1; N_ROLES[NODE_COUNT]=$3
  # 类型没填按 core（开源版所有 emqx 节点都是 core）
  if [ "$4" = - ]; then N_TYPE[NODE_COUNT]=core; else N_TYPE[NODE_COUNT]=$4; fi
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
$QIMEN_NODES
EOF
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"

SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do
  [ "${N_IP[$i]}" = "$QIMEN_NODE_HOST" ] && { SELF=$i; break; }
done
[ -n "$SELF" ] || die "本机 ${QIMEN_NODE_HOST} 不在节点清单里"

has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
idx_with_role() {
  local i out=""
  for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done
  echo "$out"
}
idx_with_type() {
  local i out=""
  for i in $(idx_with_role emqx); do [ "${N_TYPE[$i]}" = "$1" ] && out="$out $i"; done
  echo "$out"
}
count_words() { echo $#; }
count_role() { # shellcheck disable=SC2046
  count_words $(idx_with_role "$1"); }
is_yes() { case "$1" in yes|y|true|1) return 0 ;; esac; return 1; }
tls_enabled() { [ -n "$TLS_CERT" ]; }

# ---------- 各节点的硬件（采集步骤给的） ----------
HW_C=(); HW_M=()
for ((i = 0; i < NODE_COUNT; i++)); do
  hw=$(printf '%s\n' "$QIMEN_COLLECT_HW" | awk -v ip="${N_IP[$i]}" '$1 == ip { print $2, $3; exit }')
  # shellcheck disable=SC2086
  set -- $hw
  [ $# -eq 2 ] || die "没有拿到 ${N_IP[$i]} 的硬件信息（采集硬件那一步没有覆盖到它？）"
  case "$1$2" in *[!0-9]*) die "${N_IP[$i]} 的硬件信息不是数字：$hw" ;; esac
  HW_C[i]=$1; HW_M[i]=$2
done

# ---------- 内存上限 ----------
# MEM_LIMIT_MB（0 / 没填 = 不限制，生成的东西和没有这个参数时一模一样）：
#   EMQX：连接上限按「本机内存」和上限里小的那个算，容器再加一个硬上限（超了由系统杀掉重启，不拖垮整台机器）。
#   HAProxy：每条客户端连接都从它过，给得太小会把整个集群的连接数卡住，所以它的上限和 EMQX 的一样（不低于 512MB），
#            最大并发也按这个上限算。
MEM_LIMIT_MB=${MEM_LIMIT_MB:-0}
case "$MEM_LIMIT_MB" in '' | *[!0-9]*) die "「内存上限」要填数字（MB），0 = 不限制" ;; esac
if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$MEM_LIMIT_MB" -lt 512 ]; then die "「内存上限」太小（${MEM_LIMIT_MB}MB）：EMQX 至少要 512MB 才跑得稳。填 0 = 不限制"; fi
LB_MEM_LIMIT_MB=$MEM_LIMIT_MB
if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$LB_MEM_LIMIT_MB" -lt 512 ]; then LB_MEM_LIMIT_MB=512; fi
# emqx_mem / lb_mem <节点序号>：调优时这个节点按多少内存算
emqx_mem() { if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "${HW_M[$1]}" -gt "$MEM_LIMIT_MB" ]; then echo "$MEM_LIMIT_MB"; else echo "${HW_M[$1]}"; fi; }
lb_mem() { if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "${HW_M[$1]}" -gt "$LB_MEM_LIMIT_MB" ]; then echo "$LB_MEM_LIMIT_MB"; else echo "${HW_M[$1]}"; fi; }

# ---------- 调优（原 lib/tune.sh） ----------
# 容量模型（EMQX 5，小报文，内核 tcp_rmem/wmem 默认值已调到 4KB）：
#   每条空闲连接约 28KB（会话进程 + 内核收发缓冲 + 驱动缓冲），每核约 6 万连接。
#   取内存和 CPU 两者的较小值。消息吞吐高、离线消息多时需要按压测结果下调。
KB_PER_CONN=28
CONN_PER_CORE=62500
# HAProxy 每条代理连接（客户端 + 后端两个 socket，空闲时缓冲按需分配）按 12KB 计
LB_KB_PER_CONN=12
# HAProxy 单个源 IP 到同一后端 IP:端口最多约 6.4 万个源端口，按 5 万计算端口池大小
CONN_PER_UPSTREAM_PORT=50000

clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }

# tune_emqx <cores> <mem_mb> <与lb同机:0|1>
tune_emqx() {
  local cores=$1 mem_mb=$2 colocated=$3 ratio by_mem by_cpu
  # 连接可用内存比例：其余留给消息转发、保留消息、路由表和系统
  if [ "$colocated" = 1 ]; then ratio=55; else ratio=70; fi
  by_mem=$((mem_mb * 1024 * ratio / 100 / KB_PER_CONN))
  by_cpu=$((cores * CONN_PER_CORE))
  if [ -n "${MAX_CONN_PER_NODE:-}" ]; then
    T_MAX_CONN=$MAX_CONN_PER_NODE
  else
    T_MAX_CONN=$(clamp "$(min "$by_mem" "$by_cpu")" 10000 4000000)
    T_MAX_CONN=$((T_MAX_CONN / 1000 * 1000))
  fi
  # Erlang 端口上限（+Q）：连接数 + 余量；进程上限 EMQX 自动取其 2 倍
  T_MAX_PORTS=$(clamp $((T_MAX_CONN * 12 / 10 + 100000)) 1048576 8000000)
  T_NOFILE=$((T_MAX_PORTS + 65536))
  T_ACCEPTORS=$(clamp "$cores" 8 64)
  # 新建连接速率（每节点），防止故障切换后的重连风暴压垮节点；TLS 握手更贵，按一半计
  if [ -n "${CONN_RATE_PER_NODE:-}" ]; then
    T_CONN_RATE=$CONN_RATE_PER_NODE
  else
    T_CONN_RATE=$(clamp $((cores * 500)) 1000 20000)
  fi
  T_TLS_CONN_RATE=$(max $((T_CONN_RATE / 2)) 500)
  # 节点间分布式通道缓冲（KB）与 RPC 连接数：跨节点转发量大时避免 busy_dist_port
  if [ "$mem_mb" -ge 15000 ]; then T_DIST_BUF=32768; else T_DIST_BUF=16384; fi
  T_RPC_CLIENTS=$(clamp "$cores" 10 64)
}

# upstream_pool_size <各 emqx 节点连接上限...>：每个节点需要多少个内部端口
upstream_pool_size() {
  local m=0 c
  if [ -n "${UPSTREAM_POOL_SIZE:-}" ]; then echo "$UPSTREAM_POOL_SIZE"; return; fi
  for c in "$@"; do m=$(max "$m" "$c"); done
  clamp $(((m + CONN_PER_UPSTREAM_PORT - 1) / CONN_PER_UPSTREAM_PORT)) 1 64
}

# tune_lb <cores> <mem_mb> <与emqx同机:0|1> <后端连接上限之和>
tune_lb() {
  local cores=$1 mem_mb=$2 colocated=$3 backend_sum=$4 ratio by_mem
  if [ "$colocated" = 1 ]; then
    ratio=25
    T_LB_THREADS=$(clamp $((cores / 2)) 1 32)
  else
    ratio=70
    T_LB_THREADS=$(clamp "$cores" 1 64)
  fi
  by_mem=$((mem_mb * 1024 * ratio / 100 / LB_KB_PER_CONN))
  T_LB_MAXCONN=$(min "$by_mem" "$backend_sum")
  T_LB_MAXCONN=$((T_LB_MAXCONN / 1000 * 1000))
  T_LB_NOFILE=$((T_LB_MAXCONN * 2 + 65536))
}

# 先算各 emqx 节点的连接上限，再定端口池大小（每台节点各算一遍，结果相同）
CAP=(); POOL=1
caps=""
for i in $(idx_with_role emqx); do
  colocated=0; has_role "$i" lb && colocated=1
  tune_emqx "${HW_C[$i]}" "$(emqx_mem "$i")" "$colocated"
  CAP[i]=$T_MAX_CONN; caps="$caps $T_MAX_CONN"
done
# shellcheck disable=SC2086
POOL=$(upstream_pool_size $caps)

# ---------- 渲染（原 lib/render.sh） ----------
CERT_MOUNT=/opt/emqx/etc/certs-cluster

# 端口池：tcp / ssl / ws / wss 各占 100 个端口
pool_port() { # <协议> <序号>
  local off
  case $1 in tcp) off=0 ;; ssl) off=100 ;; ws) off=200 ;; wss) off=300 ;; esac
  echo $((UPSTREAM_PORT_BASE + off + $2))
}

# 本集群启用的协议
protocols() {
  local p="tcp"
  tls_enabled && p="$p ssl"
  is_yes "$ENABLE_WS" && p="$p ws"
  tls_enabled && is_yes "$ENABLE_WS" && p="$p wss"
  echo "$p"
}

public_port() {
  case $1 in tcp) echo "$MQTT_PORT" ;; ssl) echo "$MQTTS_PORT" ;; ws) echo "$WS_PORT" ;; wss) echo "$WSS_PORT" ;; esac
}

hocon_list() { # 把参数渲染成 HOCON 字符串数组
  local out="" a
  for a in "$@"; do out="$out${out:+, }\"$a\""; done
  echo "[$out]"
}

direct_access_rules() {
  local c out=""
  [ -z "$ALLOW_CIDR" ] && { echo '["allow all"]'; return; }
  for c in $ALLOW_CIDR; do out="$out\"allow $c\", "; done
  echo "[${out}\"deny all\"]"
}

# 端口池只接受 lb 节点连接，防止伪造 PROXY protocol 头冒充客户端 IP
lb_access_rules() {
  local i out=""
  for i in $(idx_with_role lb); do out="$out\"allow ${N_IP[$i]}\", "; done
  echo "[${out}\"deny all\"]"
}

authn_mode() { if is_yes "$ALLOW_ANONYMOUS"; then echo true; else echo quick_deny_anonymous; fi; }

# listener_block <协议> <名称> <绑定地址> <proxy_protocol> <max_connections> <max_conn_rate> <acceptors> <access_rules>
listener_block() {
  local proto=$1 name=$2 bind=$3 pp=$4 maxc=$5 rate=$6 acc=$7 rules=$8
  cat <<EOF
listeners.$proto.$name {
  enable = true
  bind = "$bind"
  acceptors = $acc
  max_connections = $maxc
  max_conn_rate = "$rate/s"
  proxy_protocol = $pp
  proxy_protocol_timeout = 5s
  enable_authn = $(authn_mode)
  access_rules = $rules
  tcp_options {
    backlog = 16384
    send_timeout = 15s
    send_timeout_close = true
    nodelay = true
    reuseaddr = true
    buffer = 4KB
    high_watermark = 1MB
    keepalive = "none"
  }
EOF
  case $proto in
    ssl|wss)
      cat <<EOF
  ssl_options {
    certfile = "$CERT_MOUNT/cert.pem"
    keyfile = "$CERT_MOUNT/key.pem"
EOF
      if [ -n "$TLS_CA" ]; then echo "    cacertfile = \"$CERT_MOUNT/cacert.pem\""; fi
      if is_yes "$TLS_VERIFY_PEER"; then
        echo "    verify = verify_peer"; echo "    fail_if_no_peer_cert = true"
      else
        echo "    verify = verify_none"
      fi
      cat <<'EOF'
    versions = [tlsv1.3, tlsv1.2]
    handshake_timeout = 15s
    hibernate_after = 5s
  }
EOF
      ;;
  esac
  case $proto in
    ws|wss)
      cat <<'EOF'
  websocket {
    mqtt_path = "/mqtt"
    idle_timeout = 15s
  }
EOF
      ;;
  esac
  echo "}"
}

render_emqx() {
  local i=$1 out=$2 cores=$3 mem_mb=$4 colocated=0 ip=${N_IP[$1]}
  has_role "$i" lb && colocated=1
  tune_emqx "$cores" "$mem_mb" "$colocated"
  mkdir -p "$out/emqx"

  local seeds="" j
  for j in $(idx_with_type core); do seeds="$seeds emqx@${N_IP[$j]}"; done

  local f="$out/emqx/emqx.conf"
  # shellcheck disable=SC2086
  cat >"$f" <<EOF
## 由 Qimen 生成（${cores}核 $((mem_mb / 1024))GB，单节点连接上限 ${T_MAX_CONN}），请勿手改。
## 优先级：环境变量 > 本文件 > Dashboard 修改（data/configs/cluster.hocon）。
## 本文件出现的配置项在 Dashboard 上修改后重启会被覆盖；认证、ACL、规则引擎等未在此定义，可在 Dashboard 管理。

node {
  name = "emqx@$ip"
  cookie = "$ERLANG_COOKIE"
  data_dir = "data"
$( [ -n "$EMQX_LICENSE" ] && echo "  role = ${N_TYPE[$i]}" )
  max_ports = $T_MAX_PORTS
  dist_buffer_size = $T_DIST_BUF
  global_gc_interval = 15m
}

cluster {
  name = $CLUSTER_NAME
  discovery_strategy = static
  static.seeds = $(hocon_list $seeds)
  autoheal = true
  autoclean = 24h
}

rpc {
  port_discovery = manual
  server_port = $RPC_PORT
  client_num = $T_RPC_CLIENTS
}

dashboard {
  listeners.http.bind = "$ip:$DASHBOARD_PORT"
  default_username = "admin"
  default_password = "$DASHBOARD_PASSWORD"
}

api_key.bootstrap_file = "/opt/emqx/etc/api_keys.txt"

log {
  console { enable = true, level = warning }
  file { enable = true, level = warning, rotation_count = 10, rotation_size = 50MB }
}

mqtt {
  max_packet_size = $MAX_PACKET_SIZE
  max_clientid_len = 256
  max_topic_levels = 32
  idle_timeout = 15s
  keepalive_multiplier = 1.5
  max_inflight = $MAX_INFLIGHT
  max_mqueue_len = $MAX_MQUEUE_LEN
  mqueue_store_qos0 = false
  session_expiry_interval = $SESSION_EXPIRY
  shared_subscription_strategy = round_robin
}

## 同一客户端 1 分钟内连接超过 15 次，封禁 5 分钟（防设备异常循环重连）
flapping_detect { enable = true, window_time = 1m, max_count = 15, ban_time = 5m }
## 过载保护：负载过高时延迟 GC、拒绝新连接，优先保住已有连接
overload_protection { enable = true, backoff_delay = 1, backoff_gc = false, backoff_hibernation = true, backoff_new_conn = true }
force_shutdown { enable = true, max_mailbox_size = 1000, max_heap_size = 32MB }
force_gc { enable = true, count = 16000, bytes = 16MB }
conn_congestion { enable_alarm = true, min_alarm_sustain_duration = 1m }

EOF
  if [ -n "$EMQX_LICENSE" ]; then
    printf 'license { key = "%s" }\n\n' "$EMQX_LICENSE" >>"$f"
  fi

  # 直连监听（不带 PROXY protocol，绑定节点 IP）
  local proto rate
  for proto in tcp ssl ws wss; do
    case " $(protocols) " in
      *" $proto "*)
        if is_yes "$DIRECT_LISTENER"; then
          rate=$T_CONN_RATE; case $proto in ssl|wss) rate=$T_TLS_CONN_RATE ;; esac
          listener_block "$proto" default "$ip:$(public_port "$proto")" false "$T_MAX_CONN" "$rate" \
            "$T_ACCEPTORS" "$(direct_access_rules)" >>"$f"
        else
          echo "listeners.$proto.default { enable = false }" >>"$f"
        fi
        ;;
      *) echo "listeners.$proto.default { enable = false }" >>"$f" ;;
    esac
    echo >>"$f"
  done

  # HAProxy 端口池监听（PROXY protocol v2，只接受 lb 节点）
  if [ "$(count_role lb)" -gt 0 ]; then
    local k per_max per_rate per_acc
    per_max=$((T_MAX_CONN / POOL + 1000))
    per_acc=$(clamp $((T_ACCEPTORS / POOL)) 4 64)
    for proto in $(protocols); do
      rate=$T_CONN_RATE; case $proto in ssl|wss) rate=$T_TLS_CONN_RATE ;; esac
      per_rate=$(max $((rate / POOL)) 100)
      for ((k = 0; k < POOL; k++)); do
        listener_block "$proto" "lb$k" "$ip:$(pool_port "$proto" "$k")" true "$per_max" "$per_rate" \
          "$per_acc" "$(lb_access_rules)" >>"$f"
        echo >>"$f"
      done
    done
  fi

  ( umask 077; printf '%s:%s\n' "$API_KEY" "$API_SECRET" >"$out/emqx/api_keys.txt" )
  if tls_enabled; then
    # 传上来的文件叫什么都行，放进容器时统一成固定的名字
    local src="${BASE_DIR%/}/.certs"
    [ -n "$TLS_KEY" ] || die "选了证书却没有选私钥"
    { [ -s "$src/cert/$TLS_CERT" ] && [ -s "$src/key/$TLS_KEY" ]; } || die "节点上找不到传上来的证书或私钥（${src}）"
    if [ -n "$TLS_CA" ] && [ ! -s "$src/ca/$TLS_CA" ]; then die "节点上找不到传上来的 CA 证书（${src}/ca）"; fi
    mkdir -p "$out/emqx/certs"
    ( umask 077
      cat "$src/cert/$TLS_CERT" >"$out/emqx/certs/cert.pem"
      cat "$src/key/$TLS_KEY" >"$out/emqx/certs/key.pem"
      if [ -n "$TLS_CA" ]; then cat "$src/ca/$TLS_CA" >"$out/emqx/certs/cacert.pem"; fi )
  fi
  echo "$T_NOFILE" >"$out/emqx/.nofile"
}

# ---------- HAProxy ----------
render_haproxy() {
  local i=$1 out=$2 cores=$3 mem_mb=$4 colocated=0 sum=0 j bind="*"
  has_role "$i" emqx && colocated=1
  for j in $(idx_with_role emqx); do sum=$((sum + ${CAP[$j]})); done
  tune_lb "$cores" "$mem_mb" "$colocated" "$sum"
  [ -n "$VIP" ] && bind=$VIP
  mkdir -p "$out/haproxy"

  local acl=""
  if [ -n "$ALLOW_CIDR" ]; then
    acl="    acl allowed src $ALLOW_CIDR
    tcp-request connection reject unless allowed"
  fi

  {
    cat <<EOF
# 由 Qimen 生成（${cores}核 $((mem_mb / 1024))GB，最大并发连接 ${T_LB_MAXCONN}）
global
    maxconn $T_LB_MAXCONN
    nbthread $T_LB_THREADS
    log stdout format raw local0 warning
    # 平滑 reload 后，旧进程上的 MQTT 长连接最多保留 30 分钟
    hard-stop-after 30m
    tune.maxaccept 256

defaults
    log global
    mode tcp
    option dontlognull
    option redispatch
    retries 2
    timeout connect 5s
    # 必须大于客户端 MQTT keepalive × 1.5
    timeout client $LB_IDLE_TIMEOUT
    timeout server $LB_IDLE_TIMEOUT
    timeout check 3s
    option clitcpka
    option srvtcpka
    # 节点宕机时主动断开其上的客户端，让客户端立即重连到其他节点
    default-server on-marked-down shutdown-sessions

# ---------- 健康检查（其余后端 track 这里的结果） ----------
backend be_health
    mode http
    option httpchk GET /status
    http-check expect status 200
EOF
    for j in $(idx_with_role emqx); do
      printf '    server emqx_%s %s:%s check inter 2s fall 3 rise 2\n' "${N_IP[$j]//./_}" "${N_IP[$j]}" "$DASHBOARD_PORT"
    done

    local proto k per
    for proto in $(protocols); do
      cat <<EOF

# ---------- MQTT $proto ----------
frontend fe_$proto
    bind $bind:$(public_port "$proto") backlog 16384
$acl
    default_backend be_$proto

backend be_$proto
    balance leastconn
EOF
      for j in $(idx_with_role emqx); do
        per=$((${CAP[$j]} / POOL + 1000))
        for ((k = 0; k < POOL; k++)); do
          printf '    server %s_%s_p%s %s:%s send-proxy-v2 track be_health/emqx_%s maxconn %s\n' \
            "$proto" "${N_IP[$j]//./_}" "$k" "${N_IP[$j]}" "$(pool_port "$proto" "$k")" "${N_IP[$j]//./_}" "$per"
        done
      done
    done

    cat <<EOF

# ---------- Dashboard / REST API ----------
frontend fe_dashboard
    bind $bind:$DASHBOARD_PORT
    timeout client 60s
$acl
    default_backend be_dashboard

backend be_dashboard
    balance source
    timeout server 60s
EOF
    for j in $(idx_with_role emqx); do
      printf '    server dash_%s %s:%s track be_health/emqx_%s\n' "${N_IP[$j]//./_}" "${N_IP[$j]}" "$DASHBOARD_PORT" "${N_IP[$j]//./_}"
    done
    cat <<EOF

# ---------- 状态页与 Prometheus 指标 ----------
frontend stats
    bind *:$LB_STATS_PORT
    mode http
    timeout client 30s
    http-request use-service prometheus-exporter if { path /metrics }
    stats enable
    stats uri /stats
    stats refresh 10s
    stats auth admin:$HAPROXY_STATS_PASSWORD
EOF
  } | sed '/^$/N;/^\n$/D' >"$out/haproxy/haproxy.cfg"
  echo "$T_LB_NOFILE" >"$out/haproxy/.nofile"
}

# ---------- keepalived ----------
# 写在 keepalived.conf 第一行的归属标记。一台机器只有一份 keepalived.conf，
# 安装时据此识别“已被别的集群占用”，拒绝覆盖（见 remote/vip.sh）。
keepalived_owner() { echo "emqx-cluster/$CLUSTER_NAME"; }

render_keepalived() {
  local i=$1 out=$2 j peer="" prio=100 first=""
  [ -n "$VIP_IFACE" ] || die "启用 VIP 时必须填写 VIP 网卡"
  [ -n "$VRRP_PASS" ] || die "缺少 VRRP_PASS"
  for j in $(idx_with_role lb); do
    [ -z "$first" ] && first=$j
    [ "$j" != "$i" ] && peer=${N_IP[$j]}
  done
  [ "$i" = "$first" ] || prio=90
  mkdir -p "$out/keepalived"
  cat >"$out/keepalived/check_haproxy.sh" <<EOF
#!/bin/bash
# HAProxy 状态端口可连通即认为存活
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$LB_STATS_PORT' 2>/dev/null
EOF
  cat >"$out/keepalived/keepalived.conf" <<EOF
# managed-by: $(keepalived_owner)
global_defs {
    router_id emqx_lb_${N_IP[$i]//./_}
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

vrrp_instance VI_EMQX {
    state BACKUP
    nopreempt
    interface $VIP_IFACE
    virtual_router_id $VIP_ROUTER_ID
    priority $prio
    advert_int 1
    # 单播通告，兼容禁用组播的云环境
    unicast_src_ip ${N_IP[$i]}
    unicast_peer {
        $peer
    }
    authentication {
        auth_type PASS
        auth_pass $VRRP_PASS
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

# ---------- docker compose ----------
render_compose() {
  local i=$1 out=$2
  cat >"$out/.env" <<EOF
EMQX_IMAGE=$EMQX_IMAGE
HAPROXY_IMAGE=$HAPROXY_IMAGE
DATA_DIR=$DATA_DIR
EOF
  {
    cat <<'EOF'
# 由 Qimen 生成，镜像版本见同目录 .env
x-common: &common
  network_mode: host
  restart: always
  logging:
    driver: json-file
    options: { max-size: "100m", max-file: "3" }

services:
EOF
    if has_role "$i" emqx; then
      local nofile certs="" memline=""
      nofile=$(cat "$out/emqx/.nofile")
      if [ "$MEM_LIMIT_MB" -gt 0 ]; then memline="    mem_limit: ${MEM_LIMIT_MB}m"; fi
      tls_enabled && certs="      - ./emqx/certs:$CERT_MOUNT:ro"
      cat <<EOF
  emqx:
    <<: *common
    image: \${EMQX_IMAGE}
    container_name: emqx
$memline
    environment:
      EMQX_NODE_NAME: emqx@${N_IP[$i]}
    ulimits:
      nofile: { soft: $nofile, hard: $nofile }
    volumes:
      - ./emqx/emqx.conf:/opt/emqx/etc/emqx.conf:ro
      - ./emqx/api_keys.txt:/opt/emqx/etc/api_keys.txt:ro
$certs
      - \${DATA_DIR}/data:/opt/emqx/data
      - \${DATA_DIR}/log:/opt/emqx/log
    stop_grace_period: 60s
    healthcheck:
      test: ["CMD", "curl", "-sf", "http://${N_IP[$i]}:$DASHBOARD_PORT/status"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 60s

EOF
    fi
    if has_role "$i" lb; then
      local nofile memline=""
      nofile=$(cat "$out/haproxy/.nofile")
      if [ "$MEM_LIMIT_MB" -gt 0 ]; then memline="    mem_limit: ${LB_MEM_LIMIT_MB}m"; fi
      cat <<EOF
  haproxy:
    <<: *common
    image: \${HAPROXY_IMAGE}
    container_name: emqx-haproxy
$memline
    user: root
    ulimits:
      nofile: { soft: $nofile, hard: $nofile }
    # 挂载目录而非文件：分发配置后 docker kill -s HUP 即可平滑 reload
    volumes:
      - ./haproxy:/usr/local/etc/haproxy:ro

EOF
    fi
  } | sed '/^$/d' >"$out/docker-compose.yml"
}

# ---------- 入口 ----------
# QIMEN_ALLOW_NONROOT 只给离线比对测试用（在开发机上和旧渲染器逐字节对比），部署时不会设置
if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then
  die "需要 root 权限"
fi

OUT="$BASE_DIR/.incoming"
rm -rf "$OUT"
mkdir -p "$OUT"
cores=${HW_C[$SELF]} mem=${HW_M[$SELF]}

has_role "$SELF" emqx && render_emqx "$SELF" "$OUT" "$cores" "$(emqx_mem "$SELF")"
if has_role "$SELF" lb; then
  render_haproxy "$SELF" "$OUT" "$cores" "$(lb_mem "$SELF")"
  [ -n "$VIP" ] && render_keepalived "$SELF" "$OUT"
fi
render_compose "$SELF" "$OUT"
echo "$cores $mem" >"$OUT/.hardware"

note=""
has_role "$SELF" emqx && note="${note}，EMQX 连接上限 ${CAP[$SELF]}"
has_role "$SELF" lb && note="${note}，HAProxy 最大并发 $(awk '/^    maxconn/{print $2; exit}' "$OUT/haproxy/haproxy.cfg")"
[ "$(count_role lb)" -gt 0 ] && note="${note}，端口池每种协议 ${POOL} 个内部端口"
log "已生成配置（${cores} 核 / $((mem / 1024)) GB${note}），暂存在 $OUT"
if [ "$MEM_LIMIT_MB" -gt 0 ]; then
  if has_role "$SELF" emqx; then log "内存上限 ${MEM_LIMIT_MB}MB：连接上限按 $(emqx_mem "$SELF")MB 内存算，EMQX 容器超过 ${MEM_LIMIT_MB}MB 会被系统杀掉重启"; fi
  if has_role "$SELF" lb; then log "内存上限：HAProxy 的最大并发按 $(lb_mem "$SELF")MB 内存算，容器的硬上限 ${LB_MEM_LIMIT_MB}MB"; fi
fi
