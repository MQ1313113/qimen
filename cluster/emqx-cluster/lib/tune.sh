#!/usr/bin/env bash
# 按节点硬件计算调优参数。结果写入全局变量 T_*，供 render.sh 使用。
#
# 容量模型（EMQX 5，小报文，内核 tcp_rmem/wmem 默认值已调到 4KB）：
#   每条空闲连接约 28KB（会话进程 + 内核收发缓冲 + 驱动缓冲），每核约 6 万连接。
#   取内存和 CPU 两者的较小值。消息吞吐高、TLS 占比高、离线消息多时需要按压测结果下调。

KB_PER_CONN=28
CONN_PER_CORE=62500
# HAProxy 每条代理连接（客户端 + 后端两个 socket，空闲时缓冲按需分配）按 12KB 计
LB_KB_PER_CONN=12
# HAProxy 单个源 IP 到同一后端 IP:端口最多约 6.4 万个源端口，按 5 万计算端口池大小
CONN_PER_UPSTREAM_PORT=50000

clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }

# tune_emqx <cores> <mem_mb> <与lb同机:0|1>
tune_emqx() {
  local cores=$1 mem_mb=$2 colocated=$3 ratio by_mem by_cpu
  # 连接可用内存比例：其余留给消息转发、保留消息、路由表和系统
  if [ "$colocated" = 1 ]; then ratio=55; else ratio=70; fi
  by_mem=$((mem_mb * 1024 * ratio / 100 / KB_PER_CONN))
  by_cpu=$((cores * CONN_PER_CORE))
  if [ -n "${MAX_CONN_PER_NODE:-}" ]; then
    T_MAX_CONN=$MAX_CONN_PER_NODE
  else
    T_MAX_CONN=$(clamp "$(min "$by_mem" "$by_cpu")" 10000 4000000)
    T_MAX_CONN=$((T_MAX_CONN / 1000 * 1000))
  fi
  # Erlang 端口上限（+Q）：连接数 + 余量；进程上限 EMQX 自动取其 2 倍
  T_MAX_PORTS=$(clamp $((T_MAX_CONN * 12 / 10 + 100000)) 1048576 8000000)
  T_NOFILE=$((T_MAX_PORTS + 65536))
  T_ACCEPTORS=$(clamp "$cores" 8 64)
  # 新建连接速率（每节点），防止故障切换后的重连风暴压垮节点；TLS 握手更贵，按一半计
  if [ -n "${CONN_RATE_PER_NODE:-}" ]; then
    T_CONN_RATE=$CONN_RATE_PER_NODE
  else
    T_CONN_RATE=$(clamp $((cores * 500)) 1000 20000)
  fi
  T_TLS_CONN_RATE=$(max $((T_CONN_RATE / 2)) 500)
  # 节点间分布式通道缓冲（KB）与 RPC 连接数：跨节点转发量大时避免 busy_dist_port
  if [ "$mem_mb" -ge 15000 ]; then T_DIST_BUF=32768; else T_DIST_BUF=16384; fi
  T_RPC_CLIENTS=$(clamp "$cores" 10 64)
}

# upstream_pool_size <各 emqx 节点连接上限...>：每个节点需要多少个内部端口
upstream_pool_size() {
  local m=0 c
  if [ -n "${UPSTREAM_POOL_SIZE:-}" ]; then echo "$UPSTREAM_POOL_SIZE"; return; fi
  for c in "$@"; do m=$(max "$m" "$c"); done
  clamp $(((m + CONN_PER_UPSTREAM_PORT - 1) / CONN_PER_UPSTREAM_PORT)) 1 64
}

# tune_lb <cores> <mem_mb> <与emqx同机:0|1> <后端连接上限之和>
tune_lb() {
  local cores=$1 mem_mb=$2 colocated=$3 backend_sum=$4 ratio by_mem
  if [ "$colocated" = 1 ]; then
    ratio=25
    T_LB_THREADS=$(clamp $((cores / 2)) 1 32)
  else
    ratio=70
    T_LB_THREADS=$(clamp "$cores" 1 64)
  fi
  by_mem=$((mem_mb * 1024 * ratio / 100 / LB_KB_PER_CONN))
  T_LB_MAXCONN=$(min "$by_mem" "$backend_sum")
  T_LB_MAXCONN=$((T_LB_MAXCONN / 1000 * 1000))
  T_LB_NOFILE=$((T_LB_MAXCONN * 2 + 65536))
}
