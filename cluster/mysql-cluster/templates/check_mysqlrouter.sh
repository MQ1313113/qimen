#!/bin/bash
# 由 mysql-cluster/deploy.sh 生成：keepalived 健康检查，Router 读写端口能建立连接即视为健康
systemctl is-active --quiet mysqlrouter || exit 1
timeout 2 bash -c 'exec 3<>/dev/tcp/127.0.0.1/@RW_PORT@' >/dev/null 2>&1
