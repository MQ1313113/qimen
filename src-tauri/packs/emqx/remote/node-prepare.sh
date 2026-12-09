#!/usr/bin/env bash
# 在目标节点上以 root 执行：安装 Docker、百万连接内核调优、创建目录、防火墙放行。
# 由 deploy.sh prepare 通过 ssh stdin 调用，可重复执行（幂等）。
#
# 参数：
#   --roles emqx,lb            --data-dir DIR           --emqx-uid 1000
#   --docker-repo URL          --registry-mirror "URL ..."
#   --public-ports "1883 ..."  对所有来源放行
#   --peer-ports "4370 20000-20399 ..."  只对 --peers 中的集群节点放行
#   --peers "10.0.0.11 ..."    --reserved-ports "1883,4370,20000-20399"
#   --keepalived 0|1
set -euo pipefail

# 参数优先用命令行的；没给时取 Qimen 引擎送来的环境变量（清单里的同名参数与 QIMEN_*），端口表在下面按角色算
ROLES=${QIMEN_NODE_ROLES:-} DATA_DIR=${DATA_DIR:-} EMQX_UID=1000 DOCKER_REPO=${DOCKER_REPO:-https://download.docker.com}
REGISTRY_MIRROR=${REGISTRY_MIRROR:-} PUBLIC_PORTS="" PEER_PORTS="" PEERS="" RESERVED_PORTS="" KEEPALIVED=0
FROM_ENV=1
[ $# -gt 0 ] && FROM_ENV=0
while [ $# -gt 0 ]; do
  case $1 in
    --roles) ROLES=$2 ;;
    --data-dir) DATA_DIR=$2 ;;
    --emqx-uid) EMQX_UID=$2 ;;
    --docker-repo) DOCKER_REPO=$2 ;;
    --registry-mirror) REGISTRY_MIRROR=$2 ;;
    --public-ports) PUBLIC_PORTS=$2 ;;
    --peer-ports) PEER_PORTS=$2 ;;
    --peers) PEERS=$2 ;;
    --reserved-ports) RESERVED_PORTS=$2 ;;
    --keepalived) KEEPALIVED=$2 ;;
    *) echo "未知参数 $1" >&2; exit 2 ;;
  esac
  shift 2
done

# 由引擎调用时（没有命令行参数）：端口、对端、是否装 keepalived 都从环境变量算出来（原来由控制机算好传进来）
if [ "$FROM_ENV" = 1 ]; then
  yes_() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
  role_() { case ",$ROLES," in *",$1,"*) return 0 ;; esac; return 1; }
  base=${UPSTREAM_PORT_BASE:-20000}
  lb_count=$(printf '%s\n' "${QIMEN_NODES:-}" | awk '$3 ~ /(^|,)lb(,|$)/ { n++ } END { print n + 0 }')
  # 对外的接入端口：MQTT，开着的话 WebSocket；选了证书再加上它们的 TLS 版
  proto_ports="${MQTT_PORT:-1883}"
  yes_ "${ENABLE_WS:-true}" && proto_ports="$proto_ports ${WS_PORT:-8083}"
  if [ -n "${TLS_CERT:-}" ]; then
    proto_ports="$proto_ports ${MQTTS_PORT:-8883}"
    yes_ "${ENABLE_WS:-true}" && proto_ports="$proto_ports ${WSS_PORT:-8084}"
  fi
  if role_ emqx; then
    yes_ "${DIRECT_LISTENER:-true}" && PUBLIC_PORTS="$PUBLIC_PORTS $proto_ports"
    [ "$lb_count" -eq 0 ] && PUBLIC_PORTS="$PUBLIC_PORTS ${DASHBOARD_PORT:-18083}"
  fi
  role_ lb && PUBLIC_PORTS="$PUBLIC_PORTS $proto_ports ${DASHBOARD_PORT:-18083} ${LB_STATS_PORT:-8405}"
  PUBLIC_PORTS=$(echo "$PUBLIC_PORTS" | tr ' ' '\n' | awk NF | sort -nu | tr '\n' ' ')
  PEER_PORTS="${DIST_PORT:-4370} ${RPC_PORT:-5369} ${DASHBOARD_PORT:-18083} $base-$((base + 399))"
  PEERS=$(printf '%s\n' "${QIMEN_NODES:-}" | awk 'NF { printf "%s ", $1 }')
  RESERVED_PORTS="${MQTT_PORT:-1883},${MQTTS_PORT:-8883},${WS_PORT:-8083},${WSS_PORT:-8084},${DASHBOARD_PORT:-18083},${LB_STATS_PORT:-8405},${DIST_PORT:-4370},${RPC_PORT:-5369},$base-$((base + 399))"
  if [ -n "${VIP:-}" ] && role_ lb; then KEEPALIVED=1; fi
  # 单机集群：节点之间走内部网络，不用在服务器的防火墙上互相放行；对外只有入口映射出来的端口
  if [ "${QIMEN_LAYOUT:-}" = local ]; then
    PEER_PORTS="" PEERS="" PUBLIC_PORTS=""
    if role_ lb; then PUBLIC_PORTS="$proto_ports ${DASHBOARD_PORT:-18083} ${LB_STATS_PORT:-8405}"; fi
  fi
