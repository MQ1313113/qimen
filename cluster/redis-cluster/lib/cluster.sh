# shellcheck shell=bash
# 集群层：建集群 / 扩容对账、状态、健康检查、滚动重启、主节点归位。
# redis-cli 在节点容器内执行，密码从容器内 redis.conf 读取，不经过命令行和控制机网络传输。

# 容器内执行的前缀：把 requirepass 读进 REDISCLI_AUTH
read -r -d '' _AUTH_PREFIX <<'EOF' || true
REDISCLI_AUTH="$(sed -n 's/^requirepass "\(.*\)"$/\1/p' /usr/local/etc/redis/redis.conf)"; export REDISCLI_AUTH;
EOF

# csh <主机> <端口> <容器内 sh 脚本> [参数...]：在该实例容器内执行脚本，参数在脚本中为 $1 $2 ...
csh() {
  local h=$1 p=$2 script=$3; shift 3
  local args="" a
  for a in "$@"; do args+=" $(printf '%q' "$a")"; done
  remote "$h" "docker exec $(printf '%q' "$(cname "$p")") sh -c $(printf '%q' "$_AUTH_PREFIX $script") sh$args"
}

# rcli <主机> <端口> <redis-cli 参数...>：用该实例容器内的 redis-cli，默认连本实例
rcli() {
  local h=$1 p=$2; shift 2
  csh "$h" "$p" 'h=$1; p=$2; shift 2; exec redis-cli -h "$h" -p "$p" "$@"' "$h" "$p" "$@" | tr -d '\r'
}

wait_ping() { # wait_ping <主机> <端口> <秒>
  local h=$1 p=$2 t=$3 i
  for ((i = 0; i < t; i++)); do
    [[ "$(rcli "$h" "$p" ping 2>/dev/null)" == PONG ]] && return 0
    sleep 1
  done
  return 1
}

_info_field() { sed -n "s/^$1://p" | head -1; }

# 选一个可用的入口节点（优先已在集群中的），结果放在 ENTRY_H / ENTRY_P
pick_entry() {
  local i
  ENTRY_H=""; ENTRY_P=""
  for i in "${!T_HOST[@]}"; do
    if [[ "$(rcli "${T_HOST[$i]}" "${T_PORT[$i]}" cluster info 2>/dev/null | _info_field cluster_slots_assigned)" =~ ^[1-9] ]]; then
      ENTRY_H=${T_HOST[$i]}; ENTRY_P=${T_PORT[$i]}; return 0
    fi
  done
  return 1
}

cluster_nodes() { rcli "$ENTRY_H" "$ENTRY_P" cluster nodes; }

# node_line <cluster nodes 输出> <主机> <端口>：取该节点的那一行
node_line() { printf '%s\n' "$1" | awk -v hp="$2:$3" '{split($2, a, "@"); if (a[1] == hp) print}'; }

wait_cluster_ok() {
  local t=${1:-60} i st
  for ((i = 0; i < t; i++)); do
    st=$(rcli "$ENTRY_H" "$ENTRY_P" cluster info 2>/dev/null | _info_field cluster_state)
    [[ "$st" == ok ]] && return 0
    sleep 1
  done
  return 1
}

# 当前分片主节点（按拓扑中该分片的任一节点在集群中的实际角色判断）
shard_current_master() { # <nodes 输出> <分片> -> "id host port"
  local nodes=$1 s=$2 i line
  for i in "${!T_SHARD[@]}"; do
    [[ "${T_SHARD[$i]}" == "$s" ]] || continue
    line=$(node_line "$nodes" "${T_HOST[$i]}" "${T_PORT[$i]}")
    if [[ -n "$line" && "$(awk '{print $3}' <<<"$line")" == *master* && "$(awk '{print $3}' <<<"$line")" != *fail* ]]; then
      echo "$(awk '{print $1}' <<<"$line") ${T_HOST[$i]} ${T_PORT[$i]}"; return 0
    fi
  done
  return 1
}

# ---------------------------------------------------------------- 建集群 / 扩容对账

