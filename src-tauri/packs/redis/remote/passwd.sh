#!/usr/bin/env bash
# 修改 Redis 密码（「修改账号密码」命令）。Redis 只有一个密码：每个实例的 requirepass（客户端用）和 masterauth（主从之间用）。
# 用法：passwd.sh           在第一台主机上执行：把拓扑里每一个实例运行中的密码改成 NEW_PASSWORD（CONFIG SET，不重启），并用新密码连一遍
#       passwd.sh verify    在每台主机上执行（redis.conf 已经重新生成之后）：这台主机上的每个实例用 redis.conf 里的密码连得上
# 密码怎么走：旧密码照旧在容器里从 redis.conf 读；新密码作为 redis-cli 的标准输入送进去（CONFIG SET …），
# 验证时经环境变量 REDISCLI_AUTH 传进容器（docker exec -e 变量名）。哪个都不出现在命令行上。
# 中途有一个实例改不了：把已经改了的改回原来的密码，如实报告；这一步失败时 Qimen 不保存新密码，redis.conf 也不动。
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
      warn "主机 $h 当前承载 $hc/$masters_total 个主节点，该机宕机将导致集群不可用。执行「主节点归位」命令"; warns=1
    fi
  done < <(printf '%s' "$per_host" | sort | uniq -c)

  if [[ $rc == 0 && $warns == 1 ]]; then rc=2; fi
  [[ $rc == 0 ]] && ok "健康检查通过"
  return $rc
}

