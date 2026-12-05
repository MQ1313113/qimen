#!/bin/bash
# MySQL 包离线回归：VIP（keepalived 归属保护 / 网卡检查 / 先查后装）、卸载只清自己的、
# 保留端口合并、安装包名解析（facts 缓存）、node.env 密码转义。
# 用法：test-mysql.sh <包目录> [原件目录]。原件只用于对照，不给就跳过对照。
# 所有「节点」都是本机沙箱目录，ssh 是假的，不连接任何真实主机。
set -u
R=${QIMEN_BENCH:?请通过 cluster/tests/run-all.sh 运行}
NEW=$1; ORIG=${2:-}
ORIG_PATH=$PATH
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "  PASS $1"; else fail=$((fail+1)); echo "  FAIL $1"; fi; }
H1=192.0.2.11; H2=192.0.2.12; H3=192.0.2.13
OUT=$R/mysql-out.txt

mk() { # $1=标签 $2=包目录
  S=$R/$1; rm -rf "$S" "$R/nodes-$1" "$R/state-$1"; mkdir -p "$S" "$R/nodes-$1" "$R/state-$1"
  cp -R "$2" "$S/mysql-cluster"; cd "$S/mysql-cluster" || exit 1
  rm -rf .state logs credentials.conf cluster.conf
  export FAKE_PREFIX=$R/NODE FAKE_NODES=$R/nodes-$1 FAKE_STATE=$R/state-$1 FAKE_LOG=$R/$1.log FAKE_FIX=$R/fixtures
  export FAKE_REMOTE_BIN=$R/fake-remote-mysql PATH=$R/fake:$R/stubs:$ORIG_PATH
  export FACT_MEM_MB=65536 FACT_CPU=16 FACT_DISK=ssd FACT_NUMA=1 NO_COLOR=1
  # 节点侧代码是在本机执行的：把它读写的系统路径重定向到每个节点自己的沙箱根目录（fake ssh 导出的 $FAKE_ROOT）
  sed -i '' -e 's#/etc/keepalived#$FAKE_ROOT/etc/keepalived#g' -e 's#/sys/class/net#$FAKE_ROOT/sys/class/net#g' lib/keepalived.sh lib/install.sh
  sed -i '' -e 's#/etc/sysctl\.d#$FAKE_ROOT/etc/sysctl.d#g' lib/os_tune.sh
  sed -e 's#^DB_NODES=.*#DB_NODES="192.0.2.11:3306 192.0.2.12:3306 192.0.2.13:3306"#' \
      -e 's#^ROUTER_NODES=.*#ROUTER_NODES="192.0.2.11 192.0.2.12"#' \
      -e 's#^VIP=.*#VIP="192.0.2.100"#' \
      -e "s#^OPT_DIR=.*#OPT_DIR=\"$R/NODE/opt/mysql\"#" \
      -e "s#^BASE_DIR=.*#BASE_DIR=\"$R/NODE/usr/local/mysql\"#" \
      -e "s#^DATA_ROOT=.*#DATA_ROOT=\"$R/NODE/data/mysql\"#" \
      -e "s#^ROUTER_DIR=.*#ROUTER_DIR=\"$R/NODE/data/mysqlrouter\"#" \
      -e 's#^ROOT_PASSWORD=.*#ROOT_PASSWORD="Root_pw_12345"#' \
      -e "s#^CLUSTER_ADMIN_PASSWORD=.*#CLUSTER_ADMIN_PASSWORD='Adm1n:~:2024'#" \
      -e 's#^ROUTER_PASSWORD=.*#ROUTER_PASSWORD="Router_pw_123"#' cluster.conf.example > cluster.conf
  cp cluster.conf cluster.conf.base
  for h in $H1 $H2 $H3; do
    mkdir -p "$FAKE_NODES/$h/sys/class/net" "$FAKE_NODES/$h/etc/keepalived" "$FAKE_NODES/$h/etc/sysctl.d"
    : > "$FAKE_NODES/$h/sys/class/net/eth0"; : > "$FAKE_NODES/$h/sys/class/net/lo"
  done
  : > "$FAKE_LOG"
}
reset_nodes() { for h in $H1 $H2; do rm -f "$FAKE_NODES/$h/etc/keepalived/"*; done; : > "$FAKE_LOG"; cp cluster.conf.base cluster.conf; }
ka() { echo "$FAKE_NODES/$1/etc/keepalived/keepalived.conf"; }
run() { /bin/bash ./deploy.sh "$@" > "$OUT" 2>&1; rc=$?; }

