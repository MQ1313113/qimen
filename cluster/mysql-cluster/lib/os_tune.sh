#!/usr/bin/env bash
# 节点：操作系统调优（内核参数 / THP / limits / IO 调度器）、SELinux、防火墙、时间同步检查。

# apply_os_tune 保留端口(逗号分隔) 放行TCP端口(空格分隔) 是否VRRP(0/1)
apply_os_tune() {
  local reserved=$1 tcp_ports=$2 vrrp=${3:-0}
  tune_sysctl "$reserved"
  if [ "$OS_TUNE" = 1 ]; then
    tune_thp
    tune_limits
    tune_io_scheduler
  else
    log_info "OS_TUNE=0，跳过 THP / limits / IO 调度器调优"
  fi
  [ "$SELINUX_ACTION" = permissive ] && tune_selinux
  [ "$FIREWALL_ACTION" = open ] && open_firewall "$tcp_ports" "$vrrp"
  check_time_sync
  return 0
}

# 合并两组逗号分隔的端口：去掉空白（手工改过的文件里可能写成 "9000, 9001"）、去空项、去重
merge_ports() { printf '%s,%s' "$1" "$2" | tr -d ' \t' | tr ',' '\n' | awk 'NF' | sort -u | paste -sd, -; }

# 保留端口是全机共享的内核参数，多套集群工具同机时必须合并到同一个文件，谁最后写谁合并，不能各写各的
RESERVED_PORTS_FILE=/etc/sysctl.d/99-zz-reserved-ports.conf
write_reserved_ports() {
  local want=$1 old cur merged
  old=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RESERVED_PORTS_FILE" 2>/dev/null | tail -n 1 || true)
  cur=$(sysctl -n net.ipv4.ip_local_reserved_ports 2>/dev/null || true)
  merged=$(merge_ports "$old,$cur" "$want")
  {
    echo "# 各集群部署工具共用：本机需要保留、不允许被随机源端口占用的端口（合并写入，不要手工删减）"
    echo "net.ipv4.ip_local_reserved_ports = $merged"
  } >"$RESERVED_PORTS_FILE"
}

tune_sysctl() {
  local f=/etc/sysctl.d/99-mysql-cluster.conf
  {
    echo "# 由 mysql-cluster/deploy.sh 生成"
    if [ "$OS_TUNE" = 1 ]; then
      cat <<'EOF'
# 尽量不用 swap，但保留 swap 防止 OOM 直接杀掉 mysqld
vm.swappiness = 1
vm.dirty_background_ratio = 5
vm.dirty_ratio = 10
fs.aio-max-nr = 1048576
fs.file-max = 4194304
fs.nr_open = 4194304
# 高并发短连接
net.core.somaxconn = 65535
net.core.netdev_max_backlog = 16384
net.ipv4.tcp_max_syn_backlog = 65535
net.ipv4.tcp_tw_reuse = 1
net.ipv4.tcp_fin_timeout = 15
net.ipv4.ip_local_port_range = 10240 65000
# 尽快发现断开的连接（组复制、Router 依赖）
net.ipv4.tcp_keepalive_time = 300
net.ipv4.tcp_keepalive_intvl = 30
net.ipv4.tcp_keepalive_probes = 5
EOF
    fi
  } >"$f"
  # MySQL / mysqlx / 管理端口 / Router 端口不允许被随机源端口占用（写入共用文件，与其他集群工具互不覆盖）
  write_reserved_ports "$1"
  sysctl -e -p "$f" >/dev/null 2>&1 || log_warn "部分内核参数未生效（容器环境？），详见 sysctl -p $f"
  sysctl -e -p "$RESERVED_PORTS_FILE" >/dev/null 2>&1 || log_warn "保留端口未生效，详见 sysctl -p $RESERVED_PORTS_FILE"
  log_info "内核参数已写入 $f，保留端口已合并到 $RESERVED_PORTS_FILE"
}

