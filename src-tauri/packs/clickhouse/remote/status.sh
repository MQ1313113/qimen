#!/usr/bin/env bash
# 在目标节点上以 root 执行：打印本节点的容器状态，ch 节点再打印复制状态摘要。只读。
set -uo pipefail
# 从服务器上连本节点的端口：平时节点就是这台服务器（127.0.0.1）；单机集群时每个节点有自己的内部地址
PH=127.0.0.1
if [ "${QIMEN_LAYOUT:-}" = local ]; then PH=${QIMEN_NODE_HOST:-127.0.0.1}; fi
echo "== ${QIMEN_NODE_HOST}（${QIMEN_NODE_ROLES}）=="
# 单机集群时只列这个节点自己的容器（名字带它的后缀）
docker ps -a --filter name="^(ch|clickhouse)-.*${QIMEN_SUFFIX:-}\$" --format '  {{.Names}}：{{.Status}}' 2>/dev/null || echo "  Docker 不可用"
# 各容器现在用了多少内存 / 上限多少（没设上限时「上限」显示的是整台机器的内存）。查不出来不影响别的
names=$(docker ps --filter name="^(ch|clickhouse)-.*${QIMEN_SUFFIX:-}\$" --format '{{.Names}}' 2>/dev/null) || names=""
if [ -n "$names" ]; then
  # shellcheck disable=SC2086
  docker stats --no-stream --format '  内存 {{.Name}}：{{.MemUsage}}（{{.MemPerc}}）' $names 2>/dev/null || true
fi
case ",${QIMEN_NODE_ROLES:-}," in
  *,keeper,*)
    mode=$(timeout 3 bash -c "exec 3<>/dev/tcp/$PH/${KEEPER_PORT:-9181} && printf srvr >&3 && cat <&3" 2>/dev/null | awk -F': ' '/^Mode/{print $2}')
    echo "  Keeper：${mode:-无响应}"
  ;;
esac
case ",${QIMEN_NODE_ROLES:-}," in
  *,ch,*)
    docker exec -i "ch-server${QIMEN_SUFFIX:-}" clickhouse-client --query \
      "SELECT concat('复制表 ', count(), ' 张，只读 ', countIf(is_readonly OR is_session_expired), ' 张，最大延迟 ', max(absolute_delay), ' 秒，最大队列 ', max(queue_size)) FROM system.replicas" 2>/dev/null \
      | sed 's/^/  /' || echo "  ClickHouse 查询失败"
  ;;
esac
