#!/usr/bin/env bash
# EMQX 高可用集群部署工具（Docker Compose + 静态集群发现 + HAProxy + keepalived VIP）
# 用法见 ./deploy.sh help
set -euo pipefail

ROOT=$(cd "$(dirname "$0")" && pwd)
. "$ROOT/lib/common.sh"
. "$ROOT/lib/tune.sh"
. "$ROOT/lib/render.sh"

CONF="$ROOT/cluster.conf"
BUILD="$ROOT/build"
ASSUME_CPU="" ASSUME_MEM_GB="" YES=0
HW_C=(); HW_M=(); CAP=(); POOL=1

usage() {
  cat <<'EOF'
用法：./deploy.sh [-c cluster.conf] [-y] <命令> [参数]

命令：
  check                       校验清单，检查 SSH、系统、端口、磁盘、时钟
  prepare                     节点初始化：安装 Docker、百万连接内核调优、目录、防火墙（并发执行）
  render [--assume-cpu N --assume-mem-gb N]
                              生成各节点配置到 build/<ip>/（默认 SSH 探测硬件，
                              指定 --assume-* 则不连节点，便于离线审阅）
  push                        分发配置与镜像到各节点
  up                          按 core → replicant → lb 顺序启动，等待集群组建，初始化认证与账号
  down                        按 lb → emqx 顺序停止（数据保留）
  restart                     滚动重启（逐台，等待重新入群后再下一台），用于配置变更生效
  status                      集群健康：容器、集群成员、各节点连接数、HAProxy 后端、VIP 所在
  smoke                       冒烟测试：跨节点消息同步、MQTT 认证（经 VIP 与直连）、HAProxy 后端
  bench <conn|pub|sub> [emqtt-bench 参数]
                              在 lb 节点上用 emqtt-bench 压测入口，例：bench conn -c 50000 -i 5
  upgrade <镜像>              滚动升级 EMQX，如 upgrade emqx/emqx:5.8.9
  all                         check → prepare → render → push → up → smoke

修改配置的标准流程：编辑 cluster.conf → render → push → restart
EOF
}

# ---------- 远程辅助 ----------
compose() { local i=$1; shift; rsh "$i" "cd $BASE_DIR && docker compose $*"; }

emqx_up_ok() { rsh "$1" "docker exec emqx curl -sf -m 3 http://${N_IP[$1]}:$DASHBOARD_PORT/status" >/dev/null 2>&1; }

wait_emqx_up() {
  local i=$1 t
  for ((t = 0; t < 60; t++)); do
    emqx_up_ok "$i" && return 0
    sleep 3
  done
  die "${N_IP[$i]} EMQX 180 秒内未就绪，查看日志：docker logs emqx 或 $DATA_DIR/log/"
}

# 从节点 <下标> 看到的 running 节点数
running_count() {
  local r
  r=$(emqx_api "$1" GET /nodes 2>/dev/null) || { echo 0; return; }
  [ "$(api_code "$r")" = 200 ] || { echo 0; return; }
  api_body "$r" | grep -o '"node_status" *: *"running"' | wc -l | tr -d ' '
}

wait_cluster_formed() {
  local i=$1 t n=0 expect
  expect=$(count_role emqx)
  for ((t = 0; t < 40; t++)); do
    n=$(running_count "$i")
    [ "$n" = "$expect" ] && { ok "集群就绪：${N_IP[$i]} 看到 $n/$expect 个节点 running"; return 0; }
    sleep 3
  done
  rsh "$i" "docker exec emqx emqx ctl cluster status" || true
  die "${N_IP[$i]} 120 秒内只看到 $n/$expect 个节点，检查节点间 $DIST_PORT/$RPC_PORT 端口与 ERLANG_COOKIE"
}

# 滚动顺序：replicant → 其余 core → 第一个 core（种子节点最后重启）
rolling_order() {
  local first out
  first=$(first_core)
  out="$(idx_with_type replicant)"
  for i in $(idx_with_type core); do [ "$i" != "$first" ] && out="$out $i"; done
  echo "$out $first"
}

# 入口地址：VIP > 第一台 lb > 第一个 emqx 直连
entry_host() {
  if [ -n "$VIP" ]; then echo "$VIP"
  elif [ "$(count_role lb)" -gt 0 ]; then echo "${N_IP[$(first_lb)]}"
  else echo "${N_IP[$(first_core)]}"
  fi
}

# 测试/压测发起节点：第一台 lb，没有则第一个 emqx
tester_idx() { if [ "$(count_role lb)" -gt 0 ]; then first_lb; else first_core; fi; }

json_user() { # <用户名> <密码> <是否超级用户 true|false>
  printf '{"user_id":"%s","password":"%s","is_superuser":%s}' "$1" "$2" "$3"
}