tune_thp() {
  render_tpl "$AGENT_DIR/templates/disable-thp.service" >/etc/systemd/system/disable-thp.service
  systemctl daemon-reload
  systemctl enable --now disable-thp.service >/dev/null 2>&1 || true
  local f
  for f in /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag; do
    [ -w "$f" ] && echo never >"$f"
  done
  log_info "已关闭透明大页（THP）"
}

tune_limits() {
  cat >/etc/security/limits.d/99-mysql-cluster.conf <<'EOF'
# 由 mysql-cluster/deploy.sh 生成（systemd 服务另在 unit 文件里设置 LimitNOFILE）
mysql        soft nofile 1048576
mysql        hard nofile 1048576
mysql        soft nproc  65535
mysql        hard nproc  65535
mysqlrouter  soft nofile 1048576
mysqlrouter  hard nofile 1048576
EOF
}

tune_io_scheduler() {
  local dev sched_file want avail
  detect_hw
  dev=$HW_DISK_DEV
  sched_file="/sys/block/$dev/queue/scheduler"
  if [ -z "$dev" ] || [ ! -w "$sched_file" ]; then
    log_info "未识别数据盘设备，跳过 IO 调度器设置"
    return 0
  fi
  avail=$(cat "$sched_file")
  case $HW_DISK in
    nvme) want=none ;;
    *) want=mq-deadline ;;
  esac
  case " $avail " in
    *"$want"*) ;;
    *"deadline"*) want=deadline ;;
    *) want=none ;;
  esac
  case " $avail " in *"$want"*) ;; *) return 0 ;; esac
  echo "$want" >"$sched_file" 2>/dev/null || true
  echo "ACTION==\"add|change\", KERNEL==\"$dev\", ATTR{queue/scheduler}=\"$want\"" >/etc/udev/rules.d/60-mysql-cluster-scheduler.rules
  log_info "数据盘 ${dev}（${HW_DISK}）IO 调度器: $want"
}

tune_selinux() {
  command -v getenforce >/dev/null 2>&1 || return 0
  if [ "$(getenforce)" = Enforcing ]; then
    setenforce 0 || true
    [ -f /etc/selinux/config ] && sed -i 's/^SELINUX=enforcing/SELINUX=permissive/' /etc/selinux/config
    log_warn "SELinux 已改为 permissive（自定义数据目录 / 端口在 enforcing 下会被拦截）"
  fi
  return 0
}

open_firewall() {
  local ports=$1 vrrp=$2 p
  [ -n "$ports" ] || return 0
  if command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
    for p in $ports; do firewall-cmd -q --permanent --add-port="$p/tcp" || true; done
    if [ "$vrrp" = 1 ]; then
      firewall-cmd -q --permanent --add-rich-rule='rule protocol value="vrrp" accept' || true
      ports="$ports + VRRP"
    fi
    firewall-cmd -q --reload
    log_info "firewalld 已放行: $ports"
  elif command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q 'Status: active'; then
    for p in $ports; do ufw allow "${p/-/:}/tcp" >/dev/null || true; done
    if [ "$vrrp" = 1 ]; then
      log_warn "ufw 需手工放行 VRRP（IP 协议 112），例如在 /etc/ufw/before.rules 中添加: -A ufw-before-input -p vrrp -j ACCEPT"
    fi
    log_info "ufw 已放行: $ports"
  else
    log_info "未检测到运行中的 firewalld / ufw，跳过防火墙配置（如使用 iptables 请自行放行: ${ports}）"
  fi
  return 0
}

check_time_sync() {
  if [ "$(timedatectl show -p NTPSynchronized --value 2>/dev/null)" = yes ]; then
    return 0
  fi
  local s
  for s in chronyd chrony ntpd systemd-timesyncd; do
    systemctl is-active --quiet "$s" 2>/dev/null && return 0
  done
  log_warn "未检测到时间同步服务（chrony / ntp），各节点时间不一致会给排障带来困难，建议配置"
  return 0
}
