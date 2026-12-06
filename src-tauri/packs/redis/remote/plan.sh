#!/usr/bin/env bash
# 在每台主机上以 root 执行：规划（或补齐）拓扑并保存到本机的数据目录。
# 把 MASTERS 个分片（每片 1 主 + REPLICAS_PER_MASTER 从）分配到各主机上：主节点尽量分散；同一分片的节点不放在同一台主机；
# 已有的拓扑只追加、不移动。每台主机用同样的输入各算一遍，结果相同。
# 依赖 QIMEN_COLLECT_TOPO：上一步「读取已有拓扑」从各主机收集来的结果（每行「主机 拓扑」）。
SAVE=1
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

# ---------- 参数校验（原 load_config 里的规则） ----------
[ "$SA" = 1 ] || [[ "$MASTERS" =~ ^[0-9]+$ && "$MASTERS" -ge 3 ]] || die "分片数至少为 3（故障转移需要过半主节点投票）"
[[ "$REPLICAS_PER_MASTER" =~ ^[0-9]+$ ]] || die "每个主节点的从节点数必须是非负整数"
[ "$SA" = 1 ] || [[ "$REPLICAS_PER_MASTER" -ge 1 ]] || warn "每个主节点的从节点数是 0：没有从节点，不具备高可用"
[[ "$BASE_PORT" =~ ^[0-9]+$ && "$BASE_PORT" -ge 1024 ]] || die "起始端口非法（要 ≥ 1024）"
case "${PERSISTENCE:-both}" in aof|rdb|both|none) ;; *) die "持久化方式只能是 aof / rdb / both / none" ;; esac
case "${MAXMEMORY_POLICY:-allkeys-lru}" in
  noeviction|allkeys-lru|allkeys-lfu|allkeys-random|volatile-lru|volatile-lfu|volatile-random|volatile-ttl) ;;
  *) die "内存淘汰策略非法: ${MAXMEMORY_POLICY}" ;;
esac
[[ "${REDIS_PASSWORD:-}" =~ ^[A-Za-z0-9_@#%+=.,:-]{12,}$ ]] || die "Redis 密码至少 12 位，只能包含字母数字和 _@#%+=.,:-"
for _i in "${!HOSTS[@]}"; do
  for ((_j = _i + 1; _j < ${#HOSTS[@]}; _j++)); do
    [ "${HOSTS[$_i]}" != "${HOSTS[$_j]}" ] || die "主机 ${HOSTS[$_i]} 出现了多次"
  done
done

# ---------- 已有的拓扑 ----------
[ -n "${QIMEN_COLLECT_TOPO+x}" ] || die "没有拿到各主机已保存的拓扑（「读取已有拓扑」那一步没有执行？）"
existing=""; from=""
while read -r _h _v; do
  [ -n "${_h:-}" ] || continue
  if [ "${_v:--}" = - ]; then continue; fi
  if [ -z "$existing" ]; then existing=$_v; from=$_h; continue; fi
  # 拓扑只追加：上一次扩容如果只在一部分主机上保存成功，短的那份应该是长的那份的开头
  case "$_v" in
    "$existing") ;;
    "$existing",*) existing=$_v; from=$_h ;;
    *) case "$existing" in
         "$_v",*) ;;
         *) die "${from} 和 ${_h} 上保存的拓扑对不上（不是「一份是另一份的开头」），不敢自动处理。请比对两台主机上的 $(topo_file)" ;;
       esac ;;
  esac
done <<EOF
$QIMEN_COLLECT_TOPO
EOF
if [ -n "$existing" ]; then
  _old_ifs=$IFS; IFS=,
  for _e in $existing; do
    IFS=';' read -r _s _r _hh _p <<EOF2
$_e
EOF2
    host_idx "$_hh" >/dev/null || die "已有拓扑里的主机 ${_hh} 不在这次的主机清单里（不支持直接去掉主机）"
    T_SHARD[${#T_SHARD[@]}]=$_s; T_ROLE[${#T_ROLE[@]}]=$_r; T_HOST[${#T_HOST[@]}]=$_hh; T_PORT[${#T_PORT[@]}]=$_p
  done
  IFS=$_old_ifs
fi

# ---------- 规划 ----------
before=${#T_SHARD[@]}
if [ "$SA" = 1 ]; then
  # 单机版：就一个实例，放在这台主机的起始端口上
  [ ${#HOSTS[@]} -eq 1 ] || die "单机版 Redis 只用一台主机，现在有 ${#HOSTS[@]} 台"
  [ "$before" -le 1 ] || die "这台主机的数据目录里已经有一套 Redis Cluster 的拓扑（${before} 个实例），不能再按单机版安装。请换一个数据目录，或者先把原来的销毁"
  TOPO_ADDED=()
  if [ "$before" -eq 0 ]; then
    _add 0 master "${HOSTS[0]}"
    TOPO_ADDED=(0)
  fi
  info "单机版 Redis（不是 Cluster）${CLUSTER_NAME}：1 个实例"
else
  topo_extend
  info "集群 ${CLUSTER_NAME}：${MASTERS} 主 × ${REPLICAS_PER_MASTER} 从，共 ${#T_SHARD[@]} 个实例，${#HOSTS[@]} 台主机"
fi
topo_print
if [ "$before" -gt 0 ] && [ ${#TOPO_ADDED[@]} -gt 0 ]; then
  info "相对现有拓扑新增 ${#TOPO_ADDED[@]} 个实例:"
  for _i in "${TOPO_ADDED[@]}"; do echo "  + 分片 ${T_SHARD[$_i]} ${T_ROLE[$_i]} ${T_HOST[$_i]}:${T_PORT[$_i]}"; done
fi
if [ "$SA" = 1 ]; then
  warn "单机版没有副本：这个实例或这台主机出问题时服务会中断，数据靠持久化文件恢复"
elif topo_validate; then
  ok "高可用校验通过：任意一台主机宕机，集群仍可自动故障转移并保持全部槽位可用"
elif is_yes "${ALLOW_NON_HA:-false}"; then
  warn "拓扑不满足高可用要求，参数里已允许，继续（仅限测试）"
else
  die "拓扑不满足高可用要求（见上面的警告）。请增加主机；只是测试的话，可以在部署参数里勾选「允许不满足高可用的拓扑」"
fi

if [ "$SAVE" = 1 ]; then
  mkdir -p "$DATA_DIR"
  topo_save
  chmod 600 "$(topo_file)"
  info "拓扑已保存到 $(topo_file)"
else
  info "只是预览，没有保存任何东西"
fi
