#!/usr/bin/env bash
# MySQL InnoDB Cluster 部署包的节点脚本。由 Qimen 的部署引擎经 SSH 标准输入送到节点上以 root 执行。
# 用法：agent.sh <动作> [参数]      动作见文件末尾
#
# 这个文件分四段：
#   一、把引擎送来的参数、服务器清单整理成原脚本用的那些变量
#   二、原 cluster/mysql-cluster 的节点侧库（原样，一个字没改；cluster/tests/pack-mysql-scripts.sh 会核对）
#   三、原来在控制机上做的事（校验、拓扑、选安装包、生成集群管理脚本）——函数是从原脚本里摘出来的
#   四、各个动作
set -e
START_EPOCH=$(date +%s)

# ======== 一、参数 ========
[ -n "${QIMEN_NODE_HOST:-}" ] || { echo "缺少 QIMEN_NODE_HOST（这个脚本要由 Qimen 的部署引擎执行）" >&2; exit 1; }
NODE_HOST=$QIMEN_NODE_HOST
NO_COLOR=1
yes01() { case "${1:-}" in true | yes | 1) echo 1 ;; *) echo 0 ;; esac; }
OS_TUNE=$(yes01 "${OS_TUNE:-true}")
ALLOW_SMALL_CLUSTER=$(yes01 "${ALLOW_SMALL_CLUSTER:-false}")
SSH_PORT=22
: "${VIP:=}" "${VIP_IFACE:=}" "${VIP_PREFIX:=}" "${VRRP_PASSWORD:=}" "${APP_DB:=}" "${APP_USER:=}" "${APP_PASSWORD:=}"
: "${INSTANCE_MEM_MB:=}" "${MEM_LIMIT_MB:=}" "${DISK_TYPE:=}" "${MAX_CONNECTIONS:=}" "${MYCNF_EXTRA:=}" "${TARGET:=}"
# 「内存上限（MB）」（Qimen 新加的）：单节点时是容器的硬上限；集群是安装包 + systemd，没有容器上限可设，
# 这里只用来算 my.cnf。没单独填「每个实例可用内存」时把它当成每实例可用内存（原样的库读的是 INSTANCE_MEM_MB，在这里兜一下）
case "${MEM_LIMIT_MB:-}" in
  '') ;;
  *[!0-9]*) echo "「内存上限（MB）」要填数字" >&2; exit 1 ;;
  *) if [ "$MEM_LIMIT_MB" -gt 0 ] && [ "$MEM_LIMIT_MB" -lt 512 ]; then echo "「内存上限（MB）」至少要 512（MySQL 本身就要这么多内存）；要是不限制就填 0" >&2; exit 1; fi ;;
esac
if [ -z "$INSTANCE_MEM_MB" ] && [ -n "${MEM_LIMIT_MB:-}" ] && [ "$MEM_LIMIT_MB" -gt 0 ]; then INSTANCE_MEM_MB=$MEM_LIMIT_MB; fi
# 只给离线测试用（部署时不会设置）：假定的硬件
if [ -n "${QIMEN_ASSUME_CPU:-}" ]; then FACT_CPU=$QIMEN_ASSUME_CPU; fi
if [ -n "${QIMEN_ASSUME_MEM_MB:-}" ]; then FACT_MEM_MB=$QIMEN_ASSUME_MEM_MB; fi

# 服务器清单（每行「地址 SSH端口 角色 实例端口」）→ DB_NODES（IP:端口 …，顺序就是清单的顺序，第一个是初始主节点）和 ROUTER_NODES
DB_NODES="" ROUTER_NODES="" TOPO_ERR=""
while read -r _h _sp _roles _ports _extra; do
  [ -n "${_h:-}" ] || continue
  if [ -n "${_extra:-}" ]; then TOPO_ERR="${TOPO_ERR}${_h} 的「实例端口」里不能有空格（多个端口用逗号分隔）；"; fi
  case ",$_roles," in
    *,db,*)
      if [ -z "${_ports:-}" ] || [ "$_ports" = - ]; then _ports=3306; fi
      case "$_ports" in
        *[!0-9,]* | ,* | *, | *,,*) TOPO_ERR="${TOPO_ERR}${_h} 的「实例端口」写法不对：${_ports}（应该是 3306 或 3306,3307 这样）；" ;;
        *) for _p in $(echo "$_ports" | tr ',' ' '); do DB_NODES="$DB_NODES $_h:$_p"; done ;;
      esac
      ;;
  esac
  case ",$_roles," in *,router,*) ROUTER_NODES="$ROUTER_NODES $_h" ;; esac
done <<QIMEN_NODES_EOF
${QIMEN_NODES:-}
QIMEN_NODES_EOF

# ======== 二、节点侧库 ========
# ======== 以下原样取自 cluster/mysql-cluster/lib/common.sh ========
#!/usr/bin/env bash
# 公共函数：日志 / 校验 / 数值小工具。
# 中控机和数据库节点共用；中控机可能是 macOS（bash 3.2），不要用关联数组、mapfile、${var,,} 等 bash4 语法。

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  C_RED=$'\033[31m' C_GREEN=$'\033[32m' C_YELLOW=$'\033[33m' C_BLUE=$'\033[36m' C_RESET=$'\033[0m'
else
  C_RED='' C_GREEN='' C_YELLOW='' C_BLUE='' C_RESET=''
fi
LOG_PREFIX=${LOG_PREFIX:-}

_log() {
  local level=$1 color=$2
  shift 2
  printf '%s%s [%s]%s %s%s\n' "$color" "$(date '+%F %T')" "$level" "${LOG_PREFIX:+ $LOG_PREFIX}" "$*" "$C_RESET"
}
log_info()  { _log INFO  "$C_BLUE" "$@"; }
log_ok()    { _log OK    "$C_GREEN" "$@"; }
log_warn()  { _log WARN  "$C_YELLOW" "$@" >&2; }
log_error() { _log ERROR "$C_RED" "$@" >&2; }
DIED=""
die() { log_error "$@"; DIED=1; exit 1; }

# set -e 触发的退出默认没有任何提示：ERR 只记录最后失败的命令（在 $(...) 子 shell 里记录不影响主进程），
# 退出时若不是 die 主动退出，再把它打印出来。ON_EXIT_CLEANUP 为退出时要执行的清理命令。
_on_exit() {
  local rc=$?
  [ -n "${ON_EXIT_CLEANUP:-}" ] && eval "$ON_EXIT_CLEANUP"
  if [ "$rc" -ne 0 ] && [ -z "$DIED" ] && [ -n "${ERR_INFO:-}" ]; then
    log_error "意外退出（${ERR_INFO}，退出码 ${rc}）"
  fi
  exit "$rc"
}
install_err_trap() {
  set -E
  trap 'ERR_INFO="${FUNCNAME[0]:-main}: $BASH_COMMAND"' ERR
  trap _on_exit EXIT
}

is_uint() { case $1 in '' | *[!0-9]*) return 1 ;; *) return 0 ;; esac; }

