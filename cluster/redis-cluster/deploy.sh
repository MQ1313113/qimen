#!/usr/bin/env bash
# Redis Cluster 一键部署（Docker host 网络 · 多主机 · 控制机 SSH 分发）
# 用法见 ./deploy.sh help 或 README.md
set -Eeuo pipefail

ROOT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
for f in common topology redis_conf precheck nodes cluster; do
  # shellcheck source=/dev/null
  source "$ROOT_DIR/lib/$f.sh"
done
# 只有真正意外退出才打印失败信息；被 if / || 正常处理的失败不再误报（见 lib/common.sh）
install_err_trap

usage() {
  cat <<'EOF'
用法: ./deploy.sh [选项] <命令> [目标]

部署
  plan                 只计算并打印节点分布与高可用校验（不连接主机）
  precheck             预检所有主机（SSH、Docker、端口、磁盘、内核参数）
  install              系统调优 + 安装 Docker + 分发镜像和配置 + 启动所有实例（可重复执行）
  create               创建集群；集群已存在时补齐缺失节点（扩容对账）
  all                  install + create + status，一步到位
  add-node             扩容：先在 cluster.conf 中增加 HOSTS 和/或调大 MASTERS，再执行本命令

运维
  status               集群与各节点状态
  check                健康检查，退出码 0=正常 1=故障 2=告警（可接入 cron/监控）
  restart [目标]       滚动重启（主节点先切换再重启，业务不中断），修改配置后用它生效
  start|stop [目标]    启动/停止容器
  restore-masters      故障转移后让初始主节点重新接管，恢复主节点分散分布
  destroy              删除全部容器（默认保留数据；加 --purge-data 同时删除数据）
  info                 打印客户端连接信息

目标: 留空=全部节点；IP=该主机全部实例；IP:端口=单个实例

选项
  -c, --config FILE    配置文件（默认 ./cluster.conf）
  -y, --yes            跳过确认
  --force              拓扑不满足高可用要求时仍继续（仅限测试）
  --purge-data         destroy 时删除数据目录
EOF
}

CONFIG="$ROOT_DIR/cluster.conf"
ASSUME_YES=0; FORCE=0; PURGE=0
CMD=""; TARGET=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    -c|--config) CONFIG=$2; shift 2;;
    -y|--yes) ASSUME_YES=1; shift;;
    --force) FORCE=1; shift;;
    --purge-data) PURGE=1; shift;;
    -h|--help|help) usage; exit 0;;
    -*) die "未知选项: $1";;
    *) if [[ -z "$CMD" ]]; then CMD=$1; else TARGET=$1; fi; shift;;
  esac
done
[[ -n "$CMD" ]] || { usage; exit 1; }

load_config "$CONFIG"

# 有变更的命令记录日志
case "$CMD" in
  install|create|all|add-node|restart|start|stop|restore-masters|destroy)
    LOG="$OUTPUT_DIR/deploy-$(date +%Y%m%d-%H%M%S)-$CMD.log"
    exec > >(tee -a "$LOG") 2>&1
    info "日志: $LOG";;
esac

require_topology() {
  [[ -f "$(topo_file)" ]] || die "未找到 $(topo_file)，请先执行 install"
  topo_load
}

show_plan() {
  topo_load
  local before=${#T_SHARD[@]}
  topo_extend
  info "集群 ${CLUSTER_NAME}：${MASTERS} 主 × ${REPLICAS_PER_MASTER} 从，共 ${#T_SHARD[@]} 个实例，${#HOSTS[@]} 台主机"
  topo_print
  if [[ $before -gt 0 && ${#TOPO_ADDED[@]} -gt 0 ]]; then
    info "相对现有拓扑新增 ${#TOPO_ADDED[@]} 个实例:"
    local i; for i in "${TOPO_ADDED[@]}"; do echo "  + 分片 ${T_SHARD[$i]} ${T_ROLE[$i]} ${T_HOST[$i]}:${T_PORT[$i]}"; done
  fi
  if topo_validate; then ok "高可用校验通过：任意一台主机宕机，集群仍可自动故障转移并保持全部槽位可用"; fi
}

do_install() {
  ensure_password
  topo_prepare
  precheck_all
  install_all
}

print_info() {
  ensure_password
  require_topology
  local i nodes=()
  for i in "${!T_HOST[@]}"; do nodes+=("${T_HOST[$i]}:${T_PORT[$i]}"); done
  cat <<EOF
集群节点（客户端配置任意几个即可，建议全部写上）:
  $(IFS=,; echo "${nodes[*]}")
密码: 见 $OUTPUT_DIR/credentials（权限 600）
命令行连接示例:
  REDISCLI_AUTH=\$(sed -n 's/^REDIS_PASSWORD=//p' $OUTPUT_DIR/credentials) redis-cli -c -h ${T_HOST[0]} -p ${T_PORT[0]}
客户端注意:
  - 必须使用 Cluster 模式客户端（Jedis Cluster / Lettuce / redis-py RedisCluster / go-redis ClusterClient）
  - 已禁用的命令: ${DISABLE_COMMANDS:-无}
  - 多 key 操作需使用 hash tag（如 {user:1}:a 与 {user:1}:b）保证在同一槽位
EOF
}

case "$CMD" in
  plan)     show_plan;;
  precheck) topo_prepare; precheck_all; ok "预检通过";;
  install)  do_install; ok "安装完成，下一步: ./deploy.sh create";;
  create)   require_topology; cluster_create; cluster_status;;
  all)      do_install; cluster_create; cluster_status; echo; print_info;;
  add-node)
    require_topology
    show_plan
    [[ ${#TOPO_ADDED[@]} -gt 0 ]] || die "没有需要新增的实例（请先在 cluster.conf 中增加 HOSTS 或调大 MASTERS）"
    confirm "确认按以上计划扩容" yes || die "已取消"
    do_install
    topo_load
    cluster_create
    cluster_status
    warn "已有实例的 maxmemory 按新的单机实例数重新计算并已写入配置，执行 ./deploy.sh restart 滚动生效";;
  status)   require_topology; cluster_status;;
  check)    require_topology; trap - ERR; ERR_INFO=""; set +e; cluster_check; exit $?;;
  start)    require_topology; select_nodes "$TARGET"; docker_on_selected start;;
  stop)
    require_topology; select_nodes "$TARGET"
    [[ -n "$TARGET" ]] || confirm "将停止全部 ${#SEL_HOST[@]} 个实例，集群将不可用" yes || die "已取消"
    docker_on_selected stop;;
  restart)
    require_topology; select_nodes "$TARGET"
    rolling_restart
    [[ -n "$TARGET" ]] || restore_masters;;
  restore-masters) require_topology; restore_masters;;
  destroy)  require_topology; destroy_all "$PURGE";;
  info)     print_info;;
  *) usage; die "未知命令: $CMD";;
esac
