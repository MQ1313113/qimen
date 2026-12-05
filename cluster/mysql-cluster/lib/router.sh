#!/usr/bin/env bash
# 节点：安装 MySQL Router 并 bootstrap 到 InnoDB Cluster。Router 从集群元数据自动感知主从切换。

ROUTER_RW_PORT=6446

# 设置 mysqlrouter.conf 中 [DEFAULT] 段的参数（[DEFAULT] 的值作为所有路由段的默认值）
router_set_default() {
  local conf=$1 key=$2 val=$3
  if grep -q "^$key[[:space:]]*=" "$conf"; then
    sed -i "s|^$key[[:space:]]*=.*|$key=$val|" "$conf"
  else
    sed -i "/^\[DEFAULT\]/a $key=$val" "$conf"
  fi
}

wait_port() {
  local port=$1 timeout=${2:-30} i=0
  while [ "$i" -lt "$timeout" ]; do
    timeout 2 bash -c "exec 3<>/dev/tcp/127.0.0.1/$port" >/dev/null 2>&1 && return 0
    sleep 1
    i=$((i + 1))
  done
  return 1
}

# setup_router Router安装包 集群实例(ip:port)...
setup_router() {
  local file=$1 conf="$ROUTER_DIR/mysqlrouter.conf" t ok=0
  shift
  detect_os
  command -v xz >/dev/null 2>&1 || install_deps
  ensure_system_user mysqlrouter
  install_tarball "$file" "$ROUTER_BASE" bin/mysqlrouter
  check_binary "$ROUTER_BASE/bin/mysqlrouter"

  if [ -f "$conf" ]; then
    log_info "Router 已 bootstrap（${conf}），跳过"
  else
    for t in "$@"; do
      safe_rm_rf "$ROUTER_DIR"
      log_info "bootstrap Router，经由 $t"
      # 两行标准输入：bootstrap 账号密码、Router 账号密码（账号已由 init 步骤创建）
      if printf '%s\n%s\n' "$CLUSTER_ADMIN_PASSWORD" "$ROUTER_PASSWORD" |
        "$ROUTER_BASE/bin/mysqlrouter" --bootstrap "$CLUSTER_ADMIN_USER@$t" \
          --directory "$ROUTER_DIR" --user mysqlrouter \
          --account "$ROUTER_USER" --account-create never \
          --name "router_${NODE_HOST//./_}" --report-host "$NODE_HOST" \
          --conf-bind-address 0.0.0.0; then
        ok=1
        break
      fi
      log_warn "经由 $t bootstrap 失败，尝试下一个实例"
    done
    [ "$ok" = 1 ] || die "Router bootstrap 失败（集群是否已创建？先执行 ./deploy.sh init）"
  fi

  # Router 默认总连接数只有 512、同一客户端连接失败 100 次就被拉黑，高并发场景必须调大
  router_set_default "$conf" max_total_connections "$ROUTER_MAX_CONNECTIONS"
  router_set_default "$conf" max_connect_errors 100000
  router_set_default "$conf" connect_timeout 5
  chown -R mysqlrouter:mysqlrouter "$ROUTER_DIR"

  render_tpl "$AGENT_DIR/templates/mysqlrouter.service" ROUTER_BASE="$ROUTER_BASE" ROUTER_DIR="$ROUTER_DIR" \
    >/etc/systemd/system/mysqlrouter.service
  systemctl daemon-reload
  systemctl enable mysqlrouter >/dev/null 2>&1
  systemctl restart mysqlrouter
  wait_port "$ROUTER_RW_PORT" 30 || {
    journalctl -u mysqlrouter -n 30 --no-pager >&2 2>/dev/null || true
    die "Router 启动失败，日志: $ROUTER_DIR/log/mysqlrouter.log"
  }
  log_ok "Router 就绪：读写 6446 / 只读 6447 / 自动读写分离 6450（X 协议 6448/6449）"
}