is_ipv4() {
  local ip=$1 o
  [[ $ip =~ ^[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}$ ]] || return 1
  for o in ${ip//./ }; do
    [ "$o" -le 255 ] || return 1
  done
  return 0
}

# in_list 值 列表...
in_list() {
  local needle=$1 x
  shift
  for x in "$@"; do
    [ "$x" = "$needle" ] && return 0
  done
  return 1
}

count_words() { echo $#; }

min() { if [ "$1" -lt "$2" ]; then echo "$1"; else echo "$2"; fi; }
max() { if [ "$1" -gt "$2" ]; then echo "$1"; else echo "$2"; fi; }
# clamp 值 下限 上限
clamp() { min "$(max "$1" "$2")" "$3"; }

# 生成只含字母数字的随机密码（前缀保证满足常见密码策略：大小写 + 数字 + 符号）
gen_password() {
  local len=${1:-20} p
  p=$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom 2>/dev/null | head -c "$len")
  printf 'Aa1_%s' "$p"
}

# 密码允许的字符：避开引号、反斜杠、$、空格等在 SQL / shell / 配置文件中需要转义的字符
is_safe_password() { [[ $1 =~ ^[A-Za-z0-9_@#%^*+=.,:~!-]{8,64}$ ]]; }

# ip:port 拆分
hp_host() { echo "${1%:*}"; }
hp_port() { echo "${1##*:}"; }

# 用 @KEY@ 占位符渲染模板：render_tpl 模板 KEY=VALUE...
render_tpl() {
  local tpl=$1 kv expr=""
  shift
  for kv in "$@"; do
    expr="${expr}s|@${kv%%=*}@|${kv#*=}|g;"
  done
  sed "$expr" "$tpl"
}
# ======== common.sh 结束 ========

# 密码的要求：字符和上面原样的 is_safe_password 一样，长度放宽到 6～64（用户嫌 8 位起太强制；原样的库不动）
is_ok_password() { [[ $1 =~ ^[A-Za-z0-9_@#%^*+=.,:~!-]{6,64}$ ]]; }

# ======== 以下原样取自 cluster/mysql-cluster/lib/os_detect.sh ========
#!/usr/bin/env bash
# 节点：识别发行版 / 架构 / glibc，安装运行依赖（在线优先，失败时用离线包）。

version_ge() { [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" = "$2" ]; }

detect_os() {
  OS_ID=unknown OS_NAME=unknown
  if [ -r /etc/os-release ]; then
    OS_ID=$(. /etc/os-release && echo "${ID:-unknown}")
    OS_NAME=$(. /etc/os-release && echo "${PRETTY_NAME:-$OS_ID}")
  fi
  if command -v dnf >/dev/null 2>&1; then PKG_MGR=dnf OS_FAMILY=rhel
  elif command -v yum >/dev/null 2>&1; then PKG_MGR=yum OS_FAMILY=rhel
  elif command -v apt-get >/dev/null 2>&1; then PKG_MGR=apt OS_FAMILY=debian
  else PKG_MGR=none OS_FAMILY=unknown
  fi
  ARCH=$(uname -m)
  [ "$ARCH" = arm64 ] && ARCH=aarch64
  GLIBC_VER=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')
  [ -n "$GLIBC_VER" ] || GLIBC_VER=$(ldd --version 2>/dev/null | head -n 1 | grep -oE '[0-9]+\.[0-9]+$' || true)
  if [ -z "$GLIBC_VER" ]; then GLIBC_FLAVOR=""
  elif version_ge "$GLIBC_VER" 2.28; then GLIBC_FLAVOR=2.28
  elif version_ge "$GLIBC_VER" 2.17; then GLIBC_FLAVOR=2.17
  else GLIBC_FLAVOR=""
  fi
  return 0
}

ldconfig_cmd() { if command -v ldconfig >/dev/null 2>&1; then echo ldconfig; else echo /sbin/ldconfig; fi; }
has_lib() { "$(ldconfig_cmd)" -p 2>/dev/null | grep -q "[[:space:]]$1 "; }

# 在线安装（逐个装，单个包名不存在不影响其他包）。仓库不可达时超时返回失败
pkg_install() {
  local p rc=0
  for p in "$@"; do
    case $PKG_MGR in
      dnf | yum) timeout 300 "$PKG_MGR" -y -q install "$p" >/dev/null 2>&1 || rc=1 ;;
      apt)
        if ! DEBIAN_FRONTEND=noninteractive timeout 300 apt-get -y -q -o Acquire::http::Timeout=15 install "$p" >/dev/null 2>&1; then
          if [ -z "${APT_UPDATED:-}" ]; then
            timeout 300 apt-get -q -o Acquire::http::Timeout=15 update >/dev/null 2>&1 || true
            APT_UPDATED=1
          fi
          DEBIAN_FRONTEND=noninteractive timeout 300 apt-get -y -q install "$p" >/dev/null 2>&1 || rc=1
        fi
        ;;
      *) rc=1 ;;
    esac
  done
  return $rc
}

# 安装离线目录里的 rpm / deb：pkg_install_offline <目录>（目录下有 rpm/ 或 deb/ 子目录）
pkg_install_offline() {
  local dir=$1
  case $OS_FAMILY in
    rhel)
      ls "$dir"/rpm/*.rpm >/dev/null 2>&1 || return 1
      log_info "从 $dir/rpm 离线安装"
      if [ "$PKG_MGR" = dnf ]; then dnf -y -q --disablerepo='*' install "$dir"/rpm/*.rpm
      else yum -y -q --disablerepo='*' localinstall "$dir"/rpm/*.rpm
      fi
      ;;
    debian)
      ls "$dir"/deb/*.deb >/dev/null 2>&1 || return 1
      log_info "从 $dir/deb 离线安装"
      dpkg -i "$dir"/deb/*.deb
      ;;
    *) return 1 ;;
  esac
}

# MySQL 通用二进制包需要 libaio、libnuma、xz（解压）
install_deps() {
  detect_os
  local missing="" pkgs="" lib
  has_lib libaio.so.1 || missing="$missing aio"
  has_lib libnuma.so.1 || missing="$missing numa"
  command -v xz >/dev/null 2>&1 || missing="$missing xz"
  if [ -z "$missing" ]; then
    log_info "运行依赖已满足"
    return 0
  fi
  case $OS_FAMILY in
    rhel)
      case $missing in *aio*) pkgs="$pkgs libaio" ;; esac
      case $missing in *numa*) pkgs="$pkgs numactl-libs" ;; esac
      case $missing in *xz*) pkgs="$pkgs xz" ;; esac
      ;;
    debian)
      # Ubuntu 24.04 起 libaio1 改名为 libaio1t64
      case $missing in *aio*) pkgs="$pkgs libaio1t64 libaio1" ;; esac
      case $missing in *numa*) pkgs="$pkgs libnuma1" ;; esac
      case $missing in *xz*) pkgs="$pkgs xz-utils" ;; esac
      ;;
  esac
  log_info "安装依赖:$pkgs"
  # shellcheck disable=SC2086
  pkg_install $pkgs || true
  fix_libaio_t64
  if ! has_lib libaio.so.1 || ! has_lib libnuma.so.1 || ! command -v xz >/dev/null 2>&1; then
    log_warn "在线安装依赖失败，尝试离线包 $OPT_DIR/packages/deps"
    pkg_install_offline "$OPT_DIR/packages/deps" || true
    fix_libaio_t64
  fi
  for lib in libaio.so.1 libnuma.so.1; do
    has_lib "$lib" || die "缺少 ${lib}，且无法自动安装。请把对应 rpm/deb 放到中控机 packages/deps/ 后重试（见 packages/README.md）"
  done
  command -v xz >/dev/null 2>&1 || die "缺少 xz 命令，无法解压安装包"
  log_ok "运行依赖安装完成"
}

# Ubuntu 24.04 的 libaio1t64 只提供 libaio.so.1t64，mysqld 需要 libaio.so.1
fix_libaio_t64() {
  local ldc t64
  has_lib libaio.so.1 && return 0
  ldc=$(ldconfig_cmd)
  t64=$("$ldc" -p 2>/dev/null | awk '/libaio\.so\.1t64 /{print $NF; exit}')
  if [ -n "$t64" ]; then
    ln -sf "$t64" "$(dirname "$t64")/libaio.so.1"
    "$ldc"
    log_info "已创建 libaio.so.1 → $t64 兼容链接"
  fi
  return 0
}
# ======== os_detect.sh 结束 ========

# ======== 以下原样取自 cluster/mysql-cluster/lib/os_tune.sh ========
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
  # 不要往 limits.d 里给用户写 nofile：有的系统上 sshd 抬不动这个硬上限，pam_limits 会拒绝开会话
  # （SSH 登录成功之后立刻断开，退出码 254）。mysqld@ / mysqlrouter 的上限写在各自的 systemd unit 里（LimitNOFILE）。
  # 以前版本在有的服务器上写过这个文件，这里顺手删掉。
  rm -f /etc/security/limits.d/99-mysql-cluster.conf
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
# ======== os_tune.sh 结束 ========

# ======== 以下原样取自 cluster/mysql-cluster/lib/tune.sh ========
#!/usr/bin/env bash
# 硬件探测 + my.cnf 参数自动计算。
# 也会被中控机上的 `deploy.sh render` 调用（可能是 macOS / bash 3.2），可用 FACT_* 变量覆盖探测结果。

detect_hw() {
  if [ -n "${FACT_MEM_MB:-}" ]; then
    HW_MEM_MB=$FACT_MEM_MB
  elif [ -r /proc/meminfo ]; then
    HW_MEM_MB=$(awk '/^MemTotal:/{print int($2 / 1024)}' /proc/meminfo)
  elif sysctl -n hw.memsize >/dev/null 2>&1; then
    HW_MEM_MB=$(($(sysctl -n hw.memsize) / 1024 / 1024))
  else
    HW_MEM_MB=8192
  fi
  HW_CPU=${FACT_CPU:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}
  if [ -n "${FACT_NUMA:-}" ]; then
    HW_NUMA=$FACT_NUMA
  else
    HW_NUMA=$(ls -d /sys/devices/system/node/node[0-9]* 2>/dev/null | wc -l | tr -d ' ')
  fi
  [ "$HW_NUMA" -ge 1 ] 2>/dev/null || HW_NUMA=1
  HW_DISK=${FACT_DISK:-${DISK_TYPE:-}}
  HW_DISK_DEV=""
  detect_disk "$DATA_ROOT"
  return 0
}

# 找到数据目录所在的物理盘，判断 nvme / ssd / hdd
detect_disk() {
  local p=$1 src rota
  while [ ! -e "$p" ] && [ "$p" != / ]; do p=$(dirname "$p"); done
  src=$(df -P "$p" 2>/dev/null | awk 'NR == 2 {print $1}')
  if [ -b "$src" ] && command -v lsblk >/dev/null 2>&1; then
    # -s 反向列出依赖链（分区 → 磁盘，LVM → 物理盘），取第一块 disk
    HW_DISK_DEV=$(lsblk -nrso NAME,TYPE "$src" 2>/dev/null | awk '$2 == "disk" {print $1; exit}')
  fi
  [ -n "$HW_DISK" ] && return 0
  HW_DISK=ssd
  [ -n "$HW_DISK_DEV" ] || return 0
  rota=$(cat "/sys/block/$HW_DISK_DEV/queue/rotational" 2>/dev/null || echo 0)
  case $HW_DISK_DEV in
    nvme*) HW_DISK=nvme ;;
    vd* | xvd*) HW_DISK=ssd ;; # 云盘 / virtio 盘普遍报告 rotational=1，按 SSD 处理
    *) if [ "$rota" = 1 ]; then HW_DISK=hdd; fi ;;
  esac
  return 0
}

# compute_tuning 本机实例数 本机是否有Router(0/1)
compute_tuning() {
  local ninst=${1:-1} has_router=${2:-0} reserve ratio bp chunk
  [ "$ninst" -ge 1 ] || ninst=1

  # ---- 每实例可用内存 / CPU ----
  if [ -n "${INSTANCE_MEM_MB:-}" ]; then
    T_INST_MEM=$INSTANCE_MEM_MB
  else
    reserve=$(clamp $((HW_MEM_MB / 10)) 512 4096)        # 给操作系统 / 页缓存 / 监控预留 10%（512MB-4GB）
    [ "$has_router" = 1 ] && reserve=$((reserve + 512))  # 同机 Router
    T_INST_MEM=$(((HW_MEM_MB - reserve) / ninst))
  fi
  T_INST_MEM=$(max "$T_INST_MEM" 512)
  T_CPU=$(max $((HW_CPU / ninst)) 1)

  # ---- Buffer Pool：小内存机器留更多给连接缓冲 ----
  if [ "$T_INST_MEM" -lt 4096 ]; then ratio=50
  elif [ "$T_INST_MEM" -lt 16384 ]; then ratio=65
  else ratio=75
  fi
  bp=$((T_INST_MEM * ratio / 100))
  T_BP_INST=$(clamp $((bp / 1024)) 1 16)  # 每个 pool 实例至少 1GB
  chunk=$((128 * T_BP_INST))              # innodb_buffer_pool_size 必须是 chunk_size × instances 的整数倍
  T_BP_MB=$(max $((bp / chunk * chunk)) 128)

  # redo 越大写入越平滑，崩溃恢复越慢；取 buffer pool 的 1/4，限制在 512MB-16GB
  T_REDO_MB=$(clamp $((T_BP_MB / 4)) 512 16384)
  if [ "$T_INST_MEM" -ge 8192 ]; then T_LOG_BUF_MB=64; else T_LOG_BUF_MB=32; fi

  # ---- 连接 ----
  # 每连接最坏约 8MB 会话缓冲，按每实例内存的 1/16 估算连接数，限制 300-8000
  T_MAX_CONN=${MAX_CONNECTIONS:-$(clamp $((T_INST_MEM / 16)) 300 8000)}
  T_THREAD_CACHE=$(clamp $((T_MAX_CONN / 8)) 64 1024)
  T_BACK_LOG=$(min "$T_MAX_CONN" 65535)
  T_TOC=$(clamp $((T_MAX_CONN * 2)) 2000 16000)
  T_TDC=$(max 2000 $((T_TOC / 2)))
  T_OPEN_FILES=$(max 65535 $((T_TOC * 2 + T_MAX_CONN + 1000)))
  if [ "$T_INST_MEM" -ge 16384 ]; then T_TMP_MB=64; else T_TMP_MB=32; fi

  # ---- IO ----
  case $HW_DISK in
    nvme) T_IO=10000 T_IO_MAX=20000 T_NEIGHBORS=0 ;;
    hdd) T_IO=400 T_IO_MAX=2000 T_NEIGHBORS=1 ;;
    *) T_IO=4000 T_IO_MAX=8000 T_NEIGHBORS=0 ;;
  esac
  T_IO_THREADS=$(clamp $((T_CPU / 2)) 4 16)
  if [ "$T_CPU" -ge 4 ]; then T_PURGE=4; else T_PURGE=2; fi

  # ---- 复制：并行回放线程 ----
  T_APPLIER=$(clamp "$T_CPU" 4 32)

  if [ "$HW_NUMA" -gt 1 ]; then T_NUMA=ON; else T_NUMA=OFF; fi
  return 0
}

# render_mycnf 端口 server_id report_host 本机实例数 本机是否有Router
render_mycnf() {
  local port=$1 sid=$2 rhost=$3 ninst=$4 has_router=$5
  local d="$DATA_ROOT/$port" tz_line=""
  detect_hw
  compute_tuning "$ninst" "$has_router"
  [ -n "$DEFAULT_TIME_ZONE" ] && tz_line="default_time_zone = '$DEFAULT_TIME_ZONE'"
  cat <<EOF
# =====================================================================
# MySQL $MYSQL_VERSION  实例 $rhost:$port —— 由 mysql-cluster/deploy.sh 生成
# 生成时间: $(date '+%F %T')
# 硬件: CPU ${HW_CPU} 核 / 内存 ${HW_MEM_MB} MB / 数据盘 ${HW_DISK}${HW_DISK_DEV:+ ($HW_DISK_DEV)} / NUMA 节点 ${HW_NUMA}
# 本机实例数 ${ninst}，本实例分配: 内存 ${T_INST_MEM} MB，CPU ${T_CPU} 核
# 组复制相关参数由 MySQL Shell 管理（持久化在 data/mysqld-auto.cnf），不要写在这里
# 修改后重启生效: systemctl restart mysqld@${port}（先在从节点上做，主节点最后做或先 switchover）
# =====================================================================
[client]
port = $port
socket = $d/run/mysql.sock
default-character-set = $CHARACTER_SET

[mysql]
no-auto-rehash

[mysqld]
# ---------------- 基础 ----------------
user = mysql
port = $port
bind_address = *
basedir = $BASE_DIR
datadir = $d/data
socket = $d/run/mysql.sock
pid_file = $d/run/mysqld.pid
tmpdir = $d/tmp
log_error = $d/log/error.log
log_timestamps = SYSTEM
server_id = $sid
report_host = $rhost
report_port = $port
# 独立管理端口（只监听本机）：连接打满时 root 仍可登录排障
admin_address = 127.0.0.1
admin_port = $((port + 20000))
mysqlx_port = $((port + 30000))
mysqlx_socket = $d/run/mysqlx.sock
character_set_server = $CHARACTER_SET
collation_server = $COLLATION
$tz_line
lower_case_table_names = $LOWER_CASE_TABLE_NAMES
transaction_isolation = $TRANSACTION_ISOLATION
skip_name_resolve = ON
local_infile = OFF
# 老驱动（mysql-connector-j 8.0.x 且 useSSL=false）连 caching_sha2_password 会报 Public Key Retrieval is not allowed；
# 8.4 默认关掉了 mysql_native_password，这里打开（9.x 不认这个选项时 loose- 只警告）
loose-mysql_native_password = ON
default_storage_engine = InnoDB
# 组复制只支持 InnoDB
disabled_storage_engines = "MyISAM,BLACKHOLE,FEDERATED,ARCHIVE,MEMORY"

# ---------------- 连接 ----------------
max_connections = $T_MAX_CONN
max_connect_errors = 1000000
back_log = $T_BACK_LOG
thread_cache_size = $T_THREAD_CACHE
table_open_cache = $T_TOC
table_open_cache_instances = 16
table_definition_cache = $T_TDC
open_files_limit = $T_OPEN_FILES
max_allowed_packet = 64M
wait_timeout = 1800
interactive_timeout = 1800

# ---------------- 会话缓冲（按连接分配，不宜过大） ----------------
sort_buffer_size = 2M
join_buffer_size = 2M
read_buffer_size = 1M
read_rnd_buffer_size = 2M
tmp_table_size = ${T_TMP_MB}M
max_heap_table_size = ${T_TMP_MB}M

# ---------------- binlog / GTID（组复制必需） ----------------
log_bin = $d/binlog/mysql-bin
log_bin_index = $d/binlog/mysql-bin.index
relay_log = $d/relaylog/relay-bin
relay_log_index = $d/relaylog/relay-bin.index
relay_log_recovery = ON
gtid_mode = ON
enforce_gtid_consistency = ON
log_replica_updates = ON
binlog_row_image = FULL
binlog_cache_size = 1M
binlog_expire_logs_seconds = $((BINLOG_EXPIRE_DAYS * 86400))
# "双 1"：主库宕机不丢已提交事务
sync_binlog = 1
# 8.4 默认用 WRITESET 计算事务依赖（binlog_transaction_dependency_tracking 已移除），并行回放效果最好
replica_parallel_workers = $T_APPLIER
replica_preserve_commit_order = ON

# ---------------- InnoDB ----------------
innodb_buffer_pool_size = ${T_BP_MB}M
innodb_buffer_pool_instances = $T_BP_INST
innodb_buffer_pool_dump_at_shutdown = ON
innodb_buffer_pool_load_at_startup = ON
innodb_redo_log_capacity = ${T_REDO_MB}M
innodb_log_buffer_size = ${T_LOG_BUF_MB}M
innodb_flush_log_at_trx_commit = 1
innodb_flush_method = O_DIRECT
innodb_io_capacity = $T_IO
innodb_io_capacity_max = $T_IO_MAX
innodb_flush_neighbors = $T_NEIGHBORS
innodb_read_io_threads = $T_IO_THREADS
innodb_write_io_threads = $T_IO_THREADS
innodb_purge_threads = $T_PURGE
innodb_page_cleaners = $T_BP_INST
innodb_open_files = $T_TOC
innodb_thread_concurrency = 0
innodb_print_all_deadlocks = ON
loose-innodb_numa_interleave = $T_NUMA

# ---------------- 组复制补充参数（插件由 MySQL Shell 加载，loose- 前缀避免加载前报错） ----------------
loose-group_replication_transaction_size_limit = 150000000

# ---------------- 慢日志 / 监控 ----------------
slow_query_log = ON
slow_query_log_file = $d/log/slow.log
long_query_time = 1
log_slow_extra = ON
performance_schema = ON
EOF
  if [ -n "$MYCNF_EXTRA" ]; then
    printf '\n# ---------------- 自定义（cluster.conf 中的 MYCNF_EXTRA，覆盖上面的同名参数） ----------------\n%s\n' "$MYCNF_EXTRA"
  fi
}
# ======== tune.sh 结束 ========

# ======== 以下原样取自 cluster/mysql-cluster/lib/install.sh ========
#!/usr/bin/env bash
# 节点：安装 MySQL Server / Shell，初始化并启动实例，创建集群管理账号。

PKG_CACHE="$OPT_DIR/packages"
SHELL_LINK=/usr/local/mysql-shell
ROUTER_BASE=/usr/local/mysql-router
CRED_DIR=/root/.mysql-cluster

nologin_shell() {
  local s
  for s in /usr/sbin/nologin /sbin/nologin; do
    [ -x "$s" ] && { echo "$s"; return 0; }
  done
  echo /bin/false
}

ensure_system_user() {
  getent group "$1" >/dev/null 2>&1 || groupadd -r "$1"
  id -u "$1" >/dev/null 2>&1 || useradd -r -g "$1" -s "$(nologin_shell)" -d /nonexistent -M "$1"
}

# install_tarball 安装包文件名 软链接 校验用的可执行文件
install_tarball() {
  local file=$1 link=$2 bin=$3 name dir top cur
  name=${file%.tar.xz}
  name=${name%.tar.gz}
  dir="$OPT_DIR/$name"
  if [ ! -x "$dir/$bin" ]; then
    [ -f "$PKG_CACHE/$file" ] || die "安装包不存在: $PKG_CACHE/$file"
    log_info "解压 $file ..."
    rm -rf "$dir.tmp"
    mkdir -p "$dir.tmp"
    tar -xf "$PKG_CACHE/$file" -C "$dir.tmp" || die "解压失败: $file"
    top=$(ls -1 "$dir.tmp" | head -n 1)
    rm -rf "$dir"
    mv "$dir.tmp/$top" "$dir"
    rm -rf "$dir.tmp"
  fi
  if [ -L "$link" ]; then
    cur=$(readlink "$link")
    if [ "$cur" != "$dir" ]; then
      log_warn "$link 当前指向 ${cur}，未自动切换到 ${dir}（升级请按 README 的滚动升级步骤）"
    fi
  elif [ -e "$link" ]; then
    die "$link 已存在且不是本工具创建的软链接（机器上有别的 MySQL 安装？），请先处理"
  else
    ln -s "$dir" "$link"
  fi
  return 0
}

check_binary() {
  local bin=$1 missing
  missing=$(ldd "$bin" 2>/dev/null | awk '/not found/{print $1}' | tr '\n' ' ')
  [ -z "$missing" ] || die "$bin 缺少动态库: $missing"
}

# install_mysql 服务端安装包 Shell安装包
install_mysql() {
  install_deps
  ensure_system_user mysql
  install_tarball "$1" "$BASE_DIR" bin/mysqld
  install_tarball "$2" "$SHELL_LINK" bin/mysqlsh
  check_binary "$BASE_DIR/bin/mysqld"
  cat >/etc/profile.d/mysql-cluster.sh <<EOF
# 由 mysql-cluster/deploy.sh 生成
export PATH=$BASE_DIR/bin:$SHELL_LINK/bin:$ROUTER_BASE/bin:\$PATH
EOF
  render_tpl "$AGENT_DIR/templates/mysqld@.service" BASE_DIR="$BASE_DIR" DATA_ROOT="$DATA_ROOT" \
    >/etc/systemd/system/mysqld@.service
  systemctl daemon-reload
  log_ok "已安装 $("$BASE_DIR/bin/mysqld" --version 2>/dev/null | sed 's/^.*Ver //')"
}

inst_dir() { echo "$DATA_ROOT/$1"; }
inst_sock() { echo "$DATA_ROOT/$1/run/mysql.sock"; }

# 以 root 通过 socket 执行 SQL（密码放在 600 权限的文件里，不出现在命令行）
mysql_root() {
  local port=$1
  shift
  "$BASE_DIR/bin/mysql" --defaults-extra-file="$CRED_DIR/$port.cnf" -N -B "$@"
}

write_client_cnf() {
  local port=$1
  mkdir -p "$CRED_DIR"
  chmod 700 "$CRED_DIR"
  (umask 077 && cat >"$CRED_DIR/$port.cnf" <<EOF
[client]
user = root
password = "$ROOT_PASSWORD"
socket = $(inst_sock "$port")
EOF
  )
  cat >"/usr/local/bin/mysql-$port" <<EOF
#!/bin/sh
# 由 mysql-cluster/deploy.sh 生成：以 root 登录本机 $port 实例
exec $BASE_DIR/bin/mysql --defaults-extra-file=$CRED_DIR/$port.cnf "\$@"
EOF
  chmod 700 "/usr/local/bin/mysql-$port"
}

wait_mysql_up() {
  local port=$1 timeout=${2:-600} i=0
  while [ "$i" -lt "$timeout" ]; do
    if [ -S "$(inst_sock "$port")" ] && "$BASE_DIR/bin/mysqladmin" --no-defaults -S "$(inst_sock "$port")" ping >/dev/null 2>&1; then
      return 0
    fi
    if systemctl is-failed --quiet "mysqld@$port"; then
      return 1
    fi
    sleep 2
    i=$((i + 2))
  done
  return 1
}

# setup_instance 端口 server_id 本机实例数 本机是否有Router
setup_instance() {
  local port=$1 sid=$2 ninst=$3 has_router=$4 d cnf sub
  d=$(inst_dir "$port")
  cnf="$d/my.cnf"
  mkdir -p "$d"
  for sub in data binlog relaylog log tmp run; do
    mkdir -p "$d/$sub"
    chown mysql:mysql "$d/$sub"
    chmod 750 "$d/$sub"
  done
  chown mysql:mysql "$d"

  if [ -f "$cnf" ]; then
    render_mycnf "$port" "$sid" "$NODE_HOST" "$ninst" "$has_router" >"$cnf.new"
    if diff -q <(grep -v '^#' "$cnf") <(grep -v '^#' "$cnf.new") >/dev/null; then
      rm -f "$cnf.new"
    else
      log_warn "$cnf 已存在，未覆盖；按当前硬件重新计算的配置在 $cnf.new，可 diff 对比后手动替换并重启"
    fi
  else
    render_mycnf "$port" "$sid" "$NODE_HOST" "$ninst" "$has_router" >"$cnf"
    log_info "已生成 $cnf"
  fi
  chown root:mysql "$cnf"
  chmod 640 "$cnf"

  if [ ! -f "$d/data/mysql.ibd" ]; then
    [ -z "$(ls -A "$d/data")" ] || die "$d/data 非空但不是 MySQL 数据目录，请人工确认后清空"
    log_info "初始化数据目录 $d/data ..."
    if ! "$BASE_DIR/bin/mysqld" --defaults-file="$cnf" --initialize-insecure --user=mysql; then
      tail -n 30 "$d/log/error.log" >&2 2>/dev/null || true
      die "实例 $port 初始化失败"
    fi
  fi

  systemctl enable "mysqld@$port" >/dev/null 2>&1
  systemctl start "mysqld@$port"
  if ! wait_mysql_up "$port" 900; then
    tail -n 50 "$d/log/error.log" >&2 2>/dev/null || true
    die "实例 $port 启动失败，见 $d/log/error.log"
  fi
  log_ok "实例 $port 已启动"

  write_client_cnf "$port"
  secure_instance "$port"
}

secure_instance() {
  local port=$1 sock ro rh au
  sock=$(inst_sock "$port")
  rh=${ROOT_HOST:-%}
  if mysql_root "$port" -e "SELECT 1" >/dev/null 2>&1; then
    :
  elif "$BASE_DIR/bin/mysql" --no-defaults -S "$sock" -uroot --skip-password -e "SELECT 1" >/dev/null 2>&1; then
    log_info "设置 root 密码"
    "$BASE_DIR/bin/mysql" --no-defaults -S "$sock" -uroot --skip-password <<EOF || die "设置 root 密码失败"
SET SESSION sql_log_bin = 0;
ALTER USER 'root'@'localhost' IDENTIFIED BY '$ROOT_PASSWORD';
SET SESSION sql_log_bin = 1;
EOF
  else
    die "实例 $port 的 root 无法登录（密码与 credentials.conf 不一致？可查看 $CRED_DIR/$port.cnf）"
  fi

  # 已加入集群（或曾经加入、现为只读）的实例：账号由集群同步，不再在本地改动，避免数据分叉
  ro=$(mysql_root "$port" -e "SELECT @@super_read_only + (SELECT COUNT(*) FROM performance_schema.replication_group_members WHERE MEMBER_ID = @@server_uuid AND MEMBER_STATE IN ('ONLINE', 'RECOVERING'))")
  if [ "$ro" != 0 ]; then
    log_info "实例 $port 已是集群成员或为只读，跳过账号初始化"
    return 0
  fi
  # 老驱动（mysql-connector-j 8.0.x 且 useSSL=false）连 caching_sha2_password 会报 Public Key Retrieval is not allowed；
  # my.cnf 里打开了 mysql_native_password（loose-mysql_native_password = ON 并已重启）时账号就用它，不然按默认方式
  au="IDENTIFIED BY"
  if [ "$(mysql_root "$port" -e "SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'mysql_native_password' AND PLUGIN_STATUS = 'ACTIVE';" 2>/dev/null | tr -d '[:space:]')" = 1 ]; then
    au="IDENTIFIED WITH mysql_native_password BY"
  else
    log_warn "实例 $port 还没有启用 mysql_native_password（my.cnf 里要有 loose-mysql_native_password = ON 并重启）：账号按默认方式建，不走 SSL 的 JDBC 连接串要加 allowPublicKeyRetrieval=true"
  fi
  # sql_log_bin=0：不产生 GTID，避免加入集群时被判为"多余事务"
  mysql_root "$port" <<EOF || die "创建集群管理账号失败"
SET SESSION sql_log_bin = 0;
ALTER USER 'root'@'localhost' $au '$ROOT_PASSWORD';
CREATE USER IF NOT EXISTS '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' $au '$CLUSTER_ADMIN_PASSWORD';
ALTER USER '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' $au '$CLUSTER_ADMIN_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO '$CLUSTER_ADMIN_USER'@'$ADMIN_HOST' WITH GRANT OPTION;
SET SESSION sql_log_bin = 1;
EOF
  if [ "$rh" != localhost ]; then
    mysql_root "$port" <<EOF || die "设置 root 的远程登录失败"
SET SESSION sql_log_bin = 0;
CREATE USER IF NOT EXISTS 'root'@'$rh' $au '$ROOT_PASSWORD';
ALTER USER 'root'@'$rh' $au '$ROOT_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO 'root'@'$rh' WITH GRANT OPTION;
SET SESSION sql_log_bin = 1;
EOF
  fi
  if [ "$rh" = localhost ]; then
    log_ok "实例 $port 账号初始化完成（root 只能在本机登录；集群管理账号 $CLUSTER_ADMIN_USER@'$ADMIN_HOST'）"
  else
    log_ok "实例 $port 账号初始化完成（root 本机和 $rh 都能登录；集群管理账号 $CLUSTER_ADMIN_USER@'$ADMIN_HOST'）"
  fi
}

stop_instance() {
  local port=$1
  systemctl disable --now "mysqld@$port" >/dev/null 2>&1 || true
  log_ok "实例 $port 已停止并取消开机自启（数据保留在 $(inst_dir "$port")）"
}

run_shell_js() {
  local js="$AGENT_DIR/job.js"
  [ -f "$js" ] || die "缺少 job.js"
  [ -x "$SHELL_LINK/bin/mysqlsh" ] || die "本机没有安装 MySQL Shell"
  "$SHELL_LINK/bin/mysqlsh" --no-wizard --js --file "$js"
}

agent_download() {
  local file=$1 url dest
  shift
  dest="$PKG_CACHE/$file"
  mkdir -p "$PKG_CACHE"
  if [ -f "$dest" ]; then
    log_info "本机已有 $file"
    return 0
  fi
  for url in "$@"; do
    log_info "节点直接下载 $url"
    if command -v curl >/dev/null 2>&1; then
      curl -fsSL --connect-timeout 15 --retry 2 -o "$dest.part" "$url" || { rm -f "$dest.part"; continue; }
    else
      wget -q -T 15 -t 2 -O "$dest.part" "$url" || { rm -f "$dest.part"; continue; }
    fi
    if tar -tf "$dest.part" >/dev/null 2>&1; then
      mv -f "$dest.part" "$dest"
      log_ok "已下载 $file"
      return 0
    fi
    rm -f "$dest.part"
  done
  die "无法下载 ${file}。请在能上网的机器下载后放到中控机 packages/ 目录（见 packages/README.md）"
}

safe_rm_rf() {
  local p=$1
  case $p in
    / | /data | /opt | /usr | /usr/local | /root | /etc | /var | '') die "拒绝删除危险路径: '$p'" ;;
  esac
  rm -rf "$p"
}

# agent_uninstall 是否清除数据(0/1) 是否Router(0/1) 端口...
agent_uninstall() {
  local purge=$1 has_router=$2 port
  shift 2
  for port in "$@"; do
    systemctl disable --now "mysqld@$port" >/dev/null 2>&1 || true
    rm -f "/usr/local/bin/mysql-$port"
    if [ "$purge" = 1 ]; then
      is_uint "$port" || die "端口不合法: $port"
      safe_rm_rf "$(inst_dir "$port")"
      rm -f "$CRED_DIR/$port.cnf"
      log_info "实例 $port 已停止并删除数据"
    else
      log_info "实例 $port 已停止（数据保留）"
    fi
  done
  if [ "$has_router" = 1 ]; then
    systemctl disable --now mysqlrouter >/dev/null 2>&1 || true
    rm -f /etc/systemd/system/mysqlrouter.service
    [ "$purge" = 1 ] && safe_rm_rf "$ROUTER_DIR"
    log_info "Router 已停止"
  fi
  # 只停掉、移走本集群自己的 keepalived 配置：同机别的集群（包括另一套 MySQL 集群）的 VIP 不能动
  if [ "$(keepalived_conf_owner)" = "$(keepalived_owner)" ]; then
    systemctl disable --now keepalived >/dev/null 2>&1 || true
    mv -f /etc/keepalived/keepalived.conf "/etc/keepalived/keepalived.conf.removed.$(date +%s)"
    log_info "keepalived 已停止"
  fi
  if [ "$purge" = 1 ]; then
    local l
    for l in "$BASE_DIR" "$SHELL_LINK" "$ROUTER_BASE"; do
      [ -L "$l" ] && rm -f "$l"
    done
    rm -rf "$OPT_DIR"/mysql-[0-9]* "$OPT_DIR"/mysql-shell-* "$OPT_DIR"/mysql-router-*
    if ! ls "$DATA_ROOT"/*/my.cnf >/dev/null 2>&1; then
      rm -f /etc/systemd/system/mysqld@.service /etc/profile.d/mysql-cluster.sh
    fi
  fi
  systemctl daemon-reload
  log_ok "卸载完成"
}
# ======== install.sh 结束 ========

# ======== 以下原样取自 cluster/mysql-cluster/lib/router.sh ========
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
# ======== router.sh 结束 ========

# ======== 以下原样取自 cluster/mysql-cluster/lib/keepalived.sh ========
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
# ======== keepalived.sh 结束 ========

# ======== 三、原来在控制机上做的事 ========
# ---- 以下函数取自 cluster/mysql-cluster/lib/config.sh（只改了几句提示里的说法）----
ROUTER_PORTS="6446 6447 6448 6449 6450 8443"   # 读写 / 只读 / X读写 / X只读 / 读写分离 / REST

set_defaults() {
  : "${CLUSTER_NAME:=prod_cluster}"
  : "${VRRP_ROUTER_ID:=53}"
  : "${SSH_USER:=root}" "${SSH_PORT:=22}"
  : "${INSTALL_MODE:=auto}" "${MYSQL_VERSION:=8.4.6}" "${MYSQL_MIRROR:=https://cdn.mysql.com/Downloads}"
  : "${OPT_DIR:=/opt/mysql}" "${BASE_DIR:=/usr/local/mysql}" "${DATA_ROOT:=/data/mysql}" "${ROUTER_DIR:=/data/mysqlrouter}"
  : "${CLUSTER_ADMIN_USER:=clusteradmin}" "${ADMIN_HOST:=%}" "${ROUTER_USER:=mysqlrouter}" "${APP_HOST:=%}" "${ROOT_HOST:=%}"
  : "${LOWER_CASE_TABLE_NAMES:=0}" "${CHARACTER_SET:=utf8mb4}" "${COLLATION:=utf8mb4_0900_ai_ci}"
  : "${TRANSACTION_ISOLATION:=READ-COMMITTED}" "${BINLOG_EXPIRE_DAYS:=7}" "${ROUTER_MAX_CONNECTIONS:=20000}"
  : "${MGR_CONSISTENCY:=BEFORE_ON_PRIMARY_FAILOVER}" "${MGR_EXPEL_TIMEOUT:=5}" "${MGR_AUTO_REJOIN_TRIES:=3}"
  : "${OS_TUNE:=1}" "${FIREWALL_ACTION:=open}" "${SELINUX_ACTION:=permissive}" "${PARALLEL:=1}"
  DEFAULT_TIME_ZONE=${DEFAULT_TIME_ZONE-+08:00}
  # 统一成单行空格分隔
  DB_NODES=$(echo $DB_NODES)
  ROUTER_NODES=$(echo $ROUTER_NODES)
}

validate_config() {
  local hp h p n=0 sids="" sid hosts_seen="" errs=0
  err() { log_error "配置错误: $*"; errs=$((errs + 1)); }

  [[ $CLUSTER_NAME =~ ^[A-Za-z0-9_][A-Za-z0-9_.-]{0,62}$ ]] || err "CLUSTER_NAME 只能包含字母数字 _ . -"
  case $INSTALL_MODE in auto | offline | online) ;; *) err "INSTALL_MODE 只能是 auto/offline/online" ;; esac
  [[ $MYSQL_VERSION =~ ^8\.[0-9]+\.[0-9]+$ ]] || err "MYSQL_VERSION 格式应为 8.4.x"

  [ -n "$DB_NODES" ] || err "至少要有一台数据库服务器"
  for hp in $DB_NODES; do
    n=$((n + 1))
    h=$(hp_host "$hp") p=$(hp_port "$hp")
    if [ "$h:$p" != "$hp" ] || ! is_ipv4 "$h" || ! is_uint "$p"; then
      err "DB_NODES 中的 '$hp' 格式应为 IP:端口"
      continue
    fi
    if [ "$p" -lt 1025 ] || [ "$p" -gt 35535 ]; then err "$hp 端口需在 1025-35535 之间"; fi
    if in_list "$p" $ROUTER_PORTS; then err "$hp 端口与 Router 端口（${ROUTER_PORTS}）冲突"; fi
    if in_list "$hp" $hosts_seen; then err "DB_NODES 中 $hp 重复"; fi
    hosts_seen="$hosts_seen $hp"
    sid=$(server_id_of "$h" "$p")
    if in_list "$sid" $sids; then err "$hp 计算出的 server_id 与其他实例冲突，请调整端口"; fi
    sids="$sids $sid"
  done
  if [ "$n" -gt 9 ]; then err "组复制最多 9 个成员，当前 $n 个"; fi
  if [ "$n" -lt 3 ] && [ "${ALLOW_SMALL_CLUSTER:-0}" != 1 ]; then
    err "至少需要 3 个实例才能容忍 1 个故障（测试环境可在部署参数里勾选「允许少于 3 个实例」）"
  fi
  if [ $((n % 2)) -eq 0 ]; then
    log_warn "实例数为偶数（${n}），容错能力与 $((n - 1)) 个相同，建议用奇数"
  fi
  local nhosts
  nhosts=$(count_words $(db_hosts))
  if [ "$nhosts" -eq 1 ] && [ "$n" -gt 1 ]; then
    log_warn "所有实例都在同一台机器上：只能防实例故障，不能防机器故障"
  elif [ "$nhosts" -gt 1 ]; then
    for h in $(db_hosts); do
      if [ $(( $(count_words $(host_ports "$h")) * 2 )) -ge "$n" ]; then
        log_warn "$h 上的实例数占了一半或以上，这台机器宕机会导致集群失去多数派、无法写入"
      fi
    done
  fi

  for h in $ROUTER_NODES; do
    is_ipv4 "$h" || err "ROUTER_NODES 中的 '$h' 不是合法 IP"
  done
  if [ -n "$VIP" ]; then
    is_ipv4 "$VIP" || err "VIP '$VIP' 不是合法 IP"
    if [ "$(count_words $ROUTER_NODES)" -lt 2 ]; then err "配置 VIP 至少需要 2 台 Router 服务器"; fi
    if ! is_uint "$VRRP_ROUTER_ID" || [ "$VRRP_ROUTER_ID" -lt 1 ] || [ "$VRRP_ROUTER_ID" -gt 255 ]; then
      err "VRRP_ROUTER_ID 需在 1-255 之间"
    fi
  fi

  for var in ROOT_PASSWORD CLUSTER_ADMIN_PASSWORD ROUTER_PASSWORD; do
    eval "val=\$$var"
    is_ok_password "$val" || err "$var 长度需 6-64，且只能包含字母数字和 _@#%^*+=.,:~!-"
  done
  [[ $VRRP_PASSWORD =~ ^[A-Za-z0-9_]{1,8}$ ]] || err "VRRP_PASSWORD 只能是 1-8 位字母数字"
  [[ $CLUSTER_ADMIN_USER =~ ^[A-Za-z0-9_]{1,32}$ ]] || err "CLUSTER_ADMIN_USER 只能包含字母数字下划线"
  [[ $ROUTER_USER =~ ^[A-Za-z0-9_]{1,32}$ ]] || err "ROUTER_USER 只能包含字母数字下划线"
  [[ $ADMIN_HOST =~ ^[A-Za-z0-9.%_:-]+$ ]] || err "ADMIN_HOST 格式不合法"
  if [ -n "${APP_USER:-}" ]; then
    [[ $APP_USER =~ ^[A-Za-z0-9_]{1,32}$ ]] || err "APP_USER 只能包含字母数字下划线"
    [[ ${APP_DB:-} =~ ^[A-Za-z0-9_]{1,64}$ ]] || err "设置了 APP_USER 时 APP_DB 也必须设置（字母数字下划线）"
    [[ $APP_HOST =~ ^[A-Za-z0-9.%_:-]+$ ]] || err "APP_HOST 格式不合法"
    is_ok_password "$APP_PASSWORD" || err "APP_PASSWORD 长度需 6-64，且只能包含字母数字和 _@#%^*+=.,:~!-"
  fi

  case $LOWER_CASE_TABLE_NAMES in 0 | 1) ;; *) err "LOWER_CASE_TABLE_NAMES 只能是 0 或 1" ;; esac
  case $MGR_CONSISTENCY in
    EVENTUAL | BEFORE_ON_PRIMARY_FAILOVER | BEFORE | AFTER | BEFORE_AND_AFTER) ;;
    *) err "MGR_CONSISTENCY 取值不合法" ;;
  esac
  case $TRANSACTION_ISOLATION in READ-COMMITTED | REPEATABLE-READ) ;; *) err "TRANSACTION_ISOLATION 只能是 READ-COMMITTED / REPEATABLE-READ" ;; esac
  case ${DISK_TYPE:-} in '' | nvme | ssd | hdd) ;; *) err "DISK_TYPE 只能是 nvme/ssd/hdd 或留空" ;; esac
  local v
  for v in SSH_PORT BINLOG_EXPIRE_DAYS ROUTER_MAX_CONNECTIONS MGR_EXPEL_TIMEOUT MGR_AUTO_REJOIN_TRIES; do
    eval "is_uint \"\$$v\"" || err "$v 必须是整数"
  done
  for v in INSTANCE_MEM_MB MAX_CONNECTIONS; do
    eval "val=\${$v:-}"
    if [ -n "$val" ] && ! is_uint "$val"; then err "$v 必须是整数或留空"; fi
  done
  for v in OPT_DIR BASE_DIR DATA_ROOT ROUTER_DIR; do
    eval "val=\$$v"
    [[ $val =~ ^/[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*$ ]] || err "$v 必须是绝对路径且不能是 /（不能含空格）"
  done

  unset -f err
  [ "$errs" -eq 0 ] || die "服务器清单或参数有 $errs 处错误"
}

