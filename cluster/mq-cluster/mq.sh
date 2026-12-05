#!/usr/bin/env bash
# 消息队列高可用集群部署工具：Kafka(KRaft) / RocketMQ(Controller 自动主从切换) / RabbitMQ(仲裁队列 + HAProxy/VIP)
# 控制机通过 SSH 下发 Docker Compose 部署，节点可同机也可分布在不同主机。用法见 ./mq.sh help
set -euo pipefail

ROOT=$(cd "$(dirname "$0")" && pwd)
. "$ROOT/lib/common.sh"
. "$ROOT/lib/tls.sh"
. "$ROOT/lib/proxy.sh"

YES=0 ASSUME_CPU="" ASSUME_MEM_GB=""

usage() {
  cat <<'EOF'
用法：./mq.sh <kafka|rocketmq|rabbitmq> [-c 配置文件] [-y] <命令> [参数]
      默认配置文件 conf/<产品>.conf（从 conf/<产品>.conf.example 复制修改）

命令：
  check                       校验清单，检查 SSH、系统、端口、磁盘、内存、时钟
  prepare                     节点初始化：安装 Docker、内核调优、时间同步、目录、防火墙、keepalived
  render [--assume-cpu N --assume-mem-gb N]
                              生成各节点部署文件到 build/<产品>-<集群名>/<host>/
                              （默认 SSH 探测各节点硬件计算调优参数；指定 --assume-* 则不连节点，便于离线审阅）
  push                        分发配置、证书与镜像到各节点
  up                          按依赖顺序启动并等待就绪，初始化账号与权限
  down                        按反向顺序停止（数据保留）
  restart                     滚动重启（逐台，等待集群恢复后再下一台），用于配置变更生效
  status                      集群健康状态
  smoke [--keep]              冒烟测试：建 topic/队列，写入并读回校验
  rolling-upgrade <镜像>      滚动升级主镜像（kafka / rocketmq / rabbitmq）
  all                         check → prepare → render → push → up → smoke

修改配置的标准流程：编辑 conf → render → push → restart
EOF
}

# ---------- 通用命令 ----------
validate() {
  [ "${VALIDATED:-0}" = 1 ] && return 0
  validate_common
  p_validate
  VALIDATED=1
}

print_topology() {
  local i
  echo "$P_NAME 集群 ${CLUSTER_NAME}："
  for ((i = 0; i < NODE_COUNT; i++)); do
    printf '  %-16s %-34s %s\n' "${N_HOST[$i]}" "${N_ROLES[$i]}" "$(p_node_desc "$i")"
  done
  [ -n "$VIP" ] && echo "  VIP: $VIP"
  return 0
}

