#!/usr/bin/env bash
# 按节点硬件计算调优参数。输入：CPU 核数、内存 MB，以及是否与 keeper 同机。
# 结果写入全局变量 T_*，供 render.sh 使用。

clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }

# tune_ch <cores> <mem_mb> <with_keeper:0|1>
tune_ch() {
  local cores=$1 mem_mb=$2 with_keeper=$3
  local mem_b=$((mem_mb * 1024 * 1024))
  local gib=$((1024 * 1024 * 1024))

  # 服务器总内存上限：与 keeper 同机时多留 5% 给 keeper 和系统
  if [ "$with_keeper" = 1 ]; then T_MEM_RATIO=0.8; else T_MEM_RATIO=0.85; fi

  # 并发：每核约 25 个并发查询，HAProxy 侧再做排队削峰
  if [ -n "${MAX_CONCURRENT_QUERIES:-}" ]; then
    T_MAX_CONCURRENT_QUERIES=$MAX_CONCURRENT_QUERIES
  else
    T_MAX_CONCURRENT_QUERIES=$(clamp $((cores * 25)) 200 1000)
  fi
  T_MAX_CONNECTIONS=4096

  # 缓存：mark cache 约内存 8%，[512MiB, 10GiB]
  T_MARK_CACHE=$(clamp $((mem_b * 8 / 100)) $((gib / 2)) $((10 * gib)))
  # 主键索引/查询结果之外的未压缩块缓存默认不用，给 2GiB 足够
  T_UNCOMPRESSED_CACHE=$((2 * gib))

  # 后台线程池：合并线程≈核数（最少 16），拉取副本数据线程≈核数/2（最少 16）
  T_BG_POOL=$(max "$cores" 16)
  T_BG_FETCHES=$(max $((cores / 2)) 16)
  T_BG_MOVE=8
  T_BG_COMMON=$(max $((cores / 2)) 8)
  T_BG_SCHEDULE=$(max $((cores * 8)) 512)
  T_BG_DISTRIBUTED=$(max "$cores" 16)

  # 单查询资源：内存约 40%，超过 20% 时 GROUP BY / ORDER BY 落盘，避免 OOM
  T_MAX_MEMORY_USAGE=$((mem_b * 40 / 100))
  T_EXTERNAL_SPILL=$((mem_b * 20 / 100))
  # 每个查询线程数：高并发场景限制为半数核，避免单个大查询占满 CPU
  T_MAX_THREADS=$(max $((cores / 2)) 4)
}