fi

H=$(hostname)
log()  { echo "[$H] $*"; }
warn() { echo "[$H][WARN] $*" >&2; }
has_role() { case ",$ROLES," in *",$1,"*) return 0 ;; esac; return 1; }

[ "$(id -u)" = 0 ] || { echo "需要 root 权限" >&2; exit 1; }

# ---------- 识别系统 ----------
. /etc/os-release
PKG="" DISTRO=""
for w in $ID ${ID_LIKE:-}; do
  case $w in
    ubuntu) PKG=apt DISTRO=ubuntu; break ;;
    debian) PKG=apt DISTRO=debian; break ;;
    centos|rhel|rocky|almalinux|fedora|ol|anolis|openEuler|kylin) PKG=yum; command -v dnf >/dev/null && PKG=dnf; break ;;
  esac
done
[ -n "$PKG" ] || { echo "不支持的系统：${PRETTY_NAME}（支持 CentOS/Rocky/Alma/RHEL/Anolis、Ubuntu、Debian）" >&2; exit 1; }
log "系统：${PRETTY_NAME}，包管理器：$PKG"

pkg_install() {
  case $PKG in
    apt) DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$@" ;;
    *) $PKG install -y -q "$@" ;;
  esac
}

# ---------- Docker ----------
install_docker() {
  if command -v docker >/dev/null && docker compose version >/dev/null 2>&1; then
    log "Docker 已安装：$(docker --version)"
    command -v curl >/dev/null || { [ "$PKG" = apt ] && apt-get update -q; pkg_install curl; }
    return
  fi
  log "安装 Docker CE（源：${DOCKER_REPO}）"
  if [ "$PKG" = apt ]; then
    apt-get update -q
    pkg_install ca-certificates curl gnupg
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "$DOCKER_REPO/linux/$DISTRO/gpg" -o /etc/apt/keyrings/docker.asc
    chmod a+r /etc/apt/keyrings/docker.asc
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] $DOCKER_REPO/linux/$DISTRO ${UBUNTU_CODENAME:-${VERSION_CODENAME:-}} stable" \
      >/etc/apt/sources.list.d/docker.list
    apt-get update -q
  else
    pkg_install yum-utils curl || pkg_install dnf-plugins-core curl
    curl -fsSL "$DOCKER_REPO/linux/centos/docker-ce.repo" -o /etc/yum.repos.d/docker-ce.repo
    # 国内镜像的 repo 文件内仍指向官方地址，替换为所选源
    sed -i "s#https://download.docker.com#$DOCKER_REPO#g" /etc/yum.repos.d/docker-ce.repo
  fi
  pkg_install docker-ce docker-ce-cli containerd.io docker-compose-plugin
}

