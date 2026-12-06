#!/usr/bin/env bash
# 在目标节点上以 root 执行：拉取本节点用到的镜像（在部署目录里按 compose 文件拉）。
set -euo pipefail
cd "${BASE_DIR:?}"
docker compose pull -q
