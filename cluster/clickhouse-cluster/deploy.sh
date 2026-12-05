#!/usr/bin/env bash
# ClickHouse 高可用集群部署工具（Docker Compose + ClickHouse Keeper + HAProxy）
# 用法见 ./deploy.sh help
set -euo pipefail

ROOT=$(cd "$(dirname "$0")" && pwd)
. "$ROOT/lib/common.sh"
. "$ROOT/lib/tune.sh"
. "$ROOT/lib/render.sh"

CONF="$ROOT/cluster.conf"
BUILD="$ROOT/build"
ASSUME_CPU="" ASSUME_MEM_GB="" YES=0 KEEP=0 FORCE=0

usage() {
  cat <<'EOF'
用法：./deploy.sh [-c cluster.conf] [-y] [--force] <命令> [参数]

命令：
  check                       校验清单，检查 SSH、系统、端口、磁盘、时钟
  prepare                     节点初始化：安装 Docker、内核调优、目录、防火墙
  render [--assume-cpu N --assume-mem-gb N]
                              生成各节点配置到 build/<host>/（默认 SSH 探测硬件，
                              指定 --assume-* 则不连节点，便于离线审阅）
  push                        分发配置与镜像到各节点（集群运行中也可执行：账号、集群拓扑等
                              ClickHouse 支持热加载的配置会在几秒内生效，其余等 restart）
  up                          按 keeper → clickhouse → proxy 顺序启动并等待就绪
  down                        按 proxy → clickhouse → keeper 顺序停止（数据保留）
  restart                     滚动重启（逐台，等待副本恢复后再下一台），用于配置变更生效
  status                      集群健康状态：容器、keeper 角色、分片副本、复制延迟
  smoke [--keep]              冒烟测试：建复制表+分布式表，写入并校验各副本数据一致
  rolling-upgrade ch|keeper <镜像>
                              滚动升级 ClickHouse 或 Keeper 版本
  all                         check → prepare → render → push → up → smoke

选项：
  --force                     restart / rolling-upgrade 开始前会检查所有 Keeper 和 ClickHouse 节点，
                              有不健康的就不开始（此时再停一台，可能丢失 Keeper 多数派或让某个分片不可用）。
                              确认风险后可用 --force 跳过这项检查

修改配置的标准流程：编辑 cluster.conf → render → push → restart
EOF
}

# ---------- 远程辅助 ----------
compose() { local i=$1; shift; rsh "$i" "cd $BASE_DIR && docker compose $*"; }

keeper_4lw() {
  local i=$1 cmd=$2
  rsh "$i" "timeout 3 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$KEEPER_PORT && printf $cmd >&3 && cat <&3'" 2>/dev/null || true
}

keeper_mode() { keeper_4lw "$1" srvr | awk -F': ' '/^Mode/{print $2}'; }

wait_keeper_quorum() {
  local t i mode leaders ready total
  total=$(count_role keeper)
  for ((t = 0; t < 60; t++)); do
    leaders=0 ready=0
    for i in $(idx_with_role keeper); do
      mode=$(keeper_mode "$i")
      case $mode in leader) leaders=$((leaders + 1)); ready=$((ready + 1)) ;; follower) ready=$((ready + 1)) ;; esac
    done
    if [ $leaders -eq 1 ] && [ $ready -eq "$total" ]; then ok "Keeper 集群就绪：1 leader + $((total - 1)) follower"; return 0; fi
    sleep 3
  done
  die "Keeper 集群 180 秒内未形成 quorum（就绪 $ready/${total}，leader ${leaders}），查看日志：$KEEPER_DIR/logs"
}

wait_ch_healthy() {
  local i=$1 t st
  for ((t = 0; t < 90; t++)); do
    st=$(rsh "$i" "docker inspect -f '{{.State.Health.Status}}' ch-server" 2>/dev/null || true)
    [ "$st" = healthy ] && return 0
    sleep 3
  done
  die "${N_HOST[$i]} ClickHouse 270 秒内未就绪，查看日志：$DATA_DIR/logs/clickhouse-server.err.log"
}

