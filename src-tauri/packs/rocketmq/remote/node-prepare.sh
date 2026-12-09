#!/usr/bin/env bash
# 在目标节点上以 root 执行：安装 Docker、内核调优、时间同步、创建目录、放行端口、安装 keepalived。
# 由 mq.sh prepare 通过 ssh stdin 调用，可重复执行（幂等）。
#
# 参数：
#   --product kafka|rocketmq|rabbitmq   --dirs "路径:uid ..."   --ports "9092 9093 ..."
#   --docker-repo URL   --registry-mirror "URL ..."   --keepalived 0|1
set -euo pipefail

# 参数优先用命令行的；没给时（由 Qimen 引擎调用）取环境变量：清单里的同名参数与 QIMEN_NODE_ROLES，目录和端口按角色算
PRODUCT="" DIRS="" PORTS="" DOCKER_REPO=${DOCKER_REPO:-https://download.docker.com} REGISTRY_MIRROR=${REGISTRY_MIRROR:-} KEEPALIVED=0
if [ $# -eq 0 ]; then
  PRODUCT=rocketmq
  role_() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
  metrics_() { case "${METRICS_ENABLE:-true}" in yes|y|true|1) return 0 ;; esac; return 1; }
  D=${DATA_DIR:?}
  if role_ namesrv; then
    DIRS="$DIRS $D/controller:3000 $D/logs-namesrv:3000"
    PORTS="$PORTS ${NAMESRV_PORT:-9876} ${CONTROLLER_PORT:-9878}"
  fi
  if role_ broker; then
    DIRS="$DIRS $D/store:3000 $D/logs-broker:3000"
    # BROKER_PORT-2 是 fastRemoting 端口，老版本客户端的 VIP 通道用它
    PORTS="$PORTS ${BROKER_PORT:-10911} $((${BROKER_PORT:-10911} - 2)) ${HA_PORT:-10912}"
    if metrics_; then PORTS="$PORTS ${METRICS_PORT:-5557}"; fi
  fi
  if role_ grpc; then
    DIRS="$DIRS $D/logs-proxy:3000"
    PORTS="$PORTS ${GRPC_PORT:-8081} ${PROXY_REMOTING_PORT:-8082}"
    if metrics_; then PORTS="$PORTS ${PROXY_METRICS_PORT:-5558}"; fi
  fi
  if role_ dashboard; then
    DIRS="$DIRS $D/dashboard:0"
    PORTS="$PORTS ${DASHBOARD_PORT:-8180}"
  fi
  # 单机集群：节点的端口都在各自的内部地址上，服务器上只占对外入口（Proxy、管理界面）映射出来的那几个
  if [ "${QIMEN_LAYOUT:-}" = local ]; then
    PORTS=""
    if role_ grpc; then PORTS="$PORTS ${GRPC_PORT:-8081} ${PROXY_REMOTING_PORT:-8082}"; fi
    if role_ dashboard; then PORTS="$PORTS ${DASHBOARD_PORT:-8180}"; fi
  fi
  DIRS=${DIRS# }
  PORTS=$(echo "$PORTS" | tr ' ' '\n' | awk NF | sort -nu | tr '\n' ' ')
fi
while [ $# -gt 0 ]; do
  case $1 in
    --product) PRODUCT=$2 ;;
    --dirs) DIRS=$2 ;;
    --ports) PORTS=$2 ;;
    --docker-repo) DOCKER_REPO=$2 ;;
    --registry-mirror) REGISTRY_MIRROR=$2 ;;
    --keepalived) KEEPALIVED=$2 ;;
    *) echo "未知参数 $1" >&2; exit 2 ;;
  esac
  shift 2
done
[ -n "$PRODUCT" ] || { echo "缺少 --product" >&2; exit 2; }

H=$(hostname)
log()  { echo "[$H] $*"; }
warn() { echo "[$H][WARN] $*" >&2; }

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

APT_UPDATED=0
pkg_install() {
  case $PKG in
    apt)
      [ $APT_UPDATED = 1 ] || { apt-get update -q >/dev/null; APT_UPDATED=1; }
      DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$@" >/dev/null ;;
    *) $PKG install -y -q "$@" >/dev/null ;;
  esac
}

