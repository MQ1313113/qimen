#!/usr/bin/env bash
# 在每台主机上执行（只读）：把这台主机上保存的拓扑用一行输出（没有就输出 -）。
# 引擎把各主机的这一行汇总后交给「规划拓扑」那一步（环境变量 QIMEN_COLLECT_TOPO）。
# 格式：实例之间用逗号，实例内「分片;角色;主机;端口」。
set -euo pipefail
: "${DATA_DIR:?}"
f="${DATA_DIR%/}/topology.txt"
line=""
if [ -f "$f" ]; then
  line=$(grep -v '^#' "$f" | awk 'NF == 4 { printf "%s%s;%s;%s;%s", sep, $1, $2, $3, $4; sep = "," }')
fi
echo "${line:--}"
