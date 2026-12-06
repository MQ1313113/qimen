#!/usr/bin/env bash
# 离线比对：Redis 包在节点上做的拓扑规划和 redis.conf 生成（src-tauri/packs/redis/remote/plan.sh、instances.sh），
# 和原来控制机上的结果（cluster/redis-cluster 的 lib/topology.sh、lib/redis_conf.sh）对同一份配置必须一致：
# 拓扑文件逐字节相同，每个实例的 redis.conf 除开头两行注释里的工具名外逐字节相同。扩容（只追加）也比。
# 不连任何主机。
#
# 用法：/bin/bash cluster/tests/pack-redis-render.sh
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OLD_SRC="$ROOT/cluster/redis-cluster"
PACK=${QIMEN_TEST_PACK:-"$ROOT/src-tauri/packs/redis"}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/qimen-redis-pack.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

mkdir -p "$TMP/bin"
printf '#!/bin/bash\nexit 0\n' >"$TMP/bin/chown"; chmod +x "$TMP/bin/chown"

# 场景的参数（每个场景开头重新设置）
defaults() {
  CLUSTER_NAME=redis-cluster MASTERS=3 REPLICAS_PER_MASTER=1 BASE_PORT=7000 REDIS_PASSWORD=Redis_Pass_1234567
  DISABLE_COMMANDS="FLUSHALL FLUSHDB KEYS" MAXMEMORY_PER_NODE="" MEM_RATIO=0.6 MEM_LIMIT_FACTOR=1.5 MAXMEMORY_POLICY=allkeys-lru
  PERSISTENCE=both IO_THREADS="" MAXCLIENTS=50000 FORCE=0
}
VARS="CLUSTER_NAME MASTERS REPLICAS_PER_MASTER BASE_PORT REDIS_PASSWORD DISABLE_COMMANDS MAXMEMORY_PER_NODE MEM_RATIO MEM_LIMIT_FACTOR MAXMEMORY_POLICY PERSISTENCE IO_THREADS MAXCLIENTS"

