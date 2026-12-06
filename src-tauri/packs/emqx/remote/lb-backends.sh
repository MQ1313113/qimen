#!/usr/bin/env bash
# 在入口节点上执行：看本机 HAProxy 的后端是不是都 UP。
# 用法：lb-backends.sh warn|strict [先等几秒]   warn = 有后端没 UP 只提醒；strict = 当作失败
set -uo pipefail
MODE=${1:-strict} WAIT=${2:-0}
# 从服务器上连本节点的端口：平时节点就是这台服务器（127.0.0.1）；单机集群时每个节点有自己的内部地址
PH=127.0.0.1
if [ "${QIMEN_LAYOUT:-}" = local ]; then PH=${QIMEN_NODE_HOST:-127.0.0.1}; fi
[ "$WAIT" -gt 0 ] 2>/dev/null && sleep "$WAIT"
csv=$(curl -s -m 5 -K - "http://$PH:${LB_STATS_PORT:-8405}/stats;csv" <<<"user = \"admin:${HAPROXY_STATS_PASSWORD:-}\"") \
  || { echo "读不到本机 HAProxy 的状态页（${PH}:${LB_STATS_PORT:-8405}）" >&2; exit 1; }
# 状态页打不开时 curl 也可能成功但内容不是 CSV：没有表头就算失败，不能当成「0 个后端异常」
printf '%s\n' "$csv" | grep -q '^# pxname' || { echo "HAProxy 状态页返回的不是预期的内容（密码不对？）" >&2; exit 1; }
printf '%s\n' "$csv" | awk -F, '
  /^#/ { next }
  $2 == "BACKEND" { be[$1] = $5; next }
  $2 == "FRONTEND" { next }
  $1 != "" { total[$1]++; if ($18 ~ /^UP/) up[$1]++ }
  END { for (b in total) printf "  %-14s 后端 UP %d/%d  当前连接 %s\n", b, up[b], total[b], be[b] }' | sort
down=$(printf '%s\n' "$csv" | awk -F, '!/^#/ && $2 != "FRONTEND" && $2 != "BACKEND" && $1 != "" && $18 !~ /^UP/ { n++ } END { print n + 0 }')
if [ "$down" = 0 ]; then echo "HAProxy 后端全部 UP"; exit 0; fi
if [ "$MODE" = warn ]; then echo "[WARN] HAProxy 有 ${down} 个后端未 UP（稍后用「状态」命令再看）" >&2; exit 0; fi
echo "HAProxy 有 ${down} 个后端未 UP" >&2
exit 1