mk mysql "$NEW"
K1=$(ka $H1); K2=$(ka $H2)

echo "== A. precheck：干净的节点 =="
run precheck
check "precheck 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -15 "$OUT"
check "三台都预检通过" "[ \$(grep -c '预检查通过' $OUT) -eq 3 ] && grep -q '预检查全部通过' $OUT"
check "facts 缓存写入（glibc 2.28）" "grep -q '^GLIBC=2.28' .state/facts/$H1"

echo "== B. VIP_IFACE 写了不存在的网卡 =="
echo 'VIP_IFACE="bond9"' >> cluster.conf
run precheck
check "precheck 失败退出" "[ $rc -ne 0 ]"
check "两台 Router 都报网卡不存在并列出本机网卡" "[ \$(grep -c '网卡 bond9 不存在（本机网卡：eth0 lo）' $OUT) -eq 2 ]"
check "非 Router 节点不报" "! grep '$H3' $OUT | grep -q 'bond9'"
grep "bond9" "$OUT" | head -2 | cut -c1-170
run vip
check "vip 失败退出" "[ $rc -ne 0 ]"
check "vip 说明未做任何改动" "grep -q '未做任何改动' $OUT"
check "两台 Router 都没有写 keepalived.conf" "[ ! -e $K1 ] && [ ! -e $K2 ]"
check "没有重启 keepalived" "! grep -q 'restart keepalived' $FAKE_LOG"

echo "== C. 正常部署 VIP =="
reset_nodes
run vip
check "vip 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -15 "$OUT"
check "两台第一行都是归属标记" "[ \"\$(head -1 $K1)\" = '# managed-by: mysql-cluster/prod_cluster' ] && [ \"\$(head -1 $K2)\" = '# managed-by: mysql-cluster/prod_cluster' ]"
check "优先级 100 / 90" "grep -q 'priority 100' $K1 && grep -q 'priority 90' $K2"
check "virtual_router_id 默认 53" "grep -q 'virtual_router_id 53' $K1"
check "网卡自动取本机 IP 所在网卡 eth0" "grep -q 'interface eth0' $K1 && grep -q '192.0.2.100/24 dev eth0' $K1"
check "单播对端正确" "grep -q 'unicast_src_ip $H1' $K1 && grep -A2 unicast_peer $K1 | grep -q '$H2' && grep -A2 unicast_peer $K2 | grep -q '$H1'"
check "两台 auth_pass 一致" "[ \"\$(grep auth_pass $K1)\" = \"\$(grep auth_pass $K2)\" ]"
check "检查脚本权限 700" "[ \"\$(stat -f %Lp $FAKE_NODES/$H1/etc/keepalived/check_mysqlrouter.sh)\" = 700 ]"
check "配置文件权限 600" "[ \"\$(stat -f %Lp $K1)\" = 600 ]"
check "非 Router 节点没有 keepalived.conf" "[ ! -e $(ka $H3) ]"
check "两台都重启了 keepalived" "[ \$(grep -c 'restart keepalived' $FAKE_LOG) -eq 2 ]"

echo "== D. 自己的配置可以重复覆盖，不产生备份 =="
run vip
check "再次 vip 退出码 0" "[ $rc -eq 0 ]"
check "没有备份文件" "! ls $FAKE_NODES/$H1/etc/keepalived/ | grep -q bak"