# ---------------- 拓扑查询（全部返回空格分隔的列表） ----------------
db_hosts() {
  local hp h out=""
  for hp in $DB_NODES; do
    h=$(hp_host "$hp")
    in_list "$h" $out || out="$out $h"
  done
  echo $out
}

all_hosts() {
  local h out
  out=$(db_hosts)
  for h in $ROUTER_NODES; do
    in_list "$h" $out || out="$out $h"
  done
  echo $out
}

host_ports() {
  local hp out=""
  for hp in $DB_NODES; do
    [ "$(hp_host "$hp")" = "$1" ] && out="$out $(hp_port "$hp")"
  done
  echo $out
}

is_db_host() { in_list "$1" $(db_hosts); }

is_router_host() { in_list "$1" $ROUTER_NODES; }

router_flag() { if is_router_host "$1"; then echo 1; else echo 0; fi; }

vrrp_flag() { if [ -n "$VIP" ] && is_router_host "$1"; then echo 1; else echo 0; fi; }

host_roles() {
  local r=""
  is_db_host "$1" && r="MySQL×$(count_words $(host_ports "$1"))"
  is_router_host "$1" && r="${r:+$r + }Router"
  echo "$r"
}

# server_id 由 IP 后两段 + 端口确定：重排 DB_NODES 不会改变已有实例的 server_id
server_id_of() {
  local ip=$1 port=$2 o3 o4
  o3=$(echo "$ip" | cut -d. -f3)
  o4=$(echo "$ip" | cut -d. -f4)
  echo $(( (o3 * 256 + o4) * 1000 + port % 1000 + 1 ))
}

