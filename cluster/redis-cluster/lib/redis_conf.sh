# shellcheck shell=bash
# 渲染 redis.conf。内存、IO 线程按"主机资源 ÷ 该主机实例数"自动计算，避免同机实例互相抢资源。

hostinfo_get() { # hostinfo_get <主机> <键>，数据由 precheck 采集
  local f="$OUTPUT_DIR/hostinfo/$1"
  [[ -f "$f" ]] || die "缺少 $1 的主机信息，请先执行 precheck/install"
  sed -n "s/^$2=//p" "$f"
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
