#!/bin/bash
# 中控机侧的小驱动：按 deploy.sh 的方式加载库和运行时，然后调用指定函数。
# 用法：mysql-driver.sh <包目录> pkgfile <主机> <产品>      → 打印 PKG=<文件名> 或 RC=<退出码>
#       mysql-driver.sh <包目录> prefetch <主机> <产品>     → 调 prefetch_packages
set -e
SCRIPT_DIR=$1; mode=$2; shift 2
for f in common config ssh packages mgr; do . "$SCRIPT_DIR/lib/$f.sh"; done
install_err_trap
load_config "$SCRIPT_DIR/cluster.conf"
CMD=unit
# —— 以下与 deploy.sh 的 setup_runtime 一致 ——
PKG_DIR="$SCRIPT_DIR/packages"
STATE_DIR="$SCRIPT_DIR/.state"
LOG_DIR="$SCRIPT_DIR/logs/unit"
mkdir -p "$PKG_DIR" "$STATE_DIR/facts" "$LOG_DIR"
WORK_DIR=$(mktemp -d /tmp/mysql-cluster-ctl.XXXXXX)
chmod 700 "$WORK_DIR"
ON_EXIT_CLEANUP='rm -rf "$WORK_DIR"'
STAGE_DIR="$WORK_DIR/stage"
mkdir -p "$STAGE_DIR/lib" "$STAGE_DIR/templates"
cp "$SCRIPT_DIR"/lib/*.sh "$STAGE_DIR/lib/"
cp "$SCRIPT_DIR"/templates/* "$STAGE_DIR/templates/"
(umask 077 && write_node_env >"$STAGE_DIR/node.env")
init_ssh
detect_local_ips
# ——
case $mode in
  pkgfile)
    set +e
    f=$(host_pkg_file "$1" "$2"); rc=$?
    set -e
    if [ $rc -eq 0 ]; then echo "PKG=$f"; else echo "RC=$rc"; fi
    ;;
  prefetch) prefetch_packages "$1" "$2"; echo "PREFETCH_OK" ;;
esac