# 需要在内核里保留（不被当作随机源端口）的端口，逗号分隔
host_reserved_ports() {
  local p out=""
  for p in $(host_ports "$1"); do
    out="$out,$p,$((p + 20000)),$((p + 30000))"
  done
  is_router_host "$1" && out="$out,6446-6450,8443"
  echo "${out#,}"
}

# 需要在防火墙放行的 TCP 端口（管理端口只监听 127.0.0.1，不放行）
host_tcp_ports() {
  local p out=""
  for p in $(host_ports "$1"); do
    out="$out $p $((p + 30000))"
  done
  is_router_host "$1" && out="$out 6446-6450"
  echo $out
}

# ---- 以下函数取自 cluster/mysql-cluster/lib/packages.sh ----
# pkg_file 产品(server|shell|router) 架构(x86_64|aarch64) glibc(2.28|2.17)
pkg_file() {
  local p=$1 arch=$2 g=$3 v=$MYSQL_VERSION sa
  case $p in
    server) echo "mysql-$v-linux-glibc$g-$arch.tar.xz" ;;
    router) echo "mysql-router-$v-linux-glibc$g-$arch.tar.xz" ;;
    shell)
      if [ "$arch" = aarch64 ]; then sa=arm-64bit; else sa=x86-64bit; fi
      echo "mysql-shell-$v-linux-glibc$g-$sa.tar.gz"
      ;;
  esac
}

# 下载地址候选（依次尝试）：镜像 → 官方 CDN（只有最新小版本）→ 官方归档（所有历史版本）
pkg_urls() {
  local p=$1 f=$2 sub pid
  case $p in
    server) sub="MySQL-${MYSQL_VERSION%.*}" pid=23 ;;
    shell) sub="MySQL-Shell" pid=43 ;;
    router) sub="MySQL-Router" pid=41 ;;
  esac
  echo "${MYSQL_MIRROR%/}/$sub/$f"
  [ "${MYSQL_MIRROR%/}" = "https://cdn.mysql.com/Downloads" ] || echo "https://cdn.mysql.com/Downloads/$sub/$f"
  echo "https://downloads.mysql.com/archives/get/p/$pid/file/$f"
}

