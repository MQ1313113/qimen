#!/usr/bin/env bash
# 节点：keepalived 为 Router 提供 VIP。单播 VRRP（不依赖组播），全部节点 BACKUP + nopreempt，避免 VIP 来回漂移。

iface_of_ip() { ip -o -4 addr show 2>/dev/null | awk -v ip="$1" '{split($4, a, "/"); if (a[1] == ip) {print $2; exit}}'; }
prefix_of_ip() { ip -o -4 addr show 2>/dev/null | awk -v ip="$1" '{split($4, a, "/"); if (a[1] == ip) {print a[2]; exit}}'; }

# 写在 keepalived.conf 第一行的归属标记。一台机器只有一份 keepalived.conf，
# 部署时据此识别「已被别的集群占用」，拒绝覆盖（见 setup_keepalived）。
keepalived_owner() { echo "mysql-cluster/$CLUSTER_NAME"; }

# 读出现有 keepalived.conf 属于谁：
#   - 有 "# managed-by: xxx" 行：就是 xxx（各套集群部署工具统一的写法）
#   - 没有这一行，但文件头是本工具旧版本写的 "# 由 mysql-cluster/deploy.sh 生成（集群 X）"：算 mysql-cluster/X
#   - 都没有（手写的，或别的软件生成的）：输出空
keepalived_conf_owner() {
  local conf=${1:-/etc/keepalived/keepalived.conf} o
  [ -f "$conf" ] || return 0
  o=$(sed -n 's/^# managed-by: //p' "$conf" | head -n 1)
  if [ -z "$o" ]; then
    o=$(sed -n 's/^# 由 mysql-cluster\/deploy\.sh 生成（集群 \(.*\)）$/mysql-cluster\/\1/p' "$conf" | head -n 1)
  fi
  echo "$o"
}

# 本机网卡名，空格分隔（只用于报错时提示）
list_ifaces() { echo $(ls /sys/class/net 2>/dev/null); }

# VIP 要绑定的网卡：配置了 VIP_IFACE 就用它，否则取本机 IP（NODE_HOST）所在的网卡。
# 找不到或网卡不存在时返回非 0，并把原因写到标准输出（调用方决定是报错退出还是记一条预检问题）。
resolve_vip_iface() {
  local iface
  if [ -n "${VIP_IFACE:-}" ]; then
    if ! ip link show "$VIP_IFACE" >/dev/null 2>&1; then
      echo "网卡 $VIP_IFACE 不存在（本机网卡：$(list_ifaces)），VIP 绑不上去，请修改 cluster.conf 里的 VIP_IFACE"
      return 1
    fi
    echo "$VIP_IFACE"
    return 0
  fi
  iface=$(iface_of_ip "$NODE_HOST")
  if [ -z "$iface" ]; then
    echo "本机没有哪块网卡的地址是 ${NODE_HOST}（本机网卡：$(list_ifaces)），无法确定 VIP 绑在哪块网卡上，请在 cluster.conf 设置 VIP_IFACE"
    return 1
  fi
  echo "$iface"
}

# 本机的 keepalived 已被别的集群（或别的用途）占用时返回非 0，并把原因写到标准输出
keepalived_conflict() {
  local owner conf=/etc/keepalived/keepalived.conf
  owner=$(keepalived_conf_owner "$conf")
  if [ -n "$owner" ] && [ "$owner" != "$(keepalived_owner)" ]; then
    echo "本机的 keepalived 已被 $owner 使用，继续会覆盖它的 VIP 配置。请把 Router 放到别的机器；如果 $owner 已经不用这台机器的 VIP 了，先在这台机器上执行 systemctl disable --now keepalived 并把 $conf 改名，再重试"
    return 1
  fi
  # 没有归属标记的文件分不清是谁的。keepalived 没在运行、里面已经是本集群的 VIP、或者只是安装包自带的样例
  # （里面有作者的示例邮箱）时可以换掉（换之前会备份）；正在运行、里面又没有本集群的 VIP，多半是别人的 VIP 正在生效
  if [ -z "$owner" ] && [ -f "$conf" ] && systemctl is-active --quiet keepalived 2>/dev/null \
    && ! grep -qwF -- "$VIP" "$conf" && ! grep -q 'acassen@firewall\.loc' "$conf"; then
    echo "本机的 keepalived 正在运行，用的是一份没有归属标记的配置（手写的，或别的工具生成的），里面没有本集群的 VIP ${VIP}，看起来正在给别的用途提供 VIP，继续会把它顶掉。请把 Router 放到别的机器；确认那份配置可以不要了，先在这台机器上执行 systemctl stop keepalived 再重试（原文件会自动备份）"
    return 1
  fi
  return 0
}

