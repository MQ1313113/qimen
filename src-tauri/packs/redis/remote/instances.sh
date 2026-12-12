#!/usr/bin/env bash
# 在每台主机上以 root 执行：拉镜像；为这台主机上的每个实例生成 redis.conf、下发、启动容器，并等它们就绪。可重复执行：
# 容器在运行就不动它（配置有变化时提示要滚动重启），停着的启动，没有的新建。
# 用法：instances.sh [up|conf]   conf = 只更新 redis.conf，不碰容器（「更新配置」用）；conf passwd = 同上，是「修改账号密码」叫的（只是话不一样）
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

# ---- TLS（客户端加密接入）：用户自己提供证书。选了证书 = 每个实例另开一个加密端口，原来的端口照常用 ----
# 加密端口 = TLS 起始端口 +（实例端口 − 起始端口）。集群内部通信、复制、本包的管理脚本都还走原来的端口，不受影响。
: "${TLS_CERT:=}" "${TLS_KEY:=}" "${TLS_CA:=}" "${TLS_VERIFY_PEER:=false}" "${TLS_BASE_PORT:=8000}"
TLS_ON=0
if [ -n "$TLS_CERT" ]; then TLS_ON=1; fi
tls_port_of() {
  local p=$1
  [ "$p" -ge "$BASE_PORT" ] || die "实例端口 ${p} 比起始端口 ${BASE_PORT} 还小（装好之后改过起始端口？），算不出它的加密端口"
  echo $((TLS_BASE_PORT + p - BASE_PORT))
}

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

# ---- 内存、IO 线程、redis.conf（以下函数原样取自 cluster/redis-cluster/lib/redis_conf.sh、lib/common.sh）----
: "${MAXMEMORY_PER_NODE:=}" "${MEM_RATIO:=0.6}" "${MEM_LIMIT_FACTOR:=1.5}" "${MAXMEMORY_POLICY:=allkeys-lru}"
: "${PERSISTENCE:=both}" "${IO_THREADS:=}" "${MAXCLIENTS:=50000}" "${DISABLE_COMMANDS=FLUSHALL FLUSHDB KEYS}"
# 原来由预检采集后存在控制机上；现在直接读本机（QIMEN_ASSUME_* 只给离线测试用，部署时不会设置）
hostinfo_get() {
  case $2 in
    MEM_KB) if [ -n "${QIMEN_ASSUME_MEM_MB:-}" ]; then echo $((QIMEN_ASSUME_MEM_MB * 1024)); else awk '/^MemTotal:/{print $2}' /proc/meminfo; fi ;;
    NPROC) if [ -n "${QIMEN_ASSUME_CPU:-}" ]; then echo "$QIMEN_ASSUME_CPU"; else nproc; fi ;;
  esac
}

# 单位换算：4gb / 4096mb / 4g / 4096m -> MB
to_mb() {
  local v; v=$(printf '%s' "$1" | tr 'A-Z' 'a-z')
  case "$v" in
    *gb|*g) v=${v%b}; echo $(( ${v%g} * 1024 ));;
    *mb|*m) v=${v%b}; echo $(( ${v%m} ));;
    *) die "无法识别的内存大小: $1（示例 4gb / 512mb）";;
  esac
}

# 单实例 maxmemory（MB）
node_maxmemory_mb() {
  local h=$1 n mem_kb
  if [[ -n "$MAXMEMORY_PER_NODE" ]]; then to_mb "$MAXMEMORY_PER_NODE"; return; fi
  n=$(_count "$h")
  mem_kb=$(hostinfo_get "$h" MEM_KB)
  # 主机内存 × MEM_RATIO ÷ 实例数；剩余内存留给 fork 写时复制、复制缓冲区和系统
  awk -v kb="$mem_kb" -v r="$MEM_RATIO" -v n="$n" 'BEGIN{ printf "%d", kb / 1024 * r / n }'
}

node_io_threads() {
  local h=$1 n cpu per t
  if [[ -n "$IO_THREADS" ]]; then echo "$IO_THREADS"; return; fi
  n=$(_count "$h")
  cpu=$(hostinfo_get "$h" NPROC)
  per=$((cpu / n))
  # 每实例分到的核数 < 4 时多线程收益很小，反而增加上下文切换
  if (( per < 4 )); then t=1; else t=$((per / 2)); (( t > 8 )) && t=8; fi
  echo "$t"
}