# ---- 以下函数取自 cluster/mysql-cluster/lib/mgr.sh（提示里的旧命令名换成了界面上的叫法）----
js_str() { printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"; }

js_prelude() {
  local nodes="" hp
  for hp in $DB_NODES; do
    nodes="$nodes{host: \"$(hp_host "$hp")\", port: $(hp_port "$hp")}, "
  done
  cat <<EOF
var CFG = {
  name: $(js_str "$CLUSTER_NAME"),
  user: $(js_str "$CLUSTER_ADMIN_USER"),
  password: $(js_str "$CLUSTER_ADMIN_PASSWORD"),
  nodes: [${nodes%, }]
};
function conn(n) { return {scheme: "mysql", user: CFG.user, password: CFG.password, host: n.host, port: n.port}; }
function addr(n) { return n.host + ":" + n.port; }
function parseAddr(a) { var i = a.lastIndexOf(":"); return {host: a.substring(0, i), port: parseInt(a.substring(i + 1), 10)}; }
function tryConnect(n) {
  try { shell.connect(conn(n)); return true; }
  catch (e) { println("  [跳过] 连接 " + addr(n) + " 失败: " + e.message); return false; }
}
// 依次尝试各节点，返回第一个能拿到的集群对象
function getClusterAny() {
  for (var i = 0; i < CFG.nodes.length; i++) {
    if (!tryConnect(CFG.nodes[i])) continue;
    try {
      var c = dba.getCluster();
      if (c.getName() !== CFG.name) throw new Error("实例属于另一个集群 " + c.getName() + "，与配置的 " + CFG.name + " 不一致");
      return c;
    } catch (e) { println("  [跳过] " + addr(CFG.nodes[i]) + " 上取不到集群: " + e.message); }
  }
  return null;
}
function summary(c) {
  var s = c.status(), rs = s.defaultReplicaSet;
  println("");
  println("==================== 集群 " + s.clusterName + " ====================");
  println("状态: " + rs.status + "（" + rs.statusText + "）");
  println("主节点: " + rs.primary);
  try {
    for (var k in rs.topology) {
      var m = rs.topology[k];
      var lag = (m.replicationLag && m.replicationLag !== "applier_queue_applied") ? "  延迟 " + m.replicationLag : "";
      println("  " + k + "\t" + m.memberRole + "\t" + m.status + "\t" + (m.mode || "") + lag);
    }
  } catch (e) { print(rs.topology); println(""); }
  println("==========================================================");
}
EOF
}

js_init() {
  cat <<EOF
var createOpts = {
  communicationStack: "MYSQL",          // 组通信复用 MySQL 端口，不需额外开放 33061
  memberSslMode: "REQUIRED",
  consistency: $(js_str "$MGR_CONSISTENCY"),
  expelTimeout: $MGR_EXPEL_TIMEOUT,
  autoRejoinTries: $MGR_AUTO_REJOIN_TRIES,
  exitStateAction: "OFFLINE_MODE",      // 被踢出的节点拒绝业务连接，避免读到旧数据
  paxosSingleLeader: true               // 单主模式下由主节点统一协调消息，降低写延迟
};
function checkAndConfigure(n) {
  var r = dba.checkInstanceConfiguration(conn(n));
  if (r.status !== "ok") {
    println(addr(n) + " 配置不满足组复制要求，自动修正并重启: " + JSON.stringify(r));
    dba.configureInstance(conn(n), {restart: true});
    os.sleep(10);
  }
}

// 1. 找已有集群
var cluster = null, hasMeta = false;
for (var i = 0; i < CFG.nodes.length && !cluster; i++) {
  var n = CFG.nodes[i];
  if (!tryConnect(n)) continue;
  var cnt = session.runSql("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = 'mysql_innodb_cluster_metadata'").fetchOne()[0];
  if (cnt > 0) {
    hasMeta = true;
    try {
      cluster = dba.getCluster();
      if (cluster.getName() !== CFG.name) throw new Error("实例 " + addr(n) + " 属于另一个集群 " + cluster.getName());
      println("已有集群 " + CFG.name + "，经由 " + addr(n) + " 连接");
    } catch (e) { cluster = null; println("  " + addr(n) + ": " + e.message); }
  }
}

// 2. 没有就在第一个实例上创建
if (!cluster) {
  if (hasMeta) throw new Error("发现集群元数据但集群不可用（可能所有节点都宕过机），请执行「整体恢复」");
  var first = CFG.nodes[0];
  checkAndConfigure(first);
  shell.connect(conn(first));
  println("在 " + addr(first) + " 上创建集群 " + CFG.name);
  cluster = dba.createCluster(CFG.name, createOpts);
}

// 3. 补齐成员：新实例用 clone 全量拷贝（数据量大时也不依赖 binlog 是否已清理）
var topo = cluster.status().defaultReplicaSet.topology;
CFG.nodes.forEach(function (n) {
  var a = addr(n), m = topo[a];
  if (!m) {
    checkAndConfigure(n);
    println("加入实例 " + a + "（clone）...");
    cluster.addInstance(conn(n), {recoveryMethod: "clone", recoveryProgress: 1});
  } else if (m.status === "ONLINE" || m.status === "RECOVERING") {
    println(a + " 已是成员（" + m.status + "）");
  } else {
    println(a + " 状态为 " + m.status + "，尝试重新加入");
    try { cluster.rejoinInstance(conn(n)); } catch (e) { println("  rejoin 失败: " + e.message); }
  }
});

// 4. Router 账号（最小权限，由 AdminAPI 授权）
var routerAccount = $(js_str "$ROUTER_USER@$ADMIN_HOST");
try {
  cluster.setupRouterAccount(routerAccount, {password: $(js_str "$ROUTER_PASSWORD")});
} catch (e) {
  if (/already exists/i.test(e.message)) cluster.setupRouterAccount(routerAccount, {password: $(js_str "$ROUTER_PASSWORD"), update: true});
  else throw e;
}

// 5. root 远程登录 + 老认证方式（老驱动 useSSL=false 时不用另加 allowPublicKeyRetrieval）
shell.connect(conn(parseAddr(cluster.status().defaultReplicaSet.primary)));
var nativeOn = session.runSql("SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'mysql_native_password' AND PLUGIN_STATUS = 'ACTIVE'").fetchOne()[0] == 1;
var authBy = nativeOn ? "IDENTIFIED WITH mysql_native_password BY" : "IDENTIFIED BY";
if (!nativeOn) println("提醒：还没有启用 mysql_native_password（my.cnf 里要有 loose-mysql_native_password = ON 并重启所有实例）：账号按默认方式改，不走 SSL 的 JDBC 连接串要加 allowPublicKeyRetrieval=true");
session.runSql("ALTER USER 'root'@'localhost' " + authBy + " '$ROOT_PASSWORD'");
if ("${ROOT_HOST:-%}" !== "localhost") {
  session.runSql("CREATE USER IF NOT EXISTS 'root'@'${ROOT_HOST:-%}' " + authBy + " '$ROOT_PASSWORD'");
  session.runSql("ALTER USER 'root'@'${ROOT_HOST:-%}' " + authBy + " '$ROOT_PASSWORD'");
  session.runSql("GRANT ALL PRIVILEGES ON *.* TO 'root'@'${ROOT_HOST:-%}' WITH GRANT OPTION");
  println("root 允许从 ${ROOT_HOST:-%} 登录（和本机 root 同一个密码）");
}
EOF
  if [ -n "${APP_USER:-}" ]; then
    cat <<EOF

// 6. 业务库与账号（在主节点上执行，自动同步到所有成员）
shell.connect(conn(parseAddr(cluster.status().defaultReplicaSet.primary)));
session.runSql("CREATE DATABASE IF NOT EXISTS \`$APP_DB\` DEFAULT CHARACTER SET $CHARACTER_SET COLLATE $COLLATION");
session.runSql("CREATE USER IF NOT EXISTS '$APP_USER'@'$APP_HOST' " + authBy + " '$APP_PASSWORD'");
session.runSql("ALTER USER '$APP_USER'@'$APP_HOST' " + authBy + " '$APP_PASSWORD'");
session.runSql("GRANT ALL PRIVILEGES ON \`$APP_DB\`.* TO '$APP_USER'@'$APP_HOST'");
println("业务账号 $APP_USER@'$APP_HOST' → 库 $APP_DB 已就绪");
cluster = dba.getCluster();
EOF
  fi
  echo 'summary(cluster);'
}

js_status() {
  cat <<'EOF'
var c = getClusterAny();
if (!c) throw new Error("取不到集群：所有节点都连不上，或集群已完全宕机（执行「整体恢复」）");
summary(c);
println("");
println("---- 详细状态 ----");
print(c.status({extended: 0}));
println("");
println("---- 已注册的 Router ----");
try { print(c.listRouters()); println(""); } catch (e) { println(e.message); }
EOF
}

js_switchover() {
  cat <<EOF
var c = getClusterAny();
if (!c) throw new Error("取不到集群");
c.setPrimaryInstance(conn(parseAddr($(js_str "$1"))));
summary(c);
EOF
}

js_remove() {
  cat <<EOF
var c = getClusterAny();
if (!c) throw new Error("取不到集群");
c.removeInstance(conn(parseAddr($(js_str "$1"))), {force: $2});
summary(c);
EOF
}

# 集群所有成员都宕过（如机房断电）后，组复制不会自动恢复，需要用最新的成员重建
js_recover() {
  cat <<EOF
var primary = $(js_str "${1:-}");
var done = false, errors = [];
var order = CFG.nodes.slice();
if (primary) order.unshift(parseAddr(primary));
for (var i = 0; i < order.length && !done; i++) {
  if (!tryConnect(order[i])) continue;
  try {
    var opts = primary ? {primary: primary} : {};
    var c = dba.rebootClusterFromCompleteOutage(CFG.name, opts);
    done = true;
    summary(c);
  } catch (e) {
    errors.push(addr(order[i]) + ": " + e.message);
    // 集群其实还在线（不需要 reboot）
    try {
      var c2 = dba.getCluster();
      summary(c2);
      println("集群并未完全宕机，无需 reboot；如有成员缺失请执行「安装 / 扩容」补齐");
      done = true;
    } catch (e2) { }
  }
}
if (!done) throw new Error("恢复失败:\n  " + errors.join("\n  ") + "\n可以在「整体恢复」里填上数据最新的实例再试");
EOF
}

# ---- 以下函数取自 cluster/mysql-cluster/lib/agent.sh ----
port_in_use() {
  if command -v ss >/dev/null 2>&1; then
    ss -ltn 2>/dev/null | awk 'NR > 1 {print $4}' | grep -qE "[:.]$1\$"
  else
    netstat -ltn 2>/dev/null | awk '{print $4}' | grep -qE "[:.]$1\$"
  fi
}
# 占着端口的进程 / 容器（给人看）
port_holder() {
  local line pid pn cid cname
  line=$(ss -ltnp 2>/dev/null | awk -v p="$1" '{ n = split($4, a, ":"); if (a[n] == p) { print; exit } }') || line=""
  [ -n "$line" ] || { echo "别的程序"; return 0; }
  pid=$(printf '%s\n' "$line" | grep -o 'pid=[0-9]*' | head -n 1 | cut -d= -f2) || pid=""
  pn=$(printf '%s\n' "$line" | grep -o 'users:(("[^"]*' | head -n 1 | sed 's/users:(("//') || pn=""
  if [ -n "$pid" ]; then
    cid=$(grep -oE '[0-9a-f]{64}' "/proc/${pid}/cgroup" 2>/dev/null | head -n 1) || cid=""
    if [ -n "$cid" ]; then
      cname=$(docker ps --no-trunc --format '{{.ID}} {{.Names}}' 2>/dev/null | awk -v id="$cid" '$1 == id { print $2; exit }') || cname=""
      echo "容器 ${cname:-${cid:0:12}}"
      return 0
    fi
  fi
  if [ "$pn" = docker-proxy ]; then
    cname=$(docker ps --no-trunc --format '{{.Names}} {{.Ports}}' 2>/dev/null | awk -v p=":$1->" 'index($0, p) { print $1; exit }') || cname=""
    if [ -n "$cname" ]; then echo "容器 ${cname}"; return 0; fi
  fi
  [ -n "$pn" ] || pn="进程 ${pid:-?}"
  echo "$pn"
}

# agent_precheck 是否Router(0/1) 端口...
agent_precheck() {
  local has_router=$1 errs=0 p q free_gb probe msg e foreign
  shift
  err() { log_error "$*"; errs=$((errs + 1)); }

  [ "$(id -u)" = 0 ] || err "需要 root 权限（非 root 用户请配置免密 sudo）"
  detect_os
  log_info "系统: ${OS_NAME}，内核 $(uname -r)，${ARCH}，glibc ${GLIBC_VER:-未知}，包管理器 $PKG_MGR"
  case $ARCH in x86_64 | aarch64) ;; *) err "不支持的 CPU 架构: $ARCH" ;; esac
  [ -n "$GLIBC_FLAVOR" ] || err "glibc ${GLIBC_VER:-未知} 过低，需要 >= 2.17"
  command -v systemctl >/dev/null 2>&1 || err "需要 systemd"
  command -v tar >/dev/null 2>&1 || err "缺少 tar"
  [ "$OS_FAMILY" != unknown ] || log_warn "未识别的包管理器，依赖需手工安装"

  detect_hw
  log_info "硬件: CPU ${HW_CPU} 核，内存 ${HW_MEM_MB} MB，数据盘 ${HW_DISK}${HW_DISK_DEV:+ ($HW_DISK_DEV)}，NUMA 节点 ${HW_NUMA}"
  if [ $# -gt 0 ]; then
    if [ $((HW_MEM_MB / $#)) -lt 2048 ]; then log_warn "本机 $# 个实例，每实例不足 2GB 内存，仅适合测试"; fi
    probe=$DATA_ROOT
    while [ ! -e "$probe" ] && [ "$probe" != / ]; do probe=$(dirname "$probe"); done
    free_gb=$(df -Pk "$probe" | awk 'NR == 2 {print int($4 / 1024 / 1024)}')
    if [ "$free_gb" -lt 5 ]; then err "$probe 可用空间仅 ${free_gb}GB（至少 5GB，生产建议远大于数据量的 2 倍）"
    elif [ "$free_gb" -lt 50 ]; then log_warn "$probe 可用空间 ${free_gb}GB，生产环境偏小"
    else log_info "$probe 可用空间 ${free_gb}GB"
    fi
  fi

  for p in "$@"; do
    if systemctl is-active --quiet "mysqld@$p" 2>/dev/null; then
      log_info "实例 $p 已由本工具部署并在运行"
      continue
    fi
    for q in "$p" $((p + 20000)) $((p + 30000)); do
      port_in_use "$q" && err "端口 $q 已被占用（占用者：$(port_holder "$q")）"
    done
  done
  if [ "$has_router" = 1 ] && ! systemctl is-active --quiet mysqlrouter 2>/dev/null; then
    for q in 6446 6447 6448 6449 6450 8443; do
      port_in_use "$q" && err "Router 端口 $q 已被占用（占用者：$(port_holder "$q")）"
    done
  fi
  # 数据目录里有没有不是这套部署放的东西（目标机器可能不是新机器）：
  # 这套部署的是按端口命名的实例目录（3306 / 3307 …）
  if [ -d "$DATA_ROOT" ]; then
    while IFS= read -r e; do
      [ -n "$e" ] || continue
      case "$e" in lost+found | *[0-9]) ;; *) foreign="${foreign:+$foreign }$e" ;; esac
    done <<EOF
$(ls -A "$DATA_ROOT" 2>/dev/null | head -n 5 || true)
EOF
    [ -z "$foreign" ] || err "数据目录 $DATA_ROOT 里已经有别的东西（${foreign}），不是这套部署放的。请换一个数据目录，或者先把里面的东西移走"
  fi
  # VIP：绑定网卡要存在，本机的 keepalived 也不能已被别的集群占用。
  # 这两项到最后一步 vip 才会真正用到，放在预检查里是为了不等 MySQL、Router 都装完才发现
  if [ "$has_router" = 1 ] && [ -n "$VIP" ]; then
    msg=$(resolve_vip_iface) || err "$msg"
    msg=$(keepalived_conflict) || err "$msg"
  fi
  if pgrep -x mysqld >/dev/null 2>&1 || pgrep -x mariadbd >/dev/null 2>&1; then
    log_warn "本机已有 mysqld / mariadbd 进程在运行，请确认与本次部署的端口、目录不冲突"
  fi
  if command -v getenforce >/dev/null 2>&1; then log_info "SELinux: $(getenforce)"; fi
  check_time_sync

  echo "EPOCH=$(date +%s)"
  echo "HOSTNAME=$(hostname)"
  echo "ARCH=$ARCH"
  echo "GLIBC=$GLIBC_FLAVOR"
  unset -f err
  [ "$errs" -eq 0 ] || die "预检查发现 $errs 个问题"
  log_ok "预检查通过"
}

# VIP 部署前的检查（只检查，不改动任何东西）：绑定网卡存在、本机的 keepalived 没有被别的集群占用。
# 中控机会先在所有 Router 机器上跑一遍，全部通过才开始部署，避免第一台装好、第二台才报错
agent_vip_check() {
  local msg bad=0
  msg=$(resolve_vip_iface) || { log_error "$msg"; bad=1; }
  msg=$(keepalived_conflict) || { log_error "$msg"; bad=1; }
  [ "$bad" = 0 ] || die "本机不满足部署 VIP 的条件"
}

# ======== 四、动作 ========
export PATH="/usr/local/sbin:/usr/sbin:/sbin:$PATH"
LOG_PREFIX=""
# 临时目录：放单元文件模板和集群管理脚本（含密码），退出时删掉
AGENT_DIR=$(mktemp -d /tmp/mysql-cluster.XXXXXX)
chmod 700 "$AGENT_DIR"
ON_EXIT_CLEANUP='rm -rf "$AGENT_DIR"'
install_err_trap
mkdir -p "$AGENT_DIR/templates"
cat >"$AGENT_DIR/templates/check_mysqlrouter.sh" <<'QIMEN_TPL_EOF'
#!/bin/bash
# 由 mysql-cluster/deploy.sh 生成：keepalived 健康检查，Router 读写端口能建立连接即视为健康
systemctl is-active --quiet mysqlrouter || exit 1
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/@RW_PORT@' >/dev/null 2>&1
QIMEN_TPL_EOF
cat >"$AGENT_DIR/templates/disable-thp.service" <<'QIMEN_TPL_EOF'
# 由 mysql-cluster/deploy.sh 生成：开机关闭透明大页（THP 会导致 MySQL 内存碎片和延迟抖动）
[Unit]
Description=Disable Transparent Huge Pages (mysql-cluster)
DefaultDependencies=no
After=sysinit.target local-fs.target
Before=basic.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'for f in /sys/kernel/mm/transparent_hugepage/enabled /sys/kernel/mm/transparent_hugepage/defrag; do [ -w $$f ] && echo never > $$f; done; true'

[Install]
WantedBy=basic.target
QIMEN_TPL_EOF
cat >"$AGENT_DIR/templates/mysqld@.service" <<'QIMEN_TPL_EOF'
# 由 mysql-cluster/deploy.sh 生成。实例名 %i = 端口，配置文件 @DATA_ROOT@/<端口>/my.cnf
[Unit]
Description=MySQL Server instance %i (mysql-cluster)
After=network-online.target disable-thp.service
Wants=network-online.target

[Service]
Type=simple
User=mysql
Group=mysql
ExecStart=@BASE_DIR@/bin/mysqld --defaults-file=@DATA_ROOT@/%i/my.cnf
# 让 mysqld 支持 RESTART 语句：clone 方式加节点、MySQL Shell 修改配置后都依赖它自动重启
Environment=MYSQLD_PARENT_PID=1
Restart=on-failure
RestartPreventExitStatus=1
RestartSec=5
# 大 buffer pool 的崩溃恢复 / 关闭刷脏可能很慢
TimeoutStartSec=900
TimeoutStopSec=900
LimitNOFILE=1048576
LimitNPROC=65535
# 内存紧张时优先杀别的进程
OOMScoreAdjust=-800

[Install]
WantedBy=multi-user.target
QIMEN_TPL_EOF
cat >"$AGENT_DIR/templates/mysqlrouter.service" <<'QIMEN_TPL_EOF'
# 由 mysql-cluster/deploy.sh 生成
[Unit]
Description=MySQL Router (mysql-cluster)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=mysqlrouter
Group=mysqlrouter
ExecStart=@ROUTER_BASE@/bin/mysqlrouter -c @ROUTER_DIR@/mysqlrouter.conf
Restart=always
RestartSec=3
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
QIMEN_TPL_EOF

[ -z "$TOPO_ERR" ] || die "服务器清单有问题：${TOPO_ERR}"
set_defaults
# 每个动作开头都校验一遍（别的节点上已经打印过的提醒不再重复；有错误时再完整打印一次）
action=${1:-}
if [ $# -gt 0 ]; then shift; fi
if [ "$action" = validate ]; then
  validate_config
elif ! (validate_config) >/dev/null 2>&1; then
  validate_config
fi

MY_PORTS=$(host_ports "$NODE_HOST")
# shellcheck disable=SC2086
MY_NINST=$(count_words $MY_PORTS)
MY_ROUTER=$(router_flag "$NODE_HOST")
IS_DB=0
if is_db_host "$NODE_HOST"; then IS_DB=1; fi

need_root() {
  if [ "$(id -u)" != 0 ] && [ -z "${QIMEN_ALLOW_NONROOT:-}" ]; then die "需要 root 权限（登录用户不是 root 时要能免密 sudo）"; fi
}

# 这台机器该用哪个安装包（按本机的 CPU 架构和 glibc）。在 $(…) 里调用，失败时调用方要自己检查返回值
my_pkg() {
  detect_os
  case $ARCH in x86_64 | aarch64) ;; *) log_error "不支持的 CPU 架构: $ARCH"; return 1 ;; esac
  [ -n "$GLIBC_FLAVOR" ] || { log_error "glibc ${GLIBC_VER:-未知} 过低，需要 >= 2.17"; return 1; }
  pkg_file "$1" "$ARCH" "$GLIBC_FLAVOR"
}