# render_keepalived_conf 本机IP 优先级 网卡 掩码 对端IP...
render_keepalived_conf() {
  local self=$1 prio=$2 iface=$3 prefix=$4 p
  shift 4
  cat <<EOF
# managed-by: $(keepalived_owner)
# 由 mysql-cluster/deploy.sh 生成（集群 ${CLUSTER_NAME}）
global_defs {
    router_id mysql_router_${self//./_}
    script_user root
    enable_script_security
}

vrrp_script chk_mysqlrouter {
    script "/etc/keepalived/check_mysqlrouter.sh"
    interval 2
    timeout 3
    fall 3
    rise 2
}

vrrp_instance VI_MYSQL_ROUTER {
    state BACKUP
    nopreempt
    interface $iface
    virtual_router_id $VRRP_ROUTER_ID
    priority $prio
    advert_int 1
    unicast_src_ip $self
    unicast_peer {
EOF
  for p in "$@"; do echo "        $p"; done
  cat <<EOF
    }
    authentication {
        auth_type PASS
        auth_pass $VRRP_PASSWORD
    }
    virtual_ipaddress {
        $VIP/$prefix dev $iface
    }
    track_script {
        chk_mysqlrouter
    }
}
EOF
}

install_keepalived() {
  command -v keepalived >/dev/null 2>&1 && return 0
  detect_os
  log_info "安装 keepalived"
  pkg_install keepalived || true
  command -v keepalived >/dev/null 2>&1 && return 0
  pkg_install_offline "$OPT_DIR/packages/keepalived" || true
  command -v keepalived >/dev/null 2>&1 || die "无法安装 keepalived：请把安装包放到中控机 packages/keepalived/{rpm,deb}/（见 packages/README.md）"
}

# setup_keepalived 优先级 对端IP...
setup_keepalived() {
  local prio=$1 iface prefix conf=/etc/keepalived/keepalived.conf msg
  shift
  # 两项检查都放在安装、写任何文件之前：不通过就什么都不动。
  # 1) 一台机器只有一份 keepalived.conf，已被别的集群（ClickHouse / EMQX / MQ 或另一套 MySQL）占用时拒绝覆盖，
  #    否则对方的 VIP 会被悄悄顶掉
  msg=$(keepalived_conflict) || die "$msg"
  # 2) 网卡名写错时 keepalived 能启动但 VIP 永远绑不上，这里直接报出来
  iface=$(resolve_vip_iface) || die "$iface"
  install_keepalived
  prefix=${VIP_PREFIX:-$(prefix_of_ip "$NODE_HOST")}
  [ -n "$prefix" ] || prefix=24

  mkdir -p /etc/keepalived
  render_tpl "$AGENT_DIR/templates/check_mysqlrouter.sh" RW_PORT="$ROUTER_RW_PORT" >/etc/keepalived/check_mysqlrouter.sh
  chmod 700 /etc/keepalived/check_mysqlrouter.sh
  # 没有归属标记的旧文件（手写的，或别的软件生成的）：先备份再写
  if [ -f "$conf" ] && [ -z "$(keepalived_conf_owner "$conf")" ]; then
    cp -p "$conf" "$conf.bak.$(date +%Y%m%d%H%M%S)"
    log_warn "已备份原有 keepalived.conf（本机原来就有 keepalived 配置，请确认没有冲突）"
  fi
  (umask 077 && render_keepalived_conf "$NODE_HOST" "$prio" "$iface" "$prefix" "$@" >"$conf")
  systemctl enable keepalived >/dev/null 2>&1
  systemctl restart keepalived
  sleep 4
  if ip -o -4 addr show dev "$iface" | grep -q " $VIP/"; then
    log_ok "keepalived 已启动，VIP $VIP 当前在本机（${iface}）"
  else
    log_ok "keepalived 已启动（BACKUP，优先级 ${prio}）"
  fi
}
