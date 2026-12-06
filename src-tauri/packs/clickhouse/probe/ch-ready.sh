#!/usr/bin/env bash
# 本节点的 ClickHouse 是否「健康且复制正常」（滚动重启的每台之后要过这一关）。
# 退出码：0 可以；1 不健康（标准输出原因）；2 查不出来（容器没了 / 查询执行不了）。
# 阈值与原来 deploy.sh 的 wait_replicas_ok 相同：只读 0 张、最大延迟 ≤10 秒、最大队列 ≤50。
set -uo pipefail
st=$(docker inspect -f '{{.State.Health.Status}}' "ch-server${QIMEN_SUFFIX:-}" 2>/dev/null) || { echo "容器 ch-server${QIMEN_SUFFIX:-} 不存在"; exit 2; }
[ "$st" = healthy ] || { echo "容器状态 ${st:-查不到}"; exit 1; }
r=$(docker exec -i "ch-server${QIMEN_SUFFIX:-}" clickhouse-client --query \
  "SELECT countIf(is_readonly OR is_session_expired), max(absolute_delay), max(queue_size) FROM system.replicas FORMAT TSV" 2>/dev/null) \
  || { echo "容器健康，但查询执行不了（账号密码或端口对不上？）"; exit 2; }
# shellcheck disable=SC2086
set -- $r
if [ $# -eq 3 ] && [ "$1" = 0 ] && [ "$2" -le 10 ] && [ "$3" -le 50 ]; then exit 0; fi
echo "复制表只读 ${1:-?} 张，最大延迟 ${2:-?} 秒，最大队列 ${3:-?}"
exit 1
