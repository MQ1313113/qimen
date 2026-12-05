#!/usr/bin/env bash
# MySQL 高可用集群一键部署：InnoDB Cluster（MGR 单主 + MySQL Shell）+ MySQL Router + Keepalived VIP
# 在中控机上执行，通过 SSH 部署到各节点（节点就是本机时直接执行）。用法见 ./deploy.sh help
set -e

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
for f in common config ssh packages mgr; do
  # shellcheck disable=SC1090
  . "$SCRIPT_DIR/lib/$f.sh"
done
install_err_trap

usage() {
  cat <<'EOF'
用法: ./deploy.sh [-c cluster.conf] <命令> [参数]

部署:
  all                     precheck → install → init → router → vip → status 一条龙
  precheck                检查 SSH、系统版本、glibc、端口占用、磁盘、内存、时间差
  install                 系统调优、安装 MySQL Server / Shell、生成 my.cnf、初始化并启动所有实例
  init                    创建 InnoDB Cluster 并加入所有实例（幂等，可重复执行，会补齐缺失成员）
  router                  在 ROUTER_NODES 上部署 MySQL Router
  vip                     在 ROUTER_NODES 上部署 keepalived VIP（需配置 VIP）

运维:
  status                  集群 / Router / VIP 状态
  switchover IP:端口      把主节点切换到指定实例（计划内维护用）
  add-node IP:端口        扩容：先把实例加入 cluster.conf 的 DB_NODES，再执行
  remove-node IP:端口 [--force]
                          缩容：先从 DB_NODES 删除，再执行；实例会被停止但数据保留
  recover [IP:端口]       集群所有节点都宕过机（断电等）后重新拉起集群；可指定数据最新的实例
  render [--mem MB] [--cpu N] [--disk nvme|ssd|hdd] [--instances N] [--numa N]
                          不连节点，在本机预览生成的 my.cnf / keepalived.conf
  uninstall [--purge]     停止并卸载所有组件；--purge 同时删除数据（不可恢复！）
EOF
}