echo "== E. 第二台 Router 的 keepalived 已属于别的集群 =="
reset_nodes
printf '# managed-by: clickhouse-cluster/ck_cluster\nglobal_defs {\n}\n' > "$K2"; cp "$K2" "$R/ka.before"
run vip
check "vip 失败退出" "[ $rc -ne 0 ]"
check "提示被谁占用" "grep -q '已被 clickhouse-cluster/ck_cluster 使用' $OUT"
check "对方的配置原样未动" "cmp -s $K2 $R/ka.before"
check "对方机器上没有写检查脚本" "[ ! -e $FAKE_NODES/$H2/etc/keepalived/check_mysqlrouter.sh ]"
check "第一台也没有被部署（不留半截）" "[ ! -e $K1 ] && ! grep -q 'restart keepalived' $FAKE_LOG"
grep "已被" "$OUT" | head -1 | cut -c1-170
run precheck
check "precheck 也能提前发现" "[ $rc -ne 0 ] && grep -q '已被 clickhouse-cluster/ck_cluster 使用' $OUT"
check "precheck 只报这一台" "[ \$(grep -c '已被 clickhouse-cluster' $OUT) -eq 1 ]"

echo "== F. 另一套 MySQL 集群的 VIP（新标记 / 旧版本文件头）==="
reset_nodes
printf '# managed-by: mysql-cluster/other_cluster\nglobal_defs {\n}\n' > "$K1"; cp "$K1" "$R/ka.before"
run vip
check "新标记：拒绝并指出 other_cluster" "[ $rc -ne 0 ] && grep -q '已被 mysql-cluster/other_cluster 使用' $OUT && cmp -s $K1 $R/ka.before"
reset_nodes
printf '# 由 mysql-cluster/deploy.sh 生成（集群 other_cluster）\nglobal_defs {\n}\n' > "$K1"; cp "$K1" "$R/ka.before"
run vip
check "旧版本文件头：同样拒绝" "[ $rc -ne 0 ] && grep -q '已被 mysql-cluster/other_cluster 使用' $OUT && cmp -s $K1 $R/ka.before"

echo "== G. 本集群旧版本生成的文件（没有标记）：直接升级，不备份 =="
reset_nodes
printf '# 由 mysql-cluster/deploy.sh 生成（集群 prod_cluster）\nglobal_defs {\n}\n' > "$K1"
run vip
check "vip 退出码 0" "[ $rc -eq 0 ]"; [ $rc -eq 0 ] || tail -8 "$OUT"
check "已换成带标记的新配置" "[ \"\$(head -1 $K1)\" = '# managed-by: mysql-cluster/prod_cluster' ]"
check "没有备份文件、没有备份告警" "! ls $FAKE_NODES/$H1/etc/keepalived/ | grep -q bak && ! grep -q '已备份原有' $OUT"

echo "== H. 没有任何标记的手写配置：先备份再写 =="
reset_nodes
printf '! Configuration File for keepalived\nglobal_defs {\n   router_id LVS_DEVEL\n}\n' > "$K1"; cp "$K1" "$R/ka.before"
run vip
check "vip 退出码 0" "[ $rc -eq 0 ]"
check "备份文件内容与原文件一致" "cmp -s \$(ls $FAKE_NODES/$H1/etc/keepalived/keepalived.conf.bak.* | head -1) $R/ka.before"
check "给出备份告警" "grep -q '已备份原有 keepalived.conf' $OUT"
check "新配置带标记" "[ \"\$(head -1 $K1)\" = '# managed-by: mysql-cluster/prod_cluster' ]"

