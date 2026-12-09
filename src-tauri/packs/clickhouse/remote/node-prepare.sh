#!/usr/bin/env bash
# 在目标节点上以 root 执行：安装 Docker、系统内核调优、创建目录、放行端口。
# 由 deploy.sh prepare 通过 ssh stdin 调用，可重复执行（幂等）。
#
# 参数：
#   --roles ch,keeper,proxy   --data-dir DIR   --keeper-dir DIR
#   --docker-repo URL         --registry-mirror "URL ..."
#   --ports "8123 9000 ..."   --keepalived 0|1
set -euo pipefail

# 参数优先用命令行的；没给时取 Qimen 引擎送来的环境变量（清单里的同名参数与 QIMEN_NODE_ROLES）
ROLES=${ROLES:-${QIMEN_NODE_ROLES:-}} DATA_DIR=${DATA_DIR:-} KEEPER_DIR=${KEEPER_DIR:-}
DOCKER_REPO=${DOCKER_REPO:-https://download.docker.com}
REGISTRY_MIRROR=${REGISTRY_MIRROR:-} PORTS=${PORTS:-} KEEPALIVED=${KEEPALIVED:-0}
while [ $# -gt 0 ]; do
  case $1 in
    --roles) ROLES=$2 ;;
    --data-dir) DATA_DIR=$2 ;;
    --keeper-dir) KEEPER_DIR=$2 ;;
    --docker-repo) DOCKER_REPO=$2 ;;
    --registry-mirror) REGISTRY_MIRROR=$2 ;;
    --ports) PORTS=$2 ;;
    --keepalived) KEEPALIVED=$2 ;;
    *) echo "未知参数 $1" >&2; exit 2 ;;
  esac
  shift 2
done

# 要放行的端口：按本节点的角色从环境变量里算（原来由控制机算好传进来）
if [ -z "$PORTS" ]; then
  case ",$ROLES," in
    *,ch,*) PORTS="$PORTS ${CH_HTTP_PORT:-8123} ${CH_TCP_PORT:-9000} ${CH_INTERSERVER_PORT:-9009} ${CH_METRICS_PORT:-9363}" ;;
  esac
  case ",$ROLES," in
    *,keeper,*) PORTS="$PORTS ${KEEPER_PORT:-9181} ${KEEPER_RAFT_PORT:-9234} ${KEEPER_METRICS_PORT:-9364}" ;;
  esac
  case ",$ROLES," in
    *,proxy,*) PORTS="$PORTS ${PROXY_HTTP_PORT:-8123} ${PROXY_TCP_PORT:-9000} ${PROXY_STATS_PORT:-8405}" ;;
  esac
fi
# 选了 TLS 证书：多出加密的端口
if [ -n "${TLS_CERT:-}" ]; then
  case ",$ROLES," in *,ch,*) PORTS="$PORTS ${CH_HTTPS_PORT:-8443} ${CH_TCP_SECURE_PORT:-9440}" ;; esac
  case ",$ROLES," in *,proxy,*) PORTS="$PORTS ${PROXY_HTTPS_PORT:-8443} ${PROXY_TCP_SECURE_PORT:-9440}" ;; esac
fi
# 单机集群：节点的端口都在各自的内部地址上，服务器上只占入口（proxy）映射出来的那几个
if [ "${QIMEN_LAYOUT:-}" = local ]; then
  PORTS=""
  case ",$ROLES," in
    *,proxy,*)
      PORTS="${PROXY_HTTP_PORT:-8123} ${PROXY_TCP_PORT:-9000} ${PROXY_STATS_PORT:-8405}"
      if [ -n "${TLS_CERT:-}" ]; then PORTS="$PORTS ${PROXY_HTTPS_PORT:-8443} ${PROXY_TCP_SECURE_PORT:-9440}"; fi
      ;;
  esac
fi
# 带 VIP 的 proxy 才装 keepalived
if [ -n "${VIP:-}" ]; then
  case ",$ROLES," in *,proxy,*) KEEPALIVED=1 ;; esac
fi

H=$(hostname)
log()  { echo "[$H] $*"; }
warn() { echo "[$H][WARN] $*" >&2; }
has_role() { case ",$ROLES," in *",$1,"*) return 0 ;; esac; return 1; }

[ "$(id -u)" = 0 ] || { echo "需要 root 权限" >&2; exit 1; }

# ---------- 识别系统 ----------
. /etc/os-release
OS_ID=$ID
OS_LIKE=${ID_LIKE:-}
PKG="" DISTRO=""
for w in $OS_ID $OS_LIKE; do
  case $w in
    ubuntu) PKG=apt DISTRO=ubuntu; break ;;
    debian) PKG=apt DISTRO=debian; break ;;
    centos|rhel|rocky|almalinux|fedora|ol) PKG=yum; command -v dnf >/dev/null && PKG=dnf; break ;;
  esac
done
[ -n "$PKG" ] || { echo "不支持的系统：${PRETTY_NAME}（支持 CentOS/Rocky/Alma/RHEL、Ubuntu、Debian）" >&2; exit 1; }
log "系统：${PRETTY_NAME}，包管理器：$PKG"
if [ "$OS_ID" = centos ] && [ "${VERSION_ID%%.*}" = 7 ]; then
  warn "CentOS 7 已停止维护，系统软件源可能需要切换到 vault 或国内镜像"