# 等待本节点所有复制表可写且复制队列追平
wait_replicas_ok() {
  local i=$1 t r
  for ((t = 0; t < 100; t++)); do
    r=$(ch_query "$i" "SELECT countIf(is_readonly OR is_session_expired), max(absolute_delay), max(queue_size) FROM system.replicas FORMAT TSV" 2>/dev/null || echo "x")
    # shellcheck disable=SC2086
    set -- $r
    if [ $# -eq 3 ] && [ "$1" = 0 ] && [ "$2" -le 10 ] && [ "$3" -le 50 ]; then return 0; fi
    sleep 3
  done
  die "${N_HOST[$i]} 复制表 300 秒内未恢复（只读数/最大延迟秒/最大队列：${r}），已停止滚动操作"
}

# 探测一个节点：容器健康、复制表可写、复制延迟与队列在阈值内（阈值与 wait_replicas_ok 相同）。
# 不满足时把原因写到标准输出并返回 1。“查不了”和“查到了不健康”要分开说：比如改了端口并 push 之后、
# 重启之前，容器里的客户端配置和服务端会暂时对不上，那不等于节点坏了。
# 查询执行不了时隔 3 秒再试，共 3 次：刚 push 完改过的密码，服务端要几秒才热加载到。
ch_node_ok() {
  local i=$1 st r n=0
  st=$(rsh "$i" "docker inspect -f '{{.State.Health.Status}}' ch-server" 2>/dev/null || true)
  [ "$st" = healthy ] || { echo "容器状态 ${st:-查不到}"; return 1; }
  until r=$(ch_query "$i" "SELECT countIf(is_readonly OR is_session_expired), max(absolute_delay), max(queue_size) FROM system.replicas FORMAT TSV" 2>/dev/null); do
    n=$((n + 1))
    [ "$n" -lt 3 ] || { echo "容器健康，但查询执行不了：账号密码或端口对不上？"; return 1; }
    sleep 3
  done
  # shellcheck disable=SC2086
  set -- $r
  if [ $# -eq 3 ] && [ "$1" = 0 ] && [ "$2" -le 10 ] && [ "$3" -le 50 ]; then return 0; fi
  echo "复制表只读 ${1:-?} 张，最大延迟 ${2:-?} 秒，最大队列 ${3:-?}"
  return 1
}

# 滚动操作前的整体检查。逐台重启只保证“刚重启的这台”恢复了才动下一台，
# 但如果开始之前就有节点不健康，再停掉它的同伴就会出事，所以先看一遍全局。
precheck_keeper() {
  if [ "$FORCE" -eq 1 ]; then warn "已指定 --force，跳过 Keeper 整体健康检查"; return 0; fi
  local i mode bad=""
  for i in $(idx_with_role keeper); do
    mode=$(keeper_mode "$i")
    case $mode in
      leader|follower|standalone) ;;
      *) bad="$bad ${N_HOST[$i]}(${mode:-无响应})" ;;
    esac
  done
  [ -z "$bad" ] || die "Keeper 未全部就绪：${bad}。此时再停一台可能失去多数派（所有复制表变只读）。请先恢复（./deploy.sh up），确认风险后也可加 --force 跳过"
}

precheck_ch() {
  if [ "$FORCE" -eq 1 ]; then warn "已指定 --force，跳过 ClickHouse 整体健康检查"; return 0; fi
  local i why bad=""
  for i in $(idx_with_role ch); do
    why=$(ch_node_ok "$i") || bad="$bad ${N_HOST[$i]}(${why})"
  done
  [ -z "$bad" ] || die "以下 ClickHouse 节点没有通过检查（括号里是原因）：${bad}。此时重启它们的同分片副本可能让该分片不可用。请先用 ./deploy.sh status 排查恢复，确认风险后也可加 --force 跳过"
}

host_ports() {
  local i=$1 p=""
  has_role "$i" ch && p="$p $CH_HTTP_PORT $CH_TCP_PORT $CH_INTERSERVER_PORT $CH_METRICS_PORT"
  has_role "$i" keeper && p="$p $KEEPER_PORT $KEEPER_RAFT_PORT $KEEPER_METRICS_PORT"
  has_role "$i" proxy && p="$p $PROXY_HTTP_PORT $PROXY_TCP_PORT $PROXY_STATS_PORT"
  echo "$p" | tr ' ' '\n' | sort -nu | tr '\n' ' '
}

