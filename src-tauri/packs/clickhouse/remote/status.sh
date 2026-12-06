#!/usr/bin/env bash
# 在目标节点上以 root 执行：打印本节点的容器状态，ch 节点再打印复制状态摘要。只读。
set -uo pipefail
echo "== ${QIMEN_NODE_HOST}（${QIMEN_NODE_ROLES}）=="
docker ps -a --filter name='^ch-' --format '  {{.Names}}：{{.Status}}' 2>/dev/null || echo "  Docker 不可用"
case ",${QIMEN_NODE_ROLES:-}," in
  *,keeper,*)
    mode=$(timeout 3 bash -c "exec 3<>/dev/tcp/127.0.0.1/${KEEPER_PORT:-9181} && printf srvr >&3 && cat <&3" 2>/dev/null | awk -F': ' '/^Mode/{print $2}')
    echo "  Keeper：${mode:-无响应}"
  ;;
esac
case ",${QIMEN_NODE_ROLES:-}," in
  *,ch,*)
    docker exec -i ch-server clickhouse-client --query \
      "SELECT concat('复制表 ', count(), ' 张，只读 ', countIf(is_readonly OR is_session_expired), ' 张，最大延迟 ', max(absolute_delay), ' 秒，最大队列 ', max(queue_size)) FROM system.replicas" 2>/dev/null \
      | sed 's/^/  /' || echo "  ClickHouse 查询失败"
  ;;
esac