# ---- 修改密码 ----
: "${NEW_PASSWORD:=}" "${ACCOUNT:=redis}"
action=${1:-change}
require_topology
[ ${#T_HOST[@]} -gt 0 ] || die "拓扑是空的（还没有安装？先点「安装」）"

if [ "$action" = verify ]; then
  h=$QIMEN_NODE_HOST
  ports=$(host_ports "$h")
  if [ -z "$ports" ]; then echo "这台主机上没有分到实例"; exit 0; fi
  n=0; badn=0
  for p in $ports; do
    grep -q '^requirepass "' "$DATA_DIR/$p/conf/redis.conf" 2>/dev/null || die "${h}:${p} 的 redis.conf 里没有密码那一行（${DATA_DIR}/${p}/conf/redis.conf）"
    out=$(rcli "$h" "$p" ping 2>&1) || out="${out:-redis-cli 执行失败}"
    if [ "$out" = PONG ]; then
      n=$((n + 1))
    else
      err "${h}:${p} 用 redis.conf 里的密码连不上：$(printf '%s' "$out" | head -n 1)"
      badn=$((badn + 1))
    fi
  done
  if [ "$badn" -gt 0 ]; then
    die "这台主机上有 ${badn} 个实例运行中的密码和 redis.conf 里的对不上。新密码已经保存在 Qimen 里：点「更新配置」把 redis.conf 再生成一遍；还不行就点「滚动重启」（实例重启后用 redis.conf 里的密码）"
  fi
  ok "${h}：${n} 个实例都能用 redis.conf 里的新密码连上"
  exit 0
fi
[ "$action" = change ] || die "passwd.sh：只认 verify 或者不带参数"

[ "$ACCOUNT" = redis ] || die "不认识的账号：${ACCOUNT}（Redis 只有一个密码）"
[ -n "$NEW_PASSWORD" ] || die "没有拿到新密码。没有改"
case "$NEW_PASSWORD" in *[!A-Za-z0-9_@#%+=.,:-]*) die "新密码里有不能用的字符（只能含字母、数字和 _@#%+=.,:-）。没有改" ;; esac
[ ${#NEW_PASSWORD} -ge 6 ] || die "新密码至少 6 位。没有改"

pick_local
[ -n "$LOCAL_PORT" ] || die "这台主机上没有本集群的 Redis 实例，没法执行 redis-cli。没有改"
OLD=$(sed -n 's/^requirepass "\(.*\)"$/\1/p' "$DATA_DIR/$LOCAL_PORT/conf/redis.conf" 2>/dev/null | head -n 1) || OLD=""
[ -n "$OLD" ] || die "读不出现在的密码（${DATA_DIR}/${LOCAL_PORT}/conf/redis.conf 里没有 requirepass）。没有改"

# 用新密码连某个实例 PING
ping_new() {
  local out
  out=$(REDISCLI_AUTH="$NEW_PASSWORD" docker exec -e REDISCLI_AUTH "$(cname "$LOCAL_PORT")" sh -c 'h=$1; p=$2; shift 2; exec redis-cli -h "$h" -p "$p" "$@"' sh "$1" "$2" ping 2>&1) || return 1
  [ "$(printf '%s' "$out" | tr -d '\r' | tail -n 1)" = PONG ]
}
# set_pw <主机> <端口> <conf|new：用哪个密码登录> <要设成的密码>：两条 CONFIG SET 从标准输入送给 redis-cli。SET_SAID 是它回的话
SET_SAID=""
set_pw() {
  local h=$1 p=$2 how=$3 pw=$4 out
  if [ "$how" = new ]; then
    out=$(printf 'CONFIG SET masterauth "%s"\nCONFIG SET requirepass "%s"\n' "$pw" "$pw" \
      | REDISCLI_AUTH="$NEW_PASSWORD" docker exec -i -e REDISCLI_AUTH "$(cname "$LOCAL_PORT")" sh -c 'exec redis-cli -h "$1" -p "$2"' sh "$h" "$p" 2>&1) || out="${out:-redis-cli 执行失败}"
  else
    out=$(printf 'CONFIG SET masterauth "%s"\nCONFIG SET requirepass "%s"\n' "$pw" "$pw" \
      | docker exec -i "$(cname "$LOCAL_PORT")" sh -c "$_AUTH_PREFIX "'exec redis-cli -h "$1" -p "$2"' sh "$h" "$p" 2>&1) || out="${out:-redis-cli 执行失败}"
  fi
  out=$(printf '%s' "$out" | tr -d '\r')
  SET_SAID=$(printf '%s' "$out" | grep -v '^OK$' | head -n 2 | tr '\n' ' ') || SET_SAID=""
  [ "$out" = "OK
OK" ]
}

# 一、先看一遍（只读）：每个实例都连得上、CONFIG 命令能用。有一个不行就一个都不改
total=${#T_HOST[@]}
for i in "${!T_HOST[@]}"; do
  h=${T_HOST[$i]}; p=${T_PORT[$i]}
  out=$(rcli "$h" "$p" ping 2>&1) || out="${out:-redis-cli 执行失败}"
  if [ "$out" != PONG ]; then
    die "${h}:${p} 用现在的密码连不上（$(printf '%s' "$out" | head -n 1)）。要所有实例都在线才能改密码（不然它回来之后密码和别的对不上）。一个都没有改"
  fi
  out=$(rcli "$h" "$p" config get maxclients 2>&1) || out="${out:-redis-cli 执行失败}"
  case "$out" in
    maxclients*) ;;
    *) die "${h}:${p} 上 CONFIG 命令用不了（$(printf '%s' "$out" | head -n 1)）——多半是「禁用的命令」里写了 CONFIG。那样没法在线改密码。一个都没有改" ;;
  esac
done

# 二、逐个实例改，改完马上用新密码连一下
DONE=""   # 已经换成新密码的实例（下标）
revert() {
  local i h p left=""
  for i in $DONE; do
    h=${T_HOST[$i]}; p=${T_PORT[$i]}
    if set_pw "$h" "$p" new "$OLD" || set_pw "$h" "$p" conf "$OLD"; then :; else left="$left ${h}:${p}"; fi
  done
  if [ -z "$left" ]; then
    err "已经改了的实例都改回了原来的密码：现在所有实例还是原来的密码，Qimen 里保存的也没有变"
  else
    err "这几个实例没能改回去，运行中的密码现在是这次的新密码（Qimen 没有保存它）：${left}。它们的 redis.conf 里还是原来的密码——把这几个实例重启一下（「滚动重启」，或者在那台主机上 docker restart <容器>）就回到原来的密码"
  fi
}
for i in "${!T_HOST[@]}"; do
  h=${T_HOST[$i]}; p=${T_PORT[$i]}
  if ! set_pw "$h" "$p" conf "$NEW_PASSWORD"; then
    err "${h}:${p} 改密码失败：${SET_SAID:-没有回应}"
    DONE="$DONE $i"   # 可能只改了一半（masterauth 改了、requirepass 没改）：也一起改回去
    revert
    exit 1
  fi
  DONE="$DONE $i"
  if ! ping_new "$h" "$p"; then
    err "${h}:${p} 改完之后用新密码连不上"
    revert
    exit 1
  fi
done

if [ "$SA" = 1 ]; then
  ok "Redis 的密码已改：${T_HOST[0]}:${T_PORT[0]} 已经在用新密码（没有重启），并用新密码连通过"
else
  ok "Redis 的密码已改：${total} 个实例都已经在用新密码（没有重启；主从之间的密码一起换了），并逐个用新密码连通过"
fi
info "接下来把各主机 redis.conf 里的密码也换成新的（不换的话实例重启后会回到原来的密码）。已经连着的客户端不受影响；新连接要用新密码——在部署页面上点「复制」取"