print_topology() {
  local s i line
  echo "集群 ${CLUSTER_NAME}："
  for s in $(shard_list); do
    line=""
    for i in $(idx_with_role ch); do [ "${N_SHARD[$i]}" = "$s" ] && line="$line ${N_HOST[$i]}(r${N_REPLICA[$i]})"; done
    echo "  分片 $s:$line"
  done
  line=""; for i in $(idx_with_role keeper); do line="$line ${N_HOST[$i]}(id=${N_KID[$i]})"; done
  echo "  Keeper:$line"
  line=""; for i in $(idx_with_role proxy); do line="$line ${N_HOST[$i]}"; done
  echo "  Proxy:${line:- 无}${VIP:+  VIP=$VIP}"
}

# ---------- VIP（keepalived） ----------
# 判断和操作都在节点侧的 remote/vip.sh 里：一台机器的 keepalived 只能归一套集群，不是自己的不碰。
# vip_node <下标>：这台机器要不要配 VIP（配置里启用了 VIP，且它是 proxy）
vip_node() { [ -n "$VIP" ] && has_role "$1" proxy; }
# vip_check_node <下标>：这台机器能不能配本集群的 VIP（归属、网卡）。不能时打印原因并返回非 0，不做任何改动
vip_check_node() {
  local i=$1
  rscript "$i" "$ROOT/remote/vip.sh" check --owner "$(keepalived_owner)" --vip "$VIP" --iface "$VIP_IFACE" 2>&1 \
    | sed "s/^/  [${N_HOST[$i]}] /"
}
# vip_ctl <下标> <restart|reload|stop|release>：本机的 keepalived 配置不是本集群的就不动它（restart / reload 报错，stop 跳过）；
# release 用在配置里已经去掉 VIP 的时候：keepalived 还挂在本集群名下就停掉并让出这台机器
vip_ctl() { rscript "$1" "$ROOT/remote/vip.sh" "$2" --owner "$(keepalived_owner)" --vip "$VIP"; }