AUTHN_PATH=/authentication/password_based:built_in_database

setup_auth() {
  local i=$1 r code u name pw super
  if is_yes "$ALLOW_ANONYMOUS"; then
    warn "ALLOW_ANONYMOUS=yes：不启用认证，任何客户端都能连接（仅限测试环境）"
    [ -z "$MQTT_USERS" ] || warn "匿名模式下 MQTT_USERS 不生效"
    return 0
  fi
  r=$(emqx_api "$i" GET /authentication)
  if api_body "$r" | grep -q '"password_based:built_in_database"'; then
    log "内置数据库认证已存在"
  else
    r=$(emqx_api "$i" POST /authentication \
      '{"mechanism":"password_based","backend":"built_in_database","user_id_type":"username","password_hash_algorithm":{"name":"sha256","salt_position":"suffix"}}')
    code=$(api_code "$r")
    [ "$code" = 200 ] || [ "$code" = 201 ] || die "创建认证器失败（HTTP ${code}）：$(api_body "$r")"
    ok "已启用内置数据库密码认证（sha256 加盐），未知账号与匿名连接将被拒绝"
  fi
  for u in $MQTT_USERS; do
    name=${u%%:*}; pw=${u#*:}; super=false
    case $pw in *:super) pw=${pw%:super}; super=true ;; esac
    r=$(emqx_api "$i" POST "$AUTHN_PATH/users" "$(json_user "$name" "$pw" "$super")")
    code=$(api_code "$r")
    if [ "$code" = 409 ]; then
      r=$(emqx_api "$i" PUT "$AUTHN_PATH/users/$name" "{\"password\":\"$pw\",\"is_superuser\":$super}")
      code=$(api_code "$r")
    fi
    case $code in 200|201) ok "MQTT 账号 $name 已就绪$([ "$super" = true ] && echo "（超级用户，不受 ACL 限制）")" ;; *) die "创建 MQTT 账号 $name 失败（HTTP ${code}）：$(api_body "$r")" ;; esac
  done
}

# HAProxy 后端状态：每个后端 UP/总数、当前连接数
lb_backend_summary() {
  local i=$1
  rsh "$i" "curl -s -m 5 -K - 'http://127.0.0.1:$LB_STATS_PORT/stats;csv'" <<<"user = \"admin:$HAPROXY_STATS_PASSWORD\"" | awk -F, '
    /^#/ { next }
    $2 == "FRONTEND" { fe[$1] = $5; next }
    $2 == "BACKEND" { be[$1] = $5; next }
    $1 != "" { total[$1]++; if ($18 ~ /^UP/) up[$1]++ }
    END {
      for (b in total) printf "  %-14s 后端 UP %d/%d  当前连接 %s\n", b, up[b], total[b], be[b]
    }' | sort
}

lb_down_servers() {
  local i=$1
  rsh "$i" "curl -s -m 5 -K - 'http://127.0.0.1:$LB_STATS_PORT/stats;csv'" <<<"user = \"admin:$HAPROXY_STATS_PASSWORD\"" \
    | awk -F, '!/^#/ && $2 != "FRONTEND" && $2 != "BACKEND" && $1 != "" && $18 !~ /^UP/ {n++} END {print n+0}'
}

# 防火墙端口
emqx_public_ports() {
  local p="" proto
  if is_yes "$DIRECT_LISTENER"; then for proto in $(protocols); do p="$p $(public_port "$proto")"; done; fi
  [ "$(count_role lb)" -eq 0 ] && p="$p $DASHBOARD_PORT"
  echo "$p"
}
lb_public_ports() {
  local p="" proto
  for proto in $(protocols); do p="$p $(public_port "$proto")"; done
  echo "$p $DASHBOARD_PORT $LB_STATS_PORT"
}
host_public_ports() {
  local i=$1 p=""
  has_role "$i" emqx && p="$p $(emqx_public_ports)"
  has_role "$i" lb && p="$p $(lb_public_ports)"
  echo "$p" | tr " " "\n" | awk NF | sort -nu | tr '\n' ' '
}
peer_ports() { echo "$DIST_PORT $RPC_PORT $DASHBOARD_PORT $UPSTREAM_PORT_BASE-$((UPSTREAM_PORT_BASE + 399))"; }
reserved_ports() { echo "$(port_list | tr ' ' ','),$UPSTREAM_PORT_BASE-$((UPSTREAM_PORT_BASE + 399))"; }
# check 时需要空闲的端口
host_listen_ports() {
  local i=$1 p=""
  has_role "$i" emqx && p="$p $(emqx_public_ports) $DASHBOARD_PORT $DIST_PORT $RPC_PORT"
  has_role "$i" lb && p="$p $(lb_public_ports)"
  echo "$p" | tr " " "\n" | awk NF | sort -nu | tr '\n' ' '
}