# ---------- Docker ----------
install_docker() {
  if command -v docker >/dev/null && docker compose version >/dev/null 2>&1; then
    log "Docker 已安装：$(docker --version)"
    return
  fi
  log "安装 Docker CE（源：${DOCKER_REPO}）"
  if [ "$PKG" = apt ]; then
    pkg_install ca-certificates curl gnupg
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "$DOCKER_REPO/linux/$DISTRO/gpg" -o /etc/apt/keyrings/docker.asc
    chmod a+r /etc/apt/keyrings/docker.asc
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] $DOCKER_REPO/linux/$DISTRO ${UBUNTU_CODENAME:-${VERSION_CODENAME:-}} stable" \
      >/etc/apt/sources.list.d/docker.list
    APT_UPDATED=0
  else
    pkg_install yum-utils curl || pkg_install dnf-plugins-core curl
    curl -fsSL "$DOCKER_REPO/linux/centos/docker-ce.repo" -o /etc/yum.repos.d/docker-ce.repo
    # 国内镜像的 repo 文件内仍指向官方地址，替换为所选源
    sed -i "s#https://download.docker.com#$DOCKER_REPO#g" /etc/yum.repos.d/docker-ce.repo
  fi
  pkg_install docker-ce docker-ce-cli containerd.io docker-compose-plugin
}

configure_docker() {
  # daemon.json 不允许未知字段，用旁路标记文件识别是否由本工具管理
  local f=/etc/docker/daemon.json marker=/etc/docker/.mq-managed mirrors="" m new other=""
  mkdir -p /etc/docker
  systemctl enable docker >/dev/null 2>&1
  # 同一台机器上可能还有别的集群工具（ClickHouse / EMQX 等）也管理 daemon.json，各自留有 .*-managed 标记。
  # 只能有一个工具负责这个文件，否则两边内容不同，每次 prepare 都会互相改写并重启 Docker。
  # 规则：标记文件按名字排序，排在最前面的那个负责；其余的不改，并去掉自己的标记
  # （旧版本互相改写时会在一台机器上留下好几个标记，不这样定的话每个工具都会以为归别人管）。
  # （容器自己的 nofile 上限已写在 compose 里，不依赖 daemon.json 的默认值。）
  for m in /etc/docker/.*-managed; do
    if [ -f "$m" ]; then other=$m; break; fi
  done
  if [ -f $f ] && [ -n "$other" ] && [ "$other" != "$marker" ]; then
    rm -f $marker
    log "$f 由本机的其他集群工具负责（${other}），保持不变；镜像加速等设置请在那套工具的配置里改"
    systemctl is-active --quiet docker || systemctl start docker
  elif [ -f $f ] && [ ! -f $marker ]; then
    warn "$f 已存在且非本工具生成，保持不变（建议手动加入 live-restore 与日志轮转配置）"
    systemctl is-active --quiet docker || systemctl start docker
  else
    for m in $REGISTRY_MIRROR; do mirrors="$mirrors${mirrors:+, }\"$m\""; done
    new=$(cat <<EOF
{
  "registry-mirrors": [$mirrors],
  "live-restore": true,
  "log-driver": "json-file",
  "log-opts": { "max-size": "100m", "max-file": "3" },
  "default-ulimits": { "nofile": { "Name": "nofile", "Soft": 655350, "Hard": 655350 } }
}
EOF
)
    if [ -f $f ] && [ "$(cat $f)" = "$new" ]; then
      systemctl is-active --quiet docker || systemctl start docker
    else
      printf '%s\n' "$new" >$f
      touch $marker
      # live-restore 已开启时重启 docker 不影响运行中的容器
      systemctl restart docker
    fi
  fi
  log "Docker 就绪：$(docker compose version)"
}

# ---------- 内核与系统调优 ----------
tune_system() {
  local f=/etc/sysctl.d/99-mq-$PRODUCT.conf
  {
    echo "# $PRODUCT 集群调优（mq-cluster 生成）"
    cat <<'EOF'
vm.swappiness = 1
vm.max_map_count = 655360
fs.file-max = 4194304
fs.nr_open = 4194304
fs.aio-max-nr = 1048576
net.core.somaxconn = 65535
net.core.netdev_max_backlog = 65535
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
net.core.rmem_default = 262144
net.core.wmem_default = 262144
net.ipv4.tcp_rmem = 4096 87380 16777216
net.ipv4.tcp_wmem = 4096 65536 16777216
net.ipv4.tcp_max_syn_backlog = 65535
net.ipv4.ip_local_port_range = 10240 65000
net.ipv4.tcp_tw_reuse = 1
net.ipv4.tcp_fin_timeout = 15
net.ipv4.tcp_slow_start_after_idle = 0
net.ipv4.tcp_keepalive_time = 300
net.ipv4.tcp_keepalive_intvl = 30
net.ipv4.tcp_keepalive_probes = 5
net.ipv4.ip_nonlocal_bind = 1
EOF
    case $PRODUCT in
      kafka|rocketmq)
        # 消息日志顺序写依赖 page cache：后台尽早刷，前台阻塞阈值放宽，避免写入毛刺
        cat <<'EOF'
vm.dirty_background_ratio = 5
vm.dirty_ratio = 60
vm.dirty_expire_centisecs = 3000
vm.overcommit_memory = 1
EOF
        ;;
      rabbitmq)
        cat <<'EOF'