setup_runtime() {
  PKG_DIR="$SCRIPT_DIR/packages"
  STATE_DIR="$SCRIPT_DIR/.state"
  LOG_DIR="$SCRIPT_DIR/logs/$(date +%Y%m%d-%H%M%S)-$CMD"
  mkdir -p "$PKG_DIR" "$STATE_DIR/facts" "$LOG_DIR"
  WORK_DIR=$(mktemp -d /tmp/mysql-cluster-ctl.XXXXXX)
  chmod 700 "$WORK_DIR"
  ON_EXIT_CLEANUP='rm -rf "$WORK_DIR"'
  STAGE_DIR="$WORK_DIR/stage"
  mkdir -p "$STAGE_DIR/lib" "$STAGE_DIR/templates"
  cp "$SCRIPT_DIR"/lib/*.sh "$STAGE_DIR/lib/"
  cp "$SCRIPT_DIR"/templates/* "$STAGE_DIR/templates/"
  (umask 077 && write_node_env >"$STAGE_DIR/node.env")
  init_ssh
  detect_local_ips
}

banner() { printf '\n%s========== %s ==========%s\n' "$C_GREEN" "$*" "$C_RESET"; }

# ------------------------------------------------------------------ precheck
precheck_host() {
  local host=$1 out="$LOG_DIR/$1.precheck.log" rc epoch skew
  log_info "---- ${host}（$(host_roles "$host")）----"
  if ! node_exec "$host" "true" </dev/null >/dev/null 2>"$LOG_DIR/$host.ssh.err"; then
    log_error "$host SSH 连接失败: $(cat "$LOG_DIR/$host.ssh.err")"
    log_error "  请确认免密登录: ssh-copy-id -p $SSH_PORT $SSH_USER@${host}；非 root 用户需要免密 sudo"
    return 1
  fi
  set +e
  # shellcheck disable=SC2046
  run_agent "$host" precheck "$(router_flag "$host")" $(host_ports "$host") >"$out" 2>&1
  rc=$?
  set -e
  grep -vE '^(EPOCH|HOSTNAME|ARCH|GLIBC)=' "$out" || true
  # 只在拿到有效 glibc 时缓存，避免把 GLIBC= 空行写进 facts 污染后续 install
  if grep -q '^GLIBC=2' "$out"; then
    grep -E '^(ARCH|GLIBC)=' "$out" >"$STATE_DIR/facts/$host"
  else
    rm -f "$STATE_DIR/facts/$host"
  fi
  epoch=$(sed -n 's/^EPOCH=//p' "$out")
  if [ -n "$epoch" ]; then
    skew=$(($(date +%s) - epoch))
    [ "$skew" -lt 0 ] && skew=$((-skew))
    if [ "$skew" -gt 5 ]; then log_warn "$host 与中控机时间相差约 ${skew} 秒，请配置 NTP/chrony"; fi
  fi
  HOSTNAMES="${HOSTNAMES:-} $(sed -n 's/^HOSTNAME=//p' "$out")"
  return $rc
}

cmd_precheck() {
  banner "预检查"
  local host failed=""
  HOSTNAMES=""
  for host in ${1:-$(all_hosts)}; do
    precheck_host "$host" || failed="$failed $host"
  done
  local dup
  dup=$(echo $HOSTNAMES | tr ' ' '\n' | sort | uniq -d | tr '\n' ' ')
  [ -z "$dup" ] || log_warn "多台机器主机名相同: ${dup}（不影响集群，但会给运维识别带来困扰）"
  [ -z "$failed" ] || die "预检查未通过:$failed"
  log_ok "预检查全部通过"
}

# ------------------------------------------------------------------ install
job_install() {
  local host=$1 port ninst srv sh
  push_offline_deps "$host" || return 1
  run_agent "$host" prepare "$(host_reserved_ports "$host")" "$(host_tcp_ports "$host")" "$(vrrp_flag "$host")" </dev/null || return 1
  is_db_host "$host" || return 0
  deliver_pkg "$host" server || return 1
  deliver_pkg "$host" shell || return 1
  # 安装包名先解析出来并检查：host_fact 的 die 在 $(...) 中不会终止控制机
  srv=$(host_pkg_file "$host" server) || die "$host 无法确定 MySQL Server 安装包（先执行 ./deploy.sh precheck）"
  sh=$(host_pkg_file "$host" shell) || die "$host 无法确定 MySQL Shell 安装包（先执行 ./deploy.sh precheck）"
  run_agent "$host" install_mysql "$srv" "$sh" || return 1
  ninst=$(count_words $(host_ports "$host"))
  for port in $(host_ports "$host"); do
    run_agent "$host" instance "$port" "$(server_id_of "$host" "$port")" "$ninst" "$(router_flag "$host")" || return 1
  done
}

cmd_install() {
  banner "安装 MySQL 并初始化实例"
  local hosts=${1:-$(all_hosts)} h dbh=""
  for h in $hosts; do is_db_host "$h" && dbh="$dbh $h"; done
  prefetch_packages "$dbh" server shell
  # shellcheck disable=SC2086
  run_parallel job_install $hosts
  log_ok "所有实例已启动"
}

# ------------------------------------------------------------------ init
cmd_init() {
  banner "创建 / 补齐 InnoDB Cluster"
  js_init | run_mgr_js || die "集群初始化失败（见上方 MySQL Shell 输出）"
}

# ------------------------------------------------------------------ router
job_router() {
  local host=$1 rp
  push_offline_deps "$host" || return 1
  run_agent "$host" prepare "$(host_reserved_ports "$host")" "$(host_tcp_ports "$host")" "$(vrrp_flag "$host")" </dev/null || return 1
  deliver_pkg "$host" router || return 1
  rp=$(host_pkg_file "$host" router) || die "$host 无法确定 MySQL Router 安装包（先执行 ./deploy.sh precheck）"
  # shellcheck disable=SC2086
  run_agent "$host" router "$rp" $DB_NODES
}

cmd_router() {
  banner "部署 MySQL Router"
  if [ -z "$ROUTER_NODES" ]; then
    log_warn "未配置 ROUTER_NODES，跳过"
    return 0
  fi
  prefetch_packages "$ROUTER_NODES" router
  # 逐台 bootstrap，避免并发写集群元数据
  PARALLEL=0 run_parallel job_router $ROUTER_NODES
}

# ------------------------------------------------------------------ vip
cmd_vip() {
  banner "部署 keepalived VIP"
  if [ -z "$VIP" ]; then
    log_info "未配置 VIP，跳过"
    return 0
  fi
  local host peer peers prio=100 bad=""
  # 先把所有 Router 机器检查一遍再动手：只要有一台不满足（VIP_IFACE 写的网卡不存在、
  # keepalived 已被别的集群占用），就一台都不部署，不留下「只装了一半」的 VIP
  for host in $ROUTER_NODES; do
    LOG_PREFIX="[$host]" run_agent "$host" vip_check || bad="$bad $host"
  done
  [ -z "$bad" ] || die "以下机器不满足部署 VIP 的条件（原因见上），未做任何改动:$bad"
  for host in $ROUTER_NODES; do
    peers=""
    for peer in $ROUTER_NODES; do [ "$peer" = "$host" ] || peers="$peers $peer"; done
    push_offline_deps "$host"
    # shellcheck disable=SC2086
    LOG_PREFIX="[$host]" run_agent "$host" keepalived "$prio" $peers || die "$host keepalived 部署失败"
    prio=$((prio - 10))
  done
}

# ------------------------------------------------------------------ status
cmd_status() {
  banner "集群状态"
  js_status | run_mgr_js || log_error "获取集群状态失败"
  if [ -n "$ROUTER_NODES" ]; then
    banner "Router / VIP"
    local host st vip_here
    for host in $ROUTER_NODES; do
      st=$(node_exec "$host" "systemctl is-active mysqlrouter 2>/dev/null; true" </dev/null 2>/dev/null || echo "SSH 不通")
      vip_here=""
      if [ -n "$VIP" ] && node_exec "$host" "ip -o -4 addr show | grep -q ' $VIP/'" </dev/null 2>/dev/null; then
        vip_here="  ← VIP $VIP"
      fi
      printf '  %-16s mysqlrouter: %s%s\n' "$host" "$st" "$vip_here"
    done
  fi
}

print_access_info() {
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
  banner "部署完成"
  cat <<EOF
  读写（始终路由到主节点）     $entry 端口 6446
  只读（轮询各从节点）         $entry 端口 6447
  自动读写分离（单连接）       $entry 端口 6450
  集群管理账号                 ${CLUSTER_ADMIN_USER}（密码见 $CRED_FILE 或 cluster.conf）
EOF
  [ -n "${APP_USER:-}" ] && echo "  业务账号                     $APP_USER → 库 $APP_DB"
  cat <<EOF
  节点本机登录                 mysql-<端口>（如 mysql-3306，root 免密）
  查看状态                     ./deploy.sh status
EOF
}

cmd_all() {
  cmd_precheck
  cmd_install
  cmd_init
  cmd_router
  cmd_vip
  cmd_status
  print_access_info
}

# ------------------------------------------------------------------ 运维
require_member() {
  [ -n "$1" ] || die "请指定 IP:端口"
  in_list "$1" $DB_NODES || die "$1 不在 cluster.conf 的 DB_NODES 中"
}

cmd_add_node() {
  require_member "$1"
  local host
  host=$(hp_host "$1")
  cmd_precheck "$host"
  cmd_install "$host"
  cmd_init
  if [ $(( $(count_words $DB_NODES) % 2 )) -eq 0 ]; then
    log_warn "当前实例数为偶数，建议再加一个实例凑成奇数"
  fi
}

cmd_remove_node() {
  local target=$1 force=false
  [ "${2:-}" = --force ] && force=true
  [ -n "$target" ] || die "请指定 IP:端口"
  in_list "$target" $DB_NODES && die "请先把 $target 从 cluster.conf 的 DB_NODES 中删除，再执行 remove-node（否则下次 init 会把它加回来）"
  js_remove "$target" "$force" | run_mgr_js || die "移除失败（实例已不可达时可加 --force）"
  run_agent "$(hp_host "$target")" stop_instance "$(hp_port "$target")" </dev/null ||
    log_warn "停止 $target 失败，请手工执行 systemctl disable --now mysqld@$(hp_port "$target")"
}

cmd_switchover() {
  require_member "$1"
  js_switchover "$1" | run_mgr_js || die "切换失败"
}

cmd_recover() {
  [ -z "${1:-}" ] || require_member "$1"
  js_recover "${1:-}" | run_mgr_js || die "恢复失败"
}

cmd_uninstall() {
  local purge=0 host answer
  [ "${1:-}" = --purge ] && purge=1
  log_warn "即将停止并卸载以下机器上的 MySQL / Router / keepalived: $(all_hosts)"
  [ "$purge" = 1 ] && log_warn "--purge：会删除 $DATA_ROOT/<端口> 下的全部数据，不可恢复！"
  printf '确认请输入集群名 %s: ' "$CLUSTER_NAME"
  read -r answer
  [ "$answer" = "$CLUSTER_NAME" ] || die "已取消"
  for host in $(all_hosts); do
    # shellcheck disable=SC2046
    LOG_PREFIX="[$host]" run_agent "$host" uninstall "$purge" "$(router_flag "$host")" $(host_ports "$host") </dev/null ||
      log_error "$host 卸载失败"
  done
}

cmd_render() {
  local ninst="" hp host port
  while [ $# -gt 0 ]; do
    case $1 in
      --mem) FACT_MEM_MB=$2; shift 2 ;;
      --cpu) FACT_CPU=$2; shift 2 ;;
      --disk) FACT_DISK=$2; shift 2 ;;
      --numa) FACT_NUMA=$2; shift 2 ;;
      --instances) ninst=$2; shift 2 ;;
      *) die "render 未知参数: $1" ;;
    esac
  done
  export FACT_MEM_MB FACT_CPU FACT_DISK FACT_NUMA
  hp=${DB_NODES%% *}
  host=$(hp_host "$hp") port=$(hp_port "$hp")
  [ -n "$ninst" ] || ninst=$(count_words $(host_ports "$host"))
  (
    . "$SCRIPT_DIR/lib/tune.sh"
    . "$SCRIPT_DIR/lib/keepalived.sh"
    echo "########## $host:$port 的 my.cnf（本机 $ninst 个实例）##########"
    render_mycnf "$port" "$(server_id_of "$host" "$port")" "$host" "$ninst" "$(router_flag "$host")"
    if [ -n "$VIP" ]; then
      local first peers="" p
      first=${ROUTER_NODES%% *}
      for p in $ROUTER_NODES; do [ "$p" = "$first" ] || peers="$peers $p"; done
      echo
      echo "########## $first 的 keepalived.conf ##########"
      # shellcheck disable=SC2086
      render_keepalived_conf "$first" 100 "${VIP_IFACE:-eth0}" "${VIP_PREFIX:-24}" $peers
    fi
  )
}

# ------------------------------------------------------------------ main
CONF_FILE="$SCRIPT_DIR/cluster.conf"
while [ $# -gt 0 ]; do
  case $1 in
    -c | --config) CONF_FILE=$2; shift 2 ;;
    -h | --help | help) usage; exit 0 ;;
    *) break ;;
  esac
done
CMD=${1:-}
[ -n "$CMD" ] || { usage; exit 1; }
shift

load_config "$CONF_FILE"
if [ "$CMD" = render ]; then
  cmd_render "$@"
  exit 0
fi
setup_runtime

case $CMD in
  all) cmd_all ;;
  precheck) cmd_precheck ;;
  install) cmd_install ;;
  init) cmd_init ;;
  router) cmd_router ;;
  vip) cmd_vip ;;
  status) cmd_status ;;
  switchover) cmd_switchover "${1:-}" ;;
  add-node) cmd_add_node "${1:-}" ;;
  remove-node) cmd_remove_node "${1:-}" "${2:-}" ;;
  recover) cmd_recover "${1:-}" ;;
  uninstall) cmd_uninstall "${1:-}" ;;
  *) usage; die "未知命令: $CMD" ;;
esac
