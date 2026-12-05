#!/usr/bin/env bash
# 节点端入口：由中控机 run_agent 打包传到节点临时目录执行，执行完即删除。
# 用法: NODE_HOST=<本机IP> bash agent.sh <动作> [参数...]
set -e

AGENT_DIR=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck disable=SC1091
. "$AGENT_DIR/node.env"
for f in common os_detect os_tune tune install router keepalived; do
  # shellcheck disable=SC1090
  . "$AGENT_DIR/lib/$f.sh"
done
: "${NODE_HOST:?NODE_HOST 未设置}"
LOG_PREFIX="[$NODE_HOST]"
install_err_trap
export PATH="/usr/local/sbin:/usr/sbin:/sbin:$PATH"

port_in_use() {
  if command -v ss >/dev/null 2>&1; then
    ss -ltn 2>/dev/null | awk 'NR > 1 {print $4}' | grep -qE "[:.]$1\$"
  else
    netstat -ltn 2>/dev/null | awk '{print $4}' | grep -qE "[:.]$1\$"
  fi
}

# agent_precheck 是否Router(0/1) 端口...
agent_precheck() {
  local has_router=$1 errs=0 p q free_gb probe msg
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
      port_in_use "$q" && err "端口 $q 已被占用: $(ss -ltnp 2>/dev/null | grep -E "[:.]$q " | head -n 1)"
    done
  done
  if [ "$has_router" = 1 ] && ! systemctl is-active --quiet mysqlrouter 2>/dev/null; then
    for q in 6446 6447 6448 6449 6450 8443; do
      port_in_use "$q" && err "Router 端口 $q 已被占用"
    done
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

action=${1:-}
[ $# -gt 0 ] && shift
case $action in
  facts)
    detect_os
    echo "ARCH=$ARCH"
    echo "GLIBC=$GLIBC_FLAVOR"
    ;;
  precheck) agent_precheck "$@" ;;
  prepare) apply_os_tune "$@" ;;                  # 保留端口 放行端口 VRRP
  download) agent_download "$@" ;;                # 文件名 URL...
  install_mysql) install_mysql "$@" ;;            # server包 shell包
  instance) setup_instance "$@" ;;                # 端口 server_id 本机实例数 是否Router
  stop_instance) stop_instance "$@" ;;            # 端口
  shell_js) run_shell_js ;;
  router) setup_router "$@" ;;                    # router包 实例...
  vip_check) agent_vip_check ;;
  keepalived) setup_keepalived "$@" ;;            # 优先级 对端...
  uninstall) agent_uninstall "$@" ;;              # 清数据 是否Router 端口...
  *) die "未知动作: $action" ;;
esac