# 确保安装包在本机的 <软件目录>/packages 里：有就用；没有时在线模式由本机下载，离线模式报错说明要放哪个文件
fetch_pkg() {
  local p=$1 f
  f=$(my_pkg "$p") || exit 1
  if [ -f "$PKG_CACHE/$f" ]; then
    log_info "本机已有 $f"
    return 0
  fi
  if [ "$INSTALL_MODE" = offline ]; then
    die "离线模式：这台服务器上没有安装包 ${PKG_CACHE}/${f}。请在部署参数里选这个文件（文件名要一模一样），或者手工把它放到这个位置"
  fi
  # shellcheck disable=SC2046
  agent_download "$f" $(pkg_urls "$p" "$f")
}

# 本机在 Router 清单里排第几（决定 keepalived 的优先级：100、90、80…）以及其余 Router 的地址
vip_plan() {
  local h prio=100
  VIP_PRIO="" VIP_PEERS=""
  for h in $ROUTER_NODES; do
    if [ "$h" = "$NODE_HOST" ]; then VIP_PRIO=$prio; else VIP_PEERS="$VIP_PEERS $h"; fi
    prio=$((prio - 10))
  done
  [ -n "$VIP_PRIO" ] || die "本机不是 Router 服务器"
  if [ "$VIP_PRIO" -lt 1 ]; then VIP_PRIO=1; fi
}

# 生成集群管理脚本并用本机的 MySQL Shell 执行：run_js <js_ 函数名> [参数…]
run_js() {
  local gen=$1
  shift
  (umask 077 && { js_prelude; "$gen" "$@"; } >"$AGENT_DIR/job.js")
  # QIMEN_JS_ONLY：只把生成的脚本打印出来就结束（离线比对测试用，部署时不会设置）
  if [ -n "${QIMEN_JS_ONLY:-}" ]; then
    cat "$AGENT_DIR/job.js"
    return 0
  fi
  [ -x "$SHELL_LINK/bin/mysqlsh" ] || die "本机没有安装 MySQL Shell（先执行「安装 / 扩容」）"
  log_info "在 $NODE_HOST 上执行 MySQL Shell"
  run_shell_js
}

need_target() {
  [[ $TARGET =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}:[0-9]{1,5}$ ]] || die "请填写实例，格式是 IP:端口（如 10.0.0.12:3306）"
}
need_member() {
  need_target
  # shellcheck disable=SC2086
  in_list "$TARGET" $DB_NODES || die "$TARGET 不在这个部署的数据库实例里（现有：${DB_NODES}）"
}

act_validate() {
  local first=${DB_NODES%% *}
  # shellcheck disable=SC2086
  log_ok "校验通过：数据库实例 $(count_words $DB_NODES) 个（$(count_words $(db_hosts)) 台服务器），Router $(count_words $ROUTER_NODES) 台，VIP ${VIP:-未配置}；初始主节点 ${first}"
}

act_precheck() {
  local out rc skew
  set +e
  # shellcheck disable=SC2086
  out=$(agent_precheck "$MY_ROUTER" $MY_PORTS 2>&1)
  rc=$?
  set -e
  printf '%s\n' "$out" | grep -vE '^(EPOCH|HOSTNAME|ARCH|GLIBC)=' || true
  case "${QIMEN_NOW:-}" in
    '' | *[!0-9]*) ;;
    *)
      skew=$((START_EPOCH - QIMEN_NOW))
      if [ "$skew" -lt 0 ]; then skew=$((-skew)); fi
      if [ "$skew" -gt 10 ]; then log_warn "本机与运行 Qimen 的电脑时间相差约 ${skew} 秒，请配置 NTP / chrony"; fi
      ;;
  esac
  return $rc
}

act_prepare() {
  need_root
  apply_os_tune "$(host_reserved_ports "$NODE_HOST")" "$(host_tcp_ports "$NODE_HOST")" "$(vrrp_flag "$NODE_HOST")"
}

act_fetch() {
  need_root
  if [ "$IS_DB" = 1 ]; then
    fetch_pkg server
    fetch_pkg shell
  fi
  if [ "$MY_ROUTER" = 1 ]; then fetch_pkg router; fi
}

act_install() {
  local srv sh port
  need_root
  [ "$IS_DB" = 1 ] || die "本机不是数据库服务器"
  srv=$(my_pkg server) || exit 1
  sh=$(my_pkg shell) || exit 1
  install_mysql "$srv" "$sh"
  for port in $MY_PORTS; do
    setup_instance "$port" "$(server_id_of "$NODE_HOST" "$port")" "$MY_NINST" "$MY_ROUTER"
  done
}

act_init() {
  run_js js_init || die "集群初始化失败（见上面 MySQL Shell 的输出）"
  # shellcheck disable=SC2086
  if [ $(($(count_words $DB_NODES) % 2)) -eq 0 ]; then log_warn "当前实例数为偶数，建议再加一个实例凑成奇数"; fi
}

act_router() {
  local f
  need_root
  [ "$MY_ROUTER" = 1 ] || die "本机不是 Router 服务器"
  f=$(my_pkg router) || exit 1
  # shellcheck disable=SC2086
  setup_router "$f" $DB_NODES
}

act_vip_check() {
  [ -n "$VIP" ] || die "没有配置 VIP"
  agent_vip_check
  log_ok "本机可以部署 VIP"
}

act_vip() {
  need_root
  [ -n "$VIP" ] || die "没有配置 VIP"
  vip_plan
  # shellcheck disable=SC2086
  setup_keepalived "$VIP_PRIO" $VIP_PEERS
}

act_status() {
  run_js js_status || die "获取集群状态失败"
}

act_router_status() {
  local st vip_here=""
  st=$(systemctl is-active mysqlrouter 2>/dev/null || true)
  if [ -n "$VIP" ] && ip -o -4 addr show 2>/dev/null | grep -q " $VIP/"; then vip_here="  ← VIP $VIP"; fi
  printf '  %-16s mysqlrouter: %s%s\n' "$NODE_HOST" "${st:-未知}" "$vip_here"
}

act_access() {
  local entry h
  if [ -n "$VIP" ]; then
    entry=$VIP
  elif [ -n "$ROUTER_NODES" ]; then
    entry=""
    for h in $ROUTER_NODES; do entry="$entry$h,"; done
    entry="${entry%,}（任选，或在应用连接串中配置多个）"
  else
    entry="<主节点>"
  fi
  cat <<EOF
  读写（始终路由到主节点）     $entry 端口 6446
  只读（轮询各从节点）         $entry 端口 6447
  自动读写分离（单连接）       $entry 端口 6450
  集群管理账号                 ${CLUSTER_ADMIN_USER}（密码在 Qimen 的部署页面上复制）
EOF
  if [ -n "$APP_USER" ]; then echo "  业务账号                     $APP_USER → 库 $APP_DB"; fi
  if [ "${ROOT_HOST:-%}" = localhost ]; then
    echo "  root                         只能在本机登录（mysql-<端口>，如 mysql-3306，免密；密码在 Qimen 的部署页面上复制）"
  else
    echo "  root                         来源 ${ROOT_HOST:-%}（别的电脑也能用 root 连；密码在 Qimen 的部署页面上复制）"
  fi
}

act_switchover() {
  need_member
  run_js js_switchover "$TARGET" || die "切换失败"
}

act_recover() {
  if [ -n "$TARGET" ]; then need_member; fi
  run_js js_recover "$TARGET" || die "恢复失败"
}

act_remove() {
  local force=false
  need_target
  if [ "$(yes01 "${FORCE:-false}")" = 1 ]; then force=true; fi
  run_js js_remove "$TARGET" "$force" || die "移除失败（实例已经连不上时可以勾选「强制移除」）"
}

# 被移出集群的实例在哪台机器上，就由哪台把它停掉（别的机器什么都不做）
act_stop_removed() {
  need_target
  if [ "$(hp_host "$TARGET")" != "$NODE_HOST" ]; then
    echo "被移除的实例不在本机，跳过"
    return 0
  fi
  need_root
  stop_instance "$(hp_port "$TARGET")"
  # shellcheck disable=SC2086
  if in_list "$TARGET" $DB_NODES; then
    log_warn "请把 $TARGET 从这个部署的服务器清单里去掉（或改掉它的实例端口），否则下次「安装 / 扩容」会把它加回集群"
  fi
}

# 按现在的参数和本机硬件重新算 my.cnf：不覆盖正在用的，结果写到旁边的 my.cnf.new
# ---- TLS 证书（用户自己提供的）----
# MySQL 8 本来就自带一张自己签的证书，连接默认就能加密；这里做的是把它换成用户给的那张
# （应用要校验服务器证书时才用得上）。两处都换：
#   实例：证书放到 <实例目录>/tls/，SET PERSIST ssl_cert / ssl_key（/ ssl_ca）后 ALTER INSTANCE RELOAD TLS——不重启、不改 my.cnf；
#         重新加载失败就放回原来的。集群内部的复制用的是「加密但不校验证书」，换证书不影响它。
#   Router：把 Router 自己生成的那对证书换掉（原件留一份 .qimen-orig），重启 Router；起不来就换回去。
# 没选证书时：以前换过的恢复成自带的，没换过的什么都不做。
tls_sql_for() { # tls_sql_for <证书目录>：让实例用这个目录里的证书
  local t=$1 sql
  sql="SET PERSIST ssl_cert='$t/server-cert.pem'; SET PERSIST ssl_key='$t/server-key.pem';"
  if [ -f "$t/ca.pem" ]; then sql="$sql SET PERSIST ssl_ca='$t/ca.pem';"; else sql="$sql SET GLOBAL ssl_ca=DEFAULT; RESET PERSIST IF EXISTS ssl_ca;"; fi
  echo "$sql ALTER INSTANCE RELOAD TLS;"
}
TLS_OFF_SQL="SET GLOBAL ssl_cert=DEFAULT; SET GLOBAL ssl_key=DEFAULT; SET GLOBAL ssl_ca=DEFAULT; RESET PERSIST IF EXISTS ssl_cert; RESET PERSIST IF EXISTS ssl_key; RESET PERSIST IF EXISTS ssl_ca; ALTER INSTANCE RELOAD TLS;"

tls_instance() { # tls_instance <端口> <证书> <私钥> <CA 或空>
  local port=$1 cert=$2 key=$3 ca=$4 d t out cur
  d=$(inst_dir "$port")
  [ -d "$d" ] || die "实例 ${port} 还没有安装（先执行「安装 / 扩容」）"
  t="$d/tls"
  case "$t" in *"'"* | *"\\"*) die "实例目录里有引号或反斜杠，不能用：${t}" ;; esac
  if [ -d "$t" ] && cmp -s "$cert" "$t/server-cert.pem" && cmp -s "$key" "$t/server-key.pem" && { if [ -n "$ca" ]; then cmp -s "$ca" "$t/ca.pem"; else [ ! -e "$t/ca.pem" ]; fi; }; then
    log_ok "实例 ${port} 用的已经是这张证书"
    return 0
  fi
  rm -rf "$t.new"
  mkdir -p "$t.new"
  ( umask 077
    cat "$cert" >"$t.new/server-cert.pem"
    cat "$key" >"$t.new/server-key.pem"
    if [ -n "$ca" ]; then cat "$ca" >"$t.new/ca.pem"; fi ) || die "放证书失败：${t}"
  chown -R mysql:mysql "$t.new"
  chmod 700 "$t.new"
  # 换上去之前留着旧的：重新加载失败时好放回去
  rm -rf "$t.old"
  if [ -d "$t" ]; then mv "$t" "$t.old"; fi
  mv "$t.new" "$t"
  if ! out=$(mysql_root "$port" -e "$(tls_sql_for "$t")" 2>&1); then
    rm -rf "$t"
    if [ -d "$t.old" ]; then
      mv "$t.old" "$t"
      mysql_root "$port" -e "$(tls_sql_for "$t")" >/dev/null 2>&1 || log_warn "实例 ${port}：放回原来的证书时也出错了，请人工检查（SHOW VARIABLES LIKE 'ssl_%'）"
    else
      mysql_root "$port" -e "$TLS_OFF_SQL" >/dev/null 2>&1 || log_warn "实例 ${port}：恢复自带证书时也出错了，请人工检查（SHOW VARIABLES LIKE 'ssl_%'）"
    fi
    printf '%s\n' "$out" >&2
    die "实例 ${port} 不接受这张证书（上面是 MySQL 的原话），已经放回原来的，没有影响在用的连接"
  fi
  rm -rf "$t.old"
  # 确认它真的在用新的那张
  cur=$(mysql_root "$port" -e "SELECT VALUE FROM performance_schema.tls_channel_status WHERE CHANNEL='mysql_main' AND PROPERTY='Current_tls_cert'" 2>/dev/null || true)
  if [ "$cur" = "$t/server-cert.pem" ]; then
    log_ok "实例 ${port} 已换成你的证书（不用重启，新连接就用新证书）"
  else
    log_warn "实例 ${port}：证书已经设置，但没能确认它在用（查到的是「${cur:-空}」），请人工检查"
  fi
}

tls_instance_off() {
  local port=$1 t
  t="$(inst_dir "$port")/tls"
  [ -d "$t" ] || return 0
  mysql_root "$port" -e "$TLS_OFF_SQL" >/dev/null || die "实例 ${port} 恢复自带证书失败，没有删掉证书文件"
  rm -rf "$t"
  log_ok "实例 ${port} 已恢复成 MySQL 自带的证书，你的证书和私钥已从这台服务器上删掉"
}

router_conf_value() { sed -n "s/^$1[[:space:]]*=[[:space:]]*//p" "$ROUTER_DIR/mysqlrouter.conf" | head -n 1; }
router_restart_ok() {
  systemctl restart mysqlrouter || return 1
  sleep 3
  systemctl is-active -q mysqlrouter
}
tls_router() { # tls_router <证书> <私钥>
  local cert=$1 key=$2 rc rk
  [ -f "$ROUTER_DIR/mysqlrouter.conf" ] || die "这台服务器上的 Router 还没有安装（先执行「安装 / 扩容」）"
  rc=$(router_conf_value client_ssl_cert)
  rk=$(router_conf_value client_ssl_key)
  if [ -z "$rc" ] || [ -z "$rk" ]; then
    log_warn "这台 Router 的配置里没有 client_ssl_cert / client_ssl_key（版本太老？），没有换它的证书"
    return 0
  fi
  { [ -f "$rc" ] && [ -f "$rk" ]; } || die "Router 配置里写的证书文件不存在：${rc}"
  if cmp -s "$cert" "$rc" && cmp -s "$key" "$rk"; then
    log_ok "Router 用的已经是这张证书"
    return 0
  fi
  # Router 自己生成的那一对只在第一次留底
  [ -f "$rc.qimen-orig" ] || cp -p "$rc" "$rc.qimen-orig"
  [ -f "$rk.qimen-orig" ] || cp -p "$rk" "$rk.qimen-orig"
  cp -p "$rc" "$rc.qimen-prev"
  cp -p "$rk" "$rk.qimen-prev"
  # 用 cat 写进去：保留原文件的属主和权限
  cat "$cert" >"$rc"
  cat "$key" >"$rk"
  if ! router_restart_ok; then
    cat "$rc.qimen-prev" >"$rc"
    cat "$rk.qimen-prev" >"$rk"
    rm -f "$rc.qimen-prev" "$rk.qimen-prev"
    systemctl restart mysqlrouter || true
    die "Router 用新证书起不来，已经换回原来的并重启（看 journalctl -u mysqlrouter）"
  fi
  rm -f "$rc.qimen-prev" "$rk.qimen-prev"
  log_ok "Router 已换成你的证书并重启（重启的一两秒里经它的连接会断开重连）"
}
tls_router_off() {
  local rc rk
  [ -f "$ROUTER_DIR/mysqlrouter.conf" ] || return 0
  rc=$(router_conf_value client_ssl_cert)
  rk=$(router_conf_value client_ssl_key)
  { [ -n "$rc" ] && [ -f "$rc.qimen-orig" ] && [ -f "$rk.qimen-orig" ]; } || return 0
  cat "$rc.qimen-orig" >"$rc"
  cat "$rk.qimen-orig" >"$rk"
  router_restart_ok || die "Router 换回自带的证书后起不来（看 journalctl -u mysqlrouter）"
  rm -f "$rc.qimen-orig" "$rk.qimen-orig"
  log_ok "Router 已恢复成它自带的证书并重启"
}

