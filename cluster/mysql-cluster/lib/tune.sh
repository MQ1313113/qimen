#!/usr/bin/env bash
# 硬件探测 + my.cnf 参数自动计算。
# 也会被中控机上的 `deploy.sh render` 调用（可能是 macOS / bash 3.2），可用 FACT_* 变量覆盖探测结果。

detect_hw() {
  if [ -n "${FACT_MEM_MB:-}" ]; then
    HW_MEM_MB=$FACT_MEM_MB
  elif [ -r /proc/meminfo ]; then
    HW_MEM_MB=$(awk '/^MemTotal:/{print int($2 / 1024)}' /proc/meminfo)
  elif sysctl -n hw.memsize >/dev/null 2>&1; then
    HW_MEM_MB=$(($(sysctl -n hw.memsize) / 1024 / 1024))
  else
    HW_MEM_MB=8192
  fi
  HW_CPU=${FACT_CPU:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}
  if [ -n "${FACT_NUMA:-}" ]; then
    HW_NUMA=$FACT_NUMA
  else
    HW_NUMA=$(ls -d /sys/devices/system/node/node[0-9]* 2>/dev/null | wc -l | tr -d ' ')
  fi
  [ "$HW_NUMA" -ge 1 ] 2>/dev/null || HW_NUMA=1
  HW_DISK=${FACT_DISK:-${DISK_TYPE:-}}
  HW_DISK_DEV=""
  detect_disk "$DATA_ROOT"
  return 0
}

# 找到数据目录所在的物理盘，判断 nvme / ssd / hdd
detect_disk() {
  local p=$1 src rota
  while [ ! -e "$p" ] && [ "$p" != / ]; do p=$(dirname "$p"); done
  src=$(df -P "$p" 2>/dev/null | awk 'NR == 2 {print $1}')
  if [ -b "$src" ] && command -v lsblk >/dev/null 2>&1; then
    # -s 反向列出依赖链（分区 → 磁盘，LVM → 物理盘），取第一块 disk
    HW_DISK_DEV=$(lsblk -nrso NAME,TYPE "$src" 2>/dev/null | awk '$2 == "disk" {print $1; exit}')
  fi
  [ -n "$HW_DISK" ] && return 0
  HW_DISK=ssd
  [ -n "$HW_DISK_DEV" ] || return 0
  rota=$(cat "/sys/block/$HW_DISK_DEV/queue/rotational" 2>/dev/null || echo 0)
  case $HW_DISK_DEV in
    nvme*) HW_DISK=nvme ;;
    vd* | xvd*) HW_DISK=ssd ;; # 云盘 / virtio 盘普遍报告 rotational=1，按 SSD 处理
    *) if [ "$rota" = 1 ]; then HW_DISK=hdd; fi ;;
  esac
  return 0
}

