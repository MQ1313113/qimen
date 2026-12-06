#!/usr/bin/env bash
# 在任意一台 ch 节点上以 root 执行：冒烟测试。
# 建复制表 + 分布式表，写 10 万行，校验总数；再逐台节点确认同分片各副本行数一致，最后清理（SMOKE_KEEP=true 时不清理）。
set -euo pipefail
KEEP=${SMOKE_KEEP:-false}
EXPECT=100000
die() { echo "$*" >&2; exit 1; }

[ -f "${BASE_DIR:?}/sql/smoke_test.sql" ] || die "找不到 $BASE_DIR/sql/smoke_test.sql（请先执行渲染和分发）"
echo "执行冒烟测试（在 ${QIMEN_NODE_HOST} 上发起）"
docker exec -i "ch-server${QIMEN_SUFFIX:-}" clickhouse-client --multiquery <"$BASE_DIR/sql/smoke_test.sql"

# 本节点执行；带上 --host 时连到别的 ch 节点（容器里的 client 已有账号密码和端口）
q() { local sql=$1; shift; docker exec -i "ch-server${QIMEN_SUFFIX:-}" clickhouse-client --query "$sql" "$@"; }
ch_hosts() { echo "${QIMEN_NODES:-}" | awk -v s="${1:-}" '$3 ~ /(^|,)ch(,|$)/ && (s == "" || $4 == s) {print $1}'; }

total=$(q "SELECT count() FROM chcluster_smoke.events")
[ "$total" = "$EXPECT" ] || die "分布式表行数 ${total}，期望 $EXPECT"
echo "分布式表写入 / 查询正确：${total} 行"

sum=0
for s in $(echo "${QIMEN_NODES:-}" | awk '$3 ~ /(^|,)ch(,|$)/ {print $4}' | sort -nu); do
  ref=""
  for host in $(ch_hosts "$s"); do
    q "SYSTEM SYNC REPLICA chcluster_smoke.events_local" --host "$host" >/dev/null 2>&1 || true
    cnt=$(q "SELECT count() FROM chcluster_smoke.events_local" --host "$host" 2>/dev/null) || die "连不上 ${host}，无法核对副本"
    if [ -z "$ref" ]; then ref=$cnt
    elif [ "$cnt" != "$ref" ]; then die "分片 $s 副本数据不一致：${host}=${cnt}，期望 $ref"; fi
  done
  [ -n "$ref" ] || die "分片 $s 没有可用的 ch 节点"
  echo "分片 ${s}：各副本均为 $ref 行"
  sum=$((sum + ref))
done
[ "$sum" = "$EXPECT" ] || die "各分片行数合计 $sum ≠ $EXPECT"

if [ "$KEEP" != true ]; then
  q "DROP DATABASE chcluster_smoke ON CLUSTER ${CLUSTER_NAME:?} SYNC" >/dev/null
  echo "已清理测试库 chcluster_smoke"
fi
echo "冒烟测试通过：分片、副本复制、分布式 DDL 均正常"
