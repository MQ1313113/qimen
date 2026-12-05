# shellcheck shell=bash
# 节点层：系统调优、镜像分发、配置下发、容器生命周期。

_q() { printf '%q' "$1"; }

_install_host() {
  local h=$1 ports p conf mm lim name changed
  ports=$(host_ports "$h")

  # 1) Docker 安装 + 内核调优 + 防火墙
  remote "$h" "export PORTS=$(_q "$ports") INSTALL_DOCKER=$(_q "$INSTALL_DOCKER") DOCKER_REPO=$(_q "$DOCKER_REPO")
export REGISTRY_MIRROR=$(_q "$REGISTRY_MIRROR") OS_TUNE=$(_q "$OS_TUNE") FIREWALL_MANAGE=$(_q "$FIREWALL_MANAGE")
export ALLOW_CIDR=$(_q "$ALLOW_CIDR") CLUSTER_HOSTS=$(_q "${HOSTS[*]}")
export SYSCTL_CONTENT=$(_q "$(grep -v '^#' "$ROOT_DIR/templates/sysctl-redis.conf")")
$(<"$ROOT_DIR/lib/os_tune.sh")" || return 1

  # 2) 镜像：离线包优先，否则在线拉取
  if ! remote "$h" "docker image inspect $(_q "$REDIS_IMAGE") >/dev/null 2>&1"; then
    if [[ -n "$IMAGE_TAR" ]]; then
      echo "分发离线镜像 $IMAGE_TAR ..."
      stream_to "$h" "$IMAGE_TAR" "docker load" || return 1
    else
      echo "拉取镜像 $REDIS_IMAGE ..."
      remote "$h" "docker pull -q $(_q "$REDIS_IMAGE")" || return 1
    fi
  fi

  # 3) 每个实例：渲染配置 → 下发 → 启动容器
  for p in $ports; do
    name=$(cname "$p")
    conf="$OUTPUT_DIR/conf/${h}_${p}.conf"
    render_conf "$h" "$p" "$conf"
    mm=$(sed -n 's/^maxmemory \([0-9]*\)mb$/\1/p' "$conf")
    lim=$(node_mem_limit_mb "$mm")

    changed=$(remote "$h" "f=$(_q "$DATA_DIR/$p/conf/redis.conf"); [ -f \"\$f\" ] && sha256sum \"\$f\" | cut -d' ' -f1 || echo none")
    upload "$h" "$conf" "$DATA_DIR/$p/conf/redis.conf" 600 "$REDIS_UID:$REDIS_UID" || return 1
    if [[ "$changed" == "$(_sha256 "$conf")" ]]; then changed=no; elif [[ "$changed" == none ]]; then changed=new; else changed=yes; fi

    local mem_opts=""
    [[ "$lim" -gt 0 ]] && mem_opts="--memory ${lim}m --memory-swap ${lim}m"

    remote "$h" "
name=$(_q "$name"); d=$(_q "$DATA_DIR/$p")
mkdir -p \"\$d/data\"; chown $REDIS_UID:$REDIS_UID \"\$d/data\" \"\$d/conf\"; chmod 700 \"\$d/data\" \"\$d/conf\"
state=\$(docker inspect -f '{{.State.Running}}' \"\$name\" 2>/dev/null || echo absent)
case \$state in
  true)
    if [ $(_q "$changed") = yes ]; then echo \"$p: 运行中，配置已更新，执行 ./deploy.sh restart 滚动生效\"; else echo \"$p: 运行中\"; fi;;
  false)
    docker start \"\$name\" >/dev/null; echo \"$p: 已启动（已存在的容器）\";;
  absent)
    docker run -d --name \"\$name\" --network host --restart unless-stopped \\
      --ulimit nofile=100000:100000 $mem_opts \\
      --log-opt max-size=100m --log-opt max-file=5 \\
      -e TZ=$(_q "$TZ_NAME") \\
      --label redis-cluster=$(_q "$CLUSTER_NAME") --label redis-port=$p \\
      -v \"\$d/conf:/usr/local/etc/redis:ro\" -v \"\$d/data:/data\" \\
      $(_q "$REDIS_IMAGE") redis-server /usr/local/etc/redis/redis.conf >/dev/null
    echo \"$p: 已创建并启动（maxmemory ${mm}MB，容器内存上限 ${lim}MB）\";;
esac" || return 1
  done

  # 4) 等待实例就绪
  for p in $ports; do
    if ! wait_ping "$h" "$p" 30; then
      echo "$p 未能在 30 秒内就绪，最近日志："
      remote "$h" "docker logs --tail 30 $(_q "$(cname "$p")") 2>&1" || true
      return 1
    fi
  done
  echo "全部实例就绪: $ports"
}

_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

install_all() {
  [[ -z "$IMAGE_TAR" || -f "$IMAGE_TAR" ]] || die "IMAGE_TAR 文件不存在: $IMAGE_TAR"
  info "安装/更新节点 ..."
  for_each_host _install_host "${HOSTS[@]}" || die "部分主机安装失败，修复后可直接重新执行（脚本可重复执行）"
}

# ---------------------------------------------------------------- 生命周期

# 目标解析：空 = 全部；"host" = 该主机全部实例；"host:port" = 单个实例
# 结果放在 SEL_HOST / SEL_PORT 并行数组中
select_nodes() {
  local target=${1:-} i
  SEL_HOST=(); SEL_PORT=()
  for i in "${!T_HOST[@]}"; do
    if [[ -z "$target" || "$target" == "${T_HOST[$i]}" || "$target" == "${T_HOST[$i]}:${T_PORT[$i]}" ]]; then
      SEL_HOST+=("${T_HOST[$i]}"); SEL_PORT+=("${T_PORT[$i]}")
    fi
  done
  [[ ${#SEL_HOST[@]} -gt 0 ]] || die "没有匹配的节点: $target"
}

docker_on_selected() { # docker_on_selected <docker 子命令>
  local action=$1 i
  for i in "${!SEL_HOST[@]}"; do
    if remote "${SEL_HOST[$i]}" "docker $action $(_q "$(cname "${SEL_PORT[$i]}")") >/dev/null"; then
      ok "${SEL_HOST[$i]}:${SEL_PORT[$i]} $action"
    else
      err "${SEL_HOST[$i]}:${SEL_PORT[$i]} $action 失败"
    fi
  done
}

destroy_all() {
  local purge=$1 i
  warn "即将删除集群 $CLUSTER_NAME 的全部 ${#T_HOST[@]} 个容器$([[ $purge == 1 ]] && echo "，并删除数据目录 $DATA_DIR/<端口>（数据不可恢复）")"
  confirm "确认删除" "$CLUSTER_NAME" || die "已取消"
  for i in "${!T_HOST[@]}"; do
    local h=${T_HOST[$i]} p=${T_PORT[$i]}
    remote "$h" "docker rm -f $(_q "$(cname "$p")") >/dev/null 2>&1 || true
$([[ $purge == 1 ]] && echo "rm -rf $(_q "$DATA_DIR/$p")")" && ok "$h:$p 已删除"
  done
  if [[ $purge == 1 ]]; then
    mv "$(topo_file)" "$(topo_file).bak-$(date +%Y%m%d%H%M%S)"
    info "拓扑文件已备份，下次 install 将重新规划"
  fi
}