# compute_tuning 本机实例数 本机是否有Router(0/1)
compute_tuning() {
  local ninst=${1:-1} has_router=${2:-0} reserve ratio bp chunk
  [ "$ninst" -ge 1 ] || ninst=1

  # ---- 每实例可用内存 / CPU ----
  if [ -n "${INSTANCE_MEM_MB:-}" ]; then
    T_INST_MEM=$INSTANCE_MEM_MB
  else
    reserve=$(clamp $((HW_MEM_MB / 10)) 512 4096)        # 给操作系统 / 页缓存 / 监控预留 10%（512MB-4GB）
    [ "$has_router" = 1 ] && reserve=$((reserve + 512))  # 同机 Router
    T_INST_MEM=$(((HW_MEM_MB - reserve) / ninst))
  fi
  T_INST_MEM=$(max "$T_INST_MEM" 512)
  T_CPU=$(max $((HW_CPU / ninst)) 1)

  # ---- Buffer Pool：小内存机器留更多给连接缓冲 ----
  if [ "$T_INST_MEM" -lt 4096 ]; then ratio=50
  elif [ "$T_INST_MEM" -lt 16384 ]; then ratio=65
  else ratio=75
  fi
  bp=$((T_INST_MEM * ratio / 100))
  T_BP_INST=$(clamp $((bp / 1024)) 1 16)  # 每个 pool 实例至少 1GB
  chunk=$((128 * T_BP_INST))              # innodb_buffer_pool_size 必须是 chunk_size × instances 的整数倍
  T_BP_MB=$(max $((bp / chunk * chunk)) 128)

  # redo 越大写入越平滑，崩溃恢复越慢；取 buffer pool 的 1/4，限制在 512MB-16GB
  T_REDO_MB=$(clamp $((T_BP_MB / 4)) 512 16384)
  if [ "$T_INST_MEM" -ge 8192 ]; then T_LOG_BUF_MB=64; else T_LOG_BUF_MB=32; fi

  # ---- 连接 ----
  # 每连接最坏约 8MB 会话缓冲，按每实例内存的 1/16 估算连接数，限制 300-8000
  T_MAX_CONN=${MAX_CONNECTIONS:-$(clamp $((T_INST_MEM / 16)) 300 8000)}
  T_THREAD_CACHE=$(clamp $((T_MAX_CONN / 8)) 64 1024)
  T_BACK_LOG=$(min "$T_MAX_CONN" 65535)
  T_TOC=$(clamp $((T_MAX_CONN * 2)) 2000 16000)
  T_TDC=$(max 2000 $((T_TOC / 2)))
  T_OPEN_FILES=$(max 65535 $((T_TOC * 2 + T_MAX_CONN + 1000)))
  if [ "$T_INST_MEM" -ge 16384 ]; then T_TMP_MB=64; else T_TMP_MB=32; fi

  # ---- IO ----
  case $HW_DISK in
    nvme) T_IO=10000 T_IO_MAX=20000 T_NEIGHBORS=0 ;;
    hdd) T_IO=400 T_IO_MAX=2000 T_NEIGHBORS=1 ;;
    *) T_IO=4000 T_IO_MAX=8000 T_NEIGHBORS=0 ;;
  esac
  T_IO_THREADS=$(clamp $((T_CPU / 2)) 4 16)
  if [ "$T_CPU" -ge 4 ]; then T_PURGE=4; else T_PURGE=2; fi

  # ---- 复制：并行回放线程 ----
  T_APPLIER=$(clamp "$T_CPU" 4 32)

  if [ "$HW_NUMA" -gt 1 ]; then T_NUMA=ON; else T_NUMA=OFF; fi
  return 0
}

