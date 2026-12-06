#!/usr/bin/env bash
# 这台节点上的 Keeper 现在是什么身份（滚动重启时排序用，标准输出第一行是 leader / follower / standalone）。
# 问不到就输出 down 并以非 0 退出。
set -uo pipefail
# 从服务器上连本节点的端口：平时节点就是这台服务器（127.0.0.1）；单机集群时每个节点有自己的内部地址
PH=127.0.0.1
if [ "${QIMEN_LAYOUT:-}" = local ]; then PH=${QIMEN_NODE_HOST:-127.0.0.1}; fi
out=$(timeout 3 bash -c "exec 3<>/dev/tcp/$PH/${KEEPER_PORT:-9181} && printf srvr >&3 && cat <&3" 2>/dev/null) || { echo down; exit 1; }
mode=$(echo "$out" | awk -F': ' '/^Mode/{print $2}')
case "$mode" in leader|follower|standalone|observer) echo "$mode"; exit 0 ;; esac
echo down
exit 1