configure_docker() {
  # daemon.json 不允许未知字段，用旁路标记文件识别是否由本脚本管理
  local f=/etc/docker/daemon.json marker=/etc/docker/.emqxcluster-managed mirrors="" m new other=""
  mkdir -p /etc/docker
  systemctl enable docker >/dev/null 2>&1
  # 同一台机器上可能还有别的集群工具（ClickHouse / MQ 等）也管理 daemon.json，各自留有 .*-managed 标记。
  # 只能有一个工具负责这个文件，否则两边内容不同，每次 prepare 都会互相改写并重启 Docker。
  # 规则：标记文件按名字排序，排在最前面的那个负责；其余的不改，并去掉自己的标记
  # （旧版本互相改写时会在一台机器上留下好几个标记，不这样定的话每个工具都会以为归别人管）。
  for m in /etc/docker/.*-managed; do
    if [ -f "$m" ]; then other=$m; break; fi
  done
  if [ -f $f ] && [ -n "$other" ] && [ "$other" != "$marker" ]; then
    rm -f $marker
    log "$f 由本机的其他集群工具负责（${other}），保持不变；镜像加速等设置请在那套工具的配置里改"
    systemctl is-active --quiet docker || systemctl start docker
  elif [ -f $f ] && [ ! -f $marker ]; then
    warn "$f 已存在且非本脚本生成，保持不变（建议手动加入 live-restore 与日志轮转配置）"
    systemctl is-active --quiet docker || systemctl start docker
  else
    for m in $REGISTRY_MIRROR; do mirrors="$mirrors${mirrors:+, }\"$m\""; done
    new=$(cat <<EOF
{
  "registry-mirrors": [$mirrors],
  "live-restore": true,
  "log-driver": "json-file",
  "log-opts": { "max-size": "100m", "max-file": "3" }
}
EOF
)
    if [ -f $f ] && [ "$(cat $f)" = "$new" ]; then
      systemctl is-active --quiet docker || systemctl start docker
    else
      printf '%s\n' "$new" >$f
      touch $marker
      systemctl restart docker
    fi
  fi
  log "Docker 就绪：$(docker compose version)"
}

# ---------- 内核与系统调优（百万连接） ----------
# 保留端口（不允许被随机源端口占用）。net.ipv4.ip_local_reserved_ports 整机只有一个值，
# 而同一台机器上可能还装着别的集群（MySQL / Redis 等）也要保留端口，谁后写谁就把别人的覆盖掉。
# 所以各套工具约定写进同一个文件并做合并：文件里已有的 ∪ 内核当前生效的 ∪ 本次需要的。
# 文件名排在其他 99-*.conf 之后，重启后也以它为准。
RESERVED_PORTS_FILE=/etc/sysctl.d/99-zz-reserved-ports.conf
reserve_ports() {
  local want=$1 old cur merged
  old=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RESERVED_PORTS_FILE" 2>/dev/null | tail -n 1 || true)
  cur=$(sysctl -n net.ipv4.ip_local_reserved_ports 2>/dev/null || true)
  merged=$(printf '%s,%s,%s' "$old" "$cur" "$want" | tr -d ' ' | tr ',' '\n' | awk 'NF' | sort -u | paste -sd, -)
  {
    echo "# 各集群部署工具共用：本机需要保留、不允许被随机源端口占用的端口（合并写入，不要手工删减）"
    echo "net.ipv4.ip_local_reserved_ports = $merged"
  } >"$RESERVED_PORTS_FILE"
}

