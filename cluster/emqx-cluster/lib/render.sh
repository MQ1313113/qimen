#!/usr/bin/env bash
# 生成各节点配置：emqx.conf、api_keys.txt、haproxy.cfg、keepalived、docker-compose.yml
# 依赖 common.sh / tune.sh；全局变量 POOL（端口池大小）、CAP[下标]（各 emqx 节点连接上限）由 deploy.sh 设置。

EMQX_UID=1000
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
      [ -f "$TLS_CERT_DIR/cacert.pem" ] && echo "    cacertfile = \"$CERT_MOUNT/cacert.pem\""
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
  local i=$1 out=$2 cores=$3 mem_mb=$4 colocated=0 ip=${N_IP[$i]}
  has_role "$i" lb && colocated=1
  tune_emqx "$cores" "$mem_mb" "$colocated"
  mkdir -p "$out/emqx"

  local seeds="" j
  for j in $(idx_with_type core); do seeds="$seeds emqx@${N_IP[$j]}"; done

  local f="$out/emqx/emqx.conf"
  # shellcheck disable=SC2086
  cat >"$f" <<EOF
## 由 deploy.sh 生成（${cores}核 $((mem_mb / 1024))GB，单节点连接上限 ${T_MAX_CONN}），请勿手改。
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
  local proto rate acc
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
    mkdir -p "$out/emqx/certs"
    cp "$TLS_CERT_DIR"/*.pem "$out/emqx/certs/"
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
# 由 deploy.sh 生成（${cores}核 $((mem_mb / 1024))GB，最大并发连接 ${T_LB_MAXCONN}）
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
# push 时据此识别“已被别的集群占用”，拒绝覆盖（见 deploy.sh push_one）。
keepalived_owner() { echo "emqx-cluster/$CLUSTER_NAME"; }

render_keepalived() {
  local i=$1 out=$2 j peer="" prio=100 first=""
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
# 由 deploy.sh 生成，镜像版本见同目录 .env
x-common: &common
  network_mode: host
  restart: always
  logging:
    driver: json-file
    options: { max-size: "100m", max-file: "3" }

services:
EOF
    if has_role "$i" emqx; then
      local nofile certs=""
      nofile=$(cat "$out/emqx/.nofile")
      tls_enabled && certs="      - ./emqx/certs:$CERT_MOUNT:ro"
      cat <<EOF
  emqx:
    <<: *common
    image: \${EMQX_IMAGE}
    container_name: emqx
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
      local nofile
      nofile=$(cat "$out/haproxy/.nofile")
      cat <<EOF
  haproxy:
    <<: *common
    image: \${HAPROXY_IMAGE}
    container_name: emqx-haproxy
    user: root
    ulimits:
      nofile: { soft: $nofile, hard: $nofile }
    # 挂载目录而非文件：push 覆盖配置后 docker kill -s HUP 即可平滑 reload
    volumes:
      - ./haproxy:/usr/local/etc/haproxy:ro

EOF
    fi
  } | sed '/^$/d' >"$out/docker-compose.yml"
}

# render_node <下标> <输出根目录> <cores> <mem_mb>
render_node() {
  local i=$1 root=$2 cores=$3 mem_mb=$4
  local out="$root/${N_IP[$i]}"
  rm -rf "$out"
  mkdir -p "$out"
  has_role "$i" emqx && render_emqx "$i" "$out" "$cores" "$mem_mb"
  if has_role "$i" lb; then
    render_haproxy "$i" "$out" "$cores" "$mem_mb"
    [ -n "$VIP" ] && render_keepalived "$i" "$out"
  fi
  render_compose "$i" "$out"
  echo "$cores $mem_mb" >"$out/.hardware"
}