cmd_check() {
  validate
  ok "节点清单校验通过"
  print_topology
  local i info now skew fail=0
  for ((i = 0; i < NODE_COUNT; i++)); do
    local h=${N_HOST[$i]} ports dirs
    ports=$(p_ports "$i"); dirs=$(p_dirs "$i")
    if ! info=$(rsh "$i" "
      . /etc/os-release; echo \"os=\$PRETTY_NAME\"
      echo cpu=\$(nproc)
      echo mem_mb=\$(awk '/MemTotal/{print int(\$2/1024)}' /proc/meminfo)
      echo time=\$(date +%s)
      min=''
      for e in $dirs; do d=\${e%:*}; while [ ! -d \$d ]; do d=\$(dirname \$d); done
        g=\$(df -Pk \$d | awk 'NR==2{print int(\$4/1024/1024)}'); [ -z \"\$min\" ] || [ \$g -lt \$min ] && min=\$g; done
      echo disk_free_gb=\${min:-0}
      echo docker=\$(docker --version 2>/dev/null | awk '{print \$3}' | tr -d ,)
      used=''; for p in $ports; do ss -ltn 2>/dev/null | awk 'NR>1{print \$4}' | grep -qE \":\$p\$\" && used=\"\$used \$p\"; done
      echo ports_used=\$used
      echo ours=\$(docker ps -q --filter name='^$P_PREFIX' 2>/dev/null | wc -l)
      echo local_ip=\$(ip -o addr show 2>/dev/null | grep -qw '$h' && echo yes || echo no)
    " 2>&1); then
      warn "$h SSH 连接失败：$info"; fail=1; continue
    fi
    now=$(date +%s)
    local os cpu mem t disk docker used ours lip
    os=$(echo "$info" | sed -n 's/^os=//p'); cpu=$(echo "$info" | sed -n 's/^cpu=//p')
    mem=$(echo "$info" | sed -n 's/^mem_mb=//p'); t=$(echo "$info" | sed -n 's/^time=//p')
    disk=$(echo "$info" | sed -n 's/^disk_free_gb=//p'); docker=$(echo "$info" | sed -n 's/^docker=//p')
    used=$(echo "$info" | sed -n 's/^ports_used=//p'); ours=$(echo "$info" | sed -n 's/^ours=//p')
    lip=$(echo "$info" | sed -n 's/^local_ip=//p')
    skew=$((now - t)); skew=${skew#-}
    ok "$h  [$os] ${cpu}核 $((mem / 1024))GB 数据盘可用${disk}GB docker=${docker:-未安装} 角色=${N_ROLES[$i]}"
    [ "$skew" -le 2 ] || warn "$h 与控制机时钟相差 ${skew}s，请配置时间同步（prepare 会安装 chrony）"
    if [ -n "${used// /}" ] && [ "${ours:-0}" -eq 0 ]; then warn "$h 端口已被其他程序占用：$used"; fail=1; fi
    if is_ipv4 "$h" && [ "$lip" = no ]; then
      warn "$h 不是节点本机网卡地址（NAT/云弹性 IP？）。集群对外通告该地址，keepalived 也依赖它，请改用内网 IP"
    fi
    # 这台机器能不能配 VIP：keepalived 有没有被别的集群占用、VIP_IFACE 指定的网卡在不在（原因由节点给出）
    if vip_node "$i"; then vip_check_node "$i" || fail=1; fi
    [ "$mem" -ge "$P_MIN_MEM_MB" ] || warn "$h 内存 $((mem / 1024))GB，低于建议值 $((P_MIN_MEM_MB / 1024))GB"
    [ "${disk:-0}" -ge 50 ] || warn "$h 数据目录可用空间不足 50GB"
  done
  [ $fail -eq 0 ] || die "检查未通过，请处理上面的问题"
  ok "所有节点检查通过"
}

cmd_prepare() {
  validate
  local i ka
  for ((i = 0; i < NODE_COUNT; i++)); do
    ka=0
    has_role "$i" proxy && [ -n "$VIP" ] && ka=1
    log "准备节点 ${N_HOST[$i]}（${N_ROLES[$i]}）"
    rscript "$i" "$ROOT/remote/node-prepare.sh" \
      --product "$P_NAME" --dirs "$(p_dirs "$i")" --ports "$(p_ports "$i")" \
      --docker-repo "$DOCKER_REPO" --registry-mirror "$REGISTRY_MIRROR" --keepalived "$ka"
  done
  ok "全部节点准备完成"
}

# render_secrets [gen]：render 时允许生成缺失的密码，其他命令只读取（避免与已部署的密码不一致）
render_secrets() {
  local v gen=${1:-}
  for v in $P_SECRETS; do ensure_secret "$v" "$gen"; done
  [ "$(count_role proxy)" -gt 0 ] && ensure_secret STATS_PASSWORD "$gen"
  return 0
}

cmd_render() {
  validate
  while [ $# -gt 0 ]; do
    case $1 in
      --assume-cpu) ASSUME_CPU=$2; shift 2 ;;
      --assume-mem-gb) ASSUME_MEM_GB=$2; shift 2 ;;
      *) die "render 未知参数 $1" ;;
    esac
  done
  mkdir -p "$BUILD"; chmod 700 "$BUILD"
  render_secrets gen
  tls_init
  p_render_prepare
  local i cores mem hw out
  for ((i = 0; i < NODE_COUNT; i++)); do
    if [ -n "$ASSUME_CPU" ] && [ -n "$ASSUME_MEM_GB" ]; then
      cores=$ASSUME_CPU mem=$((ASSUME_MEM_GB * 1024))
    else
      hw=$(rsh "$i" "nproc; awk '/MemTotal/{print int(\$2/1024)}' /proc/meminfo") \
        || die "${N_HOST[$i]} 无法探测硬件（可用 --assume-cpu/--assume-mem-gb 离线生成）"
      # shellcheck disable=SC2086
      set -- $hw; cores=$1 mem=$2
    fi
    out="$BUILD/${N_HOST[$i]}"
    rm -rf "$out"; mkdir -p "$out"
    # MEM_SHARE：与其他服务混部时，本产品可使用的内存百分比
    p_render "$i" "$out" "$cores" $((mem * MEM_SHARE / 100))
    echo "$cores $mem" >"$out/.hardware"
    ok "已生成 ${out#$ROOT/}/（${cores}核 $((mem / 1024))GB，可用 ${MEM_SHARE}%）"
  done
  print_topology >"$BUILD/TOPOLOGY.txt"
  chmod -R go-rwx "$BUILD"
}

cmd_push() {
  validate
  # 读回 render 时保存的密码 / cookie（只读取，不生成）。单独执行 push 时（改配置后 render → push → restart），
  # 这些值并不在当前进程里；不读回的话，RabbitMQ 的 Erlang cookie 会被写成空文件，节点一重启就起不来
  render_secrets
  local i f h bad="" want have
  for ((i = 0; i < NODE_COUNT; i++)); do
    h=${N_HOST[$i]}
    [ -d "$BUILD/$h" ] || die "缺少 build/.../${h}，请先执行 render"
    # build/ 必须是按当前配置渲染的：配置里有没有 VIP，要和渲染结果里有没有 keepalived 对得上
    want=0; have=0
    if vip_node "$i"; then want=1; fi
    if [ -d "$BUILD/$h/keepalived" ]; then have=1; fi
    [ "$want" = "$have" ] || die "build/.../$h 与当前配置里的 VIP 设置对不上（改了配置还没有重新 render？），请先执行 render"
  done
  # 要配 VIP 的机器先全部看一遍（keepalived 归属、网卡），有一台不满足就整体停下、一个文件都不分发。
  # 不然被拒绝时前面的节点已经换成新配置，后面的还是旧的。
  for ((i = 0; i < NODE_COUNT; i++)); do
    vip_node "$i" || continue
    vip_check_node "$i" || bad="$bad ${N_HOST[$i]}"
  done
  [ -z "$bad" ] || die "以下机器不能配置 VIP（原因见上），没有分发任何文件：$bad"
  for ((i = 0; i < NODE_COUNT; i++)); do
    h=${N_HOST[$i]}
    log "分发配置到 $h:$BASE_DIR"
    rpush_dir "$i" "$BUILD/$h" "$BASE_DIR"
    # 每个子目录的属主 = 挂载它的容器用户（p_dir_owner），其余用户不可读
    local owners="" d
    for d in "$BUILD/$h"/*/; do
      [ -d "$d" ] || continue
      d=$(basename "$d"); owners="$owners $d:$(p_dir_owner "$d")"
    done
    rsh "$i" "
      chmod 700 $BASE_DIR; chmod 600 $BASE_DIR/.env
      for e in $owners; do
        d=$BASE_DIR/\${e%:*}; u=\${e##*:}
        chown -R \$u:\$u \$d; chmod -R u=rwX,go= \$d
      done
      # public/ 只放 CA 证书等公开文件，供任意容器用户读取
      if [ -d $BASE_DIR/public ]; then chmod -R a+rX $BASE_DIR/public; fi"
    # 安装前节点还会再检查一遍归属和网卡；没有归属标记的旧文件先备份再换
    if vip_node "$i"; then
      rscript "$i" "$ROOT/remote/vip.sh" install --owner "$(keepalived_owner)" --vip "$VIP" --iface "$VIP_IFACE" \
        --src "$BASE_DIR/keepalived"
    fi
    p_post_push "$i"
    if [ -n "$OFFLINE_IMAGES_DIR" ]; then
      for f in "$OFFLINE_IMAGES_DIR"/*.tar; do
        [ -f "$f" ] || die "OFFLINE_IMAGES_DIR 中没有 *.tar"
        log "  加载离线镜像 $(basename "$f")"
        rstdin "$i" "docker load" <"$f" >/dev/null
      done
    else
      log "  拉取镜像"
      compose "$i" "pull -q"
    fi
    ok "$h 分发完成"
  done
}

cmd_down() {
  validate
  confirm "将停止整个 $P_NAME 集群 ${CLUSTER_NAME}（数据保留），确认？" || exit 0
  p_down
  local i
  for ((i = 0; i < NODE_COUNT; i++)); do compose "$i" "down" || true; done
  ok "集群已停止"
}

cmd_rolling_upgrade() {
  validate
  local image=${1:-}
  [ -n "$image" ] || die "用法：rolling-upgrade <镜像>，当前 $P_IMAGE_VAR=${!P_IMAGE_VAR}"
  confirm "将逐台把 $P_IMAGE_VAR 升级为 ${image}，确认？" || exit 0
  p_restart "$image"
  ok "滚动升级完成"
  warn "请把配置文件中 $P_IMAGE_VAR 改为 ${image}，否则下次 render/push 会回退版本"
}

# ---------- 入口 ----------
[ $# -ge 1 ] || { usage; exit 1; }
case $1 in -h|--help|help) usage; exit 0 ;; esac
PRODUCT=$1; shift
case $PRODUCT in
  kafka|rocketmq|rabbitmq) ;;
  *) usage; die "未知产品 $PRODUCT" ;;
esac
CONF="$ROOT/conf/$PRODUCT.conf"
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

# shellcheck disable=SC1090
. "$ROOT/products/$PRODUCT.sh"
load_config "$CONF"

case $CMD in
  check) cmd_check ;;
  prepare) cmd_prepare ;;
  render) cmd_render "$@" ;;
  push) cmd_push ;;
  up) validate; render_secrets; p_up ;;
  down) cmd_down ;;
  restart) validate; render_secrets; p_restart ""; ok "滚动重启完成" ;;
  status) validate; render_secrets; p_status ;;
  smoke) validate; render_secrets; p_smoke "$@" ;;
  rolling-upgrade) render_secrets; cmd_rolling_upgrade "$@" ;;
  all)
    YES=1
    cmd_check; cmd_prepare; cmd_render; cmd_push; p_up; p_smoke ;;
  *) usage; exit 1 ;;
esac