tune_system() {
  local mem_kb pages
  mem_kb=$(awk '/MemTotal/{print $2}' /proc/meminfo)
  pages=$((mem_kb / 4))   # tcp_mem 单位为 4KB 页
  {
    cat <<EOF
# EMQX 集群调优（emqxcluster 生成）
fs.file-max = 8388608
fs.nr_open = 8388608
vm.swappiness = 1
vm.max_map_count = 262144
net.core.somaxconn = 32768
net.core.netdev_max_backlog = 16384
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
net.core.optmem_max = 16777216
net.ipv4.tcp_max_syn_backlog = 16384
net.ipv4.tcp_syncookies = 1
# 每条连接的默认收发缓冲调小到 4KB，百万连接时可省下数 GB 内存；有流量时内核会自动增长
net.ipv4.tcp_rmem = 1024 4096 16777216
net.ipv4.tcp_wmem = 1024 4096 16777216
# TCP 总内存（页）：20% / 30% / 40% 物理内存
net.ipv4.tcp_mem = $((pages * 20 / 100)) $((pages * 30 / 100)) $((pages * 40 / 100))
net.ipv4.tcp_max_tw_buckets = 1048576
net.ipv4.tcp_tw_reuse = 1
net.ipv4.tcp_fin_timeout = 15
net.ipv4.tcp_slow_start_after_idle = 0
net.ipv4.tcp_keepalive_time = 300
net.ipv4.tcp_keepalive_intvl = 30
net.ipv4.tcp_keepalive_probes = 5
net.ipv4.ip_local_port_range = 1024 65535
EOF
    # 保留端口不写在这个文件里，见 reserve_ports（多套集群工具共用一个文件并合并）
    # HAProxy 需要在备机上预先绑定 VIP
    if has_role lb; then echo "net.ipv4.ip_nonlocal_bind = 1"; fi
  } >/etc/sysctl.d/99-emqx.conf

  # 连接跟踪表：Docker 会加载 nf_conntrack，默认 6.5 万条，百万连接时会丢包
  modprobe nf_conntrack 2>/dev/null || true
  echo nf_conntrack >/etc/modules-load.d/emqx.conf
  if [ -d /proc/sys/net/netfilter ]; then
    cat >>/etc/sysctl.d/99-emqx.conf <<'EOF'
net.netfilter.nf_conntrack_max = 4194304
net.netfilter.nf_conntrack_tcp_timeout_established = 7200
net.netfilter.nf_conntrack_tcp_timeout_time_wait = 30
net.netfilter.nf_conntrack_tcp_timeout_close_wait = 60
net.netfilter.nf_conntrack_tcp_timeout_fin_wait = 30
EOF
    echo "options nf_conntrack hashsize=1048576" >/etc/modprobe.d/emqx-conntrack.conf
    [ -w /sys/module/nf_conntrack/parameters/hashsize ] && echo 1048576 >/sys/module/nf_conntrack/parameters/hashsize || true
  fi
  if [ -n "$RESERVED_PORTS" ]; then reserve_ports "$RESERVED_PORTS"; fi
  sysctl --system >/dev/null 2>&1 || warn "部分 sysctl 参数未生效（容器/虚拟化环境可能受限）"

  # 不要往 limits.d 里给登录用户写 nofile：原来这里写 4194304，超过内核 fs.nr_open 的默认值（1048576），
  # pam_limits 一定失败，SSH 登录会直接断开（退出码 254）。EMQX 在容器里，上限在 compose 的 ulimits 里。
  # 以前版本在有的服务器上写过这个文件，这里顺手删掉。
  if [ -f /etc/security/limits.d/99-emqx.conf ]; then
    rm -f /etc/security/limits.d/99-emqx.conf
    log "删掉了以前写的 /etc/security/limits.d/99-emqx.conf（它会让 SSH 登录失败）"
  fi

  # 关闭透明大页（减少 Erlang 内存抖动），CPU 调频设为 performance
  cat >/usr/local/sbin/emqxcluster-tune.sh <<'EOF'
#!/bin/bash
for f in /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag; do
  [ -w "$f" ] && echo never > "$f"
done
for g in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
  [ -w "$g" ] && echo performance > "$g" 2>/dev/null
done
exit 0
EOF
  chmod +x /usr/local/sbin/emqxcluster-tune.sh
  cat >/etc/systemd/system/emqxcluster-tune.service <<'EOF'
[Unit]
Description=EMQX host tuning (disable THP, CPU performance governor)
Before=docker.service
After=sysinit.target

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/emqxcluster-tune.sh
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable --now emqxcluster-tune.service >/dev/null 2>&1 || /usr/local/sbin/emqxcluster-tune.sh

  if [ "$(swapon --show 2>/dev/null | wc -l)" -gt 0 ]; then
    warn "检测到 swap 已开启，已设 swappiness=1；生产环境建议关闭 swap（swapoff -a 并注释 /etc/fstab）"
  fi
  log "内核参数、文件句柄、conntrack、THP 调优完成"
}