act_tls() {
  need_root
  local src cert key ca="" port
  : "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}"
  if [ -z "$TLS_CERT" ]; then
    if [ -n "$TLS_KEY" ] || [ -n "$TLS_CA" ]; then die "选了私钥或 CA 证书，却没有选 TLS 证书"; fi
    if [ "$IS_DB" = 1 ]; then
      for port in $MY_PORTS; do tls_instance_off "$port"; done
    fi
    if [ "$MY_ROUTER" = 1 ]; then tls_router_off; fi
    echo "没有选 TLS 证书：MySQL 和 Router 用它们自带的证书（连接照样可以加密，只是客户端没法校验它）"
    return 0
  fi
  [ -n "$TLS_KEY" ] || die "选了 TLS 证书却没有选私钥：两样要一起选"
  src="$OPT_DIR/.certs"
  cert="$src/cert/$TLS_CERT"
  key="$src/key/$TLS_KEY"
  { [ -s "$cert" ] && [ -s "$key" ]; } || die "这台服务器上找不到传上来的证书或私钥（${src}）"
  if [ -n "$TLS_CA" ]; then
    ca="$src/ca/$TLS_CA"
    [ -s "$ca" ] || die "这台服务器上找不到传上来的 CA 证书（${ca}）"
  fi
  if [ "$IS_DB" = 1 ]; then
    for port in $MY_PORTS; do tls_instance "$port" "$cert" "$key" "$ca"; done
  fi
  if [ "$MY_ROUTER" = 1 ]; then tls_router "$cert" "$key"; fi
}

act_reconfigure() {
  local port d cnf
  need_root
  if [ "$IS_DB" != 1 ]; then
    echo "本机没有数据库实例，跳过"
    return 0
  fi
  for port in $MY_PORTS; do
    d=$(inst_dir "$port")
    cnf="$d/my.cnf"
    mkdir -p "$d"
    (umask 027 && render_mycnf "$port" "$(server_id_of "$NODE_HOST" "$port")" "$NODE_HOST" "$MY_NINST" "$MY_ROUTER" >"$cnf.new")
    if getent group mysql >/dev/null 2>&1; then chown root:mysql "$cnf.new"; fi
    chmod 640 "$cnf.new"
    if [ ! -f "$cnf" ]; then
      log_info "实例 ${port} 还没有安装；按现在的参数算出的配置在 $cnf.new（安装时会重新生成）"
    elif diff -q <(grep -v '^#' "$cnf") <(grep -v '^#' "$cnf.new") >/dev/null; then
      rm -f "$cnf.new"
      log_ok "实例 ${port} 的 my.cnf 和现在的参数一致，不用改"
    else
      log_warn "实例 ${port}：新算出的配置在 $cnf.new，正在用的 $cnf 没有动。对比后手工替换，再重启 mysqld@${port}（先从节点，主节点最后做或先切主）"
    fi
  done
}

# 只读：打印本机每个实例会生成的 my.cnf，以及 keepalived.conf（本机是 Router 且配置了 VIP 时）
act_preview() {
  local port iface prefix
  for port in $MY_PORTS; do
    echo "########## $NODE_HOST:$port 的 my.cnf（本机 $MY_NINST 个实例）##########"
    render_mycnf "$port" "$(server_id_of "$NODE_HOST" "$port")" "$NODE_HOST" "$MY_NINST" "$MY_ROUTER"
  done
  if [ -n "$VIP" ] && [ "$MY_ROUTER" = 1 ]; then
    vip_plan
    iface=$(resolve_vip_iface) || die "$iface"
    prefix=${VIP_PREFIX:-$(prefix_of_ip "$NODE_HOST")}
    [ -n "$prefix" ] || prefix=24
    echo
    echo "########## $NODE_HOST 的 keepalived.conf ##########"
    # shellcheck disable=SC2086
    render_keepalived_conf "$NODE_HOST" "$VIP_PRIO" "$iface" "$prefix" $VIP_PEERS
  fi
}

# ---- 修改账号密码（「修改账号密码」命令的集群部分）----
# ACCOUNT：app（业务账号）/ admin（集群管理账号）/ root（每个实例的 root，本机和「root 允许的来源」共用一个密码）。
# 改动只在主节点上做（组复制把用户表的改动带到所有实例）；没有主节点就不改。
# 密码不上命令行：主节点上用本机 socket 的 root 执行 SQL，验证时用临时配置文件（600）。
# 改完立刻验证：账号允许的来源包括本机就用新密码真登一次；否则核对密码字段确实变了。
# 验证不过就把原来的密码改回去（新建的账号删掉），并说清楚现在是什么状况。
# 「passwd-files」在每台服务器上跑：等复制跟上后用新密码在本机验证 root 并更新本机的 root 登录配置。
pw_cnf() { # pw_cnf <文件> <账号> <密码> <主机；空 = root 走 socket> <端口>
  local f=$1 u=$2 pw=$3 h=${4:-} port=$5
  if [ -n "$h" ]; then
    ( umask 077; printf '[client]\nuser = %s\npassword = "%s"\nhost = %s\nport = %s\nprotocol = tcp\nconnect-timeout = 10\n' "$u" "$pw" "$h" "$port" >"$f" )
  else
    ( umask 077; printf '[client]\nuser = root\npassword = "%s"\nsocket = %s\n' "$pw" "$(inst_sock "$port")" >"$f" )
  fi
  chmod 600 "$f"
}
pw_login() { # pw_login <端口> <账号> <密码> <主机；空 = root 走 socket>：用这组账号密码连一次本机实例
  local port=$1 u=$2 pw=$3 h=${4:-} f rc
  f="$AGENT_DIR/pwtest-$port-$$.cnf"
  pw_cnf "$f" "$u" "$pw" "$h" "$port"
  echo "SELECT 1;" | "$BASE_DIR/bin/mysql" --defaults-extra-file="$f" -N -B >/dev/null 2>&1
  rc=$?
  rm -f "$f"
  return $rc
}
mysql_pw() { # mysql_pw <端口> <密码> <SQL>：以 root、用指定密码在本机实例上执行（验证 / 改回去用）
  local port=$1 pw=$2 sql=$3 f rc
  f="$AGENT_DIR/pw-$port-$$.cnf"
  pw_cnf "$f" root "$pw" "" "$port"
  printf '%s\n' "$sql" | "$BASE_DIR/bin/mysql" --defaults-extra-file="$f" -N -B
  rc=$?
  rm -f "$f"
  return $rc
}
pw_auth_string() { # 账号现在的密码字段（用来核对确实变了；查不出来输出空）
  local port=$1 u=$2 h=$3 out
  out=$(mysql_root "$port" -e "SELECT COALESCE(authentication_string, '') FROM mysql.user WHERE user = '$u' AND host = '$h';" 2>/dev/null | tr -d '\r[:space:]') || out=""
  echo "$out"
}
# 把本机实例的 root 登录配置换成新的密码（和 write_client_cnf 生成的一样；那个在「原样取自」的库里，不能改）
rewrite_root_cnf() {
  local port=$1 pw=$2
  mkdir -p "$CRED_DIR"; chmod 700 "$CRED_DIR"
  ( umask 077; printf '[client]\nuser = root\npassword = "%s"\nsocket = %s\n' "$pw" "$(inst_sock "$port")" >"$CRED_DIR/$port.cnf" )
  chmod 600 "$CRED_DIR/$port.cnf"
  if [ ! -f "/usr/local/bin/mysql-$port" ]; then
    printf '#!/bin/sh\n# 由 Qimen 生成：以 root 登录本机 %s 实例\nexec %s/bin/mysql --defaults-extra-file=%s/%s.cnf "$@"\n' "$port" "$BASE_DIR" "$CRED_DIR" "$port" >"/usr/local/bin/mysql-$port"
    chmod 700 "/usr/local/bin/mysql-$port"
  fi
}
pw_members() { # 组复制的成员表；MYSQL_ROOT 用的是第一个实例
  local port=$1
  mysql_root "$port" -e "SELECT MEMBER_HOST, MEMBER_PORT, MEMBER_STATE, MEMBER_ROLE FROM performance_schema.replication_group_members ORDER BY MEMBER_HOST, MEMBER_PORT;" 2>&1 | tr -d '\r'
}
# 账号用的认证子句：插件可用（my.cnf 里 loose-mysql_native_password = ON 并已重启）时用 mysql_native_password，
# 老驱动（mysql-connector-j 8.0.x 且 useSSL=false）不用另加 allowPublicKeyRetrieval
auth_by() { # auth_by <端口>
  local n
  n=$(mysql_root "$1" -e "SELECT COUNT(*) FROM information_schema.PLUGINS WHERE PLUGIN_NAME = 'mysql_native_password' AND PLUGIN_STATUS = 'ACTIVE';" 2>/dev/null | tr -d '[:space:]') || n=""
  if [ "$n" = 1 ]; then echo "IDENTIFIED WITH mysql_native_password BY"; else echo "IDENTIFIED BY"; fi
}
act_passwd() {
  need_root
  [ "$IS_DB" = 1 ] || die "本机不是数据库服务器"
  local port user host old="" logmsg="" made=0 before after out members bad primary ph pp want=0 au rh root_sql rb
  case "$ACCOUNT" in app | admin | root) ;; *) die "不认识的账号：${ACCOUNT}（能改的是 app / admin / root）" ;; esac
  [ -n "$NEW_PASSWORD" ] || die "没有拿到新密码。没有改"
  is_ok_password "$NEW_PASSWORD" || die "新密码长度需 6-64，且只能包含字母数字和 _@#%^*+=.,:~!-。没有改"
  for port in $MY_PORTS; do port=$port; break; done
  [ -n "${port:-}" ] || die "本机没有数据库实例"
  [ -f "$CRED_DIR/$port.cnf" ] || die "实例 ${port} 还没有安装（先执行「安装 / 扩容」）"
  if ! out=$(mysql_root "$port" -e "SELECT 1;" 2>&1); then
    # 改 root 时：主节点一改完，组复制马上把新密码带到别的实例，而那几台手里的登录配置还是旧密码。
    # 用新密码登得进去 = 已经改完了（或者上次改到一半）：本机不用再改，登录配置由下一步（passwd-files）换
    if [ "$ACCOUNT" = root ] && pw_login "$port" root "$NEW_PASSWORD" ""; then
      log_info "本机实例 ${port} 上 root 的密码已经是新的了（主节点改完、复制已经带过来）：本机跳过，登录配置由下一步更新"
      exit 0
    fi
    die "连不上本机的实例 ${port}：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。没有改"
  fi
  members=$(pw_members "$port") || die "查不了集群成员：$(printf '%s' "$members" | tail -n 2 | tr '\n' ' ')。没有改"
  [ -n "$members" ] || die "本机的实例 ${port} 还没有加入集群。没有改"
  bad=$(printf '%s\n' "$members" | awk '$3 != "ONLINE" { printf "%s:%s（%s） ", $1, $2, $3 }')
  [ -z "$bad" ] || die "有成员不在线：${bad}。要所有实例都正常才能改密码（不然复制跟不上，各实例的密码会对不上）。没有改"
  primary=$(printf '%s\n' "$members" | awk '$4 == "PRIMARY" && $3 == "ONLINE" { print $1 ":" $2; exit }')
  [ -n "$primary" ] || die "集群现在没有主节点：改密码要把改动经组复制带到所有实例，没有主节点做不了。没有改"
  ph=$(hp_host "$primary"); pp=$(hp_port "$primary")
  if [ "$ph" != "$NODE_HOST" ] || ! in_list "$pp" $MY_PORTS; then
    log_info "本机的实例不是主节点（主节点是 ${primary}）：这一步由主节点那台来做，本机跳过"
    exit 0
  fi

  au=$(auth_by "$pp")
  if [ "$au" = "IDENTIFIED BY" ]; then log_warn "实例 ${pp} 还没有启用 mysql_native_password（my.cnf 里要有 loose-mysql_native_password = ON 并重启）：账号按默认方式改，不走 SSL 的 JDBC 连接串要加 allowPublicKeyRetrieval=true"; fi
  rh=${ROOT_HOST:-%}
  case "$ACCOUNT" in
    app)
      [ -n "$APP_USER" ] || die "这个部署没有配置业务账号：先在「编辑部署」里填「业务账号」「业务库」，点一次「安装」，再来改密码。没有改"
      user=$APP_USER; host=$APP_HOST; old=$APP_PASSWORD
      ;;
    admin)
      user=$CLUSTER_ADMIN_USER; host=$ADMIN_HOST; old=$CLUSTER_ADMIN_PASSWORD
      ;;
    root)
      user=root; host=localhost; old=$ROOT_PASSWORD
      ;;
  esac
  out=$(mysql_root "$pp" -e "SELECT COUNT(*) FROM mysql.user WHERE user = '$user' AND host = '$host';" 2>&1) || die "查不了账号在不在：$(printf '%s' "$out" | tail -n 1)。没有改"
  if [ "$(printf '%s' "$out" | tr -d '[:space:]')" = 0 ]; then made=1; else before=$(pw_auth_string "$pp" "$user" "$host"); fi

  # ---- 改 ----
  if [ "$made" = 1 ]; then
    case "$ACCOUNT" in
      app)
        [ -n "$APP_DB" ] || die "业务账号没有对应的库（「业务库」是空的）。没有改"
        if ! out=$(printf '%s\n' "CREATE USER '$user'@'$host' $au '$NEW_PASSWORD';" "GRANT ALL PRIVILEGES ON \`$APP_DB\`.* TO '$user'@'$host';" | mysql_root "$pp" 2>&1); then
          die "新建${ACCOUNT}账号失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。没有改"
        fi
        ;;
      admin)
        if ! out=$(printf '%s\n' "CREATE USER '$user'@'$host' $au '$NEW_PASSWORD';" "GRANT ALL PRIVILEGES ON *.* TO '$user'@'$host' WITH GRANT OPTION;" | mysql_root "$pp" 2>&1); then
          die "新建集群管理账号失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。没有改"
        fi
        ;;
      root)
        root_sql="ALTER USER 'root'@'localhost' $au '$NEW_PASSWORD';"
        if [ "$rh" != localhost ]; then
          root_sql="$root_sql
CREATE USER IF NOT EXISTS 'root'@'$rh' $au '$NEW_PASSWORD';
ALTER USER 'root'@'$rh' $au '$NEW_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO 'root'@'$rh' WITH GRANT OPTION;"
        fi
        if ! out=$(printf '%s\n' "$root_sql" | mysql_root "$pp" 2>&1); then
          die "改 root 密码失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。原来的密码没变"
        fi
        ;;
    esac
  else
    # 带密码的 SQL 一律从标准输入送给 mysql：写在 -e 里会出现在进程列表上
    if [ "$ACCOUNT" = root ] && [ "$rh" != localhost ]; then
      root_sql="ALTER USER 'root'@'localhost' $au '$NEW_PASSWORD';
