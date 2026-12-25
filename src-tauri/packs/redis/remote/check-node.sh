#!/usr/bin/env bash
# 在每台主机上以 root 执行：安装前的只读检查（系统、Docker、端口、磁盘、时间同步、内核参数）。
# 不做任何改动。有错误就以非 0 退出，整个安装一台都不会动。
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
  [[ $mm -ge 64 ]] || die "$h:$p 计算出的 maxmemory 只有 ${mm}MB，主机内存不足或实例过多"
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

require_topology
PORTS=$(host_ports "$QIMEN_NODE_HOST")
NAME_PREFIX=$CLUSTER_NAME

# ---- 这台机器可能不是新机器（可能正在被别的业务用着）：分清「这套部署自己的」和「别人放的东西」----
# 这套部署之前装过（重复安装 / 升级 / 改配置）的放行；别的程序、别的部署放的东西拦住，一台都不动。
docker_ok=0
if command -v docker >/dev/null 2>&1 && docker ps >/dev/null 2>&1; then docker_ok=1; fi
# 这套部署在这台主机上的容器名（名字是 <集群名>-<端口>）
ours_names=" "
for p in $PORTS; do ours_names="${ours_names}${NAME_PREFIX}-${p} "; done
# 正在运行的、属于这套部署的容器 ID（和 /proc/<pid>/cgroup 里的对得上）
ours_ids=" "; ours_running=0
# 一个容器是不是这套部署的：带着 redis-cluster=<集群名> 的标签（instances.sh 起的容器都带）
is_ours() {
  local d
  d=$(docker inspect -f '{{index .Config.Labels "redis-cluster"}}' "$1" 2>/dev/null) || return 1
  d=$(printf '%s' "$d" | tr -d '[:space:]')
  [ "$d" = "$CLUSTER_NAME" ]
}
# 端口上是谁在听：空 = 没人听；ours = 这套部署的容器；看不清 = 有人听但看不到是哪个进程；别的 = 占用者
listen_owner() { # $1 = 端口
  local out pids pid cid pn cname name="" all_ours=1
  out=$(ss -ltnp "sport = :$1" 2>/dev/null | awk -v p=":$1" '$1 ~ /^LISTEN/ && $4 ~ p"$" { print }') || out=""
  [ -n "$out" ] || out=$(ss -ltnp 2>/dev/null | awk -v p=":$1" '$1 ~ /^LISTEN/ && $4 ~ p"$" { print }') || out=""
  [ -n "$out" ] || return 0
  pids=$(printf '%s\n' "$out" | grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -u) || pids=""
  if [ -z "$pids" ]; then echo "看不清"; return 0; fi
  for pid in $pids; do
    pn=$(printf '%s\n' "$out" | grep -o "(\"[^\"]*\",pid=${pid}," | head -n 1 | sed 's/^("//; s/",pid=.*//') || pn=""
    cid=$(grep -oE '[0-9a-f]{64}' "/proc/${pid}/cgroup" 2>/dev/null | head -n 1) || cid=""
    if [ -n "$cid" ]; then
      case "$ours_ids" in *" $cid "*) continue ;; esac
      cname=""
      if [ "$docker_ok" = 1 ]; then cname=$(docker ps --no-trunc --format '{{.ID}} {{.Names}}' 2>/dev/null | awk -v id="$cid" '$1 == id { print $2; exit }') || cname=""; fi
      if [ -n "$cname" ]; then name="${name:+$name }容器 ${cname}"; else name="${name:+$name }容器 ${cid:0:12}"; fi
      all_ours=0; continue
    fi
    [ -n "$pn" ] || pn="进程 ${pid}"
    name="${name:+$name }${pn}"; all_ours=0
  done
  if [ "$all_ours" = 1 ]; then echo "ours"; else echo "$name"; fi
}

# 采集（原样取自 cluster/redis-cluster/lib/precheck.sh）
collect_info() {
echo "MEM_KB=$(awk '/^MemTotal:/{print $2}' /proc/meminfo)"
echo "NPROC=$(nproc)"
. /etc/os-release; echo "OS=${PRETTY_NAME:-$ID}"
echo "KERNEL=$(uname -r)"
if command -v docker >/dev/null 2>&1; then
  v=$(docker version --format '{{.Server.Version}}' 2>/dev/null || true)
  echo "DOCKER=${v:-down}"
else
  echo "DOCKER=none"
fi
if [ "$docker_ok" = 1 ]; then
  for p in $PORTS; do
    n="${NAME_PREFIX}-${p}"
    if docker inspect "$n" >/dev/null 2>&1; then
      if is_ours "$n"; then
        echo "NOTE=容器 ${n} 是这套部署之前起的：接着用"
        id=$(docker inspect -f '{{.Id}}' "$n" 2>/dev/null | tr -d '[:space:]') || id=""
        [ -n "$id" ] && ours_ids="${ours_ids}${id} "
        case "$(docker inspect -f '{{.State.Running}}' "$n" 2>/dev/null | tr -d '[:space:]')" in true) ours_running=$((ours_running + 1)) ;; esac
      else
        st=$(docker inspect -f '{{.State.Status}}' "$n" 2>/dev/null | tr -d '[:space:]') || st=""
        echo "ERR=这台机器上已经有一个叫 ${n} 的容器（${st:-状态未知}），不是这套部署创建的：会挡住安装。请先把它删掉（docker rm -f ${n}），或者换一台机器"
      fi
    fi
  done
  # 这台机器上别的容器：只提醒（端口被它们占着的话，下面会拦住）
  others=""
  while read -r n; do
    [ -n "$n" ] || continue
    case "$ours_names" in *" $n "*) ;; *) others="$others $n" ;; esac
  done <<EOF
