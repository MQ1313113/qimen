#!/usr/bin/env bash
# 采集本机硬件：最后一行输出「核数 内存MB」。引擎把各节点的结果汇总后交给渲染步骤
# （HAProxy 的连接上限、端口池大小取决于所有 EMQX 节点的容量）。只读。
set -euo pipefail
# QIMEN_ASSUME_HW 只给离线测试用（开发机上没有 nproc 和 /proc/meminfo），部署时不会设置
if [ -n "${QIMEN_ASSUME_HW:-}" ]; then echo "$QIMEN_ASSUME_HW"; exit 0; fi
cores=$(nproc)
mem=$(awk '/MemTotal/{print int($2/1024)}' /proc/meminfo)
case "$cores$mem" in ''|*[!0-9]*) echo "探测不到本机的 CPU / 内存" >&2; exit 1 ;; esac
echo "$cores $mem"
