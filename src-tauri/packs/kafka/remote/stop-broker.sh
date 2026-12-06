#!/usr/bin/env bash
# 在 broker 节点上以 root 执行：停 Kafka。同时也是 controller 的节点这一步不停——
# broker 正常关闭要把分区 leader 迁走，这需要 controller 还在；它们留到下一步和其余 controller 一起停。
set -euo pipefail
case ",${QIMEN_NODE_ROLES:-}," in *,controller,*) echo "这台同时是 controller，留到下一步再停"; exit 0 ;; esac
cd "${BASE_DIR:?}"
docker compose stop kafka