# ---------- 命令 ----------
cmd_check() {
  validate_inventory
  ok "节点清单校验通过"
  print_topology
  local i info now skew fail=0
  for ((i = 0; i < NODE_COUNT; i++)); do
    local h=${N_HOST[$i]} ports
    ports=$(host_ports "$i")
    if ! info=$(rsh "$i" "
      . /etc/os-release; echo \"os=\$PRETTY_NAME\"
      echo cpu=\$(nproc)
      echo mem_mb=\$(awk '/MemTotal/{print int(\$2/1024)}' /proc/meminfo)
      echo time=\$(date +%s)
      d=$DATA_DIR; while [ ! -d \$d ]; do d=\$(dirname \$d); done
      echo disk_free_gb=\$(df -Pk \$d | awk 'NR==2{print int(\$4/1024/1024)}')
      echo docker=\$(docker --version 2>/dev/null | awk '{print \$3}' | tr -d ,)
      used=''; for p in $ports; do ss -ltn 2>/dev/null | awk 'NR>1{print \$4}' | grep -qE \":\$p\$\" && used=\"\$used \$p\"; done
      echo ports_used=\$used
      echo ours=\$(docker ps -q --filter name='^ch-' 2>/dev/null | wc -l)
    " 2>&1); then
      warn "$h SSH 连接失败：$info"; fail=1; continue
    fi
    now=$(date +%s)
    local os cpu mem t disk docker used ours
    os=$(echo "$info" | sed -n 's/^os=//p'); cpu=$(echo "$info" | sed -n 's/^cpu=//p')
    mem=$(echo "$info" | sed -n 's/^mem_mb=//p'); t=$(echo "$info" | sed -n 's/^time=//p')
    disk=$(echo "$info" | sed -n 's/^disk_free_gb=//p'); docker=$(echo "$info" | sed -n 's/^docker=//p')
    used=$(echo "$info" | sed -n 's/^ports_used=//p'); ours=$(echo "$info" | sed -n 's/^ours=//p')
    skew=$((now - t)); skew=${skew#-}
    ok "$h  [$os] ${cpu}核 $((mem / 1024))GB 磁盘可用${disk}GB docker=${docker:-未安装} 角色=${N_ROLES[$i]}"
    [ "$skew" -le 2 ] || warn "$h 与控制机时钟相差 ${skew}s，副本复制与 Keeper 对时钟敏感，请配置时间同步"
    if [ -n "${used// /}" ] && [ "${ours:-0}" -eq 0 ]; then warn "$h 端口已被占用：$used"; fail=1; fi
    # 这台机器能不能配 VIP：keepalived 有没有被别的集群占用、VIP_IFACE 指定的网卡在不在（原因由节点给出）
    if vip_node "$i"; then vip_check_node "$i" || fail=1; fi
    if has_role "$i" ch && [ "$mem" -lt 7000 ]; then warn "$h 内存不足 8GB，生产环境建议 ≥32GB"; fi
    if has_role "$i" ch && [ "${disk:-0}" -lt 50 ]; then warn "$h 数据盘可用空间不足 50GB"; fi
  done
  [ $fail -eq 0 ] || die "检查未通过，请处理上面的问题"
  ok "所有节点检查通过"
}

cmd_prepare() {
  validate_inventory
  local i ka
  for ((i = 0; i < NODE_COUNT; i++)); do
    ka=0
    has_role "$i" proxy && [ -n "$VIP" ] && ka=1
    log "准备节点 ${N_HOST[$i]}（${N_ROLES[$i]}）"
    rscript "$i" "$ROOT/remote/node-prepare.sh" \
      --roles "${N_ROLES[$i]}" --data-dir "$DATA_DIR" --keeper-dir "$KEEPER_DIR" \
      --docker-repo "$DOCKER_REPO" --registry-mirror "$REGISTRY_MIRROR" \
      --ports "$(host_ports "$i")" --keepalived "$ka"
  done
  ok "全部节点准备完成"
}

cmd_render() {
  validate_inventory
  while [ $# -gt 0 ]; do
    case $1 in
      --assume-cpu) ASSUME_CPU=$2; shift 2 ;;
      --assume-mem-gb) ASSUME_MEM_GB=$2; shift 2 ;;
      *) die "render 未知参数 $1" ;;
    esac
  done
  mkdir -p "$BUILD"
  local i cores mem hw
  for ((i = 0; i < NODE_COUNT; i++)); do
    if [ -n "$ASSUME_CPU" ] && [ -n "$ASSUME_MEM_GB" ]; then
      cores=$ASSUME_CPU mem=$((ASSUME_MEM_GB * 1024))
    else
      hw=$(rsh "$i" "nproc; awk '/MemTotal/{print int(\$2/1024)}' /proc/meminfo") \
        || die "${N_HOST[$i]} 无法探测硬件（可用 --assume-cpu/--assume-mem-gb 离线生成）"
      # shellcheck disable=SC2086
      set -- $hw; cores=$1 mem=$2
    fi
    render_node "$i" "$BUILD" "$cores" "$mem"
    ok "已生成 build/${N_HOST[$i]}/（${cores}核 $((mem / 1024))GB）"
  done
  print_topology >"$BUILD/TOPOLOGY.txt"
  chmod -R go-rwx "$BUILD"
}