$(docker ps --format '{{.Names}}' 2>/dev/null || true)
EOF
  [ -z "${others// /}" ] || echo "NOTE=这台机器上还有别的容器在运行：${others# }（不影响安装，只是提醒）"
fi
for p in $PORTS; do
  for q in $p $((p + 10000)); do
    who=$(listen_owner "$q")
    case "$who" in
      ""|ours) ;;
      看不清) if [ "$ours_running" -eq 0 ]; then echo "ERR=端口 $q 已被其他进程占用（看不到是哪个进程）"; fi ;;
      *) echo "ERR=端口 $q 已被其他进程占用（占用者：${who}）" ;;
    esac
  done
done
d=$DATA_DIR; while [ ! -d "$d" ]; do d=$(dirname "$d"); done
echo "DISK_AVAIL_KB=$(df -Pk "$d" | awk 'NR==2{print $4}')"
if command -v timedatectl >/dev/null 2>&1; then
  echo "NTP=$(timedatectl show -p NTPSynchronized --value 2>/dev/null || echo unknown)"
fi
echo "THP=$(sed -n 's/.*\[\(.*\)\].*/\1/p' /sys/kernel/mm/transparent_hugepage/enabled 2>/dev/null || true)"
echo "OVERCOMMIT=$(cat /proc/sys/vm/overcommit_memory)"
}
out=$(collect_info) || die "采集主机信息失败"
_get() { printf '%s\n' "$out" | sed -n "s/^$1=//p" | head -1; }
rc=0
echo "系统 $(_get OS) / 内核 $(_get KERNEL) / $(_get NPROC) 核 / 内存 $(( $(_get MEM_KB) / 1024 / 1024 ))GB / 实例 $(_count "$QIMEN_NODE_HOST") 个（端口 ${PORTS:-无}）"
if [ -z "$PORTS" ]; then echo "这台主机上没有分到实例"; exit 0; fi

while IFS= read -r v; do
  if [ -n "$v" ]; then echo "错误: $v"; rc=1; fi
done <<EOF
$(printf '%s\n' "$out" | sed -n 's/^ERR=//p')
EOF
while IFS= read -r v; do
  if [ -n "$v" ]; then echo "$v"; fi
done <<EOF
$(printf '%s\n' "$out" | sed -n 's/^NOTE=//p')
EOF

# 数据目录里有没有不是这套部署放的东西（目标机器可能不是新机器）：
# 这套部署自己的是 topology.txt、.certs 和按端口命名的实例目录（7000 / 7001 …）
if [ -d "$DATA_DIR" ]; then
  foreign=""
  while IFS= read -r e; do
    [ -n "$e" ] || continue
    case "$e" in
      topology.txt|.certs|lost+found) ;;
      *[!0-9]*) foreign="$foreign $e" ;;
    esac
  done <<EOF
$(ls -A "$DATA_DIR" 2>/dev/null || true)
EOF
  if [ -n "${foreign// /}" ]; then
    echo "错误: 数据目录 $DATA_DIR 里已经有别的东西（${foreign# }），不是这套部署放的。请换一个数据目录，或者先把里面的东西移走"
    rc=1
  fi
fi

case "$(_get DOCKER)" in
  none) if is_yes "${INSTALL_DOCKER:-true}"; then echo "提示: 未安装 Docker，安装时自动安装"
        else echo "错误: 未安装 Docker（可以在部署参数里打开「自动安装 Docker」）"; rc=1; fi ;;
  down) echo "错误: Docker 已安装但守护进程未运行"; rc=1 ;;
  *)    echo "Docker $(_get DOCKER)" ;;
esac

# 持久化开启时，每实例至少预留 3 倍 maxmemory 的磁盘（RDB + AOF 重写）
v=$(_get DISK_AVAIL_KB)
if [ "$PERSISTENCE" != none ] && [ -n "$v" ]; then
  n=$(( $(_count "$QIMEN_NODE_HOST") * $(node_maxmemory_mb "$QIMEN_NODE_HOST") * 3 * 1024 ))
  if (( v < n )); then echo "警告: $DATA_DIR 可用磁盘 $((v / 1024 / 1024))GB，建议至少 $((n / 1024 / 1024))GB"; fi
fi
if [ "$(_get NTP)" = no ]; then echo "警告: 时间未同步（建议启用 chronyd），影响故障排查"; fi
if [ "$(_get THP)" = always ]; then echo "提示: 透明大页为 always，安装时会关闭"; fi
if [ "$(_get OVERCOMMIT)" != 1 ]; then echo "提示: vm.overcommit_memory != 1，安装时会调整"; fi
[ $rc -eq 0 ] || die "这台主机的预检没有通过"
echo "预检通过"