print_topology() {
  local i line
  echo "集群 ${CLUSTER_NAME}（${EMQX_IMAGE}）："
  line=""; for i in $(idx_with_type core); do line="$line ${N_IP[$i]}"; done
  echo "  core     :$line"
  line=""; for i in $(idx_with_type replicant); do line="$line ${N_IP[$i]}"; done
  [ -n "$line" ] && echo "  replicant:$line"
  line=""; for i in $(idx_with_role lb); do line="$line ${N_IP[$i]}"; done
  echo "  lb       :${line:- 无}${VIP:+  VIP=$VIP}"
  return 0
}

# ---------- VIP（keepalived） ----------
# 判断和操作都在节点侧的 remote/vip.sh 里：一台机器的 keepalived 只能归一套集群，不是自己的不碰。
# vip_node <下标>：这台机器要不要配 VIP（配置里启用了 VIP，且它是 lb）
vip_node() { [ -n "$VIP" ] && has_role "$1" lb; }
# vip_check_node <下标>：这台机器能不能配本集群的 VIP（归属、网卡）。不能时打印原因并返回非 0，不做任何改动
vip_check_node() {
  local i=$1
  rscript "$i" "$ROOT/remote/vip.sh" check --owner "$(keepalived_owner)" --vip "$VIP" --iface "$VIP_IFACE" 2>&1 \
    | sed "s/^/  [${N_IP[$i]}] /"
}
# vip_ctl <下标> <restart|reload|stop|release>：本机的 keepalived 配置不是本集群的就不动它（restart / reload 报错，stop 跳过）；
# release 用在配置里已经去掉 VIP 的时候：keepalived 还挂在本集群名下就停掉并让出这台机器
vip_ctl() { rscript "$1" "$ROOT/remote/vip.sh" "$2" --owner "$(keepalived_owner)" --vip "$VIP"; }

