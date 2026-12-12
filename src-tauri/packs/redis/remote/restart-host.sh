#!/usr/bin/env bash
# 在一台主机上以 root 执行：依次重启这台主机上的实例（滚动重启时逐台主机执行）。
# 先重启从节点；主节点先让它的一个从节点接管（CLUSTER FAILOVER），再重启。每个实例重启后等它就绪并完成数据同步。
set -euo pipefail
info() { echo "$*"; }
ok()   { echo "[ OK ] $*"; }
warn() { echo "[WARN] $*" >&2; }
err()  { echo "[FAIL] $*" >&2; }
die()  { err "$*"; exit 1; }
C_RED=''; C_RST=''
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
# 单机版（部署方式选「单节点」时由 Qimen 固定为 true）：一个实例、不开 Cluster。SA=1 时各脚本走单机版那条路
SA=0
if is_yes "${STANDALONE:-false}"; then SA=1; fi

: "${CLUSTER_NAME:?}" "${DATA_DIR:?}" "${QIMEN_NODE_HOST:?}"
: "${MASTERS:=3}" "${REPLICAS_PER_MASTER:=1}" "${BASE_PORT:=7000}" "${REDIS_UID:=999}"
case "$DATA_DIR" in /?*) ;; *) die "数据目录必须是绝对路径，且不能是 /" ;; esac
case "$DATA_DIR" in *" "*) die "数据目录不能含空格" ;; esac
DATA_DIR=${DATA_DIR%/}
[ -n "$DATA_DIR" ] || die "数据目录不能是 /"