fi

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
    return
  fi
  log "安装 Docker CE（源：${DOCKER_REPO}）"
  if [ "$PKG" = apt ]; then
    local distro=$DISTRO
    apt-get update -q
    pkg_install ca-certificates curl gnupg
    install -m 0755 -d /etc/apt/keyrings
    curl -fsSL "$DOCKER_REPO/linux/$distro/gpg" -o /etc/apt/keyrings/docker.asc
    chmod a+r /etc/apt/keyrings/docker.asc
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] $DOCKER_REPO/linux/$distro ${UBUNTU_CODENAME:-${VERSION_CODENAME:-}} stable" \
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
  local f=/etc/docker/daemon.json marker=/etc/docker/.chcluster-managed mirrors="" m new other=""
  mkdir -p /etc/docker
  systemctl enable docker >/dev/null 2>&1
  # 同一台机器上可能还有别的集群工具（EMQX / MQ 等）也管理 daemon.json，各自留有 .*-managed 标记。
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
  "log-opts": { "max-size": "100m", "max-file": "3" },
  "default-ulimits": { "nofile": { "Name": "nofile", "Soft": 262144, "Hard": 262144 } }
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

# ---------- 内核与系统调优 ----------
tune_system() {
  cat >/etc/sysctl.d/99-clickhouse.conf <<'EOF'
# ClickHouse 集群调优（chcluster 生成）
vm.swappiness = 1
vm.max_map_count = 262144
vm.overcommit_memory = 0
vm.dirty_ratio = 10
vm.dirty_background_ratio = 5
fs.file-max = 2097152
fs.aio-max-nr = 1048576
net.core.somaxconn = 65535
net.core.netdev_max_backlog = 65535
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
net.ipv4.tcp_max_syn_backlog = 65535
net.ipv4.tcp_rmem = 4096 87380 16777216
net.ipv4.tcp_wmem = 4096 65536 16777216
net.ipv4.ip_local_port_range = 10240 65000
net.ipv4.tcp_tw_reuse = 1
net.ipv4.tcp_fin_timeout = 15
net.ipv4.tcp_keepalive_time = 300
net.ipv4.tcp_keepalive_intvl = 30
net.ipv4.tcp_keepalive_probes = 5
net.ipv4.ip_nonlocal_bind = 1
EOF
  sysctl --system >/dev/null 2>&1 || warn "部分 sysctl 参数未生效（容器/虚拟化环境可能受限）"

  # 不要往 limits.d 里给登录用户写 nofile：有的系统上 sshd 抬不动这个硬上限，pam_limits 会拒绝开会话
  # （SSH 登录后立刻断开，退出码 254）。ClickHouse 在容器里，上限在 compose 的 ulimits 里。
  # 以前版本在有的服务器上写过这个文件，这里顺手删掉。
  if [ -f /etc/security/limits.d/99-clickhouse.conf ]; then
    rm -f /etc/security/limits.d/99-clickhouse.conf
    log "删掉了以前写的 /etc/security/limits.d/99-clickhouse.conf（它会让 SSH 登录失败）"
  fi

  # 透明大页会导致 ClickHouse 内存抖动，关闭并开机生效；同时把 CPU 调频设为 performance
  cat >/usr/local/sbin/chcluster-tune.sh <<'EOF'
#!/bin/bash
for f in /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag; do
  [ -w "$f" ] && echo never > "$f"
done
for g in /sys/devices/system/cpu/cpu*/cpufreq/scaling_governor; do
  [ -w "$g" ] && echo performance > "$g" 2>/dev/null
done
exit 0
EOF
  chmod +x /usr/local/sbin/chcluster-tune.sh
  cat >/etc/systemd/system/chcluster-tune.service <<'EOF'
[Unit]
Description=ClickHouse host tuning (disable THP, CPU performance governor)
Before=docker.service
After=sysinit.target

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/chcluster-tune.sh
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable --now chcluster-tune.service >/dev/null 2>&1 || /usr/local/sbin/chcluster-tune.sh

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
  [ "$PKG" = apt ] && apt-get update -q
  pkg_install chrony || { warn "chrony 安装失败，请手动确保节点时间同步"; return; }
  systemctl enable --now chronyd >/dev/null 2>&1 || systemctl enable --now chrony >/dev/null 2>&1 || true
}

# ---------- 目录 ----------
prepare_dirs() {
  # 容器内 clickhouse 用户 uid/gid = 101
  if has_role ch; then
    mkdir -p "$DATA_DIR/data" "$DATA_DIR/logs"
    chown -R 101:101 "$DATA_DIR"
  fi
  if has_role keeper; then
    mkdir -p "$KEEPER_DIR/data" "$KEEPER_DIR/logs"
    chown -R 101:101 "$KEEPER_DIR"
  fi
  if command -v getenforce >/dev/null && [ "$(getenforce)" = Enforcing ]; then
    log "SELinux Enforcing：为数据目录设置容器访问标签"
    for d in "$DATA_DIR" "$KEEPER_DIR"; do
      [ -d "$d" ] && chcon -R -t container_file_t "$d" 2>/dev/null || true
    done
  fi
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
    for p in $PORTS; do ufw allow "$p/tcp" >/dev/null; done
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
