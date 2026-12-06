#!/usr/bin/env bash
# 从本节点检查整个 Keeper 集群：每台都要能回应，且恰好有 1 个 leader。
# 退出码：0 健康；1 不健康（标准输出是原因，如「10.0.0.12 无响应」）；2 自己连不上任何节点（查不出来）。
# 任何一台的查询失败都不会被当成健康。
set -uo pipefail
leaders=0 responders=0 total=0 why=""
while IFS= read -r line; do
  line=${line%%#*}
  # shellcheck disable=SC2086
  set -- $line
  [ $# -ge 3 ] || continue
  case ",$3," in *,keeper,*) ;; *) continue ;; esac
  host=$1; total=$((total + 1))
  mode=$(timeout 3 bash -c "exec 3<>/dev/tcp/$host/${KEEPER_PORT:-9181} && printf srvr >&3 && cat <&3" 2>/dev/null | awk -F': ' '/^Mode/{print $2}')
  case "$mode" in
    leader) leaders=$((leaders + 1)); responders=$((responders + 1)) ;;
    follower|standalone|observer) responders=$((responders + 1)) ;;
    *) why="$why $host(无响应)" ;;
  esac
done <<EOF
${QIMEN_NODES:-}
EOF
[ "$total" -gt 0 ] || { echo "节点清单里没有 keeper 节点"; exit 2; }
if [ "$responders" -eq 0 ]; then echo "所有 keeper 都没有响应"; exit 1; fi
if [ -n "$why" ] || [ "$responders" -ne "$total" ] || [ "$leaders" -ne 1 ]; then
  echo "Keeper 未就绪：${responders}/${total} 台有响应，leader ${leaders} 个${why:+；无响应：$why}"
  exit 1
fi
echo "Keeper 就绪：1 leader + $((total - 1)) follower"
