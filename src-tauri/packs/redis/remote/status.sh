#!/usr/bin/env bash
# 在第一台主机上执行（只读）：集群概况和每个实例的角色、状态、内存、连接数、槽位。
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

# 本机各实例容器现在用了多少内存 / 容器的上限是多少。查不出来就不显示，不影响状态
container_mem() {
  local lp names="" out
  for lp in $(host_ports "$QIMEN_NODE_HOST"); do names="$names $(cname "$lp")"; done
  [ -n "$names" ] || return 0
  # shellcheck disable=SC2086
  out=$(docker stats --no-stream --format '{{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}' $names 2>/dev/null) || return 0
  [ -n "$out" ] || return 0
  echo
  echo "  这台主机（${QIMEN_NODE_HOST}）上各实例容器的内存（已用 / 容器上限）："
  printf '%s\n' "$out" | awk -F '\t' '{ printf "    %-24s %s（%s）\n", $1, $2, $3 }' || true
  return 0
}

require_topology
if [ "$SA" = 1 ]; then
  h=${T_HOST[0]}; p=${T_PORT[0]}
  out=$(rcli "$h" "$p" info 2>/dev/null) || out=""
  [ -n "$out" ] || die "${h}:${p} 连不上（容器没在运行？）"
  echo "  单机版 Redis  ${h}:${p}"
  for k in redis_version redis_mode uptime_in_days used_memory_human maxmemory_human connected_clients instantaneous_ops_per_sec rdb_last_bgsave_status aof_enabled aof_last_write_status; do
    v=$(printf '%s\n' "$out" | _info_field "$k")
    if [ -n "$v" ]; then printf '  %-28s %s\n' "$k" "$v"; fi
  done
  printf '%s\n' "$out" | grep '^db[0-9]*:' | sed 's/^/  /' || true
  container_mem
  exit 0
fi
cluster_status
container_mem