cluster_create() {
  local i h p nodes added_master=0 masters=()

  info "检查全部实例可连通 ..."
  for i in "${!T_HOST[@]}"; do
    wait_ping "${T_HOST[$i]}" "${T_PORT[$i]}" 10 || die "${T_HOST[$i]}:${T_PORT[$i]} 不可用，请先执行 install"
  done

  if ! pick_entry; then
    # 全新集群：只用初始主节点建集群，从节点之后精确挂载，确保反亲和
    for i in "${!T_ROLE[@]}"; do
      if [[ "${T_ROLE[$i]}" == master ]]; then masters+=("${T_HOST[$i]}:${T_PORT[$i]}"); fi
    done
    info "创建集群，主节点: ${masters[*]}"
    h=${masters[0]%:*}; p=${masters[0]#*:}
    csh "$h" "$p" 'exec redis-cli --cluster create "$@" --cluster-yes' "${masters[@]}" \
      || die "创建集群失败（若提示 Node is not empty，说明实例残留旧数据/nodes.conf）"
    ENTRY_H=$h; ENTRY_P=$p
  else
    info "集群已存在（入口 $ENTRY_H:${ENTRY_P}），对账缺失节点 ..."
  fi

  # 补齐缺失的主节点（扩容）
  nodes=$(cluster_nodes)
  for i in "${!T_ROLE[@]}"; do
    h=${T_HOST[$i]}; p=${T_PORT[$i]}
    [[ "${T_ROLE[$i]}" == master && -z "$(node_line "$nodes" "$h" "$p")" ]] || continue
    info "加入新主节点 $h:${p}（分片 ${T_SHARD[$i]}）"
    csh "$ENTRY_H" "$ENTRY_P" 'exec redis-cli --cluster add-node "$1" "$2"' "$h:$p" "$ENTRY_H:$ENTRY_P" || die "加入 $h:$p 失败"
    added_master=1
  done
  if [[ $added_master == 1 ]]; then sleep 3; fi

  # 补齐缺失的从节点，挂到所属分片的当前主节点
  nodes=$(cluster_nodes)
  local cm mid mh mp
  for i in "${!T_ROLE[@]}"; do
    h=${T_HOST[$i]}; p=${T_PORT[$i]}
    [[ "${T_ROLE[$i]}" == replica && -z "$(node_line "$nodes" "$h" "$p")" ]] || continue
    cm=$(shard_current_master "$nodes" "${T_SHARD[$i]}") || die "分片 ${T_SHARD[$i]} 没有可用主节点"
    read -r mid mh mp <<<"$cm"
    info "加入从节点 $h:$p → 主节点 $mh:${mp}（分片 ${T_SHARD[$i]}）"
    csh "$ENTRY_H" "$ENTRY_P" 'exec redis-cli --cluster add-node "$1" "$2" --cluster-slave --cluster-master-id "$3"' \
      "$h:$p" "$mh:$mp" "$mid" || die "加入 $h:$p 失败"
  done

  if [[ $added_master == 1 ]]; then
    info "迁移槽位到新主节点（rebalance，数据在线迁移，业务无需停机）..."
    csh "$ENTRY_H" "$ENTRY_P" 'exec redis-cli --cluster rebalance "$1" --cluster-use-empty-masters --cluster-yes' \
      "$ENTRY_H:$ENTRY_P" || die "rebalance 失败，可修复后重新执行 create，或手工执行 redis-cli --cluster fix"
  fi

  wait_cluster_ok 60 || die "集群在 60 秒内未进入 ok 状态"
  csh "$ENTRY_H" "$ENTRY_P" 'exec redis-cli --cluster check "$1"' "$ENTRY_H:$ENTRY_P" || die "--cluster check 未通过"
  ok "集群就绪"
}

# ---------------------------------------------------------------- 状态

cluster_status() {
  local i h p nodes line flags role info_out
  pick_entry || die "找不到可用的集群节点（集群未创建或全部宕机）"
  rcli "$ENTRY_H" "$ENTRY_P" cluster info | grep -E '^cluster_(state|slots_assigned|slots_ok|slots_pfail|slots_fail|known_nodes|size|current_epoch):' | sed 's/^/  /'
  nodes=$(cluster_nodes)
  echo
  printf '  %-4s %-22s %-8s %-10s %-9s %-9s %-7s %-8s %s\n' 分片 节点 角色 状态 已用内存 上限 连接数 OPS 槽位/主节点
  for i in "${!T_HOST[@]}"; do
    h=${T_HOST[$i]}; p=${T_PORT[$i]}
    line=$(node_line "$nodes" "$h" "$p")
    flags=$(awk '{print $3}' <<<"$line"); flags=${flags//myself,/}
    if info_out=$(rcli "$h" "$p" info 2>/dev/null) && [[ -n "$info_out" ]]; then
      role=$(_info_field role <<<"$info_out")
      local slots
      if [[ "$role" == master ]]; then
        slots=$(awk '{for (i = 9; i <= NF; i++) printf "%s ", $i}' <<<"$line")
      else
        slots="→ $(_info_field master_host <<<"$info_out"):$(_info_field master_port <<<"$info_out") link=$(_info_field master_link_status <<<"$info_out")"
      fi
      printf '  %-4s %-22s %-8s %-10s %-9s %-9s %-7s %-8s %s\n' "${T_SHARD[$i]}" "$h:$p" "$role" "${flags:-未加入}" \
        "$(_info_field used_memory_human <<<"$info_out")" "$(_info_field maxmemory_human <<<"$info_out")" \
        "$(_info_field connected_clients <<<"$info_out")" "$(_info_field instantaneous_ops_per_sec <<<"$info_out")" "$slots"
    else
      printf '  %-4s %-22s %-8s %s\n' "${T_SHARD[$i]}" "$h:$p" "-" "${C_RED}不可达${C_RST} ${flags}"
    fi
  done
}

# ---------------------------------------------------------------- 健康检查（退出码：0 正常 / 1 故障 / 2 告警）

cluster_check() {
  local rc=0 i h p nodes ci st line warns=0
  pick_entry || { err "找不到可用的集群节点"; return 1; }
  ci=$(rcli "$ENTRY_H" "$ENTRY_P" cluster info)
  st=$(_info_field cluster_state <<<"$ci")
  [[ "$st" == ok ]] && ok "cluster_state=ok" || { err "cluster_state=$st"; rc=1; }
  [[ "$(_info_field cluster_slots_ok <<<"$ci")" == 16384 ]] && ok "16384 个槽位全部正常" \
    || { err "槽位异常: ok=$(_info_field cluster_slots_ok <<<"$ci") pfail=$(_info_field cluster_slots_pfail <<<"$ci") fail=$(_info_field cluster_slots_fail <<<"$ci")"; rc=1; }

  nodes=$(cluster_nodes)
  for i in "${!T_HOST[@]}"; do
    h=${T_HOST[$i]}; p=${T_PORT[$i]}
    line=$(node_line "$nodes" "$h" "$p")
    if [[ -z "$line" ]]; then err "$h:$p 不在集群中"; rc=1
    elif [[ "$(awk '{print $3}' <<<"$line")" == *fail* || "$(awk '{print $8}' <<<"$line")" != connected ]]; then
      err "$h:$p 状态异常: $(awk '{print $3, $8}' <<<"$line")"; rc=1
    fi
  done

  # 每个主节点的在线从节点数；当前主节点在主机上的分布
  local masters_total=0 per_host="" mline mid replicas
  while read -r mline; do
    [[ -z "$mline" ]] && continue
    mid=$(awk '{print $1}' <<<"$mline")
    masters_total=$((masters_total + 1))
    per_host+="$(awk '{split($2, a, ":"); print a[1]}' <<<"$mline")"$'\n'
    replicas=$(printf '%s\n' "$nodes" | awk -v m="$mid" '$4 == m && $3 ~ /slave/ && $3 !~ /fail/ && $8 == "connected"' | wc -l | tr -d ' ')
    if [[ $REPLICAS_PER_MASTER -gt 0 && $replicas -lt $REPLICAS_PER_MASTER ]]; then
      warn "主节点 $(awk '{print $2}' <<<"$mline" | cut -d@ -f1) 只有 $replicas 个在线从节点（期望 ${REPLICAS_PER_MASTER}）"; warns=1
    fi
  done < <(printf '%s\n' "$nodes" | awk '$3 ~ /master/ && $3 !~ /fail/ && NF >= 9')

  local hc
  while read -r hc h; do
    [[ -z "$h" ]] && continue
    if (( hc * 2 >= masters_total )); then
      warn "主机 $h 当前承载 $hc/$masters_total 个主节点，该机宕机将导致集群不可用。执行 ./deploy.sh restore-masters 归位"; warns=1
    fi
  done < <(printf '%s' "$per_host" | sort | uniq -c)

  if [[ $rc == 0 && $warns == 1 ]]; then rc=2; fi
  [[ $rc == 0 ]] && ok "健康检查通过"
  return $rc
}

# ---------------------------------------------------------------- 主节点归位

# 故障转移后主节点可能集中到少数主机上；让拓扑中的初始主节点重新接管（CLUSTER FAILOVER，无数据丢失）
restore_masters() {
  local i h p nodes line
  pick_entry || die "找不到可用的集群节点"
  nodes=$(cluster_nodes)
  for i in "${!T_ROLE[@]}"; do
    [[ "${T_ROLE[$i]}" == master ]] || continue
    h=${T_HOST[$i]}; p=${T_PORT[$i]}
    line=$(node_line "$nodes" "$h" "$p")
    [[ "$(awk '{print $3}' <<<"$line")" == *slave* ]] || continue
    info "$h:$p 当前为从节点，执行 CLUSTER FAILOVER 恢复为主节点"
    rcli "$h" "$p" cluster failover >/dev/null
    _wait_role "$h" "$p" master 30 && ok "$h:$p 已恢复为主节点" || warn "$h:$p 30 秒内未完成切换"
  done
  ok "主节点归位完成"
}

_wait_role() { # <主机> <端口> <角色> <秒>
  local i
  for ((i = 0; i < $4; i++)); do
    [[ "$(rcli "$1" "$2" info replication 2>/dev/null | _info_field role)" == "$3" ]] && return 0
    sleep 1
  done
  return 1
}

_wait_synced() { # 从节点重启后等待复制链路恢复且数据加载完成
  local i out
  for ((i = 0; i < $3; i++)); do
    out=$(rcli "$1" "$2" info 2>/dev/null || true)
    if [[ "$(_info_field loading <<<"$out")" == 0 ]]; then
      [[ "$(_info_field role <<<"$out")" == master || "$(_info_field master_link_status <<<"$out")" == up ]] && return 0
    fi
    sleep 1
  done
  return 1
}

# ---------------------------------------------------------------- 滚动重启

# 依次重启：从节点直接重启；主节点先让一个从节点 CLUSTER FAILOVER 接管，再重启。全程集群可用。
rolling_restart() {
  local i h p role nodes myid rep_hp
  local order=()
  # 先从后主
  for i in "${!SEL_HOST[@]}"; do
    [[ "$(rcli "${SEL_HOST[$i]}" "${SEL_PORT[$i]}" info replication 2>/dev/null | _info_field role)" == master ]] || order+=("$i")
  done
  for i in "${!SEL_HOST[@]}"; do
    [[ "$(rcli "${SEL_HOST[$i]}" "${SEL_PORT[$i]}" info replication 2>/dev/null | _info_field role)" == master ]] && order+=("$i")
  done

  for i in ${order[@]+"${order[@]}"}; do
    h=${SEL_HOST[$i]}; p=${SEL_PORT[$i]}
    role=$(rcli "$h" "$p" info replication 2>/dev/null | _info_field role || true)
    if [[ "$role" == master ]]; then
      myid=$(rcli "$h" "$p" cluster myid)
      nodes=$(rcli "$h" "$p" cluster nodes)
      rep_hp=$(printf '%s\n' "$nodes" | awk -v m="$myid" '$4 == m && $3 ~ /slave/ && $3 !~ /fail/ && $8 == "connected" {split($2, a, "@"); print a[1]; exit}')
      if [[ -n "$rep_hp" ]]; then
        info "$h:$p 是主节点，先切换到从节点 $rep_hp"
        rcli "${rep_hp%:*}" "${rep_hp#*:}" cluster failover >/dev/null
        _wait_role "$h" "$p" slave 30 || die "$h:$p 切换超时，已停止滚动重启"
      else
        warn "$h:$p 没有在线从节点，重启期间该分片不可用"
      fi
    fi
    info "重启 $h:$p ..."
    remote "$h" "docker restart $(printf '%q' "$(cname "$p")") >/dev/null"
    wait_ping "$h" "$p" 60 || die "$h:$p 重启后未就绪，已停止滚动重启"
    _wait_synced "$h" "$p" 600 || die "$h:$p 数据同步未完成，已停止滚动重启"
    ok "$h:$p 已重启并完成同步"
  done
}