# render_mycnf 端口 server_id report_host 本机实例数 本机是否有Router
render_mycnf() {
  local port=$1 sid=$2 rhost=$3 ninst=$4 has_router=$5
  local d="$DATA_ROOT/$port" tz_line=""
  detect_hw
  compute_tuning "$ninst" "$has_router"
  [ -n "$DEFAULT_TIME_ZONE" ] && tz_line="default_time_zone = '$DEFAULT_TIME_ZONE'"
  cat <<EOF
# =====================================================================
# MySQL $MYSQL_VERSION  实例 $rhost:$port —— 由 mysql-cluster/deploy.sh 生成
# 生成时间: $(date '+%F %T')
# 硬件: CPU ${HW_CPU} 核 / 内存 ${HW_MEM_MB} MB / 数据盘 ${HW_DISK}${HW_DISK_DEV:+ ($HW_DISK_DEV)} / NUMA 节点 ${HW_NUMA}
# 本机实例数 ${ninst}，本实例分配: 内存 ${T_INST_MEM} MB，CPU ${T_CPU} 核
# 组复制相关参数由 MySQL Shell 管理（持久化在 data/mysqld-auto.cnf），不要写在这里
# 修改后重启生效: systemctl restart mysqld@${port}（先在从节点上做，主节点最后做或先 switchover）
# =====================================================================
[client]
port = $port
socket = $d/run/mysql.sock
default-character-set = $CHARACTER_SET

[mysql]
no-auto-rehash

[mysqld]
# ---------------- 基础 ----------------
user = mysql
port = $port
bind_address = *
basedir = $BASE_DIR
datadir = $d/data
socket = $d/run/mysql.sock
pid_file = $d/run/mysqld.pid
tmpdir = $d/tmp
log_error = $d/log/error.log
log_timestamps = SYSTEM
server_id = $sid
report_host = $rhost
report_port = $port
# 独立管理端口（只监听本机）：连接打满时 root 仍可登录排障
admin_address = 127.0.0.1
admin_port = $((port + 20000))
mysqlx_port = $((port + 30000))
mysqlx_socket = $d/run/mysqlx.sock
character_set_server = $CHARACTER_SET
collation_server = $COLLATION
$tz_line
lower_case_table_names = $LOWER_CASE_TABLE_NAMES
transaction_isolation = $TRANSACTION_ISOLATION
skip_name_resolve = ON
local_infile = OFF
# 老驱动（mysql-connector-j 8.0.x 且 useSSL=false）连 caching_sha2_password 会报 Public Key Retrieval is not allowed；
# 8.4 默认关掉了 mysql_native_password，这里打开（9.x 不认这个选项时 loose- 只警告）
loose-mysql_native_password = ON
default_storage_engine = InnoDB
# 组复制只支持 InnoDB
disabled_storage_engines = "MyISAM,BLACKHOLE,FEDERATED,ARCHIVE,MEMORY"

# ---------------- 连接 ----------------
max_connections = $T_MAX_CONN
max_connect_errors = 1000000
back_log = $T_BACK_LOG
thread_cache_size = $T_THREAD_CACHE
table_open_cache = $T_TOC
table_open_cache_instances = 16
table_definition_cache = $T_TDC
open_files_limit = $T_OPEN_FILES
max_allowed_packet = 64M
wait_timeout = 1800
interactive_timeout = 1800

# ---------------- 会话缓冲（按连接分配，不宜过大） ----------------
sort_buffer_size = 2M
join_buffer_size = 2M
read_buffer_size = 1M
read_rnd_buffer_size = 2M
tmp_table_size = ${T_TMP_MB}M
max_heap_table_size = ${T_TMP_MB}M

# ---------------- binlog / GTID（组复制必需） ----------------
log_bin = $d/binlog/mysql-bin
log_bin_index = $d/binlog/mysql-bin.index
relay_log = $d/relaylog/relay-bin
relay_log_index = $d/relaylog/relay-bin.index
relay_log_recovery = ON
gtid_mode = ON
enforce_gtid_consistency = ON
log_replica_updates = ON
binlog_row_image = FULL
binlog_cache_size = 1M
binlog_expire_logs_seconds = $((BINLOG_EXPIRE_DAYS * 86400))
# "双 1"：主库宕机不丢已提交事务
sync_binlog = 1
# 8.4 默认用 WRITESET 计算事务依赖（binlog_transaction_dependency_tracking 已移除），并行回放效果最好
replica_parallel_workers = $T_APPLIER
replica_preserve_commit_order = ON

# ---------------- InnoDB ----------------
innodb_buffer_pool_size = ${T_BP_MB}M
innodb_buffer_pool_instances = $T_BP_INST
innodb_buffer_pool_dump_at_shutdown = ON
innodb_buffer_pool_load_at_startup = ON
innodb_redo_log_capacity = ${T_REDO_MB}M
innodb_log_buffer_size = ${T_LOG_BUF_MB}M
innodb_flush_log_at_trx_commit = 1
innodb_flush_method = O_DIRECT
innodb_io_capacity = $T_IO
innodb_io_capacity_max = $T_IO_MAX
innodb_flush_neighbors = $T_NEIGHBORS
innodb_read_io_threads = $T_IO_THREADS
innodb_write_io_threads = $T_IO_THREADS
innodb_purge_threads = $T_PURGE
innodb_page_cleaners = $T_BP_INST
innodb_open_files = $T_TOC
innodb_thread_concurrency = 0
innodb_print_all_deadlocks = ON
loose-innodb_numa_interleave = $T_NUMA

# ---------------- 组复制补充参数（插件由 MySQL Shell 加载，loose- 前缀避免加载前报错） ----------------
loose-group_replication_transaction_size_limit = 150000000

# ---------------- 慢日志 / 监控 ----------------
slow_query_log = ON
slow_query_log_file = $d/log/slow.log
long_query_time = 1
log_slow_extra = ON
performance_schema = ON
EOF
  if [ -n "$MYCNF_EXTRA" ]; then
    printf '\n# ---------------- 自定义（cluster.conf 中的 MYCNF_EXTRA，覆盖上面的同名参数） ----------------\n%s\n' "$MYCNF_EXTRA"
  fi
}
