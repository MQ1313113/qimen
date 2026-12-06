#!/usr/bin/env bash
# 采集本机硬件：最后一行输出「核数 内存MB」。引擎把各节点的结果汇总后交给渲染步骤
# （HAProxy 的连接上限、端口池大小取决于所有 EMQX 节点的容量）。只读。
set -euo pipefail
# QIMEN_ASSUME_HW 只给离线测试用（开发机上没有 nproc 和 /proc/meminfo），部署时不会设置
if [ -n "${QIMEN_ASSUME_HW:-}" ]; then
  # shellcheck disable=SC2086
  set -- $QIMEN_ASSUME_HW
  cores=${1:-} mem=${2:-}
else
  cores=$(nproc)
  mem=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
fi
case "$cores$mem" in ''|*[!0-9]*) echo "探测不到本机的 CPU / 内存" >&2; exit 1 ;; esac
# 单机集群：几个 EMQX 节点挤在一台服务器上，硬件按节点数平分（不然每个都按整台机器的容量算连接上限）
if [ "${QIMEN_LAYOUT:-}" = local ]; then
  n=$(printf '%s\n' "${QIMEN_NODES:-}" | awk '$3 ~ /(^|,)emqx(,|$)/ { n++ } END { print n + 0 }')
  if [ "$n" -gt 1 ]; then
    cores=$((cores / n)); mem=$((mem / n))
    if [ "$cores" -lt 1 ]; then cores=1; fi
  fi
fi
echo "$cores $mem"