# ---------- 命令 ----------
cmd_check() {
  validate_inventory
  ok "节点清单校验通过"
  print_topology
  local i info now skew fail=0 ips
  ips=$(all_ips)
  for ((i = 0; i < NODE_COUNT; i++)); do
    local h=${N_IP[$i]} ports
    ports=$(host_listen_ports "$i")
    if ! info=$(rsh "$i" "
      . /etc/os-release; echo \"os=\$PRETTY_NAME\"
      echo kernel=\$(uname -r)
      echo cpu=\$(nproc)
      echo mem_mb=\$(awk '/MemTotal/{print int(\$2/1024)}' /proc/meminfo)
      echo time=\$(date +%s)
      d=$DATA_DIR; while [ ! -d \$d ]; do d=\$(dirname \$d); done
      echo disk_free_gb=\$(df -Pk \$d | awk 'NR==2{print int(\$4/1024/1024)}')
      echo docker=\$(docker --version 2>/dev/null | awk '{print \$3}' | tr -d ,)
      ip -o -4 addr show | grep -q ' $h/' && echo has_ip=1
      used=''; for p in $ports; do ss -ltnH 2>/dev/null | awk '{print \$4}' | grep -qE \":\$p\$\" && used=\"\$used \$p\"; done
      echo ports_used=\$used
      echo ours=\$(docker ps -q --filter name='^emqx' 2>/dev/null | wc -l)
      unreach=''; for peer in $ips; do [ \$peer = $h ] && continue
        timeout 2 bash -c \"exec 3<>/dev/tcp/\$peer/22\" 2>/dev/null || ping -c1 -W1 \$peer >/dev/null 2>&1 || unreach=\"\$unreach \$peer\"; done
      echo unreach=\$unreach
    " 2>&1); then
      warn "$h SSH 连接失败：$info"; fail=1; continue
    fi
    now=$(date +%s)
    local os kernel cpu mem t disk docker used ours hasip unreach
    os=$(echo "$info" | sed -n 's/^os=//p'); kernel=$(echo "$info" | sed -n 's/^kernel=//p')
    cpu=$(echo "$info" | sed -n 's/^cpu=//p'); mem=$(echo "$info" | sed -n 's/^mem_mb=//p')
    t=$(echo "$info" | sed -n 's/^time=//p'); disk=$(echo "$info" | sed -n 's/^disk_free_gb=//p')
    docker=$(echo "$info" | sed -n 's/^docker=//p'); used=$(echo "$info" | sed -n 's/^ports_used=//p')
    ours=$(echo "$info" | sed -n 's/^ours=//p'); hasip=$(echo "$info" | sed -n 's/^has_ip=//p')
    unreach=$(echo "$info" | sed -n 's/^unreach=//p')
    skew=$((now - t)); skew=${skew#-}
    ok "$h  [$os / $kernel] ${cpu}核 $((mem / 1024))GB 磁盘可用${disk}GB docker=${docker:-未安装} 角色=${N_ROLES[$i]}"
    [ "$hasip" = 1 ] || { warn "$h 本机网卡上没有这个 IP（清单第 1 列必须是节点自己的内网 IP，SSH 走公网请写在第 2 列）"; fail=1; }
    # 这台机器能不能配 VIP：keepalived 有没有被别的集群占用、VIP_IFACE 指定的网卡在不在（原因由节点给出）
    if vip_node "$i"; then vip_check_node "$i" || fail=1; fi
    [ "$skew" -le 2 ] || warn "$h 与控制机时钟相差 ${skew}s，请配置时间同步"
    if [ -n "${used// /}" ] && [ "${ours:-0}" -eq 0 ]; then warn "$h 端口已被占用：$used"; fail=1; fi
    [ -z "${unreach// /}" ] || warn "$h 访问不到节点：${unreach}（检查安全组/防火墙，集群需要互通 $DIST_PORT $RPC_PORT 等端口）"
    if has_role "$i" emqx && [ "$mem" -lt 3800 ]; then warn "$h 内存不足 4GB，生产环境建议 ≥8GB"; fi
    if has_role "$i" emqx && [ "${disk:-0}" -lt 20 ]; then warn "$h 数据盘可用空间不足 20GB"; fi
  done
  [ $fail -eq 0 ] || die "检查未通过，请处理上面的问题"
  ok "所有节点检查通过"
}

prepare_one() {
  local i=$1 ka=0
  has_role "$i" lb && [ -n "$VIP" ] && ka=1
  rscript "$i" "$ROOT/remote/node-prepare.sh" \
    --roles "${N_ROLES[$i]}" --data-dir "$DATA_DIR" --emqx-uid "$EMQX_UID" \
    --docker-repo "$DOCKER_REPO" --registry-mirror "$REGISTRY_MIRROR" \
    --public-ports "$(host_public_ports "$i")" --peer-ports "$(peer_ports)" --peers "$(all_ips)" \
    --reserved-ports "$(reserved_ports)" --keepalived "$ka"
}

cmd_prepare() {
  validate_inventory
  local all="" i
  for ((i = 0; i < NODE_COUNT; i++)); do all="$all $i"; done
  log "并发准备 $NODE_COUNT 个节点"
  # shellcheck disable=SC2086
  for_each_node prepare_one $all || die "部分节点准备失败"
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
  ensure_credentials
  local i hw colocated
  for ((i = 0; i < NODE_COUNT; i++)); do
    if [ -n "$ASSUME_CPU" ] && [ -n "$ASSUME_MEM_GB" ]; then
      HW_C[i]=$ASSUME_CPU; HW_M[i]=$((ASSUME_MEM_GB * 1024))
    else
      hw=$(rsh "$i" "nproc; awk '/MemTotal/{print int(\$2/1024)}' /proc/meminfo") \
        || die "${N_IP[$i]} 无法探测硬件（可用 --assume-cpu/--assume-mem-gb 离线生成）"
      # shellcheck disable=SC2086
      set -- $hw; HW_C[i]=$1; HW_M[i]=$2
    fi
  done
  # 先算各 emqx 节点的连接上限，再定端口池大小和 HAProxy 参数
  local caps="" sum=0 maxcap=0
  for i in $(idx_with_role emqx); do
    colocated=0; has_role "$i" lb && colocated=1
    tune_emqx "${HW_C[$i]}" "${HW_M[$i]}" "$colocated"
    CAP[i]=$T_MAX_CONN; caps="$caps $T_MAX_CONN"
    sum=$((sum + T_MAX_CONN)); [ "$T_MAX_CONN" -gt "$maxcap" ] && maxcap=$T_MAX_CONN
  done
  # shellcheck disable=SC2086
  POOL=$(upstream_pool_size $caps)

  mkdir -p "$BUILD"
  local lbmax="" m
  for ((i = 0; i < NODE_COUNT; i++)); do
    render_node "$i" "$BUILD" "${HW_C[$i]}" "${HW_M[$i]}"
    local note=""
    has_role "$i" emqx && note="$note emqx 连接上限 ${CAP[$i]}"
    if has_role "$i" lb; then
      m=$(grep -m1 '^    maxconn' "$BUILD/${N_IP[$i]}/haproxy/haproxy.cfg" | awk '{print $2}')
      note="$note HAProxy maxconn $m"
      if [ -z "$lbmax" ] || [ "$m" -lt "$lbmax" ]; then lbmax=$m; fi
    fi
    ok "已生成 build/${N_IP[$i]}/（${HW_C[$i]}核 $((HW_M[i] / 1024))GB）$note"
  done
  # 推荐在线：任意一台 emqx 宕机后剩余节点留 20% 余量；有 lb 时还受单台 HAProxy 上限约束（主备同一时刻只有一台工作）
  local rec=$(((sum - maxcap) * 8 / 10)) why="任意一台 emqx 宕机后，剩余节点仍有 20% 余量"
  if [ "$(count_role emqx)" -eq 1 ]; then rec=$((sum * 8 / 10)); why="单节点，无冗余"; fi
  if [ -n "$lbmax" ] && [ $((lbmax * 9 / 10)) -lt "$rec" ]; then
    rec=$((lbmax * 9 / 10)); why="受单台 HAProxy 上限 $lbmax 约束；加大 lb 内存或独立部署 lb 可提高"
  fi
  {
    print_topology
    echo "容量估算（按硬件推算，以 bench 实测为准）："
    echo "  集群连接上限合计 : $sum"
    echo "  推荐在线连接     : ${rec}（${why}）"
    if [ "$(count_role lb)" -gt 0 ]; then
      echo "  HAProxy 端口池   : 每个 emqx 节点每种协议 $POOL 个内部端口（起始 ${UPSTREAM_PORT_BASE}）"
    fi
  } | tee "$BUILD/TOPOLOGY.txt"
  chmod -R go-rwx "$BUILD"
}

# 每一步都要显式 || return 1：本函数经 `for_each_node push_one ... || die` 调用，
# bash 对写在 || 左边的整条调用链都会忽略 set -e，否则“传文件失败但拉镜像成功”会被报成完成。
push_one() {
  local i=$1 h=${N_IP[$1]} f
  rsh "$i" "mkdir -p $BASE_DIR && chmod 700 $BASE_DIR" || return 1
  rpush_dir "$i" "$BUILD/$h" "$BASE_DIR" || return 1
  rsh "$i" "
    set -e
    chmod 600 $BASE_DIR/.env
    if [ -d $BASE_DIR/emqx ]; then chown -R $EMQX_UID:$EMQX_UID $BASE_DIR/emqx; chmod -R u=rwX,go= $BASE_DIR/emqx; fi
    if [ -d $BASE_DIR/haproxy ]; then chmod -R u=rwX,go= $BASE_DIR/haproxy; fi" || return 1
  # 安装前节点还会再检查一遍归属和网卡；没有归属标记的旧文件先备份再换
  if vip_node "$i"; then
    rscript "$i" "$ROOT/remote/vip.sh" install --owner "$(keepalived_owner)" --vip "$VIP" --iface "$VIP_IFACE" \
      --src "$BASE_DIR/keepalived" || return 1
  fi
  if [ -n "$OFFLINE_IMAGES_DIR" ]; then
    for f in "$OFFLINE_IMAGES_DIR"/*.tar; do
      [ -f "$f" ] || { echo "OFFLINE_IMAGES_DIR 中没有 *.tar"; return 1; }
      echo "加载离线镜像 $(basename "$f")"
      rstream "$i" "$f" "docker load" >/dev/null || return 1
    done
  else
    echo "拉取镜像"
    compose "$i" "pull -q" || return 1
  fi
}

cmd_push() {
  validate_inventory
  local all="" i bad="" want have
  for ((i = 0; i < NODE_COUNT; i++)); do
    [ -d "$BUILD/${N_IP[$i]}" ] || die "缺少 build/${N_IP[$i]}，请先执行 render"
    # build/ 必须是按当前配置渲染的：配置里有没有 VIP，要和渲染结果里有没有 keepalived 对得上
    want=0; have=0
    if vip_node "$i"; then want=1; fi
    if [ -d "$BUILD/${N_IP[$i]}/keepalived" ]; then have=1; fi
    [ "$want" = "$have" ] || die "build/${N_IP[$i]} 与当前配置里的 VIP 设置对不上（改了配置还没有重新 render？），请先执行 render"
    all="$all $i"
  done
  # 要配 VIP 的机器先全部看一遍（keepalived 归属、网卡），有一台不满足就整体停下、一个文件都不分发。
  # 不然被拒绝时各节点已经换成带 VIP 的新配置（HAProxy 下次重启就只监听 VIP），而 VIP 其实没配上。
  for ((i = 0; i < NODE_COUNT; i++)); do
    vip_node "$i" || continue
    vip_check_node "$i" || bad="$bad ${N_IP[$i]}"
  done
  [ -z "$bad" ] || die "以下机器不能配置 VIP（原因见上），没有分发任何文件：$bad"
  log "并发分发配置与镜像到 $BASE_DIR"
  # shellcheck disable=SC2086
  for_each_node push_one $all || die "部分节点分发失败"
  ok "分发完成"
}

cmd_up() {
  validate_inventory
  ensure_credentials
  local i first
  first=$(first_core)
  log "启动种子 core 节点 ${N_IP[$first]}"
  compose "$first" "up -d emqx"
  wait_emqx_up "$first"
  for i in $(idx_with_type core) $(idx_with_type replicant); do
    [ "$i" = "$first" ] && continue
    log "启动 ${N_TYPE[$i]} 节点 ${N_IP[$i]}"
    compose "$i" "up -d emqx"
  done
  for i in $(idx_with_role emqx); do wait_emqx_up "$i"; done
  wait_cluster_formed "$first"
  setup_auth "$first"

  if [ "$(count_role lb)" -gt 0 ]; then
    log "启动 HAProxy"
    for i in $(idx_with_role lb); do
      compose "$i" "up -d haproxy"
      if [ -n "$VIP" ]; then vip_ctl "$i" restart; else vip_ctl "$i" release; fi
    done
    sleep 8
    local down
    for i in $(idx_with_role lb); do
      down=$(lb_down_servers "$i" || echo "?")
      [ "$down" = 0 ] && ok "${N_IP[$i]} HAProxy 后端全部 UP" || warn "${N_IP[$i]} HAProxy 有 $down 个后端未 UP（./deploy.sh status 查看）"
    done
  fi
  print_endpoints
}

print_endpoints() {
  local e proto
  e=$(entry_host)
  echo
  echo "================ EMQX 集群已就绪 ================"
  for proto in $(protocols); do
    case $proto in
      tcp) echo "MQTT      : mqtt://$e:$MQTT_PORT" ;;
      ssl) echo "MQTT TLS  : mqtts://$e:$MQTTS_PORT" ;;
      ws)  echo "WebSocket : ws://$e:$WS_PORT/mqtt" ;;
      wss) echo "WS TLS    : wss://$e:$WSS_PORT/mqtt" ;;
    esac
  done
  echo "Dashboard : http://$e:$DASHBOARD_PORT  （admin / 见 $OUTPUT_DIR/credentials 的 DASHBOARD_PASSWORD，首次登录后请修改）"
  [ "$(count_role lb)" -gt 0 ] && echo "HAProxy   : http://<lb>:$LB_STATS_PORT/stats  （admin / HAPROXY_STATS_PASSWORD），指标 /metrics"
  echo "监控      : 各节点 http://<ip>:$DASHBOARD_PORT/api/v5/prometheus/stats"
  echo "设备账号  : Dashboard → 访问控制 → 客户端认证 → 内置数据库 → 用户管理（支持 CSV/JSON 批量导入）"
  echo "================================================="
}

cmd_down() {
  validate_inventory
  if [ $YES -ne 1 ]; then
    printf '将停止整个 EMQX 集群（数据保留，所有客户端会断开），确认？[y/N] '; read -r a; [ "$a" = y ] || exit 0
  fi
  local i
  for i in $(idx_with_role lb); do
    if [ -n "$VIP" ]; then vip_ctl "$i" stop || true; fi
    compose "$i" "stop haproxy"
  done
  for i in $(rolling_order); do compose "$i" "stop emqx"; done
  for ((i = 0; i < NODE_COUNT; i++)); do compose "$i" "down"; done
  ok "集群已停止"
}

# 滚动重建 emqx 容器；可选先替换镜像
rolling_emqx() {
  local image=${1:-} i first n=0 total
  first=$(first_core)
  total=$(count_role emqx)
  for i in $(rolling_order); do
    n=$((n + 1))
    log "[$n/$total] 重启 ${N_TYPE[$i]} ${N_IP[$i]}"
    if [ -n "$image" ]; then
      rsh "$i" "sed -i 's#^EMQX_IMAGE=.*#EMQX_IMAGE=$image#' $BASE_DIR/.env && (docker image inspect $image >/dev/null 2>&1 || docker pull -q $image)"
    fi
    compose "$i" "up -d --force-recreate emqx"
    wait_emqx_up "$i"
    wait_cluster_formed "$i"
    # 给断开的客户端留出重连到其他节点的时间，避免下一台重启时叠加重连风暴
    if [ "$n" -lt "$total" ]; then sleep 15; fi
  done
}

reload_lbs() {
  local i
  for i in $(idx_with_role lb); do
    log "HAProxy ${N_IP[$i]}：应用配置（平滑 reload，已有连接不断开）"
    compose "$i" "up -d haproxy"
    rsh "$i" "docker kill -s HUP emqx-haproxy >/dev/null"
    if [ -n "$VIP" ]; then vip_ctl "$i" reload; else vip_ctl "$i" release; fi
    sleep 3
  done
}

cmd_restart() {
  validate_inventory
  ensure_credentials
  rolling_emqx
  reload_lbs
  ok "滚动重启完成"
}

cmd_upgrade() {
  validate_inventory
  ensure_credentials
  local image=${1:-}
  [ -n "$image" ] || die "用法：upgrade <镜像>，如 upgrade emqx/emqx:5.8.9"
  check_image "$image"
  case "${EMQX_IMAGE##*:}" in 5.8.*) case "${image##*:}" in 5.8.*) ;; *)
    warn "跨小版本升级（${EMQX_IMAGE##*:} → ${image##*:}）请先阅读官方升级说明，确认支持滚动升级" ;; esac ;; esac
  if [ $YES -ne 1 ]; then
    printf '将把 EMQX 滚动升级到 %s，确认？[y/N] ' "$image"; read -r a; [ "$a" = y ] || exit 0
  fi
  rolling_emqx "$image"
  ok "滚动升级完成"
  warn "请把 cluster.conf 中 EMQX_IMAGE 改为 ${image}，否则下次 render/push 会回退版本"
}

node_field() { # <JSON> <字段>
  printf '%s' "$1" | sed -n "s/.*\"$2\" *: *\"\{0,1\}\([^,\"}]*\).*/\1/p" | head -n 1
}

cmd_status() {
  validate_inventory
  ensure_credentials
  local i st r b
  echo "== 容器 =="
  for ((i = 0; i < NODE_COUNT; i++)); do
    st=$(rsh "$i" "docker ps -a --filter name='^emqx' --format '{{.Names}}={{.Status}}' | tr '\n' ' '" 2>&1 || echo "SSH 失败")
    printf '  %-16s %s\n' "${N_IP[$i]}" "$st"
  done
  echo "== 集群（从 ${N_IP[$(first_core)]} 查看） =="
  rsh "$(first_core)" "docker exec emqx emqx ctl cluster status" 2>&1 | sed 's/^/  /' || true
  echo "== 节点 =="
  printf '  %-16s %-9s %-10s %-12s %-12s %s\n' 节点 角色 状态 连接数 在线连接 版本
  for i in $(idx_with_role emqx); do
    r=$(emqx_api "$i" GET "/nodes/emqx@${N_IP[$i]}" 2>/dev/null || true)
    b=$(api_body "$r")
    printf '  %-16s %-9s %-10s %-12s %-12s %s\n' "${N_IP[$i]}" "${N_TYPE[$i]}" \
      "$(node_field "$b" node_status)" "$(node_field "$b" connections)" \
      "$(node_field "$b" live_connections)" "$(node_field "$b" version)"
  done
  if [ "$(count_role lb)" -gt 0 ]; then
    for i in $(idx_with_role lb); do
      local vip=""
      [ -n "$VIP" ] && rsh "$i" "ip -o -4 addr show | grep -q ' $VIP/'" 2>/dev/null && vip="  ← 持有 VIP $VIP"
      echo "== HAProxy ${N_IP[$i]}$vip =="
      lb_backend_summary "$i" || warn "读取 HAProxy 状态失败"
    done
  fi
}

urlenc() { printf '%s' "$1" | sed 's#/#%2F#g'; }

cmd_smoke() {
  validate_inventory
  ensure_credentials
  local first i r code t topic payload b64 tester entry got
  first=$(first_core)
  [ "$(running_count "$first")" = "$(count_role emqx)" ] || die "集群节点不齐，先执行 ./deploy.sh status 排查"
  ok "集群 $(count_role emqx) 个节点均为 running"

  # 1. 跨节点数据同步：在种子节点发布保留消息，到其余每个节点读取
  topic="emqxcluster/smoke/$(date +%s)$RANDOM"; payload="smoke-$RANDOM$RANDOM"
  b64=$(printf '%s' "$payload" | base64)
  r=$(emqx_api "$first" POST /publish "{\"topic\":\"$topic\",\"payload\":\"$payload\",\"qos\":1,\"retain\":true}")
  code=$(api_code "$r")
  case $code in 200|202) ;; *) die "发布测试消息失败（HTTP ${code}）：$(api_body "$r")" ;; esac
  for i in $(idx_with_role emqx); do
    got=""
    for ((t = 0; t < 10; t++)); do
      r=$(emqx_api "$i" GET "/mqtt/retainer/message/$(urlenc "$topic")")
      if [ "$(api_code "$r")" = 200 ] && api_body "$r" | grep -q "\"$b64\""; then got=1; break; fi
      sleep 1
    done
    [ -n "$got" ] || die "${N_IP[$i]} 读不到 ${N_IP[$first]} 发布的保留消息，集群数据同步异常"
    ok "${N_IP[$i]} 读到跨节点保留消息"
  done
  emqx_api "$first" DELETE "/mqtt/retainer/message/$(urlenc "$topic")" >/dev/null || true

  # 2. MQTT 接入与认证：经入口（VIP/HAProxy）以及各节点直连
  tester=$(tester_idx); entry=$(entry_host)
  local targets="$entry:$MQTT_PORT"
  if is_yes "$DIRECT_LISTENER"; then for i in $(idx_with_role emqx); do targets="$targets ${N_IP[$i]}:$MQTT_PORT"; done; fi
  local tu="smoke_$RANDOM" tp="Smoke_$(gen_secret 16)" tgt h p rc
  if ! is_yes "$ALLOW_ANONYMOUS"; then
    r=$(emqx_api "$first" POST "$AUTHN_PATH/users" "$(json_user "$tu" "$tp" false)")
    case $(api_code "$r") in 200|201) ;; *) die "创建测试账号失败：$(api_body "$r")" ;; esac
  fi
  for tgt in $targets; do
    h=${tgt%:*}; p=${tgt#*:}
    if is_yes "$ALLOW_ANONYMOUS"; then
      rc=$(rscript "$tester" "$ROOT/remote/mqtt-connect.sh" "$h" "$p" "smoke-anon-$RANDOM")
      [ "$rc" = 0 ] || die "从 ${N_IP[$tester]} 连接 $tgt 失败：$rc"
      ok "$tgt 匿名连接成功（ALLOW_ANONYMOUS=yes）"
      continue
    fi
    rc=$(rscript "$tester" "$ROOT/remote/mqtt-connect.sh" "$h" "$p" "smoke-$RANDOM" "$tu" "$tp")
    [ "$rc" = 0 ] || die "从 ${N_IP[$tester]} 用测试账号连接 $tgt 失败：$rc"
    rc=$(rscript "$tester" "$ROOT/remote/mqtt-connect.sh" "$h" "$p" "smoke-$RANDOM" "$tu" "wrong_password")
    [ "$rc" != 0 ] || die "$tgt 错误密码竟然连接成功，认证未生效"
    rc=$(rscript "$tester" "$ROOT/remote/mqtt-connect.sh" "$h" "$p" "smoke-anon-$RANDOM")
    [ "$rc" != 0 ] || die "$tgt 匿名连接竟然成功，认证未生效"
    ok "$tgt 账号连接成功，错误密码与匿名连接被拒绝"
  done
  is_yes "$ALLOW_ANONYMOUS" || emqx_api "$first" DELETE "$AUTHN_PATH/users/$tu" >/dev/null || true

  # 3. HAProxy 后端
  for i in $(idx_with_role lb); do
    [ "$(lb_down_servers "$i")" = 0 ] || die "${N_IP[$i]} HAProxy 有后端未 UP"
    ok "${N_IP[$i]} HAProxy 后端全部 UP"
  done
  ok "冒烟测试通过：集群同步、认证、负载均衡均正常"
}