# ---------- 时间同步 ----------
ensure_time_sync() {
  if systemctl is-active --quiet chronyd || systemctl is-active --quiet chrony \
     || systemctl is-active --quiet systemd-timesyncd || systemctl is-active --quiet ntpd; then
    log "时间同步服务运行中"
    return
  fi
  log "安装 chrony 时间同步"
  [ "$PKG" = apt ] && apt-get update -q
  pkg_install chrony || { warn "chrony 安装失败，请手动确保节点时间同步"; return; }
  systemctl enable --now chronyd >/dev/null 2>&1 || systemctl enable --now chrony >/dev/null 2>&1 || true
}

# ---------- 目录 ----------
prepare_dirs() {
  if has_role emqx; then
    mkdir -p "$DATA_DIR/data" "$DATA_DIR/log"
    chown -R "$EMQX_UID:$EMQX_UID" "$DATA_DIR"
    if command -v getenforce >/dev/null && [ "$(getenforce)" = Enforcing ]; then
      log "SELinux Enforcing：为数据目录设置容器访问标签"
      chcon -R -t container_file_t "$DATA_DIR" 2>/dev/null || true
    fi
  fi
}

# ---------- 防火墙 ----------
open_ports() {
  local p peer
  if systemctl is-active --quiet firewalld; then
    for p in $PUBLIC_PORTS; do firewall-cmd --permanent --add-port="$p/tcp" >/dev/null; done
    for peer in $PEERS; do
      for p in $PEER_PORTS; do
        firewall-cmd --permanent --add-rich-rule="rule family=ipv4 source address=$peer port port=$p protocol=tcp accept" >/dev/null
      done
    done
    [ "$KEEPALIVED" = 1 ] && firewall-cmd --permanent --add-protocol=vrrp >/dev/null
    firewall-cmd --reload >/dev/null
    log "firewalld 已放行：公开 [$PUBLIC_PORTS]，集群内 [$PEER_PORTS]"
  elif command -v ufw >/dev/null && ufw status 2>/dev/null | grep -q "Status: active"; then
    for p in $PUBLIC_PORTS; do ufw allow "${p/-/:}/tcp" >/dev/null; done
    for peer in $PEERS; do
      for p in $PEER_PORTS; do ufw allow proto tcp from "$peer" to any port "${p/-/:}" >/dev/null; done
    done
    [ "$KEEPALIVED" = 1 ] && { ufw allow proto vrrp from any >/dev/null 2>&1 || true; }
    log "ufw 已放行：公开 [$PUBLIC_PORTS]，集群内 [$PEER_PORTS]"
  else
    log "未检测到启用的 firewalld/ufw，跳过端口放行（云主机请在安全组中放行，见 README 端口表）"
  fi
}

install_keepalived() {
  [ "$KEEPALIVED" = 1 ] || return 0
  if ! command -v keepalived >/dev/null; then
    log "安装 keepalived"
    [ "$PKG" = apt ] && apt-get update -q
    pkg_install keepalived
  fi
  systemctl enable keepalived >/dev/null 2>&1
}

install_docker
configure_docker
tune_system
ensure_time_sync
prepare_dirs
open_ports
install_keepalived
log "节点准备完成"
