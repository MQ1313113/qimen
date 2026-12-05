#!/bin/bash
# 节点侧函数级小驱动：加载（路径已重定向到沙箱的）节点库，调用指定函数。
# 用法：mysql-unit.sh <包目录> uninstall            → agent_uninstall 0 0（只会走到 keepalived 那一段）
#       mysql-unit.sh <包目录> reserve <端口列表>    → write_reserved_ports
#       mysql-unit.sh <包目录> owner                 → 打印 keepalived_conf_owner
# 需要环境变量：FAKE_ROOT FAKE_LOG CLUSTER_NAME；PATH 最前面是假工具目录
set -e
AGENT_DIR=$1; mode=$2; shift 2
OPT_DIR=$FAKE_ROOT/opt/mysql BASE_DIR=$FAKE_ROOT/usr/local/mysql DATA_ROOT=$FAKE_ROOT/data/mysql ROUTER_DIR=$FAKE_ROOT/data/mysqlrouter
OS_TUNE=1 NODE_HOST=${FAKE_HOST:-192.0.2.11} NO_COLOR=1
for f in common os_detect os_tune tune install router keepalived; do . "$AGENT_DIR/lib/$f.sh"; done
install_err_trap
case $mode in
  uninstall) agent_uninstall 0 0 ;;
  reserve) write_reserved_ports "$1" ;;
  owner) echo "OWNER=[$(keepalived_conf_owner)]" ;;
esac