cmd_bench() {
  validate_inventory
  [ $# -ge 1 ] || die "用法：bench <conn|pub|sub> [emqtt-bench 参数]，例：bench conn -c 50000 -i 5"
  local sub=$1; shift
  case $sub in conn|pub|sub) ;; *) die "bench 子命令只能是 conn / pub / sub" ;; esac
  local tester u pw creds="" a
  tester=$(tester_idx)
  u=$(first_of $MQTT_USERS)
  if [ -n "$u" ]; then pw=${u#*:}; pw=${pw%:super}; creds="-u ${u%%:*} -P $pw"; fi
  case " $* " in
    *" -u "*) creds="" ;;
    *) [ -n "$creds" ] || is_yes "$ALLOW_ANONYMOUS" || die "请在 MQTT_USERS 配置账号，或通过 -u/-P 指定" ;;
  esac
  local args=""
  for a in "$@"; do args="$args $(printf '%q' "$a")"; done
  warn "压测会对生产入口 $(entry_host):$MQTT_PORT 施加真实负载；单台发起机到同一地址最多约 6 万连接，更多连接需多台发起机或 --ifaddr 多 IP"
  log "在 ${N_IP[$tester]} 上运行 emqtt-bench ${sub}（Ctrl-C 结束）"
  trap 'rsh "$tester" "docker rm -f emqx-bench >/dev/null 2>&1" || true' EXIT INT TERM
  rsh "$tester" "docker run --rm --name emqx-bench --network host --ulimit nofile=1048576:1048576 \
    $BENCH_IMAGE $sub -h $(entry_host) -p $MQTT_PORT $creds $args"
}

# ---------- 入口 ----------
while [ $# -gt 0 ]; do
  case $1 in
    -c) CONF=$2; shift 2 ;;
    -y) YES=1; shift ;;
    -h|--help|help) usage; exit 0 ;;
    *) break ;;
  esac
done
[ $# -ge 1 ] || { usage; exit 1; }
CMD=$1; shift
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
  smoke) cmd_smoke ;;
  bench) cmd_bench "$@" ;;
  upgrade) cmd_upgrade "$@" ;;
  all) cmd_check; cmd_prepare; cmd_render; cmd_push; cmd_up; cmd_smoke ;;
  *) usage; exit 1 ;;
esac
