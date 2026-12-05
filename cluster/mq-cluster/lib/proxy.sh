#!/usr/bin/env bash
# HAProxy + keepalived 入口（角色 proxy）。产品负责生成 frontend/backend 段，这里补全 global/defaults/状态页与 VIP。
# 依赖变量：PROXY_STATS_PORT STATS_PASSWORD PROXY_TIMEOUT_CLIENT PROXY_TIMEOUT_SERVER VIP VIP_IFACE VIP_ROUTER_ID

validate_proxy() {
  local pcount; pcount=$(count_role proxy)
  if [ -n "$VIP" ]; then
    is_ipv4 "$VIP" || die "VIP 需为 IPv4 地址"
    [ "$pcount" -eq 2 ] || die "启用 VIP 时需要恰好 2 个 proxy 节点（当前 ${pcount}）"
    is_uint "$VIP_ROUTER_ID" && [ "$VIP_ROUTER_ID" -ge 1 ] && [ "$VIP_ROUTER_ID" -le 255 ] || die "VIP_ROUTER_ID 需为 1~255"
    [ -n "$VIP_IFACE" ] || die "启用 VIP 时必须填写 VIP_IFACE（VIP 绑定的网卡名）"
    case "$VRRP_PASS" in *[!A-Za-z0-9_]*) die "VRRP_PASS 只能包含字母、数字和下划线" ;; esac
    [ "${#VRRP_PASS}" -le 8 ] || die "VRRP_PASS 最多 8 位（keepalived 只取前 8 位）"
  fi
  [ "$pcount" -eq 0 ] && warn "没有 proxy 节点，客户端需配置全部节点地址"
  [ "$pcount" -eq 1 ] && warn "只有 1 个 proxy，入口存在单点，建议 2 台 + VIP"
  return 0
}

# proxy_render_haproxy <输出目录> <frontend/backend 配置文本>
proxy_render_haproxy() {
  local out=$1 body=$2
  mkdir -p "$out/haproxy"
  cat >"$out/haproxy/haproxy.cfg" <<EOF
# 由 mq.sh 生成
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

# vip_node <下标>：这台机器要不要配 VIP（配置里启用了 VIP，且它是 proxy）
vip_node() { [ -n "$VIP" ] && has_role "$1" proxy; }
# vip_check_node <下标>：这台机器能不能配本集群的 VIP（归属、网卡）。不能时打印原因并返回非 0，不做任何改动
vip_check_node() {
  local i=$1
  rscript "$i" "$ROOT/remote/vip.sh" check --owner "$(keepalived_owner)" --vip "$VIP" --iface "$VIP_IFACE" 2>&1 \
    | sed "s/^/  [${N_HOST[$i]}] /"
}
# vip_ctl <下标> <restart|reload|stop|release>：本机的 keepalived 配置不是本集群的就不动它（restart / reload 报错，stop 跳过）；
# release 用在配置里已经去掉 VIP 的时候：keepalived 还挂在本集群名下就停掉并让出这台机器
vip_ctl() { rscript "$1" "$ROOT/remote/vip.sh" "$2" --owner "$(keepalived_owner)" --vip "$VIP"; }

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
    volumes:
      - ./haproxy:/usr/local/etc/haproxy:ro
    healthcheck:
      test: ["CMD-SHELL", "wget -q -O /dev/null http://127.0.0.1:$PROXY_STATS_PORT/metrics"]
      interval: 30s
      timeout: 5s
      retries: 3

EOF
}

proxy_entry_host() {
  if [ -n "$VIP" ]; then echo "$VIP"
  elif [ "$(count_role proxy)" -gt 0 ]; then echo "${N_HOST[$(first_with_role proxy)]}"
  fi
}

proxy_start_all() {
  local i
  [ "$(count_role proxy)" -gt 0 ] || return 0
  log "启动 HAProxy"
  for i in $(idx_with_role proxy); do
    compose "$i" "up -d haproxy"
    if [ -n "$VIP" ]; then vip_ctl "$i" restart; else vip_ctl "$i" release; fi
  done
  ok "HAProxy 已启动${VIP:+，VIP=$VIP}"
}

proxy_stop_all() {
  local i
  for i in $(idx_with_role proxy); do
    if [ -n "$VIP" ]; then vip_ctl "$i" stop || true; fi
    compose "$i" "stop haproxy" || true
  done
}

proxy_restart_all() {
  local i
  for i in $(idx_with_role proxy); do
    log "重启 HAProxy ${N_HOST[$i]}"
    compose "$i" "up -d --force-recreate haproxy"
    if [ -n "$VIP" ]; then vip_ctl "$i" restart; else vip_ctl "$i" release; fi
    sleep 5
  done
}