cmd_push() {
  validate_inventory
  local i f bad="" want have
  for ((i = 0; i < NODE_COUNT; i++)); do
    [ -d "$BUILD/${N_HOST[$i]}" ] || die "缺少 build/${N_HOST[$i]}，请先执行 render"
    # build/ 必须是按当前配置渲染的：配置里有没有 VIP，要和渲染结果里有没有 keepalived 对得上
    want=0; have=0
    if vip_node "$i"; then want=1; fi
    if [ -d "$BUILD/${N_HOST[$i]}/keepalived" ]; then have=1; fi
    [ "$want" = "$have" ] || die "build/${N_HOST[$i]} 与当前配置里的 VIP 设置对不上（改了配置还没有重新 render？），请先执行 render"
  done
  # 要配 VIP 的机器先全部看一遍（keepalived 归属、网卡），有一台不满足就整体停下、一个文件都不分发。
  # 不然被拒绝时前面的节点已经换成新配置（运行中的 ClickHouse 还会立刻热加载），后面的还是旧的。
  for ((i = 0; i < NODE_COUNT; i++)); do
    vip_node "$i" || continue
    vip_check_node "$i" || bad="$bad ${N_HOST[$i]}"
  done
  [ -z "$bad" ] || die "以下机器不能配置 VIP（原因见上），没有分发任何文件：$bad"
  for ((i = 0; i < NODE_COUNT; i++)); do
    local h=${N_HOST[$i]}
    log "分发配置到 $h:$BASE_DIR"
    # 先传到暂存目录，再由 remote/apply-config.sh 原地同步进部署目录。
    # 不能删掉目录重新解包：config.d / users.d 是按目录挂进容器的，目录一旦重建，
    # 运行中的 ClickHouse 看到的就是被清空的旧目录（账号与集群定义失效，直到容器重建）。
    rsh "$i" "mkdir -p $BASE_DIR && rm -rf $BASE_DIR/.incoming"
    rpush_dir "$i" "$BUILD/$h" "$BASE_DIR/.incoming"
    rscript "$i" "$ROOT/remote/apply-config.sh" --base-dir "$BASE_DIR"
    # 安装前节点还会再检查一遍归属和网卡；没有归属标记的旧文件先备份再换
    if vip_node "$i"; then
      rscript "$i" "$ROOT/remote/vip.sh" install --owner "$(keepalived_owner)" --vip "$VIP" --iface "$VIP_IFACE" \
        --src "$BASE_DIR/keepalived"
    fi
    if [ -n "$OFFLINE_IMAGES_DIR" ]; then
      for f in "$OFFLINE_IMAGES_DIR"/*.tar; do
        [ -f "$f" ] || die "OFFLINE_IMAGES_DIR 中没有 *.tar"
        log "  加载离线镜像 $(basename "$f")"
        # shellcheck disable=SC2046
        ssh $(ssh_opts "$i") "$SSH_USER@$h" "$(sudo_prefix) docker load" <"$f" >/dev/null
      done
    else
      log "  拉取镜像"
      compose "$i" "pull -q"
    fi
    ok "$h 分发完成"
  done
}

cmd_up() {
  validate_inventory
  local i
  log "启动 Keeper"
  for i in $(idx_with_role keeper); do compose "$i" "up -d keeper"; done
  wait_keeper_quorum

  log "启动 ClickHouse"
  for i in $(idx_with_role ch); do compose "$i" "up -d clickhouse"; done
  for i in $(idx_with_role ch); do wait_ch_healthy "$i"; ok "${N_HOST[$i]} ClickHouse 就绪"; done
  local first
  first=$(idx_with_role ch); set -- $first; first=$1
  ch_query "$first" "SELECT count() FROM system.zookeeper WHERE path = '/'" >/dev/null \
    || die "ClickHouse 无法访问 Keeper，检查 keeper_client.xml 与网络"
  ok "ClickHouse ↔ Keeper 连通"

  if [ "$(count_role proxy)" -gt 0 ]; then
    log "启动 HAProxy"
    for i in $(idx_with_role proxy); do
      compose "$i" "up -d haproxy"
      if [ -n "$VIP" ]; then vip_ctl "$i" restart; else vip_ctl "$i" release; fi
    done
    ok "HAProxy 已启动"
  fi
  print_endpoints
}

print_endpoints() {
  local entry http=$PROXY_HTTP_PORT tcp=$PROXY_TCP_PORT
  if [ -n "$VIP" ]; then entry=$VIP
  elif [ "$(count_role proxy)" -gt 0 ]; then set -- $(idx_with_role proxy); entry=${N_HOST[$1]}
  else set -- $(idx_with_role ch); entry=${N_HOST[$1]}; http=$CH_HTTP_PORT tcp=$CH_TCP_PORT
  fi
  cat <<EOF

================ 集群已就绪 ================
HTTP   : http://$entry:$http   （JDBC: jdbc:clickhouse://$entry:${http}）
Native : $entry:$tcp
账号   : default（管理员） / ${APP_USER}（读写，异步写入） / ${RO_USER}（只读）
建表   : CREATE TABLE db.t_local ON CLUSTER $CLUSTER_NAME (...) ENGINE = ReplicatedMergeTree ORDER BY ...
         CREATE TABLE db.t ON CLUSTER $CLUSTER_NAME AS db.t_local ENGINE = Distributed($CLUSTER_NAME, db, t_local, rand())
监控   : 各 ClickHouse 节点 :$CH_METRICS_PORT/metrics，Keeper :$KEEPER_METRICS_PORT/metrics，HAProxy :$PROXY_STATS_PORT/metrics
===========================================
EOF
}

cmd_down() {
  validate_inventory
  if [ $YES -ne 1 ]; then
    printf '将停止整个集群（数据保留），确认？[y/N] '; read -r a; [ "$a" = y ] || exit 0
  fi
  local i
  for i in $(idx_with_role proxy); do
    [ -n "$VIP" ] && vip_ctl "$i" stop || true
    compose "$i" "stop haproxy"
  done
  for i in $(idx_with_role ch); do compose "$i" "stop clickhouse"; done
  for i in $(idx_with_role keeper); do compose "$i" "stop keeper"; done
  for ((i = 0; i < NODE_COUNT; i++)); do compose "$i" "down"; done
  ok "集群已停止"
}

# 滚动重启/升级 keeper：先 follower 后 leader，每台等待 quorum 恢复
rolling_keeper() {
  local image=${1:-} i leader="" order=""
  for i in $(idx_with_role keeper); do
    if [ "$(keeper_mode "$i")" = leader ]; then leader=$i; else order="$order $i"; fi
  done
  order="$order $leader"
  for i in $order; do
    log "重启 Keeper ${N_HOST[$i]}"
    if [ -n "$image" ]; then
      rsh "$i" "sed -i 's#^KEEPER_IMAGE=.*#KEEPER_IMAGE=$image#' $BASE_DIR/.env && (docker image inspect $image >/dev/null 2>&1 || docker pull -q $image)"
    fi
    compose "$i" "up -d --force-recreate keeper"
    wait_keeper_quorum
  done
}

# 滚动重启/升级 ClickHouse：逐台重启，等待健康且复制追平
rolling_ch() {
  local image=${1:-} i
  for i in $(idx_with_role ch); do
    log "重启 ClickHouse ${N_HOST[$i]}（s${N_SHARD[$i]}r${N_REPLICA[$i]}）"
    if [ -n "$image" ]; then
      rsh "$i" "sed -i 's#^CH_IMAGE=.*#CH_IMAGE=$image#' $BASE_DIR/.env && (docker image inspect $image >/dev/null 2>&1 || docker pull -q $image)"
    fi
    compose "$i" "up -d --force-recreate clickhouse"
    wait_ch_healthy "$i"
    wait_replicas_ok "$i"
    ok "${N_HOST[$i]} 已恢复"
  done
}

cmd_restart() {
  validate_inventory
  local i
  precheck_keeper
  precheck_ch
  rolling_keeper
  # Keeper 逐台重启时各 ClickHouse 节点会重连 Keeper，等复制表都恢复可写后再开始重启 ClickHouse
  if [ "$FORCE" -ne 1 ]; then
    for i in $(idx_with_role ch); do wait_replicas_ok "$i"; done
  fi
  rolling_ch
  for i in $(idx_with_role proxy); do
    log "重启 HAProxy ${N_HOST[$i]}"
    compose "$i" "up -d --force-recreate haproxy"
    if [ -n "$VIP" ]; then vip_ctl "$i" restart; else vip_ctl "$i" release; fi
    sleep 3
  done
  ok "滚动重启完成"
}

cmd_rolling_upgrade() {
  validate_inventory
  local what=${1:-} image=${2:-}
  [ -n "$image" ] || die "用法：rolling-upgrade ch|keeper <镜像>"
  case $what in
    ch) precheck_ch; rolling_ch "$image"; local var=CH_IMAGE ;;
    keeper) precheck_keeper; rolling_keeper "$image"; local var=KEEPER_IMAGE ;;
    *) die "用法：rolling-upgrade ch|keeper <镜像>" ;;
  esac
  ok "滚动升级完成"
  warn "请把 cluster.conf 中 $var 改为 ${image}，否则下次 render/push 会回退版本"
}

cmd_status() {
  validate_inventory
  local i st
  echo "== 容器 =="
  for ((i = 0; i < NODE_COUNT; i++)); do
    st=$(rsh "$i" "docker ps -a --filter name='^ch-' --format '{{.Names}}={{.Status}}' | tr '\n' ' '" 2>&1 || echo "SSH 失败")
    printf '  %-16s %s\n' "${N_HOST[$i]}" "$st"
  done
  echo "== Keeper =="
  for i in $(idx_with_role keeper); do
    printf '  %-16s %s\n' "${N_HOST[$i]}" "$(keeper_mode "$i" || true)"
  done
  local first
  first=$(idx_with_role ch); set -- $first; first=$1
  echo "== 分片/副本（从 ${N_HOST[$first]} 查看） =="
  ch_query "$first" "
    SELECT shard_num AS shard, replica_num AS replica, host_name, port, errors_count, slowdowns_count
    FROM system.clusters WHERE cluster = '$CLUSTER_NAME' ORDER BY shard, replica FORMAT PrettyCompactMonoBlock" || warn "查询失败"
  echo "== 复制异常（只读 / 延迟>30s / 队列>100） =="
  for i in $(idx_with_role ch); do
    ch_query "$i" "
      SELECT '${N_HOST[$i]}' AS host, database, table, is_readonly, absolute_delay, queue_size, inserts_in_queue, merges_in_queue
      FROM system.replicas WHERE is_readonly OR absolute_delay > 30 OR queue_size > 100 FORMAT PrettyCompactNoEscapes" 2>/dev/null \
      || warn "${N_HOST[$i]} 查询失败"
  done
  echo "（无输出表示复制正常）"
}

cmd_smoke() {
  validate_inventory
  [ "${1:-}" = "--keep" ] && KEEP=1
  local first i s total expect=100000
  first=$(idx_with_role ch); set -- $first; first=$1
  log "执行冒烟测试（在 ${N_HOST[$first]}）"
  sed "s/{CLUSTER}/$CLUSTER_NAME/g" "$ROOT/sql/smoke_test.sql" | rsh "$first" "docker exec -i ch-server clickhouse-client --multiquery"
  total=$(ch_query "$first" "SELECT count() FROM chcluster_smoke.events")
  [ "$total" = "$expect" ] || die "分布式表行数 ${total}，期望 $expect"
  ok "分布式表写入/查询正确：$total 行"

  # 每个分片内各副本行数必须一致
  local sum=0 ref cnt
  for s in $(shard_list); do
    ref=""
    for i in $(idx_with_role ch); do
      [ "${N_SHARD[$i]}" = "$s" ] || continue
      ch_query "$i" "SYSTEM SYNC REPLICA chcluster_smoke.events_local" >/dev/null
      cnt=$(ch_query "$i" "SELECT count() FROM chcluster_smoke.events_local")
      if [ -z "$ref" ]; then ref=$cnt; sum=$((sum + cnt)); fi
      [ "$cnt" = "$ref" ] || die "分片 $s 副本数据不一致：${N_HOST[$i]}=${cnt}，期望 $ref"
    done
    ok "分片 ${s}：各副本均为 $ref 行"
  done
  [ "$sum" = "$expect" ] || die "各分片行数合计 $sum ≠ $expect"

  if [ $KEEP -eq 0 ]; then
    ch_query "$first" "DROP DATABASE chcluster_smoke ON CLUSTER $CLUSTER_NAME SYNC" >/dev/null
    log "已清理测试库 chcluster_smoke"
  fi
  ok "冒烟测试通过：分片、副本复制、分布式 DDL 均正常"
}

# ---------- 入口 ----------
while [ $# -gt 0 ]; do
  case $1 in
    -c) CONF=$2; shift 2 ;;
    -y) YES=1; shift ;;
    --force) FORCE=1; shift ;;
    -h|--help|help) usage; exit 0 ;;
    *) break ;;
  esac
done
[ $# -ge 1 ] || { usage; exit 1; }
CMD=$1; shift
# --force 写在命令后面也认（./deploy.sh restart --force）
ARGS=()
for a in "$@"; do
  if [ "$a" = --force ]; then FORCE=1; else ARGS[${#ARGS[@]}]=$a; fi
done
set -- ${ARGS[@]+"${ARGS[@]}"}
load_config "$CONF"

case $CMD in
  check) cmd_check ;;
  prepare) cmd_prepare ;;
  render) cmd_render "$@" ;;
  push) cmd_push ;;
  up) cmd_up ;;
  down) cmd_down ;;
  restart) cmd_restart ;;
  status) cmd_status ;;
  smoke) cmd_smoke "$@" ;;
  rolling-upgrade) cmd_rolling_upgrade "$@" ;;
  all)
    cmd_check; cmd_prepare; cmd_render; cmd_push; cmd_up; cmd_smoke ;;
  *) usage; exit 1 ;;
esac