# render_conf <主机> <端口> <输出文件>
render_conf() {
  local h=$1 p=$2 out=$3 tpl c mm io save aof rename="" cmd
  tpl="$ROOT_DIR/templates/redis.conf.tpl"
  mm=$(node_maxmemory_mb "$h")
  mm=$(mem_capped_mm "$mm")
  [[ $mm -ge 64 ]] || die "$h:$p 计算出的 maxmemory 只有 ${mm}MB，主机内存不足或实例过多（或者「内存上限（MB）」给得太小：至少要 100 左右）"
  io=$(node_io_threads "$h")

  case "$PERSISTENCE" in
    aof)  aof=yes; save='save ""';;
    rdb)  aof=no;  save='save 3600 1 300 100 60 10000';;
    both) aof=yes; save='save 3600 1 300 100';;
    none) aof=no;  save='save ""';;
  esac
  for cmd in $DISABLE_COMMANDS; do rename+="rename-command $cmd \"\""$'\n'; done

  c=$(<"$tpl")
  c=${c//\{\{CLUSTER_NAME\}\}/$CLUSTER_NAME}
  c=${c//\{\{HOST\}\}/$h}
  c=${c//\{\{PORT\}\}/$p}
  c=${c//\{\{BUS_PORT\}\}/$((p + 10000))}
  c=${c//\{\{PASSWORD\}\}/$REDIS_PASSWORD}
  c=${c//\{\{RENAME_COMMANDS\}\}/$rename}
  c=${c//\{\{IO_THREADS\}\}/$io}
  c=${c//\{\{MAXCLIENTS\}\}/$MAXCLIENTS}
  c=${c//\{\{MAXMEMORY_MB\}\}/$mm}
  c=${c//\{\{MAXMEMORY_POLICY\}\}/$MAXMEMORY_POLICY}
  c=${c//\{\{SAVE_RULES\}\}/$save}
  c=${c//\{\{APPENDONLY\}\}/$aof}
  ( umask 077; printf '%s\n' "$c" >"$out" )
}

# 容器内存上限（MB），0 表示不限制
node_mem_limit_mb() {
  local mm=$1
  awk -v m="$mm" -v f="$MEM_LIMIT_FACTOR" 'BEGIN{ printf "%d", m * f }'
}

# ---- 「内存上限（MB）」MEM_LIMIT_MB：每个实例最多用多少内存（Qimen 新加的，不是原脚本里的）----
# 没填或 0 = 和原来完全一样。大于 0 且没有单独填「单实例内存上限」时：
#   容器的硬上限不超过它；maxmemory 不超过「它 ÷ 容器内存上限系数」（系数不到 1.1 时按 1.5），
#   留出来的给 fork 写时复制、复制缓冲区和连接。
# 单独填了「单实例内存上限」（MAXMEMORY_PER_NODE）的以那个为准——那是用户明确给的数。
: "${MEM_LIMIT_MB:=}"
case "$MEM_LIMIT_MB" in *[!0-9]*) die "「内存上限（MB）」要填数字" ;; esac
mem_cap_on() { [ -n "$MEM_LIMIT_MB" ] && [ "$MEM_LIMIT_MB" -gt 0 ] && [ -z "$MAXMEMORY_PER_NODE" ]; }
mem_capped_mm() {
  local mm=$1 cap
  if ! mem_cap_on; then echo "$mm"; return 0; fi
  cap=$(awk -v l="$MEM_LIMIT_MB" -v f="$MEM_LIMIT_FACTOR" 'BEGIN{ if (f < 1.1) f = 1.5; printf "%d", l / f }')
  if [ "$mm" -gt "$cap" ]; then echo "$cap"; else echo "$mm"; fi
}
mem_capped_limit() {
  local lim=$1
  if ! mem_cap_on; then echo "$lim"; return 0; fi
  if [ "$lim" -le 0 ] || [ "$lim" -gt "$MEM_LIMIT_MB" ]; then echo "$MEM_LIMIT_MB"; else echo "$lim"; fi
}
# 容器现在的内存上限（MB）：0 = 没有上限；查不出来输出空
container_limit_mb() {
  local out
  out=$(docker inspect -f '{{.HostConfig.Memory}}' "$1" 2>/dev/null) || { echo ""; return 0; }
  out=$(printf '%s' "$out" | tr -d '[:space:]')
  case "$out" in '' | *[!0-9]*) echo "" ;; *) echo $((out / 1048576)) ;; esac
}

# redis.conf 模板（原 templates/redis.conf.tpl，只改了开头两行注释里的工具名）
ROOT_DIR=$(mktemp -d)
trap 'rm -rf "$ROOT_DIR"' EXIT
mkdir -p "$ROOT_DIR/templates"
cat >"$ROOT_DIR/templates/redis.conf.tpl" <<'QIMEN_TPL_EOF'
# 由 Qimen 自动生成：{{CLUSTER_NAME}} {{HOST}}:{{PORT}}
# 修改请改部署参数后重新执行「安装」，再执行「滚动重启」生效

# ---------------- 网络 ----------------
bind {{HOST}} 127.0.0.1
port {{PORT}}
protected-mode yes
tcp-backlog 65535
tcp-keepalive 300
timeout 0
maxclients {{MAXCLIENTS}}

# ---------------- 集群 ----------------
cluster-enabled yes
cluster-config-file nodes.conf
cluster-node-timeout 5000
cluster-announce-ip {{HOST}}
cluster-port {{BUS_PORT}}
# 部分槽位不可用时，其余槽位继续提供服务
cluster-require-full-coverage no
cluster-allow-reads-when-down no
cluster-replica-validity-factor 10
cluster-migration-barrier 1
cluster-allow-replica-migration yes

# ---------------- 认证与安全 ----------------
requirepass "{{PASSWORD}}"
masterauth "{{PASSWORD}}"
{{RENAME_COMMANDS}}

# ---------------- 线程 / 性能 ----------------
io-threads {{IO_THREADS}}
io-threads-do-reads yes
hz 10
dynamic-hz yes
jemalloc-bg-thread yes

# ---------------- 内存 ----------------
maxmemory {{MAXMEMORY_MB}}mb
maxmemory-policy {{MAXMEMORY_POLICY}}
maxmemory-samples 10
lazyfree-lazy-eviction yes
lazyfree-lazy-expire yes
lazyfree-lazy-server-del yes
lazyfree-lazy-user-del yes
lazyfree-lazy-user-flush yes
replica-lazy-flush yes
activedefrag yes
active-defrag-ignore-bytes 200mb
active-defrag-threshold-lower 20
active-defrag-cycle-min 1
active-defrag-cycle-max 25

# ---------------- 持久化 ----------------
dir /data
dbfilename dump.rdb
{{SAVE_RULES}}
stop-writes-on-bgsave-error yes
rdbcompression yes
rdbchecksum yes
appendonly {{APPENDONLY}}
appendfilename "appendonly.aof"
appenddirname "appendonlydir"
appendfsync everysec
no-appendfsync-on-rewrite yes
auto-aof-rewrite-percentage 100
auto-aof-rewrite-min-size 1gb
aof-use-rdb-preamble yes
aof-load-truncated yes

# ---------------- 复制 ----------------
replica-read-only yes
replica-serve-stale-data yes
repl-diskless-sync yes
repl-diskless-sync-delay 5
repl-backlog-size 256mb
repl-backlog-ttl 3600
repl-timeout 60
repl-ping-replica-period 10
client-output-buffer-limit normal 0 0 0
client-output-buffer-limit replica 512mb 128mb 60
client-output-buffer-limit pubsub 32mb 8mb 60

# ---------------- 观测 ----------------
loglevel notice
logfile ""
slowlog-log-slower-than 10000
slowlog-max-len 1024
latency-monitor-threshold 100
QIMEN_TPL_EOF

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

require_topology
# 这里不用 ${变量:?}：前面已经挂了退出时清理临时目录的钩子，bash 3.2 下那种写法失败时退出码会变成 0
[ -n "${REDIS_IMAGE:-}" ] || die "没有 Redis 镜像参数（REDIS_IMAGE）"
[ -n "${REDIS_PASSWORD:-}" ] || die "没有 Redis 密码参数（REDIS_PASSWORD）"
: "${TZ_NAME:=Asia/Shanghai}"
# 单机版：去掉配置里 Cluster 的那一段（cluster-enabled 不写就是关）。文件权限保持只有 root 可读
finish_conf() {
  if [ "$SA" != 1 ]; then return 0; fi
  ( umask 077; grep -v '^cluster-' "$1" >"$1.sa" ) || die "生成单机版配置失败：$1"
  mv -f "$1.sa" "$1"
}

# tls_conf <redis.conf> <实例端口>：选了证书时在配置末尾加上 TLS 的几行；没选就什么都不加
tls_conf() {
  [ "$TLS_ON" = 1 ] || return 0
  local f=$1 tp auth=no
  tp=$(tls_port_of "$2")
  if is_yes "$TLS_VERIFY_PEER"; then auth=yes; fi
  ( umask 077
    {
      echo
      echo "# ---------------- TLS（客户端加密接入） ----------------"
      echo "# 另开一个加密端口；上面的 port 照常用（集群内部通信、复制都还走它）"
      echo "tls-port $tp"
      echo "tls-cert-file /usr/local/etc/redis/tls/node.crt"
      echo "tls-key-file /usr/local/etc/redis/tls/node.key"
      if [ -n "$TLS_CA" ]; then echo "tls-ca-cert-file /usr/local/etc/redis/tls/ca.crt"; fi
      echo "tls-auth-clients $auth"
      echo 'tls-protocols "TLSv1.2 TLSv1.3"'
    } >>"$f" ) || die "写 TLS 配置失败：$f"
}
# tls_files <实例的 conf 目录>：把用户的文件按固定名字放进去（没选证书时把以前放的清掉）
tls_files() {
  local dest=$1/tls src="$DATA_DIR/.certs"
  if [ "$TLS_ON" != 1 ]; then rm -rf "$dest"; return 0; fi
  rm -rf "$dest.tmp"
  mkdir -p "$dest.tmp"
  ( umask 077
    cat "$src/cert/$TLS_CERT" >"$dest.tmp/node.crt"
    cat "$src/key/$TLS_KEY" >"$dest.tmp/node.key"
    if [ -n "$TLS_CA" ]; then cat "$src/ca/$TLS_CA" >"$dest.tmp/ca.crt"; fi ) || die "放证书失败：$dest"
  chown -R "$REDIS_UID:$REDIS_UID" "$dest.tmp"
  chmod 700 "$dest.tmp"
  # 证书换过了（redis.conf 可能一个字都没变）：也要重启才生效
  if [ -d "$dest" ] && ! { cmp -s "$dest/node.crt" "$dest.tmp/node.crt" && cmp -s "$dest/node.key" "$dest.tmp/node.key"; }; then
    echo "${dest%/conf/tls}：证书换成新的了，执行「滚动重启」生效"
  fi
  rm -rf "$dest"
  mv "$dest.tmp" "$dest"
}

mode=${1:-up}
case "$mode" in up|conf) ;; *) die "instances.sh：只认 up / conf" ;; esac
h=$QIMEN_NODE_HOST
ports=$(host_ports "$h")
if [ -z "$ports" ]; then echo "这台主机上没有分到实例"; exit 0; fi
_sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

# QIMEN_RENDER_ONLY=<目录>：只把各实例的 redis.conf 生成到那个目录就结束（离线比对测试用，部署时不会设置）
if [ -n "${QIMEN_RENDER_ONLY:-}" ]; then
  mkdir -p "$QIMEN_RENDER_ONLY"
  for p in $ports; do
    render_conf "$h" "$p" "$QIMEN_RENDER_ONLY/${h}_${p}.conf"
    finish_conf "$QIMEN_RENDER_ONLY/${h}_${p}.conf"
    tls_conf "$QIMEN_RENDER_ONLY/${h}_${p}.conf" "$p"
  done
  exit 0
fi

# ---- TLS：动任何东西之前先看清楚 ----
if [ "$TLS_ON" = 1 ]; then
  [ -n "$TLS_KEY" ] || die "选了 TLS 证书却没有选私钥：两样要一起选"
  if is_yes "$TLS_VERIFY_PEER" && [ -z "$TLS_CA" ]; then die "打开了「要求客户端证书」，就必须选 CA 证书"; fi
  case "$TLS_BASE_PORT" in '' | *[!0-9]*) die "TLS 起始端口要填数字" ;; esac
  { [ -s "$DATA_DIR/.certs/cert/$TLS_CERT" ] && [ -s "$DATA_DIR/.certs/key/$TLS_KEY" ]; } || die "这台主机上找不到传上来的证书或私钥（$DATA_DIR/.certs）"
  if [ -n "$TLS_CA" ] && [ ! -s "$DATA_DIR/.certs/ca/$TLS_CA" ]; then die "这台主机上找不到传上来的 CA 证书（$DATA_DIR/.certs/ca）"; fi
  # 加密端口不能和这台主机上任何实例的端口、集群总线端口（端口 + 10000）撞
  for p in $ports; do
    tp=$(tls_port_of "$p")
    [ "$tp" -le 65535 ] || die "实例 ${p} 的加密端口算出来是 ${tp}，超出范围了：把「TLS 起始端口」调小"
    for q in $ports; do
      if [ "$tp" = "$q" ] || [ "$tp" = "$((q + 10000))" ]; then die "实例 ${p} 的加密端口 ${tp} 和实例 ${q} 的端口（或它的集群总线端口）撞了：换一个「TLS 起始端口」"; fi
    done
  done
  # Cluster 模式下「明文端口和加密端口并存」要 Redis 7.2 以上：更早的版本会把加密客户端引到明文端口上去
  if [ "$SA" != 1 ]; then
    ver=${REDIS_IMAGE##*:}
    case "$ver" in
      [0-9]*.[0-9]*)
        maj=${ver%%.*}; rest=${ver#*.}; min=${rest%%[!0-9]*}
        if [ "$maj" -lt 7 ] || { [ "$maj" -eq 7 ] && [ "${min:-0}" -lt 2 ]; }; then
          die "镜像 ${REDIS_IMAGE} 是 Redis ${maj}.${min:-0}：Cluster 模式下同时开明文和加密两个端口要 7.2 以上（更早的版本会把加密客户端引到明文端口）。请换新一点的镜像，或者不开 TLS"
        fi ;;
      *) echo "[WARN] 从镜像名 ${REDIS_IMAGE} 看不出 Redis 的版本：Cluster 模式下开 TLS 要 7.2 以上，请自己确认" ;;
    esac
  fi
elif [ -n "$TLS_KEY" ] || [ -n "$TLS_CA" ]; then
  die "选了私钥或 CA 证书，却没有选 TLS 证书"
fi

if [ "$mode" = up ] && ! docker image inspect "$REDIS_IMAGE" >/dev/null 2>&1; then
  if [ -n "${IMAGE_TAR:-}" ]; then
    # 选了离线镜像包：前一步已经把它传到 <数据目录>/.images 下，从它导入，不联网
    case "$IMAGE_TAR" in */* | .* | -*) die "离线镜像包的文件名不对：${IMAGE_TAR}" ;; esac
    tar_file="$DATA_DIR/.images/$IMAGE_TAR"
    [ -f "$tar_file" ] || die "离线镜像包没有传到这台主机：${tar_file}"
    echo "从离线镜像包导入 ${IMAGE_TAR} ..."
    docker load -i "$tar_file" >/dev/null || die "导入离线镜像包失败：${tar_file}"
    docker image inspect "$REDIS_IMAGE" >/dev/null 2>&1 || die "离线镜像包里没有镜像 ${REDIS_IMAGE}：包里的镜像名要和「Redis 镜像」参数一致"
  else
    echo "拉取镜像 $REDIS_IMAGE ..."
    docker pull -q "$REDIS_IMAGE" || die "拉取镜像 ${REDIS_IMAGE} 失败（上面是 Docker 的原话）。这台服务器连不上镜像仓库的话，有两个办法：① 到「服务器准备」里点「安装 Docker」，在「镜像加速地址」里填一个这台服务器连得上的加速站，再回来点「安装」；② 在能上网的机器上把这个镜像导出成一个文件（docker pull ${REDIS_IMAGE} && docker save -o redis.tar ${REDIS_IMAGE}），在这套部署的「离线镜像包」里选上它"
  fi
fi

for p in $ports; do
  name=$(cname "$p"); d="$DATA_DIR/$p"
  mkdir -p "$d/conf" "$d/data"
  # 先生成到同目录的临时文件（只有 root 可读），设好权限和属主再改名换上去
  tmpf="$d/conf/redis.conf.tmp"
  render_conf "$h" "$p" "$tmpf"
  finish_conf "$tmpf"
  tls_conf "$tmpf" "$p"
  mm=$(sed -n 's/^maxmemory \([0-9]*\)mb$/\1/p' "$tmpf")
  lim=$(node_mem_limit_mb "$mm")
  lim=$(mem_capped_limit "$lim")
  if [ ! -f "$d/conf/redis.conf" ]; then changed=new
  elif [ "$(_sha256 "$d/conf/redis.conf")" = "$(_sha256 "$tmpf")" ]; then changed=no
  else changed=yes; fi
  chmod 600 "$tmpf"; chown "$REDIS_UID:$REDIS_UID" "$tmpf"
  mv -f "$tmpf" "$d/conf/redis.conf"
  chown "$REDIS_UID:$REDIS_UID" "$d/data" "$d/conf"; chmod 700 "$d/data" "$d/conf"
  tls_files "$d/conf"

  if [ "$mode" = conf ]; then
    case $changed in
      new) echo "$p: 已生成 redis.conf（实例还没有创建，执行「安装」创建）" ;;
      yes)
        if [ "${2:-}" = passwd ]; then echo "$p: redis.conf 里的密码已换成新的（运行中的实例上一步已经改好，不用重启；别的参数如果也改过，要「滚动重启」才生效）"
        else echo "$p: redis.conf 已更新，执行「滚动重启」生效"; fi ;;
      no)  echo "$p: redis.conf 没有变化" ;;
    esac
    continue
  fi

  mem_opts=""
  if [ "$lim" -gt 0 ]; then mem_opts="--memory ${lim}m --memory-swap ${lim}m"; fi
  # 容器在不在看退出码，不看输出：新版 Docker（用户的 29.x）查不到容器时会往标准输出打一个空行，
  # 原来的写法 $(… || echo absent) 拿到的是「空行 + absent」，下面哪一支都对不上——结果是悄悄什么都没建，
  # 等了 30 秒才报「未能就绪 / No such container」（2026-12-08 用户真机上踩到）
  if out=$(docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null); then
    state=$(printf '%s' "$out" | tr -d '[:space:]')
  else
    state=absent
  fi
  case $state in
    true)
      if [ "$changed" = yes ]; then echo "$p: 运行中，配置已更新，执行「滚动重启」生效"; else echo "$p: 运行中"; fi
      # 已经在运行的实例不为了换内存上限去重建它：只说一声，滚动重启时换上
      cur=$(container_limit_mb "$name")
      if [ -n "$cur" ] && [ "$lim" -gt 0 ] && [ "$cur" != "$lim" ]; then
        if [ "$cur" = 0 ]; then echo "$p: 容器现在没有内存上限，按参数应该是 ${lim}MB：执行「滚动重启」时换上"
        else echo "$p: 容器现在的内存上限是 ${cur}MB，按参数应该是 ${lim}MB：执行「滚动重启」时换上"; fi
      fi ;;
    false)
      docker start "$name" >/dev/null; echo "$p: 已启动（已存在的容器）" ;;
    absent)
      # shellcheck disable=SC2086
      docker run -d --name "$name" --network host --restart unless-stopped \
        --ulimit nofile=100000:100000 $mem_opts \
        --log-opt max-size=100m --log-opt max-file=5 \
        -e TZ="$TZ_NAME" \
        --label redis-cluster="$CLUSTER_NAME" --label redis-port="$p" \
        -v "$d/conf:/usr/local/etc/redis:ro" -v "$d/data:/data" \
        "$REDIS_IMAGE" redis-server /usr/local/etc/redis/redis.conf >/dev/null \
        || die "${p}: 容器 ${name} 没能创建（上面是 Docker 的原话）"
      docker inspect "$name" >/dev/null 2>&1 || die "${p}: docker run 没有报错，但容器 ${name} 不存在"
      echo "$p: 已创建并启动（maxmemory ${mm}MB，容器内存上限 ${lim}MB）" ;;
    *) die "${p}: 看不懂容器 ${name} 现在的状态（docker inspect 返回「${state}」），没有动" ;;
  esac
done

if [ "$mode" = conf ]; then exit 0; fi

for p in $ports; do
  LOCAL_PORT=$p
  if ! wait_ping "$h" "$p" 30; then
    if ! docker inspect "$(cname "$p")" >/dev/null 2>&1; then
      echo "${p}: 容器 $(cname "$p") 不存在（没有创建出来），所以连不上"
      exit 1
    fi
    echo "$p 未能在 30 秒内就绪，最近日志："
    docker logs --tail 30 "$(cname "$p")" 2>&1 || true
    exit 1
  fi
done
echo "全部实例就绪: $ports"