CREATE USER IF NOT EXISTS 'root'@'$rh' $au '$NEW_PASSWORD';
ALTER USER 'root'@'$rh' $au '$NEW_PASSWORD';
GRANT ALL PRIVILEGES ON *.* TO 'root'@'$rh' WITH GRANT OPTION;"
    else
      root_sql="ALTER USER '$user'@'$host' $au '$NEW_PASSWORD';"
    fi
    if ! out=$(printf '%s\n' "$root_sql" | mysql_root "$pp" 2>&1); then
      die "改${ACCOUNT}账号密码失败：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')。原来的密码没变"
    fi
  fi

  # ---- 验证 ----
  case "$ACCOUNT" in
    root)
      if ! pw_login "$pp" root "$NEW_PASSWORD" ""; then
        rb="ALTER USER 'root'@'localhost' $au '$old';"
        if [ "$rh" != localhost ]; then
          rb="$rb
ALTER USER 'root'@'$rh' $au '$old';"
        fi
        if mysql_pw "$pp" "$NEW_PASSWORD" "$rb" >/dev/null 2>&1; then
          die "改完之后用新密码登不进去，已经改回原来的密码。没有改"
        fi
        die "改完之后用新密码登不进去，也没能改回去：用新密码在本机 ${BASE_DIR}/bin/mysql 登进去检查（Qimen 里先不要改保存的密码）"
      fi
      rewrite_root_cnf "$pp" "$NEW_PASSWORD"
      log_ok "root 的密码已改（主节点 ${primary}），并用新密码在本机验证过，本机的 root 登录配置已更新；别的服务器由下一步核对并更新"
      if [ "$rh" != localhost ]; then log_info "root@'$rh'（别的电脑用 root 连的）也一起改成新密码了"; fi
      ;;
    *)
      case "$host" in
        % | 127.0.0.1 | ::1)
          if ! pw_login "$pp" "$user" "$NEW_PASSWORD" 127.0.0.1; then
            if [ "$made" = 1 ]; then
              mysql_root "$pp" -e "DROP USER '$user'@'$host';" >/dev/null 2>&1 || true
              die "新建的账号用新密码登不进去，已经删掉刚建的账号。没有改"
            fi
            if [ -n "$old" ] && printf '%s\n' "ALTER USER '$user'@'$host' $au '$old';" | mysql_root "$pp" >/dev/null 2>&1; then
              die "改完之后用新密码登不进去，已经改回原来的密码。没有改"
            fi
            die "改完之后用新密码登不进去，也没能改回去：先不要关这个页面，用新密码登进去检查"
          fi
          ;;
        *)
          after=$(pw_auth_string "$pp" "$user" "$host")
          if [ "$made" = 0 ] && { [ -z "$after" ] || [ "$after" = "$before" ]; }; then
            die "改完之后核对，账号的密码字段没有变化。没有改"
          fi
          log_warn "${ACCOUNT}账号只允许从 ${host} 连过来，没法在本机试登录：核对过密码字段确实变了"
          ;;
      esac
      if [ "$made" = 1 ]; then
        log_info "账号 ${user}@'${host}' 原来还不存在（部署里改过账号名？），已经按原来的权限新建，旧名字的账号没有动（要删的话手工 DROP USER）"
      fi
      log_ok "${ACCOUNT}账号 ${user}@'${host}' 的密码已改（在主节点 ${primary} 上改，组复制会带到所有实例）"
      ;;
  esac
}

# passwd-files：在每台数据库服务器上跑（第 4 步「改密码」之后）。等复制跟上，用新密码在本机验证 root，
# 并把本机的 root 登录配置（$CRED_DIR）换成新的——管理脚本（状态、冒烟测试、切主）都靠它。
act_passwd_files() {
  need_root
  [ "$IS_DB" = 1 ] || { echo "本机没有数据库实例，跳过"; return 0; }
  case "$ACCOUNT" in root | app | admin) ;; *) die "不认识的账号：${ACCOUNT}" ;; esac
  local port i=0 okn=0 user host wait_secs step
  wait_secs=${QIMEN_PASSWD_WAIT_SECS:-60}; step=${QIMEN_PASSWD_STEP:-3}   # 只给离线测试用：等多久、每次等几秒
  for port in $MY_PORTS; do
    [ -f "$CRED_DIR/$port.cnf" ] || { log_info "实例 ${port} 还没有安装，跳过"; continue; }
    case "$ACCOUNT" in
      root)
        while :; do
          if pw_login "$port" root "$NEW_PASSWORD" ""; then okn=$((okn + 1)); break; fi
          i=$((i + step))
          if [ "$i" -ge "$wait_secs" ]; then
            die "本机实例 ${port} 用新密码还登不进去（等了 ${wait_secs} 秒）。数据库里的密码已经换了：Qimen 里保存的也是新的；这台是复制还没跟上，稍后再点一次「状态」看看"
          fi
          sleep "$step"
        done
        rewrite_root_cnf "$port" "$NEW_PASSWORD"
        ;;
      *)
        # 业务 / 管理账号：来源包括本机就等复制跟上后真登一次；否则只说明（已在主节点上核对过）
        case "$ACCOUNT" in
          app) user=$APP_USER; host=$APP_HOST ;;
          *) user=$CLUSTER_ADMIN_USER; host=$ADMIN_HOST ;;
        esac
        [ -n "$user" ] || continue
        case "$host" in
          % | 127.0.0.1 | ::1)
            while :; do
              if pw_login "$port" "$user" "$NEW_PASSWORD" 127.0.0.1; then okn=$((okn + 1)); break; fi
              i=$((i + step))
              if [ "$i" -ge "$wait_secs" ]; then
                die "本机实例 ${port} 上用新密码还登不进去（等了 ${wait_secs} 秒）：数据库里的密码已经换了（主节点上验证过），这台多半是复制还没跟上；稍后再点一次「状态」看看"
              fi
              sleep "$step"
            done
            ;;
          *) okn=$((okn + 1)) ;;
        esac
        ;;
    esac
  done
  if [ "$ACCOUNT" = root ]; then
    log_ok "本机 ${NODE_HOST}：${okn} 个实例用新密码登录验证通过；本机的 root 登录配置已更新"
  else
    log_ok "本机 ${NODE_HOST}：${okn} 个实例用新密码登录验证通过"
  fi
}

# 冒烟测试（在清单里第一台数据库服务器上做）：
#   1. 用本机 socket 上的 root 问组复制的成员表：成员都在线吗、主节点是谁；
#   2. 在主节点上建一个临时库（qimen_smoke_<时间戳>_<进程号>）→ 建表 → 插 3 行 → 读回核对 → 删库。
#      主节点就在本机：还是走本机 socket 的 root；
#      主节点在别的服务器上：用集群管理账号连过去——账号密码写在临时目录（700）里一个 600 的配置文件里交给 mysql，
#      不上命令行，脚本退出时连同临时目录一起删掉。
# 只动自己建的那个临时库。哪一步失败都先把临时库删掉再报错。
act_smoke() {
  [ "$IS_DB" = 1 ] || die "本机不是数据库服务器"
  [ -x "$BASE_DIR/bin/mysql" ] || die "本机没有安装 MySQL（先执行「安装 / 扩容」）"
  local port="" p members total online bad primary ph pp db out want left where cnf
  # shellcheck disable=SC2086
  for p in $MY_PORTS; do port=$p; break; done
  [ -n "$port" ] || die "本机没有数据库实例"
  [ -f "$CRED_DIR/$port.cnf" ] || die "实例 ${port} 还没有安装（先执行「安装 / 扩容」）"

  # ---- 1. 成员和主节点 ----
  if ! members=$(mysql_root "$port" 2>&1 <<'QIMEN_SQL_EOF'
SELECT MEMBER_HOST, MEMBER_PORT, MEMBER_STATE, MEMBER_ROLE FROM performance_schema.replication_group_members ORDER BY MEMBER_HOST, MEMBER_PORT;
QIMEN_SQL_EOF
  ); then
    die "连不上本机的实例 ${port}：$(printf '%s' "$members" | tail -n 2 | tr '\n' ' ')"
  fi
  members=$(printf '%s\n' "$members" | tr -d '\r' | awk 'NF >= 3')
  [ -n "$members" ] || die "本机的实例 ${port} 还没有加入集群（组复制的成员表是空的）。先执行「安装 / 扩容」，或者点「状态」看看"
  total=$(printf '%s\n' "$members" | awk 'END { print NR }')
  online=$(printf '%s\n' "$members" | awk '$3 == "ONLINE" { n++ } END { print n + 0 }')
  bad=$(printf '%s\n' "$members" | awk '$3 != "ONLINE" { printf "%s:%s（%s） ", $1, $2, $3 }')
  primary=$(printf '%s\n' "$members" | awk '$4 == "PRIMARY" && $3 == "ONLINE" { print $1 ":" $2; exit }')
  log_info "集群成员 ${total} 个，在线 ${online} 个；主节点 ${primary:-（没有）}"
  [ -z "$bad" ] || die "有成员不在线：${bad}。没有做写入测试；先点「状态」看是哪台有问题"
  [ -n "$primary" ] || die "集群现在没有主节点（没有成员是 PRIMARY），写不了。没有做写入测试"
  # shellcheck disable=SC2086
  if [ "$total" != "$(count_words $DB_NODES)" ]; then
    # shellcheck disable=SC2086
    log_warn "集群里有 ${total} 个成员，这个部署的清单里是 $(count_words $DB_NODES) 个实例：有实例还没加进来，或者清单里多了已经移除的"
  fi
  ph=$(hp_host "$primary"); pp=$(hp_port "$primary")
  is_uint "$pp" || die "认不出主节点的端口：${primary}"

  # ---- 2. 在主节点上写入、读回、删掉 ----
  # shellcheck disable=SC2086
  if [ "$ph" = "$NODE_HOST" ] && in_list "$pp" $MY_PORTS && [ -f "$CRED_DIR/$pp.cnf" ]; then
    where="本机的主节点 ${primary}"
    smoke_sql() { mysql_root "$pp"; }
  else
    case "$ph" in *[!A-Za-z0-9.:_-]* | '') die "认不出主节点的地址：${primary}" ;; esac
    where="主节点 ${primary}（不在本机，用集群管理账号 ${CLUSTER_ADMIN_USER} 连过去）"
    cnf="$AGENT_DIR/smoke.cnf"
    (umask 077 && cat >"$cnf" <<EOF
[client]
user = $CLUSTER_ADMIN_USER
password = "$CLUSTER_ADMIN_PASSWORD"
host = $ph
port = $pp
protocol = tcp
connect-timeout = 10
EOF
    )
    smoke_sql() { "$BASE_DIR/bin/mysql" --defaults-extra-file="$cnf" -N -B; }
  fi
  db="qimen_smoke_$(date +%s)_$$"
  case "$db" in *[!A-Za-z0-9_]*) die "临时库的名字不对：${db}" ;; esac
  smoke_drop() { echo "DROP DATABASE IF EXISTS \`$db\`;" | smoke_sql >/dev/null 2>&1 || true; }
  log_info "在${where}上做写入测试"
  if ! out=$(smoke_sql 2>&1 <<EOF
CREATE DATABASE \`$db\`;
CREATE TABLE \`$db\`.t (id INT PRIMARY KEY, v VARCHAR(64) NOT NULL) ENGINE=InnoDB;
INSERT INTO \`$db\`.t (id, v) VALUES (1, 'qimen-smoke-a'), (2, 'qimen-smoke-b'), (3, 'qimen-smoke-c');
EOF
  ); then
    smoke_drop
    die "写不进去（在${where}上建临时库 / 建表 / 插入失败）：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')"
  fi
  want=$(printf '3\t6\tqimen-smoke-a,qimen-smoke-b,qimen-smoke-c')
  if ! out=$(echo "SELECT COUNT(*), COALESCE(SUM(id), 0), GROUP_CONCAT(v ORDER BY id SEPARATOR ',') FROM \`$db\`.t;" | smoke_sql 2>&1); then
    smoke_drop
    die "读不回来：$(printf '%s' "$out" | tail -n 2 | tr '\n' ' ')"
  fi
  out=$(printf '%s' "$out" | tr -d '\r')
  if [ "$out" != "$want" ]; then
    smoke_drop
    die "读回来的和写进去的不一样：应该是 3 行（qimen-smoke-a,b,c），读到「$(printf '%s' "$out" | tr '\t' ' ' | head -n 2 | tr '\n' ' ')」"
  fi
  if ! out=$(echo "DROP DATABASE \`$db\`;" | smoke_sql 2>&1); then
    log_warn "临时库 ${db} 没删掉（$(printf '%s' "$out" | tail -n 1)），请手工删：DROP DATABASE ${db};"
    log_ok "冒烟测试通过：成员 ${online}/${total} 在线，在${where}上写入 3 行、读回一致"
    return 0
  fi
  left=$(echo "SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name = '$db';" | smoke_sql 2>/dev/null | tr -d '[:space:]') || left=""
  if [ "$left" != 0 ]; then log_warn "临时库 ${db} 好像还在，请手工删：DROP DATABASE ${db};"; fi
  log_ok "冒烟测试通过：成员 ${online}/${total} 在线，在${where}上建临时库、写入 3 行、读回一致，临时库已删除"
}

act_uninstall() {
  need_root
  # shellcheck disable=SC2086
  agent_uninstall "$(yes01 "${PURGE:-false}")" "$MY_ROUTER" $MY_PORTS
}

# 单节点现在是 Docker 里的一个实例；以前（2026-12-09 之前）单节点也是安装包装的：一个实例 + Router。
# 这条把那一套卸掉（清单里现在没有 router 这个角色了，所以这里不看角色，Router 一律按「有」处理——本来没有也不会出错）
act_uninstall_legacy() {
  need_root
  # shellcheck disable=SC2086
  agent_uninstall "$(yes01 "${PURGE:-false}")" 1 $MY_PORTS
}

case $action in
  validate) act_validate ;;            # 校验服务器清单和参数
  precheck) act_precheck ;;            # 系统、端口、磁盘、内存、时间差、VIP 条件（只读）
  prepare) act_prepare ;;              # 内核参数、THP、limits、SELinux、防火墙
  fetch) act_fetch ;;                  # 准备安装包
  install) act_install ;;              # 安装 Server / Shell，初始化并启动本机的实例
  init) act_init ;;                    # 创建集群 / 补齐成员、Router 账号、业务库和账号
  router) act_router ;;                # 安装并 bootstrap Router
  vip-check) act_vip_check ;;          # VIP 部署前的检查（只读）
  vip) act_vip ;;                      # 安装并配置 keepalived
  status) act_status ;;                # 集群状态
  router-status) act_router_status ;;  # 本机 Router 和 VIP
  access) act_access ;;                # 怎么连
  smoke) act_smoke ;;                  # 冒烟测试：成员都在线 + 主节点上写入、读回、删掉
  passwd) act_passwd ;;                # 修改账号密码（app / admin / root；在主节点上改）
  passwd-files) act_passwd_files ;;    # 改密码之后：各服务器等复制跟上、验证并更新本机 root 登录配置
  switchover) act_switchover ;;        # 切主到 TARGET
  recover) act_recover ;;              # 全部宕机后重新拉起
  remove) act_remove ;;                # 把 TARGET 移出集群
  stop-removed) act_stop_removed ;;    # 停掉被移出的实例
  tls) act_tls ;;                      # 换成用户自己的 TLS 证书（不选 = 恢复自带的）
  reconfigure) act_reconfigure ;;      # 重新算 my.cnf（不覆盖）
  preview) act_preview ;;              # 预览配置（只读）
  uninstall) act_uninstall ;;          # 卸载
  uninstall-legacy) act_uninstall_legacy ;;  # 卸载以前用安装包装的单节点
  *) die "未知动作: ${action}" ;;
esac