echo "== H2. 没有标记的配置正在被 keepalived 使用，里面也没有本集群的 VIP：多半是别人的 VIP，拒绝 =="
reset_nodes
printf 'vrrp_instance VI_OTHER {\n    interface eth0\n    virtual_ipaddress {\n        192.0.2.200\n    }\n}\n' > "$K1"; cp "$K1" "$R/ka.before"
: > "$FAKE_STATE/$H1.active.keepalived"
run vip
check "vip 失败退出，并说明原因" "[ $rc -ne 0 ] && grep -q '本机的 keepalived 正在运行，用的是一份没有归属标记的配置' $OUT"
check "那份配置原样未动，另一台 Router 也没有被部署" "cmp -s $K1 $R/ka.before && [ ! -e $K2 ] && ! grep -q 'restart keepalived' $FAKE_LOG"
run precheck
check "precheck 也能提前发现" "[ $rc -ne 0 ] && grep -q '没有归属标记的配置' $OUT"
printf '! Configuration File for keepalived\n\nglobal_defs {\n   notification_email {\n     acassen@firewall.loc\n   }\n   router_id LVS_DEVEL\n}\n' > "$K1"
run vip
check "安装包自带的样例（即使 keepalived 已带着它跑起来）：照常替换并备份" "[ $rc -eq 0 ] && [ \"\$(head -1 $K1)\" = '# managed-by: mysql-cluster/prod_cluster' ] && ls $FAKE_NODES/$H1/etc/keepalived/ | grep -q bak"
[ $rc -eq 0 ] || tail -5 "$OUT"
rm -f "$FAKE_STATE/$H1.active.keepalived"

echo "== I. 卸载只清理本集群自己的 keepalived =="
U() { FAKE_ROOT=$FAKE_NODES/$H1 FAKE_HOST=$H1 CLUSTER_NAME=prod_cluster PATH=$FAKE_REMOTE_BIN:$ORIG_PATH /bin/bash $R/mysql-unit.sh "$PWD" "$@" > "$OUT" 2>&1; rc=$?; }
reset_nodes
printf '# managed-by: clickhouse-cluster/ck_cluster\n' > "$K1"; U uninstall
check "别的工具的配置：不动" "[ $rc -eq 0 ] && [ -f $K1 ] && ! grep -q 'keepalived 已停止' $OUT"
printf '# managed-by: mysql-cluster/other_cluster\n' > "$K1"; U uninstall
check "另一套 MySQL 集群的配置：不动" "[ $rc -eq 0 ] && [ -f $K1 ]"
printf '# managed-by: mysql-cluster/prod_cluster\n' > "$K1"; U uninstall
check "自己的配置：停服务并移走" "[ $rc -eq 0 ] && [ ! -e $K1 ] && ls $FAKE_NODES/$H1/etc/keepalived/ | grep -q 'keepalived.conf.removed' && grep -q 'keepalived 已停止' $OUT"
rm -f "$FAKE_NODES/$H1/etc/keepalived/"*; U uninstall
check "没有 keepalived.conf：正常结束" "[ $rc -eq 0 ] && grep -q '卸载完成' $OUT"

echo "== J. 保留端口：合并进共用文件，不覆盖别人的 =="
RP=$FAKE_NODES/$H1/etc/sysctl.d/99-zz-reserved-ports.conf
printf '# 别的工具写的\nnet.ipv4.ip_local_reserved_ports = 1883,4370,20000-20399\n' > "$RP"
echo "1883,4370,7000,20000-20399" > "$FAKE_NODES/$H1/kernel_reserved_ports"
U reserve "3306,23306,33306,6446-6450,8443"
val=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RP")
echo "  合并结果：$val"
check "写入成功且只有一行取值" "[ $rc -eq 0 ] && [ \$(grep -c '^net.ipv4.ip_local_reserved_ports' $RP) -eq 1 ]"
for p in 1883 4370 20000-20399 7000 3306 23306 33306 6446-6450 8443; do
  check "  保留了 $p" "echo ',$val,' | grep -q ',$p,'"
done
check "没有重复项" "[ \"\$(echo $val | tr ',' '\n' | sort | uniq -d | wc -l | tr -d ' ')\" = 0 ]"
check "取值里没有空格和空项" "! echo \"$val\" | grep -q ' ' && ! echo \"$val\" | grep -q ',,'"
U reserve "3306,23306,33306,6446-6450,8443"
check "重复执行结果不变" "[ \"\$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' $RP)\" = \"$val\" ]"
printf 'net.ipv4.ip_local_reserved_ports = 9000, 9001 ,9002\n' > "$RP"; : > "$FAKE_NODES/$H1/kernel_reserved_ports"
U reserve "3306"
val=$(sed -n 's/^net\.ipv4\.ip_local_reserved_ports *= *//p' "$RP")
check "手工编辑过、带空格的旧值也能正确合并（结果 ${val}）" "[ \"$val\" = '3306,9000,9001,9002' ]"