# ---- 主机清单（每行「集群内地址 SSH端口 角色」，顺序就是规划拓扑时的主机顺序）----
HOSTS=()
while read -r _h _rest; do
  [ -n "${_h:-}" ] || continue
  HOSTS[${#HOSTS[@]}]=$_h
done <<EOF
${QIMEN_NODES:-}
EOF
[ ${#HOSTS[@]} -gt 0 ] || die "主机清单为空"

cname() { echo "${CLUSTER_NAME}-$1"; }  # 容器名

# ---- 拓扑（以下函数原样取自 cluster/redis-cluster/lib/topology.sh）----
# 拓扑文件保存在每台主机的数据目录下，每台一份、内容相同；扩容时只追加，不移动已有实例
T_SHARD=(); T_ROLE=(); T_HOST=(); T_PORT=()
topo_file() { echo "$DATA_DIR/topology.txt"; }

host_idx() {
  # 由集群 IP 找到 HOSTS 下标
  local i
  for i in "${!HOSTS[@]}"; do [[ "${HOSTS[$i]}" == "$1" ]] && { echo "$i"; return 0; }; done
  return 1
}

topo_load() {
  T_SHARD=(); T_ROLE=(); T_HOST=(); T_PORT=()
  local f s r h p
  f=$(topo_file)
  [[ -f "$f" ]] || return 0
  while read -r s r h p; do
    [[ -z "$s" || "$s" == \#* ]] && continue
    host_idx "$h" >/dev/null || die "topology.txt 中的主机 $h 不在 HOSTS 里（不支持直接删除主机）"
    T_SHARD+=("$s"); T_ROLE+=("$r"); T_HOST+=("$h"); T_PORT+=("$p")
  done <"$f"
}

topo_save() {
  local f i
  f=$(topo_file)
  {
    echo "# 分片 角色 主机 端口  —— 自动生成，扩容时只追加；请勿手工修改已有行"
    for i in "${!T_SHARD[@]}"; do
      echo "${T_SHARD[$i]} ${T_ROLE[$i]} ${T_HOST[$i]} ${T_PORT[$i]}"
    done
  } >"$f"
}

_count() { # _count <主机> [角色] -> 该主机上的实例数
  local h=$1 role=${2:-} i n=0
  for i in "${!T_HOST[@]}"; do
    [[ "${T_HOST[$i]}" == "$h" ]] || continue
    [[ -z "$role" || "${T_ROLE[$i]}" == "$role" ]] && n=$((n + 1))
  done
  echo "$n"
}

_next_port() {
  local h=$1 i p=$BASE_PORT
  for i in "${!T_HOST[@]}"; do
    [[ "${T_HOST[$i]}" == "$h" && "${T_PORT[$i]}" -ge "$p" ]] && p=$((T_PORT[$i] + 1))
  done
  [[ $p -le 55535 ]] || die "端口超出范围（集群总线端口 = 端口 + 10000）"
  echo "$p"
}

_shard_hosts() { # 某分片已使用的主机，空格分隔
  local s=$1 i out=" "
  for i in "${!T_SHARD[@]}"; do [[ "${T_SHARD[$i]}" == "$s" ]] && out+="${T_HOST[$i]} "; done
  echo "$out"
}

_shard_size() {
  local s=$1 i n=0
  for i in "${!T_SHARD[@]}"; do [[ "${T_SHARD[$i]}" == "$s" ]] && n=$((n + 1)); done
  echo "$n"
}

_shard_master_host() {
  local s=$1 i
  for i in "${!T_SHARD[@]}"; do
    [[ "${T_SHARD[$i]}" == "$s" && "${T_ROLE[$i]}" == master ]] && { echo "${T_HOST[$i]}"; return; }
  done
}

_add() {
  local port; port=$(_next_port "$3")
  T_SHARD+=("$1"); T_ROLE+=("$2"); T_HOST+=("$3"); T_PORT+=("$port")
}

# 补齐缺失的主/从节点。返回时 TOPO_ADDED 为新增节点下标列表
topo_extend() {
  local nh=${#HOSTS[@]} s h i best best_key key used mh mi n
  TOPO_ADDED=()
  local before=${#T_SHARD[@]}

  # 已有分片数
  local shards=0
  for i in "${!T_SHARD[@]}"; do [[ ${T_SHARD[$i]} -ge $shards ]] && shards=$((T_SHARD[$i] + 1)); done
  [[ $shards -le $MASTERS ]] || warn "topology.txt 已有 $shards 个分片，大于 MASTERS=${MASTERS}（不支持缩容，忽略）"

  # 1) 主节点：选 (主节点数, 实例数, 下标) 最小的主机
  for ((s = shards; s < MASTERS; s++)); do
    best=""; best_key=""
    for i in "${!HOSTS[@]}"; do
      h=${HOSTS[$i]}
      key=$(printf '%05d%05d%05d' "$(_count "$h" master)" "$(_count "$h")" "$i")
      if [[ -z "$best" || "$key" < "$best_key" ]]; then best=$h; best_key=$key; fi
    done
    _add "$s" master "$best"
  done

  # 2) 从节点：优先选该分片未使用的主机，按 (实例数, 与主节点所在主机的环形距离) 最小
  local total=$MASTERS
  [[ $shards -gt $total ]] && total=$shards
  for ((s = 0; s < total; s++)); do
    mh=$(_shard_master_host "$s")
    [[ -n "$mh" ]] || die "分片 $s 没有 master 记录，topology.txt 已损坏"
    mi=$(host_idx "$mh")
    while n=$(_shard_size "$s"); [[ $n -lt $((REPLICAS_PER_MASTER + 1)) ]]; do
      used=$(_shard_hosts "$s")
      best=""; best_key=""
      for i in "${!HOSTS[@]}"; do
        h=${HOSTS[$i]}
        local colo=0
        [[ "$used" == *" $h "* ]] && colo=1
        key=$(printf '%d%05d%05d' "$colo" "$(_count "$h")" $(( (i - mi + nh) % nh )))
        if [[ -z "$best" || "$key" < "$best_key" ]]; then best=$h; best_key=$key; fi
      done
      _add "$s" replica "$best"
    done
  done

  for ((i = before; i < ${#T_SHARD[@]}; i++)); do TOPO_ADDED+=("$i"); done
}

# 校验：任一主机宕机后，(1) 存活的初始主节点仍过半，能完成选举；(2) 每个分片仍有存活节点。
topo_validate() {
  local h i s bad=0 masters=0 alive
  for i in "${!T_ROLE[@]}"; do [[ "${T_ROLE[$i]}" == master ]] && masters=$((masters + 1)); done
  for h in "${HOSTS[@]}"; do
    alive=$((masters - $(_count "$h" master)))
    if (( alive * 2 <= masters )); then
      warn "主机 $h 宕机后只剩 $alive/$masters 个主节点，不过半，集群无法自动故障转移"; bad=1
    fi
  done
  local shards=0
  for i in "${!T_SHARD[@]}"; do [[ ${T_SHARD[$i]} -ge $shards ]] && shards=$((T_SHARD[$i] + 1)); done
  for ((s = 0; s < shards; s++)); do
    local used; used=$(_shard_hosts "$s")
    local distinct; distinct=$(echo "$used" | tr ' ' '\n' | sed '/^$/d' | sort -u | wc -l | tr -d ' ')
    if [[ $distinct -lt $(_shard_size "$s") ]]; then
      warn "分片 $s 有多个节点在同一主机上:${used}（该主机宕机会丢失这些副本）"; bad=1
    fi
    if [[ $distinct -lt 2 ]]; then
      warn "分片 $s 的全部节点都在同一台主机，该主机宕机则 1/$shards 的槽位不可用"; bad=1
    fi
  done
  [[ ${#HOSTS[@]} -ge 3 ]] || { warn "只有 ${#HOSTS[@]} 台主机，生产高可用至少需要 3 台"; bad=1; }
  return $bad
}

topo_print() {
  local i
  printf '  %-6s %-8s %-18s %s\n' 分片 初始角色 主机 端口
  for i in "${!T_SHARD[@]}"; do
    printf '  %-6s %-8s %-18s %s\n' "${T_SHARD[$i]}" "${T_ROLE[$i]}" "${T_HOST[$i]}" "${T_PORT[$i]}"
  done
}

# 某主机上的端口列表
host_ports() {
  local h=$1 i out=()
  for i in "${!T_HOST[@]}"; do [[ "${T_HOST[$i]}" == "$h" ]] && out+=("${T_PORT[$i]}"); done
  echo "${out[*]-}"
}

require_topology() {
  [ -f "$(topo_file)" ] || die "这台主机上还没有拓扑文件 $(topo_file)，请先执行「安装」"
  topo_load
}

# ---- redis-cli（以下函数原样取自 cluster/redis-cluster/lib/cluster.sh）----
# redis-cli 在本机的一个实例容器里执行，密码从容器里的 redis.conf 读，不经过命令行。
# 访问别的主机上的实例也用本机这个容器（-h / -p 指过去）：各实例的密码相同，集群主机之间的数据端口本来就互通。
read -r -d '' _AUTH_PREFIX <<'EOF' || true
REDISCLI_AUTH="$(sed -n 's/^requirepass "\(.*\)"$/\1/p' /usr/local/etc/redis/redis.conf)"; export REDISCLI_AUTH;
EOF

LOCAL_PORT=""
# 选本机的一个实例容器来跑 redis-cli：优先挑在运行的（有一个停了也还能查），都没在运行就用第一个（让 docker 报出原因）
pick_local() {
  [ -z "$LOCAL_PORT" ] || return 0
  local lp
  for lp in $(host_ports "$QIMEN_NODE_HOST"); do
    if [ -z "$LOCAL_PORT" ]; then LOCAL_PORT=$lp; fi
    if [ "$(docker inspect -f '{{.State.Running}}' "$(cname "$lp")" 2>/dev/null)" = true ]; then LOCAL_PORT=$lp; return 0; fi
  done
}
# cx <容器内 sh 脚本> [参数...]：参数在脚本里是 $1 $2 ...
cx() {
  local script=$1; shift
  pick_local
  [ -n "$LOCAL_PORT" ] || die "这台主机上没有本集群的 Redis 实例，没法执行 redis-cli"
  docker exec "$(cname "$LOCAL_PORT")" sh -c "$_AUTH_PREFIX $script" sh "$@"
}
# 原来的 csh <主机> <端口> <脚本> [参数...] 是到那台主机的容器里执行；现在一律用本机的容器，主机和端口只是占位
csh() { local script=$3; shift 3; cx "$script" "$@"; }
_info_field() { sed -n "s/^$1://p" | head -1; }
cluster_nodes() { rcli "$ENTRY_H" "$ENTRY_P" cluster nodes; }
# node_line <cluster nodes 输出> <主机> <端口>：取该节点的那一行
node_line() { printf '%s\n' "$1" | awk -v hp="$2:$3" '{split($2, a, "@"); if (a[1] == hp) print}'; }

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

# ---- 重启前把容器的内存上限对齐成参数里的（docker update，不用重建容器）----
# 该是多少：redis.conf 里的 maxmemory × 容器内存上限系数；设了「内存上限（MB）」又没单独填「单实例内存上限」时不超过它。
# 和 instances.sh 里新建容器时的算法一样（改一边要看另一边）。换不上只告警，不耽误重启。
: "${MEM_LIMIT_MB:=}" "${MEM_LIMIT_FACTOR:=1.5}" "${MAXMEMORY_PER_NODE:=}"
sync_mem_limit() {
  local p=$1 name mm lim cur out
  name=$(cname "$p")
  case "$MEM_LIMIT_MB" in *[!0-9]*) return 0 ;; esac
  mm=$(sed -n 's/^maxmemory \([0-9]*\)mb$/\1/p' "$DATA_DIR/$p/conf/redis.conf" 2>/dev/null | head -n 1) || mm=""
  case "$mm" in '' | *[!0-9]*) return 0 ;; esac
  lim=$(awk -v m="$mm" -v f="$MEM_LIMIT_FACTOR" 'BEGIN{ printf "%d", m * f }')
  if [ -n "$MEM_LIMIT_MB" ] && [ "$MEM_LIMIT_MB" -gt 0 ] && [ -z "$MAXMEMORY_PER_NODE" ]; then
    if [ "$lim" -le 0 ] || [ "$lim" -gt "$MEM_LIMIT_MB" ]; then lim=$MEM_LIMIT_MB; fi
  fi
  if [ "$lim" -le 0 ]; then return 0; fi   # 不限制：已有的上限不去动（要去掉得重建实例）
  out=$(docker inspect -f '{{.HostConfig.Memory}}' "$name" 2>/dev/null) || return 0
  out=$(printf '%s' "$out" | tr -d '[:space:]')
  case "$out" in '' | *[!0-9]*) return 0 ;; esac
  cur=$((out / 1048576))
  if [ "$cur" = "$lim" ]; then return 0; fi
  if out=$(docker update --memory "${lim}m" --memory-swap "${lim}m" "$name" 2>&1); then
    if [ "$cur" = 0 ]; then info "${h}:${p} 容器的内存上限：原来没有 → ${lim}MB"; else info "${h}:${p} 容器的内存上限：${cur}MB → ${lim}MB"; fi
  else
    warn "${h}:${p} 容器的内存上限没换上（docker update 说：$(printf '%s' "$out" | tail -n 1)），还是原来的。照常重启"
  fi
}

require_topology
h=$QIMEN_NODE_HOST
ports=$(host_ports "$h")
if [ -z "$ports" ]; then echo "这台主机上没有分到实例"; exit 0; fi

if [ "$SA" = 1 ]; then
  # 单机版：没有从节点可以接管，重启期间服务中断
  for p in $ports; do
    warn "${h}:${p} 是单机版，重启期间服务中断"
    sync_mem_limit "$p"
    docker restart "$(cname "$p")" >/dev/null
    wait_ping "$h" "$p" 60 || die "${h}:${p} 重启后未就绪"
    _wait_synced "$h" "$p" 600 || die "${h}:${p} 重启后数据一直没有加载完"
    ok "${h}:${p} 已重启"
  done
  exit 0
fi

# 先从后主（按现在的实际角色）
order=""
for p in $ports; do
  if [ "$(rcli "$h" "$p" info replication 2>/dev/null | _info_field role)" != master ]; then order="$order $p"; fi
done
for p in $ports; do
  if [ "$(rcli "$h" "$p" info replication 2>/dev/null | _info_field role)" = master ]; then order="$order $p"; fi
done

for p in $order; do
  role=$(rcli "$h" "$p" info replication 2>/dev/null | _info_field role || true)
  if [ "$role" = master ]; then
    myid=$(rcli "$h" "$p" cluster myid)
    nodes=$(rcli "$h" "$p" cluster nodes)
    rep_hp=$(printf '%s\n' "$nodes" | awk -v m="$myid" '$4 == m && $3 ~ /slave/ && $3 !~ /fail/ && $8 == "connected" {split($2, a, "@"); print a[1]; exit}')
    if [ -n "$rep_hp" ]; then
      info "$h:$p 是主节点，先切换到从节点 $rep_hp"
      rcli "${rep_hp%:*}" "${rep_hp#*:}" cluster failover >/dev/null
      _wait_role "$h" "$p" slave 30 || die "$h:$p 切换超时，已停止滚动重启"
    else
      warn "$h:$p 没有在线从节点，重启期间该分片不可用"
    fi
  fi
  info "重启 $h:$p ..."
  sync_mem_limit "$p"
  docker restart "$(cname "$p")" >/dev/null
  # 用别的实例的容器去问它（它自己的容器刚重启）；这台主机只有它一个实例时就用它自己
  wait_ping "$h" "$p" 60 || die "$h:$p 重启后未就绪，已停止滚动重启"
  _wait_synced "$h" "$p" 600 || die "$h:$p 数据同步未完成，已停止滚动重启"
  ok "$h:$p 已重启并完成同步"
done