# old_run <工作目录> <主机表>：用原来的函数规划（或补齐）拓扑并生成每个实例的 redis.conf
# 主机表每行「地址 核数 内存MB」
old_run() {
  local work=$1 table=$2
  (
    set -euo pipefail
    ROOT_DIR=$OLD_SRC; OUTPUT_DIR="$work/old"; mkdir -p "$OUTPUT_DIR/hostinfo" "$OUTPUT_DIR/conf"
    HOSTS=()
    while read -r h cpu mem; do
      [ -n "${h:-}" ] || continue
      HOSTS[${#HOSTS[@]}]=$h
      printf 'MEM_KB=%s\nNPROC=%s\n' "$((mem * 1024))" "$cpu" >"$OUTPUT_DIR/hostinfo/$h"
    done <<EOF
$table
EOF
    . "$OLD_SRC/lib/common.sh"; . "$OLD_SRC/lib/topology.sh"; . "$OLD_SRC/lib/redis_conf.sh"
    topo_prepare
    for i in "${!T_HOST[@]}"; do
      render_conf "${T_HOST[$i]}" "${T_PORT[$i]}" "$OUTPUT_DIR/conf/${T_HOST[$i]}_${T_PORT[$i]}.conf"
    done
  ) >"$work/old.log" 2>&1
}

# new_run <工作目录> <主机表>：按引擎的做法走一遍——每台读已有拓扑 → 每台规划并保存 → 每台生成 redis.conf
new_run() {
  local work=$1 table=$2 nodes collect="" h cpu mem v
  nodes=$(printf '%s\n' "$table" | awk 'NF { print $1, 22, "redis" }')
  local allow=false; [ "$FORCE" = 1 ] && allow=true
  while read -r h cpu mem; do
    [ -n "${h:-}" ] || continue
    v=$(DATA_DIR="$work/new/$h" bash "$PACK/remote/topo-read.sh" </dev/null) || { echo "topo-read 失败：$h" >>"$work/new.log"; return 1; }
    collect="$collect$h $v
"
  done <<EOF
$table
EOF
  while read -r h cpu mem; do
    [ -n "${h:-}" ] || continue
    ( for k in $VARS; do export "$k"; done
      export ALLOW_NON_HA=$allow DATA_DIR="$work/new/$h" QIMEN_NODES="$nodes" QIMEN_NODE_HOST="$h" QIMEN_COLLECT_TOPO="$collect"
      export QIMEN_ASSUME_CPU="$cpu" QIMEN_ASSUME_MEM_MB="$mem" REDIS_IMAGE=redis:7.4 PATH="$TMP/bin:$PATH"
      bash "$PACK/remote/plan.sh" </dev/null >"$work/plan-$h.log" 2>&1 || { echo "plan 失败：$h"; tail -3 "$work/plan-$h.log"; exit 1; }
      QIMEN_RENDER_ONLY="$work/new-conf" bash "$PACK/remote/instances.sh" </dev/null || { echo "生成配置失败：$h"; exit 1; }
    ) >>"$work/new.log" 2>&1 || return 1
  done <<EOF
$table
EOF
}

# 开头两行注释里的工具名和操作说明不同，不算差异
normalize() { for f in "$1"/*.conf; do LC_ALL=C sed -E '1,3{/^# (由 |修改请改)/d;}' "$f" >"$f.n" && mv "$f.n" "$f"; done; }

# compare <名称> <主机表>
compare() {
  local name=$1 table=$2 work="$TMP/$3" h
  echo "== ${name} =="
  mkdir -p "$work"
  if ! old_run "$work" "$table"; then bad "原来的规划没有跑成功：$(tail -3 "$work/old.log")"; return; fi
  rm -rf "$work/new-conf"
  if ! new_run "$work" "$table"; then bad "新的规划 / 生成失败：$(tail -4 "$work/new.log")"; return; fi
  local same=1 n=0
  for h in $(printf '%s\n' "$table" | awk 'NF { print $1 }'); do
    n=$((n + 1))
    cmp -s "$work/old/topology.txt" "$work/new/$h/topology.txt" || { same=0; bad "${h} 上保存的拓扑和原来的不一样"; diff "$work/old/topology.txt" "$work/new/$h/topology.txt" | head -8 | sed 's/^/        /'; }
  done
  [ "$same" = 1 ] && ok "${n} 台主机上保存的拓扑都和原来的逐字节一致（$(grep -vc '^#' "$work/old/topology.txt") 个实例）"
  rm -rf "$work/old-conf"; cp -R "$work/old/conf" "$work/old-conf"
  normalize "$work/old-conf"; normalize "$work/new-conf"
  if diff -r "$work/old-conf" "$work/new-conf" >"$work/diff.txt" 2>&1; then
    ok "每个实例的 redis.conf 一致（$(ls "$work/new-conf" | wc -l | tr -d ' ') 个）"
  else
    bad "redis.conf 不一致："; head -20 "$work/diff.txt" | sed 's/^/        /'
  fi
}

THREE="10.0.0.11 16 65536
10.0.0.12 16 65536
10.0.0.13 8 32768"

defaults
compare "3 台主机、3 主 3 从（各主机硬件不同）" "$THREE" a
grep -q '^maxmemory 19660mb$' "$TMP/a/new-conf/10.0.0.11_7000.conf" && grep -q '^maxmemory 9830mb$' "$TMP/a/new-conf/10.0.0.13_7000.conf" \
  && ok "内存上限按各自主机的内存算（64G 的 19660MB，32G 的 9830MB）" || bad "内存上限不是按本机内存算的"
grep -q '^requirepass "Redis_Pass_1234567"$' "$TMP/a/new-conf/10.0.0.11_7000.conf" && ok "密码写进了 redis.conf" || bad "redis.conf 里没有密码"

echo "   …接着扩容：加 2 台主机、分片数 3 → 5"
MASTERS=5
compare "扩容到 5 台主机、5 主 5 从（已有实例不动，只追加）" "$THREE
10.0.0.14 16 65536
10.0.0.15 16 65536" a
head -7 "$TMP/a/new/10.0.0.14/topology.txt" | tail -6 | cmp -s - <(printf '0 master 10.0.0.11 7000\n1 master 10.0.0.12 7000\n2 master 10.0.0.13 7000\n0 replica 10.0.0.12 7001\n1 replica 10.0.0.13 7001\n2 replica 10.0.0.11 7001\n') \
  && ok "新主机上的拓扑开头就是原来那 6 个实例" || bad "扩容后原有实例的位置变了"

defaults; MASTERS=4 REPLICAS_PER_MASTER=2 MAXMEMORY_PER_NODE=4gb PERSISTENCE=rdb IO_THREADS=4 DISABLE_COMMANDS="" MAXMEMORY_POLICY=noeviction BASE_PORT=6400 CLUSTER_NAME=cache_a
compare "4 台主机、4 主 8 从，手工指定内存 / 线程，只开 RDB，不禁用命令" "10.0.1.1 32 131072
10.0.1.2 32 131072
10.0.1.3 32 131072
10.0.1.4 32 131072" b

defaults; PERSISTENCE=none MEM_LIMIT_FACTOR=0
compare "6 台主机、每台一个实例，纯缓存不落盘" "10.0.2.1 4 8192
10.0.2.2 4 8192
10.0.2.3 4 8192
10.0.2.4 4 8192
10.0.2.5 4 8192
10.0.2.6 4 8192" c

defaults; FORCE=1 PERSISTENCE=aof
compare "只有 2 台主机（不满足高可用，明确允许后才规划）" "10.0.3.1 8 16384
10.0.3.2 8 16384" d

echo "== 不满足高可用时默认拒绝（新旧都拒绝） =="
defaults
if old_run "$TMP/e" "10.0.3.1 8 16384
10.0.3.2 8 16384" 2>/dev/null; then bad "原来的工具竟然接受了 2 台主机"; else ok "原来的工具拒绝"; fi
mkdir -p "$TMP/e"
if new_run "$TMP/e" "10.0.3.1 8 16384
10.0.3.2 8 16384"; then bad "新的规划竟然接受了 2 台主机"; else
  grep -q '拓扑不满足高可用要求' "$TMP/e/new.log" && [ ! -e "$TMP/e/new/10.0.3.1/topology.txt" ] && ok "新的规划也拒绝，而且没有保存拓扑" || bad "拒绝的方式不对：$(tail -3 "$TMP/e/new.log")"
fi

echo
if [ "$failn" -eq 0 ]; then
  echo "全部通过：${pass} 项"
  exit 0
fi
echo "失败 ${failn} 项" >&2
exit 1