echo "== K. 安装包名解析：facts 缓存被污染 / 取不到系统信息 =="
D() { /bin/bash $R/mysql-driver.sh "$PWD" "$@" > "$OUT" 2>&1; rc=$?; }
mkdir -p .state/facts; printf 'ARCH=x86_64\nGLIBC=\n' > .state/facts/$H1
D pkgfile $H1 server
check "污染的缓存会重新抓取并给出正确包名" "grep -Eq '^PKG=mysql-8\.4\.6-linux-glibc2\.28-(aarch64|x86_64)\.tar\.xz$' $OUT"
check "缓存已修复" "grep -q '^GLIBC=2.28' .state/facts/$H1"
grep '^PKG=\|^RC=' "$OUT"
rm -f .state/facts/$H3; : > "$FAKE_STATE/$H3.ssh_down"
D pkgfile $H3 server
check "节点连不上：返回失败，不编造包名" "grep -q '^RC=1' $OUT && ! grep -q 'glibc-' $OUT"
D prefetch $H3 server
check "prefetch 直接停下并说明原因" "[ $rc -ne 0 ] && grep -q '系统信息不完整' $OUT && ! grep -q 'PREFETCH_OK' $OUT"
check "没有留下坏缓存" "[ ! -s .state/facts/$H3 ]"
rm -f "$FAKE_STATE/$H3.ssh_down"

echo "== L. node.env：含 ~ 的密码原样到达节点 =="
V=$'\nlong_query_time = 0.5\n# it\'s "ok" $HOME `x` \\ ~\n'
got=$( . lib/common.sh; . lib/config.sh; CONF_VARS="CLUSTER_ADMIN_PASSWORD MYCNF_EXTRA"; CLUSTER_ADMIN_PASSWORD='Adm1n:~:2024'; MYCNF_EXTRA=$V
       write_node_env | HOME=/root /bin/bash -c '. /dev/stdin; printf "%s|%s|END" "$CLUSTER_ADMIN_PASSWORD" "$MYCNF_EXTRA"' )
check "密码不被 ~ 展开改写" "[ \"\${got%%|*}\" = 'Adm1n:~:2024' ]"
check "多行、含引号 / \$ / 反引号 / 反斜杠的值也原样往返" "[ \"\$got\" = \"Adm1n:~:2024|\${V}|END\" ]"

if [ -n "$ORIG" ]; then
  echo "== 对照：原件在同样场景下的表现 =="
  mk mysql-old "$ORIG"
  K1=$(ka $H1); K2=$(ka $H2)
  printf '# managed-by: clickhouse-cluster/ck_cluster\nglobal_defs {\n}\n' > "$K2"; cp "$K2" "$R/ka.before"
  run vip
  check "原件：别的集群的 keepalived.conf 被覆盖（缺陷存在）" "! cmp -s $K2 $R/ka.before"
  mkdir -p .state/facts; printf 'ARCH=x86_64\nGLIBC=\n' > .state/facts/$H1
  D pkgfile $H1 server
  check "原件：污染的缓存拼出不存在的包名（缺陷存在）" "grep -q '^PKG=mysql-8.4.6-linux-glibc-x86_64.tar.xz' $OUT"
  grep '^PKG=\|^RC=' "$OUT"
  got=$( . lib/common.sh; . lib/config.sh; CONF_VARS="CLUSTER_ADMIN_PASSWORD"; CLUSTER_ADMIN_PASSWORD='Adm1n:~:2024'
         write_node_env | HOME=/root /bin/bash -c '. /dev/stdin; printf "%s" "$CLUSTER_ADMIN_PASSWORD"' )
  check "原件：密码被改写成 ${got}（缺陷存在）" "[ \"$got\" != 'Adm1n:~:2024' ]"
else
  echo "== （没有原件压缩包，跳过对照） =="
fi

echo "结果：$pass 通过，$fail 失败"
[ $fail -eq 0 ]