vm.dirty_background_ratio = 5
vm.dirty_ratio = 20
EOF
        ;;
    esac
  } >$f
  sysctl --system >/dev/null 2>&1 || warn "部分 sysctl 参数未生效（容器/虚拟化环境可能受限）"

  # 不要往 limits.d 里给所有登录用户写 nofile / nproc / memlock：有的系统上 sshd 抬不动这个硬上限，
  # pam_limits 会拒绝开会话——SSH 登录成功之后立刻断开（退出码 254，日志：pam_open_session(): Permission denied）。
  # 容器需要的上限在 compose 的 ulimits 里。以前版本在有的服务器上写过这个文件，这里顺手删掉。
  if [ -f /etc/security/limits.d/99-mq.conf ]; then
    rm -f /etc/security/limits.d/99-mq.conf
    log "删掉了以前写的 /etc/security/limits.d/99-mq.conf（它会让 SSH 登录失败）"
  fi

  # 关闭透明大页（JVM / Erlang 延迟抖动），CPU 调频设为 performance，开机生效
  cat >/usr/local/sbin/mq-host-tune.sh <<'EOF'
#!/bin/bash
for f in /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag; do
  [ -w "$f" ] && echo never > "$f"
done
for g in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
  [ -w "$g" ] && echo performance > "$g" 2>/dev/null
done
exit 0
EOF
  chmod +x /usr/local/sbin/mq-host-tune.sh
  cat >/etc/systemd/system/mq-host-tune.service <<'EOF'
[Unit]
Description=MQ host tuning (disable THP, CPU performance governor)
Before=docker.service
After=sysinit.target

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/mq-host-tune.sh
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable --now mq-host-tune.service >/dev/null 2>&1 || /usr/local/sbin/mq-host-tune.sh

  if [ "$(swapon --show 2>/dev/null | wc -l)" -gt 0 ]; then
    warn "检测到 swap 已开启，已设 swappiness=1；生产环境建议关闭 swap（swapoff -a 并注释 /etc/fstab）"
  fi
  log "内核参数、文件句柄、THP 调优完成"
}

# ---------- 时间同步 ----------
ensure_time_sync() {
  if systemctl is-active --quiet chronyd || systemctl is-active --quiet chrony \
     || systemctl is-active --quiet systemd-timesyncd || systemctl is-active --quiet ntpd; then
    log "时间同步服务运行中"
    return
  fi
  log "安装 chrony 时间同步"
  pkg_install chrony || { warn "chrony 安装失败，请手动确保节点时间同步"; return; }
  systemctl enable --now chronyd >/dev/null 2>&1 || systemctl enable --now chrony >/dev/null 2>&1 || true
}

# ---------- 目录 ----------
prepare_dirs() {
  local e d uid
  for e in $DIRS; do
    d=${e%:*} uid=${e##*:}
    mkdir -p "$d"
    # 只在属主不对时递归修改，避免大数据目录每次 prepare 都全量 chown
    [ "$(stat -c %u "$d")" = "$uid" ] || chown -R "$uid:$uid" "$d"
  done
  if command -v getenforce >/dev/null && [ "$(getenforce)" = Enforcing ]; then
    log "SELinux Enforcing：为数据目录设置容器访问标签"
    for e in $DIRS; do chcon -R -t container_file_t "${e%:*}" 2>/dev/null || true; done
  fi
  [ -n "$DIRS" ] && log "数据目录就绪：$(for e in $DIRS; do printf '%s ' "${e%:*}"; done)"
  return 0
}

# ---------- 防火墙 ----------
open_ports() {
  local p
  [ -n "$PORTS" ] || return 0
  if systemctl is-active --quiet firewalld; then
    for p in $PORTS; do firewall-cmd --permanent --add-port="$p/tcp" >/dev/null; done
    if [ "$KEEPALIVED" = 1 ]; then firewall-cmd --permanent --add-protocol=vrrp >/dev/null; fi
    firewall-cmd --reload >/dev/null
    log "firewalld 已放行端口：$PORTS"
  elif command -v ufw >/dev/null && ufw status 2>/dev/null | grep -q "Status: active"; then
    # ufw 端口范围写法为 a:b
    for p in $PORTS; do ufw allow "${p/-/:}/tcp" >/dev/null; done
    if [ "$KEEPALIVED" = 1 ]; then ufw allow proto vrrp from any >/dev/null 2>&1 || true; fi
    log "ufw 已放行端口：$PORTS"
  else
    log "未检测到启用的 firewalld/ufw，跳过端口放行"
  fi
}

install_keepalived() {
  [ "$KEEPALIVED" = 1 ] || return 0
  if ! command -v keepalived >/dev/null; then
    log "安装 keepalived"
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
